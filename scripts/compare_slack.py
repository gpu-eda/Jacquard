# /// script
# requires-python = ">=3.10"
# dependencies = []
# ///
"""Compare Jacquard's slack for each flop with OpenSTA's.

    cargo run -r --example flop_slack -- NETLIST TOP IR PERIOD_PS > jacquard.tsv
    sta -exit scripts/opensta_slack.tcl     # writes opensta.tsv; see its header
    uv run scripts/compare_slack.py jacquard.tsv opensta.tsv --setup-tolerance 5

Fails if Jacquard has more slack than OpenSTA anywhere, or no slack for a flop
that OpenSTA checks, because either could hide a violation. Fails too if it has
less slack by more than the tolerance.
"""

from __future__ import annotations

import argparse
import statistics
import sys
from pathlib import Path

Slacks = dict[str, tuple[float, float]]


def read(path: Path, pins: bool) -> Slacks:
    """Setup and hold slack by flop. OpenSTA lists pins, so keep the worst of a flop's."""
    slacks: Slacks = {}
    for line in path.read_text().splitlines():
        name, setup, hold = line.split("\t")
        if pins:
            name = name.rpartition("/")[0]
        old = slacks.get(name, (float("inf"), float("inf")))
        slacks[name] = (min(old[0], float(setup)), min(old[1], float(hold)))
    return slacks


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.partition("\n")[0])
    parser.add_argument("jacquard", type=Path)
    parser.add_argument("opensta", type=Path)
    parser.add_argument("--setup-tolerance", type=float, default=5, metavar="PS")
    parser.add_argument("--hold-tolerance", type=float, default=5, metavar="PS")
    parser.add_argument("--ignore", action="append", default=[], metavar="FLOP")
    args = parser.parse_args()

    ours = read(args.jacquard, pins=False)
    theirs = read(args.opensta, pins=True)
    for flop in args.ignore:
        theirs.pop(flop, None)
    names = sorted(ours.keys() & theirs.keys())
    print(f"{len(names)} flops compared, of {len(ours)} in Jacquard and {len(theirs)} in OpenSTA")
    if not names:
        print("ERROR: no flops to compare")
        return 1
    unchecked = sorted(theirs.keys() - ours.keys())
    if unchecked:
        print(f"ERROR: {len(unchecked)} flops have no slack in Jacquard: {unchecked[:20]}")
    failed = bool(unchecked)

    tolerances = (args.setup_tolerance, args.hold_tolerance)
    for i, (check, tolerance) in enumerate(zip(("setup", "hold"), tolerances)):
        # A flop fed only from the opposite clock edge has no hold check in Jacquard.
        checked = [n for n in names if ours[n][i] != float("inf")]
        differences = {n: ours[n][i] - theirs[n][i] for n in checked}
        if not differences:
            print(f"ERROR: Jacquard has no {check} slack at all")
            return 1
        worst = min(differences, key=differences.__getitem__)
        most = max(differences, key=differences.__getitem__)
        # Both tools round to about a picosecond, so 0 can fall either way.
        missed = [n for n in names if theirs[n][i] < -1 and ours[n][i] >= 0]
        extra = [n for n in names if ours[n][i] < 0 and theirs[n][i] >= 0]
        print(
            f"{check}, {len(checked)} flops: {sum(ours[n][i] < 0 for n in names)} fail in Jacquard, "
            f"{sum(theirs[n][i] < 0 for n in names)} in OpenSTA, "
            f"{len(missed)} missed, {len(extra)} extra. Jacquard minus OpenSTA: "
            f"median {statistics.median(differences.values()):.1f} ps, "
            f"{differences[worst]:.1f} ({worst}) to {differences[most]:.1f} ({most})"
        )
        if missed or differences[most] > 1 or differences[worst] < -tolerance:
            print(f"ERROR: {check} slack is outside -{tolerance:g} to 1 ps of OpenSTA's")
            failed = True
    return int(failed)


if __name__ == "__main__":
    sys.exit(main())
