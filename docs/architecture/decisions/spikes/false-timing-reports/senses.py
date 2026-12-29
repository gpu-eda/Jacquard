#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.10"
# ///
"""Print `cell<TAB>from<TAB>to<TAB>sense` for every delay arc of a Liberty file.

The sense is `p` (positive unate), `n` (negative unate) or `b` (both). An arc pair
that appears with different senses under different conditions counts as `b`.
"""

import re
import sys
from pathlib import Path

SENSES = {"positive_unate": "p", "negative_unate": "n", "non_unate": "b"}
TOKEN = re.compile(
    r'(\w+)\s*\(([^)]*)\)\s*\{|(timing_sense|related_pin|timing_type)\s*:\s*"?([^";]*)"?\s*;|([{}])'
)


def main() -> None:
    arcs: dict[tuple[str, str, str], str] = {}
    stack: list[tuple[str, str]] = []
    timing: dict[str, str] = {}
    for m in TOKEN.finditer(Path(sys.argv[1]).read_text()):
        if m[1]:
            stack.append((m[1], m[2].strip().strip('"')))
            if m[1] == "timing":
                timing = {}
        elif m[3]:
            if stack and stack[-1][0] == "timing":
                timing[m[3]] = m[4].strip()
        elif m[5] == "{":
            stack.append(("?", ""))
        else:
            kind, _ = stack.pop()
            if kind != "timing" or "timing_sense" not in timing:
                continue
            names = dict(stack)
            sense = SENSES[timing["timing_sense"]]
            for related in timing["related_pin"].split():
                key = (names["cell"], related, names["pin"])
                if arcs.setdefault(key, sense) != sense:
                    arcs[key] = "b"
    for key, sense in sorted(arcs.items()):
        print(*key, sense, sep="\t")


main()
