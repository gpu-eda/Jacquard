# SPDX-License-Identifier: Apache-2.0
"""Check that `dump-paths --json` has the slack that `flop_slack` gives for every flop, and that
each path adds up to its slack.

Usage: check_worst_paths.py <dump-paths JSON> <flop_slack output>
"""

import json
import sys
from pathlib import Path

from compare_slack import read

# Each printed time is rounded to a picosecond, and slack is rounded down.
ROUNDING_PS = 2


def adds_up(kind: str, path: dict) -> bool:
    arrival = path["steps"][-1]["arrival_ps"]
    margin = path["time_ps"] + path["clock_arrival_ps"] - arrival
    slack = (margin if kind == "setup" else -margin) - path["constraint_ps"]
    return abs(slack - path["slack_ps"]) <= ROUNDING_PS


def main() -> int:
    paths = json.loads(Path(sys.argv[1]).read_text())
    slacks = read(Path(sys.argv[2]), pins=False)
    failed = False
    for column, kind in enumerate(("setup", "hold")):
        expected = {
            flop: slack[column] for flop, slack in slacks.items() if slack[column] != float("inf")
        }
        found = {path["flop"]: path["slack_ps"] for path in paths[kind]}
        wrong = [path["flop"] for path in paths[kind] if not adds_up(kind, path)]
        print(
            f"{kind}: {len(found)} paths, same slacks: {found == expected}, don't add up: {wrong[:5]}"
        )
        failed |= found != expected or not expected or bool(wrong)
    return int(failed)


if __name__ == "__main__":
    sys.exit(main())
