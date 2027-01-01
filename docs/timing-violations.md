# Timing Violation Detection

> **See also:** [`timing-correctness.md`](timing-correctness.md) — forward-looking validation contract and timing IR requirements (in progress). The document below describes current behaviour.

Guide to enabling, reading, and debugging setup/hold timing violations in Jacquard.

## Overview

A setup violation is data that reaches a flop too late for the clock edge, and a hold violation is
data that changes too soon after it. Jacquard works out before the run which flops have a path that
fails either check. During the run it looks at each time one of them captures a new value.

The new value may not have come down the slow path. So before reporting, Jacquard works out the arrivals
again from the values around that clock edge, through only the signals that can move in it. If the flop
then passes, there's no report, and the run counts it as ruled out. A report therefore means that a late
signal was possible in that cycle, glitches included.

A report always stays where that check has no answer, such as a set or reset that is active, or an X. In `sim` that
includes a path longer than two periods, a flop on the falling edge, and a flop that another clock edge changed. A hold report also stays
if the flop fails setup. [Timing simulation](timing-simulation.md) describes the model and what it leaves out.

## Enabling Timing Checks

### Prerequisites

1. **SDF file** with back-annotated delays from your place-and-route tool, and the **SDC file** with its clocks
2. **Gate-level netlist** synthesized to `aigpdk.lib` cells

### Step-by-step

1. **Generate SDF** from your P&R tool (or use `scripts/generate_sdf.py` for test designs):

   ```bash
   # Example: OpenROAD flow output
   ls my_build/6_final.sdf
   ```

