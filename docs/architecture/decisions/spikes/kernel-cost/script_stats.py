"""How full a mapped script's boomerang stages are. usage: script_stats.py <file.map>..."""
# /// script
# dependencies = ["numpy"]
# ///
import struct
import sys
import zlib

import numpy as np

STAGE = 256 * 4 * 5
for path in sys.argv[1:]:
    raw = open(path, "rb").read()
    blocks, majors, *_, n_start, n_data, _ = struct.unpack("<8Q", raw[:64])
    start = np.frombuffer(raw, "<u8", n_start, 64)
    data = np.frombuffer(raw, "<u4", n_data, 64 + 8 * n_start)
    stages, deepest, shuffles = 0, 0, []
    parts = 0
    for at in range(blocks * majors):
        pi, depth = int(start[at]), 0
        while data[pi]:
            ns, last, rounds = int(data[pi]), data[pi + 1], int(data[pi + 6])
            body = pi + 256 * (1 + 2 * rounds)
            s = data[body : body + ns * STAGE].reshape(ns, 5, 1024)
            shuffles.append(s[:, :4].reshape(-1))
            stages, depth, parts = stages + ns, depth + ns, parts + 1
            pi = body + ns * STAGE + 2 * STAGE  # SRAM and write-out sections
            if last:
                break
        assert depth == 0 or pi == int(start[at + 1]), (at, pi, int(start[at + 1]))
        deepest = max(deepest, depth)
    sh = np.concatenate(shuffles)
    idx = sh.view("<u2")
    total = int(start[-1] - start[0]) * 4
    print(f"{path.split('/')[-1]}: {total / 1e6:.2f} MB, {parts} partitions, {stages} stages "
          f"({stages * STAGE * 4 / total:.0%} of script), deepest block {deepest}; "
          f"shuffle entries non-zero {np.count_nonzero(idx) / idx.size:.0%}; "
          f"zlib of shuffles {len(zlib.compress(sh[: 1 << 20].tobytes(), 6)) / min(sh.nbytes, 4 << 20):.0%}")
