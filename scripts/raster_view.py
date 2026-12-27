# SPDX-License-Identifier: Apache-2.0
"""Show the frames that a cosim raster sink sends (docs/raster-sinks.md).

    python3 scripts/raster_view.py /tmp/video.sock                # live window
    python3 scripts/raster_view.py /tmp/video.sock --headless     # one line per frame
    python3 scripts/raster_view.py /tmp/video.sock --ppm-dir out/ # save each frame

Start it before or after cosim: it waits for the socket. Needs only the standard
library. The window needs tkinter.
"""

from __future__ import annotations

import argparse
import queue
import socket
import struct
import threading
import time
import zlib
from collections.abc import Iterator
from pathlib import Path
from typing import NamedTuple

HEADER = struct.Struct("<4sIQ6I")

# The C64's 16 colours (Pepto's measurements).
C64_PALETTE = bytes.fromhex(
    "000000 ffffff 68372b 70a4b2 6f3d86 588d43 352879 b8c76f"
    "6f4f25 433900 9a6759 444444 6c6c6c 9ad284 6c5eb5 959595"
)


class Frame(NamedTuple):
    index: int
    end_edge: int
    width: int
    height: int
    data_bits: int
    dropped: int
    crc32: int
    pixels: bytes

    def ppm(self, palette: bytes) -> bytes:
        rgb = b"".join(palette[3 * p : 3 * p + 3] for p in self.pixels)
        return b"P6 %d %d 255\n" % (self.width, self.height) + rgb


def grey_palette(bits: int) -> bytes:
    top = (1 << bits) - 1
    return b"".join(bytes([v * 255 // top] * 3) for v in range(top + 1))


def connect(path: str) -> socket.socket:
    while True:
        sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        try:
            sock.connect(path)
            return sock
        except (FileNotFoundError, ConnectionRefusedError):
            sock.close()
            time.sleep(0.1)


def frames(path: str) -> Iterator[Frame]:
    """Yield frames until cosim closes the socket."""
    with connect(path) as sock, sock.makefile("rb") as stream:
        while len(header := stream.read(HEADER.size)) == HEADER.size:
            magic, *fields, n_bytes = HEADER.unpack(header)
            if magic != b"JQRF":
                raise ValueError(f"not a raster frame: {header[:4]!r}")
            pixels = stream.read(n_bytes)
            if len(pixels) < n_bytes:
                return  # cosim ended in the middle of a frame
            frame = Frame(*fields, pixels)
            if zlib.crc32(pixels) != frame.crc32:
                raise ValueError(f"frame {frame.index}: checksum mismatch")
            yield frame


def show(args: argparse.Namespace) -> None:
    import tkinter as tk

    latest: queue.Queue[tuple[Frame, bytes]] = queue.Queue()

    def receive() -> None:
        for item in handle(args):
            latest.put(item)

    threading.Thread(target=receive, daemon=True).start()
    root = tk.Tk()
    root.title(args.socket)
    label = tk.Label(root)
    label.pack()

    def refresh() -> None:
        item = None
        while not latest.empty():
            item = latest.get()
        if item:
            frame, ppm = item
            image = tk.PhotoImage(data=ppm, format="ppm").zoom(args.scale)
            label.configure(image=image)
            label.image = image  # tkinter keeps no reference of its own
            root.title(f"{args.socket}: frame {frame.index}")
        root.after(50, refresh)

    refresh()
    root.mainloop()


def handle(args: argparse.Namespace) -> Iterator[tuple[Frame, bytes]]:
    for frame in frames(args.socket):
        if args.palette == "c64":
            # A wider pixel uses its low 4 bits.
            palette = C64_PALETTE * (((1 << frame.data_bits) + 15) // 16)
        else:
            palette = grey_palette(frame.data_bits)
        ppm = frame.ppm(palette)
        print(
            f"frame {frame.index} edge {frame.end_edge} {frame.width}x{frame.height} "
            f"dropped {frame.dropped} crc32 {frame.crc32:08x}",
            flush=True,
        )
        if args.ppm_dir:
            args.ppm_dir.mkdir(parents=True, exist_ok=True)
            (args.ppm_dir / f"frame{frame.index:06d}.ppm").write_bytes(ppm)
        yield frame, ppm


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("socket")
    parser.add_argument("--headless", action="store_true", help="no window")
    parser.add_argument(
        "--ppm-dir", type=Path, help="write each frame here (no window)"
    )
    parser.add_argument("--palette", choices=["grey", "c64"], default="grey")
    parser.add_argument("--scale", type=int, default=2, help="window zoom, default 2")
    args = parser.parse_args()
    if args.headless or args.ppm_dir:
        for _ in handle(args):
            pass
    else:
        show(args)


if __name__ == "__main__":
    main()
