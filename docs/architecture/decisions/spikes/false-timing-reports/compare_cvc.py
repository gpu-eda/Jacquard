#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.10"
# ///
"""Compare the D-pin changes that CVC logged with the arrivals of the value-aware walk.

Usage: compare_cvc.py <dpins.log> <arrivals.tsv> <last cycle>
"""

import sys
from pathlib import Path

PERIOD, FIRST_RISE = 40_000, 20_000
log, arrivals = Path(sys.argv[1]), Path(sys.argv[2])
end, tolerance = int(sys.argv[3]), 5

last: dict[tuple[int, str], int] = {}
for line in log.read_text().splitlines():
    time, flop, _ = line.split()
    edge, after = divmod(int(time) - FIRST_RISE, PERIOD)
    key = (edge + 1, flop)  # the capture edge, one period after the launch
    last[key] = after

model = {}
for line in arrivals.read_text().splitlines()[1:]:
    cycle, flop, static, safe, settled = line.split("\t")
    if 15 <= int(cycle) <= end:
        model[int(cycle), flop] = (
            int(static),
            int(safe),
            None if settled == "-" else int(settled),
        )
seen = {k: v for k, v in last.items() if 15 <= k[0] <= end}
flops = {f for _, f in model}
print(
    f"cycles 15 to {end}: D changed in CVC {len(seen)} times, in the model it could {len(model)} times"
)
both = [k for k in seen if k in model]
missed = [k for k in seen if k not in model and k[1] in flops]
print(
    f"in both {len(both)}, changed in CVC although the model says steady {len(missed)}"
)


def show(what: str, diffs: list[int]) -> None:
    diffs.sort()
    n = len(diffs)
    print(
        f"{what}: n {n} min {diffs[0]} p10 {diffs[n // 10]} median {diffs[n // 2]} p90 {diffs[n * 9 // 10]} max {diffs[-1]}"
    )


show("static minus CVC, ps", [model[k][0] - seen[k] for k in both])
show("glitch-safe minus CVC, ps", [model[k][1] - seen[k] for k in both])
later = [k for k in both if seen[k] > model[k][1] + tolerance]
print(
    f"CVC later than glitch-safe by more than {tolerance} ps: {len(later)} {sorted(later)[:5]}"
)
settling = [k for k in both if model[k][2] is not None]
show("settled minus CVC, ps", [model[k][2] - seen[k] for k in settling])
glitch = [k for k in both if model[k][2] is None]
print(
    f"glitches that settle back, in CVC: {len(glitch)}; latest {max((seen[k] for k in glitch), default=0)} ps"
)
print(
    f"latest change in CVC {max(seen[k] for k in both)} ps, glitch-safe {max(m[1] for m in model.values())} ps, static {max(m[0] for m in model.values())} ps"
)
for limit in (6_000, 8_000, 10_000):
    print(
        f"later than {limit} ps: CVC {sum(seen[k] > limit for k in both)}, "
        f"settled {sum((m[2] or 0) > limit for m in model.values())}, "
        f"glitch-safe {sum(m[1] > limit for m in model.values())}, static {sum(m[0] > limit for m in model.values())}"
    )
