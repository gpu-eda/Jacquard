#!/usr/bin/env bash
# Checks that `jacquard cosim` gives the same results by default and with
# `--backend cpu`. The default is the GPU, or the CPU reference backend in a binary
# built without one. Only Metal has X for RAMs in cosim. Set NO_X_FOR_RAMS=1 on the
# others, and designs with RAMs run only without --xprop.
#
#   JACQUARD_BIN=target/release/jacquard bash scripts/ci/cosim_backend_check.sh
set -euo pipefail

BIN="${JACQUARD_BIN:-target/release/jacquard}"
OUT="$(mktemp -d)"
trap 'rm -rf "$OUT"' EXIT
mkdir -p target/test-out

# With and without --xprop.
# check <edges> <file that the run writes, or ""> <netlist> <cosim options>
check() {
  compare "$@"
  if [ "${NO_X_FOR_RAMS:-0}" = 1 ] && grep -q "RAMGEM" "$3"; then
    echo "same on both backends, without --xprop: $3"
    return
  fi
  compare "$@" --xprop
  echo "same on both backends: $3"
}

compare() {
  local edges="$1" extra="$2"
  shift 2
  for backend in gpu cpu; do
    [ -z "$extra" ] || rm -f "$extra"
    "$BIN" cosim "$@" --backend "$backend" --max-clock-edges "$edges" \
      --output-vcd "$OUT/$backend.vcd" --stimulus-vcd "$OUT/$backend.in.vcd" \
      > "$OUT/log" 2>&1 || {
      cat "$OUT/log"
      echo "ERROR: cosim $1 failed with --backend $backend"
      exit 1
    }
    grep "UART bytes received" "$OUT/log" > "$OUT/$backend.extra"
    [ -z "$extra" ] || cat "$extra" >> "$OUT/$backend.extra"
  done
  for file in vcd in.vcd extra; do
    cmp "$OUT/gpu.$file" "$OUT/cpu.$file" || {
      echo "ERROR: the backends differ on $1 ($file)"
      exit 1
    }
  done
}

T=tests
check 40 "" $T/xprop_cosim/xprop_demo_synth.gv --top-module xprop_demo \
  --config $T/xprop_cosim/sim_config.json
check 800 "" $T/multi_mem_cosim/multi_mem_dut_synth.gv --top-module multi_mem_dut \
  --config $T/multi_mem_cosim/sim_config.json
# Again with arrival times in the output VCD.
cp "$OUT/cpu.vcd" "$OUT/untimed.vcd"
check 800 "" $T/multi_mem_cosim/multi_mem_dut_synth.gv --top-module multi_mem_dut \
  --config $T/multi_mem_cosim/sim_config.json --timing-ir $T/kernel_variants/multi_mem.jtir --timed
if cmp -s "$OUT/cpu.vcd" "$OUT/untimed.vcd"; then
  echo "ERROR: --timed made no difference to the output, so it tests nothing"
  exit 1
fi
# Timing reports. Each backend has its own places for the state, so those can differ.
for x in "" --xprop; do
  if [ -n "$x" ] && [ "${NO_X_FOR_RAMS:-0}" = 1 ]; then continue; fi
  for backend in gpu cpu; do
    "$BIN" cosim $T/multi_mem_cosim/multi_mem_dut_synth.gv --top-module multi_mem_dut \
      --config $T/multi_mem_cosim/sim_config.json --max-clock-edges 3000 $x \
      --timing-ir $T/kernel_variants/multi_mem.jtir --clock-period 26000 \
      --timing-report "$OUT/report.json" --timing-report-max-violations 0 \
      --backend "$backend" > "$OUT/log" 2>&1 || {
      cat "$OUT/log"
      echo "ERROR: cosim failed with a timing report and --backend $backend"
      exit 1
    }
    jq -S '.stats, ([.violations[] | del(.word_id) | .site |= sub("\\[bit .*"; "")] | sort)' \
      "$OUT/report.json" > "$OUT/$backend.report"
  done
  cmp "$OUT/gpu.report" "$OUT/cpu.report" || {
    echo "ERROR: the backends' timing reports differ"
    exit 1
  }
  jq -se '.[0] | .setup_violations > 0 and .hold_violations > 0 and .setup_ruled_out > 0' \
    "$OUT/cpu.report" > /dev/null || {
    echo "ERROR: the timing reports are too empty to test anything"
    exit 1
  }
done
echo "same timing reports on both backends"
check 40 "" $T/derived_clock/div2_clock_dut_synth.gv --top-module div2_clock_dut \
  --config $T/derived_clock/sim_config.json
check 64 "" $T/derived_clock_crossing/dut_synth.gv --top-module derived_clock_crossing \
  --config $T/derived_clock_crossing/sim_config.json
check 200 "" $T/qspi_psram/qspi_psram_dut_synth.gv --top-module qspi_psram_dut \
  --config $T/qspi_psram/sim_config.json
check 2000 "" $T/qspi_shared_bus/shared_bus_dut_synth.gv --top-module shared_bus_dut \
  --config $T/qspi_shared_bus/sim_config.json
check 10000 target/test-out/dual_uart_events.json $T/dual_uart/dual_uart_synth.gv \
  --top-module dual_uart_top --config $T/dual_uart/sim_config.json
check 200 "$OUT/bus.csv" $T/apb_trace/apb_trace_synth.gv --top-module apb_trace \
  --config $T/apb_trace/sim_config.json --bus-trace-csv "$OUT/bus.csv"
check 6000 target/test-out/raster_frames.jsonl $T/raster_sink/dut_synth.gv \
  --top-module raster_dut --config $T/raster_sink/sim_config.json
