"""Fill a dump's input states with random inputs and every clock flag set. usage: stim.py <aig> <map>"""
import struct
import sys
from pathlib import Path

import numpy as np

w = np.fromfile(sys.argv[1], "<u4")
pins = int(w[0])
drv = w[6 : 6 + 3 * (pins + 1)].reshape(-1, 3)
path = Path(sys.argv[2])
raw = bytearray(path.read_bytes())
h = struct.unpack("<8Q", raw[:64])
off = 64 + 8 * h[5] + 4 * h[6]
st = np.frombuffer(raw, "<u4", h[7], off).reshape(-1, h[2]).copy()
rng = np.random.default_rng(1)
for t, pos, _ in drv[(drv[:, 0] == 1) | (drv[:, 0] == 2)]:
    if pos == 0xFFFFFFFF:
        continue
    random = (np.cumsum(rng.random(len(st)) < 0.1) & 1).astype(np.uint32)
    v = np.ones(len(st), np.uint32) if t == 2 else random
    st[:, pos >> 5] |= v << np.uint32(pos & 31)
raw[off:] = st.tobytes()
path.write_bytes(raw)
