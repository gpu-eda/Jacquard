# Decision 0035 — Cosim finds timing violations on the host

**Status:** Accepted

**Current architecture:** [Timing correctness](../timing-correctness.md), [Cosim runtime](../cosim-runtime.md).

**Relates to:** [Decision 0031](0031-arrival-times-computed-once.md) (when a violation is reported),
[Decision 0033](0033-value-check-for-timing-reports.md) (the value check),
[Decision 0017](0017-cosim-execution-model.md) (batches), and the [plan](../../plans/cosim-timing-reports.md).

## Context

A violation report takes two steps:

| Step | Needs | `sim` | `cosim` today |
|---|---|---|---|
| 1. Find a failing flop that changed | The state before and after the edge | The GPU kernel does it, and writes an event | Not done |
| 2. Check that the late signal was possible | Flop values over the last few edges | The host reads them from the run's history | Impossible: there is no history |

`sim` replays a VCD and keeps the state of every edge. `cosim`'s inputs respond to the design, and it keeps
[only two copies of the state](../cosim-runtime.md#state-two-copies-not-a-history). Step 2 is therefore the obstacle:
`cosim` has to keep some history, however step 1 is done.

It can already record the state before and after each edge of a batch, for the output VCD, on every backend. Once the host has
those, step 1 is a comparison that it can do itself.

In `sim` the kernel does step 1 for historical reasons. It used to work out arrival times, so it had to report. Since
Decision 0031 the host does that.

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
- `sim` could work the same way, which would take timing out of the kernels. That is
  [#312](https://github.com/gpu-eda/Jacquard/issues/312), for after this shows the cost.
- The rule for a change exists in the kernels, in the CPU backend and here. CI compares them on the same design.

## Alternatives rejected

- **Let the kernels raise events, as in `sim`.** The value check would need the recorded states anyway. It would add an
  event buffer to each backend's cosim path, and a way to handle a full one.
  If copying every state turns out too slow, this is the way back: the kernel finds the violations, and only the words
  that the value check reads are copied.
- **Run the value check on the GPU.** Few cycles have reports, and the check walks irregular logic.
