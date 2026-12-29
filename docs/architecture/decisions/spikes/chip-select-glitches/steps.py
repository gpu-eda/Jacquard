#!/usr/bin/env python3
"""Reduce a recording of a cone's source flops to the distinct steps they take.

    python3 steps.py RUN.vcd TRACE.txt STEPS.json

TRACE.txt is the file given to --trace-signals. A step is the sources' values before and after
one edge. Nets outside `psram_u` are recorded with each step, to check the replay against.
"""

import json
import sys
from collections import Counter
from pathlib import Path

vcd, trace, out = map(Path, sys.argv[1:])
want = [line.strip() for line in trace.read_text().splitlines() if line.strip()]
sources = [n for n in want if "psram_u" in n]
observed = [n for n in want if n not in sources]
codes, now, batch = {}, {}, {}
steps, seen_as, first = Counter(), {}, {}


def end_of_time(t):
    """Count the step made by the changes collected at time t."""
    new = now | batch
    if batch and len(now) == len(want):
        step = tuple("".join(v[n] for n in sources) for v in (now, new))
        if step[0] != step[1]:
            steps[step] += 1
            seen_as.setdefault(
                step, tuple("".join(v[n] for n in observed) for v in (now, new))
            )
            first.setdefault(step, t)
    now.update(batch)
    batch.clear()


time = 0
with vcd.open() as f:
    for line in f:
        t = line.split()
        if t and t[0] == "$var":
            name = "".join(t[4 : t.index("$end")]).lstrip("\\")
            if name in want:
                codes[t[3]] = name
        elif t and t[0] == "$enddefinitions":
            break
    assert set(codes.values()) == set(want), set(want) - set(codes.values())
    for line in f:
        if line[0] == "#":
            end_of_time(time)
            time = int(line[1:])
        elif line[0] in "01xz" and (name := codes.get(line[1:].strip())):
            batch[name] = line[0]
end_of_time(time)
rows = [[*step, n, *seen_as[step], first[step]] for step, n in steps.most_common()]
out.write_text(json.dumps({"src": sources, "obs": observed, "steps": rows}, indent=0))
print(
    f"{len(steps)} distinct steps, {sum(steps.values())} in all, over {time / 1e9:.1f} ms"
)
