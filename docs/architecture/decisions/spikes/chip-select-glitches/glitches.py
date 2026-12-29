#!/usr/bin/env python3
"""Pulses in a replay log, per corner and step, after checking settled values with the recording.

python3 glitches.py STEPS.json LOG...
"""

import json
import sys
from collections import defaultdict
from pathlib import Path

data = json.loads(Path(sys.argv[1]).read_text())
st = data["steps"]
obs = data["obs"]
ix = {
    "csn_psram": obs.index("bidir_CORE2PAD[33]"),
    "csn_flash": obs.index("bidir_CORE2PAD[39]"),
    "sck": obs.index("bidir_CORE2PAD[34]"),
}
for log in map(Path, sys.argv[2:]):
    ev, settled = defaultdict(list), 0
    for line in log.read_text().splitlines():
        p = line.split()
        if p[:1] == ["E"]:
            ev[int(p[1]), p[2]].append((float(p[4]), p[3]))
        elif p[:1] == ["S"]:
            oa = st[int(p[1])][3]
            assert p[2:4] == [oa[ix["csn_psram"]], oa[ix["csn_flash"]]], (log, line)
        elif p[:1] == ["F"]:
            ob = st[int(p[1])][4]
            assert p[2:5] == [ob[ix[k]] for k in ix], (log, line, ob)
            settled += 1
    assert settled == len(st), (log, settled)
    print(f"== {log.parent.name}: all {settled} steps settle to the recorded values")
    for n, (a, b, cnt, oa, ob, _) in enumerate(st):
        for k in ("csn_psram", "csn_flash", "sck"):
            need = oa[ix[k]] != ob[ix[k]]
            for lvl in ("core", "pad"):
                e = ev[n, f"{lvl}_{k}"]
                if len(e) > need:
                    print(
                        f"  step {n:2} x{cnt:<6} {lvl}_{k} {oa[ix[k]]}->{ob[ix[k]]}: "
                        + " ".join(f"{v}@{t:.2f}" for t, v in e)
                        + f"  sck {oa[ix['sck']]}->{ob[ix['sck']]} at "
                        + ",".join(f"{t:.2f}" for t, _ in ev[n, f"{lvl}_sck"])
                    )
