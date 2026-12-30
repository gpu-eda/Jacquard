#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Time Jacquard on Rocket, check its outputs, and compare it with another build.

Usage: python3 run.py <dir from prepare.py> --jacquard <binary> [--baseline <binary>]
           [--verilator 1 4] [--backends cpu gpu] [--json out.json] [--summary out.md]

Runs of the two binaries alternate, so that a machine that speeds up or slows down
affects both. Wrong outputs fail the run. A slowdown only gives a warning.
"""

import argparse
import json
import platform
import re
import subprocess
import sys
from itertools import zip_longest
from pathlib import Path

SCOPE = ["TOP", "TestDriver", "testHarness", "chiptop0"]
CLOCKS = "clock_uncore,serial_tl_0_clock_in,jtag_TCK"
# Runs of each binary. A GPU run spends most of its time on partitioning.
RUNS = {"cpu": 10, "gpu": 2}
# Rising edges to simulate. The GPU takes over 100 times as long for each.
EDGES = {"cpu": 50_000, "gpu": 20_000}
NAMES = {"cpu": "Jacquard, CPU backend, 1 thread", "gpu": "Jacquard, GPU"}
# One build's runs vary by up to 60% on GitHub's Macs, and the fastest of 10 by under 20%.
SLOWER_PERCENT = 20
PERIOD_PS = 2_000
# Reset ends at 777,700 ps.
AFTER_RESET_PS = 1_000_000


def changes(
    path: Path, scope: list[str] | None, until: float
) -> dict[str, list[tuple[int, str]]]:
    """When each bit changes after reset, up to `until`, starting with its value then."""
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
            elif p[0] == "$var" and scope in (None, here):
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
                    if time <= AFTER_RESET_PS:
                        seq[:] = [(AFTER_RESET_PS, bit)]
                    elif seq and seq[-1][0] == time:
                        # A bit can change twice at one time. Only the last value counts.
                        seq.pop()
                        if not seq or seq[-1][1] != bit:
                            seq.append((time, bit))
                    else:
                        seq.append((time, bit))
    return seen


def check_outputs(ours_vcd: Path, recorded_vcd: Path, edges: int) -> None:
    """Every output bit has to change when the recording says."""
    # The limit counts the JTAG clock's 41 edges too, so a run ends that much earlier.
    until = (edges - 100) * PERIOD_PS
    ours = changes(ours_vcd, None, until)
    recorded = changes(recorded_vcd, SCOPE, until)
    wrong = [name for name in ours if ours[name] != recorded.get(name)]
    if wrong or not ours:
        for name in wrong[:3]:
            pairs = zip_longest(ours[name], recorded.get(name, []))
            got, expected = next(pair for pair in pairs if pair[0] != pair[1])
            print(f"{name}: first differs at (ps, value) {got}, recorded {expected}")
        sys.exit(
            f"{ours_vcd}: {len(wrong)} of {len(ours)} output bits are wrong: {wrong[:10]}"
        )
    count = sum(len(seq) - 1 for seq in ours.values())
    print(
        f"{ours_vcd.name}: {len(ours)} output bits match, with {count} changes",
        flush=True,
    )


class CommandFailed(Exception):
    """A command that exited with an error, with the end of its output."""


def command_output(cmd: list[str]) -> str:
    done = subprocess.run(
        cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True
    )
    if done.returncode != 0:
        raise CommandFailed(
            f"{' '.join(cmd)}\nfailed with {done.returncode}:\n{done.stdout[-3000:]}"
        )
    return done.stdout


def jacquard(binary: Path, backend: str, data: Path, out: Path) -> float | None:
    """µs per cycle, or None if this build doesn't log its speed."""
    log = command_output(
        [
            str(binary),
            "sim",
            str(data / "rocketAIG.gv"),
            str(data / "rocket.vcd"),
            str(out),
            "64",
        ]
        + ["--backend", backend, "--input-vcd-scope", "/".join(SCOPE)]
        + ["--inputs-at-edge", "old", "--max-clock-edges", str(EDGES[backend])]
    )
    found = re.search(r"Simulated \d+ cycles in [\d.]+ s \(([\d.]+) us each\)", log)
    return float(found[1]) if found else None


