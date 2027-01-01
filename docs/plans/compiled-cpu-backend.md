# Compiled CPU backend

**Status:** Active. [Decision 0030](../architecture/decisions/0030-compiled-cpu-backend.md) was
accepted on 2026-12-28.

**Goal:** run gate-level netlists on a CPU at least as fast as Verilator, with the X and timing checks
that Verilator doesn't have. The first target is the C64 tapeout in cosim. The evidence is in the
[compiled backend spike](../architecture/decisions/spikes/compiled-backend.md).

## How it fits the multi-clock plan

The [multi-clock plan](multi-clock-and-stimulus-architecture.md) has two axes:

- **Spatial: islands with thin boundaries.** This backend does the same at a finer grain. A chunk is
  an island that runs only when an input changes, and a shared enable is a clock domain. On the C64
  the second idea took 4.1 µs per edge to 0.67.
- **Temporal: stimulus produced apart from its use.** On a GPU this avoids a round trip on every edge.
  A CPU backend has no round trip, so lockstep peripherals are cheap and this plan doesn't need it.
  Record and replay is still useful for debugging.

## Phases

### Phase 1 — `sim`, two-state

Generate machine code from the AIG with Cranelift, and run `jacquard sim` on it. Chunks, waking and clock domains work as in the spike.

**Exit:** outputs identical to the GPU's on the regression designs, Rocket and NVDLA; speed within
20% of the spike's C++, and Gemmini built in under 5 seconds.

**Built** as `jacquard sim --backend cpu`. Output VCDs match Metal's for all of the Rocket and NVDLA
recordings and 9,000 cycles of Gemmini.

| µs per cycle, M4 Pro | Spike, C++ | `--backend cpu` | Time to build the model |
|---|---|---|---|
| Rocket | 1.63 | 1.64–1.75 | 0.21 s |
| NVDLA | 8.5 | 9.3–9.8 | 0.42 s |
| Gemmini | 8.2 | 8.8 | 1.1 s |

It differs from the spike in three ways:

