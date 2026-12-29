# Decision 0033 — A timing report is checked against the cycle's values

**Status:** Proposed

**Current architecture:** [Timing correctness](../timing-correctness.md).

**Relates to:** [Decision 0031](0031-arrival-times-computed-once.md) (which reports a failing flop when
its value changes), [Decision 0032](0032-rise-and-fall-times.md) (which comes first),
[Decision 0008](0008-structured-timing-output.md) (the report format, which gains two counts) and the
[rise and fall plan](../../plans/rise-fall-timing.md).

## Context

A report means that a flop has a failing path and captured a new value. It doesn't mean that the
new value came down that path. With rise and fall kept apart, the MCU SoC's boot still gives 1,819
setup reports at 25 ns. The [false-reports spike](spikes/false-timing-reports.md) found that none of
those signals is late.

The spike recomputed arrivals for each reported cycle from the values before and after the launch edge.
A pin counts only if it can move in that cycle, and a gate input that holds its controlling value blocks
the path. CVC, an event-driven simulator with SDF delays, agreed on all 55,554 changes compared.

## Decision

- `sim` runs this check on the host for each reported flop and cycle, before it writes the report.
- A report is dropped only if the check shows that the signal can't have been late. The check allows
  for glitches.
- The report stays wherever the check doesn't apply: a path longer than two periods, an asynchronous set
  or reset in the cone that is active or changes, a flop on the falling edge, or an X in the values.
- `--timing-report` counts what was dropped, in `setup_ruled_out` and `hold_ruled_out`. The existing
  counts and lists no longer include dropped reports. No field goes away, so this is a minor version of the
  format.
- There's no option to turn it off. The counts show what it dropped, and the log still says how many
  flops fail statically.

## Consequences

- A report means that a late signal is possible in that cycle, not only that a slow path exists.
- Time grows with the number of distinct cycles that have a report. The prototype took about 0.5 ms for
  each on the SoC, so a run with a report in all 125,000 cycles would take about a minute more.
- Late glitches that settle back to the old value are still not reported. The spike found none that were
  possible at 25 ns and 27,435 at 15 ns. Finding them means running the check on cycles without a report,
  which needs its own decision.
- `cosim` has no violation reports to check yet
  ([#247](https://github.com/gpu-eda/Jacquard/issues/247)).

## Alternatives rejected

- **Only ask whether a launching flop changed.** It's cheaper, but leaves 506 false reports of the
  1,819.
- **Ignore glitches.** It gives fewer reports, but CVC saw changes up to 9.7 ns later than it predicts.
- **Track a time per signal in the engine.** Every cycle would pay for it, and only reported cycles need
  it.
- **Keep every report and mark the ones ruled out.** Scripts that count violations would still count
  false ones.
