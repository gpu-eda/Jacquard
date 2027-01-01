# Handoff — small-design throughput, CPU cosim and SDF questions

**Updated:** 2027-01-01
**Branches:** `fix/large-memory-error` in `.claude/worktrees/rocket-bench`, and the pushed `spike/x86-fft`.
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

1. **Correct results first.** Jacquard has two core uses, which the docs and code mix up: simulating RTL, for which AIGPDK is only the mechanism, and simulating a
   netlist in a real library's cells. Rob's order:
   1. **Finish `fix/large-memory-error`**, which has two fixes and no PR yet. The branch name no longer fits, as #349 needs more than it.
      - #350, committed: the example script in `docs/synthesis-flow.md` keeps assertions and `$display`. Run as written, it gives Icarus's messages and failures.
      - #353, committed: outputs that only follow an input, inverted or not, are in the output VCD. They match Icarus on Metal, on the CPU and with `--xprop`.
        Left to do: a test in CI, a CHANGELOG line, a `cosim` run, `/simplify`, a review and `check.sh`.
   2. **#349 needs a newer yosys-slang.** The time goes into `read_slang` itself, so a check after it is too late, and it has no option to limit this. 1,024 words take 2 s, 2,048 take
      12 s, and 4,096 took 13 minutes on a busy machine. `--no-proc` doesn't help. The pin is upstream's `b08e87ca`, about 200 commits old, and later ones skip needless
      variable updates. Next: time the newest one (`9490321`), built against Homebrew's Yosys 0.72 in the scratchpad's `bigmem/yshead`, on `m1024.sv` to `m8192.sv`, and try the
      cases in #358 on it. If it's better, rebuild the pinned Yosys with it. If not, the fix belongs upstream. Either way, large arrays that become flops need a limit.
   3. #354, and #346, a late value in the Wishbone trace. Then #358, of which the hang and the lost `%s` text come first, #359, and #362, Rob's idea for skipping edges
      when an assertion has no clock.
   4. Two gaps without an issue. The netlist parser panics on an inversion inside a concatenation, such as `assign b = {a[0], ~a[1]}`
      (`sverilogparse/src/sverilognom.rs:317`), so RTL with one never gets to synthesis. And built-in synthesis doesn't find `$readmemh` files.
   5. For #343, Rob was asked about a comment: FFT could be given to Jacquard as RTL, `sha256` could run from its four files (it matched Icarus), and LogikBench designs can
      write their own file list (`write_fileset`).

   File lists, and the error for latches and asynchronous loads, are merged (#364). Latches in another tool's netlist, built from set and reset flops, aren't checked. `sim` still
   exits with 0 when an assertion fails.
2. **The user guide, from the use cases** (#338, #336). Rob agreed: start from the core uses, one page and one CI-tested example each, and every new page deletes those it
   replaces. Fixed list of guide pages checked by `check.sh`, generated reference pages. Finished plans are deleted, decisions are rare, spikes end as a few lines:
   `CLAUDE.md` and `docs/development.md` need those rules. No schedules or status in docs. #340 was closed. `docs/run-your-own-design` is an empty branch for it.
   The use cases: RTL as gates, debugged in its source (the patched Yosys keeps line numbers); the whole chip with peripherals; a netlist against the RTL;
   timing on a laid-out chip; reset and X bugs.
3. **A release.** Homebrew has v0.3.0 from July, without `--backend cpu`, which Getting Started uses. More readers come from 2027-01-05. Rob hasn't answered on v0.4.0, starting with a
   release candidate. It should have the fixes above. GitHub reports 48 dependency vulnerabilities on `main`, 9 of them critical. Nobody has looked at them yet.
4. **Benchmarks:** #343 has the plan to measure the two uses apart. Rocket and FFT are both AIGPDK, so they're RTL benchmarks. [#341](https://github.com/gpu-eda/Jacquard/pull/341) moves the x86-64 CPU
   runs to `nvidia1`. **Keep a weekly check for open `regression` issues running in the session** (`/loop`), not started yet.
5. **Make busy designs faster on the CPU backend.** FFT took twice as long as one-thread Verilator on x86-64, and the cause is found.
   - Each chunk stores its results at its end, so they're all kept until then. With few registers they go to the stack and back: 28% of all instructions.
   - The spike `spike/x86-fft` has switches for the fixes. `JQ_EARLY=1` stores each result as soon as it's computed, without a branch. `JQ_WIN=30` loads a value again if
     its last use was over 30 gates ago. `JQ_MAXG=1500` makes smaller chunks. All three together, in µs per cycle, with identical outputs:

     | Processor | Before | After |
     |---|---:|---:|
     | Xeon 8573C | 88 | 62 |
     | EPYC 7763 | 97 | 57 |

   - On an M4 Pro, storing early gives about 18% (36 to 30), and the smaller chunks add nothing.
   - Mispredicted branches aren't the cause, and Cranelift's optimiser makes it twice as slow.
   - Next: measure Rocket, `sha256` and the C64 with these, and X and timing. Then build it in `src/compiled/codegen.rs` without the switches, and record it in
     Phase 4 of the [CPU plan](../plans/compiled-cpu-backend.md).
6. **Phase 4 of the [timing options](../plans/timing-options.md):** a generated reference page. Phases 1 to 3 are merged (#323, #326).
7. **Threads for the CPU backend** are merged for `sim` (#324). One thread checks all timing violations, which Rob accepted as long as it isn't a problem. On an idle M2, `fft`
   takes 5.1 µs per cycle on four threads, against 14 for Verilator, and Rocket running Dhrystone 28 against 33. Dividing Rocket takes 3.5 s, nearly all in
   the partitioner, so running that beside the simulation is the next gain. `cosim` has no threads yet.
8. **AMD:** stay on HIP. Rob's interest in HRX is distribution, since it doesn't need ROCm. Rob was asked whether there's an RDNA3 machine to try it on.
9. Watch that HIP jobs stop failing, now that #335 is in.
10. #312, find `sim`'s violations on the host, as in `cosim`. The cost is small.

**Known gap in clocks from the SDC** (Decision 0037): a clock on an inout port that only divides other clocks, with no flop of its own, doesn't get its period from the
SDC. The run stops and asks for it.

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
| [#291](https://github.com/gpu-eda/Jacquard/pull/291) | Open questions on SDF simulation | Don't merge. Rob has asked outside reviewers |

Merged: #285, #288 to #290, #292 to #328, #331, #351, #352, #355, #356, #361, #363, and c64-tapeout #1 to #4.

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
2. **CPU backend:** checkpoints and `reg_init` are also refused today. Several threads work only in `sim`.
3. **Timing with `--liberty`:** negative hold times count as 0, as they do with descriptors, and pins inside a bus are left out.
4. **`sim` still checks every path against one full period.** See Q1 of the open questions.
5. **CDC jitter Phase 1 needs a new design.** It moved the kernel's arrival times, which #288 removed.
   The open-questions branch says so in the plan.
6. Bugs filed and not fixed: [#284](https://github.com/gpu-eda/Jacquard/issues/284) (stale output that
   also feeds a gated flop), and [#332](https://github.com/gpu-eda/Jacquard/issues/332) (SG13G2's
   three-state enables aren't timed when the output falls).
7. Throughput plan: Phase 7 (`clk_pad` logic), the rest of Phases 3 and 5, and batching in Metal's
   `sim`, which takes 140 µs of wall time per NVDLA cycle for 37 µs of GPU time.
8. `tests/timing_test/cvc/Dockerfile` no longer builds, because upstream removed its makefile. Pinning
   commit `b3e7fde` works.
9. Decision 0022 still says readback is the main cost. Correct that before Rob decides on it.
10. **Cleanups left out of the CPU cosim PR.** The CUDA, HIP and Metal backends still each write out what
   `sram_preload::preload` does. `CosimBackend::run_edges` could take `&mut self`, which would remove most
   of the `unsafe` in the CPU backends. The GPU kernels still count edges in 32 bits for the UART and bus
   trace, which wraps after about 22 hours at the C64's speed on Metal.
11. Both runners on `nvidia1` have runner 2.339.1 since 2027-01-01. The old images are kept as `runner-2.338.0`. Their containers last for one job, so a
   rebuilt image is used from the next job on.

12. **c64-tapeout: delay cells used as buffers.** Every slow-corner reset path that fails goes through `dlyd_1`
   cells, about 4.4 ns each. Keeping them out of fanout buffering should fix it. Not tried.
13. **Cleanups left out of #294:** split `PathTiming::new`, and share CI's SKY130 PDK steps.
14. **Memory for the value check.** `cosim` builds its tables too and never uses them, and they could be packed
   tighter. Measure on a design with many failing flops first.

## Critical context

- **A unit test that failed once:** `compiled::tests::matches_an_interpreter_on_random_designs`, in a full run on 2027-01-01 while other builds ran. It passed in over 100
  later runs, so the cause isn't known. There was no message, probably because rayon's threads print into whichever test started them. To see it, run that test alone with
  `--nocapture`.
- **Standard output belongs to the design's messages.** Backends print their notes to standard error. Yosys's log, on a first run, and mt-kahypar's table still go to standard output.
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
