# Changelog

All notable changes to Jacquard are documented here.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and the project follows [Semantic Versioning](https://semver.org/) from
`v0.1.0` onward (pre-1.0 caveat: minor bumps may carry breaking changes;
the public contracts in `docs/release-process.md` follow stricter rules).

## [Unreleased]

### Added

- **RTL in several files.** `sim` and `cosim` take a file list (`chip.f`) in place of the design, with include
  folders, defines and other lists. Headers beside a single RTL file are found too, and errors in the RTL are
  named in Jacquard's own error. See `docs/accepted-rtl.md`.
- **`jacquard sim --backend cpu`.** Compiles a gate-level design to machine code and runs it
  on one CPU thread, with no GPU, compiler or partitioning. It skips logic whose inputs
  haven't changed, so it suits small or mostly idle designs. A cycle of Rocket takes 1.9 µs
  on an M2 while the core waits, and 71 µs while it runs Dhrystone. It supports `--xprop`, `--timed` and the timing
  reports. `NUM_BLOCKS` isn't needed. See Decision 0030.
- **`jacquard sim --backend cpu --threads N`.** Uses up to `N` threads for a busy design. The run starts on one, and divides the design
  once it knows which parts are busy. It stays on one thread if steps are short or the run ends soon, and goes back to one if
  several are slower. Outputs and reports are the same for any `N`. See Decision 0034.
- **`jacquard cosim --backend cpu`.** The same compiled backend, with every peripheral model that cosim
  has. The C64 tapeout runs at 0.7 µs per edge on an M4 Pro, about 25 times faster than on its GPU. It
  supports `--xprop` and the timing options, and refuses checkpoints and `reg_init`.
- **Timing reports from cosim.** `jacquard cosim` takes `--timing-report`, `--timing-summary` and
  `--timing-report-max-violations`, on every backend, with any source of delays. So setup and hold are checked in
  the cycles that a design runs with its peripherals. A path between two related clocks, or between a clock's
  two edges, has the time between those edges. Paths between unrelated clocks aren't checked.
- **Divided clocks are found in the netlist.** A clock that a flop makes no longer has to be in the config's `clocks`, and
  `sim` accepts designs with one. A clock made by a mux or other logic still needs an entry.
- **`cosim` compares its clocks with the SDC's.** `opensta-to-ir` records the SDC's clocks in the timing file (schema 0.4.0).
  `cosim` takes periods from there if the config has none, and stops if the two differ. To differ on purpose, use `overrides_sdc` in
  the clock's config entry, or `--override-sdc-period`. Overrides are listed in the log and in the timing report, whose schema is now
  1.5.0. Hold isn't checked on a clock that the SDC doesn't propagate. See Decision 0037.
- **Video frames from cosim.** `raster_sinks` in `sim_config.json` assembles frames from a
  design's pixel strobe, sync and data nets on the GPU. Each frame goes to a UNIX socket, a
  log of checksums, or both, and `scripts/raster_view.py` shows them live. Unlike a signal
  stream, a raster sink doesn't stop cosim from skipping edges. See `docs/raster-sinks.md`.
- **Cosim checkpoints.** `jacquard cosim --checkpoint-out <PATH>` with
  `--checkpoint-at <EDGE>` or `--checkpoint-every <N>` saves the full simulation
  state, and `--restore <PATH>` resumes from it with edge numbering and VCD
  timestamps continuing. A resumed run's VCD matches an uninterrupted run's from
  the checkpoint edge on. On a resumed run, `--max-clock-edges` is the absolute
  edge to stop at. See `docs/checkpoints.md`.

- **Out-of-date timing IR files can be refreshed.** `opensta-to-ir` now records the inputs of each
  conversion, and `opensta-to-ir --refresh <file>` runs it again. It leaves the file alone if an input
  is missing or has changed. Older files have no record, so convert those once more by hand.

- **The same timing options in `sim`, `cosim` and `dump-paths`.** `cosim` now takes `--sdf`, `--liberty`, `--corner` and `--timed`. All three take `--sdc`,
  which gives `--sdf` its clocks and clock arrivals, and `--override-sdc-period`. See Decision 0038.

### Performance

- **The CPU backend adapts to busy designs.** It counts which parts of the design run together, then compiles
  the busy ones again as larger pieces. On an M4 Pro, LogikBench's `fft` goes from 43 to 25 µs per cycle once
  that is done, and `sha256` from 5.8 to 4.1. Compiling again takes under 0.1 s on those designs. Mostly idle
  designs run as before.
- **Runs without timing or X-propagation no longer pay for them.** The simulation kernel is now
  compiled without that work when a run doesn't use it. Per cycle, Rocket goes from 17.4 to 11.7 µs
  and NVDLA from 17.8 to 13.1 on an RTX 5060 Ti. The C64 tapeout's cosim goes from 24.6 to 19.7 µs
  per edge on an M4 Pro. Results are the same. See Decision 0029.
- **Metal cosim runs its peripheral models and edge setup in one dispatch.** On the C64 tapeout this
  takes a run with a raster sink from about 20.1 to 18.7 µs per edge on an M4 Pro, and from 35.9 to
  34.7 on an M2. A small design with two UARTs goes from 14.6 to 11.3 on the M4 Pro. Results are the
  same. See Decision 0026.
- **Cosim skips edges that change no flop.** In a design whose flops all use one clock
  edge, cosim now evaluates only the logic behind the memory pins on the other one. It
  works this out from the netlist, logs what it skips or why it can't, and gives the same
  results. On the C64 tapeout on an M2 it takes a run from 99.1 to 59.2 µs per edge. Runs
  with a VCD, signal stream, UART or bus trace still evaluate every edge.
  `--no-edge-skipping` turns it off. See Decision 0028.
- **Fewer, cheaper dispatches per cosim edge on Metal.** A batch now encodes all
  its dispatches into one compute encoder, skips `gpu_io_step` when no UART,
  Wishbone trace or bus trace is configured, and copies the per-edge VCD snapshot
  with a compute kernel instead of a blit. On the C64 tapeout on an M4 Pro this
  takes a run with the video tap from about 59 to 35 µs per edge, and one without
  a snapshot consumer from about 39 to 35. Output is byte-identical.

### Fixed

- **A latch in the RTL stops the run with an error that names it**, and so does a flop with an asynchronous reset
  to a value that isn't constant. Before, `sim` and `cosim` could run the design with the new value one step late.
- **With `--xprop`, an assertion of an unknown value fails, as in Verilog.** Before, `sim` used whatever bit stood for it.
- **`cosim` checks the design's assertions, and prints its `$display` messages.** It ignored both, so a run with a
  failing assertion passed. Now it ends with `SIMULATION: FAILED` and a non-zero exit code.
- **`$display` and `$write` print their text when `sim` simulates RTL directly.** Before, they printed only a
  cell number. Values of any width are printed, `--xprop` shows unknown digits as `x`, and the order within
  a block is kept. `docs/accepted-rtl.md` lists the forms that differ from Verilog.
- **Clock arrivals at flops on falling edges.** `opensta-to-ir` counted the time at which the clock falls as
  part of its tree's delay, so a path between a rising and a falling edge could be wrong by half a period.
  Timing files from version 0.3.1 are right. `opensta-to-ir --refresh` replaces an older one.
- **`cosim --clock-period` now sets the speed of the clock.** It only changed the UART's baud and the slacks, so
  UART input ran at the wrong rate, and short periods crashed. With a `clocks` list, one of the clocks must
  have that period. If that isn't the first clock, the first keeps its own.
- **A cosim config with no clock period now holds reset.** The clock ran at 40 ns, but the reset and UARTs assumed
  1 ns, so the reset lasted no time.
- **Netlists with `signed` ports or wires are accepted.** Yosys writes them for designs that use signed ports.
- **`sim` misread vector inputs that were written without their leading zeros.** VCD writers may drop them, and
  Icarus Verilog does, so `b101` for a 16-bit input set its top three bits and left the rest as they were.
  Results could be wrong, with no warning. Rerun anything that used a VCD like that.
- **`sim` shows the right value of an output that depends directly on an input.** With no flop between them, the output
  took the input's next value early, and a change between clock edges was shown at the edge before. The output VCD now
  has those changes at their own times. (#348)
- **Late outputs on the GPU backends.** An output port wired straight to a memory's read data, or to the input of a flop on
  another clock, was wrong: it changed only when that memory or flop did. (#342)
- **RTL with memories, `assert` or `$display` now synthesizes.** The built-in synthesis stopped with an internal Yosys
  error. A memory with an asynchronous read becomes flops, up to 4,096 words. `$display` still prints the cell's number
  instead of its text.
- **Registers and memories in RTL start with their initial values.** They started at 0.
- **Assertions on a falling clock edge, or without a clock, are checked.** So is `$display` on a falling edge. They were
  checked on the wrong edge, or never. Synthesize again any netlist that was made with `aigpdk/gem_formal.v`.
- **Several built-in syntheses can run at once.** They shared temporary files, so some failed.
- **`sim` drove only one of several inputs that share a code in the VCD.** Writers can give ports one code when
  they carry the same signal.
- **`sim --inputs-at-edge old` replays recordings whose inputs change with the clock.** `sim` takes an
  input's new value when it changes at the same time as a clock edge. If the recorded inputs came from
  flops, the design then sees them a cycle early: Rocket's outputs in `benchmarks/dataset` went wrong late
  in the run. The default is still the new value, now with a warning.
- **`sim` shows the results of the last clock edge.** The output VCD stopped one edge early. `--max-clock-edges` still
  ends a run as before. (#235)
- **Rising and falling delays are told apart.** Each path used to take the slower edge of every gate,
  so long paths looked slower than they are. On the MCU SoC at 25 ns, Jacquard now fails the same 75
  flops as OpenSTA instead of about 1,280, and its boot reports 1,819 setup violations instead of
  27,989 ([#256](https://github.com/gpu-eda/Jacquard/issues/256)). This needs a timing IR file from
  this version, whose schema is 0.3.0. Older files still load, with a warning. See Decision 0032.
- **Timed cosim VCDs keep their timestamps in order.** A change that settled after the next clock
  edge used to be written after that edge's changes, which made the file invalid.
- **Setup violations on long paths are reported.** The kernel forgot arrival times at every
  boomerang stage, so a 30 ns path passed a 25 ns clock
  ([#281](https://github.com/gpu-eda/Jacquard/issues/281)). The host now computes arrival times and
  slack for every flop, once, from cell arcs, wire delays and clock arrivals. On two real designs no
  flop gets more slack than OpenSTA gives it, except on paths between rising-edge and falling-edge
  flops. See Decision 0031 and `docs/timing-simulation.md`.
- **Timing IR files for large designs load.** A file with more than a million tables, about 2.6 times
  the MCU SoC's, was rejected as invalid.
- **Hold checks use the earliest arrival.** They used the latest one, which hid violations. Paths
  that start at an input are no longer checked, because nothing says when the input changes.
- **`opensta-to-ir` writes true minimum delays and clock arrivals.** It took the largest of the
  minimum delays, wrote 0 ps for a missing rise or fall, and gave the latest clock arrival from the
  clock's other edge. Convert your SDF again: timing
  from an older file can report many false violations, so `jacquard` warns about one.
- **Timed runs of AIGPDK netlists no longer need the source tree.** `jacquard` looked for
  `aigpdk.lib` in the folder it was built from, so a downloaded binary stopped with "Failed to
  load default AIGPDK library". The library is now part of the binary.
- **`sim` no longer misses assertion failures and `$display` messages.** It read each
  condition one bit away from where the GPU wrote it, so an assertion could fail
  silently, or a message go missing. An output that was also a `$display` argument
  had wrong values in the VCD.
- **CUDA and HIP `sim` report events as Metal does.** Messages and assertion failures now come
  in cycle order, `$finish` ends the report, and the total has the same wording. Before, all
  messages came first, and events after a `$finish` were still reported.
- **Clocks missing from `clocks[]` are reported.** Cosim now warns that such a clock never
  ticks. Before, it said nothing, or stopped with an index error, depending on the order of
  the clocks in the netlist.

### Changed

- **Removed: `sim --enable-timing`, `--timing-clock-period` and `--timing-report-violations`, `dump-paths --level-split`, and the
  `timing_analysis` program.** They used a second timing calculation, which ignored the timing file. Use `jacquard dump-paths` for the worst
  paths, with `--json` in place of `timing_analysis --format json`, and `--timing-summary` for the violations of a run. For one release, the removed
  options stop with an error that says what to use. See Decision 0038.
- **Removed: `--timing-corner`, `--sdf-corner` and `--sdf-debug`.** `--corner` now picks the corner of the timing file as well as the library's. A timing
  file with several corners needs it, where `sim` used to take the first. `--sdf-corner` never had an effect: setup uses the latest of an SDF's three
  values, and hold the earliest. The debug log names the first five cells without delays.
- **`cosim` needs `--timed` for arrival times in the output VCD.** It used to add them whenever it had a timing file.
- **`sim` and `dump-paths` stop if `--clock-period` matches none of the SDC's clocks.** `sim` only warned. To differ on purpose, add
  `--override-sdc-period`, which the timing report lists.
- **A timing file that can't be read stops the run.** `sim` and `cosim` used to go on without it.
- **Dividing a small or uneven design no longer aborts now and then.** mt-kahypar could stop with a failed `is_heap` assertion, with CPU threads or with
  several partitions on a GPU.
- **An SDF of another design stops the run.** `--sdf` and `opensta-to-ir` used the library's delays and said nothing. If the SDF fits only in part, the log
  now has OpenSTA's warnings and how many delays it gave. If OpenSTA fails, the error shows why.
- **`--sdf` finds the top module in the netlist.** It used the file's name, so without `--top-module` most conversions failed, and all from RTL.
- **Results on the GPU in Ryzen 7000 and 9000 processors are no longer wrong now and then.** It loses writes when it's idle for about 300 µs.
  Jacquard now sets `AMD_OPT_FLUSH=0` when it finds one.
- **`--liberty` overrides the built-in cell data.** For SKY130, GF180MCU and SG13G2 it was ignored, so those runs now give other numbers. Cells that the file
  lacks still use the built-in data, with a warning that names them.
- **`--liberty` uses the file's time unit.** It took every value as picoseconds, so a library in nanoseconds, as most are, gave delays near 0.
- **A damaged `--liberty` file stops the run.** A file that was cut short gave the cells before the cut, and a value that isn't a number became 0 ps.
- **`cosim --gpu-profile` refuses `--output-vcd`,** which it never wrote.
- **`dump-paths` reads the timing file.** It ignored `--timing-ir` and `--sdf`, and used library delays instead. It now has the same slacks as
  `sim`'s timing reports, lists every cell and wire on the worst setup and hold paths, and has a `--json` option. The text it prints is different.
- **Clock periods have no defaults.** `sim` used 25,000 ps for timing checks, `cosim` 40,000 ps, and `dump-paths`, `timing_analysis`
  and `--timing-clock-period` 1,000 ps. Without a period, results looked real but weren't. Each now stops and says how to give one. `sim`
  without timing doesn't need one.
- **`sim --timing-report` and `--timing-summary` need a source of delays.** Without one, `sim` now stops with an
  error, as it does for `--timed`. Before, it wrote an empty report on Metal, and none on CUDA or HIP.
- **`jacquard sim` is faster on Metal.** Up to 8 cycles are now in flight at once, so the CPU and GPU no
  longer wait for each other on every cycle. On an M4 Pro, Rocket went from 123 to 25 µs per cycle.
- **Violations name the flop that failed.** Each failing flop gets its own message and its own
  `per_word` row in `--timing-report`, whose schema is now 1.3.0. A flop is reported when it captures
  a value that differs from the one it held. Expect different counts from before.
- **`sim` drops timing reports that the cycle's values rule out.** A flop with a slow path used to be
  reported whenever it captured a new value, even if the value came another way. Now the change has to have
  been able to come down that path in that cycle. The MCU SoC's boot goes from 1,819 reports at 25 ns to none.
  `--timing-report` counts what was dropped in `setup_ruled_out` and `hold_ruled_out`, and its schema is
  now 1.4.0. See Decision 0033.
- **`sim --clock-period <ps>` sets the period for setup checks.** It was fixed at 25 ns. Without a source of
  delays it's now an error, because it has no effect.
- **In `--timed` output, a flop's output changes at its clock-to-Q.** It used to change at the arrival
  of the path into the flop. Timed cosim VCDs now work on every backend.
- **Divided clocks take their edges from the divider flop in cosim.** A `clocks[]`
  entry with a `net` used to run on the scheduler, half a parent cycle late and, for
  some reset lengths, on the wrong parent edge. Its edges now come from the flop that
  drives the net, so they follow the design's reset. Signals crossing between the clock
  and its parent take the value from before the shared edge, as on a chip that meets
  hold timing, so results change for designs with such crossings. The clock no longer
  runs while its divider is held in reset. Setting `phase_offset_ps` or `jitter_ps` on
  such a clock is now an error, and `--xprop` stops if the divider is still unknown when
  reset ends. `reg_init` now also reaches flops that have an async set or reset. A net that no flop drives stays on the scheduler, with a warning. See
  Decision 0027.
- **The cosim perf report times the snapshot drain.** The summary gains
  `Signal-stream taps` and `Snapshot drain (CPU)` lines, and
  `--cosim-perf-json` gains `snapshot_drain_us_per_edge`,
  `snapshot_taps_us_per_edge` and `stimulus_vcd_us_per_edge`. Tap time now counts
  toward `total_us_per_edge`. See `docs/cosim-perf-report.md`.
- **One source for the QSPI memory model.** The flash and PSRAM state machine
  lives in `csrc/peripherals/qspi_memory.h`, which the Metal kernel, the CUDA/HIP
  kernel and the host model all include, instead of three hand-kept copies
  ([#243](https://github.com/gpu-eda/Jacquard/issues/243)). GPU output is
  unchanged. A randomized differential test against a separately written
  protocol reference runs under `cargo test --lib`.
- **The CPU backend's QSPI memory now matches the GPU through reset.** It used
  to leave the model's clock and chip-select history untouched while in reset,
  so a reset released with SCK high, or asserted mid-transaction, could differ
  from the GPU. Its flash diagnostics now report the real FSM state, and an
  unknown command shows up as the end-of-run warning instead of a stderr line
  per occurrence.

### Fixed

- **Partitioning is deterministic.** The same design and settings now give the same
  partitions on every run, so benchmark runs are comparable (#127). mt-kahypar uses its
  `Deterministic` preset, and the merge step picks the best-ranked merge instead of
  whichever trial finishes first.

### Documentation

- **Measured benchmarks.** CI times Rocket against `main` on every pull request and against Verilator after
  every merge, and `docs/benchmarks.md` shows the results. They replace the README's claim of a 5-40X speedup.
  Rocket is timed twice: idle, and running Dhrystone.
- **A logo.** A 4×4 weave carrying an and-inverter graph: two ANDs and two NOTs,
  one per row and one per column. Warp threads pass under the weft and hop where
  they cross, except where one taps a gate's second leg; madder is reserved for
  the logic, being the only part that computes. It sits at the top of the README
  and the docs, and its unit cell — one warp, one weft, one gate — is the docs
  favicon.

## [0.3.0] - 2026-07-15

The headline change is the RTL on-ramp. `jacquard sim` and `cosim` now take
behavioral Verilog and SystemVerilog directly, synthesizing to gates and
caching the result behind the scenes, so you no longer run synthesis yourself
before simulating.

Standard-cell handling moved inside the binary. It carries generated cell
descriptors now instead of reading vendored PDK files at simulation time, which
is what lets SKY130 and IHP SG13G2 work with no setup; a proprietary library
needs only `--cell-descriptor`, no Jacquard rebuild.

Cosim grew in two directions. The SPI-flash peripheral takes a list of devices
and gained a writable RAM mode, so you can model a chip whose main memory is
external QSPI PSRAM, on Metal, CUDA, or HIP. And two new tools show what the GPU
does during a run: a per-edge timing report built from device timestamps, and
Xcode `.gputrace` capture for reading individual dispatches.

One thing to know before you upgrade: **cosim output-VCD timestamps change in
this release.** They were stretched by the number of clock edges per period —
2x for a single clock — so an output VCD never lined up with the stimulus VCD
from the same run. Both now sit on the scheduler's own time grid. Times within a
run were self-consistent before, so relative measurements were fine, but
anything reading absolute times out of a cosim output VCD will read different
numbers. Waveforms that used to drift apart when overlaid now line up.

A design with SRAM that gets level-split also used to abort, or worse, silently
read the wrong memory. That's fixed.

### Added
- **Behavioral-RTL on-ramp (ADR 0021).** `jacquard sim` and `cosim` accept
  behavioral Verilog / SystemVerilog directly, synthesizing to gates through an
  embedded YoWASP Yosys (the `yosys-slang` frontend) run in-process via
  `wasmtime`. Release binaries include it under the `synth` feature;
  `--yosys-wasm <PATH>` overrides the bundled build. See `docs/accepted-rtl.md`.
- **Cell-model IR descriptors (ADR 0019).** Standard-cell libraries are read as
  generated JSON descriptors (pin directions, combinational AIG, sequential
  roles, timing), produced from Liberty by the `liberty-to-cellir` converter and
  embedded at build time. SKY130 arrives through a `.lib.json` reader; IHP
  SG13G2 is a new built-in PDK with no per-PDK Rust; proprietary libraries run
  from `--cell-descriptor` with no Jacquard build. The runtime no longer reads
  vendored PDK files at simulation time, and the `PdkVariant` enum, per-PDK
  stdcell classifiers, and `build.rs` pin-table generation are gone. See
  `docs/adding-a-pdk.md`.
- **Plural QSPI memory + writable PSRAM (ADR 0013).** The SPI-flash peripheral
  takes a list now, `qspi_memory: Vec<QspiMemoryConfig>`, with N independent
  instances (the old `flash` key folds into instance 0), N-instance GPU kernels
  on Metal, CUDA, and HIP with separate backing stores, and an opt-in writable
  QSPI-PSRAM mode (APS6404L-class: enter-QPI, quad-write, quad-read). This is
  what post-PnR cosim of a chip with external QSPI PSRAM as main RAM needs.
  Leave the new options unset and you get byte-for-byte the old read-only flash.
- **Derived (on-die divided) clocks in cosim.** A `clocks[]` entry can now name
  an internal net instead of a GPIO, declaring it a division of another clock:
  `{ "net": "clkdiv", "derived_from": "clk", "divide_by": 2 }`. Cosim cuts the
  divider flop out of the clock cones downstream of that net and drives the net
  as a commensurable divided domain, the same idea as an STA
  `create_generated_clock`. Designs whose logic runs off an on-die divider used
  to abort in the AIG clock tracer, which rejects a multi-input sequential cell
  on a clock path; they now simulate. The divider flop still builds as ordinary
  logic, so the net's observable value is unchanged, and a design that declares
  no derived clock behaves exactly as before. (#185)
- **GPU frame capture (Metal).** `JACQUARD_GPU_CAPTURE=<path>` (with
  `METAL_CAPTURE_ENABLED=1`) wraps an `MTLCaptureManager` scope around a bounded
  window of cosim batches and writes an Xcode `.gputrace` for per-dispatch
  inspection. `JACQUARD_GPU_CAPTURE_SKIP` / `_BATCHES` pick the window. See
  `docs/gpu-capture.md`. (#174)
- **Cosim perf report.** `jacquard cosim` prints a per-edge CPU/GPU timing
  breakdown, taking GPU-execution time from device timestamps (Metal
  `GPUStartTime`/`GPUEndTime`) rather than a full GPU trace, which distorts a
  workload of thousands of tiny dispatches per batch. `--cosim-perf-json <PATH>`
  writes it as JSON for CI. See `docs/cosim-perf-report.md`. (#175)
- **RTL-source provenance.** `sverilogparse` captures `(* src *)` attributes and
  carries them through the netlist and AIG; `jacquard xsources` reports the RTL
  source location of each X-source.
- **TNS / THS timing metrics** in `--timing-summary` and `--timing-report`. Next
  to the worst-single-slack WNS/WHS, the report now carries Total Negative Slack
  and Total Hold Slack, the sum of every negative setup and hold slack across
  the run (`stats.total_setup_slack_ps` / `stats.total_hold_slack_ps`). The JSON
  schema takes an additive bump to `1.2.0`; older reports still parse via
  `#[serde(default)]`. Salvaged from #17. (#9)
- **`JACQUARD_VENDOR_DIR`** overrides the vendored-PDK root.

### Changed

- **`jacquard build` folded into `sim`/`cosim`.** The standalone `build`
  subcommand is gone; behavioral RTL is synthesized on the fly by
  `sim`/`cosim`.

### Fixed

- **Cosim output-VCD timestamps were stretched by the edges-per-period factor
  (2x for a single clock).** `--output-vcd` timed each event at
  `edge_tick * clock_period_ps`, but `edge_tick` counts scheduler *edges*, so a
  40-edge run of a 40000ps design ended at 1540000ps instead of 780000ps. The
  matching `--stimulus-vcd` was always on the correct axis, so the two disagreed
  and overlaying them in a viewer drifted them apart. Output events are now
  stamped on the scheduler's own grid (`edge_tick * gcd_ps`), the axis the
  stimulus already used. **If you parse absolute times out of a cosim output VCD,
  they change with this release**; times within a run were self-consistent
  before, so relative measurements were unaffected. The committed fixture goldens
  are regenerated accordingly. (#195)
- **A design with SRAM that was level-split read the wrong backing storage, or
  panicked.** The SRAM storage-offset walk indexed the original AIG's memories
  using an index from the *current stage's* endpoint space. The two only agree
  when staging is the identity, which is why no existing fixture caught it: none
  of them stage. Split a design with SRAM (`--level-split`, or any design large
  enough to stage on its own) and the index either ran off the end and panicked,
  or — worse — landed on a valid but wrong offset and quietly read another
  memory's contents. Staged indices are now translated before use. (#186)

## [0.2.4] - 2026-06-26

Documentation, tooling, and submodule-hygiene release — no change to the
simulation binary's behaviour.

### Added

- **`scripts/check_doc_links.py`** plus a CI step that validates documentation
  links against the *rendered* mdBook page set, failing on links to pages
  absent from `SUMMARY.md` (which 404 on the published site). Replaces the
  previous file-existence-only check that missed this class of breakage.

### Changed

- Migrated the `eda-infra-rs` and benchmark `dataset` submodules from the
  `ChipFlow` org to `gpu-eda` forks. `eda-infra-rs` was rebased onto its
  upstream (`gzz2000/eda-infra-rs`), picking up the upstream license-string
  fix; the integration patches (Metal + HIP backends, ANSI-port and unary-NOT
  parser support) now ride a `jacquard-integration` branch. The parser fixes
  were also submitted upstream.

### Documentation

- Fixed published-site 404s by adding orphaned pages to the mdBook
  `SUMMARY.md` (project scope, timing correctness/validation, selective
  X-propagation, X-debugging, release process, cosim backend-portability and
  its phase plans, the JTAG debug server, netlist-graph xroots).
- Corrected stale "cosim is Metal-only" claims — cosim is now backend-portable
  (Metal/CUDA/HIP plus a CPU fallback) — and refreshed the Post-Phase-0
  roadmap status line.
- Removed the notional `GF130` commercial-PDK codename across the docs.
- Refreshed the docs index (cosim Quick Reference; Known Issues now link to
  GitHub; pruned Future Documentation Needs) and pointed the README's doc
  links at the published mdBook.
- Fixed the ADR 0011 `#80`→`#103` multi-SRAM cross-reference; folded the
  shipped cosim / CUDA-HIP timing implementation-plan docs into an ADR 0017
  amendment; repointed in-book links to repo files (CHANGELOG, tests,
  packaging) at GitHub URLs.

## [0.2.3] - 2026-06-25

Documentation release — no functional change to the binary.

### Documentation

- Reworked the README getting-started flow: an inline
  `brew install gpu-eda/homebrew-tap/jacquard` one-liner, the timing-feature
  status table moved into the generated docs, and stale `ChipFlow` /
  `chipflow.github.io` references corrected to `gpu-eda`.
- **Clarified the latch limitation** across the book: a raw latch left in the
  logic is unsupported, but **clock gating** (the `CKLNQD` integrated
  clock-gating cell) and **latch-based register-file / memory** (mapped to RAM
  via the memory-synthesis step) are supported, and asynchronous set/reset on
  flip-flops is fine — "async reset" was never the restriction.
- Corrected stale timing-feature status: CUDA + HIP `sim` now route setup/hold
  violations (`--timing-report`, symbolic messages); multi-corner timing IR is
  available via `--timing-corner`.
- ADR convention: a *refinement* to a decision is now recorded as a dated
  in-place **Amendment** (original decision preserved below it), reserving
  superseding ADRs for full reversals. ADR 0014's "no latches" constraint is
  amended accordingly (clock gating + latch-based memory are supported).

### Changed

- CI: `validate-install` authenticates cargo-binstall's GitHub API calls so the
  binstall channel check no longer hits the unauthenticated rate limit.

## [0.2.2] - 2026-06-25

### Fixed

- **Prebuilt macOS install channels worked only with Homebrew LLVM present**
  (caught by the new staging-validation pipeline). Two defects in the v0.2.1
  artifact: (1) `cargo binstall` failed because the tarball omitted
  `timing_analysis`, a non-optional `jacquard`-package bin — it now ships in
  the tarball (and the Homebrew formula installs it); (2) the binary links
  Homebrew LLVM's `libc++`/`libomp`, so it failed to launch on machines
  without LLVM — the Homebrew formula now `depends_on "llvm"`, and the
  binstall/raw-tarball LLVM runtime prerequisite is documented in
  `docs/installation.md`.

### Added

- **Staging install-validation pipeline** for release candidates. Tagging a
  SemVer pre-release (`vX.Y.Z-rc.N`) now publishes a GitHub *prerelease*
  (never "Latest"), and a new **Validate install (staging)** workflow
  (`validate-install.yml`, `workflow_dispatch`) runs the documented end-user
  install commands against that prerelease asset — `cargo binstall` (compile
  fallback disabled, so a missing/misnamed asset fails hard) and
  `brew install` (the formula repointed at the prerelease tarball, installed
  from a throwaway local tap). A green run is the promotion gate. See
  `docs/release-process.md` § Staging validation.

### Changed

- **Unified the first-party Rust crate versions.** `jacquard`,
  `opensta-to-ir`, and `timing-ir` ship together in one release tarball
  and now carry a single shared version (the two helper crates move
  `0.1.0` → `0.2.1` to match `jacquard`; both are `publish = false`, so no
  external version contract changes). A new `scripts/bump_version.py` is
  the single source of truth — `bump_version.py <X.Y.Z>` sets all three,
  and `release.yml` runs `bump_version.py --check <tag>` as a verify-guard
  that aborts a release if the tag and crate versions disagree.
  `netlist-graph` continues to version independently.

## [0.2.1] - 2026-06-23

Distribution fixes — the first release whose `release.yml` produces an
attached, working Metal binary. v0.1.0 and v0.2.0 shipped with no binary
asset (the publish step invoked `gh`, which is not on PATH on the macOS
runner) and a `sim` kernel that loaded its Metal library from a build-tree
path, breaking relocated binaries.

### Added

- **User-acceptance smoke gate** (`scripts/ci/user_acceptance_smoke.sh`):
  a shared post-install verification (`--version`, `sim`, `cosim`
  apb_trace per `docs/installation.md` § Verify) that now gates the
  release-workflow publish step. The missing `sim` coverage is what let
  v0.2.0 ship a broken binary.
- **`user-acceptance.yml`** standalone `workflow_dispatch`: build → install
  to a clean directory → run the smoke script against the relocated binary.
- **TestPyPI publish job** in `publish-netlist-graph.yml` (`workflow_dispatch`,
  environment `testpypi`) to validate the OIDC trusted-publisher wiring
  before the real PyPI tag.

### Changed

- `docs/installation.md`: `cargo binstall jacquard` →
  `cargo binstall --git …`. `jacquard` is not on crates.io (the vendored
  `eda-infra-rs` fork has diverged from its declared versions), so the
  `--git` form is required.
- `crates/timing-ir/Cargo.toml` repository URL → `gpu-eda`.
- `docs/plans/archive/distribution.md`: added Phase 7 (eda-infra-rs upstreaming).

### Fixed

- **Release publish now attaches the binary**: switched from `gh release
  create` to `softprops/action-gh-release` (token API, no `gh` dependency).
- **Relocatable `sim` Metal binary**: the `sim` Metal kernel is now embedded
  via `include_bytes!` instead of being read from a build-tree path, so the
  shipped binary works when installed outside the build tree.

## [0.2.0] - 2026-06-23

### Added

- **Interactive JTAG debug server (`--jtag-server`)** (#124). `jacquard cosim
  --jtag-server <PORT>` opens a live `remote_bitbang` JTAG socket alongside the
  running GPU co-simulation, so an external debugger (OpenOCD, then gdb on top)
  can attach and drive the design's RISC-V Debug Module — halt/resume/step,
  read/write GPRs/CSRs/PC/memory, and `load` firmware — in lock-step with each
  debug transaction. The interactive sibling of `--jtag-replay` (recorded
  streams). Adds `--jtag-reconnect` (re-accept a debugger without restarting
  cosim) and a `jacquard jtag-openocd-config` helper that emits the matching
  `openocd.cfg`. Host-side only (no kernel changes); the CI gate is a real
  OpenOCD attach. See `docs/jtag-debug.md`.
- **`reg_init` register value-injection for cosim** (#108). A new
  `reg_init` array in the testbench JSON deposits a definite value into
  chosen registers at tick 0 with `$deposit` semantics — the seed clears
  the power-up X-mask, then the design's own logic drives the register
  normally (NOT `force`, which would pin a CDC crossing register and write
  zeros across the handshake). Each entry is `{ "name", "value", "width" }`;
  a multi-bit register resolves `name[0]`..`name[width-1]` independently.
  This is the register sibling of `sram_init` and the fix path for
  X-poisoned unreset CDC launch registers (#102): depositing on the launch
  flops lets X-aware cosim of debug-loaded firmware proceed. Composes with
  the x-assert detection work (#106). Regression: `tests/xprop_cosim/`
  `reg-init` mode (cosim A/B — deposit clears the X that `xprop` mode
  requires to persist).

### Fixed

- **cosim on SRAM-less designs** no longer panics. A design with zero SRAM
  produced a nil `MTLBuffer` (`new_buffer(0)`) whose `.contents()` is null;
  the SRAM data buffer is now sized to `max(1)` word (matching the X-mask
  shadow buffer), so pure-logic designs run under `jacquard cosim`.
- **`bi_24t` bidirectional pad core read-back** (#96). The AIG modelled a
  bidir pad's core read as `Y = PAD` always, so a design that drives a pad
  and reads it back in the same path read the *external* PAD net instead of
  its own drive `A` — wrong in two-state (reads the external stim/0) and
  conservatively-X under `--xprop` (the external pad is an undriven input).
  `AIG::from_netlistdb` now builds the tristate read-back combinationally as
  `Y = OE ? A : external`: on `OE=1` the core reads its own drive `A`
  (X-exact — known whenever `A` is), on `OE=0` it reads the external net.
  `in_c`/`in_s` input pads are unchanged. See ADR 0016. Unit test:
  `aig::gf180mcu_chip_top_tests::bi_24t_models_tristate_readback`.
- **Empty-partition flatten panic** (#128). A partition with zero boomerang
  stages — which mt-kahypar can emit at high partition counts (finer
  partitioning or a large `--num-blocks`) — panicked in
  `FlattenedScriptV1::from` ("index out of bounds: len is 0"). Such partitions
  do no work and are now dropped before flattening.

## [0.1.0] - 2026-06-04

First numbered release. Metal (macOS/Apple Silicon) is the shipped
distribution target; CUDA and HIP remain source-build until their CI
runners land (ADR 0018).

### Added

- **X-source debugging: `jacquard xsources` + `netlist-graph xroots`**
  (#98). A two-command workflow to answer "why does signal S read X under
  `cosim --xprop`?" as a static query instead of a trace→guess→re-run loop.
  `jacquard xsources <netlist> --config c.json -o xsources.json` statically
  enumerates every X-source — unreset/reset DFF Q outputs, SRAM read ports,
  and (with `--config`) undriven primary inputs — as a schema-versioned JSON
  manifest, names resolved through netlistdb (no GPU required).
  `netlist-graph xroots <netlist> <signal> --xsources xsources.json` then
  reverse-reachability-walks the signal's cone (through DFF data pins,
  skipping clock/reset), intersects with the manifest, and reports the nearest
  X-source frontier classified by kind; `--emit-trace` writes a
  `--trace-signals` list for a confirming `--xprop` run. DFF/SRAM sources
  resolve by driving-cell instance, so jacquard's net-name canonicalisation
  doesn't break the round-trip. Full guide: `docs/x-debugging.md`. The cosim
  GPIO-index parser (`parse_gpio_index`) is now shared with the `xsources`
  driven-set computation so the two stay consistent.

- **Multi-corner support** (WS2.4, commits `5822343` / `530bb36` /
  `59fde04`). `opensta-to-ir` accepts `--liberty NAME=PATH` to attach
  Liberty files to named PVT corners (bare paths still go to a
  "default" corner). The Tcl driver runs `define_corners` + per-scene
  `read_liberty -corner`, emits one record per (key, corner), and the
  Rust builder dedupes them into IR records carrying
  multi-`TimingValue` vectors. Consumer side: new `--timing-corner
  <NAME>` flag on `jacquard sim` selects the corner index from
  `ir.corners()` at load time; defaults to corner 0 when unset. Single-
  corner data continues to work unchanged.
- **`--timing-report <path.json>`** end-of-run structured timing report
  (commit `58a7a04`). Schema-versioned (`schema_version = "1.0.0"`,
  additive-only per ADR 0008's stability contract). Contains per-cycle
  violation list, per-word aggregates, top-10 worst-slack rankings per
  kind, run metadata, and aggregate stats. Sample fixture at
  `tests/timing_ir/sample_reports/two_violations.json`. Schema and
  consumer guide live in `src/timing_report.rs` and
  `docs/timing-violations.md`.
- **`--timing-summary`** human-readable text summary on stdout
  (commit `44e70a0`). Independent of `--timing-report`; either or both
  can be set, the report is built once and routed to the requested
  outputs.
- **Symbolic violation messages**: setup/hold violation lines now name
  the offending DFFs (`top/cpu/regs[7][bit 22] [word=42]`) instead of
  bare state-word indices (commit `0432d9a`). The `[word=N]` suffix is
  preserved for grep/tooling. New `WordSymbolMap` in `src/flatten.rs`
  built once at sim startup.
- **OpenSTA detection + version check** (WS-RH.1, commit `c9c393b`).
  When `--sdf` is requested but OpenSTA is missing, too old, or fails
  to probe, Jacquard now hard-fails with a remediation message instead
  of silently dropping timing data. Newer-than-tested versions warn but
  proceed. Tested against OpenSTA `3.1.0`
  (vendored at `vendor/opensta/`).
- **`--timing-report` violations cap**: per-cycle `violations` array is
  capped at 100k records by default (~8 MB JSON). Override with
  `--timing-report-max-violations <N>`; `0` disables the cap.
  `stats.violations_truncated` records overflow. Setup/hold totals
  and worst-slack rankings always reflect every observed event.
- **Pillar B Stages 1+2** (commits `c403cc8`, `6767c3e`): `ClockArrival`
  IR records emitted by `opensta-to-ir`; per-DFF capture-side clock
  arrival folded into setup/hold checks with `DFFConstraint::clock_arrival_ps`.
  Closes the main per-flop skew accuracy lever ahead of Phase 2.
- **`opensta-to-ir` golden-IR regression corpus** (WS4, commits
  `90558bb` / `6997096` / `9e25bc2`): seed entry `aigpdk_dff_chain` covers
  all four IR record types; runner + regen helper + CI hookup in place.
- **GF180MCU power-pin + wired-filler shortcuts** in
  `GF180MCULeafPins::direction_of`. Phase 6 left two gaps that only
  surfaced on real post-P&R chip-top netlists (`gf180mcu-project-
  template` / wafer.space LibreLane flow): (1) Verilog cell models
  declare power as `inout VDD, VSS;`, but `build.rs` only parses
  `input`/`output` — so the generated pin table lacked VDD/VSS
  entries, panicking on the first `.VDD(...)` wired in
  `antenna`/`endcap`/`fillcap`/etc.; (2) `cor`/`fill*`/`dvdd`/`dvss`
  etc. were assumed to instantiate with empty port lists, but real
  netlists wire all four power pins on every filler instance. New
  short-circuit ahead of the pin-table lookup: any pin named
  `VDD`/`VSS`/`VNW`/`VPW`/`VPB`/`VNB`/`VPWR`/`VGND`/`DVDD`/`DVSS`/
  `AVDD`/`AVSS` resolves to `Direction::I` (constant external
  driver — the enum has no `Inout`), and any pin on a known filler
  cell falls through to the same. Three new tests in
  `gf180mcu::tests` cover the power-pin shortcut, the wired-filler
  shortcut, and a realistic chip-top fixture matching the
  `gf180mcu-project-template` netlist shape. Advances Phase 7 of
  the GF180MCU enablement plan from "synthetic fixtures only" to
  "real wafer.space post-P&R netlists parse end-to-end".
- **Config-driven AHB/APB bus transaction tracing** for `cosim`
  (ADR 0013). Declare buses in `sim_config.json` (`bus_traces`) and write
  decoded transactions to CSV via `--bus-trace-csv`. APB3 is supported
  (GPU captures raw beats, the CPU runs the protocol FSM); AHB-Lite /
  AHB5 are planned. Validated by `tests/apb_trace/`. See
  `docs/bus-tracing.md`.
- **Prebuilt-binary distribution groundwork** (ADR 0018): the Metal
  binary now embeds its kernel library so a downloaded binary is
  relocatable, and `cargo binstall` metadata is in place. GitHub
  Releases + a Homebrew tap (macOS/Metal) follow.
- **`netlist-graph drivers --data-only`** (#100): on sequential cells,
  follow the data (`D`) pin only and skip clock/set/reset/enable pins,
  so tracing a register stays on the data path instead of diving into
  the clock and reset distribution trees.
- **Selective X-propagation** (`--xprop`, #95) for both `sim` and
  `cosim` (ADR 0016). Uninitialised state — power-up DFFs, undriven
  primary input pads, and uninitialised SRAM — propagates as `x` through
  the design and into the output VCD instead of silently reading as `0`.
  X is seeded only at genuine X-sources: a prior seed-template bug
  cleared the X-mask over DFF-Q feedback reads, so X never originated and
  any sequential design ran two-state. Undriven primary inputs read X in
  cosim; SRAM writes and preloads clear the per-cell X-mask shadow.
  End-to-end CI guards live in `tests/xprop_cosim/`. See ADR 0016 and
  `docs/plans/archive/cosim-xprop.md`.

### Changed

- **ADR 0006 amended 2026-05-02** (commit `a4b1c81`): subprocess
  invocation of user-installed OpenSTA from the shipped runtime is now
  permitted, provided OpenSTA is not bundled and not linked into the
  Jacquard binary. Phase 3 (native Rust SDF→IR) is no longer release-
  gating. Background: GPL-3 § 5 ("aggregate") and FSF subprocess/IPC
  doctrine.
- **`process_events` API**: now takes a `ReportingCtx<'_>` bundle
  (`word_resolver` + `violation_observer`) instead of two separate
  optional callbacks. Default callers pass `ReportingCtx::default()`.
- **Hand-rolled SDF parser deleted** (WS3 phase 3.4, commit `9b2eb00`):
  `--sdf` now subprocesses `opensta-to-ir`, which produces timing IR
  consumed by `load_timing_from_ir`. The IR path (`--timing-ir`) is the
  canonical input.
- **CLI flag rename (pre-release, no compatibility alias):** cosim
  `--timing-vcd <PATH>` → `--output-vcd <PATH>` (the output VCD —
  functional by default, timed when `--timing-ir`/SDF is supplied), and
  sim `--timing-vcd` → `--timed`. Fixes a misnomer that steered pre-PnR
  functional users away from the one flag they needed.

### Fixed

- `cosim` warns when the positional netlist argument differs from the
  config's `netlist_path` (the positional wins; logs no longer silently
  describe a different netlist than the one running).
- Progress logging no longer floods single-tick runs — it now fires once
  per ~100k-edge window regardless of batch mode.
- Tracing docs corrected: traced nets land in `--output-vcd` only (not
  `--stimulus-vcd`), and the stale "forces single-tick mode" help text
  removed (VCD capture uses a GPU ring buffer, preserving batched
  dispatch).
- `netlist-graph cone` no longer stops at driven internal nets and
  mislabels them `[primary input]` (#99). Inverting/tie output pins
  (`ZN`, `LO`, `HI`, `QN`, `CO`, …) were misclassified as cell *inputs*,
  so their output nets had no driver edge and looked undriven. The cone
  now follows them, and a genuinely undriven internal net is flagged
  `[undriven — X-source]` distinctly from a real top-level port; constant
  tie-cell outputs (sky130 `conb_1`) are labeled `[constant: …]`.
- `netlist-graph` register detection (`_is_register`) now recognises
  reset/set/scan flop variants (sky130 `dfrtp`/`dfstp`/`dfbbn`/`sdf*`,
  gf180 `dffrnq`/`latrnq`), not just the plain DFF, by matching the
  functional cell name after the library prefix.

### Deprecated / Removed

- ADR 0003 (OpenTimer as primary STA) **superseded** 2026-05-01
  (commit `d002bde`). OpenSTA-out-of-process is the sole STA path.
- `src/sdf_parser.rs` removed (WS3 phase 3.4); replaced by `opensta-to-ir`.

### Documentation

- New: `docs/release-process.md` — lightweight release procedure.
- Updated: `docs/why-jacquard.md` — output-interface section now
  describes shipped surface; deferred items moved to "Still on the
  wishlist".
- Updated: `docs/usage.md` — § Timing-Aware Simulation describes
  `--timing-ir` vs `--sdf` paths plus OpenSTA version requirements.
- Updated: `docs/timing-violations.md` — new § Text Summary and
  § Structured JSON Report.
- Plan files: `docs/plans/archive/post-phase-0-roadmap.md` tracks current
  workstreams; Phase 0 / Phase 1 closed.
- New: `docs/bus-tracing.md` and `docs/signal-tracing.md` — user guides
  for the two cosim observability features (decoded transactions vs. raw
  nets). ADR 0018 + `docs/plans/archive/distribution.md` cover the install model.

### Known limitations

- `--timing-report` and `--timing-summary` are wired only into the
  Metal sim path. The CUDA, HIP, and cosim paths detect violations on
  the GPU but do not yet route them through `process_events`. Tracked
  as a follow-up.
- The per-cycle `violations` array in `--timing-report` is capped at
  100k records by default (override via `--timing-report-max-violations`).
  Setup/hold totals + worst-slack always reflect every observed event;
  only the per-cycle list is bounded.
- `worst_slack` ranking is populated only from observed violation
  events. Closest-to-violation tracking on a run that *passed* timing
  needs GPU-side near-miss instrumentation; deferred.
- Bidirectional pads under `--xprop` resolve to conservative X when the
  output enable is deasserted; the precise tristate-mux read
  (`Y = OE ? A : external`) is deferred (#96).
- Timed output (sim `--timed` / cosim `--output-vcd` with timing data)
  routes violations through `process_events` only on the Metal sim path.
  CUDA / HIP detect violations on the GPU but don't currently route
  them; the JSON / text outputs only fire on Metal today.

[Unreleased]: https://github.com/gpu-eda/Jacquard/compare/v0.3.0...HEAD
[0.3.0]: https://github.com/gpu-eda/Jacquard/compare/v0.2.4...v0.3.0
[0.2.4]: https://github.com/gpu-eda/Jacquard/compare/v0.2.3...v0.2.4
[0.2.3]: https://github.com/gpu-eda/Jacquard/compare/v0.2.2...v0.2.3
[0.2.2]: https://github.com/gpu-eda/Jacquard/compare/v0.2.1...v0.2.2
[0.2.1]: https://github.com/gpu-eda/Jacquard/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/gpu-eda/Jacquard/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/gpu-eda/Jacquard/releases/tag/v0.1.0
