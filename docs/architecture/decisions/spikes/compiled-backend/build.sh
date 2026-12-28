#!/usr/bin/env bash
# Build one variant. usage: build.sh <generated dir> <W> <XP> <EVENT> [extra flags]
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd); g=$(cd "$1" && pwd); d=$g/w$2x$3e$4; mkdir -p "$d"
f="-std=c++20 -O2 -march=native -fbracket-depth=16384 -DW=$2 -DXP=$3 -DEVENT=$4 -I$here -I$g ${5:-}"
CXX=${CXX:-clang++}
export f d here CXX
ls "$g" | grep '^model_.*inc$' | xargs -P "${JOBS:-6}" -n 1 sh -c '$CXX $f -DPART=$0 -c $here/part.cc -o $d/$0.o'
root=$(cd "$here/../../../../.." && pwd); main=${MAIN:-bench}
$CXX $f -I"$root/csrc" "$here/$main.cc" "$d"/model_*.o "$root/csrc/spiflash_model.cc" -o "$d/$main"
