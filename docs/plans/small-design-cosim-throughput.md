# Small-design cosim throughput

**Status:** Active.

**Goal:** run small, latency-bound designs through `jacquard cosim` as close to
real time as the architecture allows, starting on Metal. The benchmark is the C64
tapeout (`~/Code/Retro/c64-tapeout`), a 58.7k-AIG-node post-PnR GF180 netlist, on
an M4 Pro with 20 GPU cores. Most of the work is engine work that isn't
C64-specific.

This plan holds the ordering and the exit criteria. It does not hold the design.
Each phase that makes a choice lands a Proposed decision record before its code
(see [Decisions this plan needs](#decisions-this-plan-needs)), and each phase that
ships moves its present-tense description into the area docs
([cosim runtime](../architecture/cosim-runtime.md),
[simulation engine](../architecture/simulation-engine.md)).

## Where the C64 run stands

Measured on the M4 Pro on 2026-12-27, after Phase 1 and with deterministic
partitioning. Details are in [Results](#results).

- **Per-edge wall:** 33.5 µs per scheduler edge without a snapshot consumer, about
  29.9k edges/s, and 34.6 µs with the video tap.
- **Edges per C64 cycle:** `clk_pad` is 64 MHz and an on-die ÷2 divider makes the
  32 MHz `clk32`, so one C64 system cycle is 4 scheduler edges.
- **Real time:** 128M edges/s. Today's rate is about 7.5k C64 system cycles/s, or
  1/4300 of real time. A cold KERNAL boot of about 1.5M CPU cycles takes about
  1.8 hours at that rate (*estimate*).
- **GPU time split:** `simulate_v1_stage` 90%, `state_prep` 5%, the QSPI memory
  models 5%.

Each edge is 5 dependent dispatches on the C64: `state_prep`,
`gpu_apply_flash_din`, two major stages of `simulate_v1_stage`, and
`gpu_model_step`. `gpu_io_step` runs only when a UART or bus trace is
configured.

The C64 post-CTS netlist has 6.2k flops, all positive-edge (`dffq`/`dffrnq`),
and no negative-edge flops or latches.

`cosim` defaults to `--num-blocks 64` (`src/bin/jacquard.rs`). The docs' advice
to pass `1` for Metal applies to `sim`'s positional argument, not cosim.

## The ceiling

Real time needs one C64 cycle per 31 ns. Even fully fused, each cycle pays at
least one GPU-wide sync per major stage, and that sync is microseconds. The best
plausible gate-level result on Metal is 2–5 µs per C64 cycle, about 0.6–1.5% of
real time (*estimate*). At that rate a PAL frame takes about 2 s and a cold boot
2–4 minutes. The boomerang engine is built for throughput on wide designs; a
59k-node design is latency-bound instead.

Approaching 1× needs a different abstraction level, and this plan doesn't
schedule it:

- **Word-level RTL simulation on the CPU cores.** Verilator runs the C64's RTL at
  0.083 µs/edge on one thread of the M4 Pro, about 1/11 of real time.
- **Fast-forward hybrid.** Run at RTL speed to the point of interest, then load
  that state into the post-PnR netlist by flop-name mapping and continue
  gate-level in Jacquard. Phase 5's checkpoint format is the natural landing
  point for that state.

## Phases

Phases 1, 2, 3 and 5 are independent and can run in parallel. Phase 4's merged
kernel should use Phase 3's shared header, and Phase 6 needs Phase 3.

### Phase 0 — baseline

Build `main` with `--features metal` and run the C64 from the post-fix post-CTS
netlist with `--cosim-perf-json`, once with the video tap and once without any
snapshot consumer. Record edges/s, the GPU-time split, and the C64's partition
count, major stages and `state_size`.

**Exit:** a committed baseline table in this plan that every later phase is
measured against.

**Deterministic partitioning (done).** The Phase 0 baseline ran mt-kahypar with the `LargeK` preset and no
seed ([#127](https://github.com/gpu-eda/Jacquard/issues/127)), so partition counts
and boomerang depths changed between runs of the same design. That moves the
critical path and therefore µs/edge.
[#268](https://github.com/gpu-eda/Jacquard/pull/268) fixed it with the
`Deterministic` preset and an ordered merge, so a given design and options now
always partition the same way.

### Phase 1 — dispatch overhead (Tier 0)

Code-only changes with no decision to make:

- **Skip `gpu_io_step` when no UART or bus trace is configured.**
- **One compute encoder per batch.** A compute encoder with the default serial
  dispatch type orders its dispatches, so the per-edge encoder churn can go
  without changing any kernel. The Phase 2 spike found the GPU-side cost
  unchanged, so this is worth only the CPU encode time it saves.
- **Encode batch k+1 while batch k runs** when no CPU-side model is registered.
  The C64 has none: both QSPI memories run on the GPU.
- **Split the snapshot cost** into the GPU blit and the CPU walk in the perf
  report, so Phase 5 knows which half it's removing.
- **Sweep `--num-blocks` (20, 40, 64, 128) and `--level-split`** on the C64.
  Each extra major stage adds a serial GPU job per edge.

**Exit:** C64 edges/s with and without the snapshot consumer, against Phase 0.
Cross-backend VCD equivalence still byte-identical.

### Phase 2 — persistent-kernel spike (done)

Microbenchmark on the M4 Pro: cost per dependent dispatch as separate encoders
versus one encoder; a software grid barrier on device atomics across 1–40
threadgroups, including the threadgroup count where co-residency stops holding;
and a single-threadgroup loop with `threadgroup_barrier` only. Spike doc and code
under `architecture/decisions/spikes/`.

**Exit:** numbers good enough to choose between multi-threadgroup persistent,
single-threadgroup persistent, or staying with dispatches. Done: see
[the spike](../architecture/decisions/spikes/metal-grid-barrier.md) and Phase 4.

### Phase 3 — single-source peripherals

The QSPI flash model is hand-written three times
([#243](https://github.com/gpu-eda/Jacquard/issues/243)), and bug #222 was the
same bug in all three. Phase 4's merged kernel makes this a blocker, because
the peripherals must be functions called from one kernel, not separate dispatches.

The approach, from a December 2026 survey of single-source GPU tools: one
portable C++ header per peripheral, included by the Metal kernel, the shared
CUDA/HIP `*_impl.cuh`, and the host C++ model. A small macro layer covers address
spaces (`device`, `constant`) and qualifiers. Layout `static_assert`s in the
header and matching assertions in Rust replace today's hand-synced "must match"
comments. No surveyed tool emits callable functions for all four targets:

- **Slang** emits CUDA, MSL and C++ text but has no HIP target.
- **CubeCL** is a runtime that compiles and launches whole kernels.
- **rust-gpu**, **Rust-CUDA** and **cuda-oxide** each miss CUDA or Metal.

Decision 0017's Tier 3 becomes a restricted-Rust front end that generates this
header, later, so the header is its output format and nothing is lost by starting
here.

Steps: migrate the flash model first, then UART and bus trace. Add a
differential test that drives the shared model and an independently written
protocol-level reference with the same randomized command and pin streams,
because one source can no longer catch a bug shared by all copies.

**Exit:** one source for each GPU peripheral; all backends byte-identical; the
differential test in CI.

### Phase 4 — the simulation kernel's own cost

**A CPU backend is proposed ahead of this phase.** Code compiled from the AIG runs the C64 at 0.67 µs
per edge on one M4 Pro core, against 23 on its GPU
([spike](../architecture/decisions/spikes/compiled-backend.md)). The
[compiled CPU backend plan](compiled-cpu-backend.md) covers it. This phase then serves large, busy
designs, and that spike adds a step worth doing early: skip blocks whose inputs didn't change. That
is 79–87% of block runs on Rocket, NVDLA and Gemmini.

**Order changed 2026-12-28.** Specialised kernels come first, because they gain the most for the
least risk. The [kernel cost spike](../architecture/decisions/spikes/kernel-cost.md) shows where
the time goes on four designs:

1. **Compile timing and X out of runs that don't use them.**
   [Decision 0029](../architecture/decisions/0029-specialised-kernels-for-timing-and-x.md)
   (Accepted). It takes 36% off the C64's stage kernels, 31% off Rocket, 14% off NVDLA and 12%
   off Gemmini on the M4 Pro. Both features stay.
   - Add `TIMING` and `XPROP` to `csrc/kernel_v1_impl.cuh` as template parameters, and to
     `csrc/kernel_v1.metal` as function constants.
   - Choose the variant in one place per backend, for `sim` and `cosim`.
   - Test each of the four combinations against today's kernel with the feature really on: X-masks,
     arrivals and violation events must be identical.
   - Record CUDA and HIP build time and binary size before and after.

   **Built 2026-12-29.** All four variants match the old kernel on Metal and CUDA, violations and
   arrival times included. CI repeats the check on each GPU with `scripts/ci/kernel_variant_check.sh`.

   | Timing and X off | Before | After |
   |---|---|---|
   | C64 cosim, M4 Pro, µs per edge | 24.6 | 19.7 |
   | Rocket, RTX 5060 Ti, µs per cycle | 17.4 | 11.7 |
   | NVDLA, RTX 5060 Ti, µs per cycle | 17.8 | 13.1 |

   On CUDA the binary grows from 53.3 to 55.2 MB, and a rebuild after a kernel change from 17 to
   19 seconds. HIP's cost and speed weren't measured. The launchers take one new argument, whether X
   is on, because the X-mask pointer is never null.

   **Arrival times moved to the host the same day**
   ([Decision 0031](../architecture/decisions/0031-arrival-times-computed-once.md)), to fix missed
   violations ([#281](https://github.com/gpu-eda/Jacquard/issues/281)). `TIMING` is gone, so there are
   two variants. The decision left these points open:
   - Arrivals are computed on the netlist, not the AIG. An AIG node carries the delay of every buffer
     folded into it, whichever branch the buffer is on, and hold checks need the branch.
   - Launch and capture both use the flop's own clock arrival.
   - Rise and fall aren't told apart, so setup is pessimistic on long paths. On the MCU SoC at 25 ns,
     OpenSTA finds 76 failing flops and Jacquard 1,278. Splitting them is
     [#256](https://github.com/gpu-eda/Jacquard/issues/256).
   - Paths between clock edges get a whole period, so setup violations on them are missed.
   - Cosim had never reported its violations, so it no longer sends timing data to the GPU.
2. **Read less script per stage.** Each boomerang stage reads 20 KB whatever it holds. Leaving
   those reads out halves Rocket and NVDLA on the M4 Pro and takes three quarters off Gemmini.
   35–60% of the shuffle entries are zero. Start with a spike on a smaller format, and on reading
   two stages ahead. A format change needs its own decision.
3. **The steps below**, which mostly help the C64.

These steps don't catch Verilator on the M4 Pro by themselves. See
[Against Verilator](#against-verilator-2026-12-28).

The Phase 2 spike ([Metal grid barrier](../architecture/decisions/spikes/metal-grid-barrier.md))
measured a dependent dispatch at about 1 µs on the M4 Pro, whether or not it opens
a new encoder. After Phase 1 the C64 has 5 dispatches per edge, which at that rate
cost about 4.7 µs of its 33.9 µs. Most of the rest is `simulate_v1_stage`, and that is
now the target.

A multi-threadgroup persistent kernel is not worth building
([Decision 0026](../architecture/decisions/0026-metal-cosim-dependent-dispatches.md)). Its grid barrier
costs 0.70–0.81 µs at 13 threadgroups, saving at most about 1.2 µs per edge, and it
relies on undocumented fence behaviour and a co-residency limit. A
single-threadgroup persistent kernel replaces each boundary with a ~32 ns
`threadgroup_barrier`, but serialises the partitions onto one core. It pays off
only for designs that fit in one partition. The C64 has 13.

The [breakdown](#where-an-edges-time-goes-2026-12-27) of the kernel without timing and
X work splits its 23.8 µs/edge into about 8 µs in the boomerang stage loop, about 7 µs
in the three small kernels, and about 8 µs in the rest of the stage kernels. Steps:

- **Merge the small kernels into one dispatch.** After the last stage, one threadgroup
  runs the flash step, then `state_prep` and flash din for the next edge. A prototype
  took the C64 from 33.5 to 32.0 µs/edge, with identical output
  ([Results](#dispatch-cost-on-the-c64-2026-12-27)). It should use Phase 3's shared
  peripheral code.

  **Built 2026-12-29**, UART and bus trace included. µs per edge, on the C64 with edge skipping
  and on the small `dual_uart` fixture, which evaluates every edge:

  | | Separate kernels | Merged, all peripherals compiled in | Merged, only those in use |
  |---|---|---|---|
  | C64, M4 Pro, raster sink | 20.0–20.3 | 19.7–20.0 | 18.7–18.8 |
  | C64, M2, raster sink | 35.9 | not measured | 34.7 |
  | C64, M2, no raster sink | 33.9 | 34.6 | 32.9 |
  | `dual_uart`, M4 Pro | 14.6–14.9 | not measured | 11.3–11.5 |

  On the C64 the saving is smaller than the prototype's 1.6–1.8 µs because skipping has since halved the
  edges that have dispatches to merge.
- **Cut the small kernels' own work.** About 5 µs/edge remains after merging.
  `state_prep` copies the whole output state into the input state on every edge, so
  that copy is the first thing to examine. **Examined 2026-12-29:** the copy isn't worth pursuing.
  Leaving it out altogether saves 0.8 µs per edge on the M2, and copying four words at a time
  saves nothing.
- **Cut the stage kernels' fixed cost.** The 8 µs outside the stage loop covers launch,
  global reads, SRAM access and writeout. It needs its own breakdown.
- **Cut the per-stage latency.** Fewer barriers per stage, and a gather that
  issues fewer threadgroup-memory loads per thread, for example more bits per
  load or a wider tree level per barrier.
- **Shorten the critical path.** Never run two partitions on one block (default
  `--num-blocks` to at least the partition count), prefer two major stages, and
  give the partitioner a depth objective so partitions are shallower rather than
  only fewer.
- **Single-threadgroup persistent kernel** as an opt-in for
  one-partition designs. Untested.

**Exit:** C64 edges/s against Phase 1, and Rocket, NVDLA and Gemmini cycles/s, measured on a
quiet machine; equivalence unchanged.

### Phase 5 — traces from checkpoints, not per-edge snapshots

Two things cross the GPU→CPU boundary per edge today: the full-state snapshot
that every VCD, stimulus VCD and signal-stream tap rides on, and the CPU walk over
it. The rule this phase introduces: a consumer that must watch live becomes a GPU
device model, and everything else is reconstructed afterwards from checkpoints.

**Checkpoint and restore.** Save the state buffer, SRAMs, QSPI backing stores and
GPU peripheral state, and resume from it. Resuming at the C64's BASIC READY prompt
turns hours of boot into seconds. No checkpoint support exists in `src/` today.

**Replay for waveforms.** This borrows from CXXRTL's record/replay
(`backends/cxxrtl/runtime/cxxrtl/cxxrtl_replay.h` in Yosys). CXXRTL records only
inputs, flops and memories, and rebuilds every other net by re-evaluating the
design. Jacquard can record less, because it is deterministic and has no black
boxes. The only values in a run that aren't a function of earlier state are the
design inputs. Those come from the CPU drive schedule, the CPU models' overrides
and the GPU peripherals. A checkpoint that includes GPU peripheral state lets
replay re-run the peripherals, so the per-edge log is only the CPU models'
overrides. The C64 registers no CPU models, so its record is just the periodic
checkpoints. A waveform for a window comes from replaying it from the nearest
checkpoint and tracing only the requested nets.

Three smaller CXXRTL ideas apply to whatever still records live:

- **Change detection at the source.** Compare words against the previous edge on
  the GPU and stream-compact `(word, value)` pairs, instead of copying the whole
  buffer and diffing on the CPU.
- **SRAM as a write log.** Emit `(sram, addr, data)` only for writes that change a
  row. `sram_dump` snapshots and diffs on the CPU once per batch today.
- **Alias folding at VCD setup.** Map each traced net to its AIG pin and invert
  bit, so equal and inverted nets share one stored value.

The checkpoint is also what the multi-clock plan's MC.5 record-and-replay
([multi-clock plan](multi-clock-and-stimulus-architecture.md)) builds on, so
design it for both.

**Exit:** C64 resumes from a READY checkpoint; a replayed window's VCD is
byte-identical to the same window traced live; throughput runs carry no
per-edge snapshot.

### Phase 6 — GPU raster sink

The first GPU device model. The video tap needs six signals per pixel strobe,
about 8M records per second at C64 real time. A raster sink assembles the frame
on the GPU instead and the CPU reads one finished frame per vsync, about 79 KB for
a PAL VIC-II frame of 504×312 pixels at 4 bits.

Per edge, on the GPU: on a rising pixel strobe, store the data bits at `(x, y)`
and advance `x`; on hsync, reset `x` and advance `y`; on vsync, close the frame,
compute its CRC-32, swap front and back buffers and bump the frame counter. Per
batch, on the CPU: if the counter moved, hand the front buffer to the outputs (a
socket, a PNG directory, a JSONL of frame records).

Requirements:

- **Bounded writes.** Pixels outside `max_width × max_height` are dropped and
  counted. Frames with implausible geometry are marked `unstable`, because sync is
  noise before the video chip is programmed. The first July grabber emitted 59
  one-pixel frames.
- **Golden frames.** The per-frame CRC lets a test assert frame N's checksum
  without storing images. It's computed sequentially by the one thread closing the
  frame, so it's identical on every backend.
- **No extra dispatch.** It runs in the existing observe kernel, which becomes
  part of the merged small-kernel dispatch after Phase 4.
- **Single source.** Written in the Phase 3 header from the start.
- **Plural config** (`raster_sinks`), resolving nets through the same
  `resolve_to_state_pos` path the signal-stream tap uses.

C64 validation needs a bring-up ROM that paints known colours, which also settles
the colour-index bit order the July run left open.

**Exit:** the C64 renders frames with no snapshot ring enabled; frame CRCs match
across CPU and Metal; a golden-frame test in CI on a small fixture.

**Built (2026-12-27)**, with these departures. The guide is
[Raster sinks](../raster-sinks.md).

- The outputs are a socket and a JSONL log of checksums. There's no PNG output, which
  would have added a dependency. `scripts/raster_view.py` shows or saves the frames.
- The CPU computes the CRC-32 when it reads a finished frame. It's the same value, without
  a long loop on one GPU thread.
- Each sink has a ring of eight frames in place of two, because one batch can finish more
  than one small frame. Frames with too few pixels are counted and discarded in place of
  being sent as `unstable`.
- It runs in the memory kernel in place of the observe kernel, because that's the one that
  steps models for skipped edges. A run with a raster sink therefore still skips them.

On the C64 with the bring-up ROM, three frames in a row match the ROM's expected picture at
every pixel checked: 64,000 in the display window and 450 in the border bands. The colour
index bits are therefore in the order `chip_core.sv` gives. A PAL frame takes 2,515,968
scheduler edges.

### Phase 7 — fewer edges (Tier 1)

This runs alongside Phase 4, because it removes whole evaluations rather than
trimming one. The C64 makes four evaluations per `clk32` cycle, one for each `clk_pad`
transition. A trace of the July 16 netlist ([Results](#clock-domains-of-the-c64-2026-12-27))
shows what each one is for:

| Evaluation | What changes |
|---|---|
| `clk_pad` rising, with `clk32` rising | every flop |
| `clk_pad` rising, with `clk32` falling | the 167 flops of the PSRAM controller and divider |
| `clk_pad` falling, twice | no flop, but outputs settle to the new flop values |

- **Take `clk32` from its divider.** Done:
  [Decision 0027](../architecture/decisions/0027-internal-clocks-from-design-state.md)
  derives a divided clock's edges from the divider flop. `clk32` now rises with
  `clk_pad` as in the table, which leaves both falling edges free to drop. Before, only
  one evaluation in four changed no flop.
- **Drop the falling-edge evaluations.** Done, on every backend; see
  [Results](#skipping-idle-edges-2026-12-27). No flop uses a falling edge and neither clock
  feeds logic. The evaluation can't simply be skipped, though. A rising-edge
  evaluation computes outputs from the flop values before the edge, so it is the falling
  one that shows the flash model its new SCK, CSN and data. Without it the flash would
  answer one `clk_pad` cycle late. Evaluate only the cone of the peripheral-observed
  outputs, from the new flop values, before the flash step. On the C64 that is 57 AND
  gates. [Decision 0028](../architecture/decisions/0028-skip-edges-that-change-no-flop.md)
  sets out when an edge may go, and lists where the code departed from it.
- **Evaluate only the logic a clock domain needs.** When only `clk_pad` flops can
  change, run only the partitions that feed them. That is 1,132 of 26,423 gates. It needs
  the partitioner to group logic by the clock or enable of the flops it feeds, and the
  GPU to choose the group from the divider's state on each edge. This is the part of the
  [multi-clock plan](multi-clock-and-stimulus-architecture.md)'s island idea that a design
  with one external clock needs, and it is planned here. Phase 8 extends it to ordinary
  clock enables.
- **Fall back when a run observes more.** An output VCD, a trace or a bus monitor sees
  the settled outputs on every edge, so such a run keeps every evaluation unless its
  nets are in the evaluated cone. Timing arrivals and X-masks must match too.

Dropping the falling edges leaves two evaluations per `clk32` cycle, and splitting the
domains leaves one full and one small. The gains are bounded by 2× and 4×, ignoring
dispatch cost and the added cones. The first gives 1.7× on an M2 and
1.4× on an M4 Pro. The second isn't measured.

**Exit:** two evaluations per `clk32` cycle, then one full and one small; flop state
and flash traffic identical to a run with every edge; equivalence unchanged on designs
that do have negedge flops.

### Phase 8 — less logic per evaluation (Tier 3)

- **Partition-level activity skipping.** A partition whose gathered inputs match
  the previous evaluation can skip its boomerang passes. The C64's 32-phase
  sequencer clocks its CPU and CIA logic on a few of every 32 `clk32` cycles.
  Weighting the RepCut hypergraph by clock enable raises the hit rate. Do it after
  Phase 4, because skipping compute doesn't remove dispatch overhead.
- **A simulation-optimised netlist.** Measure the pre-PnR and RTL-on-ramp
  netlists for depth and major-stage count against post-PnR.

**Exit:** measured gain on the C64, or a recorded negative result.

## Decisions this plan needs

Each lands as a Proposed record before the code that implements it.

| Decision | Phase | Form |
|---|---|---|
| Peripherals single-sourced in a portable C++ header; restricted Rust generates it later | 3 | Amends [Decision 0017](../architecture/decisions/0017-cosim-execution-model.md) Tier 3 |
| Keep dependent dispatches on Metal; merge the small kernels; no multi-threadgroup persistent kernel | 4 | [Decision 0026](../architecture/decisions/0026-metal-cosim-dependent-dispatches.md), Accepted |
| Kernels specialised for timing and X-propagation | 4 | [Decision 0029](../architecture/decisions/0029-specialised-kernels-for-timing-and-x.md), Accepted |
| Arrival times computed once, on the host | 4 | [Decision 0031](../architecture/decisions/0031-arrival-times-computed-once.md), Accepted |
| A smaller script format, if the spike supports one | 4 | New record; amends [Decision 0015](../architecture/decisions/0015-boomerang-execution-model.md) |
| Single-threadgroup persistent kernel, if built | 4 | New record |
| Traces from checkpoints and replay; live consumers become GPU device models | 5 | New record; narrows [Decision 0022](../architecture/decisions/0022-flow-controlled-io.md)'s per-tap projection to a fallback |
| Clocks made inside the design come from design state, not the scheduler | 7 | [Decision 0027](../architecture/decisions/0027-internal-clocks-from-design-state.md), Accepted |
| Dropping evaluations on edges no flop uses | 7 | [Decision 0028](../architecture/decisions/0028-skip-edges-that-change-no-flop.md), Accepted |

Phase 1 and the raster sink's config need no decision record.

## Results

### Against Verilator (2026-12-28)

The C64 on the M4 Pro, with the bring-up ROM. Verilator has no timing or X checks, and
Jacquard ran without them.

| Simulator | µs/edge |
|---|---|
| Jacquard on Metal, post-CTS netlist | 23.0–23.1 |
| Verilator, same netlist, 1 thread | 2.4–2.5 |
| Verilator, same netlist, 2 threads | 1.1 |
| Verilator, RTL, 1 thread | 0.083 |

[A spike](../architecture/decisions/spikes/size-crossover.md) then tested two ways the GPU
might win:

- **Larger designs.** 8-thread Verilator took 14, 27 and 78 µs per clock cycle on Rocket, NVDLA
  and Gemmini. Jacquard's GPU time was 33, 37 and 190.
- **Many copies per dispatch.** 128 copies of the C64 cost 2.2 µs per edge each, about the
  same as one Verilator thread. Ten Verilator processes at once cost 0.25.

### Phase 0 baseline (2026-12-27)

`main` at `23b63aae`, Metal, M4 Pro. Netlist: the C64's post-fix post-CTS run
(`RUN_2026-07-16_05-38-58/35-openroad-resizertimingpostcts`), which boots KERNAL.
100k edges per run, `--level-split 30`. That netlist doesn't map at the
Makefile's default `--level-split 40`, which was tuned for the older `final/`
netlist.

The design partitions into 14 partitions in major stage 0 and 1 in stage 1, with
a 1282-word state buffer, so the per-edge snapshot is 10 KB. Each edge is 6
compute dispatches, plus the blit when a snapshot consumer is on.

| Configuration | µs/edge (wall) | µs/edge (GPU) | edges/s | Real time |
|---|---|---|---|---|
| No snapshot consumer | 37.4 | 35.8 | 26.7k | 1/4800 |
| Video tap (`signal_streams`) | 55.1 | 48.6 | 18.1k | 1/7100 |

The video tap costs 17.7 µs/edge: 12.7 µs of GPU time for the blit and about
5 µs of CPU walking the snapshots. The GPU is 96% busy without the tap, and CPU
encode is 3.7% of wall, so batch pipelining is worth at most a few percent.

The first `--num-blocks` and `--level-split` sweeps showed two cliffs, 277 µs/edge
at 8 blocks and 927 µs/edge for a three-stage split. Neither reproduced. Other
GPU jobs were running on the machine at the time, and repeated runs of identical
configurations varied between 39 and 289 µs/edge under that interference.
Partitioning also wasn't deterministic at the time (#268 fixed that since).
Measurements need a quiet
machine, three runs per configuration, and medians.

Re-measured, the cost is linear: about 12 µs plus 2.0 µs per boomerang stage on
the critical path, summed over major stages. The critical path counts the
deepest block in each major stage, including the partitions a block runs one
after another. Eight blocks put two partitions on some blocks and cost about
52 µs/edge; a three-stage split `20,40` costs about 47 µs/edge. Twenty or more
blocks, one partition per block and the two-stage `--level-split 30` stay best at
about 37 µs/edge.

### Phase 1 result (2026-12-27)

Measured on the M4 Pro with the GPU otherwise idle, 100k edges, `--level-split 30`.
Medians of three interleaved runs, which agreed within about 1%. Both builds use the
deterministic partitioning of Decision 0025
([#127](https://github.com/gpu-eda/Jacquard/issues/127)), so all twelve runs had the
same 12 + 1 partitions and the difference is Phase 1 alone
([#267](https://github.com/gpu-eda/Jacquard/pull/267)).

| Configuration | Before (µs/edge) | After (µs/edge) | edges/s after | Real time after |
|---|---|---|---|---|
| No snapshot consumer | 37.7 | 33.5 | 29.9k | 1/4300 |
| Video tap (`signal_streams`) | 54.9 | 34.6 | 28.9k | 1/4400 |

The video tap now costs about 1 µs/edge instead of 17. GPU time is 97% of what is
left, so the next gains have to come from Phase 4. The Phase 0 baseline above holds:
its 37.4 and 55.1 µs/edge are within 1% of the "before" column.

Before-and-after comparisons can also run on an M2 with 10 GPU cores, where five
identical runs agreed within 0.3%. Headline numbers stay on the M4 Pro.

### Hardware profile and kernel variants (2026-12-27)

`gpudebug` (Xcode 27.3) profiled 40 captured C64 edges on the M4 Pro, with no
snapshot consumer and deterministic partitioning (12 + 1 partitions, depth 4).
`simulate_v1_stage` takes about 90% of GPU time, `state_prep` 5% and the two flash
kernels 5%. ALU utilisation is under 3% and kernel occupancy about 3%, which
suggests that latency is the limit rather than throughput. The command-line profile
gives costs per shader and per dispatch, not per source line.

The kernel computes arrival times and writes the X arrays on every stage, even
when timing and X-propagation are off. Four variants tested what that costs. Each
was timed three times, interleaved, over 100k edges, and the runs agreed within
0.1 µs.

| Variant | µs/edge | Instructions | Spilled bytes |
|---|---|---|---|
| current kernel | 33.2 | 2080 | 144 |
| no arrival tracking | 30.6 | 1881 | 112 |
| no arrival tracking or X-propagation | 23.6 | 1026 | 48 |
| the same, with script words read at use instead of prefetched | 24.4 | 1004 | 0 |

Removing both saves 29% and reaches 42k edges/s, or 1/3000 of real time. Register
spilling is not the main cost, because the last variant spills nothing and is
slightly slower. All four variants wrote byte-identical output VCDs over 20k
edges. That covers the top-level outputs of one design. The full cosim fixtures
have not run on the variants.

### Dispatch cost on the C64 (2026-12-27)

Prototypes cut the C64's 5 dispatches per edge in two ways:

- **Merged:** one dispatch after the last stage runs the flash step, then `state_prep`
  and flash din for the next edge. That leaves 3 dispatches.
- **Folded:** the last stage's threadgroup does the same work itself, leaving 2. It
  works only when the last major stage has one partition, as the C64's does.

M4 Pro, macOS 27.3, no snapshot consumer, 50k edges, median of three interleaved runs:

| Configuration | Current kernel (µs/edge) | No timing or X work (µs/edge) |
|---|---|---|
| 5 dispatches, as today | 33.5 | 23.8 |
| Merged, 3 dispatches | 32.0 | 22.0 |
| Folded, 2 dispatches | 31.2 | 22.3 |
| Small kernels skipped, timing only | 26.5 | 17.0 |

Runs of one configuration differed by up to 0.6 µs, apart from one skipped run that was
3 µs slower. On the kernel without timing and X work, merged and folded are within that
spread of each other. Both prototypes gave the same output VCD as
today's code over 100k edges. That covers one design's top-level outputs. The cosim
fixtures, UART and bus tracing have not run on the prototypes.

Skipping the small kernels gives wrong results, so that row is timing only. It shows
that their own work is most of their cost: about 5 µs/edge remains after merging.

Running with 13 or 20 blocks instead of the default 64 made no clear difference.

### Where an edge's time goes (2026-12-27)

These variants remove one part of the boomerang stage loop from the kernel without
timing and X work. Their results are wrong on purpose. Same setup as above, 23.8 µs/edge
with nothing removed:

| Removed | µs/edge | Saved |
|---|---|---|
| shuffle gather | 20.5 | 3.3 |
| barriers | 21.1 | 2.8 |
| AND tree | 22.1 | 1.8 |
| script loads | 23.5 | 0.4 |
| the whole stage loop | 15.5 | 8.3 |

The loop has 5 barriers in the source. One sits in a 3-pass loop, so 7 run per stage.
The critical path is 7 boomerang stages over the two major stages, so a stage costs
about 1.2 µs.

The other 15.5 µs is outside the loop. The small kernels account for about 7 µs of it,
from the skipped row above. The remaining 8 µs or so is the stage kernels' launch,
global reads, SRAM access and writeout, which these runs don't separate.

Timing and X work adds about 10 µs/edge to these figures. Which parts it lands in hasn't
been measured, and neither has a run with X-propagation switched on.

### Clock domains of the C64 (2026-12-27)

Traced through buffers and inverters from `clk_PAD2CORE` and the divider's output, on
the netlist the timings above use. No simulation was run.

| | `clk_pad` | `clk32` |
|---|---|---|
| Flops and SRAMs clocked | 167 | 6,057 |
| Falling-edge flops | 0 | 0 |
| Logic gates fed by the clock | 0 | 0 |
| Gates in the cones that feed them | 1,132 | 24,713 |
| Logic depth of those cones | 23 | 24 |

The design has 26,423 combinational gates, buffers included. The `clk_pad` domain is the
divider flop and the PSRAM controller, which also produces the flash pins. SCK and
SIO[1:3] come straight from flops. The two chip selects and SIO[0] pass through up to 6
levels of logic, 17 to 23 gates each.

### Dropping falling edges (2026-12-27)

A prototype on the CPU backend replaces each falling-edge evaluation with the cone of the
flash and PSRAM pins: 57 AND gates fed by 19 flops. Over 60,000 edges of the C64 it was
compared with a run that evaluates every edge. The whole output state and the SRAMs were
compared on every rising edge, and the memory pins and the data they return on every edge.

| `clk32` placement | Edges that change no flop | Mismatches with the cone | Mismatches with no cone |
|---|---|---|---|
| As cosim places it today | 1 in 4 | 0 | 51,461 |
| Rising with `clk_pad`, by `phase_offset_ps` | 2 in 4 | 0 | 50,281 |

A Metal prototype evaluates the cone inside the memory model's dispatch, so a dropped edge
adds no dispatch. It ran on top of Decision 0027's code. Over 60,000 edges, compared every
64 edges, flops, outputs, SRAM and memory state matched a full run at all 938 points.
Dropping the edges with no cone failed at 823.

| M2 (`macos-runner-1`), 50,000 edges, 3 runs each | µs per edge |
|---|---|
| Every edge evaluated | 99.1 |
| Falling edges dropped, cone in the memory dispatch | 58.4–58.6 |

Neither prototype handles X-propagation, UARTs, bus traces or a snapshot consumer. The M4
Pro isn't measured yet. The code is on the local branch `spike/metal-skip-falling` (not
pushed).

### Skipping idle edges (2026-12-27)

The code for Decision 0028, on the C64. Over 60,000 edges it skips 29,905, and all seven
checkpoints are identical to those of a run with `--no-edge-skipping`.

| M2 (`macos-runner-1`), 60,000 edges, 3 runs each | µs per edge |
|---|---|
| `--no-edge-skipping` | 99.1 |
| Default | 59.1–59.2 |

Under `--xprop` the C64 skips nothing, because some of its flops are reset by other flops
and that reset could be unknown.

| M4 Pro, 300,000 edges, 3 runs each | µs per edge |
|---|---|
| `--no-edge-skipping` | 32.9–33.4 |
| Default | 23.0–23.1 |

The gain is 1.4× there, against 1.7× on the M2. At 23 µs per edge the C64 runs at about
1/2,950 of real time.