2. **Run the simulator** with `--sdf` and a clock period in picoseconds:

   ```bash
   cargo run -r --features metal --bin jacquard -- sim \
       design.gv input.vcd output.vcd 1 \
       --sdf design.sdf --liberty cells.lib --sdc design.sdc \
       --clock-period 1200 \
       --timing-summary
   ```

   For NVIDIA use `--features cuda`, and for AMD `--features hip`. `cosim` checks for violations
   too: see [Violations in `cosim`](#violations-in-cosim).

### CLI Flags Reference

The timing options are the same in `sim`, `cosim` and `dump-paths`.

| Flag | Command | Description |
|------|--------|-------------|
| `--timing-ir <path>` | all three | Take delays from a timing file (`.jtir`), which `opensta-to-ir` makes from an SDF file. |
| `--sdf <path>` | all three | The same, with the SDF file converted when the run starts. Needs OpenSTA and `--liberty`. |
| `--sdc <path>` | all three | The SDC file with the design's clocks, for converting `--sdf`. Without it there are no clock arrivals, so `cosim` doesn't check hold, and the other slacks can be wrong. |
| `--corner <name>` | all three | Process corner of the delays. Needed if the timing file has several. Cells that the file lacks take the library's corner of that name, or its default with a warning. |
| `--liberty <path>` | all three | Liberty file of the cell library. `--sdf` needs it. Without a timing file, every delay comes from it. With one, it covers the cells that the timing file lacks. Cells that this file lacks too take theirs from the library's [descriptor](adding-a-pdk.md), if it has one, with a warning. |
| `--clock-period <ps>` | all three | Clock period that setup is checked against. It can be left out if the timing file has the SDC's clocks, and for `sim` and `dump-paths` if they share one period. Otherwise those two need it for timing checks. In `cosim` it replaces the config's period, and also sets the speed of the clock. With a `clocks` list, one of those has to have this period, or the first has to have none. There is no default. |
| `--override-sdc-period <ps>` | all three | Allow `--clock-period` to [differ from the SDC](#clocks-that-differ-from-the-sdc). Takes the SDC's period. |
| `--timed` | `sim`, `cosim` | Put [arrival times](timing-simulation.md#--timed-output) in the output VCD. |
| `--timing-report <path.json>` | `sim`, `cosim` | Write a structured end-of-run JSON report (schema in `src/timing_report.rs`, Decision 0008). |
| `--timing-summary` | `sim`, `cosim` | Print a human-readable text summary at end of run. Independent of `--timing-report`; both can be combined. |
| `--timing-report-max-violations <N>` | `sim`, `cosim` | Cap on the per-cycle violations list in `--timing-report`. Default 100k. `0` = unbounded. Totals + worst-slack always reflect every event. |

### Listing the worst paths

`jacquard dump-paths` lists the paths with the least slack, without simulating. It uses the same calculation as `sim`'s timing
reports, so the slacks agree. Like `sim`, it gives every path one clock period. `cosim` has the time between each pair of clock edges, so its
slacks differ if the design uses several clocks, or both edges of one.

```bash
jacquard dump-paths design.v --timing-ir design.jtir --clock-period 10000 --limit 5
```

For each path it prints the slack, when the clock reaches the flop, and every cell and wire with its delay. `--json` prints the same for a
script. Delays come from `--timing-ir`, or `--sdf` with `--liberty`, or else the cell library.

### Violations in `cosim`

`cosim --timing-ir design.jtir --timing-summary` checks the cycles that the design runs with its peripherals. The options and the
report are the same as `sim`'s, on every backend, with these differences:

- **Hold needs an SDC file that propagates the clock,** given to `opensta-to-ir` or with `--sdc`. Without it, hold isn't checked.
- **It allows for several clocks.** A path has the time between the edge that launches it and the one that captures it, from the
  config's `clocks`. Paths between clocks that aren't derived from each other, or from a common one, aren't checked, and the
  log says how many flops have one. The SDC file has to define the divided clocks, with `create_generated_clock`. The config doesn't
  need the ones that [a flop makes](architecture/cosim-runtime.md#divided-clocks).
- **`cycle` counts every scheduler edge,** falling ones too. In `sim` it counts the edges that a flop uses.
- **It can rule out a few more reports than `sim`,** because it also sees inputs that change at a falling edge.
- **After `--restore`** the first reports on each clock are kept, because the edges before the checkpoint aren't there to
  check them against.
- **Edges aren't skipped** while it's on, so a design that's mostly idle runs slower on a GPU.

### Clocks that differ from the SDC

The delays in a timing file belong to the clocks of the SDC that it was made with, and `opensta-to-ir` records those clocks. So does
`--sdf` with `--sdc`. `cosim` compares them with the ones it runs, by the pin that drives them, not by name. It stops if:

- a clock has another period than in the SDC
- flops use a clock that the SDC doesn't define
- a divided clock has another ratio

If the config gives a clock no period, `cosim` takes the SDC's. `sim` and `dump-paths` have one period for every path, and stop if none of the
SDC's clocks has it.

To differ on purpose, say what the SDC has. In `cosim`, that goes in the clock's entry in `clocks`:

```json
{ "gpio": 0, "name": "clk_pad", "period_ps": 12500, "overrides_sdc": { "period_ps": 15625 } }
```

With `--clock-period 12500`, in any of the commands, add `--override-sdc-period 15625`. For a clock that the SDC leaves out, use `"overrides_sdc": "missing"`. The
run stops again if the SDC changes, or if the override is no longer needed. The log and the timing report (`metadata.clock_overrides`)
list every override.

**`cosim` doesn't check hold** on a clock that the SDC doesn't define or doesn't propagate (`set_propagated_clock`), because the delays of its
clock tree aren't known. The log names each one.

Files from before version 0.4.0 don't record clocks, so there's a warning that they can't be compared. `opensta-to-ir --refresh <file>` converts them again.

### Example: inv_chain_pnr Test Case

```bash
# Its path takes 1,562 ps, so a 1 ns clock gives setup violations
cargo run -r --features metal --bin jacquard -- sim \
    tests/timing_test/inv_chain_pnr/inv_chain.v \
    tests/timing_test/inv_chain_pnr/inv_chain_stimulus.vcd output.vcd 1 \
    --sdf tests/timing_test/inv_chain_pnr/inv_chain_test.sdf \
    --liberty tests/timing_test/inv_chain_pnr/cells.lib \
    --clock-period 1000 --timing-summary
```

## Reading Violation Reports

### Setup Violation Format

```
[cycle 42] SETUP VIOLATION at top/cpu/regs[7][bit 22] [word=5]: arrival=900ps setup=200ps slack=-100ps
```

| Field | Meaning |
|-------|---------|
| **cycle** | Simulation cycle where the flop captured |
| **name** | The flop, then its bit and word in the simulation state |
| **arrival** | Latest arrival at the flop's data input, after its own clock edge (ps) |
| **setup** | The flop's setup time (ps) |
| **slack** | `clock period - arrival - setup`, or in `cosim` the time between the path's two clock edges instead of the period. Negative is the size of the violation |

### Hold Violation Format

```
[cycle 11] HOLD VIOLATION at top/cpu/state[bit 3] [word=3]: arrival=10ps hold=50ps slack=-40ps
```

Here **arrival** is the earliest arrival, **hold** is the flop's hold time, and **slack** is
`arrival - hold`.

### Summary Statistics

At the end of simulation, Jacquard prints totals:

```
Simulation complete: 1000 cycles, 5 setup violations, 0 hold violations
```

### Text Summary (`--timing-summary`)

A one-screen human summary printed to stdout at end of run. Reuses the
same data the JSON report builds (so `--timing-report` and
`--timing-summary` cost the same; only the output channel differs).
Sample output:

```
=== Jacquard Timing Summary ===
Design:        my_cpu.gv
Vectors:       boot.vcd (1000 cycles)
Clock period:  1000 ps
Timing source: my_cpu.jtir

Violations:
  Setup: 5
  Hold:  2
  Total: 7

Worst slack:
  Setup: -150ps  at top/cpu/regs[7][bit 22] [word=5]  (cycle 87)
  Hold:   -40ps  at top/cpu/state[bit 3] [word=12]  (cycle 91)
  Total negative: setup (TNS)=-620ps  hold (THS)=-80ps

Top 2 by violation count (of 2 total flops with violations):
  top/cpu/regs[7][bit 22] [word=5] (5 violations): worst setup=-150ps hold=- arrival=950ps
  top/cpu/state[bit 3] [word=12] (2 violations): worst setup=- hold=-40ps arrival=10ps
```

The **Worst slack** block reports the four standard signoff metrics:

| Metric | Meaning |
|--------|---------|
| **WNS** (Worst Negative Slack) | The single most-negative setup slack across the whole run — the worst setup path. |
| **WHS** (Worst Hold Slack) | The single most-negative hold slack. |
| **TNS** (Total Negative Slack) | Sum of *all* negative setup slacks (`stats.total_setup_slack_ps` in the JSON). Captures the aggregate severity, not just the worst path. |
| **THS** (Total Hold Slack) | Sum of all negative hold slacks (`stats.total_hold_slack_ps`). |

TNS/THS reflect every observed violation regardless of the per-cycle
list cap, and are never optimistic: if the GPU event buffer overflows,
dropped events only make the true totals *more* negative.

The format is for human inspection — explicitly **not** a stable
parseable contract. Tools that need to script against the data should
use `--timing-report` JSON.

### Structured JSON Report (`--timing-report <path.json>`)

For CI integration and downstream tooling, pass `--timing-report <path>`
to get an end-of-run JSON document. The schema is versioned (Decision 0008's
stability contract: additive-only extensions, breaking changes bump
the major). Sample at `tests/timing_ir/sample_reports/two_violations.json`;
authoritative type definitions in `src/timing_report.rs`.

Top-level shape:

```json
{
  "schema_version": "1.5.0",
  "metadata": { "design": "...", "cycles_run": 1000, "clock_period_ps": 1000, "...": "..." },
  "stats": { "setup_violations": 5, "hold_violations": 0,
             "setup_ruled_out": 120, "hold_ruled_out": 0, "events_dropped": 0 },
  "violations": [
    { "cycle": 42, "kind": "setup", "word_id": 5, "site": "top/cpu/regs[7][bit 22] [word=5]",
      "arrival_ps": 900, "constraint_ps": 200, "slack_ps": -100 }
  ],
  "per_word": [
    { "word_id": 5, "site": "...", "setup_violations": 5, "hold_violations": 0,
      "worst_setup_slack_ps": -100, "worst_hold_slack_ps": null, "worst_arrival_ps": 900 }
  ],
  "worst_slack": {
    "setup": [ /* top-N most-negative slacks across the run */ ],
    "hold":  [ /* same shape */ ]
  }
}
```

`per_word` has a row for each flop that failed, sorted by total violation count desc,
then by word_id. Flops that share a state word have a row each, told apart by `site`.
`worst_slack.setup` / `.hold` are top-10 by closest-to-violation slack
(most negative first). Caveats:

- `setup_ruled_out` and `hold_ruled_out` count the reports that the cycle's values ruled out. Nothing else
  in the file includes them. `RUST_LOG=debug` logs each one.
- `worst_slack` only covers violations that happened. A failing flop that never
  captured a new value isn't in it.
- CUDA and HIP keep at most 1,024 events per run, and each event is one state
  word in one cycle. `stats.events_dropped` counts the rest.
- `--timing-report` works in `sim` and `cosim`, on every backend.
- The `violations` array is capped at 100,000 records by default
  (~8 MB JSON). Override or disable the cap with
  `--timing-report-max-violations <N>` (`0` = unbounded). Setup/hold
  totals, `events_dropped`, and `worst_slack` rankings always reflect
  every observed event; only the per-cycle list is bounded.
  `stats.violations_truncated` reports how many records were dropped
  because the cap was reached.

## Tracing Violations to Source Signals

The message names the flop, so start from its data pin. Use the
[netlist_graph tool](../scripts/netlist_graph/) to see the logic that feeds it. After
`uv sync --group dev`, `uv run netlist-graph` works from anywhere in the repo.

```bash
# Find the DFF data input driver chain
uv run netlist-graph drivers design.v "dff_name.D" -d 10

# Search for DFFs matching a pattern
uv run netlist-graph search design.v "dff_out*"
```

Discovered signal names can be passed directly into `jacquard sim --trace-signals <file>` / `jacquard cosim --trace-signals <file>` (one name per line) to surface them in the output VCD alongside top-level IO.

To see the failing path gate by gate, ask OpenSTA for it with the same netlist, SDF and constraints:

```tcl
report_checks -path_delay max -to dff_name/D -format full_clock_expanded
```

Use `-path_delay min` for hold. Jacquard's slack can be lower than OpenSTA's on paths through muxes and
XORs, and on any path if the timing IR is out of date. OpenSTA's is the one to trust.

## Common Scenarios

**Setup violations on many flops**: The clock period is probably too short. Check that
`--clock-period` matches your design.

**Setup violation on one flop**: One long path. Find it with OpenSTA as above.

**Hold violations everywhere**: Check that the timing data has the clock arrival at each flop. An SDF
converted without an SDC that defines the clock has none, and Jacquard then assumes that every flop
sees the clock at the same moment.

**A path that OpenSTA fails isn't reported**: The stimulus may never have made that flop capture a new
value, or never have sent a change down the slow path. Jacquard logs the number of failing flops when it
loads the timing, and the number of reports it ruled out when it ends.

**A late glitch isn't reported**: If the flop ends up with the value it had, there's no report, even if a
glitch could have reached it late.
