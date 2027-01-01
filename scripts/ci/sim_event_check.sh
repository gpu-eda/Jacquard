#!/usr/bin/env bash
# Checks that `jacquard sim` reports assertion failures and $display messages.
#
# The expected counts come from simulating assert_simple.v and display_simple.v
# in Icarus Verilog with the same inputs, and data_out in the golden VCD was
# checked against it too.
#
#   JACQUARD_BIN=target/release/jacquard bash scripts/ci/sim_event_check.sh [sim options]
set -euo pipefail

BIN="${JACQUARD_BIN:-target/release/jacquard}"
OUT="$(mktemp -d)"
trap 'rm -rf "$OUT"' EXIT

fail() {
  echo "ERROR: $1"
  cat "$OUT/log" "$OUT/messages"
  exit 1
}

run() {
  "$BIN" sim "$1.gv" "$2" "$OUT/out.vcd" 1 "${@:3}" > "$OUT/messages" 2> "$OUT/log" || fail "sim $1 exited with an error"
}

run tests/assert_test/assert_synth tests/assert_test/assert_fail.vcd "$@"
grep -q "Total assertion failures: 3$" "$OUT/log" || fail "expected 3 assertion failures"

run tests/display_test/display_gates tests/display_test/display_gates.vcd "$@"
for cell in 42 43; do
  n=$({ grep -o "display at cell $cell" "$OUT/messages" || true; } | wc -l | tr -d ' ')
  [ "$n" -eq 6 ] || fail "expected 6 messages from \$display cell $cell, got $n"
done
# The text comes from a JSON file. These cells are from before gem_formal.v gave long messages several.
run tests/display_test/display_gates tests/display_test/display_gates.vcd \
  --json-path tests/display_test/display_gates_text.json "$@"
diff tests/display_test/expected/display_gates.txt "$OUT/messages" || fail "the messages changed"
# data_out is both a primary output and an argument of the second $display.
diff -q tests/display_test/expected/display_gates.vcd "$OUT/out.vcd" || fail "the output VCD changed"
echo "assertions and displays are reported correctly"
