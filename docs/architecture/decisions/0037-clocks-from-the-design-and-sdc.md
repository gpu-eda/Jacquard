# Decision 0037 — Clocks come from the design and its SDC

**Status:** Accepted

**Current architecture:** [Cosim runtime](../cosim-runtime.md), [Timing correctness](../timing-correctness.md).

**Relates to:** [Decision 0002](0002-timing-ir.md) (the timing file), [Decision 0027](0027-internal-clocks-from-design-state.md)
(divided clocks), [Decision 0036](0036-slack-per-clock-pair.md) (slack for each pair of clocks), and the
[plan](../../plans/clocks-from-sdc.md).

## Context

A design's clocks are described in two places, and nothing compares them:

- **The SDC** goes to OpenSTA, which uses it to work out when each clock reaches each flop. The timing file keeps those times, but not the
  clocks themselves.
- **The `cosim` config** gives periods and dividers. `cosim` uses them to run the clocks, and to work out how long each path has.

If they disagree, slacks are wrong without a warning. If the SDC leaves out a divided clock or `set_propagated_clock`, clock tree delays are
missing. On the MCU SoC, that gave about 60,000 false hold reports.

A divided clock also has to be in the config for the design to load at all. Without the C64's 32 MHz clock, Jacquard stops at the divider flop
with "cell type … not supported on clock path".

## Decision

**What the design shows isn't configured. What only the SDC says is read from there. A difference stops the run, unless the user names it.**

### Divided clocks are found in the netlist

When the trace back from a clock pin reaches a flop's output, that output is a divided clock. The trace stops there, as it does today for a net in the
config. How sure we can be depends on the question:

| Question | From the netlist |
|---|---|
| Which nets are divided clocks | Certain, if a flop drives the net directly or through buffers and inverters |
| When their edges come | Certain. Decision 0027 already takes them from the flop's state |
| Their period | Certain for a flop that only inverts itself, which divides by 2. Otherwise at least 2 parent periods |
| A clock made by other logic, such as a mux, a ÷3 from two flops, or a PLL | Not known. It still needs the config |
| The period of a clock from outside | Not known. It comes from the SDC or the config |

The period only matters for timing reports, not for simulation. If neither the SDC nor the config gives it, slack uses 2 parent periods, and the log says
so. That can give false reports, but can't hide a violation. A flop can only change once for each edge that it captures on, so its output needs two
of them for a cycle. An asynchronous reset can cut one short, which slack doesn't cover today either.

The log lists each clock found, its divider, and where its period came from.

### The timing file records the SDC's clocks

Each has its name, source pins, period, rise and fall times, and whether it is generated and propagated. This is an addition to the timing file, so
older files still load.

### A difference is an error

`cosim` compares the clocks by their source in the netlist, not by name, because an SDC often defines a clock on a pad's output instead of the
port. These stop the run when it has a timing file:

- A clock with a different period in the config or in `--clock-period`.
- A clock that flops use and the SDC doesn't define.
- A divider that the SDC and the config give different ratios.

If the SDC doesn't propagate a clock, there is nothing to compare. Hold isn't checked on that clock, and the log says why.

### An override names what it overrides

```json
{ "gpio": 0, "name": "clk_pad", "period_ps": 12500, "overrides_sdc": { "period_ps": 15625 } }
```

This says "the SDC has 15,625 ps, and I want 12,500". If the SDC changes later, the values no longer match and the run stops again, so an old
override can't hide a new mistake. An override that isn't needed is an error too. For a clock that the SDC leaves out, it's
`"overrides_sdc": "missing"`, and hold isn't checked on it.

`--clock-period` alone doesn't override, because scripts keep flags for years. `--override-sdc-period <ps>` beside it has to give the SDC's value.

The log and the timing report list every override.

## Consequences

- With a timing file, most configs need no divided clocks and no periods. Existing configs still work if they agree with the SDC.
- Some runs that work today will stop, and the error says what to change. Runs without a timing file aren't affected.
- The timing report gets a new field for overrides, which is an addition to its schema.
- A design with a ripple counter by mistake now loads, where it used to stop. The list of clocks in the log shows it.
- `sim` can use the same clocks later, to stop checking every path against one period.
- An override can correct a period. It can't restore clock tree delays that OpenSTA never worked out, so correcting the SDC is the better remedy.

## Alternatives rejected

- **Warn about a difference.** Warnings get lost in a long log, and the slacks look normal.
- **Always trust the SDC.** It's sometimes wrong, or meant for another mode, and trying other clock speeds is a normal thing to do.
- **One flag that turns the comparison off.** It would also hide later mistakes.
- **Read the SDC in Jacquard.** It's a Tcl script, and OpenSTA already runs it.
- **Work out every divide ratio from the logic.** It can depend on registers that software writes. The SDC already has the answer.
