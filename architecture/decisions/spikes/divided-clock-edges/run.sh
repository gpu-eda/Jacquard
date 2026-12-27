#!/usr/bin/env bash
# Print the reference behaviour of a clock crossing into its own divide-by-2.
# Needs Icarus Verilog. Run from any directory.
set -euo pipefail
cd "$(dirname "$0")"
out="$(mktemp -d)"
trap 'rm -rf "$out"' EXIT
for q in "" "#500"; do
    iverilog -DD= "-DQ=$q" -o "$out/ref" dut.v tb.v
    for reset in 4 5; do
        echo "data flop delay '${q:-none}', $reset reset cycles"
        vvp "$out/ref" "+reset=$reset" | grep -v finish
    done
done
