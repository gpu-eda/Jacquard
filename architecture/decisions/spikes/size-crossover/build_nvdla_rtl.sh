#!/usr/bin/env bash
# Build NVDLA's RTL with the netlist harness. The Verilog comes from github.com/nvdla/hw,
# branch nv_small, built with `./tools/bin/tmake -build vmod`.
# Usage: build_nvdla_rtl.sh <hw checkout> <generated vmod> <dir with ports.inc> <threads>
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd); hw=$1; vmod=$(cd "$2" && pwd); d=$(cd "$3" && pwd)
sed "s#../../outdir/nv_small/vmod#$vmod#" "$hw/verif/verilator/verilator_nv_small.f" > "$d/nv.f"
echo "-I$vmod/rams/model" >> "$d/nv.f"  # NVIDIA's list leaves out some RAM models
verilator --cc --exe --build -j 5 --no-timing -O3 --x-assign fast --x-initial fast --noassert \
  --threads "$4" --output-split 20000 --Mdir "$d/obj_$4" -Wno-fatal -Wno-lint -Wno-style \
  --prefix Vgltop -f "$d/nv.f" "$here/main.cc" -CFLAGS "-O3 -march=native -I$d" -o sim
