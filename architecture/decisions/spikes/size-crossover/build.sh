#!/usr/bin/env bash
# Build one Verilated netlist. Usage: build.sh <dir with gl.v and ports.inc> <threads>
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd); d=$(cd "$1" && pwd)
verilator --cc --exe --build -j 5 -O3 --x-assign fast --x-initial fast --noassert --threads "$2" \
  --output-split 20000 --Mdir "$d/obj_$2" -Wno-fatal -Wno-lint -Wno-style --top-module gltop \
  "$d/gl.v" "$here/main.cc" -CFLAGS "-O3 -march=native -I$d" -o sim
