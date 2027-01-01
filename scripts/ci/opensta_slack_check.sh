#!/usr/bin/env bash
# Compare Jacquard's setup and hold slack with OpenSTA's on every flop of the
# MCU SoC, and of a small design with paths between clock edges. A flop with more slack than OpenSTA gives it could hide a violation.
# Also check that --sdf gives the same results as a file converted beforehand.
#
# Usage: LIBERTY=<sky130_fd_sc_hd__tt_025C_1v80.lib> \
#          bash scripts/ci/opensta_slack_check.sh [output directory]
#
# OPENSTA_TO_IR, FLOP_SLACK and JACQUARD_BIN name prebuilt binaries. OpenSTA is found the way
# opensta-to-ir finds it.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."

: "${LIBERTY:?LIBERTY is required (the SKY130 typical corner)}"
export LIBERTY
OPENSTA_TO_IR="${OPENSTA_TO_IR:-crates/opensta-to-ir/target/release/opensta-to-ir}"
FLOP_SLACK="${FLOP_SLACK:-target/release/examples/flop_slack}"
JACQUARD_BIN="${JACQUARD_BIN:-target/release/jacquard}"
STA="${JACQUARD_OPENSTA_BIN:-$(bash scripts/build-opensta.sh --print-binary || command -v sta)}"
OUT_DIR="${1:-target/opensta-slack}"
mkdir -p "$OUT_DIR"
OUT_DIR="$(cd "$OUT_DIR" && pwd)"

PERIOD_NS=25
NETLIST="$PWD/tests/mcu_soc/data/6_final.v"
export TOP=top SDF="$PWD/tests/mcu_soc/data/6_final.sdf" SDC="$OUT_DIR/clock.sdc"
cat > "$SDC" <<EOF
create_clock -name clock -period $PERIOD_NS [get_ports {io\$clk\$i}]
set_propagated_clock clock
EOF
# OpenSTA can't read the behavioral wrappers around the top module.
# opensta-to-ir strips them itself.
export VERILOG="$OUT_DIR/top.v"
awk '/^module top[ (;]/ { on = 1 } on; on && /^endmodule/ { exit }' "$NETLIST" > "$VERILOG"

"$OPENSTA_TO_IR" --opensta-bin "$STA" --liberty "$LIBERTY" --verilog "$NETLIST" \
  --sdf "$SDF" --sdc "$SDC" --top "$TOP" --output "$OUT_DIR/soc.jtir" \
  > "$OUT_DIR/convert.log" 2>&1 &
convert=$!
OUT="$OUT_DIR/opensta.tsv" "$STA" -no_splash -exit "$PWD/scripts/opensta_slack.tcl" \
  > "$OUT_DIR/opensta.log" 2>&1 &
opensta=$!
failed=""
wait "$convert" || { failed=1; tail -20 "$OUT_DIR/convert.log"; }
wait "$opensta" || { failed=1; tail -20 "$OUT_DIR/opensta.log"; }
[ -z "$failed" ] || exit 1

"$FLOP_SLACK" "$NETLIST" "$TOP" "$OUT_DIR/soc.jtir" "${PERIOD_NS}000" > "$OUT_DIR/jacquard.tsv"
uv run scripts/compare_slack.py "$OUT_DIR/jacquard.tsv" "$OUT_DIR/opensta.tsv" \
  | tee "$OUT_DIR/comparison.txt"
# dump-paths has the same slacks, and a path for each.
"$JACQUARD_BIN" dump-paths "$NETLIST" --top-module "$TOP" --timing-ir "$OUT_DIR/soc.jtir" \
  --clock-period "${PERIOD_NS}000" --limit 1000000 --json \
  > "$OUT_DIR/paths.json" 2> "$OUT_DIR/paths.log" || { tail -20 "$OUT_DIR/paths.log"; exit 1; }
uv run scripts/check_worst_paths.py "$OUT_DIR/paths.json" "$OUT_DIR/jacquard.tsv"

# --sdf converts the same way at the start of a run. So dump-paths has the same paths, and cosim
# the same timing report, here at a period that fails.
sdf=(--sdf "$SDF" --sdc "$SDC" --liberty "$LIBERTY")
JACQUARD_OPENSTA_BIN="$STA" "$JACQUARD_BIN" dump-paths "$NETLIST" --top-module "$TOP" "${sdf[@]}" \
  --limit 1000000 --json > "$OUT_DIR/paths-sdf.json" 2> "$OUT_DIR/paths-sdf.log" ||
  { tail -20 "$OUT_DIR/paths-sdf.log"; exit 1; }
