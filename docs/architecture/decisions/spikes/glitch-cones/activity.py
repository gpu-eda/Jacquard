#!/usr/bin/env python3
"""Count the cycles in which a cone from cones.py could glitch.

    python3 activity.py CONES.json RUN.vcd --period-ps N [--skip-cycles N] [--shift-ps N]

A cycle is a candidate if two or more sources change in it, or if one source with
reconvergent paths does. RUN.vcd must hold the nets that `cones.py --trace` lists.
Cycles before the skip are left out of every count.
"""

import argparse
import json
from collections import Counter, defaultdict
from pathlib import Path


def read_vcd(path, wanted):
    """{net: [(time, value)]} for the wanted nets, and the last time in the file."""
    codes, changes, time = defaultdict(list), {n: [] for n in wanted}, 0
    unit = None
    with open(path) as f:
        for line in f:
            t = line.split()
            if not t:
                continue
            if t[0] == "$timescale":
                unit = line
                while "$end" not in unit:
                    unit += next(f)
            if t[0] == "$var":
                # The bit select can be glued to the name or stand on its own.
                name = "".join(t[4:t.index("$end")]).lstrip("\\")
                if name in changes:
                    assert t[2] == "1", line
                    codes[t[3]].append(name)
            elif t[0] == "$enddefinitions":
                break
        for line in f:
            head = line[0]
            if head == "#":
                time = int(line[1:])
            elif head in "01xzXZ":
                for name in codes.get(line[1:].strip(), ()):
                    seen = changes[name]
                    if not seen or seen[-1][1] != head:
                        seen.append((time, head))
    assert "1ps" in unit.replace(" ", "").replace("\n", ""), unit
    return changes, time


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("cones")
    ap.add_argument("vcd")
    ap.add_argument("--period-ps", type=int, required=True)
    ap.add_argument("--skip-cycles", type=int, default=0)
    ap.add_argument("--shift-ps", type=int, default=0,
                    help="move the cycle boundary, so that one clock edge isn't split")
    args = ap.parse_args()
    data = json.loads(Path(args.cones).read_text())
    cones = data["cones"]
    wanted = {n for c in cones for s in c["sources"] for n in s["nets"]} | {c["root"] for c in cones}
    changes, end = read_vcd(args.vcd, wanted)
    missing = sorted(n for n, c in changes.items() if not c)
    assert not missing, f"not in the VCD: {missing}"

    def cycles(net):
        """Cycles in which the net changes. Its first value isn't a change."""
        return Counter(c for t, _ in changes[net][1:]
                       if (c := (t + args.shift_ps) // args.period_ps) >= args.skip_cycles)

    total = end // args.period_ps - args.skip_cycles
    print(f"{total} cycles of {args.period_ps} ps, after skipping {args.skip_cycles}")
    all_evaluations = 0
    for cone in cones:
        changed = defaultdict(list)  # cycle -> sources
        for s in cone["sources"]:
            hit = set().union(*(cycles(n) for n in s["nets"]))
            print(f"  {s['kind']} {s['nets'][0]}: changes in {len(hit)} cycles")
            for c in hit:
                changed[c].append(s)
        several = [c for c, s in changed.items() if len(s) > 1]
        alone = [c for c, s in changed.items() if len(s) == 1]
        reconvergent = [c for c in alone if changed[c][0]["paths"] > 1]
        mixed = [c for c in reconvergent if changed[c][0]["both_polarities"]]
        candidates = several + reconvergent
        evaluations = sum(s["evaluations"] for c in candidates for s in changed[c])
        all_evaluations += evaluations
        root = cycles(cone["root"])
        still = sum(c not in root for c in candidates)
        print(f"cone {cone['root']} ({cone['cells']} cells, {dict(cone['pins'])}):\n"
              f"  any source changes      {len(changed):8}  {len(changed) / total:.4%}\n"
              f"  two or more change      {len(several):8}  {len(several) / total:.4%}\n"
              f"  one, reconvergent       {len(reconvergent):8}  {len(reconvergent) / total:.4%}"
              f"  ({len(mixed)} in both polarities)\n"
              f"  candidates, root settles to its old value {still}\n"
              f"  root changes            {len(root):8}  {len(root) / total:.4%}\n"
              f"  evaluations at most {evaluations}, {evaluations / total:.4f} per cycle")
    gates = data["combinational_cells"]
    print(f"all cones: {all_evaluations / total:.4f} evaluations per cycle at most; "
          f"the design has {gates} combinational cells, ratio {all_evaluations / total / gates:.2e}")


if __name__ == "__main__":
    main()
