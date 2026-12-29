#!/usr/bin/env python3
"""List the logic cones that drive clock, clock-gate enable and async set/reset pins.

Works on the netlist's own pins, not on Jacquard's AIG, so buffers, inverters and
the gates a glitch passes through are all visible. Standard library only.

    python3 cones.py NETLIST --top TOP --lib LIBERTY [--lib ...] \
        [--also NET] [--json OUT.json] [--trace OUT.txt]

--trace writes the cones' source nets as a `--trace-signals` list for the dynamic
measurement in activity.py. The netlist must be flat below TOP.
"""

import argparse
import json
import re
import sys
from collections import Counter, defaultdict
from dataclasses import dataclass, field
from itertools import product
from pathlib import Path

CONST = {"1'b0": 0, "1'b1": 1, "1'h0": 0, "1'h1": 1}
POWER = {"VDD", "VSS", "VPWR", "VGND", "VPB", "VNB", "VNW", "VPW", "DVDD", "DVSS"}


@dataclass
class Cell:
    """A library cell: pin directions, output functions and special pins."""

    inputs: set = field(default_factory=set)
    outputs: dict = field(default_factory=dict)  # pin -> function text or None
    kind: str = "comb"  # comb | flop | latch | icg | ram | pad
    clock: set = field(default_factory=set)
    enable: set = field(default_factory=set)  # integrated clock gate enables
    async_: set = field(default_factory=set)
    inverted: set = field(default_factory=set)  # outputs that give the state's complement


# Macros and pads that have no Liberty here. A pad's input path is a buffer from
# a top-level port, so its core-side output counts as a top-level input.
EXTRA = {
    "$__RAMGEM_SYNC_": Cell(
        {"PORT_R_CLK", "PORT_R_ADDR", "PORT_W_CLK", "PORT_W_ADDR", "PORT_W_WR_DATA",
         "PORT_W_WR_EN"}, {"PORT_R_RD_DATA": None}, "ram", {"PORT_R_CLK", "PORT_W_CLK"}),
    "gf180mcu_fd_ip_sram__sram256x8m8wm1": Cell(
        {"CLK", "CEN", "GWEN", "WEN", "A", "D"}, {"Q": None}, "ram", {"CLK"}),
    "CF_SRAM_1024x32": Cell(
        {"WLBI", "WLOFF", "CLKin", "EN", "R_WB", "SM", "TM", "ScanInDR", "ScanInDL",
         "ScanInCC", "vpwrpc", "vpwrac", "AD", "BEN", "DI"},
        {"DO": None, "ScanOutCC": None}, "ram", {"CLKin"}),
    "gf180mcu_fd_io__in_c": Cell({"PAD", "PU", "PD"}, {"Y": None}, "pad"),
    "gf180mcu_fd_io__in_s": Cell({"PAD", "PU", "PD"}, {"Y": None}, "pad"),
    "gf180mcu_fd_io__bi_24t": Cell(
        {"PAD", "A", "OE", "IE", "CS", "SL", "PU", "PD"}, {"Y": None}, "pad"),
}
IGNORE = re.compile(
    r"(__fill|__endcap|__tap|__decap|__diode|__antenna|fd_io__(fill|cor|asig|brk)|ws_io__|ws_ip__)")


def idents(expr):
    return set(re.findall(r"[A-Za-z_]\w*", expr or ""))


def groups(text, head):
    """Bodies of the brace groups whose opening matches `head`, with group 1."""
    for m in re.finditer(head, text):
        depth, i = 1, m.end()
        while depth:
            m2 = BRACE.search(text, i)
            depth += 1 if m2.group() == "{" else -1
            i = m2.end()
        yield m.group(1), text[m.end():i - 1]


BRACE = re.compile(r"[{}]")


def attr(text, name):
    m = re.search(rf'\b{name}\s*:\s*"?([^";]*)"?\s*;', text)
    return m.group(1).strip() if m else None


