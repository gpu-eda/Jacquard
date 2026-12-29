#!/usr/bin/env bash
# Second opinion on cones.py's pin counts, from Yosys's parser and constant folding.
#   crosscheck.sh NETLIST TOP LIBERTY [BLACKBOX.v ...]
# Prints how many flop clock and async set/reset pins reach each kind of driver
# once buffers, inverters and ties are gone.
set -euo pipefail
netlist=$1 top=$2 lib=$3
shift 3
out=$(mktemp -d)
trap 'rm -rf "$out"' EXIT
box=""
for f in "$@"; do box="$box read_verilog -lib $f;"; done
yosys -q -p "read_liberty -ignore_miss_func $lib; $box read_verilog $netlist;
  hierarchy -top $top; proc; flatten; opt_expr; write_json $out/n.json" 2> "$out/log" ||
  { cat "$out/log" >&2; exit 1; }
python3 - "$out/n.json" "$top" <<'PY'
import json
import sys
from collections import Counter

module = json.load(open(sys.argv[1]))["modules"][sys.argv[2]]
driver = {}
for cell in module["cells"].values():
    for port, bits in cell["connections"].items():
        # An unknown macro has no directions. Its outputs then count as undriven.
        if cell.get("port_directions", {}).get(port) == "output":
            driver.update((b, cell) for b in bits)
inputs = {b for p in module["ports"].values() if p["direction"] != "output" for b in p["bits"]}


def drives(bit):
    while bit in driver and driver[bit]["type"] in ("$_NOT_", "$_BUF_"):
        bit = driver[bit]["connections"]["A"][0]
    if bit not in driver:
        return "constant" if isinstance(bit, str) else "input" if bit in inputs else "undriven"
    kind = driver[bit]["type"]
    return "flop" if kind.startswith("$_DFF") else kind if kind.startswith("$_") else "macro " + kind


found = Counter()
for cell in module["cells"].values():
    if cell["type"].startswith(("$_DFF", "$_DLATCH")):
        for port in "CERS":
            for bit in cell["connections"].get(port, []):
                found["async" if port in "RS" else "clock", drives(bit)] += 1
for (role, what), n in sorted(found.items()):
    # Yosys models a Liberty flop as two registers, one for IQ and one for IQN.
    assert n % 2 == 0, (role, what, n)
    print(f"{role:6} {what:40} {n // 2}")
PY
