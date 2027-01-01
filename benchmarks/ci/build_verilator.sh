#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Build a design with Verilator: its netlist, once for each number of threads, or its RTL.
# Usage: build_verilator.sh <design> <dir from prepare.py> <threads or "rtl">...
# Writes <dir>/verilator-<threads or "rtl">, and skips any that are there already, and the RTL if
# the design has none.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd); design=$1; dir=$(cd "$2" && pwd); shift 2
file() { python3 -c "import sys; sys.path.insert(0, sys.argv[1])
from designs import DESIGNS; print(getattr(DESIGNS[sys.argv[2]], sys.argv[3]) or '')" "$here" "$design" "$1"; }
netlist=$(file netlist); rtl=$(file rtl)
for kind in "$@"; do
  [ -x "$dir/verilator-$kind" ] && continue
  if [ "$kind" = rtl ] && [ -z "$rtl" ]; then continue; fi
  build="$dir/build-$kind"; mkdir -p "$build"
  # The RTL has the same ports as the netlist, so both use the list this writes.
  python3 "$here/netlist_for_verilator.py" "$dir/$netlist" "$build"
  if [ "$kind" = rtl ]; then
    source=(--top-module "${rtl%.v}" --prefix Vgltop --threads 1 "$dir/$rtl")
  else
    source=(--top-module gltop --threads "$kind" "$build/gl.v")
  fi
  verilator --cc --exe --build -j 0 -O3 --x-assign fast --x-initial fast --noassert \
    --output-split 20000 --Mdir "$build/obj" -Wno-fatal -Wno-lint -Wno-style \
    "${source[@]}" "$here/verilator_main.cc" -CFLAGS "-O3 -I$build" -o sim
  cp "$build/obj/sim" "$dir/verilator-$kind"
done
