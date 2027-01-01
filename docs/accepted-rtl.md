# Accepted Behavioral RTL Surface

`jacquard sim` and `jacquard cosim` accept behavioral Verilog / SystemVerilog
directly — no separate synthesis step, no external toolchain. This page
describes what the on-ramp synthesizes, what it drops, and where the coverage
boundary lies.

**One-line summary:** the accepted surface is whatever **YoWASP Yosys** (with
the **yosys-slang** `read_slang` frontend) can synthesize to an aigpdk netlist.
Jacquard delegates the elaboration and synthesis; it does not implement a
Verilog front-end itself.

---

## Invoking the on-ramp

```sh
# Pass behavioral RTL directly — synthesis is transparent and cached:
jacquard sim design.v in.vcd out.vcd NUM_BLOCKS

# Cosim works the same way:
jacquard cosim design.v --config sim_config.json
```

`sim`/`cosim` classify the input file automatically:

| Input | Dispatch |
|---|---|
| Behavioral RTL (structural parse fails) | auto-synthesized via embedded Yosys → simulated |
| Gate-level netlist, built-in PDK (AIGPDK / SKY130 / GF180MCU) | simulated directly, no synthesis |
| Gate-level netlist, unrecognized cells | **error** directing you to `--cell-descriptor <path>` |

Override flags:
- `--rtl` — force the synthesis path (useful if detection misclassifies a file).
- `--netlist` — force direct gate-level loading, skip detection.
- `--emit-synth <path>` — also write the intermediate synthesized netlist for
  inspection or as a fixture.

The simulator always logs its decision:
```
design.v: behavioral RTL → synthesized [YoWASP Yosys, functional QoR] → <cache>
```

---

### Several files

Give a file list whose name ends in `.f` in place of the design:

```
jacquard sim chip.f in.vcd out.vcd NUM_BLOCKS
```

```
// chip.f
+incdir+include
+define+WIDTH=8
rtl/pkg.sv      // a package goes before the files that import it
rtl/top.sv
-F ip/uart.f    // another list
```

Paths are relative to the folder of the list they're in. `-I <folder>` and `-D <define>` also work. Anything else is an
error.

