#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Time Jacquard on a design, check its outputs, and compare it with another build.

Usage: python3 run.py <design> <dir from prepare.py> --jacquard <binary> [--baseline <binary>]
           [--verilator 1 4 rtl] [--backends cpu gpu] [--gpu <cuda|hip|metal>] [--summary out.md]
           [--json out.json --runner <id> --machine <name> --commit <sha> --run <id>
            --tools <name=version>...]

Runs of the two binaries alternate, so that a machine that speeds up or slows down
affects both. Wrong outputs fail the benchmark, after the rest has run. A slowdown only gives
a warning. The JSON file is for publish.py. It also records what gave no valid result.
"""

import argparse
import datetime
import filecmp
import hashlib
import json
import platform
import re
import subprocess
import sys
from collections.abc import Iterable
from itertools import zip_longest
from pathlib import Path

from designs import DESIGNS, UNCHECKED_CYCLES, Design

# Runs of each binary. A GPU run spends most of its time on partitioning.
RUNS = {"cpu": 10, "gpu": 2}
# No run takes half of this. Without it, one that hangs would lose the job's other results.
TIMEOUT_S = 300
# The AMD runner sometimes loses writes (#287), so a wrong result there gets one retry.
RETRIES = {"hip": 1}
# One build's runs vary by up to 60% on GitHub's Macs, and the fastest of 10 by under 20%.
SLOWER_PERCENT = 20


def changes(
    path: Path, scope: tuple[str, ...] | None, start: int, until: int
) -> dict[str, list[tuple[int, str]]]:
    """When each bit changes from `start` to `until`, beginning with its value at `start`."""
    ids: dict[str, list[tuple[str, int]]] = {}
    seen: dict[str, list[tuple[int, str]]] = {}
    here: list[str] = []
    time = 0
    with path.open() as f:
        for raw in f:
            p = raw.split()
            if not p:
                continue
            if p[0] == "$scope":
                here.append(p[2])
            elif p[0] == "$upscope":
                here.pop()
            elif p[0] == "$var" and scope in (None, tuple(here)):
                ids.setdefault(p[3], []).append((p[4], int(p[2])))
            elif p[0] == "$enddefinitions":
                break
        for raw in f:
            line = raw.strip()
            if not line or line[0] == "$":
                continue
            if line[0] == "#":
                time = int(line[1:])
                if time > until:
                    break
                continue
            bits, name_id = line[1:].split() if line[0] == "b" else (line[0], line[1:])
            for name, width in ids.get(name_id, ()):
                # A vector's leading zeros are left out, and so are repeats of a leading x.
                fill = bits[0] if bits[0] in "xz" else "0"
                for k, bit in enumerate(reversed(bits.rjust(width, fill))):
                    seq = seen.setdefault(name if width == 1 else f"{name}[{k}]", [])
                    if seq and seq[-1][1] == bit:
                        continue
                    if time <= start:
                        seq[:] = [(start, bit)]
                    elif seq and seq[-1][0] == time:
                        # A bit can change twice at one time. Only the last value counts.
                        seq.pop()
                        if not seq or seq[-1][1] != bit:
                            seq.append((time, bit))
                    else:
                        seq.append((time, bit))
    return seen


class WrongOutputs(Exception):
    """A run whose outputs differ from the expected ones."""


def outputs_hash(rows: Iterable[str]) -> str:
    return hashlib.sha256("\n".join(rows).encode()).hexdigest()


def check_against_hash(ours_vcd: Path, design: Design, edges: int) -> None:
    """The outputs after each edge have to give the expected hash."""
    period = design.period_ps
    # The first rising edge is half a cycle in.
    checked = [
        k * period + period // 2
        for k in range(UNCHECKED_CYCLES, edges - UNCHECKED_CYCLES)
    ]
    ours = changes(ours_vcd, None, checked[0], checked[-1])
    # Jacquard declares the output bits in port order, from the top bit down.
    columns = []
    for seq in ours.values():
        column, at = [], 0
        for time in checked:
            while at + 1 < len(seq) and seq[at + 1][0] <= time:
                at += 1
            column.append(seq[at][1])
        columns.append(column)
    if (got := outputs_hash(map("".join, zip(*columns)))) != design.outputs_sha256:
        raise WrongOutputs(f"{ours_vcd}: wrong outputs, with sha256 {got}")
    print(
        f"{ours_vcd.name}: {len(ours)} output bits match for {len(checked)} cycles",
        flush=True,
    )


def check_against_recording(
    ours_vcd: Path, recorded_vcd: Path, design: Design, edges: int
) -> None:
    """Every output bit has to change when the recording says."""
    # A limit on edges counts those of every clock, so a run can end early.
    start = UNCHECKED_CYCLES * 5 * design.period_ps
    until = (edges - UNCHECKED_CYCLES) * design.period_ps
    ours = changes(ours_vcd, None, start, until)
    recorded = changes(recorded_vcd, design.scope, start, until)
    wrong = [name for name in ours if ours[name] != recorded.get(name)]
    if wrong or not ours:
        for name in wrong[:3]:
            pairs = zip_longest(ours[name], recorded.get(name, []))
            got, expected = next(pair for pair in pairs if pair[0] != pair[1])
            print(f"{name}: first differs at (ps, value) {got}, recorded {expected}")
        raise WrongOutputs(
            f"{ours_vcd}: {len(wrong)} of {len(ours)} output bits are wrong: {wrong[:10]}"
        )
    count = sum(len(seq) - 1 for seq in ours.values())
    print(
        f"{ours_vcd.name}: {len(ours)} output bits match, with {count} changes",
        flush=True,
    )


def check_outputs(out: Path, data: Path, design: Design, edges: int) -> None:
    if design.outputs_sha256:
        check_against_hash(out, design, edges)
    else:
        check_against_recording(out, data / design.stimulus, design, edges)


class CommandFailed(Exception):
    """A command that exited with an error, with the end of its output."""


def command_output(cmd: list[str]) -> str:
    try:
        done = subprocess.run(
            cmd,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            timeout=TIMEOUT_S,
        )
    except subprocess.TimeoutExpired as e:
        raise CommandFailed(f"{' '.join(cmd)}\ntook over {TIMEOUT_S} s") from e
    if done.returncode != 0:
        raise CommandFailed(
            f"{' '.join(cmd)}\nfailed with {done.returncode}:\n{done.stdout[-3000:]}"
        )
    return done.stdout


def jacquard(
    binary: Path, design: Design, backend: str, data: Path, out: Path
) -> float | None:
    """µs per cycle, or None if this build doesn't log its speed."""
    log = command_output(
        [
            str(binary),
            "sim",
            str(data / design.netlist),
            str(data / design.stimulus),
            str(out),
            str(design.blocks),
        ]
        + ["--backend", backend, "--input-vcd-scope", "/".join(design.scope)]
        + ["--inputs-at-edge", "old", "--max-clock-edges", str(design.edges[backend])]
    )
    found = re.search(r"Simulated \d+ cycles in [\d.]+ s \(([\d.]+) us each\)", log)
    return float(found[1]) if found else None


