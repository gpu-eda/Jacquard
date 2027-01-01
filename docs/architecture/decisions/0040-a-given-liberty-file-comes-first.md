# Decision 0040 — A given Liberty file comes before the built-in cell data

**Status:** Accepted

**Current architecture:** [Timing correctness](../timing-correctness.md).

**Relates to:** [Decision 0019](0019-cell-model-ir.md) D5 (timing in the cell descriptor), whose order this changes, and
[Decision 0038](0038-one-meaning-for-each-timing-option.md) (an option that can't do what it says is an error).

## Context

Jacquard has descriptors built in for several cell libraries, SKY130 among them, and picks one from the names of the design's cells. A descriptor has the
library's delays and checks. Decision 0019 puts it before `--liberty`, which then only counts for libraries without one.

So `--liberty slow.lib` on a SKY130 design gives the delays of the descriptor's default corner. On `inv_chain_pnr`, `dump-paths` printed the same with two
different Liberty files, with a path that doesn't exist, and with no `--liberty`. A warning now says so, but the option still has no effect, unless `--sdf`
needs it for the conversion.

## Decision

**If `--liberty` is given, its timing comes before the descriptor's.**

- **Only timing changes.** The descriptor still says what each cell does.
- **A cell that the file lacks** takes its timing from the descriptor, with a warning that counts and names such cells. RAMs and IO cells often
  come in files of their own.
- **The same order applies with a timing file.** Cells without delays in `--timing-ir` or `--sdf` take them from `--liberty`, then from the
  descriptor.
- **A file that can't be read is an error,** also when a descriptor exists.
- **`--corner` with only `--liberty` is an error,** as it is now for libraries without a descriptor. A Liberty file is for one corner. With a timing file,
  it picks that file's corner. Cells that come from the descriptor then use its corner of the same name, or its default.

## Consequences

- Runs that pass `--liberty` for such a library get other numbers. They asked for them, but the changelog has to say so.
- A run can take delays from two libraries, possibly at different corners. The warning is the only sign of that.
- The Liberty file is read at each run, which the descriptor avoids. Only runs that pass one pay for it.

## Options considered

- **Make it an error when a descriptor exists.** It's honest, but then a corner that the descriptor lacks needs a descriptor of its own.
- **Keep the order, with the warning.** The user still can't get what they asked for.
- **Use 0 ps for cells that the file lacks.** That hides real delay, where the descriptor has a better answer.
