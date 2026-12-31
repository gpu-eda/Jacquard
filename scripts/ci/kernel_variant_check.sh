#!/usr/bin/env bash
# Checks the simulation kernel's two variants, with X-propagation on and off
# (Decision 0029), each with and without a timing report. Asking for one mustn't
# change any value or X. Violation counts are compared with the numbers below, and
# `--timed` output with tests/kernel_variants/expected/.
#
# The delays in tests/kernel_variants/*.jtir are made up, so that setup and hold
# are violated often.
#
#   JACQUARD_BIN=target/release/jacquard bash scripts/ci/kernel_variant_check.sh
#
# With --update, writes the expected files instead of checking them. Set BACKEND=cpu
# to check the compiled CPU backend instead of the GPU's kernels.
set -euo pipefail

BIN="${JACQUARD_BIN:-target/release/jacquard}"
KV=tests/kernel_variants
OUT="$(mktemp -d)"
trap 'rm -rf "$OUT"' EXIT

fail() {
  echo "ERROR: $1"
  exit 1
}

# check <design> <netlist> <stimulus> <violations> [sim options]
# <violations>: setup and hold, then setup and hold with --xprop. A flop is reported
# when its value changes, and X isn't a change if it was X before. Reports that the
# cycle's values rule out don't count (Decision 0033): multi_mem has 2, then 3, for hold.
check() {
  local design="$1" netlist="$2" stimulus="$3" expected="$4"
  shift 4
  local design_options=("$@")

  # run <name> <xprop on> [sim options]
  run() {
    local name="$1" variant="xprop=$2"
    shift 2
    RUST_LOG=debug "$BIN" sim "$netlist" "$stimulus" "$OUT/$name.vcd" 1 \
      --backend "${BACKEND:-gpu}" \
      ${design_options[@]+"${design_options[@]}"} "$@" > "$OUT/$name.log" 2>&1 || {
      cat "$OUT/$name.log"
      fail "$design: sim failed: $name"
    }
    # Metal logs the variant it built.
    if grep -q "Simulation kernel:" "$OUT/$name.log"; then
      grep -q "Simulation kernel: $variant" "$OUT/$name.log" \
        || fail "$design: $name didn't use the kernel with $variant"
    fi
  }

  local timing=(--timing-ir "$KV/$design.jtir" --clock-period 25000 --timing-report)
  run plain false
  run x true --xprop
  run timing false "${timing[@]}" "$OUT/timing.json"
  run timing_x true "${timing[@]}" "$OUT/timing_x.json" --xprop
  run arrivals false "${timing[@]}" "$OUT/arrivals.json" --timed
  run arrivals_x true "${timing[@]}" "$OUT/arrivals_x.json" --timed --xprop

  grep -q '^x' "$OUT/x.vcd" || fail "$design: no X in the --xprop run, so it tests nothing"
  cmp "$OUT/plain.vcd" "$OUT/timing.vcd" || fail "$design: timing checks changed a value"
  cmp "$OUT/x.vcd" "$OUT/timing_x.vcd" || fail "$design: timing checks changed a value or an X"

  local name counts
  counts="$(jq -r '.stats | "\(.setup_violations) \(.hold_violations)"' \
    "$OUT/timing.json" "$OUT/timing_x.json" | paste -sd' ' -)"
  [ "$counts" = "$expected" ] || fail "$design: expected $expected violations, got $counts"
  for name in timing timing_x; do
    # The GPU doesn't order the events within a cycle.
    jq -S '{stats, violations: (.violations | sort)}' "$OUT/$name.json" > "$OUT/a"
    jq -S '{stats, violations: (.violations | sort)}' "$OUT/${name/timing/arrivals}.json" > "$OUT/b"
    cmp "$OUT/a" "$OUT/b" || fail "$design: --timed changed the violations: $name"
  done

  for name in arrivals arrivals_x; do
    if [ -n "$UPDATE" ]; then
      cp "$OUT/$name.vcd" "$KV/expected/$design.$name.vcd"
    else
      cmp "$OUT/$name.vcd" "$KV/expected/$design.$name.vcd" || fail "$design: $name differ"
    fi
  done
  echo "kernel variants agree on $design"
}

UPDATE=""
if [ "${1:-}" = --update ]; then
  UPDATE=1
  mkdir -p "$KV/expected"
fi

check xprop_demo tests/xprop_cosim/xprop_demo_synth.gv tests/xprop_cosim/xprop_demo_stim.vcd "26 26 9 9"
# Two RAMs, 90 flops and two major stages. The run is short because CUDA and HIP
# keep at most 1,024 violation events per run.
check multi_mem tests/multi_mem_cosim/multi_mem_dut_synth.gv \
  tests/multi_mem_cosim/sim_stimulus.vcd "411 413 496 498" --level-split 6 --max-clock-edges 50
