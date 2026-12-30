#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Fetch the Rocket benchmark's netlist and the start of its recorded stimulus.

Usage: python3 prepare.py <out dir>

The full recording is 1.3 GB, so this stops the download after the cycles it needs.
Both files come from a pinned commit of GEM-dataset, and their hashes are checked.
"""

import hashlib
import sys
import urllib.request
from pathlib import Path

COMMIT = "68aa63b1f88a26ed49a0b6aec502f32d1d5b72c2"
BASE = f"https://media.githubusercontent.com/media/gpu-eda/GEM-dataset/{COMMIT}"
# 50,000 cycles of 2,000 ps.
END_PS = 100_000_000
SHA256 = {
    "rocketAIG.gv": "2df756ca490523211f9b2239790a57fe1117d69cf4db4b0c8c0fb3bf0fd41bdf",
    "rocket.vcd": "6403c574c232efffb075c111c9f279ced003890ba7bc66fe3a4cbcd006864ed5",
}


def netlist(out: Path) -> None:
    with urllib.request.urlopen(f"{BASE}/rocketAIG.gv") as src, out.open("wb") as dst:
        while block := src.read(1 << 20):
            dst.write(block)


def stimulus(out: Path) -> None:
    with (
        urllib.request.urlopen(f"{BASE}/rocket.median.vcd") as src,
        out.open("wb") as dst,
    ):
        for line in src:
            if line[:1] == b"#" and int(line[1:]) > END_PS:
                return
            dst.write(line)


def sha256(path: Path) -> str:
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def main() -> None:
    out = Path(sys.argv[1])
    out.mkdir(parents=True, exist_ok=True)
    for name, fetch in (("rocketAIG.gv", netlist), ("rocket.vcd", stimulus)):
        path = out / name
        if not (path.exists() and sha256(path) == SHA256[name]):
            fetch(path)
        if (got := sha256(path)) != SHA256[name]:
            sys.exit(f"{name}: expected sha256 {SHA256[name]}, got {got}")
        print(f"{path}: {path.stat().st_size:,} bytes")


if __name__ == "__main__":
    main()
