# Decision 0036 — Slack is worked out for each pair of clocks

**Status:** Proposed

**Current architecture:** [Timing correctness](../timing-correctness.md).

**Relates to:** [Decision 0031](0031-arrival-times-computed-once.md) and [Decision 0032](0032-rise-and-fall-times.md) (static
slack), [Decision 0033](0033-value-check-for-timing-reports.md) (the value check), and the
[plan](../../plans/cosim-timing-reports.md).

## Context

`PathTiming` checks every path against one clock period. The C64 has a 64 MHz pad clock and a 32 MHz clock derived from it.
With 15.6 ns for everything, paths within the 32 MHz logic look late when they have 31.25 ns. With 31.25 ns, a real
failure on the 64 MHz side is missed.

`cosim` knows every clock's period and phase, because its schedule is built from them.

## Decision

- **Arrivals are kept for each launching clock.** A pin has one arrival for each clock that reaches it. A flop's clock is found from
  the clock edge that makes it capture, as the value check does today.
- **Setup allows the shortest time** from an edge of the launching clock to the next edge of the capturing clock, anywhere in the
  schedule. That is what OpenSTA does. Hold uses the edge that both share, if they share one.
- **Rising and falling edges are different clocks here.** So a half-cycle path gets half a period.
- **Only related clocks are checked.** Clocks are related if they are the same or one is derived from the other, directly or
  through a common parent. Paths between separate input clocks, such as JTAG and system clocks, aren't checked. The log says how many flops
  have such a path.

A design with one clock and one edge gets the same slacks as today.

## Consequences

- A flop's reported slack is the worst over its launching clocks.
- The static pass takes time and memory in proportion to the number of clocks. Designs have few.
- A wrong crossing between separate clocks isn't reported. Finding those is a different check from slack.
- `sim` keeps one period, because its VCD declares none.

## Alternatives rejected

- **Each flop's own period, whatever launches it.** It's simpler, but a path from the 64 MHz clock to the 32 MHz one would get
  31.25 ns when it may have only 15.6.
- **The shortest distance between any two edges, for every path.** It's safe, but gives the false reports described above.
- **Treat all clocks in the schedule as related.** The schedule fixes a phase between JTAG and system clocks that
  hardware doesn't have, so the slack would mean nothing.
