# Handoff — small-design throughput, CPU cosim and SDF questions

**Updated:** 2026-12-29
**Branch:** `feat/compiled-cpu-cosim`, in `.claude/worktrees/cpu`. Its PR is based on #285's branch.
**Plans:** [compiled CPU backend](../plans/compiled-cpu-backend.md),
[small-design cosim throughput](../plans/small-design-cosim-throughput.md),
[multi-clock and stimulus](../plans/multi-clock-and-stimulus-architecture.md).

## Goal & next-up

**Goal:** run the C64 tapeout (`~/Code/Retro/c64-tapeout`) in `jacquard cosim` as close to real time
as possible on an M4 Pro. Real time is 0.0078 µs per edge.

| C64, post-CTS netlist, M4 Pro | µs per edge |
|---|---|
| Metal, `main` | 19.7 |
| Metal with #289 | 18.7–18.8 |
| Verilator 5.054, 1 / 2 threads | 2.4–2.5 / 1.1 |
| **`cosim --backend cpu`** | **0.7** |

**Next session should pick up:** read the false-reports spike's result, then put the spike docs in one
docs PR. Rob has the C64 chip-select result to act on (see "Spikes").

Phase 2 of the CPU backend is built, meets its exit test, and has been through both reviews.

**Verification command:**

```sh
cd .claude/worktrees/cpu
cargo build -r --features metal --bin jacquard && bash scripts/ci/cosim_backend_check.sh
# Expect: nine lines of "same on both backends"
```

The C64, from power-up to READY:

```sh
J=<path to jacquard>; K=~/jacquard-c64-ready; cd ~/Code/Retro/c64-tapeout
$J cosim --backend cpu --config $K/c64_raster.json \
  librelane/runs/RUN_2026-07-16_05-38-58/35-openroad-resizertimingpostcts/chip_top.pnl.v \
  --top-module chip_top --cell-library tools/jacquard_cell_lib/sram_shim.v \
  --max-clock-edges 281800000
# Expect: the last line of /tmp/claude/c64_frames.jsonl has crc32 db826653, end_edge 281690418
```

## Pull requests

| PR | What | State |
|---|---|---|
| [#288](https://github.com/gpu-eda/Jacquard/pull/288) | Arrival times on the host (Decision 0031) | Merged 2026-12-29 |
| [#289](https://github.com/gpu-eda/Jacquard/pull/289) | Metal's small kernels in one dispatch (Decision 0026) | Rebased onto `main` 2026-12-29. Waits for Rob |
| [#285](https://github.com/gpu-eda/Jacquard/pull/285) | CPU backend Phase 1, `sim --backend cpu` | Rebased onto `main` 2026-12-29. Waits for Rob |
| [#291](https://github.com/gpu-eda/Jacquard/pull/291) | Open questions on SDF simulation | CI green, waits for Rob |
| [#290](https://github.com/gpu-eda/Jacquard/pull/290) | CPU backend Phase 2, `cosim --backend cpu` | Based on #285's branch. Waits for Rob |

Merge #285 before #290.

## Spikes

Each is committed to its own local branch and not pushed.

| Branch | State | Result |
|---|---|---|
| `spike/false-timing-reports` | An agent was running it on 2026-12-29 | How many of the MCU SoC's 1,278 setup reports are false? OpenSTA has 76 |
| `spike/glitch-cones` | Done, 2 docs | Our designs have almost no logic on clocks or resets. None has a clock gate, and Jacquard rejects PDK ones |

The second doc on `spike/glitch-cones`, `chip-select-glitches.md`, matters to the tapeout. The C64's flash
and PSRAM chip selects pulse inside the chip on every access. The pad absorbs the repeated pulses, with
little margin, and one start-up pulse can reach the pin. The suggested fix is a flop on each chip select in
the c64-tapeout RTL. Nothing in that repo has been changed.

## Open follow-ups

1. **Smaller script format for the GPU**, a spike (throughput plan, Phase 4). Rob was asked whether to
   put it after the timing spikes, and approved running those alongside the CPU work instead. Ask before
   starting it: the CPU is now about 25 times faster on the C64.
2. **CPU backend Phase 3**, X and timing. Checkpoints and `reg_init` are also refused today. Several
   threads come later, in Phase 4; Rob agreed.
3. **A busy workload.** Every benchmark here is nearly idle, and the CPU's lead depends on that.
4. **One period for each pair of clocks** in the timing checks. #288 checks every path against one full
   period. See Q1 of the open questions.
5. **CDC jitter Phase 1 needs a new design.** It moved the kernel's arrival times, which #288 removed.
   The open-questions branch says so in the plan.
6. Bugs filed and not fixed: [#284](https://github.com/gpu-eda/Jacquard/issues/284) (stale output that
   also feeds a gated flop), [#287](https://github.com/gpu-eda/Jacquard/issues/287) (HIP sometimes reads
   old peripheral state; rerun the HIP job if only `skip_qspi_psram-xprop` fails).
7. Throughput plan: Phase 7 (`clk_pad` logic), the rest of Phases 3 and 5, and batching in Metal's
   `sim`, which takes 140 µs of wall time per NVDLA cycle for 37 µs of GPU time.
8. `tests/timing_test/cvc/Dockerfile` no longer builds, because upstream removed its makefile. Pinning
   commit `b3e7fde` works.
9. Decision 0022 still says readback is the main cost. Correct that before Rob decides on it.
10. **Cleanups left out of the CPU cosim PR.** The CUDA, HIP and Metal backends still each write out what
   `sram_preload::preload` does. `CosimBackend::run_edges` could take `&mut self`, which would remove most
   of the `unsafe` in the CPU backends. The GPU kernels still count edges in 32 bits for the UART and bus
   trace, which wraps after about 22 hours at the C64's speed on Metal.

## Critical context

- **This Mac was overloaded** when the CPU backend was built, with a load average near 190. Use
  `macos-runner-1` (M2, `~/jacquard-bench/`) for timings, and check for `Runner.Worker` first.
  `boot.json` there has the real ROM; the other configs use the bring-up ROM, whose frames have
  different CRCs.
- **JTAG replay gains most on the CPU:** about 8 to 17 µs per edge against 1,355 on Metal, both on the
  overloaded Mac.
- **34 of the 52 fixtures in `cosim_cpu_check.sh` fail with `--backend cpu`, as expected.** They use
  options it refuses, or check that edge skipping happened. That's why `cosim_backend_check.sh` exists.
- **The GPU clears every undriven input on each edge.** The CPU backend copies that. A planted fault that
  keeps old values fails `multi_mem`.
- `~/jacquard-c64-ready/checkpoint` restores only on Metal.
- The C64 needs `--level-split 30` on a GPU. Its July 31 run uses `sram512x8` macros that the cell shim
  doesn't cover.
- c64-tapeout design gap, which Rob knows about: VIC screen and character fetches don't reach memory.
  READY is in screen memory, but its text isn't readable on the simulated video.
- Keep the worktrees `profile`, `skipneg`, `verilator` and `crossover`: they hold local-only spikes.
  `Jacquard-wt/baseline` was there before this work.

---

**Resume in a new session with:**

```
/resume_handoff docs/handoffs/small-design-throughput-handoff.md
```
