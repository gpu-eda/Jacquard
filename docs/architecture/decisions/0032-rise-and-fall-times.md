# Decision 0032 — Path timing keeps rise and fall apart, with each arc's sense

**Status:** Accepted

**Current architecture:** [Timing correctness](../timing-correctness.md).

**Relates to:** [#256](https://github.com/gpu-eda/Jacquard/issues/256),
[Decision 0002](0002-timing-ir.md) (the timing IR, which gains fields),
[Decision 0007](0007-timing-model-fidelity-roadmap.md) (this is the rest of Pillar C Tier 1),
[Decision 0031](0031-arrival-times-computed-once.md) (the walk this refines) and the
[rise and fall plan](../../plans/rise-fall-timing.md).

## Context

The host walk keeps one arrival range per pin and adds the slower of each gate's two delays. A signal
changes direction at every inverting gate, so it can't take the slower delay at each one, and long paths
come out too slow. On the SKY130 MCU
SoC at 25 ns, Jacquard fails 1,278 flops and OpenSTA fails 76.

The [false-reports spike](spikes/false-timing-reports.md) tried two fixes. Two delays per arc alone
left 1,275 failing flops. Adding each arc's sense, which says whether a rising input makes the output
rise or fall, left exactly OpenSTA's 76, within 4 ps of its slack.

The timing IR has both delays but no sense. OpenSTA gives the input and output edge of every arc. For
all 508 kinds of arc in the SoC, those edges agree with the Liberty file's `timing_sense`.

## Decision

- The walk keeps an earliest and a latest time for a rising and for a falling edge at each pin.
- Each arc has a sense: positive, negative or either. A missing sense counts as "either", which can
  only make a check stricter.
- `TimingArc` in the timing IR gains a `sense` field. Its default is `Unknown`. `opensta-to-ir` fills it
  from the edges of OpenSTA's arcs.
- `InterconnectDelay` gains `rise_delay` and `fall_delay`, written only where the two differ. `delay`
  still covers both edges, so older readers stay correct.
- Setup and hold times are matched to the data edge they belong to. The IR already separates them:
  `SetupHoldCheck.edge` is the data edge in what `opensta-to-ir` writes. The schema comment will say so.
- This is a minor version of the IR. Old files still load, and give today's results or slightly less
  pessimistic ones.
- The IR also records how it was made: the top module, each input file with its role and corner, and a
  SHA-256 hash of each input. `opensta-to-ir --refresh <file>` rebuilds a file from that record. It stops if
  an input is missing or has changed.
- `sim` and `cosim` warn about an IR without senses, and name the command that fixes it. They don't
  refresh the file themselves.
- Library timing without an IR gets the sense from Liberty's `timing_sense`, through the cell-model IR
  as well.
- The kernels, their masks and the report format don't change.

## Consequences

- Most false setup reports go. On the SoC's boot, 27,989 become 1,819.
- Users have to regenerate their IR files to gain anything. Files made before this version have no record
  of how they were made, so they need one conversion by hand. `sim --sdf` converts on every load and needs
  nothing.
- `--timed` outputs change earlier on designs with long paths, because they use the same arrivals.
- An arc whose sense depends on another input, such as an XOR's, still counts as "either".
- Memory for arrivals doubles. It's per netlist pin and on the host.

## Alternatives rejected

- **Work out the sense from the cell's logic function.** It needs no schema change. But it would need a
  function for every cell, and could disagree with the arcs that the delays came from.
- **Read `timing_sense` from Liberty next to the IR.** Users would have to pass a second file that
  matches the first.
- **Refresh an old IR file during `sim` or `cosim`.** A run would then need OpenSTA installed, and its timing
  results could change without anyone asking.
- **Store a delay for each pair of input and output edges.** It would separate the two cases of an
  XOR. The 4 ps left on the SoC doesn't justify doubling the delays in the file.