def read_liberty(path, wanted):
    text = re.sub(r"/\*.*?\*/", "", path.read_text(), flags=re.S)
    cells = {}
    for name, body in groups(text, r'\bcell\s*\(\s*"?(\w+)"?\s*\)\s*\{'):
        if name not in wanted:
            continue
        cell = Cell()
        for pin, pbody in groups(body, r'\bpin\s*\(\s*"?(\w+)"?\s*\)\s*\{'):
            direction = attr(pbody, "direction")
            if direction == "input":
                cell.inputs.add(pin)
                if attr(pbody, "clock_gate_enable_pin") or attr(pbody, "clock_gate_test_pin"):
                    cell.enable.add(pin)
                if attr(pbody, "clock_gate_clock_pin"):
                    cell.clock.add(pin)
            elif direction == "output":
                cell.outputs[pin] = attr(pbody, "function")
                three = attr(pbody, "three_state")
                assert not three, f"{name}: tri-state outputs aren't handled"
        for kind, word in (("flop", "ff"), ("latch", "latch")):
            for _, sbody in groups(body, rf"\b({word})\s*\([^)]*\)\s*\{{"):
                cell.kind = kind
                state, state_n = re.search(
                    rf'\b{word}\s*\(\s*"?(\w+)"?\s*,\s*"?(\w+)"?', body).groups()
                cell.inverted = {p for p, f in cell.outputs.items()
                                 if f in (state_n, "!" + state, f"(!{state})")}
                assert cell.inverted | {p for p, f in cell.outputs.items() if f == state} \
                    == cell.outputs.keys(), (name, cell)
                cell.clock |= idents(attr(sbody, "clocked_on") or attr(sbody, "enable"))
                cell.async_ |= idents(attr(sbody, "clear")) | idents(attr(sbody, "preset"))
        if attr(body, "clock_gating_integrated_cell"):
            cell.kind = "icg"
        if cell.kind != "comb":
            assert cell.clock and cell.clock <= cell.inputs, (name, cell)
            assert cell.async_ <= cell.inputs, (name, cell)
        cells[name] = cell
    return cells


def compile_function(expr):
    """Liberty function text to a Python callable over a dict of 0/1."""
    expr = re.sub(r"([A-Za-z_]\w*)\s*'", r"(!\1)", expr)  # A' is another way to write !A
    assert "'" not in expr, expr
    tokens = re.findall(r"[A-Za-z_]\w*|[01]|[!&|^*+()]", expr)
    out, previous = [], None
    for t in tokens:
        operand_start = t in "(!" or t[0].isalnum() or t[0] == "_"
        if previous and operand_start and (previous == ")" or previous[0].isalnum()):
            out.append("&")  # Liberty writes AND as a space
        out.append({"!": "1^", "*": "&", "+": "|"}.get(t, t if not t[0].isalpha() and t[0] != "_"
                                                        else f"v['{t}']"))
        previous = t
    # `!` binds tightest in Liberty, but `1^x&y` would not: bracket each negation.
    text, i = [], 0

    def operand(i):
        if out[i] == "1^":
            inner, j = operand(i + 1)
            return f"(1^{inner})", j
        if out[i] == "(":
            parts, i = [], i + 1
            while out[i] != ")":
                if out[i] in "&|^":
                    parts.append(out[i])
                    i += 1
                else:
                    p, i = operand(i)
                    parts.append(p)
            return "(" + "".join(parts) + ")", i + 1
        return out[i], i + 1

    while i < len(out):
        if out[i] in ("&", "|", "^"):
            text.append(out[i])
            i += 1
        else:
            p, i = operand(i)
            text.append(p)
    return eval("lambda v: " + "".join(text))  # noqa: S307 (our own library text)


TOKEN = re.compile(r"\\\S+\s|[A-Za-z_][\w$]*|\d+'[bhd][0-9a-fA-FxzXZ_]+|\d+|[()\[\]{}.,;:=]")


