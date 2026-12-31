# Decision 0038 — One meaning for each timing option

**Status:** Accepted

**Current architecture:** [Timing correctness](../timing-correctness.md).

**Relates to:** [Decision 0006](0006-sdf-preprocessing-model.md) (SDF goes through `opensta-to-ir`), [Decision 0031](0031-arrival-times-computed-once.md)
(path timing), [Decision 0037](0037-clocks-from-the-design-and-sdc.md) (clocks from the SDC), and the [plan](../../plans/timing-options.md).

## Context

The timing options grew one feature at a time. The same thing has several names, some options do nothing, and the commands differ:

- **Two clock periods in `sim`.** `--clock-period` is for timing checks. `--timing-clock-period` is for the summary that `--enable-timing` prints.
- **Two calculations.** Reports use `PathTiming`, which reads the timing file. `--enable-timing`, `dump-paths` and the separate `timing_analysis` binary use
  an older one, which only knows library delays. On `tests/timing_test/inv_chain_pnr`, `dump-paths --timing-ir` gives an arrival of 0 ps, the same as
  without the file. A timing report gives 1,562 ps.
- **Options that do nothing.** `--sdf-corner` is accepted by `sim`, `dump-paths` and `timing_analysis`, and never read. Neither is `timing_analysis --sdf`.
- **Two corners.** `--corner` picks one from the cell library's descriptor, and `--timing-corner` from the timing file. If the file has several and none is
  named, the first is used without a warning.
- **`cosim` differs from `sim`.** It has no `--sdf`, `--liberty` or corner option, and its output VCD has arrival times whenever there's a timing file.
  `sim` adds them only with `--timed`.

Some of these give a plausible wrong answer. Someone who passes `--sdf-corner min` gets a report, and nothing says that the option had no effect.

## Decision

**Each timing option has one name, and means the same in every command that has it. An option that can't do what it says is an error.**

| Option | Meaning |
|---|---|
| `--timing-ir <file>` | Delays from a converted timing file |
| `--sdf <file>` with `--liberty` and `--sdc` | The same, converted when the run starts |
| `--liberty <file>` alone | Library delays only |
| `--corner <name>` | The process corner, wherever the delays come from. Needed if the timing file has several |
| `--clock-period <ps>` and `--override-sdc-period <ps>` | As in Decision 0037, now in `sim` too |
| `--timed` | Put arrival times in the output VCD |
| `--timing-report`, `--timing-summary`, `--timing-report-max-violations` | As now |

`sim` and `cosim` have all of them. `dump-paths` has those that apply without a simulation: the sources of delays, the corner and the clock period.

**One calculation.** Everything uses `PathTiming`. `dump-paths` lists the worst paths from it, and replaces `--enable-timing` and the `timing_analysis`
binary.

**Removed options fail for one release.** They stop with an error that names the replacement, so that a script can't quietly change meaning. After
that release they're gone.

## Consequences

- `--timing-clock-period`, `--enable-timing`, `--timing-report-violations`, `--timing-corner`, `--sdf-corner`, `--sdf-debug` and the `timing_analysis` binary go
  away. That breaks scripts, but the error says what to change.
- `cosim` users who want arrival times in the VCD have to add `--timed`.
- `sim` stops if `--clock-period` disagrees with the SDC, where Decision 0037's implementation only warns.
- The delay calculation inside `aig.rs` can be deleted.
- The min, typical and max values of an SDF file still all go into the timing file. Setup uses the latest arrivals and hold the earliest, so there's nothing to choose.

## Options considered

- **Keep the old names as aliases.** That suits `--timing-corner`, but not `--enable-timing` or `--sdf-corner`, which have no equivalent. One rule for all is
  simpler.
- **Make `--sdf-corner` work.** It would pick one of the three values for both setup and hold, which hides violations of the other kind.
- **Keep `--enable-timing`, on the new calculation.** It prints a static result after a simulation that doesn't affect it. `dump-paths` gives it
  without the wait.
