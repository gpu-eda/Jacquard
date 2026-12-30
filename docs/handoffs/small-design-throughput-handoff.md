# Handoff — small-design throughput, CPU cosim and SDF questions

**Updated:** 2026-12-30
**Branch:** `ci/rocket-benchmark-job` in `.claude/worktrees/rocket-bench`, on top of #298's branch. Not pushed.
**Plans:** [compiled CPU backend](../plans/compiled-cpu-backend.md),
[small-design cosim throughput](../plans/small-design-cosim-throughput.md),
[multi-clock and stimulus](../plans/multi-clock-and-stimulus-architecture.md),
[rise and fall timing](../plans/rise-fall-timing.md).

## Goal & next-up

**Goal:** run the C64 tapeout (`~/Code/Retro/c64-tapeout`) in `jacquard cosim` as close to real time
as possible on an M4 Pro. Real time is 0.0078 µs per edge.

| C64, post-CTS netlist, M4 Pro | µs per edge |
|---|---|
| Metal | 18.7–18.8 |
| Verilator 5.054, 1 / 2 threads | 2.4–2.5 / 1.1 |
| **`cosim --backend cpu`** | **0.7** |

**Next session should pick up:** the Rocket benchmark in CI. Rob approved it on 2026-12-30 as two pull requests:

1. [#298](https://github.com/gpu-eda/Jacquard/pull/298), `sim --inputs-at-edge`: merged.
2. The benchmark job, on the branch above: written, and its pull request is open. Check how long the `Rocket
   Benchmark` job takes on GitHub's Macs. After the merge, check that the publishing job works and that
   `docs/benchmarks.md` shows the results, because no pull request runs those parts.

**Then:** let cycles overlap in `sim_metal`. Rob asked for the profile on 2026-12-30. Rocket takes 120 µs per
cycle, and the GPU works for 25 of them. The rest is waiting: 41 µs for the GPU to start and 46 for the CPU to
wake. With 8 command buffers in flight it takes 26 µs, with the same outputs. Give each cycle its own event
buffer, and discard the cycles that ran after a `$finish`. The measuring code is on the local branch
`spike/metal-sim-latency` (`JQ_SPIKE=256`).

**After that:** a busy design, from LogikBench (`fft`, `sha256`, `picorv32` and `tpu` were the candidates), then
Phase 3 of the CPU backend.

**Rocket on the M4 Pro, first 50,000 cycles, busy machine, so rough:** Verilator 76 to 89 µs per cycle on one
thread and 23 to 52 on four, the CPU backend 2 to 7, Metal about 250 in all. Partitioning for Metal takes a
minute, and each Verilator build 80 s. The full recording has 298,766 cycles.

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
| [#291](https://github.com/gpu-eda/Jacquard/pull/291) | Open questions on SDF simulation | Don't merge. Rob has asked outside reviewers |

Merged: #285, #288 to #290, #292 to #298, and c64-tapeout #1 to #4.

## Spikes

All three merged in #292.

- **False setup reports:** on the MCU SoC every report at 25 ns is false. Rise and fall with unateness removes
  94% and matches OpenSTA's 76 flops. A value check on the host, for reported cycles only, removes the rest.
  Rise and fall is #294, and the value check is #297.
- **Glitch cones:** our designs have almost no logic on clocks or resets. None has a clock gate, and Jacquard
  rejects PDK ones.
- **C64 chip selects:** both pulse inside the chip on every access. The pad absorbs the repeated pulses, with
  little margin, and one start-up pulse can reach the pin. c64-tapeout #1 fixed it, and a new
  layout confirms that both meet slow-corner setup by over 4 ns (its ADR 0005).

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
   also feeds a gated flop), [#287](https://github.com/gpu-eda/Jacquard/issues/287) (the CI
   runner's AMD GPU loses writes when the host's CPUs are all busy. It isn't a Jacquard bug: see
   `ci/amd-runner/README.md`. Since 2026-12-30 `nvidia1` keeps a core free for that runner, which makes it rarer.
   Rerun the HIP job if only the `skip_qspi_psram` fixtures fail).
7. Throughput plan: Phase 7 (`clk_pad` logic), the rest of Phases 3 and 5, and batching in Metal's
   `sim`, which takes 140 µs of wall time per NVDLA cycle for 37 µs of GPU time.
8. `tests/timing_test/cvc/Dockerfile` no longer builds, because upstream removed its makefile. Pinning
   commit `b3e7fde` works.
9. Decision 0022 still says readback is the main cost. Correct that before Rob decides on it.
10. **Cleanups left out of the CPU cosim PR.** The CUDA, HIP and Metal backends still each write out what
   `sram_preload::preload` does. `CosimBackend::run_edges` could take `&mut self`, which would remove most
   of the `unsafe` in the CPU backends. The GPU kernels still count edges in 32 bits for the UART and bus
   trace, which wraps after about 22 hours at the C64's speed on Metal.
11. **The HIP runner's software, 2.338.0, stops running jobs on 2027-01-04.** Rob has been told.

12. **c64-tapeout: delay cells used as buffers.** Every slow-corner reset path that fails goes through `dlyd_1`
   cells, about 4.4 ns each. Keeping them out of fanout buffering should fix it. Not tried.
13. **Cleanups left out of #294:** split `PathTiming::new`, and share CI's SKY130 PDK steps.
14. **Memory for the value check.** `cosim` builds its tables too and never uses them, and they could be packed
   tighter. Measure on a design with many failing flops first.

## Critical context

- **c64-tapeout has another Claude session working in it.** Use the worktrees in
  `~/Code/Retro/c64-tapeout-wt/`, not Rob's checkout. `before-chip-selects` and `register-chip-selects` hold
  the layouts behind #3 and #4, about 5 GB each run. #4 is merged. Rob was asked whether to
  delete all but `RUN_2026-12-30_14-16-11`, which matches `main`, and hasn't answered.
- **GHDL from c64-tapeout's nix shell writes different Verilog** from Homebrew's, so layouts from before and
  after that change can't be compared.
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
