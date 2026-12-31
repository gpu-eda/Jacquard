#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Get a benchmark's netlist and stimulus.

Usage: python3 prepare.py <rocket|rocket-dhrystone|fft> <out dir>

Rocket's come from a pinned commit of GEM-dataset. Its full recording is 1.3 GB, so this
stops the download after the cycles it needs. The recording of Rocket running Dhrystone is in
this repo, and dhrystone/record.sh made it. It uses the same netlist, so the two can share
a directory. FFT is a design from LogikBench, which this
synthesizes with a pinned Yosys (through uvx) and gives random samples. The hashes of the
results are checked, so everyone times the same thing.
"""

import hashlib
import lzma
import random
import shutil
import subprocess
import sys
import urllib.request
from pathlib import Path

from designs import DESIGNS

ROCKET = (
    "https://media.githubusercontent.com/media/gpu-eda/GEM-dataset/"
    "68aa63b1f88a26ed49a0b6aec502f32d1d5b72c2"
)
# 50,000 cycles of 2,000 ps.
ROCKET_END_PS = 100_000_000
FFT = (
    "https://raw.githubusercontent.com/zeroasiccorp/logikbench/"
    "58539b81d9c622a6b55a4cabde5d6b1288b9fe1e/logikbench/benchmarks/blocks/fft/rtl/fft.v"
)
DHRYSTONE = Path(__file__).resolve().parent / "dhrystone" / "rocket-dhrystone.vcd.xz"
YOSYS = "yowasp-yosys==0.72.0.0.post1310"
LIBERTY = Path(__file__).resolve().parents[2] / "aigpdk" / "aigpdk_nomem.lib"
SHA256 = {
    "rocketAIG.gv": "2df756ca490523211f9b2239790a57fe1117d69cf4db4b0c8c0fb3bf0fd41bdf",
    "rocket.vcd": "6403c574c232efffb075c111c9f279ced003890ba7bc66fe3a4cbcd006864ed5",
    "rocket-dhrystone.vcd": "d55860c2ad3014e732d9a6eaaef3433bcf88d9cba5042e8676b8b5325de92bfa",
    "fft.v": "13c3d8112518eaf2ca3ff3f1c6f7f22e750a09d9c6bc0e4f4ad560a5f65c4b06",
    "fft.gv": "d3a21996c3a2a710c632c22ee8d5978eb968aac9e543db382563e1ce69aaf60c",
    "fft.vcd": "d5ef840e1cea1bebb6599891f4355db60036ae9b294f68a5e9d468dd527474c2",
}


def download(url: str, out: Path) -> None:
    with urllib.request.urlopen(url) as src, out.open("wb") as dst:
        shutil.copyfileobj(src, dst)


def rocket_stimulus(out: Path) -> None:
    with (
        urllib.request.urlopen(f"{ROCKET}/rocket.median.vcd") as src,
        out.open("wb") as dst,
    ):
        for line in src:
            if line[:1] == b"#" and int(line[1:]) > ROCKET_END_PS:
                return
            dst.write(line)


def rocket_netlist(out: Path) -> None:
    download(f"{ROCKET}/rocketAIG.gv", out)


def dhrystone_stimulus(out: Path) -> None:
    with lzma.open(DHRYSTONE) as src, out.open("wb") as dst:
        shutil.copyfileobj(src, dst)


def fft_netlist(out: Path) -> None:
    # Yosys runs in a sandbox that only sees the current directory, so copy this in.
    shutil.copy(LIBERTY, out.parent)
    library = LIBERTY.name
    script = f"""
        read_verilog -sv fft.v
        synth -flatten -top fft
        dfflibmap -liberty {library}
        opt_clean -purge
        abc -liberty {library}
        opt_clean -purge
        techmap
        abc -liberty {library}
        opt_clean -purge
        write_verilog -noattr -noexpr {out.name}
    """
    commands = "; ".join(line.strip() for line in script.strip().splitlines())
    subprocess.run(
        ["uvx", "--from", YOSYS, "yowasp-yosys", "-q", "-p", commands],
        cwd=out.parent,
        check=True,
    )


def fft_stimulus(out: Path) -> None:
    """A random sample on every cycle after reset, set on the falling edge."""
    samples = random.Random(1)
    with out.open("w") as f:
        f.write(
            "$timescale 1ps $end\n$scope module fft $end\n"
            '$var wire 1 ! clk $end\n$var wire 1 " rst $end\n'
            "$var wire 1 # in_valid $end\n$var wire 16 $ in_real [15:0] $end\n"
            "$var wire 16 % in_imag [15:0] $end\n$upscope $end\n$enddefinitions $end\n"
            f'#0\n0!\n1"\n0#\nb{0:016b} $\nb{0:016b} %\n'
        )
        for cycle in range(DESIGNS["fft"].edges["cpu"]):
            f.write(f"#{cycle * 10_000 + 5_000}\n1!\n#{cycle * 10_000 + 10_000}\n0!\n")
            if cycle == 7:
                f.write('0"\n1#\n')
            if cycle >= 7:
                real, imag = samples.getrandbits(16), samples.getrandbits(16)
                f.write(f"b{real:016b} $\nb{imag:016b} %\n")


MAKERS = {
    "rocketAIG.gv": rocket_netlist,
    "rocket.vcd": rocket_stimulus,
    "rocket-dhrystone.vcd": dhrystone_stimulus,
    "fft.v": lambda out: download(FFT, out),
    "fft.gv": fft_netlist,
    "fft.vcd": fft_stimulus,
}


def sha256(path: Path) -> str:
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def main() -> None:
    if len(sys.argv) != 3 or sys.argv[1] not in DESIGNS:
        sys.exit(__doc__)
    out = Path(sys.argv[2])
    out.mkdir(parents=True, exist_ok=True)
    design = DESIGNS[sys.argv[1]]
    # The RTL comes first, because the netlist can be made from it.
    for name in filter(None, (design.rtl, design.netlist, design.stimulus)):
        path = out / name
        if not (path.exists() and sha256(path) == SHA256[name]):
            MAKERS[name](path)
        if (got := sha256(path)) != SHA256[name]:
            sys.exit(f"{name}: expected sha256 {SHA256[name]}, got {got}")
        print(f"{path}: {path.stat().st_size:,} bytes")


if __name__ == "__main__":
    main()
