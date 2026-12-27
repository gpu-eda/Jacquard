# SPDX-License-Identifier: Apache-2.0
#
# Compare a derived_clock_crossing cosim run with the Icarus reference in
# expected/edges.txt: the outputs just before each rising edge of clk, from the
# release of reset. The reference is the same for every reset length.
#
# Usage: python3 check.py <output.vcd> <reset_cycles>
import sys
from pathlib import Path

HALF_PERIOD_PS = 7812
VECTORS = {"fast", "on_rise", "on_fall", "on_rise_n", "on_rise4", "back"}


def parse_vcd(path):
    """Return {net name: symbol}, {time: {symbol: value}} in file order."""
    names, changes, now = {}, {}, 0
    for line in Path(path).read_text().splitlines():
        parts = line.split()
        if line.startswith("$var"):
            names["".join(parts[4:-1])] = parts[3]
        elif line.startswith("#"):
            now = int(line[1:])
        elif line and line[0] in "01x":
            changes.setdefault(now, {})[line[1:]] = line[0]
    return names, changes


def main():
    vcd, reset_cycles = sys.argv[1], int(sys.argv[2])
    names, changes = parse_vcd(vcd)
    reference = Path(__file__).with_name("expected") / "edges.txt"
    header, *rows = [line.split() for line in reference.read_text().splitlines()]
    times = sorted(changes)

    state, i, failures = {}, 0, 0
    for n, want in enumerate(rows):
        # Reset ends on a falling edge, and each row belongs to the rising edge
        # after it. Cosim computes that edge's outputs from the flop values
        # before the edge, which is what the reference recorded.
        rising = (2 * (reset_cycles + n) + 1) * HALF_PERIOD_PS
        while i < len(times) and times[i] <= rising:
            state.update(changes[times[i]])
            i += 1
        got = []
        for name in header:
            if name in VECTORS:
                bits = [state.get(names[f"{name}[{b}]"], "x") for b in (2, 1, 0)]
                got.append("x" if "x" in bits else str(int("".join(bits), 2)))
            else:
                got.append(state.get(names[name], "x"))
        if got != want:
            failures += 1
            print(f"cycle {n}: got {' '.join(got)}, want {' '.join(want)}")
    if failures:
        print(f"FAIL: {failures} of {len(rows)} cycles differ")
        return 1
    print(f"PASS: {len(rows)} cycles match the reference")
    return 0


if __name__ == "__main__":
    sys.exit(main())
