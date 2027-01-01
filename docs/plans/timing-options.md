# One set of timing options

**Status:** Active — Phases 1 to 3 done, Phase 4 next. Approved with [Decision 0038](../architecture/decisions/0038-one-meaning-for-each-timing-option.md).

**Goal:** the same timing options in `sim`, `cosim` and `dump-paths`, each doing what it says, and a reference page that can't go out of date.

It follows Phase 2 of [clocks from the design and its SDC](clocks-from-sdc.md), which removes the default clock periods.

## What was checked first

By running the binary, or by reading the code where it says so:

- `dump-paths` prints the same for `tests/timing_test/inv_chain_pnr` with and without `--timing-ir`: an arrival of 0 ps. The timing report has 1,562 ps.
- `--sdf-corner` is stored and never read, in all three programs that accept it. `timing_analysis --sdf` isn't read either (from the code).
- With several corners in the timing file and no `--timing-corner`, `resolve_corner_index` returns the first (from the code).
- `sim --sdf` converts without an SDC, so it has no clock arrivals (from the code). `cosim` would then leave out hold checks.
- Seven options aren't in the docs: `--json-path`, `--output-vcd-scope`, `--dump-dff`, `--dump-dff-cycles`, `--flash-verbose`, `--gpu-profile` and `--limit`.

## Phase 1 — `dump-paths` tells the truth

1. Work out paths from `PathTiming`, with every source of delays. For the worst flops, print setup and hold slack, and each cell and wire on the path with its delay.
2. Add `--json`, which `timing_analysis` has as `--format json`.
3. Remove `--enable-timing` with its two options, the `timing_analysis` binary, and the calculation in `aig.rs` that only they used. The release
   workflow, the Homebrew formula and `docs/installation.md` name the binary.

**Done,** with two additions. `dump-paths` no longer partitions the design, which took 42 s of its 43 s on the MCU SoC, so its `--level-split` had
no effect and is removed too. The errors for removed options, planned for Phase 2, came with the first options to go.

**Exit:**

- `dump-paths` agrees with the timing report on `inv_chain_pnr`.
- Its worst flops and slacks on the MCU SoC match OpenSTA's within 1 ps, as `scripts/ci/opensta_slack_check.sh` already checks for `flop_slack`.
- Nothing still uses the old calculation.

## Phase 2 — one name each

1. Merge `--timing-corner` into `--corner`. Cells that the timing file lacks use the library's corner of the same name, or its default with a warning.
   A timing file with several corners needs `--corner`, and the error lists them.
2. Remove `--sdf-corner`, and `--sdf-debug`, whose output becomes a debug message.
3. `cosim` writes arrival times only with `--timed`.
4. `sim` stops if `--clock-period` matches none of the SDC's clocks, unless `--override-sdc-period` names one.
5. Define the shared options once, as a `clap` group that each command includes.
6. Removed options stop with an error that names the replacement, for one release.

**Done,** with these additions:

- `dump-paths` stops on a clock mismatch too. An override in `sim` is listed in the log and the timing report, as in `cosim`.
- `cosim` takes `--liberty`, and `--timed` alone, and checks their library delays against its own clocks.
- A timing file that doesn't load stops the run. Before, it went on without timing.
- Options that can't have an effect are errors: `--corner` without delays or for a library without named corners, `--override-sdc-period` without an SDC,
  and `cosim --timed` without `--output-vcd`.
- The debug message about cells without delays is printed five times at most, because a layout has many fill cells.

**Exit:** a test for each removed option's error, and one that `sim` and `cosim` accept the same timing options. The C64's timing report is unchanged.

## Phase 3 — `--sdf` in `cosim`

1. Accept `--sdf` with `--liberty` and `--sdc` in `cosim`, through the converter that `sim --sdf` uses. Convert before the clocks are compared.
2. Add `--sdc` to `sim` and `dump-paths` too. Without it, warn that there are no clock arrivals.

**Done.** `--sdf` takes one Liberty file, so a design that needs several still has to be converted with `opensta-to-ir` first. The exit check is in
`scripts/ci/opensta_slack_check.sh`.

This closes the [follow-up on `cosim --sdf`](ws3-cosim-sdf-followup.md). Caching the converted file stays in
[#257](https://github.com/gpu-eda/Jacquard/issues/257).

**Exit:** the MCU SoC gives the same report from `--sdf` as from a file converted beforehand.

## Phase 4 — a generated reference page

1. Give the options headings, such as "Timing", "Output" and "Peripherals", which `--help` shows too.
2. Add a hidden command that prints all commands and options as Markdown, from what `clap` already knows. It needs no new dependency.
3. Commit the result as `docs/cli-reference.md`. Replace the hand-written table in `docs/timing-violations.md` with a link.
4. CI compares the page with the binary's output, in a job that builds the binary already. It fails with the command that updates the page.

**Exit:** changing an option's help without updating the page fails CI.

This phase doesn't depend on the others. Doing it last avoids documenting options that are about to go.

## Not included

- **Options that aren't about timing,** beyond their headings and the reference page.
- **`--timing-report`'s format,** which has its own [contract](../architecture/decisions/0008-structured-timing-output.md).
