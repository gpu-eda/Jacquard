# Spike — do the C64's chip selects glitch?

**Status:** Executed 2026-12-29 on an Apple M4 Pro, against the C64 tapeout's routed layout of
2026-07-31.
**Answer:** yes, inside the chip, on every flash and PSRAM access and at all nine corners. The output pad
absorbs almost all of it, with little margin. One pulse during start-up can reach the pin. Registering the
two chip selects in the RTL would remove the problem, and the recorded timing leaves room for it.

The scripts are in `chip-select-glitches/` next to this doc. They follow up on the
[glitch-cones spike](glitch-cones.md), which found that logic drives both chip selects.

## Method

1. **Record.** `cosim --backend cpu --trace-signals` ran 10,000,000 edges from reset on the netlist from
   2026-07-16 and recorded the 12 flops that drive the chip selects. `steps.py` reduced the 470,653
   changes to **30 distinct steps**. A step is the flops' values before and after one clock edge, and it
   decides what the cone does.
2. **Replay.** `replay.py` cut 83 cells out of the routed netlist: both cones, the serial clock's path,
   the clock tree that feeds their flops, and the pads. It kept their delays from the layout's SDF. Each
   step then ran at nine corners in two simulators, CVC and Icarus.
3. **Pad.** A simulator drops any pulse shorter than a cell's delay, which says little about a real pad.
   So `pad.py` drove the PDK's transistor netlist of the pad in ngspice, with the pulse widths from step 2.

`glitches.py` first checks that every step settles to the value Jacquard recorded. All 30 do, at every
corner, in both simulators.

To repeat it, with `$CELLS` the PDK's Verilog for `gf180mcu_fd_sc_mcu9t5v0`:

```bash
python3 steps.py run.vcd trace.txt steps.json
python3 replay.py final/nl/chip_top.nl.v final/sdf/$CORNER/*.sdf steps.json $CORNER && cd $CORNER
cvc64 +interp +typdelays +notimingchecks tb.v cut.v ../pads.v $CELLS/*.v > cvc.log
python3 ../glitches.py ../steps.json cvc.log
python3 ../pad.py .../gf180mcuD
```

`trace.txt` is what `cones.py --trace` writes, plus `bidir_CORE2PAD[32]` and `bidir_CORE2PAD[34]`.

## Results: inside the chip

Pulse widths are the range over the three wiring corners.

| When | Pulse | Count | ff | tt | ss |
|---|---|---|---|---|---|
| One cycle after the flash is selected | flash goes high | 45,937 | 0.41–0.45 ns | 0.66–0.72 ns | 1.18–1.30 ns |
| One cycle after the PSRAM is selected | PSRAM goes high | 14,113 | 0.39–0.43 ns | 0.64–0.69 ns | 1.18–1.27 ns |
| At the end of a flash read | PSRAM goes low | 45,937 | 0–0.43 ns | 0–0.68 ns | 0.88–1.24 ns |
| Once, in start-up | flash goes high | 1 | 0.43–0.56 ns | 0.69–0.88 ns | 1.30–1.63 ns |

The simulators agree on every row but the third. There CVC ends the pulse earlier, and drops it at two
corners.

The serial clock is low during every pulse, and has not risen since the select. No bit is clocked in or
lost at that moment.

## Results: at the pin

Worst voltage at the pad, for the widest pulse of each kind:

| Corner | Supply | Load | Repeated high pulse | Start-up high pulse | Low pulse on a high pad |
|---|---|---|---|---|---|
| ff | 5.5 V | 5 pF | 0.44 V | 3.01 V | 5.49 V |
| ff | 5.5 V | 15 pF | 0.18 V | 1.36 V | 5.49 V |
| tt | 5.0 V | 5 pF | 0.61 V | 3.57 V | 4.99 V |
| tt | 5.0 V | 15 pF | 0.26 V | 1.67 V | 5.00 V |
| ss | 4.5 V | 5 pF | 0.73 V | 4.06 V | 4.47 V |
| ss | 4.5 V | 15 pF | 0.32 V | 2.09 V | 4.48 V |

- **Repeated pulses are filtered, narrowly.** At `tt` and 5 pF, a pulse of 0.72 ns lifts the pad by 0.6 V
  and one of 0.88 ns lifts it by 3.6 V. A few slower or faster cells could make that difference.
- **The start-up pulse can get out.** The PSRAM's datasheet asks for at least 18 ns high between bursts, so
  a pulse of about 1 ns is outside any specification. The pulse is on the flash, whose part isn't chosen.
- **Low pulses don't get out.**

## A fix

`spi_cs` in `ip/pulp/spi_master_controller.sv` is decoded from `state`, and lines 579 and 580 combine it
with `spi_csreg`. A flop on each chip select would remove every pulse. It would also move them one cycle
later, which the recording says is affordable:

| Recorded | Now | Registered |
|---|---|---|
| Select to first serial clock rise | 31.2 ns | 15.6 ns |
| Last serial clock fall to flash deselect | 0 ns | 15.6 ns |

The path to the pad would then start at a flop, and lose the 18 or 19 gates that make the chip selects
miss their setup time in the slow corner. That improvement is inferred, and nobody has built or laid out
the change. The reset value must be high.

## Not checked

- **Steps outside the recording.** It covers 78 ms, and a different program could reach others.
- **The board.** The loads are guesses. If the pads run at 3.3 V, as the C64's ADR 0006 allows, they behave
  differently from this.
- **How a memory reacts** to a pulse of this size.
- **Input edges in SPICE** are assumed to be 0.1 to 0.25 ns, not taken from the layout.
- **Variation between cells**, which would move the widths. The nine corners shift all cells together.
- **A pad with no board.** Five slow-corner runs at 0.07 pF didn't converge and aren't reported.
- **The recorded netlist isn't the routed one.** They have the same 12 flops and are 15 days apart.

## What this says about Jacquard

Recording in Jacquard and replaying distinct steps in CVC worked well: 10 million edges became 30 steps,
which CVC's interpreter runs in under a second. That makes an event-driven simulator of our own
unnecessary for cones like these.

The CVC image in `tests/timing_test/cvc/Dockerfile` no longer builds, because upstream removed the makefile
it uses. This spike pinned commit `b3e7fde`.
