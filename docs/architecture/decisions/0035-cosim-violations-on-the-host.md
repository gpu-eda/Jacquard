# Decision 0035 — Cosim finds timing violations on the host

**Status:** Proposed

**Current architecture:** [Timing correctness](../timing-correctness.md), [Cosim runtime](../cosim-runtime.md).

**Relates to:** [Decision 0031](0031-arrival-times-computed-once.md) (when a violation is reported),
[Decision 0033](0033-value-check-for-timing-reports.md) (the value check),
[Decision 0017](0017-cosim-execution-model.md) (batches), and the [plan](../../plans/cosim-timing-reports.md).

## Context

In `sim`, the GPU kernel finds the failing flops that change and writes an event for each state word. The host then checks each
event against the values around it, which it reads from the state of the whole run.

`cosim` runs up to 1,024 edges in a batch and keeps only the latest state. So it lacks the values that the check needs. It can
already record the state before and after each edge of a batch, for the output VCD, on every backend.

## Decision

When a timing report is asked for, `cosim` records those states. After each batch, the host compares each edge's state before
and after, in the words that have a failing flop. A failing flop that changed is reported, by the same rule as in the
kernels: from X to X isn't a change. The value check and the report code are the ones that `sim` uses.

The simulation kernels get no timing data, as now. They have two optional inputs for it, which `sim` fills and `cosim` leaves
empty:

- **Masks:** two words for each state word, for the flops that fail setup and those that fail hold. The host works them out once.
- **An event buffer**, where the kernel writes the masked flops that changed.

Delays, arrival times and slacks never go to the GPU, in `sim` either. So the host only takes over one step from the
kernel: `(before XOR after) AND mask`, for each word and edge.

## Consequences

- One implementation covers Metal, CUDA, HIP and both CPU backends.
- No report is lost. The kernels' event buffer holds 1,024 events, and one batch can have more.
- A run with reports can't skip edges, and copies every state. Runs without reports don't change.
- The rule for a change exists in the kernels, in the CPU backend and here. CI compares them on the same design.

## Alternatives rejected

- **Let the kernels raise events, as in `sim`.** The value check would need the recorded states anyway. It would add an
  event buffer to each backend's cosim path, and a way to handle a full one.
  If copying every state turns out too slow, this is the way back: the kernel finds the violations, and only the words
  that the value check reads are copied.
- **Run the value check on the GPU.** Few cycles have reports, and the check walks irregular logic.
