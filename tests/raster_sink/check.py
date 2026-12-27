# SPDX-License-Identifier: Apache-2.0
"""Check frame logs of the raster sink fixture against frames computed here.

    python3 check.py <video.jsonl> <cropped.jsonl> [<first frame> <frames> [<missed>]]

`missed` is how many frames ended before the sinks started counting.

The checksums come from dut.v's pixel formula, not from Jacquard.
"""

import json
import sys
import zlib
from pathlib import Path


def pixel(frame: int, x: int, y: int) -> int:
    return (x & 15) ^ ((y & 7) << 1 | x >> 4) ^ (frame & 15)


def with_constant_bit(p: int) -> int:
    """The `video` sink's data nets: pixel[1:0], a constant 1, pixel[3:2]."""
    return p & 3 | 4 | (p >> 2) << 3


def expected_crc(frame: int, width: int, height: int, sink: str) -> str:
    pixels = bytes(
        with_constant_bit(p) if sink == "video" else p & 3
        for y in range(height)
        for x in range(width)
        for p in [pixel(frame, x, y)]
    )
    return f"{zlib.crc32(pixels):08x}"


def main() -> None:
    first, count, missed = [int(a) for a in sys.argv[3:]] + [0, 4, 0][
        len(sys.argv) - 3 :
    ]
    sinks = [("video", 24, 12), ("cropped", 20, 10)]
    for path, (name, width, height) in zip(sys.argv[1:3], sinks, strict=True):
        lines = [json.loads(s) for s in Path(path).read_text().splitlines()]
        assert len(lines) == count, f"{name}: {len(lines)} frames, expected {count}"
        for i, line in enumerate(lines, first):
            want = {
                "sink": name,
                "frame": i,
                # A frame is 24 * 12 pixels of 4 scheduler edges. The first ends at
                # 1806: 8 edges of reset, 161 pixels left of the partial frame, a
                # whole frame, and 2 edges until the strobe rises.
                "end_edge": 1806 + (i + missed) * 24 * 12 * 4,
                "width": width,
                "height": height,
                "dropped": 24 * 12 - width * height,
                # The design's frame 0 is the partial one that the sink skips.
                "crc32": expected_crc(i + missed + 1, width, height, name),
            }
            assert line == want, f"{name}: got {line}, expected {want}"


if __name__ == "__main__":
    main()