cmp "$OUT_DIR/paths.json" "$OUT_DIR/paths-sdf.json"
cosim_report() {
  local report="$OUT_DIR/$1.json"
  shift
  JACQUARD_OPENSTA_BIN="$STA" "$JACQUARD_BIN" cosim "$NETLIST" --top-module "$TOP" --backend cpu \
    --config tests/mcu_soc/sim_config_selfcontained.json --max-clock-edges 2000 \
    --clock-period 12500 --override-sdc-period "${PERIOD_NS}000" --timing-report "$report" "$@" \
    > "$report.log" 2>&1 || { tail -20 "$report.log"; exit 1; }
  jq 'del(.metadata.timing_source)' "$report" > "$report.compare"
}
cosim_report cosim --timing-ir "$OUT_DIR/soc.jtir"
cosim_report cosim-sdf "${sdf[@]}"
cmp "$OUT_DIR/cosim.json.compare" "$OUT_DIR/cosim-sdf.json.compare"
jq -e '.violations != [] and .metadata.clock_overrides != []' "$OUT_DIR/cosim-sdf.json" > /dev/null ||
  { echo "ERROR: the report has no violations or no override, so it tests nothing"; exit 1; }
echo "same paths and same timing report from --sdf as from a converted file"

# --sdf finds the top module in the netlist, not from the file's name. It stops if the SDF is for
# another design, and shows what OpenSTA said if that fails.
chain=tests/timing_test/inv_chain_pnr
cp "$chain/inv_chain.v" "$OUT_DIR/other_name.v"
echo "no_such_command" > "$OUT_DIR/bad.sdc"
convert() {
  JACQUARD_OPENSTA_BIN="$STA" "$JACQUARD_BIN" dump-paths --clock-period 10000 "$@" \
    > "$OUT_DIR/convert.log" 2>&1
}
expect() {
  grep -q "$1" "$OUT_DIR/convert.log" ||
    { tail -20 "$OUT_DIR/convert.log"; echo "ERROR: expected \"$1\""; exit 1; }
}
chain_sdf=(--sdf "$chain/inv_chain_test.sdf" --liberty "$chain/cells.lib")
convert "$OUT_DIR/other_name.v" "${chain_sdf[@]}" || { tail -20 "$OUT_DIR/convert.log"; exit 1; }
expect "the SDF gave 39 of the design's 43"
! convert tests/clock_edge_slack/top.v --sdf "$chain/inv_chain_test.sdf" --liberty "$LIBERTY" ||
  { echo "ERROR: an SDF of another design was accepted"; exit 1; }
expect "the SDF gave no delay or check"
expect "instance dff_in not found"
! convert "$chain/inv_chain.v" "${chain_sdf[@]}" --sdc "$OUT_DIR/bad.sdc" ||
  { echo "ERROR: a broken SDC was accepted"; exit 1; }
expect "no_such_command"
echo "--sdf finds the top module, and says what's wrong with its inputs"

# Paths between the edges of one clock, and of clocks divided from it.
EDGES="$PWD/tests/clock_edge_slack"
unset SDF
export TOP=top VERILOG="$EDGES/top.v" SDC="$EDGES/clocks.sdc"
"$OPENSTA_TO_IR" --opensta-bin "$STA" --liberty "$LIBERTY" --verilog "$VERILOG" \
  --sdc "$SDC" --top "$TOP" --output "$OUT_DIR/edges.jtir" > "$OUT_DIR/convert-edges.log" 2>&1 \
  || { tail -20 "$OUT_DIR/convert-edges.log"; exit 1; }
OUT="$OUT_DIR/opensta-edges.tsv" "$STA" -no_splash -exit "$PWD/scripts/opensta_slack.tcl" \
  > "$OUT_DIR/opensta-edges.log" 2>&1 || { tail -20 "$OUT_DIR/opensta-edges.log"; exit 1; }
"$FLOP_SLACK" "$VERILOG" "$TOP" "$OUT_DIR/edges.jtir" "$EDGES/sim_config.json" \
  > "$OUT_DIR/jacquard-edges.tsv"
uv run scripts/compare_slack.py "$OUT_DIR/jacquard-edges.tsv" "$OUT_DIR/opensta-edges.tsv" \
  | tee "$OUT_DIR/comparison-edges.txt"
