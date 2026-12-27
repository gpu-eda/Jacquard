# Decision 0026 — Metal cosim keeps per-stage dispatches

**Status:** Proposed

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
three small kernels of one. At these costs they came to about 4.7 µs per edge. The
[throughput plan](../../plans/small-design-cosim-throughput.md#dispatch-cost-on-the-c64-2026-12-27)
timed the C64 with the three small dispatches skipped:

| Kernel | All dispatches | Small dispatches skipped |
|---|---|---|
| Current | 33.9 µs/edge | 26.5 µs/edge |
| Prototype without timing and X work | 24.2 µs/edge | 17.0 µs/edge |

## Decision

- Metal cosim cuts dispatch overhead by issuing fewer dispatches. The small kernels
  move into the stage kernels: `state_prep` and flash din at the head of the first
  stage, the flash step and `gpu_io_step` at the tail of the last.
- Dependent dispatches stay between major stages. Metal cosim does not get a
  persistent kernel that spans several threadgroups.
- A persistent kernel confined to one threadgroup stays open for designs with one
  partition. It is untested, and building it needs its own decision.

## Consequences

- On the C64, folding removes 3 of 5 dispatches per edge and saves an estimated
  2.6–7 µs. The low end is the launch cost of three dispatches. The high end is the
  time saved by skipping them, which folding can't reach in full because their work
  still runs.
- Folding needs the callable peripheral models from Phase 3 of the
  [throughput plan](../../plans/small-design-cosim-throughput.md).
- Each major stage still costs one dispatch per edge, about 1 µs.
- Cosim takes on no co-residency limit, spin watchdog or dependence on undocumented
  memory ordering.
- The evidence is from one M4 Pro and one design. CUDA and HIP were not measured, and
  this record does not cover them.
- Two results would reopen the question: an Apple GPU where a grid barrier is much
  cheaper than a dependent dispatch, or a documented Metal guarantee for ordering
  and co-residency across threadgroups.

## Alternatives rejected

- **Persistent kernel across threadgroups.** It would save at most about 1.2 µs of the
  C64's 33.9 µs per edge, and about 0.7 µs once folding leaves two dispatches. At 64
  threadgroups with a fence it would save nothing. Plain stores reached other
  threadgroups only when the kernel contained a device-scope fence, an effect Metal
  doesn't document. Every run timed out at 248 threadgroups.
- **Merging encoders to save GPU time.** One serial encoder cost the same GPU time
  per dispatch as one encoder each.

## Implementation status

- **Implemented:** the dependent dispatches, in `encode_and_commit_gpu_batch`
  (`src/sim/cosim/metal.rs`).
- **Not built:** folding the small kernels, which is Phase 4 of the
  [throughput plan](../../plans/small-design-cosim-throughput.md).
