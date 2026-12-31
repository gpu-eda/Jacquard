# Clocks from the design and its SDC

**Status:** Active. Approved on 2026-12-31, with [Decision 0037](../architecture/decisions/0037-clocks-from-the-design-and-sdc.md).

**Goal:** describe each clock once. `cosim` finds divided clocks in the netlist, takes periods from the SDC, and stops if its config
disagrees, unless the config names what it overrides.

It follows [timing reports in cosim](cosim-timing-reports.md), and needs its Phase 2 to be merged.

## What was checked first

With OpenSTA 3.1.0, on the C64 and a small SKY130 design:

- `get_property` gives a clock's period, source pins, and whether it is generated and propagated. The clock's `waveform` gives its rise and fall times.
- A generated clock's period is 0 until OpenSTA has updated its timing, so the converter has to read clocks after that.
- The SDC that LibreLane wrote for the C64 puts the clock on `clk_pad/Y`, not on the port. So comparing has to go through the netlist.

## Phase 1 — find divided clocks

1. `trace_clock_pin` stops at a flop's output and records it as a divided clock, whether or not the config lists it.
2. The config's `net`, `derived_from` and `divide_by` stay accepted. For a clock that a flop drives, they only give its name and period.
3. Log each clock with its divider and the source of its period.
4. Without a period, use 2 parent periods for slack.

This phase doesn't need the timing file to change.

**Exit:**

- The C64 and `tests/derived_clock_crossing` give the same output with and without divided clocks in their configs.
- Slacks for `tests/clock_edge_slack` are the same too, because both of its dividers divide by 2.
- A ÷4 made in one step, without a ratio in the config, gets less slack than with it, never more.
- A clock from a mux still stops with an error, which now says how to declare it.

**Measured (2026-12-31):**

- **C64,** 200,000 edges on the CPU backend at the slowest corner: the output VCD and all 1,162 reports are the same without the 32 MHz clock in the
  config.
- **`tests/derived_clock_crossing`** matches its Icarus reference without its three divided clocks in the config, on Metal and the CPU backend. CI
  checks this too.
- **`tests/clock_edge_slack`** gives the same slacks either way.
- **A two-flop ÷4** gets 2 parent periods without a ratio, and 4 with it. A clock from a gate stops with the new error.

**Where it departed from the plan:** `sim` finds divided clocks too, because the clock trace is shared. It used to refuse these designs. It
matches the Icarus reference, but its timing reports still use one period, so it warns.

## Phase 2 — record the SDC's clocks

1. Add the clocks to the timing file, as schema 0.4, and write them from `opensta-to-ir`.
2. Compare them with the config in `cosim`, by source pin, and stop on a difference.
3. Add `overrides_sdc` and `--override-sdc-period`. List overrides in the log and the timing report.
4. Take periods from the timing file where the config has none.
5. Leave out hold checks on a clock that isn't propagated.
6. For a file older than 0.4, warn that clocks can't be compared, and give the `--refresh` command.

**Exit:**

- The C64 runs with only its pad clock in the config, with no period, and gives the same report as now.
- A test for each difference in the decision shows that it stops the run. So do an override with an old SDC value, and one that isn't needed.
- The MCU SoC with an SDC that doesn't propagate its clock gives no false hold reports, and says why.

**Measured (2026-12-31):**

- **C64,** 200,000 edges at the slowest corner, with only its pad clock in the config and no period: the output VCD and all 1,162 reports are the same.
- **Each difference** in the decision has a unit test that it stops the run. So do an old override and one that isn't needed. On the C64, `--clock-period
  12500` stops the run, and `--override-sdc-period 15625` lets it go on and shows in the report.
- **MCU SoC,** with an SDC that doesn't propagate its clock: no hold reports, and the log says why. It had none before either, so this shows
  little. `tests/clock_edge_slack` has one hold failure when its clocks are propagated. When they aren't, no flop's hold is checked.
- **The check found a difference in our own files.** The MCU SoC's config runs at 40 ns, and the SDC of the OpenSTA comparison has 25 ns. CI
  doesn't combine them.

**Where it departed from the plan:**

- **There are no default periods** (Rob, 2026-12-31), in `cosim`, `sim`, `dump-paths` or `timing_analysis`.
- **`sim` takes its period from the SDC** if all of its clocks share one. It only warns about a difference.
- **A clock that neither the config nor the SDC has** doesn't stop the run, because there's nothing to compare. Paths on it aren't checked, as before.
- **Divided clocks are compared by their ratio to the SDC's parent clock.** Comparing periods refused correct designs whose period isn't a whole
  number of picoseconds, and clocks divided from an overridden one.
- **A timing file made without an SDC** has no clocks to compare, so it only warns, and hold isn't checked.

## Not included

- **`sim`.** It could use the same clocks, by matching them to the VCD's inputs. That's worth its own plan.
- **Other SDC constraints,** such as false paths, multicycle paths and clock groups. Reports ignore them today.