def verilator(build: str, design: Design, data: Path) -> list[float]:
    """µs per cycle of three runs, after checking the outputs. `build` is a number of threads,
    or `rtl`."""
    cmd = [
        str(data / f"verilator-{build}"),
        str(data / design.stimulus),
        ".".join(design.scope),
        ",".join(design.clocks),
        "1000000",
        "1" if build == "rtl" else build,
    ]
    if design.outputs_sha256:
        log = command_output([*cmd, "rows"])
        rows = re.findall(r"^row ([01]+)$", log, re.MULTILINE)
        got = outputs_hash(rows[UNCHECKED_CYCLES:-UNCHECKED_CYCLES])
        right = got == design.outputs_sha256
    else:
        log = command_output([*cmd, "check"])
        found = re.search(r"check: \d+ of (\d+) output samples differ", log)
        # A cycle has two steps. Outputs can differ before reset.
        last = [int(step) for step in re.findall(r"last at step (\d+)", log)]
        right = (
            found is not None
            and found[1] != "0"
            and max(last, default=0) < (2 * UNCHECKED_CYCLES)
        )
    if not right:
        raise WrongOutputs(f"{cmd[0]}: wrong outputs\n{log[-1000:]}")
    times = []
    for _ in range(3):
        found = re.search(r"([\d.]+) us/eval", command_output(cmd))
        if not found:
            raise CommandFailed(f"{cmd[0]} didn't print its speed")
        # It evaluates both edges of a cycle, and prints the time for each.
        times.append(2 * float(found[1]))
    return times


def supports_options(binary: Path) -> bool:
    try:
        return "--inputs-at-edge" in command_output([str(binary), "sim", "--help"])
    except CommandFailed as e:
        print(e)
        return False


def time_backend(
    args: argparse.Namespace, design: Design, backend: str, baseline: Path | None
) -> tuple[list[float], list[float]]:
    """The times of this build, whose outputs are all checked, and of the baseline."""
    new: list[float] = []
    old: list[float] = []
    checked = args.data / f"checked-{backend}.vcd"
    checked.unlink(missing_ok=True)
    for _ in range(RUNS[backend]):
        out = args.data / f"out-{backend}.vcd"
        speed = jacquard(args.jacquard, design, backend, args.data, out)
        if speed is None:
            raise CommandFailed("this build doesn't log its speed")
        # Comparing with a file that passed is quicker than checking each one.
        if not (checked.exists() and filecmp.cmp(out, checked, shallow=False)):
            check_outputs(out, args.data, design, design.edges[backend])
            out.replace(checked)
        new.append(speed)
        if baseline:
            # This build may be the one that fixes it, so carry on without.
            try:
                out = args.data / "out-baseline.vcd"
                speed = jacquard(baseline, design, backend, args.data, out)
                if speed is not None:
                    old.append(speed)
            except CommandFailed as e:
                print(
                    f"::notice::main's build failed on {backend}, so there is no comparison"
                )
                print(e)
                baseline, old = None, []
    print(f"{backend}: new {new}, baseline {old}", flush=True)
    return new, old


