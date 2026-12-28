"""How many of a script's blocks had an input change, per cycle?
usage: block_activity.py <design.map> <reference states> [cycles]
A block must run if a state bit it reads changed since the previous cycle. RAM
contents are not considered: a RAM block whose ports did not change counts as idle."""
import struct
import sys

import numpy as np

f = open(sys.argv[1], "rb")
blocks, stages, slot, _, cycles, nstart, ndata, nstate = struct.unpack("<8Q", f.read(64))
start = np.fromfile(f, "<u8", nstart).astype(int)
data = np.fromfile(f, "<u4", ndata)
n = min(cycles, int(sys.argv[3]) if len(sys.argv) > 3 else 2000)
inp = np.fromfile(f, "<u4", (n + 1) * slot).reshape(-1, slot)
out = np.fromfile(sys.argv[2], "<u4", (n + 1) * slot).reshape(-1, slot)
# slot c is what cycle c reads; its outputs land in slot c + 1
flips_in = (out[1:n] | 0) ^ out[0 : n - 1]
flips_out = out[2 : n + 1] ^ out[1:n]
active, ram, empty, parts, words = [], 0, 0, 0, []
for b in range(blocks * stages):
    pi, end = start[b], start[b + 1]
    hit, has_ram, any_part = np.zeros(n - 1, bool), False, False
    while pi < end:
        nbs, last, nio, io_off, nram, _, rounds, _ = (int(x) for x in data[pi : pi + 8])
        if nbs == 0:
            break
        any_part, parts, has_ram = True, parts + 1, has_ram or nram > 0
        rd = data[pi + 256 : pi + 256 + 512 * rounds].reshape(-1, 2)
        rd = rd[rd[:, 1] != 0]
        late = rd[:, 0] >> 31 != 0
        hit |= ((flips_in[:, rd[~late, 0]] & rd[~late, 1]) != 0).any(1)
        hit |= ((flips_out[:, rd[late, 0] & 0x7FFFFFFF] & rd[late, 1]) != 0).any(1)
        pi += 256 + 512 * rounds + 5120 * (nbs + 2)
        assert pi <= end + 256, (b, pi, end)
        if last:
            break
    if not any_part:
        empty += 1
        continue
    ram += has_ram
    active.append(hit)
    words.append(end - start[b])
a, w = np.array(active), np.array(words)
print(f"{len(a)} blocks in use ({ram} with RAM), {parts} parts; an input changed in {100 * a.mean():.1f}% of block runs, "
      f"holding {100 * (a * w[:, None]).sum() / (w.sum() * a.shape[1]):.1f}% of the script; "
      f"cycles with no active block: {100 * (~a.any(0)).mean():.0f}%")
