# Spike: which setup reports are false, and what removes them?

**Status:** Executed 2026-12-29 on the SKY130 MCU SoC, with OpenSTA 3.2.0 and CVC 7.00b.
**Answer:** all of them, in the run we tried. At 25 ns Jacquard makes 27,989 setup reports while
the SoC boots, and no reported signal arrives late.

- **Tracking rise and fall separately removes 94%.** It leaves the 76 flops that OpenSTA fails, each
  within 4 ps of OpenSTA's slack. The gain needs each arc's unateness, not only two delays.
- **The launch filter leaves 28% of the rest.** It keeps a report only if a flop that launches a
  failing path has just changed. Those 506 reports are false too.
- **Checking the values along the path removes the rest.** CVC agrees with that check on every one of
  55,554 changes compared.

Decision [0031](../0031-arrival-times-computed-once.md) describes the model tested here. The question
is Q1 of the [open questions about SDF simulation](../../../plans/multi-clock-and-stimulus-architecture.md#open-questions-what-gate-level-simulation-with-sdf-finds).

## Method

`false_timing_reports.rs` repeats the walk of `src/path_timing.rs` outside `src/`, from the same
timing IR. It can keep a rise and a fall time at each pin. In its original mode it gives the same setup
slack as `PathTiming` on all 3,756 flops.

- **Unateness** comes from the Liberty file's `timing_sense`, because the timing IR doesn't carry it.
  Arcs marked non-unate, or whose sense depends on a condition, let either input edge cause either
  output edge. Every arc in this design had an entry.
- **Setup times** differ for rising and falling data. The IR has both.
- **Still merged:** wires have one delay for both edges in the IR, and conditional arcs keep their
  slowest delay.

The run is `cosim` with `sim_config_selfcontained.json` for 250,000 edges, which is 125,000 cycles.
It boots and prints `nyaa`. `--trace-signals` recorded every flop, SRAM output and input. The
analysis then ran offline from that trace. It skips the first 13 cycles, which hold the reset.

The design runs at 40 ns in simulation. 25 ns is only the period that the slacks are checked against.

## Static slack

| Setup at 25 ns | Fail | Of OpenSTA's 76, missed | Extra | Slack minus OpenSTA's |
|---|---|---|---|---|
| Today | 1,278 | 0 | 1,202 | -3,986 to 0 ps |
| Two delays, unateness ignored | 1,275 | 0 | 1,199 | not recorded |
| Rise and fall | 76 | 0 | 0 | -4 to 0 ps |

The match holds at other periods: 1,673 flops for both tools at 20 ns, and 1,852 at 15 ns. Those two
shift OpenSTA's 25 ns slacks, which is exact because every path has one period.

So rise and fall explain the whole gap. Issue
[#256](https://github.com/gpu-eda/Jacquard/issues/256) was the right suspect.

## Reports in the run

A report is a failing flop that captures a new value. Each cell shows reports, then distinct flops.

| Check | 25 ns | 20 ns | 15 ns |
|---|---|---|---|
| Today | 27,989 / 291 | 617,098 / 441 | 618,235 / 442 |
| Today, with the launch filter | 11,642 / 186 | 20,751 / 298 | 26,260 / 331 |
| Rise and fall | 1,819 / 11 | 37,353 / 375 | 617,098 / 441 |
| Rise and fall, with the launch filter | 506 / 7 | 17,182 / 251 | 23,031 / 329 |
| Rise and fall, with values | 0 / 0 | 2 / 2 | 1,521 / 131 |

`jacquard sim --timing-ir` on the same stimulus also reports 27,989 violations at 291 flops.

**The launch filter** gains little more by also asking which way the launching flop changed. That
takes 506 to 449.

**The value check** recomputes arrivals for one cycle from the flop values before and after the launch
edge. A pin counts only if it can move, given which sources changed. A gate input that stays at its
controlling value blocks the path. The check allows for glitches, so it errs towards reporting.
At 25 ns the tightest of the 1,819 reports still has 5.5 ns of slack.

A version that ignores glitches finds nothing late at any of the three periods. It isn't safe: CVC saw
changes up to 9.7 ns later than it predicts.

### Late changes that Jacquard hides

Decision 0031 reports only flops whose value changes. A late glitch at a flop that ends up keeping its
value isn't reported, though it could be captured. The value check finds none of these at 25 ns, 618 at 20 ns
and 27,435 at 15 ns. That is 18 times the late changes that do show at 15 ns. These are
possible glitches, not proven ones.

## When the launch filter is unsound

| Case | Count on this design |
|---|---|
| Paths longer than two periods | None at 25, 20 or 15 ns. At 12 ns, 570 of 2,018 failing flops |
| Launch from SRAM | Reaches all 76 failing flops and 1,349 of the 3,680 passing ones |
| Launch from an input | Reaches 53 passing flops and no failing one |
| Asynchronous set or reset during the run | Not counted. The analysis starts after reset |
| Several clocks, falling-edge flops, gated clocks | None in this design |

- **SRAM.** Neither tool has a read delay for this macro, so its paths aren't checked today either. An
  SRAM output would have to change 19.2 ns after the clock edge at the root before any flop failed at 25 ns.
- **Late changes dropped.** Every late change found by the value check also passes the launch filter, at
  25, 20 and 15 ns. The value check looks back one period too, so this says nothing about the first row.

## Check against CVC

`make_cvc_monitor.py` makes CVC log every change at the D pins of 1,852 flops, which are those that fail
at 15 ns. CVC gets the SDF as CI prepares it, without wire delays and without delays for cells
with `$` in their names. For this comparison the model drops the same delays.

| Cycles 15 to 8,749 | |
|---|---|
| Changes at a D pin in CVC | 55,554 |
| Changes that the value check called impossible | 0 |
| Changes later than the value check allows | 0 |
| Value check minus CVC, median and 90th percentile | 10 ps, 998 ps |
| Static rise/fall arrival minus CVC, median | 17,535 ps |
| Latest change in CVC, after the root clock edge | 13,967 ps |

Today's model makes 1,358 reports in those cycles. In CVC none of the 1,852 inputs changes later than 14 ns.
The delays that CVC lacks shorten the latest static path from 27.9 to 25.6 ns, both from the root clock
edge. So this checks the method, and isn't a second measurement at exact delays.

From cycle 8,750 the two simulators differ, starting with data that the CPU loads from memory. The
cause wasn't found, so later cycles rest on the value check alone.

**CI's CVC reference has a race.** The recorded stimulus changes inputs on the same edge that captures
them. Without delays on the `$` clock buffers, CVC captured the old flash data and fetched a different
first instruction. Moving each input change one edge earlier made every monitored value match up to
cycle 8,749. `convert_stimulus.py` probably needs the same change.

## Planted faults

| Fault | Caught by |
|---|---|
| NAND2 gates treated as non-inverting | OpenSTA: 3 of its 76 missed, 803 flops too optimistic |
| 20 ns added in front of one passing flop | That flop fails: 77 instead of 76 |
| One traced bit flipped | 2 next-state mismatches |
| Filter never sees a launch | All 272 late changes at 15 ns counted as dropped |
| Filter looks one cycle too far back | **Not caught** in 5,000 cycles at 15 ns |
| Inputs racing the clock in CVC (not planted) | 53 disagreements with the value check |

Two more checks held without a fault. The next state worked out from the trace matched the simulator for every flop in
all 125,000 cycles. For 400 pairs of launching and capturing flops, 99 of them failing, the slack
was within 4 ps of OpenSTA's.

## Recommendation

1. **Do rise and fall first, with unateness.** It's a change to the host walk only. The kernel's masks and
   the report format stay as they are. The IR needs a sense for each arc. `opensta-to-ir` can probably
   write it, since OpenSTA's arcs name both edges. Without a sense an arc should count as non-unate, which is safe.
2. **Then check values on the host, for each report.** Take the state before and after the launch edge and
   evaluate the logic for that one cycle. The prototype takes about 0.5 ms per cycle on
   one M4 Pro core for the whole SoC. It needs the flop, SRAM and input values of two earlier
   cycles, which `sim` can keep. No simulation engine has to hold a time per signal for this.
3. **Don't ship the launch filter alone.** It leaves 506 false reports out of 1,819. It's sound in the same
   cases as the value check, so it can serve as a cheap test before it.
4. **Decide what to do about late glitches.** Below 25 ns the change test hides more late changes than it
   shows. Finding them means running the value check on cycles where a launching flop changed, whether or not
   the capturing flop did.

This changes the plan's view of value-dependent arrivals. It expected them to need a time for each
signal in every cycle, and so the CPU backend. They're only needed for cycles that have a report.

## Not covered

- One design, one workload and one corner. A design that fails in real use would keep some reports.
- Hold. Rise and fall should tighten it too, but the prototype doesn't compute it.
- Several clocks and timing exceptions, which Q1 also asks about.
- The effect of a missed SRAM read delay.

## Reproducing

The code is in `false-timing-reports/`, on the local branch `spike/false-timing-reports`. `S` is that
folder and `L` the SKY130 `tt_025C_1v80` Liberty file.

```sh
N=tests/mcu_soc/data/6_final.v
cp $S/false_timing_reports.rs examples/
cargo build -r --features metal --bin jacquard --example false_timing_reports
A=target/release/examples/false_timing_reports
uv run --script $S/senses.py $L > senses.tsv
$A names $N top trace.txt map.tsv
target/release/jacquard cosim $N --config tests/mcu_soc/sim_config_selfcontained.json \
    --top-module top --max-clock-edges 250000 --trace-signals trace.txt \
    --stimulus-vcd stim.vcd --output-vcd run.vcd
$A analyse $N top soc.jtir 25000 senses.tsv soc.sta map.tsv run.vcd out
```

`soc.jtir` comes from `opensta-to-ir` with the SoC's SDF and a propagated 25 ns clock. `soc.sta` lists
each register data pin with OpenSTA's `slack_max` and `slack_min`, in nanoseconds and separated by tabs. Both leave out the pad
wrapper, `openframe_project_wrapper`.

For CVC, run `tests/mcu_soc/cvc/convert_stimulus.py` and `strip_sdf_checks.py`, then
`make_cvc_monitor.py` on their output with the slacks of a 15 ns run. Compare with `compare_cvc.py` and
the arrivals of a run with `NOWIRE=1 ARRIVALS=<cycles>` at 15 ns. `tests/timing_test/cvc/Dockerfile`
failed to build here, because the CVC repository has no `makefile.cvc64`. The `jacquard-cvc` image used is
that Dockerfile with CVC pinned to commit `b3e7fde`.
