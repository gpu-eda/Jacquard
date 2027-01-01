# Timing reports in cosim

**Status:** Active. Approved on 2026-12-31, with [Decision 0035](../architecture/decisions/0035-cosim-violations-on-the-host.md) and
[Decision 0036](../architecture/decisions/0036-slack-per-clock-pair.md).

**Goal:** `cosim --timing-report` and `--timing-summary` on every backend, with the same meaning as in `sim`. This closes
[#247](https://github.com/gpu-eda/Jacquard/issues/247).

A design like the C64 only does real work in `cosim`, where its memories and keyboard react to it. So today its timing can
be checked statically, but not in the cycles that a program really uses.

The other half of #247, arrival times in the output VCD, already works on the compiled CPU backend, and CI compares it with
the GPU backends.

## Phase 1 — reports for one clock

1. **Options.** Add `--timing-report`, `--timing-summary` and `--timing-report-max-violations` to `cosim`. They need
   `--timing-ir`, and stop with an error without it. `--timing-ir` alone still only sets arrival times in the VCD, so
   runs that use it today stay as fast.
2. **Find the violations on the host** (Decision 0035), after each batch, in code that every backend shares.
3. **Keep the history that the value check needs.** Its window goes back two rising edges of the flop's clock. Keep only the words
   that reports read, from the oldest edge that any clock still needs, and at most 65,536 edges. When a clock has been
   stopped for longer than that, keep the report instead of ruling it out.
4. **CPU backend.** Add the watched flops to its snapshots. `Model::write_watched` already copies them for `sim`.
5. **Refuse what Phase 2 adds.** If flops that have timing are on clocks with different periods, stop with an error that says so.

**Exit:**

- `multi_mem` gives the same report on every backend, and CI checks it.
- A run divided into batches of 1 gives the same report as one with batches of 1,024.
- The MCU SoC on SKY130 gives no reports at 25 ns, as the
  [false-reports spike](../architecture/decisions/spikes/false-timing-reports.md) found offline. At 15 ns it gives some.
- The cost on the SoC is recorded here, for Metal and the CPU backend.

**Measured (2026-12-31),** with the SoC booting for 250,000 edges:

| | Reports | Ruled out |
|---|---|---|
| 25 ns | 0 | 1,819 |
| 15 ns | 1,522 | 615,585 |

- `sim` gave the same reports from a recording of this boot, and six fewer ruled out at 15 ns
  ([Phase 2 there](rise-fall-timing.md)).
- **Batches:** `multi_mem` gives byte-identical reports with batches of 1 and 1,024, on Metal and the CPU backend.
- **Against `sim`:** on `multi_mem`, `sim` keeps five setup reports that `cosim` rules out. Reset ends at a falling edge, which `sim`
  has no copy of, so it has to assume that reset moved later. With reset ending a cycle earlier, `sim` rules them out as well.
- **Cost at 25 ns, on an idle M2:** the CPU backend goes from 0.9 to 1.0 µs per edge, and Metal from 56.3 to 56.7 µs, which is
  close to the noise. Checking a report against the values costs far more: at 15 ns the boot takes 241 µs per edge on an
  M4 Pro, with 2.5 failing flops checked per edge.

**Where Phase 1 departed from the plan:**

- It refuses clocks with different periods even if no flop with timing uses one of them. It also refuses different
  phases, because the time from one clock to the other isn't a whole period then.
- The history has a second limit, 256 MB.
- `--clock-period` used to change the UART's baud and the slacks, but not the speed of the clock itself. Now it does for a config with
  one clock. With a `clocks` list, one of the clocks has to have that period.
- The clock, the reset, the UARTs and the slacks now take the main clock's period from one rule,
  `TestbenchConfig::system_clock_period_ps`. Each had its own. A config with no period ran its clock at 40 ns, but its reset lasted no time.

## Phase 2 — several clocks

1. **Slack for each pair of clocks** (Decision 0036), in `src/path_timing.rs`, with the distances from the cosim schedule.
2. **The value check** follows the launching clock's edges as well as the capturing clock's.
3. **`sim`** keeps its single period, because its clocks come from a VCD and have no declared periods.

**Exit:**

- `derived_clock_crossing` with made-up delays gives the slacks that a hand calculation gives, for each pair of clocks.
- On the C64, with its 64 MHz pad clock and the 32 MHz clock derived from it, failing flops match OpenSTA's for the same corner and SDC.
- The C64 boots on the CPU backend with reports on. The cost is recorded here and in the
  [CPU backend plan](compiled-cpu-backend.md), whose Phase 3 is waiting for it.

**Measured (2026-12-31),** on the C64's layout of 2026-12-30:

- **Against OpenSTA 3.1.0** at the slowest corner (`max_ss_125C_4v50`), the same 283 flops fail setup in both, of 6,223. None fails hold.
  With one period for every path, 5,708 failed. Slack is never higher than OpenSTA's, and at most 164 ps lower.
- **Boot:** at the typical corner (`nom_tt_025C_5v00`), 282,000,000 edges, as far as READY, give no reports. All 111 video frames are the
  same as without reports.
- **Cost on the CPU backend:** 2.1 µs per edge against 2.0, over the whole boot, on a very busy M4 Pro. A run of 2,000,000 edges on a quieter one
  took 0.9 against 0.8. At the slowest corner it's 15 to 22 µs, because about 140 reports per 1,000 edges are checked against the values.
- **Paths between clock edges:** a small design with both edges of a clock, and of clocks divided from each edge, is within 1 ps of OpenSTA on all
  11 flops. It first showed errors of 5,000 ps, half its period, because the timing file counted when a clock falls as part of its tree's delay.
  Timing files from version 0.3.1 leave that out. CI checks this design.
- The MCU SoC's reports, with its one clock, are byte-identical to those of Phase 1.

**Where Phase 2 departed from the plan:**

- The distances come from how the clocks are divided, not from the schedule. The schedule also fixes a phase between clocks that have none in
  hardware.
- The hand-calculated slacks are for a small design in a unit test. For `derived_clock_crossing`, a test checks the time that each pair of
  clocks gets.
- A clock that no flop divides, which the scheduler drives, is only related to itself. Its phase may not be the design's
  ([Decision 0027](../architecture/decisions/0027-internal-clocks-from-design-state.md)).
- A path from a RAM that the AIG doesn't model is checked as if it was on the capturing flop's clock.

## Not included

- **Paths from input ports.** Neither `sim` nor `cosim` checks them. A peripheral model gives no time within the cycle.
- **`--sdf` and `--liberty` in `cosim`.** They came later, with [one set of timing options](timing-options.md).
- **History in checkpoints.** After `--restore`, the first reports on each clock can't be checked against values until it has risen
  twice, so they're kept.

## Risks

- **Speed on the GPU.** Reports need every edge's state, so edges can't be skipped, and each batch's states are copied. The VCD output
  pays the same cost. It hasn't been measured without the writing of the VCD.
- **Clock arrivals of derived clocks.** They come from the timing IR, so the SDC given to `opensta-to-ir` has to define the
  derived clock. I haven't checked what the IR holds if it doesn't.
