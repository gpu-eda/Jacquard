#!/usr/bin/env bash
# Compile a model's chunks by several routes; report compile time, then speed.
# usage: languages.sh <generated dir> <c64|bench> <run arguments...>
g=$1 main=$2; shift 2; export g here; here=$(cd "$(dirname "$0")" && pwd); root=$(cd "$here/../../../../.." && pwd); L=/opt/homebrew/opt/llvm/bin
cd "$here"; python3 to_ll.py "$g" "$g/ll"; python3 to_zig.py "$g" "$g/zig"
one() { # label, shim, command with {} for the file's stem and $o for the output dir
  export o=$g/r_$1; mkdir -p "$o"; rm -f "$o"/*
  t=$( { /usr/bin/time -p sh -c "ls '$g' | sed -n 's/^\(model_[0-9]*\)\.inc$/\1/p' | xargs -P 8 -I{} sh -c '$3'" >"$o/log" 2>&1; } 2>&1; grep -aE '^(real|user)' "$o/log" | tail -2 | tr '\n' ' ')
  link "$1" "$2" "$t" "${@:4}"
}
link() {
  if clang++ -std=c++20 -O2 -march=native -w -fbracket-depth=16384 -DW=1 -DXP=0 -DEVENT=1 -I. -I"$g" -I"$root/csrc" $main.cc "$g/shim_$2.cc" "$g/r_$1"/*.o "$root/csrc/spiflash_model.cc" -o "$g/r_$1/run" 2>"$g/r_$1/link"; then
    printf '%-16s %s | %s\n' "$1" "$3" "$("$g/r_$1/run" "${ARGS[@]}" | tail -1 | sed 's/; chunks.*//;s/ of [0-9]*; W=1//' | cut -c1-120)"
  else printf '%-16s %s | FAILED: %s\n' "$1" "$3" "$(head -c 200 "$g/r_$1/link")"; fi
}
ARGS=("$@")
for x in 0 2; do one llvm-O$x c "$L/llc -O$x -mcpu=apple-m4 -filetype=obj $g/ll/{}.ll -o \$o/{}.o"; done
one llvm-opt-O1 c "$L/opt -O1 -mcpu=apple-m4 $g/ll/{}.ll | $L/llc -O2 -mcpu=apple-m4 -filetype=obj -o \$o/{}.o"
one zig-fast c "cd \$o; zig build-obj -O ReleaseFast --cache-dir \$o/cache-{} $g/zig/{}.zig -femit-bin=\$o/{}.o"
export CXXF="-std=c++20 -O2 -march=native -w -DW=1 -DXP=0 -DEVENT=1 -I$here -I$g"  # xargs allows only short commands
one cpp-O2 cpp "clang++ \$CXXF -DPART={}.inc -c part.cc -o \$o/{}.o"
for x in none speed; do mkdir -p "$g/r_cl-$x"; rm -f "$g/r_cl-$x"/*; link cl-$x jit "$( { /usr/bin/time -p jit/target/release/aigjit "$g" "$g/r_cl-$x" $x 8 >/dev/null; } 2>&1 | grep -E 'real|user' | tr '\n' ' ')"; done
