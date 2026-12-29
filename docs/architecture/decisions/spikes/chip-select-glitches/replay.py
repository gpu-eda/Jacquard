#!/usr/bin/env python3
"""Cut two chip-select cones out of a routed netlist and write a replay for a Verilog simulator.

    python3 replay.py NETLIST.nl.v SDF STEPS.json OUTDIR

Writes OUTDIR/cut.v, cut.sdf and tb.v. Flop D pins become inputs, so the testbench can put the
source flops in any state. Everything else, clock tree and pads included, keeps its own delays.
"""

import json
import re
import sys
from pathlib import Path

netlist, sdf, steps, out = map(Path, sys.argv[1:])
PADS = {
    "csn_psram": r"bidir[33].pad",
    "csn_flash": r"bidir[39].pad",
    "sck": r"bidir[34].pad",
}
OUT = {"Z", "ZN", "Q", "Y"}
inst = {}
for m in re.finditer(
    r"^ (gf180mcu_\w+) (\\\S+ |\w+) \((.*?)\);", netlist.read_text(), re.M | re.S
):
    pins = {
        p: n.strip().lstrip("\\")
        for p, n in re.findall(r"\.(\w+)\s*\(([^()]*)\)", m[3])
    }
    inst[m[2].strip().lstrip("\\")] = (m[1], pins)
driver = {n: i for i, (c, p) in inst.items() for k, n in p.items() if k in OUT}


def isflop(c):
    return "__dff" in c


keep, flops, todo = {}, [], [(i, None) for i in PADS.values()]
while todo:
    i, _ = todo.pop()
    if i in keep:
        continue
    c, p = inst[i]
    keep[i] = c
    if isflop(c):
        flops.append(i)
        follow = ["CLK"]
    else:
        follow = [k for k in p if k not in OUT and k != "PAD"]
    for k in follow:
        assert p[k] in driver, (i, k, p[k])
        todo.append((driver[p[k]], None))
data = json.loads(steps.read_text())
srcs = data["src"]
byq = {inst[f][1]["Q"]: f for f in flops}
sckflop = [q for q in byq if q not in srcs]
assert set(srcs) <= set(byq) and len(sckflop) == 1, (sckflop, set(srcs) - set(byq))
order = srcs + sckflop
didx = {byq[q]: n for n, q in enumerate(order)}


def safe(n):
    return re.sub(r"\W", "_", n)  # Icarus can't find instances with dots in their names


assert len({safe(i) for i in keep}) == len(keep)


def esc(n):
    return n if re.fullmatch(r"\w+", n) else "\\" + n + " "


v, wires, skip = [], set(), set()
for i, c in sorted(keep.items()):
    conn = []
    for k, n in inst[i][1].items():
        if isflop(c) and k == "D":
            conn.append(f".D(d[{didx[i]}])")
            skip.add((i, k))
        elif isflop(c) and k in ("RN", "SETN"):
            conn.append(f".{k}(1'b1)")
            skip.add((i, k))
        elif k == "PAD":
            conn.append(f".PAD({'clk_PAD' if n == 'clk_PAD' else esc('PAD_' + i)})")
            if n != "clk_PAD":
                wires.add("PAD_" + i)
        else:
            wires.add(n)
            conn.append(f".{k}({esc(n)})")
    v.append(f" {c} {safe(i)} ({', '.join(conn)});")
out.mkdir(parents=True, exist_ok=True)
(out / "cut.v").write_text(
    "`timescale 1ns/1ps\nmodule cut(input clk_PAD, input [%d:0] d);\n"
    % (len(order) - 1)
    + "".join(f" wire {esc(w)};\n" for w in sorted(wires))
    + "\n".join(v)
    + "\nendmodule\n"
)

# SDF: whole cells of the cut, and the wires between them.
text = sdf.read_text()


def unq(s):
    return s.replace("\\", "")


