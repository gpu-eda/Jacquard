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
an M4 Pro:

| Boundary between two steps | Cost |
|---|---|
| Dependent dispatch, 20–40 threadgroups | 0.94–0.98 µs |
| Software grid barrier, 20–40 threadgroups | 0.70–0.83 µs |
| `threadgroup_barrier` inside one 256-thread threadgroup | about 31 ns |

The encoder added nothing to the cost of a dependent dispatch. The C64 tapeout had 5
dispatches per edge, about 5 µs of its 33.2 µs.

## Decision

- Metal cosim keeps dependent dispatches between major stages. It does not get a
  persistent kernel that spans several threadgroups.
- Dispatch overhead is reduced by having fewer dispatches. The small kernels move
  into the stage kernels: `state_prep` and flash din at the head of the first stage,
  the flash step and `gpu_io_step` at the tail of the last.
- A persistent kernel confined to one threadgroup stays open for designs of one or
  two partitions. Building it needs its own decision.

## Consequences

- Each major stage still costs about 1 µs per edge in dispatch overhead, so
  partitionings with fewer major stages are preferred.
- On the C64 tapeout, folding removes 3 of 5 dispatches per edge, an estimated 3 µs.
  It needs the callable peripheral models from Phase 3 of the
  [throughput plan](../../plans/small-design-cosim-throughput.md).
- Cosim takes on no co-residency limit, spin watchdog or dependence on undocumented
  memory ordering.
- The evidence is from one M4 Pro on macOS 26.3. CUDA and HIP were not measured, and
  this record does not cover them.
- Two results would reopen the question: an Apple GPU where a grid barrier is much
  cheaper than a dependent dispatch, or a documented Metal guarantee for ordering
  and co-residency across threadgroups.

## Alternatives rejected

- **Persistent kernel across threadgroups.** It would save about 1 µs of the
  C64's 33.2 µs per edge. Plain stores reached other threadgroups only when the kernel
  contained a device-scope fence, which Metal doesn't document. Every run timed out
  at 248 threadgroups or more, and Jacquard's larger kernels would hit that limit
  sooner.
- **Merging encoders to save GPU time.** One serial encoder cost the same GPU time
  per dispatch as one encoder each. Merging them saves only CPU encode time.

## Implementation status

- **Implemented:** the dependent dispatches, in `encode_and_commit_gpu_batch`
  (`src/sim/cosim/metal.rs`).
- **Not built:** folding the small kernels, which is Phase 4 of the
  [throughput plan](../../plans/small-design-cosim-throughput.md).
