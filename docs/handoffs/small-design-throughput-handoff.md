# Handoff — small-design throughput, CPU cosim and SDF questions

**Updated:** 2026-12-31
**Branch:** `feat/sdc-clocks` in `.claude/worktrees/rocket-bench`. Start new work from `main`.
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

**Next session should pick up:** these, in order.

1. #315, slack for several clocks, is merged, and #247 is closed.
2. **[Clocks from the design and its SDC](../plans/clocks-from-sdc.md)**, Decision 0037, approved on 2026-12-31:
   - **Phase 1**, #317, is merged.
   - **Phase 2**, #319, is merged. It also removes every default clock period (Rob, 2026-12-31).
   - **Known gap:** a clock on an inout port that only divides other clocks, with no flop of its own, doesn't get its period from the SDC. The run
     stops and asks for it.
   - **Timing options** ([plan](../plans/timing-options.md), Decision 0038, approved and merged). The code is on `feat/timing-options`, in the worktree `rocket-bench`:
     - Done and pushed: `dump-paths` uses `PathTiming` (`src/path_timing/trace.rs`), with `--json`. On the MCU SoC its slacks equal `flop_slack`'s on
       all 3,740 flops, which `scripts/ci/opensta_slack_check.sh` now checks.
     - Next, to finish Phase 1: remove `sim --enable-timing`, `--timing-clock-period` and `--timing-report-violations`, the `timing_analysis` binary (also in
       `release.yml` and `docs/installation.md`), and `compute_timing` with what only it uses in `src/aig.rs`. Also remove `dump-paths --level-split`, which has no
       effect now, and say so in the plan. For one release, a removed option stops with an error naming its replacement.
     - Then `/simplify`, `/code-review` and the PR. `--sdf-corner` does nothing today and goes in Phase 2.
   - **HRX instead of HIP for AMD:** stay on HIP. The evaluation and the launch costs measured on `nvidia1` are in #320, in the AMD laptop spike. Rob's interest is
     distribution, since HRX doesn't need ROCm. Trying it needs an RDNA3 machine, and Rob was asked whether there is one.
   - **Weekly benchmarks on every architecture:** [#321](https://github.com/gpu-eda/Jacquard/pull/321), a plan and Decision 0039, approved by Rob. It's
     stacked on #318, so rebase it onto `main` once that merges, then merge it. Build it after the timing flags.
     - Once its slowdown issues exist, **keep a weekly check for open `regression` issues running in the session** (`/loop` or a scheduled job), and tell Rob
       about any. The job ends with the session and expires after 30 days, so set it up again after a restart.
   - **Threads for the CPU backend** (Phase 5, Decision 0034), on `feat/cpu-threads` in the worktree `cpu-threads-code`. It's pushed, with no PR yet.
     `sim --backend cpu --threads N` works, and its outputs, X and reports were the same on 1 to 4 threads in every check that the agent ran. Before the PR:
     - Act on the code review that's running, then `/simplify`.
     - Measure on the quiet M2 (`macos-runner-1`), against four-thread Verilator. The agent's speeds came from a busy Mac and varied tenfold.
     - Decide on one departure from Decision 0034: the value check needs state that a flop's owner may not have, so the calling thread runs it on the joined
       state. The decision says that the owner has it all. Check that claim in `value_check.rs`, then tell Rob.
     - With plain `--threads 4`, the FFT and Dhrystone recordings are too short to divide. `--divide-at-edge` forces it.
     - It's based on `feat/sdc-clocks` before that merged: `git rebase --onto origin/main b5f2833f`.
3. #314, Rocket running Dhrystone in CI's speed job, is merged. Check the benchmarks page, and that the speed job stays under its 30 minutes.
4. Phase 4 of the CPU backend plan profiles Rocket running Dhrystone before `sha256` (Rob, 2026-12-31).
5. Watch whether HIP jobs still fail now that #310 is in. If they do, #287 isn't solved.
6. #312, the same reports for `sim`. The cost is small.
7. Then Phase 4, and Phase 5, threads.

**How several clocks work** (Decision 0036):

- `src/sim/clocking.rs` turns the config's `clocks` into a `ClockTree` (`src/path_timing/clocks.rs`), which gives the time between two edges.
- `PathTiming::new` works out arrivals once for each launching edge. Paths between unrelated clocks are only counted.
- The value check (`src/path_timing/value_check.rs`) looks back over as many ticks of the root clock as the slowest path needs
  (`Ticks`), and times each change from its own tick. One clock is the same with one tick.
- `a_real_violation_is_never_ruled_out` checks it against random circuits simulated event by event.

To repeat the OpenSTA comparison: `scripts/opensta_slack.tcl` takes a list of Liberty files, and `examples/flop_slack.rs` takes a cosim
config and cell libraries. The SDC needs `create_clock`, `create_generated_clock` and `set_propagated_clock`, without the uncertainty.

**Timing on the CPU backend** is described in `docs/architecture/simulation-engine.md`, with its results in the plan. It can
still differ from the GPU in three ways:

- The word and bit in a flop's site, because the layouts differ.
- Which of several equal slacks make the worst-ten list.
- Which reports the values rule out, if a flop with constant-1 data feeds a failing one. The GPU holds that flop at 0.
  This comes from reading the code, not from a run.

**Known differences in X from the GPU,** found in review:

- A flop with constant-1 data is X until its first enabled edge. The GPU holds it at a known 0.
- After an early `$finish`, an output on a flop's data net shows `x` on the GPU and 0 on the CPU backend.
- **Not confirmed:** on the GPU, a partition whose flops depend only on inputs may never clear their power-up X, because
  the kernels write X only for X-capable partitions. It needs a design with several partitions to show it. If it's real,
  the GPU is wrong and the CPU backend is right.

The LogikBench trial, from 2026-12-30: random data for 20,000 cycles, on a busy M4 Pro, so rough. Every output bit
matched the RTL on every simulator. All in µs per cycle:

| | `fft`, 61,000 cells | `sha256`, 19,000 cells |
|---|---|---|
| Verilator on the RTL, 1 thread | 0.08 | 0.06 |
| Verilator on gates, 4 threads | 14 to 25 | 3 to 5 |
| Verilator on gates, 1 thread | 26 to 27 | 1.4 to 2.0 |
| Metal | 25 | 21 to 26 |
| CPU backend | 46 to 63 | 6 to 7 |

Those CPU backend figures are from before Phase 3a. `sha256` still trails Verilator about three times. The method: Icarus
Verilog runs the RTL with a streaming testbench that changes inputs on the falling edge, and records the ports. Yosys
makes the netlist with the script in `docs/synthesis-flow.md`. When comparing, `sim`'s combinational outputs at one
edge are the RTL's values just before the next. LogikBench is MIT-licensed, at commit `58539b81`. `benchmarks/ci/fft_expected.py`
repeats the check for `fft`; nothing in the repo covers `sha256`.

- The Rocket benchmark (#299) works on `main`, and <https://gpu-eda.github.io/Jacquard/benchmarks.html> shows its
  results.
- `sim` on Metal keeps 8 cycles in flight (#300). Rocket went from 123 to 25 µs per cycle on the M4 Pro, and from
  467 to 131 on GitHub's Mac.
- Rob asked on 2026-12-30 whether it's time for Decision 0022. The answer was not yet. Its cost argument is out
  of date, and Decision 0024 and the CPU backend cover part of it. Offered: a docs pull request that narrows it
  to live transactions into `cosim` and choosing the batch size.
- Speed-up to measure: `parse_input_vcd` does two hash lookups per bit that depend only on the pin.
- Follow-ups from the review: a run that ends early leaves different output on each backend, because `sim_*`
  don't return where it ended (nothing can end one early today), and `sim` holds three or four copies of the
  state history.

The other LogikBench candidates were `picorv32` and `tpu`.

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
| [#307](https://github.com/gpu-eda/Jacquard/pull/307) | Threads spike, Decision 0034, plan Phase 5 | Approved, in the merge queue |
| [#308](https://github.com/gpu-eda/Jacquard/pull/308) | X on the CPU backend | Merge after #307, once CI passes |
| [#291](https://github.com/gpu-eda/Jacquard/pull/291) | Open questions on SDF simulation | Don't merge. Rob has asked outside reviewers |

Merged: #285, #288 to #290, #292 to #306, and c64-tapeout #1 to #4.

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
2. **CPU backend:** checkpoints and `reg_init` are also refused today. Several threads come in Phase 5.
3. **A realistic workload.** #314 adds Rocket running Dhrystone.
4. **`sim` still checks every path against one full period.** See Q1 of the open questions.
5. **CDC jitter Phase 1 needs a new design.** It moved the kernel's arrival times, which #288 removed.
   The open-questions branch says so in the plan.
6. Bugs filed and not fixed: [#284](https://github.com/gpu-eda/Jacquard/issues/284) (stale output that
   also feeds a gated flop), [#287](https://github.com/gpu-eda/Jacquard/issues/287) (the CI
   runner's AMD GPU loses writes when the host's CPUs are all busy. It isn't a Jacquard bug: see
   `ci/amd-runner/README.md`. Since 2026-12-30 `nvidia1` keeps a core free for that runner, which makes it rarer.
   Rerun the HIP job if only the `skip_qspi_psram` or `resume_qspi_psram` fixtures fail).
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

- **Time threads only on a quiet machine.** Another session's synthesis used eight cores of Rob's Mac on 2026-12-31, and
  four threads were then no faster than one. The local branch `spike/cpu-threads` holds the prototype, run with
  `JQ_THREADS=4 jacquard sim ... --backend cpu`. #307 has the same code.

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
