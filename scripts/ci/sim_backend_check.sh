#!/usr/bin/env bash
# Checks that `jacquard sim` writes the same VCD on the GPU and with
# `--backend cpu`, with and without --xprop, and on one to four threads. Needs a binary
# built for a GPU, and that GPU.
#
#   JACQUARD_BIN=target/release/jacquard bash scripts/ci/sim_backend_check.sh
set -euo pipefail

BIN="${JACQUARD_BIN:-target/release/jacquard}"
OUT="$(mktemp -d)"
trap 'rm -rf "$OUT"' EXIT

# The violations in the log of the last run, without the time and colour of each line.
violations() {
  sed -n 's/.*\(\[cycle [0-9]*\] [A-Z]* VIOLATION\)/\1/p' "$OUT/log"
}

# Run both backends and compare their output. "BACKEND" in an option is replaced.
# run_both <netlist> <stimulus> [sim options...]
run_both() {
  local netlist="$1" stimulus="$2" backend
  shift 2
  for backend in gpu cpu; do
    "$BIN" sim "$netlist" "$stimulus" "$OUT/$backend.vcd" 1 --backend "$backend" \
      "${@//BACKEND/$backend}" > "$OUT/log" 2>&1 || {
      cat "$OUT/log"
      echo "ERROR: sim $netlist $* failed with --backend $backend"
      exit 1
    }
  done
  cmp "$OUT/gpu.vcd" "$OUT/cpu.vcd" || {
    echo "ERROR: the GPU and CPU backends differ on $netlist $*"
    exit 1
  }
  violations > "$OUT/violations"

  # Any number of threads gives the same outputs, and the same violations in the same
  # order. These runs are too short to use threads unless told when.
  local threads
  for threads in 2 3 4; do
    "$BIN" sim "$netlist" "$stimulus" "$OUT/cpu$threads.vcd" 1 --backend cpu \
      --threads "$threads" --divide-at-edge 3 "${@//BACKEND/cpu$threads}" > "$OUT/log" 2>&1 || {
      cat "$OUT/log"
      echo "ERROR: sim $netlist $* failed on $threads threads"
      exit 1
    }
    grep -q "Divided the design for" "$OUT/log" || {
      cat "$OUT/log"
      echo "ERROR: sim $netlist $* didn't use $threads threads, so it tests nothing"
      exit 1
    }
    violations > "$OUT/violations$threads"
    if ! cmp "$OUT/cpu.vcd" "$OUT/cpu$threads.vcd" ||
      ! cmp "$OUT/violations" "$OUT/violations$threads"; then
      echo "ERROR: $threads threads and one differ on $netlist $*"
      exit 1
    fi
  done
}

check() {
  run_both "$1" "$2"
  run_both "$1" "$2" --xprop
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

# Outputs on the same net as a memory's read data and another clock's flop (#342).
run_both tests/shared_output_net/dut.gv tests/shared_output_net/sim_stimulus.vcd
echo "same on both backends: tests/shared_output_net/dut.gv"

# Clocks that the design divides itself.
CROSSING=tests/derived_clock_crossing
run_both $CROSSING/dut_synth.gv $CROSSING/sim_stimulus.vcd
echo "same on both backends: $CROSSING/dut_synth.gv"

# The same timing report too, in any order within a cycle. A flop's place in the state
# differs between the backends, so leave out the word and bit.
check_report() {
  local design="$1" xprop backend threads
  shift
  for xprop in "" --xprop; do
    run_both "$@" --timing-ir "tests/kernel_variants/$design.jtir" --clock-period 25000 --timed $xprop \
      --timing-report "$OUT/BACKEND.json" --timing-report-max-violations 0 --max-clock-edges 50
    for backend in gpu cpu; do
      jq -S '{stats, violations: (.violations
        | map(del(.word_id) | .site |= sub("\\[bit .*"; "")) | sort)}' \
        "$OUT/$backend.json" > "$OUT/$backend.report"
    done
    cmp "$OUT/gpu.report" "$OUT/cpu.report" || {
      echo "ERROR: the GPU and CPU backends report different timing on $design $xprop"
      exit 1
    }
    jq -e '.violations | length > 0' "$OUT/cpu.report" > /dev/null || {
      echo "ERROR: $design $xprop has no violations, so it tests nothing"
      exit 1
    }
    for threads in 2 3 4; do
      cmp "$OUT/cpu.json" "$OUT/cpu$threads.json" || {
        echo "ERROR: $threads threads and one report different timing on $design $xprop"
        exit 1
      }
    done
  done
  echo "same timing report on both backends: $design"
}

check_report xprop_demo tests/xprop_cosim/xprop_demo_synth.gv tests/xprop_cosim/xprop_demo_stim.vcd
check_report multi_mem tests/multi_mem_cosim/multi_mem_dut_synth.gv tests/multi_mem_cosim/sim_stimulus.vcd

# Stop with this error: stops_with <error> <jacquard arguments...>
stops_with() {
  local error="$1"
  shift
  if "$BIN" "$@" > "$OUT/log" 2>&1 || ! grep -qe "$error" "$OUT/log"; then
    cat "$OUT/log"
    echo "ERROR: this should stop with \"$error\": $*"
    exit 1
  fi
}
ASSERT=(sim tests/assert_test/assert_synth.gv tests/assert_test/assert_fail.vcd "$OUT/none.vcd" 1 --backend cpu)
# Without delays, a report would look as if every flop passed, and a period does nothing.
stops_with "need a source of delays" "${ASSERT[@]}" --timing-report "$OUT/none.json"
stops_with "--clock-period needs a source of delays" "${ASSERT[@]}" --clock-period 25000
# Profiling writes no VCD.
stops_with "doesn't work with --output-vcd" cosim tests/multi_mem_cosim/multi_mem_dut_synth.gv \
  --config tests/multi_mem_cosim/sim_config.json --gpu-profile --output-vcd "$OUT/none.vcd"
echo "options that can't work stop the run"

# --liberty overrides SKY130's descriptor (Decision 0040). Every value in this file is 0.01 ns.
if ! "$BIN" dump-paths $TT/inv_chain_pnr/inv_chain.v --liberty $TT/inv_chain_pnr/cells.lib \
  --clock-period 25000 > "$OUT/log" 2>&1 || ! grep -q "setup slack 24820 ps" "$OUT/log"; then
  cat "$OUT/log"
  echo "ERROR: the delays aren't those of --liberty"
  exit 1
fi
echo "--liberty overrides the descriptor"