body, wire_n, cells = [], 0, set()
header = text[: text.index(" (CELL\n")]
for blk in re.split(r"\n(?= \(CELL\n)", text)[1:]:
    name = re.search(r"\(INSTANCE\s*(\S*)\)", blk)[1]
    if name == "":
        lines = []
        for line in blk.splitlines():
            m = re.match(r"\s*\(INTERCONNECT (\S+) (\S+) ", line)
            if not m:
                continue
            a, b = unq(m[1]), unq(m[2])
            di, dp = b.rsplit(".", 1) if "." in b else ("", b)
            si = a.rsplit(".", 1)[0]
            if (
                di in keep
                and (si in keep or a == "clk_PAD")
                and (di, dp) not in skip
                and dp != "PAD"
            ):
                src = a if a == "clk_PAD" else safe(si) + "." + a.rsplit(".", 1)[1]
                lines.append(
                    line.replace(m[1], src, 1).replace(
                        " " + m[2] + " ", f" {safe(di)}.{dp} ", 1
                    )
                )
        wire_n = len(lines)
        body.append(
            ' (CELL\n  (CELLTYPE "cut")\n  (INSTANCE)\n  (DELAY\n   (ABSOLUTE\n'
            + "\n".join(lines)
            + "\n   )\n  )\n )"
        )
    elif unq(name) in keep:
        # Timing checks and reset arcs play no part here.
        blk = re.sub(r"\n  \(TIMINGCHECK.*?\n  \)", "", blk, flags=re.S)
        blk = re.sub(r"\n    \(COND [^\n]*\n     \(IOPATH (RN|SETN) [^\n]*", "", blk)
        blk = re.sub(r"\n    \(IOPATH (RN|SETN) Q [^\n]*", "", blk)
        if "bi_24t" in keep[unq(name)]:
            # Only the arc of an enabled output with fast slew. pads.v checks the tie-offs.
            arc = re.search(
                r"\(COND IE==1'b0&&OE==1'b1&&SL==1'b0\s+(\(IOPATH A PAD .*?\)\))\)", blk
            )[1]
            blk = re.sub(
                r"\(ABSOLUTE.*",
                lambda _: f"(ABSOLUTE\n    {arc}\n   )\n  )\n )",
                blk,
                flags=re.S,
            )
        blk = re.sub(
            r"\(INSTANCE \S+\)", lambda _: f"(INSTANCE {safe(unq(name))})", blk
        )
        cells.add(unq(name))
        body.append(
            blk.rstrip().removesuffix("\n)") if blk.rstrip().endswith("\n)") else blk
        )
missing = {i for i in set(keep) - cells if "__tie" not in keep[i]}
assert not missing, missing
(out / "cut.sdf").write_text(
    header.replace('"chip_top"', '"cut"') + "\n".join(body) + "\n)\n"
)

st = data["steps"]
so = data["obs"].index("bidir_CORE2PAD[34]")


def bits(s, sck):
    return "".join(reversed(s + sck))


apad = {k: esc(inst[i][1]["A"]) for k, i in PADS.items()}
tb = [
    "`timescale 1ns/1ps",
    "module tb;",
    " reg clk = 0; reg [%d:0] d; integer s; real t0;" % (len(order) - 1),
    " cut u(clk, d);",
    ' initial $sdf_annotate("cut.sdf", u);',
]
for k, i in PADS.items():
    tb.append(
        f' always @(u.{apad[k]}) if (s >= 0) $display("E %0d core_{k} %b %.3f", s, u.{apad[k]}, $realtime - t0);'
    )
    p = esc("PAD_" + i)
    tb.append(
        f' always @(u.{p}) if (s >= 0) $display("E %0d pad_{k} %b %.3f", s, u.{p}, $realtime - t0);'
    )
for f in flops:
    q = inst[f][1]["Q"]
    tb.append(
        f' always @(u.{esc(q)}) if (s >= 0) $display("E %0d flop:{q} %b %.3f", s, u.{esc(q)}, $realtime - t0);'
    )
tb.append(" initial begin s = -1; t0 = 0;")
for n, (a, b, cnt, oa, ob, first) in enumerate(st):
    tb += [
        f"  s = -1; d = {len(order)}'b{bits(a, oa[so])}; #50 clk = 1; #50 clk = 0; d = {len(order)}'b{bits(b, ob[so])}; #50;",
        f'  $display("S {n} %b %b", u.{apad["csn_psram"]}, u.{apad["csn_flash"]});',
        f"  s = {n}; t0 = $realtime; clk = 1; #50;",
        f'  $display("F {n} %b %b %b", u.{apad["csn_psram"]}, u.{apad["csn_flash"]}, u.{apad["sck"]}); clk = 0;',
    ]
tb += ["  $finish;", " end", "endmodule"]
(out / "tb.v").write_text("\n".join(tb) + "\n")
print(
    f"{out.name}: {len(keep)} cells, {len(flops)} flops, {wire_n} wire delays, {len(st)} steps"
)
