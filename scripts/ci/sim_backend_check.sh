#!/usr/bin/env bash
# Checks that `jacquard sim` writes the same VCD on the GPU and with
# `--backend cpu`, with and without --xprop. Needs a binary built for a GPU, and that GPU.
#
#   JACQUARD_BIN=target/release/jacquard bash scripts/ci/sim_backend_check.sh
set -euo pipefail

BIN="${JACQUARD_BIN:-target/release/jacquard}"
OUT="$(mktemp -d)"
trap 'rm -rf "$OUT"' EXIT

check() {
  for xprop in "" --xprop; do
    for backend in gpu cpu; do
      "$BIN" sim "$1" "$2" "$OUT/$backend.vcd" 1 --backend "$backend" $xprop > "$OUT/log" 2>&1 || {
        cat "$OUT/log"
        echo "ERROR: sim $1 $xprop failed with --backend $backend"
        exit 1
      }
    done
    cmp "$OUT/gpu.vcd" "$OUT/cpu.vcd" || {
      echo "ERROR: the GPU and CPU backends differ on $1 $xprop"
      exit 1
    }
  done
  grep -q '^x' "$OUT/cpu.vcd" || {
    echo "ERROR: $1 has no X with --xprop, so it tests nothing"
    exit 1
  }
  echo "same on both backends: $1"
}

TT=tests/timing_test
check "$TT/dff_test_synth.gv" "$TT/dff_test.vcd"
check "$TT/inv_chain_pnr/inv_chain.v" "$TT/inv_chain_pnr/inv_chain_stimulus.vcd"
check tests/assert_test/assert_synth.gv tests/assert_test/assert_fail.vcd
check tests/display_test/display_gates.gv tests/display_test/display_gates.vcd
# 90 flops, one clock domain and two RAMs.
check tests/multi_mem_cosim/multi_mem_dut_synth.gv tests/multi_mem_cosim/sim_stimulus.vcd
