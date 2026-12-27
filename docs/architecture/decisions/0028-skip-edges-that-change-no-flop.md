# Decision 0028 — Cosim skips edges that change no flop

**Status:** Accepted

**Current architecture:** [Cosim runtime](../cosim-runtime.md).

**Relates to:** [Decision 0017](0017-cosim-execution-model.md) (adds to its scheduler and
batch dispatch), [Decision 0027](0027-internal-clocks-from-design-state.md) (moved
divided clocks off their parent's idle edge),
[Decision 0026](0026-metal-cosim-dependent-dispatches.md) (fewer dispatches), and Phase 7
of the [small-design cosim throughput plan](../../plans/small-design-cosim-throughput.md).

## Implementation status

Accepted 2026-12-27 and built on every backend. `src/sim/cosim/edge_skip.rs` decides
which edges to skip, and `csrc/peripherals/output_cone.h` evaluates the logic behind the
peripheral pins. `--no-edge-skipping` turns it off.

Building it showed that some more runs must keep every edge:

- **A peripheral model drives a clock**, as JTAG does. Its edges aren't in the schedule.
- **A memory pin depends on another memory pin within one edge**, with no flop between.
- **A memory's data can set or reset a flop directly.** The reset could come and go within
  a skipped edge.
- **Under `--xprop`, an asynchronous set or reset can be unknown.** A full idle edge would
  make the flop unknown, and a skipped one wouldn't. Only resets driven entirely by the
  schedule count as known. The C64 has flops that other flops reset, so it skips nothing
  under `--xprop`.
- **A memory pin shares its state bit with another output**, so it can't be written alone.

Two details also differ. The second-to-last edge of a batch is evaluated in full as well,
because the last one copies its outputs into the input slot that a checkpoint saves. And a
full run can report a setup or hold violation on an idle edge, for a flop in asynchronous
reset or one that shares a state word with an output. A run that skips the edge doesn't.

## Context

Cosim evaluates the whole design on every scheduler edge. In a design whose flops all use
the rising edge, half of those evaluations change no flop.

They can't simply be left out. A rising-edge evaluation computes outputs from the flop
values before the edge, so the falling-edge one is what shows the peripheral models the
new pin values. Dropping it makes a memory answer an edge late.

Those pins depend on little logic. On the C64 the flash and PSRAM pins need 57 AND gates
out of 26,423. A Metal prototype evaluates them in the same dispatch as the memory model,
between the model's step for the rising edge and its step for the falling one. Over 60,000
edges its flops, outputs, SRAM and memory state matched a full run at all 938 points
compared. Leaving the edges out without those gates failed at 823. On an M2 it takes the
C64 from 99.1 to 58.5 µs per edge.

## Decision

**When an edge can't change any flop, cosim evaluates only the logic that the GPU
peripheral models read, in the preceding edge's peripheral dispatch.**

Cosim decides this itself at startup, for each edge in the schedule. An edge is skippable
when all of these hold:

- no flop, SRAM port, assertion or display is triggered by a clock edge on that tick, and
  none is untriggered and so active on every tick;
- no clock feeds logic, since that logic would see the clock's level change;
- no divided clock's divider has an asynchronous set or reset that a flop can drive. Such
  a reset acts between clock edges, and makes an edge of the divided clock when it does.

An ordinary flop with such a reset is safe. The reset is still applied on the next
evaluated edge, and logic reading the flop already sees the reset value.

The C64 meets all three conditions. Its divider is reset directly from the `rst_n` pin.

The first and last edges of a batch are always evaluated in full. The CPU drives inputs
and reads outputs at batch boundaries, so it never sees a skipped edge. A design held at
one edge per batch by an active model therefore skips nothing.

A run keeps every edge when something reads outputs on every edge that the extra logic
doesn't cover:

- an output or stimulus VCD, or a signal-stream tap;
- a UART, Wishbone trace or bus trace, until its pins join the evaluated logic.

`--xprop` and timing checks don't turn skipping off. The extra logic carries X-masks as
well as values, and setup and hold checks happen where flops are written, which a skipped
edge doesn't do.

Edge numbers and time don't change. A skipped edge still counts towards
`--max-clock-edges`, checkpoints and timestamps. Cosim logs how many edges it skips, or
why it skips none, and an option turns skipping off for debugging.

## Consequences

- **At most half the evaluations go**, so the gain is bounded by 2×.
- **The C64's video tap keeps every edge**, because it reads the snapshot ring. The Phase
  6 raster sink replaces it with a GPU model, whose pins can join the evaluated logic.
- **A second evaluator exists.** The small one must agree with the partition executor on
  values and X-masks. It is one shared source for every backend, as in
  [Decision 0023](0023-single-source-peripherals.md).
- **The extra logic has a size limit.** A design whose peripheral pins need more than the
  limit keeps every edge.
- **`--check-with-cpu`** compares only evaluated edges.

## Test

Every cosim fixture runs with skipping on and off, and must end in the same flops, SRAM
and peripheral state. `tests/derived_clock_crossing` must skip nothing, because it breaks
two of the rules. A case that leaves out the extra logic must fail, which shows that the
comparison works.

## Alternatives rejected

- **A separate small dispatch for each skipped edge.** It keeps a dispatch, and its
  dependency, that the merged form doesn't need.
- **Computing outputs from the new flop values on every edge.** It would need no second
  evaluation, but it doubles the logic between a flop and the pins on every edge, and
  changes what every VCD shows.
- **An option the user turns on.** The conditions depend on the netlist, and a wrong
  choice gives wrong results without an error.
