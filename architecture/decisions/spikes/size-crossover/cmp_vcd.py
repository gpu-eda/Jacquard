"""Compare Jacquard's output VCD with the outputs recorded in a stimulus VCD.

Usage: uv run cmp_vcd.py <jacquard.vcd> <recorded.vcd> <scope, e.g. TOP.a.b>

Compares each bit's sequence of values, not the times. Up to two values at the
start may differ, before reset, and one at the end.
"""

import sys
from pathlib import Path


def load(path: str, scope: list[str] | None, tmax: float) -> tuple[dict[str, list[str]], int]:
    """Each bit's sequence of known, distinct values up to `tmax`, and the last time."""
    ids: dict[str, list[tuple[str, int]]] = {}
    values: dict[str, list[str]] = {}
    here: list[str] = []
    time = 0
    with Path(path).open() as f:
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
                if int(line[1:]) > tmax:
                    break
                time = int(line[1:])
                continue
            bits, name_id = line[1:].split() if line[0] == "b" else (line[0], line[1:])
            for name, width in ids.get(name_id, ()):
                for k, bit in enumerate(reversed(bits.rjust(width, "0"))):
                    seq = values.setdefault(name if width == 1 else f"{name}[{k}]", [])
                    if bit in "01" and (not seq or seq[-1] != bit):
                        seq.append(bit)
    return values, time


def same(a: list[str], b: list[str]) -> bool:
    for i in range(min(3, len(a) + 1)):
        for j in range(min(3, len(b) + 1)):
            x, y = a[i:], b[j:]
            n = min(len(x), len(y))
            if abs(len(x) - len(y)) <= 1 and x[:n] == y[:n]:
                return True
    return False


ours, last = load(sys.argv[1], None, float("inf"))
recorded, _ = load(sys.argv[2], sys.argv[3].split("."), last)
missing = sorted(set(ours) - set(recorded))
bad = [n for n in ours if n in recorded and not same(ours[n], recorded[n])]
changes = sum(len(v) for v in ours.values())
print(f"{len(ours)} bits, {changes} values, up to time {last}")
print(f"differ: {bad or 'none'}  not recorded: {missing or 'none'}")
sys.exit(bool(bad or missing))
