# Spike — how much logic can pass a glitch to a clock or a reset?

**Status:** Executed 2026-12-29 on an Apple M4 Pro, from commit `683aac6d`.
**Answer:** almost none in the designs we have. The three placed netlists have one cone between
them, a single gate. Simulating only such cones is cheap. But Jacquard can't load the designs
where a glitch on a clock is most likely, so the clock half of the question stays open.

The scripts are in `glitch-cones/` next to this doc.

## Question

Q4 of the [open questions about SDF simulation](../../../plans/multi-clock-and-stimulus-architecture.md#open-questions-what-gate-level-simulation-with-sdf-finds) asks whether a
glitch can reach a clock or a reset, and whether an event-driven simulation of only the cones and
cycles at risk is practical. That depends on three numbers: how many such cones there are, how big
they are, and how often their inputs change together.

## Method

**Static.** `cones.py` parses the netlist and Liberty itself, because Jacquard's AIG folds buffers
and inverters away. It visits every clock pin, integrated clock-gate enable, and asynchronous set and
reset pin. From each it walks back through buffers and inverters. A gate with one untied input counts
as a buffer. If the walk ends at a flop or an input port, the pin is safe. If it ends at a gate,
that gate's output is the root of a cone, and pins with the same root share it.

**Dynamic.** `activity.py` reads a VCD of the cones' sources, made with `--trace-signals`. A cycle is
a *candidate* if two or more sources change, or if one changes that has several paths to the root.
It charges a candidate cycle one gate evaluation for each path from a changed source to each gate.
That is a ceiling for an event-driven simulator.

**Checks.**

- `known.v` is a hand-written netlist with 8 cones and 24 safe pins, and `test_cones.py` asserts all
  of them. It caught one bug: `Q` and `Q_N` of one flop were taken to have the same polarity.
- `crosscheck.sh` counts the flop pins again with Yosys's parser. It agrees on all three placed
  netlists.

To repeat it for one design, with `$LIB` the PDK's Liberty file:

```bash
python3 cones.py top.pnl.v --top top --lib $LIB --json cones.json --trace trace.txt
jacquard cosim top.pnl.v ... --trace-signals trace.txt --output-vcd run.vcd
python3 activity.py cones.json run.vcd --period-ps 40000
```

## Results: static

All numbers in this section are measured.

| Design | Netlist | Clock pins | Clock cones | Async pins | Async cones | Pins behind them |
|---|---|---|---|---|---|---|
| C64 tapeout | placed, GF180 | 6,224 | 0 | 351 | 0 | 0 |
| MCU SoC | placed, SKY130 | 3,757 | 0 | 2,961 | 0 | 0 |
| JTAG debug module | placed, GF180 | 344 | 0 | 272 | 1 | 45 |
| Rocket | AIGPDK, not placed | 40,098 | 0 | 906 | 2 | 78 |
| NVDLA | AIGPDK, not placed | 94,664 | 0 | 69,948 | 17 | 34,974 |

Rocket and NVDLA come from `benchmarks/dataset`. They weren't asked for, and are here because three
designs with one cone say little about cones. Half of their async pins are tied off, and their gates
are AIG gates, not library cells. The C64 netlist is the one from after clock-tree timing repair,
before routing.

**None of the five has a clock gate of any kind**, neither an integrated one nor a plain gate, so there are
no enables to report.

The async cones:

| Cones | Gates | Logic depth | Sources | Reconvergent |
|---|---|---|---|---|
| JTAG `rst_n_dmi` | 1, plus 3 buffers and inverters | 1 | 1 flop, 1 input | no |
| Rocket, 2 cones | 1 each | 1 | 2 flops each | no |
| NVDLA, 17 cones | 1 to 6 | 1 to 4 | 2 or 3 | 16 of 17 |

- The JTAG cone is `rst_n & ~dmihardreset_req`, written that way in `rtl/top.sv`. Its two sources
  aren't synchronised to each other: the flop runs on `tck`, and the pins it resets are on `clk`.
- The NVDLA cones are reset multiplexers for test mode. Only the select `test_mode`, or
  `direct_reset_` where two multiplexers are in series, has more than one path. A placed netlist
  would probably have a multiplexer cell there, with no reconvergence outside it. That is inferred.

## Results: a design with a gate in its clock path doesn't load

The zeros in the clock column are partly a selection effect. `trace_clock_pin` in `src/aig.rs`
accepts buffers, inverters, IO pads and AIGPDK's `CKLNQD`, and stops the run at anything else. We
confirmed it with one-flop netlists:

| Cell in the clock path | `jacquard sim` |
|---|---|
| SKY130 `and2_1` | stops: "not supported on clock path" |
| SKY130 `dlclkp_1`, an integrated clock gate | stops with the same error |
| AIGPDK `CKLNQD` | runs |

A clock net declared in cosim's `clocks` ends the walk early, so a gated clock could hide behind such
a declaration. The C64 declares one, and a flop drives it.

The two kinds of gate differ in risk. An integrated clock gate holds its enable in a latch, so a
glitch on the enable does no harm while the latch is closed. While the latch is open the clock is low
and masks the output, so a glitch matters only if it lasts to the closing edge. That is a setup check. A plain gate passes a glitch on its enable whenever the
clock doesn't mask it. `cones.py` reports them separately.

## Results: chip selects of the C64

A glitch can also clock a chip outside. `cones.py --also` adds nets that leave the design, and we gave
it the serial memory pins. This goes beyond Q4's wording.

- **MCU SoC:** flops drive the flash clock and chip select directly.
- **C64:** a flop drives the serial clock. Logic drives both chip selects, `bidir_PAD[33]` for the
  PSRAM and `bidir_PAD[39]` for the flash.

Each C64 cone has 15 or 16 logic gates among 22 or 23 cells, a logic depth of 6, and 12 source flops.
Five of the flops reconverge, all in both polarities. The two cones have the same sources. A pulse
on a chip select can end a transfer. [A later spike](chip-select-glitches.md)
found that both do pulse, and that the pad filters most of it.

## Results: dynamic

The table is measured. The last bullet below it ends in an inference.

| Cones | Window | Two or more sources change | One reconvergent source changes | Evaluations per cycle, at most |
|---|---|---|---|---|
| JTAG `rst_n_dmi` | 50,456 `clk` cycles, from reset | 0 | 0 | 0 |
| NVDLA, all 17 | 10,624 cycles, the whole recording | at most 0.02% for any cone | at most 0.01% for any cone | 0.013 for all |
| Rocket, both | 298,681 cycles, the whole recording | 0 | 0 | 0 |
| C64 chip selects | 2,000,000 `clk_pad` cycles from reset | 8.45% | 1.12% | 5.1 for the two |

- **Resets are quiet.** NVDLA's candidates all fall in the first 47 cycles, while reset is applied and
  released. Rocket's two reset flops release 11 cycles apart. In the JTAG run `rst_n` changes once and
  `dmihardreset_req` never does, because the recording doesn't request that reset.
- **The C64 rate is steady.** The last 200,000 cycles give 8.22% and 1.09%. The chip select returns to
  its old value in 94% of the PSRAM cone's candidate cycles, and in 80% of the flash cone's.
- **The window stops short of the BASIC prompt.** The checkpoint at the prompt loads in this build, but
  not with `--trace-signals`: cosim reports a different design hash. Without traces, over 100,000
  cycles from the prompt, the flash chip select changes in 2.5% of cycles and the PSRAM's in 0.2%.
  Over the boot window they change in 1.9% and 0.6%. We infer that the candidate rate at the prompt is
  similar, not ten times higher.

## Cost against the whole design

| Design | Combinational cells, evaluated in lockstep | Event-driven evaluations per cycle | Ratio |
|---|---|---|---|
| C64, clock and reset cones | 26,514 | 0 | 0 |
| C64, with chip selects | 26,514 | 5.1 | 0.02% |
| MCU SoC | 35,428 | 0 | 0 |
| JTAG debug module | 1,251 | 0 | 0 |
| NVDLA | 633,079 | 0.013 | 0.000002% |
| Rocket | 354,679 | 0 | 0 |

The ratio compares counts of evaluations, not time. An event costs more than a gate in lockstep,
because it needs a queue and a delay. Even at 100 times the cost, which is a guess and not a
measurement, the C64's chip selects add 2% to the work.

Evaluations aren't the constraint. The simulator needs each source's value in every candidate
cycle and its arrival time. The values cost trace bandwidth, and
[Decision 0031](../0031-arrival-times-computed-once.md) supplies one arrival per pin.

## Not checked

- **A design with clock gates or clock multiplexers.** We have none that loads, and this is the main
  gap. The number, size and activity of clock cones are unknown.
- **Whether any glitch happens.** A candidate cycle is one where a glitch isn't ruled out. We ran no
  event-driven simulation with delays, not even on the C64's chip selects.
- **Gemmini**, whose netlist is hierarchical. `cones.py` needs a flat one.
- **Glitches inside a cell**, such as a multiplexer whose select changes while its inputs agree.
- **Sources in different clock domains.** They count together only if they change in the same cycle.
- **Resets driven straight from a pad.** They have no cone, but noise on the pad reaches them.

## Recommendation

**Checking only those cones is practical, and it isn't worth an event-driven simulator of our own
yet.** The work is under 0.02% of a lockstep evaluation in every design measured, and the clock and
reset cones are few enough to read by hand.

1. **Ship the static list first**, as a host-side report. It should name each cone's root, pins and
   sources, and cover outputs that the user marks as clocks or chip selects. It finds JTAG's reset gate
   and the C64's chip selects in two seconds, with no simulation.
2. **Use an existing simulator for the cones that remain.** Extract a cone, replay its sources in
   the candidate cycles, and run it in CVC or Icarus with SDF. The C64's chip selects are the first
   case to try, and the result matters to that tapeout.
3. **Don't extend this to clocks until Jacquard accepts clock gates from a PDK.** Until then it rejects
   every design that could have such a cone. When that support is added, a plain gate in a
   clock path should be reported and not silently accepted. Then run `cones.py` on a gated design
   before deciding again.
