"""Generate straight-line C++ from a dumped AIG.

usage: gen.py <design.aig> <out dir> [gates per chunk] [flops that make an enable a domain]

Writes model_<n>.inc (chunks of gates) and tables.h. The gates are ordered depth
first from the flops, then cut into chunks. A value used only in its own chunk is
a local; the rest live in S[]. S starts with the flops, in the order of N[], so
the clock edge is one copy. Every operation is bitwise, so each bit of a word is
an independent copy of the design. Macros let bench.cc choose word width, X
handling and whether a chunk runs when none of its inputs changed.
"""
import sys
from collections import defaultdict
from pathlib import Path

import numpy as np

NONE = 0xFFFFFFFF
AND, INPUT, CLOCK, DFF, SRAM, TIE = range(6)


def load(path):
    w = np.fromfile(path, "<u4")
    pins, ndff, nsram, nout, slot, rio = (int(x) for x in w[:6])
    at = 6
    drv = w[at : at + 3 * (pins + 1)].reshape(-1, 3).astype(np.int64)
    at += 3 * (pins + 1)
    dff = w[at : at + 4 * ndff].reshape(-1, 4).astype(np.int64)
    at += 4 * ndff
    ram = w[at : at + 123 * nsram].reshape(-1, 123).astype(np.int64) if nsram else np.zeros((0, 123), np.int64)
    at += 123 * nsram
    out = w[at : at + 2 * nout].reshape(-1, 2).astype(np.int64)
    assert at + 2 * nout == len(w), (at, nout, len(w))
    return drv, dff, ram, out, slot, rio


def order_gates(drv, roots):
    """Depth-first topological order of the gates the roots need."""
    seen, order = set(), []
    for r in roots:
        stack = [(r, 0)]
        while stack:
            p, phase = stack.pop()
            if phase:
                order.append(p)
                continue
            if p in seen or drv[p][0] != AND:
                continue
            seen.add(p)
            stack.append((p, 1))
            stack.append((drv[p][2] >> 1, 0))
            stack.append((drv[p][1] >> 1, 0))
    return order


def ram_ports(r):
    """raddr 13, ren, rdata 32, waddr 13, wen 32, wdata 32."""
    a = np.cumsum([0, 13, 1, 32, 13, 32, 32])
    return [r[a[i] : a[i + 1]] for i in range(6)]


