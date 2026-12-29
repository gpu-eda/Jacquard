# Decision 0026 — Metal cosim keeps per-stage dispatches

**Status:** Accepted

**Current architecture:** [Cosim runtime](../cosim-runtime.md#batch-dispatch).

**Relates to:** [Decision 0017](0017-cosim-execution-model.md) (this record keeps
its per-edge sequence of dependent kernels and plans to shorten it).

## Context

Metal cosim ran each scheduler edge as a chain of dependent compute dispatches:
`state_prep`, flash din, one `simulate_v1_stage` per major stage, the flash step and
`gpu_io_step` when a UART or bus trace was configured. The alternative was a
persistent kernel: one dispatch that loops over edges and stages, with a barrier
between steps.

The [grid-barrier spike](spikes/metal-grid-barrier.md) measured the alternatives on
an M4 Pro with macOS 27.3:

| Boundary between two steps | Cost |
|---|---|
| Dependent dispatch, 1 threadgroup | 0.87 µs |
| Dependent dispatch, 64 threadgroups | 1.03 µs |
| Software grid barrier, 13 threadgroups | 0.70–0.81 µs |
| Software grid barrier, 64 threadgroups | 0.86–1.02 µs |
| `threadgroup_barrier` inside one 256-thread threadgroup | 32 ns |

The C64 tapeout had 5 dispatches per edge: two stage dispatches of 64 threadgroups and
three small kernels of one. At these costs they came to about 4.7 µs per edge.
Prototypes measured two ways to issue fewer, with the C64's output unchanged. The
details are in the [throughput plan](../../plans/small-design-cosim-throughput.md#dispatch-cost-on-the-c64-2026-12-27).

| Dispatches per edge | Current kernel | Prototype without timing and X work |
|---|---|---|
| 5, unmerged | 33.5 µs/edge | 23.8 µs/edge |
| 3, small kernels merged into one dispatch | 32.0 µs/edge | 22.0 µs/edge |
| 2, small kernels folded into the last stage | 31.2 µs/edge | 22.3 µs/edge |

## Decision

- Metal cosim merges its small kernels into one dispatch per edge. It runs after the
  last major stage: the flash step and `gpu_io_step` for the current edge, then
  `state_prep` and flash din for the next one. The first edge of a batch prepares its
  own inputs.
- Dependent dispatches stay between major stages. Metal cosim does not get a
  persistent kernel that spans several threadgroups.
- A persistent kernel confined to one threadgroup stays open for designs with one
  partition. It is untested, and building it needs its own decision.

## Consequences

- The C64 goes from 5 dispatches per edge to 3. The prototype saved 1.6 µs per edge on
  the current kernel and 1.8 µs without timing and X work.
- Merging works for any partitioning, because nothing else runs during the merged
  dispatch.
- The small kernels' own work remains, about 5 µs per edge on the C64.
- A snapshot of an edge has to be taken before the merged dispatch, which overwrites
  that edge's inputs.
- Cosim takes on no co-residency limit, spin watchdog or dependence on undocumented
  memory ordering.
- The evidence is from one M4 Pro and one design with no UART or bus trace, so merging
  `gpu_io_step` is untested. CUDA and HIP were not measured, and this record does not
  cover them.
- Two results would reopen the question: an Apple GPU where a grid barrier is much
  cheaper than a dependent dispatch, or a documented Metal guarantee for ordering
  and co-residency across threadgroups.

## Alternatives rejected

- **Folding the small kernels into the stage kernels.** Folding into the last stage was
  0.8 µs per edge faster than merging on the current kernel, and no faster without
  timing and X work. It works only when the last stage has one partition. Running
  `state_prep` at the head of the first stage would need a barrier across
  threadgroups, because every partition reads the state it writes.
- **Persistent kernel across threadgroups.** From the costs above, it would save at
  most about 1.2 µs of the C64's 33.5 µs per edge, and about 0.8 µs once merging
  leaves three dispatches. At 64 threadgroups with a fence it would save nothing.
  Plain stores reached other threadgroups only when the kernel contained a
  device-scope fence, an effect Metal doesn't document. Every run timed out at 248
  threadgroups.
- **Merging encoders to save GPU time.** One serial encoder cost the same GPU time
  per dispatch as one encoder each.

## Implementation status

- **Implemented:** the dependent dispatches, in `encode_and_commit_gpu_batch`
  (`src/sim/cosim/metal.rs`).
- **Implemented 2026-12-29:** the merged kernel, `gpu_between_edges` in `csrc/kernel_v1.metal`,
  UART and bus trace included. The last edge of a batch keeps the separate kernels, because
  the CPU can change the state before the next one.
- **Learned in building it:** merged with the UART, bus-trace and raster code always present, it was
  0.6 µs per edge slower than the separate kernels on an M2. So it is compiled for each run
  without the peripherals that the run doesn't use. The
  [throughput plan](../../plans/small-design-cosim-throughput.md) has the measurements.
