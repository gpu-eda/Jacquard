#!/usr/bin/env bash
# Checks that `jacquard sim` takes RTL with memories, assertions and a $display through
# the built-in synthesis (Decision 0021). Needs a binary with the synth feature.
#
# The counts, and the outputs in the golden VCD, were checked against Icarus Verilog:
# from tests/rtl_onramp, `iverilog -g2012 -o /tmp/ref tb.v fifo.sv && vvp /tmp/ref`.
# The assertion without a clock fails 3 times there and 4 here, where it's checked at every
# clock edge.
#
#   JACQUARD_BIN=target/release/jacquard bash scripts/ci/sim_rtl_check.sh [sim options]
set -euo pipefail

BIN="${JACQUARD_BIN:-target/release/jacquard}"
RTL=tests/rtl_onramp
OUT="$(mktemp -d)"
trap 'rm -rf "$OUT"' EXIT

fail() {
  echo "ERROR: $1"
  cat "$OUT/log" "$OUT/messages"
  exit 1
}

"$BIN" sim "$RTL/fifo.sv" "$RTL/sim_stimulus.vcd" "$OUT/out.vcd" 1 --emit-synth "$OUT/fifo.gv" "$@" \
  > "$OUT/messages" 2> "$OUT/log" || fail "sim exited with an error"

grep -q "RAMGEM_SYNC_" "$OUT/fifo.gv" || fail "the memory wasn't mapped to a RAM"
grep -q 'src = "fifo.sv:35\.' "$OUT/fifo.gv" || fail "the \$display lost its line number"
grep -q "Total assertion failures: 15$" "$OUT/log" || fail "expected 15 assertion failures"
n=$(grep -c "^pop [0-9a-f][0-9a-f]$" "$OUT/messages" || true)
[ "$n" -eq 10 ] || fail "expected 10 messages from \$display, got $n"
diff "$RTL/expected/fifo.vcd" "$OUT/out.vcd" || fail "the output VCD changed"

# Outputs that depend directly on inputs, which change between clock edges. The golden VCD
# is the same as Icarus Verilog's at all times after the first edge (direct_tb.v).
"$BIN" sim "$RTL/direct.sv" "$RTL/direct_stimulus.vcd" "$OUT/out.vcd" 1 "$@" \
  > "$OUT/messages" 2> "$OUT/log" || fail "sim direct.sv exited with an error"
diff "$RTL/expected/direct.vcd" "$OUT/out.vcd" || fail "direct.sv's output VCD changed"

# The text of each $display, which is Icarus Verilog's (display_tb.v). The first run also
# prints Yosys's log, so check a second one, which uses the netlist that the first one cached.
for _ in 1 2; do
  "$BIN" sim "$RTL/display.sv" "$RTL/display_stimulus.vcd" "$OUT/out.vcd" 1 --xprop "$@" \
    > "$OUT/messages" 2> "$OUT/log" || fail "sim display.sv exited with an error"
done
diff "$RTL/expected/display.txt" "$OUT/messages" || fail "display.sv's messages changed"

# cosim prints messages and fails if an assertion does. The counter runs for 46 cycles, so it's 3 three times.
if "$BIN" cosim "$RTL/cosim_events.sv" --config "$RTL/cosim_events.json" "$@" \
  > "$OUT/messages" 2> "$OUT/log"; then
  fail "cosim passed with a failing assertion"
fi
grep -q "^SIMULATION: FAILED (3 assertion failures)$" "$OUT/messages" || fail "expected 3 assertion failures in cosim"
grep " count [0-9]*$" "$OUT/messages" | diff "$RTL/expected/cosim_events.txt" - || fail "cosim's messages changed"

# Of two assertions that read an unknown value, only the one that checks it fails.
if "$BIN" cosim "$RTL/unknown_assert.sv" --config "$RTL/cosim_events.json" --max-clock-edges 30 \
  --xprop "$@" > "$OUT/messages" 2> "$OUT/log"; then
  fail "cosim passed with an assertion of an unknown value"
fi
grep -q "^SIMULATION: FAILED (1 assertion failures)$" "$OUT/messages" || fail "expected 1 unknown assertion to fail"

# A latch is refused, by name.
if "$BIN" sim "$RTL/latch.sv" "$RTL/display_stimulus.vcd" "$OUT/latch.vcd" 1 "$@" > "$OUT/log" 2>&1; then
  fail "a design with a latch ran"
fi
grep -q "    held  latch.sv:9" "$OUT/log" || fail "the error doesn't name the latch"
# A file list, with a package, an include folder, a header beside its source and a define. The
# messages are Icarus Verilog's. They change with a header, so the cache has to notice that.
cp -R "$RTL/several" "$OUT/several"
several() {
  "$BIN" sim "$OUT/several/several.f" "$RTL/display_stimulus.vcd" "$OUT/out.vcd" 1 \
    --emit-synth "$OUT/several.gv" "$@" > "$OUT/messages" 2> "$OUT/log"
}
for start in 1234 4321; do
  sed "s/1234/$start/" "$RTL/several/rtl/beside.svh" > "$OUT/several/rtl/beside.svh"
  # Twice, as the first also prints Yosys's log.
  several "$@" || fail "sim several.f exited with an error"
  several "$@" || fail "sim several.f exited with an error"
  grep -q "^$start + " "$OUT/messages" || fail "a change to an included file was missed"
  if [ "$start" = 1234 ]; then
    diff "$RTL/expected/several.txt" "$OUT/messages" || fail "several.f's messages changed"
  fi
done
grep -q 'src = "rtl/accumulator.sv:14\.' "$OUT/several.gv" || fail "several.f lost a file's name or line"
echo "assign gone = nowhere;" >> "$OUT/several/rtl/beside.svh"
if several "$@"; then
  fail "RTL with an error ran"
fi
grep -q "^    rtl/beside.svh:2:.*error: " "$OUT/log" || fail "the error doesn't name the included file"

# A real design in several files: the RISC-V debug module whose laid-out netlist CI also runs,
# with the same recorded JTAG session and the same check. Only on the CPU backend, where it takes
# under a second.
JTAG=tests/jtag_minimal
"$BIN" cosim "$JTAG/rtl/jtag_minimal.f" --config "$JTAG/sim_config.json" --top-module top \
  --jtag-replay "$JTAG/data/bitbang.rec" --max-clock-edges 150000 --output-vcd "$OUT/jtag.vcd" \
  --backend cpu > "$OUT/messages" 2> "$OUT/log" || fail "cosim jtag_minimal.f exited with an error"
python3 "$JTAG/scripts/check_pass.py" "$OUT/jtag.vcd" || fail "the JTAG session gave another result"

echo "RTL with memories, assertions and a \$display is simulated correctly"
