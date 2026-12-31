#!/usr/bin/env bash
# Cosim regression check (backend-agnostic).
#
# Runs `jacquard cosim` regression fixtures with a given build and diffs each
# output against the committed expected golden in `tests/<fixture>/expected/`.
# Those goldens were captured cross-backend: the CpuBackend outputs are
# byte-identical to the Metal golden (Phase 1, #105), so any backend's output
# must match them too.
#
# Backend selection is via the binary (JACQUARD_BIN) — the same goldens gate
# CpuBackend (no features), CUDA, HIP, and Metal.
#
#   cargo build -r --bin jacquard            # no features -> CpuBackend
#   bash scripts/ci/cosim_cpu_check.sh
#   JACQUARD_BIN=target/release/jacquard COSIM_SCOPE=logic bash scripts/ci/cosim_cpu_check.sh
#
# Env:
#   JACQUARD_BIN   path to the jacquard binary (default target/release/jacquard)
#   COSIM_SCOPE    `all` (default) runs every fixture below plus the
#                  checkpoint/resume equivalence checks; `logic` runs only the 4 peripheral-free
#                  xprop_cosim fixtures; `flash` runs only the mcu_soc flash
#                  fixture. `logic` validates the design step alone for a backend
#                  before its GPU UART/bus peripherals land (CUDA/HIP used it for
#                  Phase 2 Stage A; Stage B uses `all`). `flash` is a separate
#                  opt-in scope because the 19.6 MB mcu_soc netlist costs ~40s of
#                  partitioning per run — kept out of `all` so the fast UART/bus
#                  fixtures aren't slowed (Stage C, #105).
set -euo pipefail

BIN="${JACQUARD_BIN:-target/release/jacquard}"
SCOPE="${COSIM_SCOPE:-all}"
if [ ! -x "$BIN" ]; then
    echo "error: jacquard binary not found at '$BIN'" >&2
    echo "       build it first: cargo build -r --bin jacquard" >&2
    exit 2
fi
case "$SCOPE" in
    all|logic|flash|qspi) ;;
    *) echo "error: COSIM_SCOPE must be 'all', 'logic', 'flash', or 'qspi' (got '$SCOPE')" >&2; exit 2 ;;
esac

OUT="$(mktemp -d)"
trap 'rm -rf "$OUT"' EXIT
mkdir -p target/test-out

fails=0
total=0
pass() { echo "PASS  $1"; }
fail() { echo "FAIL  $1"; fails=$((fails + 1)); }

# Run a fixture's semantic checker on its output VCD. Any further arguments go to
# the checker.
content_check() {
    local label="$1"; shift
    total=$((total + 1))
    if python3 "$@" >/dev/null 2>&1; then
        pass "$label"
    else
        fail "$label"
    fi
}

# Run a fixture command; mark fixture as failed if the run itself errors.
run() {
    local label="$1"; shift
    if ! "$@"; then
        echo "  (fixture '$label' command exited non-zero)" >&2
        return 1
    fi
}

# diff an actual output against its committed expected golden.
check() {
    local label="$1" actual="$2" expected="$3"
    total=$((total + 1))
    if [ ! -f "$actual" ]; then
        fail "$label (no output produced at $actual)"
        return
    fi
    if diff -q "$expected" "$actual" >/dev/null 2>&1; then
        pass "$label"
    else
        fail "$label"
        echo "  expected: $expected" >&2
        echo "  actual:   $actual" >&2
        diff "$expected" "$actual" >&2 || true
    fi
}

# Restoring checkpoint `ck` into the given cosim run must fail the design check.
restore_rejected() {
    local label="$1" ck="$2"; shift 2
    local log="$OUT/$label.log"
    total=$((total + 1))
    if ! "$BIN" cosim "$@" --max-clock-edges 1000 --restore "$ck" >"$log" 2>&1 \
        && grep -q "checkpoint: design differs" "$log"; then
        pass "$label"
    else
        fail "$label"
        tail -5 "$log" >&2
    fi
}