- It uses Cranelift 0.124, the version Jacquard's `synth` feature already brings in.
- It skips partitioning, which took far longer than building the model.
- Comparing the backends found two GPU bugs:
  [assertions and `$display`](https://github.com/gpu-eda/Jacquard/pull/283), and
  [outputs that feed a gated flop](https://github.com/gpu-eda/Jacquard/issues/284).

### Phase 2 — `cosim`

Drive the model with the existing schedule and host-side peripheral models.

**Exit:** the C64's frame CRCs match, at 0.8 µs per edge or less on the M4 Pro. That is three times
faster than Verilator on the same netlist.

**Built** as `jacquard cosim --backend cpu`. The C64 takes 0.7 µs per edge on the M4 Pro and 0.8–0.9 on
an M2, raster sink included. Its VCD matches Metal's over 20,000 edges. From power-up to the READY
prompt, 281.8 million edges, all 111 frames have the CRCs that Metal gave. That run took 4 minutes 16
seconds on the M2, at 0.9 µs per edge with a CI job alongside, against about two hours on the M4 Pro's
GPU.

### Phase 3a — chunk size to suit the design

A chunk is 200 gates today. Each chunk loads its inputs from memory, stores what later chunks need, and checks
whether those values changed. Small chunks let an idle design skip more. On a busy design they skip little, and the
loads, stores and checks are a cost.

Two designs from [LogikBench](https://github.com/zeroasiccorp/logikbench), fed random data on every cycle, show it.
These are µs per cycle on the M4 Pro, on one thread, each the fastest of several runs:

| Gates per chunk | `fft`, 61,000 cells | `sha256`, 19,000 cells | Rocket |
|---|---|---|---|
| 50 | 64 | 8.7 | 1.6 |
| 200 | 43 | 5.8 | 1.7 |
| 600 | 32 | 5.4 | 2.2 |
| 2,000 | 26 | 4.7 | 3.8 |
| 6,000 | 23 | 6.8 | 6.2 |
| 20,000 | 23 | 4.1 | 17 |
| Verilator on the same netlist | 25 | 1.4 | about 106, on another machine |

With large chunks, `fft` goes from 1.7 times slower than Verilator to slightly faster. The outputs match the RTL at
200 gates and at the largest sizes. Rocket needs small chunks, so no fixed size suits every design.

- Start with small chunks and count how often each runs. After some cycles, merge neighbours that nearly always run
  together, and compile those again. A design can then have large chunks in its busy parts only.
- Keep the counts out of the generated code, so that an idle design pays nothing for them.
- Compiling again takes time. Do it once, and only on runs long enough to repay it.

**Exit:** `fft` no slower than Verilator on one thread; Rocket and the C64 no slower than now; the same outputs.

**Done.** On the M4 Pro, medians of interleaved runs on one thread, in µs per cycle:

| | Before | Once merged | Verilator |
|---|---|---|---|
| `fft` | 42.9 | 24.9 | 25.1 |
| `sha256` | 5.8 | 4.1 | 1.4, from an earlier run |
| Rocket, 50,000 cycles | 1.45 | 1.47 | |

The C64 takes 10.6 s before and 10.8 s after for 15 million edges, which is within the noise. All outputs are the same.

- The run loop counts how often each chunk runs, and how often it runs in the same step as the one before it. A merge
  goes ahead once it would have saved 300 times the design's gates. Only chunks that run in a quarter of the steps
  merge, because every chunk runs once at power-up and quiet ones would look alike. Rocket became three times slower
  when it merged on that evidence.
- Joining the merged chunks' flop ranges gave the last 5% on `fft`. Closing the gaps that merging leaves in the state
  gained 1% to 3%, so it was left out.
- Compiling again takes under 0.1 s for these designs. The whole `fft` recording, 10,000 cycles, averages 33 µs per
  cycle. A run that ends just after the merge loses that time: `sha256`, 0.12 s in all, averages 8.2 µs.

This comes before X and timing because it is small, and because it changes what a chunk is. X and timing code are
generated for each chunk, so their costs are only worth measuring afterwards.

### Phase 3 — X and timing

Several threads come later, in Phase 5, but this phase has to leave room for them
([Decision 0034](../architecture/decisions/0034-cpu-threads-own-state.md)):

- A model can hold part of a design, and shares nothing with another model.
- Find which logic can be X on the whole design, before anything divides it.
- Check a flop where it commits. Record each report with its step and flop, and sort by both.

- X as a compile-time variant. The spike built X only through C++, so measure it with Cranelift first.
- Arrivals computed once per run, then checked when a flop captures. The GPU kernel's arrivals are too
  small today ([#281](https://github.com/gpu-eda/Jacquard/issues/281)), so fix that first and agree on
  the right values against OpenSTA.

**X is done** (2026-12-31). A value and its X share one word, so the state doesn't grow and most gates stay one
instruction. The code is in `src/compiled/lanes.rs`. Values and X match `--xprop` on Metal for every design that
`sim_backend_check.sh` and `cosim_backend_check.sh` run, and for 3,000 edges of `fft`, 6,000 of `sha256` and 4,000 of
Rocket. The cost, in µs per edge on an idle M2, median of three runs:

| | Without X | With X | Ratio | Ratio in the spike |
|---|---|---|---|---|
| Rocket | 1.9 | 2.2 | 1.2 | 2.8 |
| `fft` | 32 | 42 | 1.3 | not run |
| C64 | 0.92 | 1.33 | 1.5 | 4.0 |
| `sha256` | 4.9 | 7.7 | 1.6 | not run |

The spike kept X in a second word, and needed several instructions for each gate. A run without `--xprop` is as fast as
before.

**Timing is done** (2026-12-31). Violations match Metal's, down to each one's slack, on the two designs that
`sim_backend_check.sh` checks. They also match on `fft` (200 edges), `sha256` (300) and Rocket (1,000), with and without
X, at clocks short enough to give between 328 and 12,697 reports. The cost, in µs per edge on an idle M2, median of
three runs of the whole input (20,000 to 50,000 edges):

| | Without timing | With timing, nothing fails |
|---|---|---|
| Rocket | 1.86 | 1.88 |
| `fft` | 31.9 | 32.1 |
| `sha256` | 4.85 | 4.90 |

In `cosim`, reports take the C64 from 0.8 to 0.9 µs per edge on an M4 Pro at the typical corner, where nothing fails. See
[timing reports in cosim](cosim-timing-reports.md).

A design with failures costs more, by the number of reports. Shorter runs, on the same machine:

| | Edges | Failing flops | Reports kept | Nothing fails | With failures |
|---|---|---|---|---|---|
| `fft`, 100 ps clock | 3,000 | 6 | 1,635 | 33 | 313 |
| `sha256`, 90 ps clock | 6,000 | 3 | 4,548 | 5.7 | 81 |
| Rocket, 55 ps clock | 4,000 | 1,543 | 253 | 3.3 | 22 |

That time goes to checking and logging reports, in code that the GPU backends share. It hasn't been profiled.

The C64 runs only in `cosim`, which reports no violations on any backend
([#247](https://github.com/gpu-eda/Jacquard/issues/247)), so its cost can't be measured yet.

**Exit:** X-masks identical to `--xprop`; violations identical to the corrected kernel; the cost of
each on the C64 recorded here.

### Phase 4 — busy designs

Phase 3a deals with the largest cost. `sha256` stays about three times slower than Verilator even with large chunks,
and the reason isn't known yet.

- Profile Rocket running Dhrystone first, because it's real software on a real core. It takes 71 µs per cycle on an idle M2, against 1.9 when
  the core waits. Then profile `sha256`.
- Recover XOR and multiplexer operations from the AIG. This is worth less than expected: a count of the simple cases
  finds 8% fewer operations on `fft`, 15% on `sha256` and 19% on Rocket.
- Lay out state so that a chunk's values sit together.

**Exit:** no slower than one-thread Verilator on `sha256`, and on Rocket with every chunk running, or a
recorded reason why not.

### Phase 5 — several threads

The [threads spike](../architecture/decisions/spikes/cpu-threads.md) tested the design in Decision 0034.

- First, move a running design from one model to several, between two steps. The spike didn't try this.
- One model per thread, divided by `src/repcut.rs`, weighted by the counts that merging already takes.
- `--threads N` allows up to `N`, and one is the default. Jacquard uses fewer if a step is too short.
- Find the step time at which threads start to pay with X and timing on. In the spike, without them, it was about 2 µs.
- Go back to one thread if several are slower, as they are on a busy machine.
- `sim` first. In `cosim` the peripheral models need every edge's outputs, so measure that separately.

**Built for `sim`:** the move and the threaded step. The outputs, X and reports are the same on one to four threads, for
the designs in `sim_backend_check.sh`, `fft` and Rocket running Dhrystone. Still to do: `cosim`. The implementation differs from the decision in these places:

- **The calling thread runs the value check, not the flop's owner.** The check also needs the enables of the flops where a path
  starts, and the ticks of divided clocks. The owner may not have either. The calling thread has the joined
  state of every step, so it runs the same code as with one thread, in the same order. A run with many failing flops therefore
  spends that time on one thread.
- **A thread waits only for threads whose state it reads, or that read its own.** The others can't affect it.
- **The time on one thread is an estimate.** The design is divided instead of merged, so the merged speed is never measured.
  It's taken as the time before, less the share of work that merging would save.
- **A run that won't last long enough isn't divided.** The estimate is 10 µs for each gate. The benchmark recordings of `fft` and
  Dhrystone are too short by that measure.

**Measured** on an idle M2, which has four performance cores, in µs per clock cycle. Jacquard's figures on two and four threads are
after the division:

| Design | 1 thread | 2 threads | 4 threads | Verilator, 1 thread | Verilator, 4 threads |
|---|---:|---:|---:|---:|---:|
| `fft` | 32 | 16 | 5.1 | 34 | 14 |
| Rocket, Dhrystone | 68 | 32 | 28 | 101 | 33 |

- Dividing took 0.3 s for `fft` and 3.5 s for Rocket on four threads, which is 6 and 10 µs for each gate. So the estimate of 10 is about right.
  Nearly all of it is the partitioner. It could run beside the simulation instead of stopping it.
- The whole run of 150,000 cycles of `fft` is 4.3 times faster with `--threads 4`.
- Rocket saves 40 µs per cycle on four threads, so it takes about 87,000 cycles to repay the division. The recording has 50,000, and with a forced
  division the whole run is slower: 97 µs per cycle. With plain `--threads 4` it stays on one thread and loses nothing. Idle Rocket does the same.

**Rocket running Dhrystone divides unevenly.** On four threads, divided after 6,061 edges, the parts evaluate for 18, 10, 20
and 3 µs of each step on a busy M4 Pro. Two things are missing from their weights:

- The counts come from the start of the run, and the program then does something else. One part had 24% of the gates that ran
  before the division, and has 7% after it. Divided after 25,000 edges, the parts take 14 to 17 µs.
- Only gates count. The slowest part also evaluates 63 RAMs in each step, which seem to take about 0.1 µs each.

With a good division the slowest part takes 18 µs instead of 21, so the gain is limited. Counting RAMs is the smaller change. Dividing
later, or again, needs a rule for when.

**Exit:** `fft` faster than four-thread Verilator; Rocket and the C64 no slower than on one thread; the same outputs and reports
for any number of threads. `sim` meets this for `fft` and Rocket. The C64 runs in `cosim`, which doesn't have threads yet.

### Later

- **Fault simulation.** 128 to 512 faulty copies per word already work in the spike. The CPU beat both
  GPUs at it.
- **An optional LLVM route** for runs of many minutes, where 10 to 20% more speed repays the build.

## Risks

- **Activity.** Rocket, NVDLA, Gemmini and the C64 are mostly quiet. `fft` and `sha256` are fully busy, but random data
  on every cycle is an extreme too. Real workloads lie between. Rocket running Dhrystone, in the
  [benchmarks](../benchmarks.md), is the first of those: 71 µs per cycle on an idle M2, against 1.9 while the core
  waits. Metal takes 130 either way. On a busy M4 Pro it was about 57, and 81 for Verilator on one thread.
- **Cranelift is unproven here beyond two-state on Apple silicon.** Check X, 128-bit words and x86 early.
- **Two engines.** Each feature needs an equivalence test, or they will drift apart.
