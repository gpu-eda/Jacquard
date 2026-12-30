#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Build the Rocket netlist with Verilator, once for each number of threads.
# Usage: build_verilator.sh <dir with rocketAIG.gv> <threads>...
# Writes <dir>/verilator-<threads>, and skips any that are there already.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd); dir=$(cd "$1" && pwd); shift
for threads in "$@"; do
  [ -x "$dir/verilator-$threads" ] && continue
  build="$dir/build-$threads"; mkdir -p "$build"
  python3 "$here/netlist_for_verilator.py" "$dir/rocketAIG.gv" "$build"
  verilator --cc --exe --build -j 0 -O3 --x-assign fast --x-initial fast --noassert \
    --threads "$threads" --output-split 20000 --Mdir "$build/obj" -Wno-fatal -Wno-lint -Wno-style \
    --top-module gltop "$build/gl.v" "$here/verilator_main.cc" -CFLAGS "-O3 -I$build" -o sim
  cp "$build/obj/sim" "$dir/verilator-$threads"
done