def verilator(threads: int, data: Path) -> float:
    cmd = [
        str(data / f"verilator-{threads}"),
        str(data / "rocket.vcd"),
        ".".join(SCOPE),
        CLOCKS,
    ]
    log = command_output([*cmd, "1000000", str(threads)])
    # It evaluates both edges of a cycle, and prints the time for each.
    return 2 * float(re.search(r"([\d.]+) us/eval", log)[1])


def supports_options(binary: Path) -> bool:
    try:
        return "--inputs-at-edge" in command_output([str(binary), "sim", "--help"])
    except CommandFailed as e:
        print(e)
        return False


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("data", type=Path)
    parser.add_argument("--jacquard", type=Path, required=True)
    parser.add_argument("--baseline", type=Path)
    parser.add_argument("--verilator", type=int, nargs="*", default=[])
    parser.add_argument(
        "--backends", nargs="*", default=["cpu", "gpu"], choices=["cpu", "gpu"]
    )
    parser.add_argument("--machine", default=platform.machine())
    parser.add_argument("--commit", default="")
    parser.add_argument("--json", type=Path)
    parser.add_argument("--summary", type=Path)
    args = parser.parse_args()

    baseline = args.baseline
    if baseline and not supports_options(baseline):
        print(
            "::notice::main's build can't run this benchmark, so there is no comparison"
        )
        baseline = None

    results: dict[str, float] = {}
    rows = []
    for backend in args.backends:
        new: list[float] = []
        old: list[float | None] = []
        compare = baseline
        for run in range(RUNS[backend]):
            out = args.data / f"out-{backend}.vcd"
            speed = jacquard(args.jacquard, backend, args.data, out)
            assert speed is not None, "this build doesn't log its speed"
            new.append(speed)
            if run == 0:
                check_outputs(out, args.data / "rocket.vcd", EDGES[backend])
            if compare:
                # This build may be the one that fixes it, so carry on without.
                try:
                    out = args.data / "out-baseline.vcd"
                    old.append(jacquard(compare, backend, args.data, out))
                except CommandFailed as e:
                    print(
                        f"::notice::main's build failed on {backend}, so there is no comparison"
                    )
                    print(e)
                    compare, old = None, []
        print(f"{backend}: new {new}, baseline {old}", flush=True)
        # The fastest run is the one that the rest of the machine disturbed least.
        best = results[NAMES[backend]] = min(new)
        change = ""
        known = [speed for speed in old if speed is not None]
        if known:
            percent = 100 * (best / min(known) - 1)
            change = f"{percent:+.1f}%"
            if percent > SLOWER_PERCENT:
                change += " ⚠️"
                was = min(known)
                print(
                    f"::warning title=Slower on Rocket::{NAMES[backend]}: "
                    f"{best:.2f} µs per cycle, {percent:.0f}% slower than main's {was:.2f}"
                )
        rows.append((NAMES[backend], best, change))
    for threads in args.verilator:
        best = min(verilator(threads, args.data) for _ in range(3))
        name = f"Verilator, {threads} thread{'s' if threads > 1 else ''}"
        results[name] = best
        rows.append((name, best, ""))

    lines = ["| Rocket | µs per cycle | Against `main` |", "|---|---|---|"]
    lines += [
        f"| {name} | {speed:.2f} | {change or 'n/a'} |" for name, speed, change in rows
    ]
    table = "\n".join(lines) + "\n"
    print(table)
    if args.summary:
        with args.summary.open("a") as f:
            f.write(f"## Rocket benchmark, {args.machine}\n\n{table}\n")
    if args.json:
        entry = {
            "commit": args.commit,
            "machine": args.machine,
            "us_per_cycle": results,
        }
        args.json.write_text(json.dumps(entry) + "\n")


if __name__ == "__main__":
    try:
        main()
    except CommandFailed as e:
        sys.exit(str(e))
