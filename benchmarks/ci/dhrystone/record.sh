#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Record Rocket running Dhrystone, as rocket-dhrystone.vcd.xz beside this script.
# Usage: record.sh <dir from "prepare.py rocket-dhrystone">
# Only needed to change the recording. It wants Verilator and a RISC-V GCC (riscv64-elf-gcc
# from Homebrew, or set RISCV_PREFIX). Another version of GCC gives another recording, so
# update the hash in prepare.py afterwards. The checked-in one is from GCC 16.2.0.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd); dir=$(cd "$1" && pwd)
prefix=${RISCV_PREFIX:-riscv64-elf-}
cycles=$(python3 -c "import sys; sys.path.insert(0, sys.argv[1])
from designs import DESIGNS; print(DESIGNS['rocket-dhrystone'].edges['cpu'])" "$here/..")
work="$dir/record"; mkdir -p "$work/include/sys"; cd "$work"

fetch() { # <repo> <commit> <dir>
  [ -d "$3" ] && return
  git init -q "$3.new"
  git -C "$3.new" fetch -q --depth 1 "https://github.com/$1.git" "$2"
  git -C "$3.new" checkout -q FETCH_HEAD
  mv "$3.new" "$3"
}
fetch riscv-software-src/riscv-tests 7cd98fb4c6c96ef2b9c98f232a3538d444eb089e tests
fetch riscv/riscv-test-env 6de71edb142be36319e380ce782c3d1830c65d68 env

# Homebrew's compiler has no C library. These are all that Dhrystone wants from one.
echo '#include <stdint-gcc.h>' > include/stdint.h
echo '#define alloca __builtin_alloca' > include/alloca.h
echo '#define SIGABRT 6' > include/sys/signal.h
echo '#include <stddef.h>
int printf(const char*, ...);' > include/stdio.h
echo '#include <stddef.h>
void* memcpy(void*, const void*, size_t); void* memset(void*, int, size_t);
size_t strlen(const char*); size_t strnlen(const char*, size_t);
int strcmp(const char*, const char*); char* strcpy(char*, const char*);' > include/string.h

# The flags are from riscv-tests' own Makefile.
src=tests/benchmarks
"${prefix}gcc" -isystem include -Ienv -I$src/common -I$src/dhrystone -DPREALLOCATE=1 \
  -mcmodel=medany -static -std=gnu99 -O2 -ffast-math -fno-common -fno-builtin-printf \
  -fno-tree-loop-distribute-patterns -Wno-implicit-int -Wno-implicit-function-declaration \
  -march=rv64gc -mabi=lp64d -o dhrystone.elf $src/dhrystone/*.c $src/common/*.c $src/common/*.S \
  -nostdlib -nostartfiles -lgcc -T $src/common/test.ld
"${prefix}objcopy" -O binary dhrystone.elf dhrystone.bin
# Arr_2_Glob[8][7], which every pass through Dhrystone increments, and the int before it.
array=$("${prefix}nm" dhrystone.elf | awk '$3 == "Arr_2_Glob" {print $1}')
[ -n "$array" ] || { echo "Arr_2_Glob isn't in the program" >&2; exit 1; }
address=$(printf '%x' $((0x$array + (8 * 50 + 6) * 4)))

python3 "$here/../netlist_for_verilator.py" "$dir/rocketAIG.gv" .
verilator --cc --exe --build -j 0 -O3 --x-assign fast --x-initial fast --noassert \
  --output-split 20000 --Mdir obj -Wno-fatal -Wno-lint -Wno-style --top-module gltop \
  gl.v "$here/record.cc" -CFLAGS "-O3 -I$work" -o record
obj/record dhrystone.bin "$cycles" "$address" rocket-dhrystone.vcd
xz -9e -c rocket-dhrystone.vcd > "$here/rocket-dhrystone.vcd.xz"
shasum -a 256 rocket-dhrystone.vcd
