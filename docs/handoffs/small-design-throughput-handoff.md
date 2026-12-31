# Handoff — small-design throughput, CPU cosim and SDF questions

**Updated:** 2026-12-31
**Branch:** `feat/compiled-timing` in `.claude/worktrees/rocket-bench`. Start new work from `main`.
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

1. **Merge, in this order,** each once CI is green: [#310](https://github.com/gpu-eda/Jacquard/pull/310), which makes the HIP and
   Blackwell jobs take turns (#287), then #307, #308, #309 and [#311](https://github.com/gpu-eda/Jacquard/pull/311). All are
   approved or don't need Rob. #308 to #311 are stacked, so rebase each onto `main` and point it there. The queue has dropped #307
   three times, always for #287, so don't queue it before #310 is in. After a drop the pull request just stays open.
2. Watch whether HIP jobs still fail after #310. If they do, #287 isn't solved.
3. **[#247](https://github.com/gpu-eda/Jacquard/issues/247), timing reports in `cosim`.** Rob approved the
   [plan](../plans/cosim-timing-reports.md) and Decisions 0035 and 0036 on 2026-12-31. Phase 1 comes first.
   The code is in progress on `feat/cosim-timing-reports`, on top of `docs/cosim-timing-plan`. The design is below.
4. #312, the same for `sim`, waits for Phase 1's cost.
5. Then Phase 4, starting with a profile of `sha256`, and Phase 5, threads.

**How Phase 1 of #247 works:**

- `src/sim/violations.rs` has `TimingReportConfig` and `Violations`, moved out of the CLI so that `sim` and `cosim` share them.
- `src/sim/cosim/violation_watch.rs` has `ViolationWatch`. `on_edge` takes the state before and after each edge from
  `vcd_snapshot`. An edge is checked when the next one arrives, because the hold check needs the inputs that the next edge sees.
  So batches don't matter. `finish` checks the last edge.
- Its history has only the words that reports read (`PathTiming::report_bits`). `States::places` maps a state word to its
  place there, and `States::first_edge` says where the history starts. It goes back to the second-last rise of each clock, up to
  65,536 edges.
- `TestbenchConfig::one_clock_period` refuses derived clocks, and different periods or phases, until Phase 2.
- `CompiledBackend` copies its flops into the snapshots with `write_watched`, if `record_flops` was called.
- The exit checks are done, with results in the plan. For the SoC, use a timing file with a propagated clock, as
  `scripts/ci/opensta_slack_check.sh` makes. CI's `mcu-soc-jtir` has none, and gives thousands of false hold reports.
- Reviewed, in #313, which passed CI on every backend. Once #311 is in, rebase it onto `main` (`--onto`, from the old #311 head `18f63a5e`), then this branch.

**Starting Phase 2 of #247** (branch `feat/clock-pair-slack`, on top of #313). From reading the code, nothing is written yet:

- `propagate` in `src/path_timing.rs` keeps one `Arrival` per pin. It needs one per launching clock and edge.
- `SetupHold::check` takes one period. It needs the setup distance for a pair of clocks, and whether they share an edge for hold.
- `Clocks::rising` in `value_check.rs` finds a flop's clock from the clock flag in its enable, and gives up on falling edges and on
  several flags. A flop behind an on-die divider has the parent's flag in its enable (`derived_clocks` in `aig.rs`), so the flag alone can't tell the
  C64's 32 MHz flops from its 64 MHz ones. `trace_clock_pin` does know: it stops at the divided clock's net (`derived_clocks`) or at
  a root, and knows the edge.
- Where a divided clock's edges fall within its parent's cycle depends on the divider's state, so it isn't known. But they only come on
  the parent edge that the divider captures on. So follow both clocks of a pair back to an edge of their root, and use the distance
  between those: a period if it's the same edge, or the high or low time if not. `clkdiv_n` in the test design divides
  from the falling edge, so it can be half a period from `clkdiv`. For a path within one clock edge, use that clock's own period.
- `AIG::clock_edges` now has the source and edge for each clock pin.
- `src/path_timing/clocks.rs` has the rules: `ClockTree::relation(launch, capture)` gives the setup distance, and whether hold applies.
  A test compares it with every way that the dividers can start. Nothing uses it yet.
- Next: `PathTiming::new` takes `impl Into<Clocking>` instead of a period. With `Clocking::Several`, it works out arrivals once for
  each launching edge, over `Walk::order`. A launch pin's edge is `clock_edges[arc.from_pin]`, and a check's is
  `clock_edges[check.clock_pin]`. It counts the flops with paths between unrelated clocks for the log. `SetupHold::check` takes a `Relation`.
- Then the value check. Until it follows the launching clock too, give it no cones with `Clocking::Several`, so every report is kept.
- Then build the `ClockTree` when the design is loaded, from the config's `clocks`: an input's pin from its GPIO, and a divided clock's
  parent edge from `clock_edges` of the divider flop. For one that no flop drives, use the config's parent and `divide_by`.
- Last, drop `one_clock_period` from `cosim`, and do the plan's exit checks. The C64 needs a timing file whose SDC defines
  the 32 MHz clock.

**Active Rocket benchmark.** Rob asked (2026-12-31) for CI's Rocket benchmark to run real code. An agent is looking into it, on the
local branch `bench/rocket-active` in a worktree of its own. It doesn't push. A new dependency or dataset needs Rob's approval.
- `tests/derived_clock_crossing` has four clocks to test with: 15,625 ps, two divided by 2 (`clkdiv`, `clkdiv_n`) and one by 4.
- Periods and phases are only known in `cosim/mod.rs`, after the timing is loaded. `PathTiming` has to get them earlier, or
  work out slacks later.
- `applies` and `Endpoint` use the one period too, and the value check's window goes by the capturing clock's edges only.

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
3. **A realistic workload.** Benchmarks are either nearly idle or fed random data on every cycle. Real ones lie between.
4. **One period for each pair of clocks** in the timing checks. #288 checks every path against one full
   period. See Q1 of the open questions.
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