def main():
    src, out = sys.argv[1], Path(sys.argv[2])
    size = int(sys.argv[3]) if len(sys.argv) > 3 else 400
    out.mkdir(parents=True, exist_ok=True)
    drv, dff, ram, po, slot, rio = load(src)
    drv = drv.tolist()
    roots = []
    for d, en, q, p in dff.tolist():
        roots += [d >> 1, en >> 1]
    for r in ram:
        ra, ren, _, wa, wen, wd = ram_ports(r)
        roots += [int(x) >> 1 for part in (ra, ren, wa, wen, wd) for x in part]
    roots += [int(x) >> 1 for x in po[:, 0]]
    order = order_gates(drv, roots)
    chunk_of, chunks = {}, []
    # Close a chunk only between roots' cones where possible: a plain cut is enough here.
    for i in range(0, len(order), size):
        for p in order[i : i + size]:
            chunk_of[p] = len(chunks)
        chunks.append(order[i : i + size])
    nc = len(chunks)
    # Each flop's next value is computed in the chunk of its data, or its enable.
    # Flops are numbered by chunk, so a chunk's flops are one range.
    # An enable that many flops share is a clock domain: its flops hold D in N[],
    # and the edge commits them, so the enable itself wakes no gates.
    least = int(sys.argv[4]) if len(sys.argv) > 4 else 64
    enables, count = np.unique(dff[:, 1], return_counts=True)
    domains = [int(e) for e, k in zip(enables, count) if k >= least and e > 1]
    dom_of = {e: i for i, e in enumerate(domains)}
    dom = [dom_of.get(e, len(domains)) for e in dff[:, 1].tolist()]  # the last one: always commit
    where = [chunk_of.get(d >> 1, 0) if k < len(domains) else max(chunk_of.get(d >> 1, 0), chunk_of.get(en >> 1, 0))
             for (d, en, _, _), k in zip(dff.tolist(), dom)]
    by_chunk = np.lexsort((dom, where))
    dff, flop_chunk, dom = dff[by_chunk], [where[i] for i in by_chunk], [dom[i] for i in by_chunk]
    ranges = [i for i in range(len(dff)) if not i or (flop_chunk[i], dom[i]) != (flop_chunk[i - 1], dom[i - 1])]
    users = defaultdict(set)
    for c, gates in enumerate(chunks):
        for p in gates:
            users[drv[p][1] >> 1].add(c)
            users[drv[p][2] >> 1].add(c)
    for (d, en, q, p), c, k in zip(dff.tolist(), flop_chunk, dom):
        for x in (d >> 1,) if k < len(domains) else (d >> 1, en >> 1, q):
            users[x].add(c)
    shared = set()
    for i, r in enumerate(ram):
        ra, ren, _, wa, wen, wd = ram_ports(r)
        ports = {int(x) >> 1 for part in (ra, ren, wa, wen, wd) for x in part}
        shared |= ports
        for x in ports:  # RAM i is woken like a chunk, numbered after them
            users[x].add(nc + i)
    # Outputs that are not flops: the testbench reads them, so they need a place.
    flop_d = set(dff[:, 0].tolist())
    pins_out = [(int(iv), int(p)) for iv, p in po if int(iv) not in flop_d and iv > 1]
    shared |= {iv >> 1 for iv, _ in pins_out} | {e >> 1 for e in domains}
    # S[]: flops, then other sources, then gates used outside their chunk.
    place = {}
    for i, (d, en, q, p) in enumerate(dff.tolist()):
        assert drv[q][0] == DFF, drv[q]
        place[q] = i
    n = len(dff)
    assert len(place) == n
    inputs = []
    for p, (t, a, b) in enumerate(drv):
        if t in (INPUT, CLOCK, SRAM, TIE):
            place[p] = n
            n += 1
            if t in (INPUT, CLOCK) and a != NONE:
                inputs.append((place[p], a))
    for c, gates in enumerate(chunks):
        for p in gates:
            if p in shared or users[p] - {c}:
                place[p] = n
                n += 1

    flops_in = defaultdict(list)
    for i, c in enumerate(flop_chunk):
        flops_in[c].append(i)
    for old in out.glob("model_*.inc"):
        old.unlink()
    for part in range(0, nc, 64):
        with open(out / f"model_{part // 64}.inc", "w") as f:
          for c, gates in list(enumerate(chunks))[part : part + 64]:
            pins = {drv[p][k] >> 1 for p in gates for k in (1, 2)}
            for i in flops_in[c]:
                d, en, q, _ = dff[i].tolist()
                pins |= {d >> 1} if dom[i] < len(domains) else {d >> 1, en >> 1, q}
            f.write(f"XINS({c}, " + " ".join(f"XIN({place[p]})" for p in sorted(pins) if p in place and chunk_of.get(p) != c) + ")\n")
            f.write(f"CHUNK({c}) {{\n")
            loaded = set()

            def use(iv, me=c):
                p = iv >> 1
                if p in place and chunk_of.get(p) != me and p not in loaded:
                    loaded.add(p)
                    f.write(f" LOAD(n{p}, {place[p]});\n")
                return f"{'NOT' if iv & 1 else 'POS'}(n{p})"

            groups = defaultdict(list)
            for p in gates:
                a, b = use(drv[p][1]), use(drv[p][2])
                f.write(f" GATE(n{p}, {a}, {b});\n")
                if p in place:
                    groups[tuple(sorted(users[p] - {c}))].append(p)
            for who, ps in groups.items():
                f.write(" BEGIN\n")
                for p in ps:
                    f.write(f" STORE(n{p}, {place[p]});\n")
                f.write(" END(" + " ".join(f"WAKE({x})" for x in who) + ")\n")
            for i in flops_in[c]:
                d, en, q, _ = dff[i].tolist()
                if dom[i] < len(domains):
                    f.write(f" NEXT({i}, {use(d)});\n")
                    continue
                a, b, o = use(d), use(en), use(q << 1)
                f.write(f" FLOP({i}, {a}, {b}, {o});\n")
            f.write("}\n")
    with open(out / "tables.h", "w") as f:
        f.write(f"enum {{ NCHUNK = {nc}, NFLOP = {len(dff)}, NS = {n}, NRAM = {len(ram)}, "
                f"SLOT = {slot}, NGATE = {len(order)}, NIN = {len(inputs)}, NDOM = {len(domains)}, NRANGE = {len(ranges)} }};\n")

        def arr(ty, name, v):
            v = list(v) or [0]
            f.write(f"static const {ty} {name}[] = {{{','.join(map(str, v))}}};\n")

        arr("uint32_t", "flop_pos", [p if p != NONE else NONE for *_, p in dff.tolist()])
        arr("uint32_t", "in_s", [s for s, _ in inputs])
        arr("uint32_t", "in_pos", [p for _, p in inputs])
        # wake lists for every source in S (flops, inputs, RAM data)
        src_pins = sorted((place[p], p) for p in place if drv[p][0] != AND)
        start, items = [0], []
        assert [s for s, _ in src_pins] == list(range(len(src_pins)))
        for _, p in src_pins:
            items += sorted(users[p])
            start.append(len(items))
        arr("uint32_t", "range_start", ranges + [len(dff)])
        arr("uint32_t", "range_dom", [dom[i] for i in ranges])
        arr("uint32_t", "chunk_range", np.searchsorted([flop_chunk[i] for i in ranges], range(nc + 1)).tolist())
        arr("uint32_t", "dom_en", [place[e >> 1] << 1 | e & 1 for e in domains])
        arr("uint32_t", "wake_start", start)
        arr("uint32_t", "wake_item", items)
        arr("uint32_t", "out_s", [place[iv >> 1] << 1 | iv & 1 for iv, _ in pins_out if iv >> 1 in place])
        arr("uint32_t", "out_pos", [p for iv, p in pins_out if iv >> 1 in place])
        rows = []
        for r in ram:
            ra, ren, rd, wa, wen, wd = ram_ports(r)

            def loc(iv):
                return place[int(iv) >> 1] << 1 | int(iv) & 1

            rows += [loc(x) for x in ra] + [loc(ren[0])] + [place[int(x)] if int(x) else NONE for x in rd]
            rows += [loc(x) for part in (wa, wen, wd) for x in part]
        arr("uint32_t", "ram_io", rows)
    lev = {}
    for p in order:
        lev[p] = 1 + max(lev.get(drv[p][1] >> 1, 0), lev.get(drv[p][2] >> 1, 0))
    print(f"{len(order)} gates of {sum(t == AND for t, _, _ in drv)}, {len(dff)} flops, {len(ram)} RAMs, "
          f"{max(lev.values())} levels, {nc} chunks, {n} words of state, {len(inputs)} inputs, {len(domains)} domains, {len(ranges)} flop ranges")


main()
