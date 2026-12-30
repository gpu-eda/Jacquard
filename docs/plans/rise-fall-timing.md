# Rise and fall timing, then a value check

**Status:** Active. [Decision 0032](../architecture/decisions/0032-rise-and-fall-times.md), for Phase 1, and
[Decision 0033](../architecture/decisions/0033-value-check-for-timing-reports.md), for Phase 2, were accepted on
2026-12-30. Both phases are built.

**Goal:** a timing report that means something is late. Phase 1 makes static slack match OpenSTA's and
closes [#256](https://github.com/gpu-eda/Jacquard/issues/256). Phase 2 drops reports that the cycle's
values rule out. The evidence for both is in the
[false-reports spike](../architecture/decisions/spikes/false-timing-reports.md).

| MCU SoC boot, setup at 25 ns | Flops failing | Reports |
|---|---|---|
| Today | 1,278 | 27,989 |
| After Phase 1 | 76, the same as OpenSTA | 1,819 |
| After Phase 2 | 76 | 0 |

## What #256 still needs

The issue asks for wire delay per receiver, with rise and fall separate, in `src/flatten.rs`.
[Decision 0031](../architecture/decisions/0031-arrival-times-computed-once.md) moved that code to
`src/path_timing.rs`, which already has a delay per receiver. Rise and fall are what's left.

For wires they matter little. On the SoC, 5,729 of 91,728 wires have different delays in OpenSTA. The
difference is above 8 ps only on wires from input ports, whose paths aren't checked. For gates they
matter a lot, and there the sense of each arc is what's missing.

## Phase 1 — rise and fall

1. **Timing IR.** Add `sense` to `TimingArc`, and `rise_delay` and `fall_delay` to `InterconnectDelay`, at
   the end of each table. Bump the minor version. `timing-ir-diff` compares the new fields.
2. **`opensta-to-ir`.** Take the sense from each arc's `from_edge_name` and `to_edge_name`. If conditional
   arcs between the same pins disagree, write "either". Write wire delays per edge where they differ. The
   dump format between the Tcl script and the parser goes to version 2.
3. **Refreshing old files.** Record the top module and each input's role, corner and SHA-256 hash in the IR.
   Relative input paths are stored relative to the IR file. Add `opensta-to-ir --refresh <file>`, which
   replaces the file only once the new one is complete. The version warning in `src/sim/setup.rs` covers files
   without senses. It gives the refresh command if the file has a record, and asks for a new conversion if not.
4. **Library timing.** Read `timing_sense` in `src/liberty_parser.rs`, and carry it through the cell-model
   IR, which gets a minor version too.
5. **The walk.** In `src/path_timing.rs`, keep a rising and a falling range per pin. Match setup and hold
   times to the data edge. Gates without delays count as "either". `latest_at`, which `--timed` uses, takes
   the later edge.
6. **Docs.** Describe `--refresh` where `docs/synthesis-flow.md` explains `--timing-ir`. Update the comparison and the limits in `docs/timing-simulation.md`, and the area doc.

**Exit:**

- Setup on the SoC: the same failing flops as OpenSTA at 25, 20 and 15 ns, and slack within 5 ps on every
  flop.
- Setup and hold on the SoC and on the GF180 JTAG module: no flop has more slack than in OpenSTA, to within
  1 ps. Today's worst differences, in `docs/timing-simulation.md`, shrink or stay the same. The spike
  didn't measure hold.
- An IR file without the new fields fails the same flops as today, or fewer.
- `--refresh` on an unchanged file gives the same bytes. With an input missing or changed, or no record, it
  fails and leaves the file alone.
- The corpus goldens change only in the new fields and the version. The inverter chain stays within CI's
  tolerance of CVC.
- Unit tests cover a chain of inverters, an XOR, a missing sense, and setup times that differ by data edge.
- Planted faults are caught: a NAND marked positive, and rise swapped with fall at a check.

CI compares the SoC with OpenSTA from then on. The job that makes the SoC's timing IR already runs OpenSTA,
but without a clock constraint, so the comparison has to add one.

**Measured (2026-12-30).** Negative differences mean less slack than OpenSTA.

| | Flops | Setup, worst | Hold, worst | Same failing flops |
|---|---|---|---|---|
| MCU SoC at 25, 20 and 15 ns | 3,740 | -1 ps | 0 ps | Yes: 75, 1,672 and 1,852 for setup |
| JTAG debug module, 40 ns | 342 | -124 ps | -24 ps | Yes: 80 for hold |

- No flop has more slack than in OpenSTA. The SoC's boot gives 1,819 reports and the same output VCD as before.
- With an IR file from before 0.3.0, 1,275 of the SoC's flops fail and the boot gives 27,940 reports.
- The inverter chain takes 1,542 ps in both Jacquard and CVC.
- Both planted faults fail the comparison: NANDs marked positive, and rise swapped with fall at a check.

**Where Phase 1 departed from the plan:**

- The walk adds up femtoseconds and rounds the slack down. Whole picoseconds gave a few JTAG flops up to 2 ps
  more slack than OpenSTA.
- OpenSTA fails 75 of the SoC's flops, not 76. The spike's extra flop has 0 ps of slack.
- The JTAG module's larger differences come from muxes and XORs. One input has a delay for each pair of edges,
  and the IR keeps one per output edge.
- The CVC comparison compared typical delays in CVC with maximum ones in Jacquard, so it always warned. Both use
  the maximum now.
- The comparison with OpenSTA runs in CI's `opensta-to-ir-tests` job, so that the SoC simulation doesn't wait for
  it.

## Phase 2 — the value check

1. **Cone evaluation.** For a reported flop and cycle, take the values of flops, SRAM outputs and inputs before
   and after the launch edge from the state that `sim` already keeps for every edge. Work out which pins can
   move and when, over netlist pins. Compute a cycle once, however many flops it reports.
2. **Reports.** Run it before `process_events` passes a violation on, for all three GPU backends. Count what it
   drops.
3. **Cases it can't judge.** Keep the report, as Decision 0033 lists.

**Exit:**

- The SoC's boot gives 0 setup reports at 25 ns, 2 at 20 ns and 1,521 at 15 ns, as in the spike.
- The comparison with CVC is repeated on the shipped code, for hold as well as setup, with no change
  later or earlier than the check allows.
- Real violations still show. The designs in `tests/kernel_variants/` have made-up delays that fail often,
  and each report dropped there is confirmed by CVC or by hand.
- The added time per reported cycle on the SoC is recorded here, at 1 ms or less.

**Measured (2026-12-30).** The SoC's boot, 125,000 cycles, at three clock periods:

| | Reports | Ruled out |
|---|---|---|
| 25 ns | 0 | 1,819 |
| 20 ns | 2 | 37,351 |
| 15 ns | 1,522 | 615,579 |

- At 15 ns the reports are the spike's 1,521, flop for flop, and one at the first clock edge, which the spike
  skipped. The output VCD is the same at every period.
- **CVC:** in cycles 15 to 8,748, 1,852 flops' inputs changed in 55,447 cycles. None changed in a cycle that
  the check calls steady, before its earliest time or after its latest. Hold uses the earliest time. As in the
  spike, both sides leave out wire delays.
- **Designs that fail often:** `xprop_demo` keeps every report. `multi_mem` loses 2 of its 415 hold reports, and
  3 of 501 with X. All five are direct flop-to-flop paths whose source doesn't change at that edge.
- **Time:** about 0.65 ms per reported cycle on an M4 Pro, at 15 ns, where 1,852 flops fail.

**Where Phase 2 departed from the plan:**

- A hold report is only ruled out if the flop meets setup. Otherwise the logic could still be moving when the
  clock edge comes.
- A flop that changed at any other time than the launching edge also keeps the report. That covers other clocks
  and flops on the falling edge.
- An X or an active reset doesn't matter behind a gate that another input holds shut.
- A flop behind a combinational loop keeps its reports.
- An input that changes at the launching edge counts as moving, so it doesn't hold a gate shut.
- A clock used as data, or as a set or reset, counts as unknown. The state only has its value at each edge.

## Not in this plan

- Late glitches at flops that keep their value.
- A clock period per pair of clocks, and falling-edge flops
  ([#250](https://github.com/gpu-eda/Jacquard/issues/250)).
- Violation reports in `cosim` ([#247](https://github.com/gpu-eda/Jacquard/issues/247)).
- The compiled CPU backend. It takes its arrivals from the same table, so it gains from Phase 1 without
  changes.
