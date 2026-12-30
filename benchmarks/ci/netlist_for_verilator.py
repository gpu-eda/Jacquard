# SPDX-License-Identifier: Apache-2.0
"""Rewrite an AIGPDK netlist as plain Verilog for Verilator, and list its ports.

Usage: python3 netlist_for_verilator.py <netlist.gv> <out dir>
Writes <out dir>/gl.v and <out dir>/ports.inc.
"""

import re
import sys
from pathlib import Path

s = Path(sys.argv[1]).read_text()
out = Path(sys.argv[2])
top = re.findall(r"^module (\w+)", s, re.M)[-1]  # the netlists put the top module last
counts: dict[str, int] = {}


def cell(m: re.Match) -> str:
    kind, body = m.group(1), m.group(2)
    n = counts[kind] = counts.get(kind, 0) + 1
    p = {
        k: v + " "
        for k, v in re.findall(r"\.(\w+)\(\s*(.*?)\s*\)(?=\s*[,)])", body, re.S)
    }
    if not kind.startswith("DFF") and "Y" not in p:
        return ""
    if kind == "INV":
        return f"assign {p['Y']}= ~{p['A']};\n"
    if kind == "BUF":
        return f"assign {p['Y']}= {p['A']};\n"
    if kind.startswith("AND2"):
        a, b, y = kind[5] == "1", kind[6] == "1", kind[8] == "1"
        expr = f"({'~' * a}{p['A']}) & ({'~' * b}{p['B']})"
        return f"assign {p['Y']}= {'~' * y}({expr});\n"
    if "Q" not in p or not p["Q"].strip():
        return ""
    r = f"jq_{kind}_{n}"
    if kind == "DFF":
        return f"reg {r}; always @(posedge {p['CLK']}) {r} <= {p['D']}; assign {p['Q']}= {r};\n"
    assert kind == "DFFSR", kind
    rst, st = p["R"].strip() != "1'b1", p["S"].strip() != "1'b1"
    sens = (
        f"posedge {p['CLK']}"
        + f" or negedge {p['R']}" * rst
        + f" or negedge {p['S']}" * st
    )
    pre = (
        f"if (!{p['R']}) {r} <= 1'b0; else " * rst
        + f"if (!{p['S']}) {r} <= 1'b1; else " * st
    )
    return f"reg {r}; always @({sens}) {pre}{r} <= {p['D']}; assign {p['Q']}= {r};\n"


s, n = re.subn(
    r"^\s*(AND2_\d\d_\d|INV|BUF|DFFSR|DFF)\s+(?:\\\S+|\w+)\s*(\(.*?\)\s*);",
    cell,
    s,
    flags=re.M | re.S,
)
print(top, n, "cells rewritten", counts)
leftover = set(
    re.findall(
        r"^\s*((?!module|input|output|wire|assign|endmodule|reg|always)[\\\w$]+)\s+\\?\S+\s*\(",
        s,
        re.M,
    )
)
print("other cells:", leftover)

ports = []
top_text = s[s.rindex(f"module {top}") :]
for kind, rng, names in re.findall(
    r"^\s*(input|output)\s+(?:signed\s+)?(?:\[(\d+):0\])?([^;]*);", top_text, re.M
):
    for name in names.replace("\n", " ").split(","):
        ports.append((name.strip(), int(rng or 0) + 1, kind == "output"))
(out / "ports.inc").write_text("".join(f"P({n}, {w}, {int(o)})\n" for n, w, o in ports))
ram = """module \\$__RAMGEM_SYNC_ (input PORT_R_CLK, input [12:0] PORT_R_ADDR, output reg [31:0] PORT_R_RD_DATA,
  input PORT_W_CLK, input [31:0] PORT_W_WR_EN, input [12:0] PORT_W_ADDR, input [31:0] PORT_W_WR_DATA);
  reg [31:0] mem [0:8191];
  always @(posedge PORT_R_CLK) PORT_R_RD_DATA <= mem[PORT_R_ADDR];
  always @(posedge PORT_W_CLK) if (|PORT_W_WR_EN)
    mem[PORT_W_ADDR] <= (mem[PORT_W_ADDR] & ~PORT_W_WR_EN) | (PORT_W_WR_DATA & PORT_W_WR_EN);
endmodule
"""
(out / "gl.v").write_text(s.replace(f"module {top}", "module gltop", 1) + ram)