def failure(name: str, design: Design, e: Exception, final: bool) -> dict[str, str]:
    """Report a failed attempt. Returns the result that stands if there's no other attempt."""
    kind = type(e).__name__
    level, what = ("error", "no valid result") if final else ("warning", "trying again")
    print(f"::{level} title={name} on {design.title}::{kind}, {what}\n{e}", flush=True)
    return {"error": kind}


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("design", choices=DESIGNS)
    parser.add_argument("data", type=Path)
    parser.add_argument("--jacquard", type=Path, required=True)
    parser.add_argument("--baseline", type=Path)
    parser.add_argument("--verilator", nargs="*", default=[])
    parser.add_argument(
        "--backends", nargs="*", default=["cpu", "gpu"], choices=["cpu", "gpu"]
    )
    parser.add_argument("--gpu", default="metal", choices=["cuda", "hip", "metal"])
    parser.add_argument("--machine", default=platform.machine())
    parser.add_argument("--runner", default="local")
    parser.add_argument("--commit", default="")
    parser.add_argument("--run", default="")
    parser.add_argument("--tools", nargs="*", default=[], metavar="NAME=VERSION")
    parser.add_argument("--json", type=Path)
    parser.add_argument("--summary", type=Path)
    args = parser.parse_args()
    # A command needs more than its bare name.
    args.data, args.jacquard = args.data.resolve(), args.jacquard.resolve()
    design = DESIGNS[args.design]

    baseline = args.baseline and args.baseline.resolve()
    if baseline and not supports_options(baseline):
        print(
            "::notice::main's build can't run this benchmark, so there is no comparison"
        )
        baseline = None

    # Published histories keep these names, so don't change them.
    cpu = {"x86_64": "cpu-x64", "aarch64": "cpu-arm64", "arm64": "cpu-arm64"}
    names = {"gpu": args.gpu, "cpu": cpu.get(platform.machine(), "cpu")}
    results: dict[str, dict] = {}
    against: dict[str, str] = {}
    for backend in args.backends:
        name = names[backend]
        for attempts_left in reversed(range(1 + RETRIES.get(name, 0))):
            try:
                new, old = time_backend(args, design, backend, baseline)
                break
            except (WrongOutputs, CommandFailed) as e:
                results[name] = failure(name, design, e, final=not attempts_left)
        else:
            continue
        results[name] = {"runs": new}
        if old:
            best, was = min(new), min(old)
            percent = 100 * (best / was - 1)
            against[name] = f"{percent:+.1f}%"
            if percent > SLOWER_PERCENT:
                against[name] += " ⚠️"
                print(
                    f"::warning title=Slower on {design.title}::{name}: "
                    f"{best:.2f} µs per cycle, {percent:.0f}% slower than main's {was:.2f}"
                )
    for build in args.verilator:
        if build == "rtl" and not design.rtl:
            continue
        name = f"verilator-{build}"
        try:
            results[name] = {"runs": verilator(build, design, args.data)}
        except (WrongOutputs, CommandFailed) as e:
            results[name] = failure(name, design, e, final=True)

    lines = [f"| {design.title} | µs per cycle | Against `main` |", "|---|---|---|"]
    for name, result in results.items():
        # The fastest run is the one that the rest of the machine disturbed least.
        speed = f"{min(result['runs']):.2f}" if "runs" in result else "no valid result"
        lines.append(f"| {name} | {speed} | {against.get(name, 'n/a')} |")
    table = "\n".join(lines) + "\n"
    print(table)
    if args.summary:
        with args.summary.open("a") as f:
            f.write(f"## {design.title} benchmark, {args.machine}\n\n{table}\n")
    if args.json:
        entry = {
            "commit": args.commit,
            "run": args.run,
            "date": datetime.datetime.now(datetime.timezone.utc).date().isoformat(),
            "runner": args.runner,
            "machine": args.machine,
            "tools": dict(tool.split("=", 1) for tool in args.tools),
            "gates": design.gates,
            # µs per cycle of every run, or why there is no valid result.
            "results": results,
        }
        args.json.write_text(json.dumps(entry) + "\n")
    if any("error" in result for result in results.values()):
        sys.exit("some gave no valid result")


if __name__ == "__main__":
    try:
        main()
    except CommandFailed as e:
        sys.exit(str(e))
