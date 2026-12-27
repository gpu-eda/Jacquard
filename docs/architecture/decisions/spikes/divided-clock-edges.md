# Spike — which edge does a divided clock land on?

**Status:** Executed 2026-12-27 on the CPU backend and Icarus Verilog.
**Answer:** cosim puts a divided clock's edges half a parent cycle late, and on the
wrong parent edge for some reset lengths. A phase offset can correct one reset length
at a time, and a large enough offset stops the clock altogether.

The design and testbench are in `divided-clock-edges/` next to this doc. `run.sh`
prints the reference tables.

## Question

Cosim cuts an on-die divider out of the clock path and schedules the divided clock as a
separate domain ([#185](https://github.com/gpu-eda/Jacquard/issues/185)). Does a signal
crossing between the two clocks get sampled as it would be on the chip?

`tests/derived_clock` can't tell. It checks that a counter on the divided clock runs at
half rate, and nothing in it crosses between the clocks.

## Method

A 2-bit counter `fast` runs on `clk`. `slow` samples it on the rising edge of `clkdiv`,
which is `clk` divided by 2, and `back` samples `slow` on `clk`. Each case was run after 4 and after 5 reset
cycles, because the divider's phase follows its reset.

Icarus gives two references. With no flop delay, the divider's output changes before
the flops it clocks sample, so `slow` takes the *new* value of `fast`. With 500 ps on
the data flops and none on the divider, `slow` takes the *old* value. The second is what
a chip does when it meets hold timing between the two clocks.

## Results

| Cosim setup | 4 reset cycles | 5 reset cycles |
|---|---|---|
| No phase offset (today's default) | half a `clk` cycle late | half a `clk` cycle late, after `clkdiv` *falls* |
| Offset of 1 `clk` half-period | on `clkdiv` falling | matches the delayed reference |
| Offset of 3 `clk` half-periods | `clkdiv` domain never rises | `clkdiv` domain never rises |

- **Late.** `MultiClockScheduler` starts every domain with a falling edge at time zero.
  A ÷2 domain therefore rises on its parent's falling edge. With 4 reset cycles, that
  gives `slow` the values of the zero-delay reference.
- **Wrong edge.** The schedule is fixed before the run, and the divider's phase depends
  on when it leaves reset. The two agree only by chance.
- **Never rises.** `MultiClockScheduler::new` skips ticks before a domain's offset. The
  schedule repeats, so a skipped edge is lost in every period, not only the first.

The committed design also samples on the falling edge of `clkdiv` and resets the
divider while its output is high. Those two were run only in Icarus. The reset produces a falling edge.

## The C64

`clk32` is `clk_pad` divided by 2, declared with `create_generated_clock` and no timing
exception between the two, so its sign-off assumes the old value is sampled. The divider
drives only its own clock tree, so the wrong-edge case doesn't arise. The half-cycle
offset does, at every crossing between the `clk_pad` and `clk32` flops.
