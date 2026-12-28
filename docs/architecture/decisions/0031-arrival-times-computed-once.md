# Decision 0031 — Arrival times are computed once, on the host

**Status:** Proposed

**Current architecture:** [Timing correctness](../timing-correctness.md).

**Relates to:** [#281](https://github.com/gpu-eda/Jacquard/issues/281) (the bug this fixes),
[Decision 0008](0008-structured-timing-output.md) (the report format, unchanged),
[Decision 0029](0029-specialised-kernels-for-timing-and-x.md) (its `TIMING` switch would no longer be
needed) and [Decision 0030](0030-compiled-cpu-backend.md) (the CPU backend needs the same values).

## Context

The GPU kernel tracks one arrival time per 32 signals and resets it at every boomerang stage. A 30.3 ns
path against a 25 ns clock is reported as clean.

Carrying an arrival per signal through the kernel's bit shuffles would cost far more than the logic
itself. It would also gain nothing, because the model's arrivals don't depend on simulated values.
They come only from gate delays and the shape of the netlist.

The docs call this "vector-driven timing". What the stimulus decides today is only whether a word's
flops capture on a given cycle.

## Decision

- The host computes the earliest and latest arrival at every flop's data input, once, when timing is
  loaded. Launch includes clock-to-Q and SRAM read delay.
- Setup is checked per flop with the latest arrival, and hold with the earliest. The words that can
  violate are therefore known before the run starts.
- The kernel stops tracking arrivals. It gets two bit masks per state word: flops that fail setup and
  flops that fail hold.
- It reports a violation when such a flop captures **and its value changes**. A flop that captures the
  value it already holds can't show the failure.
- `--timed` output takes its arrival times from the same table.
- `sim` gets a clock-period option that reaches the checks, in place of the fixed 25 ns.
- The docs say plainly that path delays are static and only captures depend on the stimulus.

## Consequences

- Violations that were missed are reported. Designs that looked clean may not be.
- Reports name the flop that fails, not a 32-flop word.
- The change test can hide a late signal that glitches and settles back. Jacquard doesn't model
  glitches, and the documentation has to say so.
- Every GPU run gets faster, because arrival tracking runs even with timing off.
- Delays that depend on simulated activity, as `timing-model-extensions.md` explores, would need a
  different engine. The compiled CPU backend can hold a value per signal, so it's the place to try.

## Alternatives rejected

- **Keep arrivals across stages, one per 32 signals.** The shuffle mixes signals from many words, so the
  maximum would soon spread to nearly everything.
- **Report every capture by a failing flop.** It's simpler, but a failing flop with constant data would
  fill the report.
- **Leave timing to OpenSTA.** It finds every failing path, but not which workloads and cycles exercise
  one.
