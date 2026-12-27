# Crossings between a clock and its divided clocks

Checks [Decision 0027](../../docs/architecture/decisions/0027-internal-clocks-from-design-state.md):
a divided clock takes its edges from its divider flop. The design has signals crossing
both ways between `clk` and clocks divided from it, on:

- both edges of a ÷2;
- a ÷2 made from the falling edge of `clk`;
- a ÷4 made from the ÷2.

It also clears the ÷2 once while its output is high, which makes a falling edge that no
`clk` edge causes.

`expected/edges.txt` comes from Icarus Verilog, not from Jacquard. The data flops have a
delay and the dividers don't, so each crossing takes the value from before the shared
edge. To regenerate it, from this directory:

```bash
iverilog '-DD=#500' '-DKILL_D=#700' -o /tmp/ref tb.v dut.v
vvp /tmp/ref +reset=4 | grep -v finish > expected/edges.txt
yosys -q -s synth.ys    # only if dut.v changed
```

`+reset=5` prints the same table.