class Netlist:
    """One flat module: single-bit nets, instances and top-level ports."""

    def __init__(self, text, top):
        text = re.sub(r"//[^\n]*|/\*.*?\*/|\(\*.*?\*\)", "", text, flags=re.S)
        body = re.search(rf"\bmodule\s+{re.escape(top)}\s*\((.*?)\bendmodule\b", text, re.S)
        assert body, f"no module {top}"
        self.widths, self.ports, self.instances, self.alias = {}, {}, {}, {}
        statements = self._statements("(" + body.group(1))
        next(statements)  # port list
        for st in statements:
            self._statement(st)

    @staticmethod
    def _statements(text):
        current = []
        for m in TOKEN.finditer(text):
            t = m.group().strip()
            if t == ";":
                yield current
                current = []
            else:
                current.append(t)
        assert not current, current[:10]

    def _statement(self, st):
        head = st[0]
        if head in ("input", "output", "inout", "wire"):
            rest, bits = st[1:], None
            if rest[0] == "[":
                hi, lo = int(rest[1]), int(rest[3])
                rest, bits = rest[5:], range(min(hi, lo), max(hi, lo) + 1)
                step = -1 if hi >= lo else 1
                bits = list(bits)[::step]  # most significant first
            for name in rest:
                if name == ",":
                    continue
                name = name.lstrip("\\")
                self.widths[name] = bits
                if head != "wire":
                    for net in self.expand(name):
                        self.ports[net] = head
        elif head == "assign":
            eq = st.index("=")
            left, right = self._bits(st[1:eq]), self._bits(st[eq + 1:])
            assert len(left) == len(right), st
            self.alias.update(zip(left, right, strict=True))
        else:
            cell, name = head.lstrip("\\"), st[1].lstrip("\\")
            pins, i = {}, 3
            while i < len(st) - 1:
                assert st[i] == "." and st[i + 2] == "(", st[i:i + 4]
                j = depth = 0
                for j in range(i + 2, len(st)):
                    depth += {"(": 1, ")": -1}.get(st[j], 0)
                    if depth == 0:
                        break
                pins[st[i + 1]] = self._bits(st[i + 3:j])
                i = j + 2
            assert name not in self.instances, name
            self.instances[name] = (cell, pins)

    def expand(self, name):
        bits = self.widths.get(name)
        return [name] if bits is None else [f"{name}[{b}]" for b in bits]

    def _bits(self, tokens):
        out, i = [], 0
        while i < len(tokens):
            t = tokens[i]
            if t in "{},":
                i += 1
                continue
            if "'" in t:
                width, value = t.split("'")
                if int(width) == 1:
                    out.append(f"1'b{int(value[1:], 16) if value[1] not in 'xXzZ' else 0}")
                else:
                    base = {"b": 2, "h": 16, "d": 10}[value[0]]
                    v = int(value[1:], base)
                    out += [f"1'b{v >> k & 1}" for k in reversed(range(int(width)))]
                i += 1
                continue
            name = t.lstrip("\\")
            if i + 1 < len(tokens) and tokens[i + 1] == "[":
                hi = int(tokens[i + 2])
                if tokens[i + 3] == ":":
                    lo = int(tokens[i + 4])
                    step = -1 if hi >= lo else 1
                    out += [f"{name}[{b}]" for b in range(hi, lo + step, step)]
                    i += 6
                else:
                    out.append(f"{name}[{hi}]")
                    i += 4
            else:
                out += self.expand(name)
                i += 1
        return out


