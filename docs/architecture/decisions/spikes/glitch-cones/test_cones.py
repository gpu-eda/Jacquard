#!/usr/bin/env python3
"""Check cones.py and activity.py against known.v: python3 test_cones.py SKY130_LIBERTY"""

import json
import subprocess
import sys
import tempfile
from pathlib import Path

from cones import analyse, load

pins, direct, cones = analyse(load(Path(__file__).with_name("known.v"), "known", [sys.argv[1]]))

# root net: (pins, logic gates, logic depth, sources, reconvergent, any mixed polarity)
EXPECTED = {
    "gen": ({"icg_enable (icg)": 1}, 1, 1, {"flop fa", "flop fb"}, False, False),
    "pclk": ({"clock (flop)": 1}, 1, 1, {"input clk", "flop fc"}, False, False),
    "r5": ({"async (flop)": 3}, 1, 1, {"input rst_n", "flop fa"}, False, False),
    "r6": ({"async (flop)": 1}, 3, 2, {"flop fa", "flop fb", "flop fc"}, True, True),
    "r7": ({"async (flop)": 1}, 3, 2, {"flop fa", "flop fb", "flop fc"}, True, False),
    "r9": ({"async (flop)": 1}, 1, 1, {"ram ram[3]", "input rst_n"}, False, False),
    "r10": ({"async (flop)": 1}, 1, 1, {"flop fd"}, True, True),
    "le": ({"clock (latch)": 1}, 1, 1, {"flop fa", "flop fb", "flop fc"}, False, True),
}
found = {
    root: (dict(c["pins"]), c["logic_gates"], c["depth_logic"],
           {f"{s['kind']} {s['name']}" for s in c["sources"]}, c["reconvergent"],
           any(s["both_polarities"] for s in c["sources"]))
    for root, c in cones.items()
}
for root in sorted(EXPECTED.keys() | found.keys()):
    assert found.get(root) == EXPECTED.get(root), (root, found.get(root), EXPECTED.get(root))
assert dict(direct["clock"]) == {"input clk": 17, "flop fdiv": 1, "icg icg": 1}, direct["clock"]
assert dict(direct["async"]) == {"input rst_n": 5}, direct["async"]
assert pins["async", "tied"] == 2 and pins["async", "through a tied gate"] == 1, pins
print(f"ok: {len(EXPECTED)} cones and {sum(sum(d.values()) for d in direct.values())} direct pins")

# Cycle 1 changes `a` alone, which reconverges in r6. Cycle 2 changes a and b, cycle 3
# only b. One change of `a` can evaluate g6a and g6b once and g6 twice, and one of `b`
# g6a and g6 once each, so the two candidate cycles cost at most 4 + (4 + 2).
VCD = """$timescale 1ps $end
$var wire 1 ! a $end\n$var wire 1 " b $end\n$var wire 1 # c $end\n$var wire 1 $ r6 $end
$enddefinitions $end
#0\n0!\n0"\n0#\n0$\n#10\n1!\n1$\n#20\n0!\n1"\n0$\n#30\n0"\n#50
"""
with tempfile.TemporaryDirectory() as tmp:
    cone_file, vcd = Path(tmp, "cones.json"), Path(tmp, "run.vcd")
    cone_file.write_text(json.dumps({"combinational_cells": 1, "cones": [cones["r6"]]}))
    vcd.write_text(VCD)
    text = subprocess.run(
        [sys.executable, Path(__file__).with_name("activity.py"), cone_file, vcd, "--period-ps", "10"],
        check=True, capture_output=True, text=True).stdout
counts = {line[:26].strip(): line[26:].split()[0] for line in text.splitlines() if "%" in line}
assert counts == {"any source changes": "3", "two or more change": "1", "one, reconvergent": "1",
                  "root changes": "2"}, text
assert "evaluations at most 10," in text, text
print("ok: activity counts")
