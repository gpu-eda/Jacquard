# Decision 0027 — Clocks made inside the design come from design state

**Status:** Accepted

**Current architecture:** [Cosim runtime](../cosim-runtime.md) and
[Simulation engine](../simulation-engine.md).

**Relates to:** [Decision 0017](0017-cosim-execution-model.md) (the edge scheduler, which
keeps external clocks), [Decision 0012](0012-cdc-jitter-injection.md) (per-domain
jitter), the [multi-clock plan](../../plans/multi-clock-and-stimulus-architecture.md),
and Phase 7 of the
[small-design cosim throughput plan](../../plans/small-design-cosim-throughput.md).

## Context

Cosim cuts an on-die clock divider out of the clock path and drives the divided clock
from the scheduler, as a domain with its own period
([#185](https://github.com/gpu-eda/Jacquard/issues/185)). The scheduler knows the ratio
but not the divider's phase, which depends on when the divider leaves reset.

A [spike](spikes/divided-clock-edges.md) showed the effect. The divided clock rises half
a parent cycle late, and for some reset lengths it rises when the real divider falls. A
configured phase offset corrects only one reset length, and an offset of a divided
half-period or more stops the clock from rising at all.

The late edge also costs speed. On the C64 it puts work on a `clk_pad` edge that would
otherwise change no flop, so one evaluation in four can be dropped instead of two.

## Decision

**External clocks belong to the scheduler. A clock made inside the design is a function
of the design's state.**

For a divided clock whose net is driven by a flop, the edges come from that flop. The AIG
already gives each flop an enable `en`, which covers its clock edge and its asynchronous
set and reset, and a next value `d`. With `q` the current output:

- the divided clock **rises** when `en AND d AND NOT q`;
- the divided clock **falls** when `en AND NOT d AND q`.

These replace the two scheduler flags of the divided domain. A flop on either edge uses
the matching one, so designs that act on the falling edge keep working. Because `en` and
`d` include reset, a reset that clears a high divider produces the falling edge that it
does on the chip.

A crossing between the two clocks samples the value from before the shared edge. That is
what a chip does when it meets hold timing, which is the behaviour a placed netlist's
sign-off assumes. It differs from a zero-delay RTL simulation, which samples the new
value.

A divided clock whose net is not driven by a flop, such as a ÷3 that combines two flops
through a gate, stays on the scheduler. Cosim warns that its phase may be wrong.

The scheduler also stops losing edges that fall before a domain's phase offset. That bug
affects external clocks too.

## Consequences

- **Results change for every design with a divided clock**, wherever signals cross
  between it and its parent. The `tests/derived_clock` golden changes.
- **The parent's falling edge is dropped only when nothing uses it.** A flop on the
  divided clock's falling edge runs on a parent rising edge, for a divider built from a
  rising-edge flop. A design with flops on the parent's own falling edge keeps every
  evaluation. That is checked per design.
- **One domain, two rates.** The C64's `clk32` becomes `clk_pad` with an enable. Whether
  its 6,057 flops can change on a given edge is known on the GPU, from the divider's
  state, instead of from the schedule. The same test serves ordinary clock enables.
- **Configuration gets simpler.** The divide ratio of a flop-driven clock no longer sets
  its edges. `net`, `derived_from` and `divide_by` stay accepted. A `phase_offset_ps` or
  `jitter_ps` on such a clock is an error, because it can't be honoured.
- **Jitter follows the parent.** A divided clock has no domain of its own to jitter,
  which matches a clock made from its parent on the same die.
- **An unreset divider under `--xprop`** starts unknown, and so would its clock. Cosim
  stops if a divider is still unknown when reset ends, unless `reg_init` gives it a
  value. A run with no reset cycles only gets a warning, at its end, because something
  else in the design may reset the divider.
- **The divided clock stops while its divider is held in reset**, as on the chip. A
  domain that relied on clock edges during reset starts later than it did.
- **More logic on enables.** Each divided clock adds a few gates, and its flops' enables
  gain the divider's depth.

## Test

`tests/derived_clock_crossing` runs on every backend: crossings in both directions, flops
on both divided edges, a divider on the parent's falling edge, a ÷4 made from the ÷2, two
reset lengths, and a reset while the divider is high. The expected values come from
Icarus with a delay on the data flops, not from Jacquard.

## Alternatives rejected

- **A better default phase.** Aligning the divided clock to its parent's rising edge fixes
  the half cycle. It still picks the wrong edge for half of all reset lengths.
- **Reading the divider from the CPU to correct the schedule.** It costs a round trip per
  edge or a wrong first batch, and a mid-run reset would need it again.
- **The min-heap scheduler (MC.2).** It removes the lost-edge bug, but it would still
  guess the phase.
- **Matching zero-delay RTL simulation.** The order in which a divider and its flops
  update there is an artefact of the event queue. Cosim runs synthesised and placed
  netlists, where hold timing decides it.