class Design:
    def __init__(self, netlist, cells):
        self.nl, self.cells = netlist, cells
        self.driver = {}  # net -> (instance, output pin)
        self.functions, self.tables = {}, {}
        for inst, (cell, pins) in netlist.instances.items():
            if cell not in cells:
                continue
            for pin in cells[cell].outputs:
                for k, net in enumerate(pins.get(pin, [])):
                    assert net not in self.driver, f"two drivers on {net}"
                    self.driver[net] = (inst, pin, k)
        self.values = {}
        sys.setrecursionlimit(1_000_000)

    def resolve(self, net):
        seen = set()
        while net in self.nl.alias:
            assert net not in seen, f"assign loop at {net}"
            seen.add(net)
            net = self.nl.alias[net]
        return net

    def function(self, cell, pin):
        key = (cell, pin)
        if key not in self.functions:
            text = self.cells[cell].outputs[pin]
            assert text is not None, f"{cell}.{pin} has no function"
            self.functions[key] = (sorted(idents(text)), compile_function(text))
        return self.functions[key]

    def pin_net(self, inst, pin):
        nets = self.nl.instances[inst][1].get(pin, [])
        assert len(nets) == 1, (inst, pin, nets)
        return self.resolve(nets[0])

    def is_comb(self, net):
        d = self.driver.get(net)
        return d is not None and self.cells[self.nl.instances[d[0]][0]].kind == "comb"

    def constant(self, net):
        """0 or 1 if ties alone fix the net, else None."""
        net = self.resolve(net)
        if net in CONST:
            return CONST[net]
        if net in self.values:
            return self.values[net]
        self.values[net] = None  # also ends combinational loops
        if self.is_comb(net):
            self.values[net] = self._fold(net)[0]
        return self.values[net]

    def _fold(self, net):
        """(constant, live input pins) of the gate driving `net`, given the ties.

        A pin is live if some setting of the other untied pins lets it through.
        `binate` pins pass it in both polarities (XOR, a mux select).
        """
        inst, pin, _ = self.driver[net]
        cell = self.nl.instances[inst][0]
        names, fn = self.function(cell, pin)
        known = {n: self.constant(self.pin_net(inst, n)) for n in names}
        free = [n for n in names if known[n] is None]
        key = (cell, pin, tuple(sorted((k, v) for k, v in known.items() if v is not None)))
        if key not in self.tables:
            rows = {}
            for bits in product((0, 1), repeat=len(free)):
                rows[bits] = fn({**known, **dict(zip(free, bits, strict=True))}) & 1
            outs, live = set(rows.values()), {}
            for k, n in enumerate(free):
                signs = set()
                for bits, value in rows.items():
                    if bits[k] == 0:
                        other = rows[bits[:k] + (1,) + bits[k + 1:]]
                        if other != value:
                            signs.add(1 if other > value else -1)
                if signs:
                    live[n] = signs
            self.tables[key] = (outs.pop() if len(outs) == 1 else None, live)
        return self.tables[key]

    def live_inputs(self, net):
        """[(input net, polarities)] of the gate driving `net`."""
        inst = self.driver[net][0]
        return [(self.pin_net(inst, p), s) for p, s in self._fold(net)[1].items()]

    def source_kind(self, net):
        d = self.driver.get(net)
        if d is None:
            return ("input", net) if net in self.nl.ports else ("undriven", net)
        kind = self.cells[self.nl.instances[d[0]][0]].kind
        if kind == "pad":
            return "input", net
        # Q and QN of one flop are one source; RAM output bits are separate nets.
        return kind, d[0] if kind in ("flop", "latch", "icg") else net

    def through_buffers(self, net):
        """Follow buffers and inverters back. Returns (net, tied gates passed)."""
        tied = 0
        while self.is_comb(net):
            inputs = self.live_inputs(net)
            if len(inputs) != 1 or len(inputs[0][1]) != 1:
                break
            inst, pin, _ = self.driver[net]
            tied += len(self.function(self.nl.instances[inst][0], pin)[0]) > 1
            net = inputs[0][0]
        return net, tied

    def cone(self, root):
        order, state = [], {}

        def visit(net):
            stack = [(net, None)]
            while stack:
                n, it = stack.pop()
                if it is None:
                    if state.get(n) == 2:
                        continue
                    assert state.get(n) != 1, f"combinational loop through {n}"
                    state[n] = 1
                    it = iter(self.live_inputs(n) if self.is_comb(n) else [])
                for child, _ in it:
                    if self.constant(child) is None and state.get(child) != 2:
                        assert state.get(child) != 1, f"combinational loop through {child}"
                        stack += [(n, it), (child, None)]
                        break
                else:
                    state[n] = 2
                    order.append(n)

        visit(root)
        gates = [n for n in order if self.is_comb(n)]
        sources = defaultdict(list)
        for n in order:
            if not self.is_comb(n):
                sources[self.source_kind(n)].append(n)
        # Paths and polarities from each net to the root, in reverse topological order.
        paths, signs = Counter({root: 1}), defaultdict(set)
        signs[root].add(1)
        depth, logic = {}, {}
        for n in order:
            ins = [c for c, _ in self.live_inputs(n)] if self.is_comb(n) else []
            depth[n] = 1 + max((depth[c] for c in ins), default=-1)
            logic[n] = max((logic[c] for c in ins), default=0) + (len(ins) > 1)
        for n in reversed(order):
            if self.is_comb(n):
                for child, s in self.live_inputs(n):
                    paths[child] += paths[n]
                    signs[child] |= {a * b for a in signs[n] for b in s}

        def evaluations(nets):
            """Most gate evaluations one change can cause: one per path to each gate."""
            reach, total = Counter(dict.fromkeys(nets, 1)), 0
            for n in order:
                if self.is_comb(n):
                    reach[n] = sum(reach[c] for c, _ in self.live_inputs(n))
                    total += reach[n]
            return total

        def seen_from_source(n):
            inst, pin, _ = self.driver.get(n, (None, None, 0))
            inverted = inst and pin in self.cells[self.nl.instances[inst][0]].inverted
            return {-s for s in signs[n]} if inverted else signs[n]

        listed = []
        for (kind, name), nets in sources.items():
            listed.append({
                "kind": kind, "name": name, "nets": nets,
                "paths": sum(paths[n] for n in nets), "evaluations": evaluations(nets),
                "both_polarities": len(set().union(*(seen_from_source(n) for n in nets))) > 1,
            })
        instances = {self.driver[n][0] for n in gates}
        multi = {self.driver[n][0] for n in gates if len(self.live_inputs(n)) > 1}
        return {
            "root": root, "cells": len(instances), "logic_gates": len(multi),
            "depth_cells": depth[root], "depth_logic": logic[root],
            "cell_types": dict(Counter(
                self.nl.instances[i][0].split("__")[-1] for i in sorted(instances))),
            "sources": sorted(listed, key=lambda s: (s["kind"], s["name"])),
            "reconvergent": any(s["paths"] > 1 for s in listed),
        }

    def target_pins(self):
        for inst, (cell, pins) in self.nl.instances.items():
            c = self.cells.get(cell)
            if c is None or c.kind in ("comb", "pad"):
                continue
            for role, names in (("clock", c.clock), ("icg_enable", c.enable), ("async", c.async_)):
                for pin in names:
                    for net in pins.get(pin, []):
                        yield role, c.kind, inst, pin, self.resolve(net)


