#!/usr/bin/env bash
# Checks the four variants of the simulation kernel (Decision 0029) against each
# other: timing on or off, X-propagation on or off. Turning timing on mustn't
# change any value or X, and turning X on mustn't change the violations. Arrival
# times are compared with tests/kernel_variants/expected/.
#
# The delays in tests/kernel_variants/*.jtir are made up, so that setup and hold
# are violated often.
#
#   JACQUARD_BIN=target/release/jacquard bash scripts/ci/kernel_variant_check.sh
#
# With --update, writes the expected files instead of checking them.
set -euo pipefail

BIN="${JACQUARD_BIN:-target/release/jacquard}"
KV=tests/kernel_variants
OUT="$(mktemp -d)"
trap 'rm -rf "$OUT"' EXIT

fail() {
  echo "ERROR: $1"
  exit 1
}

# check <design> <netlist> <stimulus> <setup and hold violations> [sim options]
check() {
  local design="$1" netlist="$2" stimulus="$3" expected="$4"
  shift 4
  local design_options=("$@")

  # run <name> <timing on> <xprop on> [sim options]
  run() {
    local name="$1" variant="timing=$2, xprop=$3"
    shift 3
    RUST_LOG=debug "$BIN" sim "$netlist" "$stimulus" "$OUT/$name.vcd" 1 \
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

  local timing=(--timing-ir "$KV/$design.jtir" --timing-report)
  run plain false false
  run x false true --xprop
  run timing true false "${timing[@]}" "$OUT/timing.json"
  run timing_x true true "${timing[@]}" "$OUT/timing_x.json" --xprop
  run arrivals true false "${timing[@]}" "$OUT/arrivals.json" --timed
  run arrivals_x true true "${timing[@]}" "$OUT/arrivals_x.json" --timed --xprop

  grep -q '^x' "$OUT/x.vcd" || fail "$design: no X in the --xprop run, so it tests nothing"
  cmp "$OUT/plain.vcd" "$OUT/timing.vcd" || fail "$design: timing checks changed a value"
  cmp "$OUT/x.vcd" "$OUT/timing_x.vcd" || fail "$design: timing checks changed a value or an X"

  local name counts
  for name in timing timing_x arrivals arrivals_x; do
    # The GPU doesn't order the events within a cycle.
    jq -S '{stats, violations: (.violations | sort)}' "$OUT/$name.json" > "$OUT/$name.violations"
    cmp "$OUT/timing.violations" "$OUT/$name.violations" || fail "$design: violations differ: $name"
  done
  counts="$(jq -r '"\(.stats.setup_violations) \(.stats.hold_violations)"' "$OUT/timing.json")"
  [ "$counts" = "$expected" ] || fail "$design: expected $expected violations, got $counts"

  for name in arrivals arrivals_x; do
    if [ -n "$UPDATE" ]; then
      cp "$OUT/$name.vcd" "$KV/expected/$design.$name.vcd"
    else
      cmp "$OUT/$name.vcd" "$KV/expected/$design.$name.vcd" || fail "$design: $name differ"
    fi
  done
  echo "all four kernel variants agree on $design"
}

UPDATE=""
if [ "${1:-}" = --update ]; then
  UPDATE=1
  mkdir -p "$KV/expected"
fi

check xprop_demo tests/xprop_cosim/xprop_demo_synth.gv tests/xprop_cosim/xprop_demo_stim.vcd "43 43"
# Two RAMs, 90 flops and two major stages. The run is short because CUDA and HIP
# keep at most 1,024 violations per run.
check multi_mem tests/multi_mem_cosim/multi_mem_dut_synth.gv \
  tests/multi_mem_cosim/sim_stimulus.vcd "600 298" --level-split 6 --max-clock-edges 50