- If a define is given twice, the last one counts. Write a quote in one as `\"`.
- Headers are found beside the file that includes them and in the include folders, for a single RTL file too.
- An `` `include `` needs a name in quotes or `<>`. One made by a macro, as in `` `include `HEADER ``, is an error.

## Providing `yosys.wasm`

The synthesis engine requires `yosys.wasm` (the YoWASP Yosys WebAssembly
module). It is located in this order:

1. **`--yosys-wasm /path/to/yosys.wasm`** — CLI flag on `sim`/`cosim` (highest
   priority; overrides the env var and discovery).
2. **`JACQUARD_YOSYS_WASM=/path/to/yosys.wasm`** — environment variable.
3. **The pinned fork release** (the default): a sha256-verified wheel is
   downloaded from the `gpu-eda/yowasp-yosys` fork on first use and unpacked
   under `$XDG_CACHE_HOME/jacquard/wasm/<tag>`. Later runs reuse it offline. The
   [RTL on-ramp](architecture/rtl-onramp.md) reference explains why the fork is
   the default.

An installed `yowasp-yosys` Python package is no longer discovered. The on-ramp
needs the fork's patched abc, and a stock YoWASP wheel lacks it.

> **Overriding the wasm.** A `--yosys-wasm` or `JACQUARD_YOSYS_WASM` override
> should point at a build of the `gpu-eda/yowasp-yosys` fork. Newer upstream
> wheels also ship a wasm built with the WebAssembly exception-handling
> proposal, which the embedded `wasmtime` engine cannot load yet ("exception refs
> not supported").

> Released `jacquard` binaries are built with `--features synth` and include
> the Yosys WASM runtime. Source builds must add `--features synth` explicitly:
> `cargo build -r --features metal,synth --bin jacquard`.
>
> A binary built **without** `--features synth` gives an actionable error when
> handed behavioral RTL, pointing at the synth-enabled build path.

The compiled Yosys module is cached under `$XDG_CACHE_HOME/jacquard` by
content hash — only the first run of a given wasm pays the ~20 s cranelift
compile. The synthesized netlist is also cached keyed by (design source + synth
script + wasm), so repeat `sim` runs skip synthesis entirely.

---

## SystemVerilog frontend

The pinned fork wasm bundles
**yosys-slang** — a near-complete SystemVerilog-2017 elaborator. Jacquard
probes for `read_slang` at startup and uses it when present; it falls back
gracefully to Yosys's built-in `read_verilog -sv` for older wasm modules.

`read_slang` coverage is substantially broader than `read_verilog -sv`:
packages, interfaces, structs, enums, and most SV-2017 constructs are handled
by the slang elaborator before Yosys sees any RTL. If you observe a
"not supported" message, check whether it names `slang` or `read_verilog` — the
fallback has a narrower surface.

---

## Supported language subset

The following are synthesizable and produce correct simulation output:

**Verilog-2005 (synthesizable subset):**
- All combinational logic: `assign`, `always @(*)`, `always @(posedge/negedge)`
- Synchronous flip-flops (positive or negative edge)
- Synchronous reset DFFs (`if (rst) Q <= 0; else Q <= D;`)
- Asynchronous reset / set DFFs (async reset is supported; latches are not)
- Case and if/else chains
- Parameterized modules and `generate` blocks
- Inferred memories (mapped to `RAMGEM` by `memlib_yosys.txt` — see below)

**SystemVerilog-2017 (via yosys-slang `read_slang`):**
- Packages and package imports
- Interfaces (including modports)
- `always_ff`, `always_comb`
- `logic`, `enum`, `struct`, `union` (synthesizable forms)
- Parameters with complex types; advanced `generate` (`if`, `for`, `case`)
- Casting and type conversions (synthesizable)

This is **not** the narrow subset accepted by Yosys's built-in
`read_verilog -sv`; it is the slang elaborator's synthesizable coverage, which
tracks the SystemVerilog-2017 standard closely.

---

## Project-specific mappings

The synthesis script applies these project-specific transformations on top of
standard Yosys synthesis:

| RTL construct | Result | Notes |
|---|---|---|
| `$assert`, `$assume`, immediate `assert property` | `GEM_ASSERT` cell | Visible in simulation as assertion failures. One without a clock, as in `always_comb`, is checked at every clock edge, with the values from just before it, so the values after the run's last edge aren't checked. With `--xprop`, an assertion of an unknown value fails. `$cover` is silently dropped. |
| `$display`, `$write` (→ Yosys `$print`) | `GEM_DISPLAY` cells | The text goes to standard output. See [Messages](#messages). |
| Inferred synchronous memories | `$__RAMGEM_SYNC_` (RAMGEM) | Mapped via `aigpdk/memlib_yosys.txt`. |
| Other memories, such as those with an asynchronous read | Flops | A few seconds to synthesize for a register file, minutes for 4,096 words. Larger ones stop with an error. |

The techmap rules are in `aigpdk/gem_formal.v`. Pass
`--strip-assertions` (if available on your build) to use `chformal -remove` and
drop GEM_ASSERT cells instead, for a pure logic netlist.

### Messages

`sim` and `cosim` print each `$display` and `$write` in a block with a clock edge, as Verilog does.
With `--xprop`, unknown digits are `x`. Without it, they have a value, as flops do. Some forms
differ from Verilog:

| Form | Result |
|---|---|
| In `always_comb`, `initial`, or the branch of an asynchronous reset | Not printed, with a warning. |
| In the action of an assertion, as in `assert (ok) else $display("bad")` | Not printed. The assertion still counts as a failure. |
| `$time` with `%t` | In the time unit of the input VCD, or in picoseconds in `cosim`. |
| `$time` with `%d` | The same, where Verilog uses the module's time unit. Gives a warning. |
| `$time` with `%h` or `%b` | Synthesis doesn't finish. |
| `%m` | The top module's name, not the instance's. |
| A literal for `%s`, as in `$display("%s", "text")` | The literal is missing. |
| A width smaller than the type's, as in `%2d` for an `int` | Padded to the type's width, which is 11 characters. `%0d` isn't padded. |
| `%s` or `%c` of a value with zero bytes | The zero bytes are left out. Verilog prints spaces for `%s`. |
| An `if` with an unknown condition, with `--xprop` | Neither branch prints. Verilog runs the `else`. |
| `$displayb`, `$displayh`, `$displayo`, `$strobe`, `$monitor`, `$stime`, `$error`, `$finish`, `$stop` | Synthesis stops with an error. |

`--emit-synth out.gv` also writes
`out.display.json`, which holds the text. Keep the two together to simulate `out.gv`.

---

## Known limits

**Concurrent SVA → synthesizable checker synthesis is partial.** Turning
concurrent SystemVerilog Assertions (`property` / `sequence` bound to
`assert property` with a clock) into gate-level checkers is a Yosys formal-flow
capability — independent of slang's ability to *parse* SVA. This is tracked in
issues #106 and #107. Immediate assertions (`assert (cond)` inside procedural
blocks) synthesize correctly via the `GEM_ASSERT` mapping above.

**Testbench-only constructs are dropped.** Synthesis discards `#delay` timing
controls and most `initial` blocks (other than register initialization) without a
warning.

**Latches are not supported**, and neither are flops with an asynchronous reset to a value
that can change. Synthesis stops and lists each one with its source line.
To gate a clock, use an enable in the flop's block, or a `CKLNQD` cell.

---

## QoR note

YoWASP Yosys produces **functional-grade QoR** — correct results but not
optimized for GPU speed. Synthesis quality is the primary tuner of simulation
throughput (the AIG the GPU emulates is only as good as the mapping). For peak
performance, synthesize your design with a commercial synthesizer (DC) or a
native Yosys install, and point `jacquard sim` at the resulting gate-level
netlist directly. See `docs/synthesis-flow.md` for the performance path.

---

## Authoritative surface: empirical coverage (Phase 4)

This prose describes the *intended* surface. Because the accepted RTL surface is
whatever the embedded Yosys frontend synthesizes, the **authoritative** measure
is an empirical pass/fail coverage table driven through
[sv-tests](https://github.com/SymbiFlow/sv-tests) (or a curated subset) — a
Phase 4 follow-up tracked in `docs/plans/archive/rtl-onramp-sim-integration.md`. Until
that table exists, hand-claimed feature lists for a delegated frontend are
inherently approximate. Report gaps as bugs; they will be tracked in the
coverage table when it ships.

---

## See also

- [Getting Started](getting-started.md) — run bundled designs to verify your build first.
- [Synthesis Flow](synthesis-flow.md) — the performance path (DC / native Yosys, peak QoR).
- [Decision 0021](architecture/decisions/0021-behavioral-rtl-support.md) — the design decision behind the on-ramp.
- `docs/plans/archive/rtl-onramp-sim-integration.md` — implementation plan and Phase 4 roadmap.