# Checkpoint/resume equivalence (Decision 0024). Run EDGES edges straight with
# an output VCD; run SPLIT edges with a checkpoint at SPLIT; resume to EDGES with
# an output VCD. The resumed VCD, after its restored-values block, must be a
# byte-identical suffix of the straight one.
resume_vcd() {
    local label="$1" edges="$2" split="$3"; shift 3
    local d="$OUT/$label"
    mkdir -p "$d"
    total=$((total + 1))
    if "$BIN" "$@" --max-clock-edges "$edges" --output-vcd "$d/straight.vcd" >"$d/straight.log" 2>&1 \
        && "$BIN" "$@" --max-clock-edges "$split" --checkpoint-out "$d/ck" \
            --checkpoint-at "$split" >"$d/ckpt.log" 2>&1 \
        && "$BIN" "$@" --max-clock-edges "$edges" --restore "$d/ck" \
            --output-vcd "$d/resumed.vcd" >"$d/resumed.log" 2>&1 \
        && python3 scripts/ci/check_cosim_resume.py vcd "$d/straight.vcd" "$d/resumed.vcd"; then
        pass "$label"
    else
        fail "$label"
        tail -5 "$d"/*.log >&2 || true
    fi
}

# Edge skipping (Decision 0028) must not change a run. Checkpoint it several
# times with skipping on and off: flops, SRAM and peripheral state must match.
# `want` is `skips`, or the reason the log must give for evaluating every edge.
skip_equiv() {
    local label="$1" want="$2" edges="$3" every="$4"; shift 4
    local d="$OUT/$label" ok=1 mode flag
    mkdir -p "$d"
    total=$((total + 1))
    for mode in on off; do
        flag=(); [ "$mode" = on ] || flag=(--no-edge-skipping)
        "$BIN" cosim "$@" ${flag[@]+"${flag[@]}"} --max-clock-edges "$edges" \
            --checkpoint-out "$d/$mode/{edge}" --checkpoint-every "$every" \
            >"$d/$mode.log" 2>&1 || ok=0
    done
    if [ "$want" = skips ]; then
        grep -qE "Skipped edges: +[1-9]" "$d/on.log" || ok=0
    else
        grep -q "evaluating every edge, because .*$want" "$d/on.log" || ok=0
    fi
    grep -qE "Skipped edges: +0/" "$d/off.log" || ok=0
    if [ "$ok" = 1 ] && [ -n "$(ls "$d/on")" ] && diff -r "$d/on" "$d/off" >"$d/diff.log" 2>&1; then
        pass "$label"
    else
        fail "$label"
        grep -h "Edge skipping\|Skipped edges" "$d"/*.log >&2 || true
        head -5 "$d/diff.log" >&2 || true
    fi
}

# --- xprop_cosim: xprop / 2state / reg-init variants (peripheral-free) ----
# `all` and `logic` run these; `flash`/`qspi` skip straight to their fixture.
if [ "$SCOPE" = all ] || [ "$SCOPE" = logic ]; then
    run xprop_xprop "$BIN" cosim tests/xprop_cosim/xprop_demo_synth.gv \
        --config tests/xprop_cosim/sim_config.json --top-module xprop_demo \
        --max-clock-edges 40 --xprop --output-vcd "$OUT/xprop.vcd" || true
    check xprop "$OUT/xprop.vcd" tests/xprop_cosim/expected/xprop.vcd

    run xprop_2state "$BIN" cosim tests/xprop_cosim/xprop_demo_synth.gv \
        --config tests/xprop_cosim/sim_config.json --top-module xprop_demo \
        --max-clock-edges 40 --output-vcd "$OUT/2state.vcd" || true
    check 2state "$OUT/2state.vcd" tests/xprop_cosim/expected/2state.vcd

    run xprop_noreg "$BIN" cosim tests/xprop_cosim/xprop_demo_synth.gv \
        --config tests/xprop_cosim/sim_config.json \
        --output-vcd "$OUT/noreginit.vcd" --max-clock-edges 100 || true
    check noreginit "$OUT/noreginit.vcd" tests/xprop_cosim/expected/noreginit.vcd

    run xprop_reg "$BIN" cosim tests/xprop_cosim/xprop_demo_synth.gv \
        --config tests/xprop_cosim/sim_config_reginit.json \
        --output-vcd "$OUT/reginit.vcd" --max-clock-edges 100 || true
    check reginit "$OUT/reginit.vcd" tests/xprop_cosim/expected/reginit.vcd
fi

# --- peripheral fixtures (flash/UART/bus) — `all` scope only -------------
if [ "$SCOPE" = all ]; then
    # dual_uart: events JSON lands at a fixed path
    run dual_uart "$BIN" cosim tests/dual_uart/dual_uart_synth.gv \
        --config tests/dual_uart/sim_config.json --top-module dual_uart_top \
        --max-clock-edges 10000 || true
    cp -f target/test-out/dual_uart_events.json "$OUT/dual_uart_events.json" 2>/dev/null || true
    check dual_uart_events "$OUT/dual_uart_events.json" tests/dual_uart/expected/dual_uart_events.json

    # apb_trace: bus-trace CSV (2-state + xprop)
    run apb_trace "$BIN" cosim tests/apb_trace/apb_trace_synth.gv \
        --config tests/apb_trace/sim_config.json --top-module apb_trace \
        --max-clock-edges 200 --bus-trace-csv "$OUT/apb_trace.csv" || true
    check apb_trace "$OUT/apb_trace.csv" tests/apb_trace/expected/apb_trace.csv

    run apb_trace_x "$BIN" cosim tests/apb_trace/apb_trace_synth.gv \
        --config tests/apb_trace/sim_config.json --top-module apb_trace \
        --max-clock-edges 200 --xprop --bus-trace-csv "$OUT/apb_trace_xprop.csv" || true
    check apb_trace_xprop "$OUT/apb_trace_xprop.csv" tests/apb_trace/expected/apb_trace_xprop.csv

    # multi_mem: three QSPI flash instances + two on-chip SRAMs, each with an
    # independent backing store (ADR 0013 plural QSPI, Stage B). The DUT reads a
    # distinct byte from each flash (0xA1/0xB2/0xC3) and each SRAM (0xA1/0xB2)
    # and asserts `all_match`. Golden captured on CpuBackend; byte-identical to
    # the Metal N-instance kernels, so it gates CUDA/HIP/CpuBackend alike.
    run multi_mem "$BIN" cosim tests/multi_mem_cosim/multi_mem_dut_synth.gv \
        --config tests/multi_mem_cosim/sim_config.json --top-module multi_mem_dut \
        --output-vcd "$OUT/multi_mem.vcd" || true
    check multi_mem "$OUT/multi_mem.vcd" tests/multi_mem_cosim/expected/multi_mem_cosim.vcd

    # multi_mem_split: the same design and the same golden, but level-split so
    # the AIG stages. Staging renumbers the endpoint space, and the SRAM
    # storage-offset walk used to read that staged index against the original
    # AIG's `srams` — fine while staging was the identity, out of range (panic)
    # or silently wrong (bad offset) once a design with SRAMs is split (#186).
    # Splitting must not change behaviour, so this diffs the non-split golden.
    run multi_mem_split "$BIN" cosim tests/multi_mem_cosim/multi_mem_dut_synth.gv \
        --config tests/multi_mem_cosim/sim_config.json --top-module multi_mem_dut \
        --level-split 10 --output-vcd "$OUT/multi_mem_split.vcd" || true
    check multi_mem_split "$OUT/multi_mem_split.vcd" tests/multi_mem_cosim/expected/multi_mem_cosim.vcd

    # vcd_axes: the output and stimulus VCDs are written from one run off the
    # same edge_tick and are read together, so they must share a time axis.
    # Both files have to come from a single invocation for the comparison to
    # mean anything, hence its own run rather than a flag on the golden one
    # above. The goldens pin the exact stamps but never stated the
    # *relationship*, which is how #195 stayed latent for two months (#195).
    run vcd_axes "$BIN" cosim tests/multi_mem_cosim/multi_mem_dut_synth.gv \
        --config tests/multi_mem_cosim/sim_config.json --top-module multi_mem_dut \
        --max-clock-edges 40 --output-vcd "$OUT/axes.vcd" \
        --stimulus-vcd "$OUT/axes_stim.vcd" || true
    total=$((total + 1))
    if python3 tests/multi_mem_cosim/check_vcd_axes.py \
        "$OUT/axes.vcd" "$OUT/axes_stim.vcd" >/dev/null 2>&1; then
        pass "vcd_axes"
    else
        fail "vcd_axes"
        python3 tests/multi_mem_cosim/check_vcd_axes.py \
            "$OUT/axes.vcd" "$OUT/axes_stim.vcd" >&2 || true
    fi

    # derived_clock: an on-die ÷2 toggle-FF divider (clkdiv = clk ÷ 2) driving a
    # counter clocked by the DERIVED clock (gpu-eda/Jacquard#185). The config
    # declares clkdiv as a derived clock, and the counter takes its edges from the
    # divider flop (Decision 0027). Without derived-clock support the clock tracer panics. Tiny AIGPDK
    # netlist; golden captured on CpuBackend, byte-identical across backends.
    run derived_clock "$BIN" cosim tests/derived_clock/div2_clock_dut_synth.gv \
        --config tests/derived_clock/sim_config.json --top-module div2_clock_dut \
        --max-clock-edges 40 --output-vcd "$OUT/derived_clock.vcd" || true
    check derived_clock "$OUT/derived_clock.vcd" tests/derived_clock/expected/derived_clock.vcd
    # Content assertion (counter advances +1 per clkdiv rising edge = half rate),
    # independent of the byte-diff.
    content_check derived_clock_content tests/derived_clock/check.py "$OUT/derived_clock.vcd"

    # derived_clock_crossing: signals crossing between a clock and clocks divided
    # from it, against an Icarus reference. Two reset lengths, because a divided
    # clock's phase follows its reset. See tests/derived_clock_crossing/README.md.
    d=tests/derived_clock_crossing
    crossing=("$BIN" cosim "$d/dut_synth.gv" --top-module derived_clock_crossing
        --max-clock-edges 64)
    for resets in 4 5; do
        sed "s/\"reset_cycles\": 4/\"reset_cycles\": $resets/" "$d/sim_config.json" \
            >"$OUT/crossing_$resets.json"
        run "derived_clock_crossing_$resets" "${crossing[@]}" \
            --config "$OUT/crossing_$resets.json" --output-vcd "$OUT/crossing_$resets.vcd" || true
        content_check "derived_clock_crossing_$resets" "$d/check.py" \
            "$OUT/crossing_$resets.vcd" "$resets"
    done
    # The netlist shows its divided clocks, so the config doesn't have to list them.
    python3 - "$d/sim_config.json" "$OUT/crossing_found.json" <<'PY'
import json, sys
config = json.load(open(sys.argv[1]))
config["clocks"] = [clock for clock in config["clocks"] if "net" not in clock]
json.dump(config, open(sys.argv[2], "w"))
PY
    run derived_clock_crossing_found "${crossing[@]}" --config "$OUT/crossing_found.json" \
        --output-vcd "$OUT/crossing_found.vcd" || true
    content_check derived_clock_crossing_found "$d/check.py" "$OUT/crossing_found.vcd" 4
    run derived_clock_crossing_xprop "${crossing[@]}" --xprop --config "$d/sim_config.json" \
        --output-vcd "$OUT/crossing_x.vcd" || true
    content_check derived_clock_crossing_xprop "$d/check.py" "$OUT/crossing_x.vcd" 4

    # --xprop refuses a divider that is still unknown when reset ends. With no
    # reset cycles it warns instead. reg_init makes the divider known, with or
    # without a reset pin of its own.
    reset_div=tests/derived_clock/div2_clock_dut_synth.gv
    unreset_div="$OUT/unreset_div.gv"
    sed "/ _40_ (/,/);/s/\.R(rst_n)/.R(1'h1)/" "$reset_div" >"$unreset_div"
    unknown_divider() { # label netlist reset_cycles reg_init want(ok|warn|refuse)
        local log="$OUT/unknown_divider.log" got=ok
        python3 -c 'import json, sys
c = json.load(open("tests/derived_clock/sim_config.json"))
c["reset_cycles"] = int(sys.argv[1])
c["reg_init"] = [{"name": "clkdiv", "value": 0}] if sys.argv[2] == "init" else []
json.dump(c, open(sys.argv[3], "w"))' "$3" "$4" "$OUT/unknown_divider.json"
        total=$((total + 1))
        "$BIN" cosim "$2" --config "$OUT/unknown_divider.json" --top-module div2_clock_dut \
            --max-clock-edges 40 --xprop >"$log" 2>&1 || got=error
        if grep -q "still unknown when reset ends" "$log"; then got=refuse; fi
        if grep -q "is unknown at the end of the run" "$log"; then got=warn; fi
        if [ "$got" = "$5" ]; then pass "$1"; else fail "$1 (got $got, want $5)"; fi
    }
    unknown_divider unreset_divider "$unreset_div" 4 none refuse
    unknown_divider unreset_divider_no_reset "$unreset_div" 0 none warn
    unknown_divider unreset_divider_reg_init "$unreset_div" 4 init ok
    unknown_divider reset_divider_reg_init "$reset_div" 0 init ok
fi

# --- qspi_psram fixture (writable RAM-mode flash) — `all` + `qspi` scopes ----
# The DUT enters QPI (0x35), quad-writes 0xA5 to 0x000001 (0x38), then quad-reads
# it back (0xEB) and asserts rdata==0xA5. Exercises the writable-store + enter-QPI
# + quad-write extensions of the flash GPU peripheral. Tiny AIGPDK netlist (~160
# cells), so it rides `all` (CpuBackend CI) and also has a dedicated `qspi` scope
# so the GPU test suite can validate it on CUDA/HIP without the full `all` set.
# Golden captured on CpuBackend, byte-identical to the Metal/CUDA/HIP kernels.
# See tests/qspi_psram/README.md.
if [ "$SCOPE" = all ] || [ "$SCOPE" = qspi ]; then
    run qspi_psram "$BIN" cosim tests/qspi_psram/qspi_psram_dut_synth.gv \
        --config tests/qspi_psram/sim_config.json --top-module qspi_psram_dut \
        --max-clock-edges 200 --output-vcd "$OUT/qspi_psram.vcd" || true
    check qspi_psram "$OUT/qspi_psram.vcd" tests/qspi_psram/expected/qspi_psram.vcd
    # Content assertion (write→read round-trip), independent of the byte-diff.
    content_check qspi_psram_content tests/qspi_psram/check.py "$OUT/qspi_psram.vcd"

    # qspi_shared_bus: two flashes on ONE shared SCK/SIO bus, distinct CS. The
    # master reads addr 0 from each in turn; a deselected flash must present
    # high-Z on the shared MISO (CS-gated din injection) or it clobbers the
    # other's read. Regression for the shared-bus arbitration fix. Golden
    # captured on CpuBackend, byte-identical to the Metal/CUDA/HIP kernels.
    # See tests/qspi_shared_bus/README.md.
    run qspi_shared_bus "$BIN" cosim tests/qspi_shared_bus/shared_bus_dut_synth.gv \
        --config tests/qspi_shared_bus/sim_config.json --top-module shared_bus_dut \
        --max-clock-edges 2000 --output-vcd "$OUT/qspi_shared_bus.vcd" || true
    check qspi_shared_bus "$OUT/qspi_shared_bus.vcd" tests/qspi_shared_bus/expected/qspi_shared_bus.vcd
    # Content assertion (each flash returned its own byte), independent of the diff.
    content_check qspi_shared_bus_content tests/qspi_shared_bus/check.py "$OUT/qspi_shared_bus.vcd"

    # qspi_ro_qpi: the qspi_psram DUT against a READ-ONLY flash preloaded with
    # the byte it reads back. A read-only part must still enter QPI and serve
    # its firmware. Regression for #222. See tests/qspi_ro_qpi/README.md.
    run qspi_ro_qpi "$BIN" cosim tests/qspi_psram/qspi_psram_dut_synth.gv \
        --config tests/qspi_ro_qpi/sim_config.json --top-module qspi_psram_dut \
        --max-clock-edges 200 --output-vcd "$OUT/qspi_ro_qpi.vcd" || true
    content_check qspi_ro_qpi_content tests/qspi_ro_qpi/check.py "$OUT/qspi_ro_qpi.vcd"
fi

# --- edge skipping on and off (Decision 0028) — `all` + `qspi` scopes ------
if [ "$SCOPE" = all ] || [ "$SCOPE" = qspi ]; then
    for x in "" --xprop; do
        skip_equiv "skip_qspi_psram${x#-}" skips 200 37 tests/qspi_psram/qspi_psram_dut_synth.gv \
            --config tests/qspi_psram/sim_config.json --top-module qspi_psram_dut $x
        skip_equiv "skip_qspi_shared_bus${x#-}" skips 2000 333 \
            tests/qspi_shared_bus/shared_bus_dut_synth.gv \
            --config tests/qspi_shared_bus/sim_config.json --top-module shared_bus_dut $x
    done
    skip_equiv skip_qspi_ro_qpi skips 200 37 tests/qspi_psram/qspi_psram_dut_synth.gv \
        --config tests/qspi_ro_qpi/sim_config.json --top-module qspi_psram_dut
fi
if [ "$SCOPE" = all ]; then
    skip_equiv skip_multi_mem skips 800 101 tests/multi_mem_cosim/multi_mem_dut_synth.gv \
        --config tests/multi_mem_cosim/sim_config.json --top-module multi_mem_dut
    skip_equiv skip_derived_clock skips 40 13 tests/derived_clock/div2_clock_dut_synth.gv \
        --config tests/derived_clock/sim_config.json --top-module div2_clock_dut
    skip_equiv skip_xprop skips 40 13 tests/xprop_cosim/xprop_demo_synth.gv \
        --config tests/xprop_cosim/sim_config.json --top-module xprop_demo --xprop
    skip_equiv skip_not_crossing "" 64 13 tests/derived_clock_crossing/dut_synth.gv \
        --config tests/derived_clock_crossing/sim_config.json \
        --top-module derived_clock_crossing
    skip_equiv skip_not_uart "a UART samples every edge" 3000 1001 \
        tests/dual_uart/dual_uart_synth.gv \
        --config tests/dual_uart/sim_config.json --top-module dual_uart_top
    skip_equiv skip_not_apb "a bus trace samples every edge" 200 67 \
        tests/apb_trace/apb_trace_synth.gv \
        --config tests/apb_trace/sim_config.json --top-module apb_trace
fi

# --- raster sinks — `all` + `qspi` scopes ----------------------------------
# Frame checksums against ones computed from the DUT's pixel formula, with edge
# skipping on and off and across a checkpoint in the middle of a frame. See
# tests/raster_sink/README.md.
if [ "$SCOPE" = all ] || [ "$SCOPE" = qspi ]; then
    d=tests/raster_sink
    raster=("$BIN" cosim "$d/dut_synth.gv" --top-module raster_dut)
    logs=(target/test-out/raster_frames.jsonl target/test-out/raster_frames_cropped.jsonl)
    raster_check() { # label first-frame frames missed config cosim-args...
        local label="$1" first="$2" frames="$3" missed="$4" config="$5"; shift 5
        rm -f "${logs[@]}"
        run "$label" "${raster[@]}" --config "$config" "$@" >"$OUT/$label.log" 2>&1 || true
        content_check "$label" "$d/check.py" "${logs[@]}" "$first" "$frames" "$missed"
    }
    raster_check raster_sink 0 4 0 "$d/sim_config.json" --max-clock-edges 6000
    raster_check raster_sink_every_edge 0 4 0 "$d/sim_config.json" --max-clock-edges 6000 --no-edge-skipping
    raster_check raster_sink_xprop 0 4 0 "$d/sim_config.json" --max-clock-edges 6000 --xprop
    raster_check raster_sink_before_checkpoint 0 1 0 "$d/sim_config.json" --max-clock-edges 2501 \
        --checkpoint-out "$OUT/raster_ck" --checkpoint-at 2501
    raster_check raster_sink_restored 1 3 0 "$d/sim_config.json" --max-clock-edges 6000 --restore "$OUT/raster_ck"
    # Sinks that differ from the checkpoint's wait for a vsync, and so miss the
    # unfinished frame.
    sed 's/"max_width": 32/"max_width": 30/' "$d/sim_config.json" >"$OUT/raster_resized.json"
    raster_check raster_sink_restored_resized 0 2 2 "$OUT/raster_resized.json" \
        --max-clock-edges 6000 --restore "$OUT/raster_ck"
    skip_equiv skip_raster_sink skips 3000 501 "$d/dut_synth.gv" \
        --config "$d/sim_config.json" --top-module raster_dut
fi

# --- checkpoint/resume equivalence (Decision 0024) — `all` scope ---------
# Splits are chosen inside activity: mid PSRAM transaction, mid UART byte, and
# between derived-clock edges, so a missed piece of state shows up as a diff.
if [ "$SCOPE" = all ]; then
    resume_vcd resume_qspi_psram 200 100 cosim tests/qspi_psram/qspi_psram_dut_synth.gv \
        --config tests/qspi_psram/sim_config.json --top-module qspi_psram_dut
    resume_vcd resume_qspi_psram_late 200 150 cosim tests/qspi_psram/qspi_psram_dut_synth.gv \
        --config tests/qspi_psram/sim_config.json --top-module qspi_psram_dut
    resume_vcd resume_derived_clock 40 21 cosim tests/derived_clock/div2_clock_dut_synth.gv \
        --config tests/derived_clock/sim_config.json --top-module div2_clock_dut
    resume_vcd resume_multi_mem 800 100 cosim tests/multi_mem_cosim/multi_mem_dut_synth.gv \
        --config tests/multi_mem_cosim/sim_config.json --top-module multi_mem_dut
    resume_vcd resume_xprop 40 13 cosim tests/xprop_cosim/xprop_demo_synth.gv \
        --config tests/xprop_cosim/sim_config.json --top-module xprop_demo --xprop
    resume_vcd resume_dual_uart 10000 3001 cosim tests/dual_uart/dual_uart_synth.gv \
        --config tests/dual_uart/sim_config.json --top-module dual_uart_top

    # CDC jitter: the checkpoint run writes no VCD, so this also checks that the
    # jitter streams advance per edge without one. All three runs share one
    # run-params file, so they draw from the same seed.
    python3 -c 'import json, sys
c = json.load(open("tests/derived_clock/sim_config.json"))
c["clocks"][0]["jitter_ps"] = 500
json.dump(c, open(sys.argv[1], "w"))' "$OUT/jitter_config.json"
    resume_vcd resume_jitter 40 21 cosim tests/derived_clock/div2_clock_dut_synth.gv \
        --config "$OUT/jitter_config.json" --top-module div2_clock_dut \
        --run-params "$OUT/jitter_run_params.json"

    # APB bus trace: the CSV rows before and after the checkpoint concatenate
    # to the straight run's rows (each row carries the GPU's edge counter).
    d="$OUT/resume_apb"
    mkdir -p "$d"
    apb=(cosim tests/apb_trace/apb_trace_synth.gv --config tests/apb_trace/sim_config.json
        --top-module apb_trace)
    total=$((total + 1))
    if "$BIN" "${apb[@]}" --max-clock-edges 200 --bus-trace-csv "$d/straight.csv" >/dev/null 2>&1 \
        && "$BIN" "${apb[@]}" --max-clock-edges 33 --bus-trace-csv "$d/first.csv" \
            --checkpoint-out "$d/ck" --checkpoint-at 33 >/dev/null 2>&1 \
        && "$BIN" "${apb[@]}" --max-clock-edges 200 --restore "$d/ck" \
            --bus-trace-csv "$d/second.csv" >/dev/null 2>&1 \
        && python3 scripts/ci/check_cosim_resume.py csv \
            "$d/straight.csv" "$d/first.csv" "$d/second.csv"; then
        pass resume_apb_trace
    else
        fail resume_apb_trace
    fi

    # A checkpoint restores only into the design that wrote it: not into another
    # design, nor into the same one with a single gate changed.
    restore_rejected resume_rejects_other_design "$OUT/resume_qspi_psram/ck" \
        tests/derived_clock/div2_clock_dut_synth.gv \
        --config tests/derived_clock/sim_config.json --top-module div2_clock_dut
    gate=tests/xprop_cosim/xprop_demo_synth.gv
    sed 's/AND2_10_0 _26_/AND2_00_0 _26_/' "$gate" >"$OUT/edited_gate.gv"
    if cmp -s "$gate" "$OUT/edited_gate.gv"; then
        total=$((total + 1))
        fail "resume_rejects_edited_gate (the edit no longer matches $gate)"
    else
        restore_rejected resume_rejects_edited_gate "$OUT/resume_xprop/ck" \
            "$OUT/edited_gate.gv" \
            --config tests/xprop_cosim/sim_config.json --top-module xprop_demo --xprop
    fi
fi

# --- flash fixture (mcu_soc) — `flash` scope only ------------------------
# mcu_soc is a whole SoC: the committed 19.6 MB netlist + 3.6 KB self-contained
# firmware (tests/mcu_soc/{data/6_final.v,software.bin}) boot through the SPI
# flash. sim_config_selfcontained.json points flash.firmware at the committed
# software.bin so this runs on a fresh checkout (no chipflow build). 10k edges
# reaches a real flash read (cmd 0x03 @ 0x100000) — the boot sequence is
# deterministic, so the output VCD is byte-identical run-to-run. This golden was
# captured on CpuBackend and is byte-identical to the Metal flash kernel (C2,
# #105), so it gates CUDA/HIP/CpuBackend alike. Cost: ~40s partitioning + ~4s
# sim per run — heavy, hence a dedicated opt-in scope (Stage C, #105).
if [ "$SCOPE" = flash ]; then
    run mcu_flash "$BIN" cosim tests/mcu_soc/data/6_final.v \
        --config tests/mcu_soc/sim_config_selfcontained.json --top-module top \
        --max-clock-edges 10000 --output-vcd "$OUT/mcu_flash.vcd" || true
    check mcu_flash "$OUT/mcu_flash.vcd" tests/mcu_soc/expected/mcu_flash.vcd
fi

echo
if [ "$fails" -ne 0 ]; then
    echo "=== $fails of $total cosim fixture(s) FAILED ($BIN, scope=$SCOPE) ==="
    exit 1
fi
echo "=== all $total cosim fixtures PASS ($BIN == committed golden, scope=$SCOPE) ==="