def analyse(design, also=()):
    """Pin counts, direct drivers and cones. `also` adds nets that leave the chip."""
    pins, cones = Counter(), {}
    direct = defaultdict(lambda: defaultdict(int))
    off_chip = [("off_chip", "net", n, "out", design.resolve(n)) for n in also]
    for role, kind, inst, pin, net in [*design.target_pins(), *off_chip]:
        pins[role, "total"] += 1
        if design.constant(net) is not None:
            pins[role, "tied"] += 1
            continue
        root, tied = design.through_buffers(net)
        pins[role, "through a tied gate"] += tied > 0
        if not design.is_comb(root):
            src = design.source_kind(root)
            pins[role, "direct from " + src[0]] += 1
            direct[role][f"{src[0]} {src[1]}"] += 1
            continue
        pins[role, "logic"] += 1
        cone = cones.setdefault(root, {**design.cone(root), "pins": Counter(), "examples": []})
        cone["pins"][f"{role} ({kind})"] += 1
        if len(cone["examples"]) < 3:
            cone["examples"].append(f"{inst}.{pin}")
    return pins, direct, cones


def load(netlist, top, libs):
    nl = Netlist(Path(netlist).read_text(), top)
    used = {c for c, _ in nl.instances.values() if not IGNORE.search(c)}
    cells = {k: v for k, v in EXTRA.items() if k in used}
    for lib in libs:
        cells.update(read_liberty(Path(lib), used))
    assert not used - cells.keys(), f"no library data for {sorted(used - cells.keys())}"
    return Design(nl, cells)


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("netlist")
    ap.add_argument("--top", required=True)
    ap.add_argument("--lib", action="append", required=True)
    ap.add_argument("--also", action="append", default=[], metavar="NET",
                    help="also trace this net, such as a clock that leaves the chip")
    ap.add_argument("--json")
    ap.add_argument("--trace")
    args = ap.parse_args()
    d = load(args.netlist, args.top, args.lib)
    pins, direct, cones = analyse(d, args.also)
    comb = [i for i, (c, _) in d.nl.instances.items()
            if c in d.cells and d.cells[c].kind == "comb" and any(
                len(d.function(c, p)[0]) for p in d.cells[c].outputs)]
    several = sum(any(len(d.function(d.nl.instances[i][0], p)[0]) > 1
                      for p in d.cells[d.nl.instances[i][0]].outputs) for i in comb)
    kinds = Counter(d.cells[c].kind for c, _ in d.nl.instances.values() if c in d.cells)
    print(f"cells: {dict(kinds)}; combinational without ties {len(comb)}, "
          f"of which {several} have more than one input")
    for (role, what), n in sorted(pins.items()):
        print(f"{role:11} {what:24} {n}")
    for role, drivers in direct.items():
        print(f"direct drivers of {role}: {dict(sorted(drivers.items(), key=lambda x: -x[1]))}")
    for c in cones.values():
        kinds = dict(Counter(s["kind"] for s in c["sources"]))
        print(f"\ncone {c['root']}: pins {dict(c['pins'])}, {c['cells']} cells, "
              f"{c['logic_gates']} logic gates, depth {c['depth_logic']} logic / "
              f"{c['depth_cells']} cells, sources {kinds}, reconvergent {c['reconvergent']}")
        print(f"  types {c['cell_types']}  e.g. {c['examples']}")
        for s in c["sources"]:
            print(f"  {s['kind']:8} {s['name']} paths={s['paths']} evaluations={s['evaluations']} "
                  f"both_polarities={s['both_polarities']} nets={s['nets']}")
    result = {"combinational_cells": len(comb), "combinational_multi_input": several,
              "cones": list(cones.values())}
    if args.json:
        Path(args.json).write_text(json.dumps(result, indent=1))
    if args.trace:
        nets = sorted({n for c in cones.values() for s in c["sources"] for n in s["nets"]}
                      | cones.keys())
        Path(args.trace).write_text("\n".join(nets) + "\n")


if __name__ == "__main__":
    main()
