// SPDX-FileCopyrightText: Copyright (c) 2024 NVIDIA CORPORATION & AFFILIATES. All rights reserved.
// SPDX-License-Identifier: Apache-2.0
//! Unified CLI for the Jacquard GPU-accelerated RTL simulator.

use std::num::NonZeroUsize;
use std::path::PathBuf;

use clap::{Parser, Subcommand};
use jacquard::path_timing::States;
use jacquard::sim::setup::{DesignArgs, TimingOptions, SOURCES_OF_DELAYS};
use jacquard::sim::vcd_io::InputsAtEdge;
use jacquard::sim::violations::{log_ruled_out, TimingReportConfig, Violations};

#[derive(Parser)]
#[command(
    name = "jacquard",
    version,
    about = "Jacquard — GPU-accelerated RTL logic simulator"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Run a GPU simulation with VCD input/output.
    ///
    /// Reads a gate-level netlist, partitions it automatically, processes a VCD
    /// input waveform through the GPU simulator, and writes the output VCD.
    /// Requires building with `--features metal` (macOS), `--features cuda` (Linux/NVIDIA),
    /// or `--features hip` (Linux/AMD).
    Sim(SimArgs),

    /// Run a co-simulation with peripheral models, such as flash, UART and QSPI memory.
    ///
    /// Reads a gate-level netlist and testbench configuration JSON, then runs
    /// a cycle-accurate co-simulation with GPU-side SPI flash and UART models.
    /// Requires building with `--features metal`.
    Cosim(CosimArgs),

    /// List the paths with the least setup and hold slack.
    ///
    /// Uses the same delays and checks as `sim`'s timing reports, without a simulation. Shows each
    /// cell and wire on the path, with its delay. Every path has one clock period, so slacks can
    /// differ from `cosim`'s if the design uses several clocks or both edges of one.
    DumpPaths(DumpPathsArgs),

    /// Emit the design's X-source set as JSON (for `cosim --xprop` debugging).
    ///
    /// Statically enumerates where X originates: unreset DFF Q outputs, SRAM
    /// read ports, and — with `--config` — primary inputs the testbench leaves
    /// undriven. Feed the output to `netlist-graph xroots` to answer "which
    /// X-sources make signal S read X?". No GPU required. See
    /// `docs/x-debugging.md` and issue #98.
    Xsources(XsourcesArgs),

    /// Emit a ready-to-use OpenOCD `remote_bitbang` config for
    /// `cosim --jtag-server`.
    ///
    /// Writes a working `openocd.cfg` (remote_bitbang driver + a RISC-V
    /// Debug TAP + target) so you don't have to hand-write the
    /// boilerplate — the most error-prone part of attaching a debugger.
    /// Point it at the port the server logs, then `openocd -f openocd.cfg`.
    /// See `docs/jtag-debug.md`. No GPU required.
    JtagOpenocdConfig(JtagOpenocdConfigArgs),
}

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum SimBackend {
    /// The GPU this binary was built for.
    Gpu,
    /// Machine code compiled from the design.
    Cpu,
}

impl CosimArgs {
    /// As [`SimArgs::refuse_unsupported_on_cpu`].
    fn refuse_unsupported_on_cpu(&self, config: &jacquard::testbench::TestbenchConfig) {
        refuse_on_cpu(&[
            (self.checkpoint_out.is_some(), "--checkpoint-out"),
            (self.restore.is_some(), "--restore"),
            (self.dump_dff.is_some(), "--dump-dff"),
            (self.check_with_cpu, "--check-with-cpu"),
            (self.gpu_profile, "--gpu-profile"),
            (!config.reg_init.is_empty(), "reg_init in the config"),
        ]);
    }
}

impl SimArgs {
    /// Stop if given an option that the compiled CPU backend can't honour yet.
    /// Ignoring one would make a run look checked when it wasn't.
    fn refuse_unsupported_on_cpu(&self) {
        refuse_on_cpu(&[(self.check_with_cpu, "--check-with-cpu")]);
    }

    fn threads(&self) -> jacquard::compiled::threads::Threads {
        jacquard::compiled::threads::Threads {
            max: self.threads.unwrap_or(NonZeroUsize::MIN).get(),
            divide_at: self.divide_at_edge.map(NonZeroUsize::get),
        }
    }
}

/// Stop, naming the options that were given, if any were.
fn refuse_on_cpu(options: &[(bool, &str)]) {
    let given: Vec<_> = options.iter().filter(|o| o.0).map(|o| o.1).collect();
    if !given.is_empty() {
        usage_error(format_args!(
            "--backend cpu doesn't support {}",
            given.join(", ")
        ));
    }
}

/// Report bad usage and stop.
fn usage_error(message: std::fmt::Arguments) -> ! {
    eprintln!("Error: {message}");
    std::process::exit(1);
}

/// Stands in for an option that was removed, for one release. Giving the option is an error that
/// says what to use instead, so that a script doesn't quietly change its meaning.
#[derive(Debug, Clone)]
struct Removed;

impl Removed {
    fn instead(advice: &'static str) -> impl Fn(&str) -> Result<Self, String> + Clone {
        move |_| Err(format!("this option was removed. {advice}"))
    }
}

/// Options of `sim` that were removed after 0.3.0.
#[allow(dead_code)]
#[derive(clap::Args, Debug)]
struct RemovedSimOptions {
    #[clap(long, hide = true, num_args = 0..=1, default_missing_value = "",
        value_parser = Removed::instead("`jacquard dump-paths` lists the worst paths"))]
    enable_timing: Option<Removed>,

    #[clap(long, hide = true, num_args = 0..=1, default_missing_value = "",
        value_parser = Removed::instead("Use --clock-period"))]
    timing_clock_period: Option<Removed>,

    #[clap(long, hide = true, num_args = 0..=1, default_missing_value = "",
        value_parser = Removed::instead("`jacquard dump-paths` lists the worst paths, and \
            --timing-summary the violations of a run"))]
    timing_report_violations: Option<Removed>,

    #[clap(flatten)]
    sdf_corner: RemovedSdfCorner,

    #[clap(long, hide = true, num_args = 0..=1, default_missing_value = "",
        value_parser = Removed::instead("The log's debug messages name the first cells without \
            delays, so leave it out"))]
    sdf_debug: Option<Removed>,

    #[clap(long, hide = true, num_args = 0..=1, default_missing_value = "",
        value_parser = Removed::instead("Use --corner"))]
    timing_corner: Option<Removed>,
}

/// An option of `sim` and `dump-paths` that was removed after 0.3.0.
#[allow(dead_code)]
#[derive(clap::Args, Debug)]
struct RemovedSdfCorner {
    #[clap(long, hide = true, num_args = 0..=1, default_missing_value = "",
        value_parser = Removed::instead("It had no effect, so leave it out: setup uses the latest \
            of an SDF's three values, and hold the earliest. --corner chooses a process corner"))]
    sdf_corner: Option<Removed>,
}

/// Options of `dump-paths` that were removed after 0.3.0.
#[allow(dead_code)]
#[derive(clap::Args, Debug)]
struct RemovedDumpPathsOptions {
    #[clap(long, hide = true, num_args = 0..=1, default_missing_value = "",
        value_parser = Removed::instead("It had no effect on the paths, so leave it out"))]
    level_split: Option<Removed>,

    #[clap(flatten)]
    sdf_corner: RemovedSdfCorner,
}

/// The timing options of `sim` and `cosim`.
#[derive(clap::Args)]
struct SimTimingArgs {
    #[clap(flatten)]
    source: TimingOptions,

    /// Put arrival times in the output VCD. Each signal then changes when its slowest path
    /// settles, instead of at the clock edge. Without another source of delays, they come from
    /// the cell library.
    #[clap(long)]
    timed: bool,

    #[clap(flatten)]
    report: TimingReportArgs,
}

impl SimTimingArgs {
    /// The options for loading the design. Stops if a report is wanted without any delays,
    /// which would look as if every flop passed.
    fn options(&self) -> TimingOptions {
        let options = TimingOptions {
            timed: self.timed,
            ..self.source.clone()
        };
        if self.report.requested() && !options.has_source() {
            usage_error(format_args!(
                "--timing-report and --timing-summary need a source of delays: \
                 {SOURCES_OF_DELAYS}"
            ));
        }
        options
    }
}

/// The timing report options of `sim` and `cosim`.
#[derive(clap::Args)]
struct TimingReportArgs {
    /// Write a structured JSON timing report to <PATH> at end of run. Needs a source of delays.
    /// Schema documented in `src/timing_report.rs` and ADR 0008.
    #[clap(long)]
    timing_report: Option<PathBuf>,

    /// Print a human-readable text summary at end of run. Independent
    /// of `--timing-report`; both may be combined. Format is for human
    /// inspection — not a stable parseable contract; consumers that
    /// need to script against it should use `--timing-report` JSON.
    #[clap(long)]
    timing_summary: bool,

    /// Cap the per-cycle violations list in `--timing-report`. Defaults
    /// to 100k records (~8 MB JSON). Pass `0` for unbounded — risky on
    /// long violation-storm runs. Setup/hold totals and worst-slack
    /// rankings always reflect every observed event regardless of cap.
    #[clap(long)]
    timing_report_max_violations: Option<usize>,
}

impl TimingReportArgs {
    fn requested(&self) -> bool {
        self.timing_report.is_some() || self.timing_summary
    }

    fn config(
        &self,
        design: &std::path::Path,
        vector_source: &std::path::Path,
        timing: &TimingOptions,
        loaded: &jacquard::sim::setup::LoadedDesign,
    ) -> TimingReportConfig {
        let timing_source = timing.timing_ir.as_deref().or(timing.sdf.as_deref());
        let name = |path: &std::path::Path| Some(path.file_name()?.to_str()?.to_string());
        TimingReportConfig {
            json_path: self.timing_report.clone(),
            text_summary: self.timing_summary,
            max_violations: match self.timing_report_max_violations {
                None => Some(jacquard::timing_report::DEFAULT_MAX_VIOLATIONS),
                Some(0) => None,
                Some(n) => Some(n),
            },
            metadata: jacquard::timing_report::RunMetadata {
                design: name(design),
                vector_source: name(vector_source),
                timing_source: timing_source.and_then(name),
                clock_period_ps: (loaded.script.path_timing.as_ref())
                    .map_or(0, |timing| timing.clock_period_ps),
                cycles_run: 0,
                jacquard_version: env!("CARGO_PKG_VERSION").to_string(),
                clock_overrides: loaded.clock_overrides.clone(),
            },
        }
    }
}

#[derive(Parser)]
struct SimArgs {
    /// Gate-level Verilog path synthesized with AIGPDK, SKY130, or GF180MCU.
    netlist_verilog: PathBuf,

    /// VCD input signal path.
    input_vcd: String,

    /// Output VCD path (must be writable).
    output_vcd: String,

    /// Number of GPU blocks to use.
    ///
    /// For CUDA: set to 2x the number of GPU SMs.
    /// For Metal: set to 1.
    /// Not needed with `--backend cpu`.
    num_blocks: Option<usize>,

    /// Where to simulate. `cpu` compiles the design to machine code, which suits small or
    /// mostly idle designs. It doesn't support `--check-with-cpu`.
    #[clap(long, value_enum, default_value_t = SimBackend::Gpu)]
    backend: SimBackend,

    /// The most threads that `--backend cpu` may use. The default is 1. It uses fewer if
    /// a step of the design is too short, if there are fewer performance cores, or if
    /// they turn out slower than one. The results are the same for any number.
    #[clap(long, value_name = "N")]
    threads: Option<NonZeroUsize>,

    /// For tests: divide the design for exactly `--threads` threads after this many
    /// edges, even if that is slower.
    #[clap(long, value_name = "EDGE", requires = "threads", hide = true)]
    divide_at_edge: Option<NonZeroUsize>,

    /// Top module name in the netlist.
    #[clap(long)]
    top_module: Option<String>,

    /// Level split thresholds (must match values used during mapping).
    #[clap(long, value_delimiter = ',')]
    level_split: Vec<usize>,

    /// The scope path of top module in the input VCD.
    #[clap(long)]
    input_vcd_scope: Option<String>,

    /// The scope path of top module in the output VCD.
    #[clap(long)]
    output_vcd_scope: Option<String>,

    /// Verify GPU results against CPU baseline.
    #[clap(long)]
    check_with_cpu: bool,

    /// Limit the number of simulated clock edges. One full clock cycle =
    /// 2 edges (posedge + negedge) for single-domain. Matches chipflow
    /// cxxrtl `num_steps` 1:1.
    #[clap(long)]
    max_clock_edges: Option<usize>,

    /// Which value a clock edge sees of an input that changes at the same time. The
    /// default is `new`, with a warning if it matters.
    #[clap(long, value_enum)]
    inputs_at_edge: Option<InputsAtEdge>,

    /// JSON file path for extracting display format strings.
    #[clap(long)]
    json_path: Option<PathBuf>,

    #[clap(flatten)]
    timing: SimTimingArgs,

    #[clap(flatten)]
    removed: RemovedSimOptions,

    /// Path to a user-supplied Verilog cell library. Repeatable. Each
    /// file is parsed at startup; modules found in it become known to
    /// the netlist reader without vendoring. If a sibling
    /// `<file>.cells.toml` manifest is present, its per-cell `kind`
    /// annotations are loaded automatically. See ADR 0010 and
    /// `docs/plans/archive/declarative-cell-metadata.md`.
    #[clap(long = "cell-library", value_name = "PATH")]
    cell_library: Vec<PathBuf>,

    /// Path to a generated cell-model-IR descriptor (ADR 0019). When
    /// set, GF180 combinational cells the descriptor models are built
    /// from its pre-decomposed AIG instead of the hardcoded vendored
    /// `functional.v` path. Optional — absent reproduces today's
    /// behaviour exactly.
    #[clap(long = "cell-descriptor", value_name = "PATH")]
    cell_descriptor: Option<PathBuf>,

    /// Use a build-time-embedded cell-model-IR descriptor (ADR 0019 D7) by
    /// name instead of an on-disk file: e.g. `gf180mcu_7t`, `gf180mcu_9t`.
    /// `--cell-descriptor` (an explicit file) overrides this when both are set.
    #[clap(long = "bundled-descriptor", value_name = "NAME")]
    bundled_descriptor: Option<String>,

    /// Path to a file listing internal signals to surface in the
    /// output VCD. One hierarchical signal name per line (`.` for
    /// hierarchy, optional trailing `[N]` for bit index). `#`
    /// comments and blank lines ignored. Each resolved net is
    /// registered as a primary output via `extra_observable_names`
    /// and appears in the output VCD alongside top-level IO. See
    /// `src/sim/trace_signals.rs` for full syntax.
    #[clap(long = "trace-signals", value_name = "PATH")]
    trace_signals: Option<PathBuf>,

    /// Enable selective X-propagation.
    ///
    /// Tracks unknown (X) values through DFF and SRAM outputs. Only partitions
    /// containing X-capable signals pay the overhead. X values appear in the
    /// output VCD as 'x'.
    #[clap(long)]
    xprop: bool,

    /// Force the behavioral-RTL synthesis path (ADR 0021), overriding
    /// auto-detection. Requires a `--features synth` build.
    #[clap(long, conflicts_with = "netlist")]
    rtl: bool,

    /// Force direct gate-level loading, skipping RTL auto-detection.
    #[clap(long)]
    netlist: bool,

    /// When the input is (or is forced to be) behavioral RTL, also write the
    /// intermediate synthesized gate-level netlist here for inspection. The text of
    /// its `$display`s goes beside it, in a `.display.json` file.
    #[clap(long = "emit-synth", value_name = "PATH")]
    emit_synth: Option<PathBuf>,

    /// Explicit path to `yosys.wasm` for the RTL on-ramp. Overrides the
    /// `JACQUARD_YOSYS_WASM` env var and installed-`yowasp-yosys` discovery.
    #[clap(long = "yosys-wasm", value_name = "PATH")]
    yosys_wasm: Option<PathBuf>,
}

#[derive(Parser)]
struct CosimArgs {
    /// Gate-level Verilog path synthesized with AIGPDK, SKY130, or GF180MCU.
    netlist_verilog: PathBuf,

    /// Testbench configuration JSON file.
    #[clap(long)]
    config: PathBuf,

    /// Where to simulate. `cpu` compiles the design to machine code and runs on one
    /// thread, which suits small or mostly idle designs. It doesn't support
    /// checkpoints yet.
    #[clap(long, value_enum, default_value_t = SimBackend::Gpu)]
    backend: SimBackend,

    /// Top module name in the netlist.
    #[clap(long)]
    top_module: Option<String>,

    /// Level split thresholds (comma-separated).
    #[clap(long, value_delimiter = ',')]
    level_split: Vec<usize>,

    /// Number of GPU threadgroups (blocks).
    #[clap(long, default_value = "64")]
    num_blocks: usize,

    /// Limit the number of simulated clock edges. One full clock cycle =
    /// 2 edges (posedge + negedge) for single-domain. Matches chipflow
    /// cxxrtl `num_steps` 1:1.
    #[clap(long)]
    max_clock_edges: Option<usize>,

    /// Enable verbose flash model debug output.
    #[clap(long)]
    flash_verbose: bool,

    #[clap(flatten)]
    timing: SimTimingArgs,

    /// Verify GPU results against CPU baseline.
    #[clap(long)]
    check_with_cpu: bool,

    /// Run GPU kernel profiling.
    #[clap(long)]
    gpu_profile: bool,

    /// Path to write stimulus VCD (all primary inputs driven by cosim).
    /// Per-cycle values are captured via a GPU ring buffer, so batched
    /// dispatch is preserved (no single-tick penalty).
    #[clap(long)]
    stimulus_vcd: Option<PathBuf>,

    /// Write the cosim output VCD: chip outputs plus any
    /// `--trace-signals` nets, per cycle. This is also the functional
    /// (pre-PnR) output path — the only flag that dumps observable
    /// design state for a functional run.
    ///
    /// Signals change at clock edges, or with `--timed` at their
    /// arrival times. Only `--timed` needs timing data.
    /// Per-cycle values are captured via a GPU ring buffer, so batched
    /// dispatch is preserved (no single-tick penalty).
    #[clap(long = "output-vcd")]
    output_vcd: Option<PathBuf>,

    /// Dump all DFF Q-values per cycle to a text file for debugging.
    /// Forces single-tick mode for the specified number of cycles (default 20).
    #[clap(long)]
    dump_dff: Option<PathBuf>,

    /// Number of cycles to dump DFF states for (used with --dump-dff).
    #[clap(long, default_value = "20")]
    dump_dff_cycles: usize,

    /// Path to a user-supplied Verilog cell library. Repeatable. See
    /// `jacquard sim --help` and ADR 0010 for details.
    #[clap(long = "cell-library", value_name = "PATH")]
    cell_library: Vec<PathBuf>,

    /// Path to a generated cell-model-IR descriptor (ADR 0019). See
    /// `jacquard sim --help` for details. Optional.
    #[clap(long = "cell-descriptor", value_name = "PATH")]
    cell_descriptor: Option<PathBuf>,

    /// Use a build-time-embedded cell-model-IR descriptor (ADR 0019 D7) by
    /// name (e.g. `gf180mcu_9t`). See `jacquard sim --help`. Optional.
    #[clap(long = "bundled-descriptor", value_name = "NAME")]
    bundled_descriptor: Option<String>,

    /// Path to a file listing internal signals to surface in the
    /// output VCD. One hierarchical signal name per line; see
    /// `jacquard sim --trace-signals --help` for the full file
    /// format. Resolved nets appear in the `--output-vcd` output
    /// alongside top-level IO. (The `--stimulus-vcd` carries primary
    /// inputs only and does NOT include traced nets.)
    #[clap(long = "trace-signals", value_name = "PATH")]
    trace_signals: Option<PathBuf>,

    /// Path to a recorded `remote_bitbang` byte stream. When set
    /// alongside a `jtag` peripheral in sim_config.json, cosim drives
    /// the configured TCK/TMS/TDI/(TRST) pins from this stream — the
    /// deterministic-replay path from discussion #77. Capture
    /// `remote_bitbang` traffic via `scripts/capture_bitbang.py`.
    #[clap(long = "jtag-replay", value_name = "PATH")]
    jtag_replay: Option<PathBuf>,

    /// Open an interactive `remote_bitbang` JTAG server on this TCP
    /// port instead of replaying a file. cosim binds the port and
    /// blocks for one client (e.g. OpenOCD's `remote_bitbang` driver)
    /// before the run starts, then drives the configured
    /// TCK/TMS/TDI/(TRST) pins live and answers TDO reads from the
    /// design's `tdo_gpio` output. Pass `0` to bind an OS-assigned free
    /// port (printed at startup) — handy when several `jacquard`
    /// instances debug concurrently. The interactive sibling of
    /// `--jtag-replay` (mutually exclusive with it). Attach a debugger
    /// to inspect the design's RISC-V Debug Module exactly as on
    /// silicon — see `docs/jtag-debug.md`. Issue #124.
    #[clap(
        long = "jtag-server",
        value_name = "PORT",
        conflicts_with = "jtag_replay"
    )]
    jtag_server: Option<u16>,

    /// Keep the `--jtag-server` alive across client disconnects: when the
    /// debugger (OpenOCD) detaches, wait for and accept the next client
    /// instead of ending the session — so you can restart OpenOCD without
    /// re-running the slow cosim setup. The design state is preserved; the
    /// run then never stops on its own (Ctrl-C / kill to end it).
    #[clap(long = "jtag-reconnect", requires = "jtag_server")]
    jtag_reconnect: bool,

    /// Cosim edges per JTAG stream byte. Default 4 — chosen against
    /// the "chip-clock ≥ 2× TCK" assumption that holds by construction
    /// in any chipflow design running a debug TAP. Bump for designs
    /// with faster TCK relative to the chip clock.
    #[clap(long = "jtag-hold-cycles", value_name = "N", default_value = "4")]
    jtag_hold_cycles: u32,

    /// Enable selective X-propagation (ADR 0016): uninitialised DFF/SRAM,
    /// undriven input pads, and bidir pads with OE deasserted resolve to
    /// X rather than silently to 0. Emits `x` in the output VCD. See
    /// `docs/plans/archive/cosim-xprop.md`.
    #[clap(long)]
    xprop: bool,

    /// Path to a run-parameters file for reproducible jitter injection.
    /// If the file exists, parameters are loaded from it. If not, fresh
    /// parameters are generated and written before simulation starts.
    /// Omit to auto-generate at `<output_dir>/run_params.json`. See ADR 0012.
    #[clap(long = "run-params", value_name = "PATH")]
    run_params: Option<PathBuf>,

    /// Path to write decoded AHB/APB bus transactions as CSV. Requires
    /// at least one `bus_traces` entry in sim_config.json. Columns:
    /// `tick,bus,protocol,dir,addr,data,resp,burst`. See ADR 0013 and
    /// `docs/plans/bus-transaction-tracing.md`.
    #[clap(long = "bus-trace-csv", value_name = "PATH")]
    bus_trace_csv: Option<PathBuf>,

    /// Write a machine-readable JSON cosim perf report to <PATH>: per-edge
    /// timing breakdown including ground-truth GPU-execution time from device
    /// timestamps (Metal `GPUStartTime`/`GPUEndTime`). Report-only; consumed by
    /// the CI timing step. The same numbers print in the profiling breakdown.
    #[clap(long = "cosim-perf-json", value_name = "PATH")]
    cosim_perf_json: Option<PathBuf>,

    /// Write a checkpoint of the full simulation state to directory <PATH>
    /// (Decision 0024), at the edges given by --checkpoint-at and
    /// --checkpoint-every. `{edge}` in PATH is replaced by the edge number;
    /// without it, a run that can take several checkpoints writes
    /// `<PATH>-<EDGE>` for each. Resume with --restore. See
    /// `docs/checkpoints.md`.
    #[clap(long = "checkpoint-out", value_name = "PATH")]
    checkpoint_out: Option<PathBuf>,

    /// Absolute scheduler edge(s) to checkpoint at. Repeatable, or a
    /// comma-separated list. Requires --checkpoint-out.
    #[clap(
        long = "checkpoint-at",
        value_name = "EDGE",
        value_delimiter = ',',
        requires = "checkpoint_out"
    )]
    checkpoint_at: Vec<usize>,

    /// Checkpoint every N scheduler edges (at N, 2N, …). Requires
    /// --checkpoint-out.
    #[clap(
        long = "checkpoint-every",
        value_name = "N",
        requires = "checkpoint_out"
    )]
    checkpoint_every: Option<usize>,

    /// Evaluate the whole design on every clock edge. By default, an edge that
    /// can't change a flop is skipped when nothing samples it. Results are the
    /// same either way; this is for debugging.
    #[clap(long = "no-edge-skipping")]
    no_edge_skipping: bool,

    /// Resume from a checkpoint directory written by --checkpoint-out. The
    /// run continues edge numbering and VCD timestamps from the checkpoint;
    /// --max-clock-edges is the absolute edge to stop at, not a count. The
    /// netlist, top module, --xprop setting and simulation config must match
    /// the run that wrote it; partitioning options may differ.
    #[clap(long = "restore", value_name = "PATH")]
    restore: Option<PathBuf>,

    /// Force the behavioral-RTL synthesis path (ADR 0021), overriding
    /// auto-detection. Requires a `--features synth` build.
    #[clap(long, conflicts_with = "netlist")]
    rtl: bool,

    /// Force direct gate-level loading, skipping RTL auto-detection.
    #[clap(long)]
    netlist: bool,

    /// When the input is (or is forced to be) behavioral RTL, also write the
    /// intermediate synthesized gate-level netlist here for inspection. The text of
    /// its `$display`s goes beside it, in a `.display.json` file.
    #[clap(long = "emit-synth", value_name = "PATH")]
    emit_synth: Option<PathBuf>,

    /// Explicit path to `yosys.wasm` for the RTL on-ramp. Overrides the
    /// `JACQUARD_YOSYS_WASM` env var and installed-`yowasp-yosys` discovery.
    #[clap(long = "yosys-wasm", value_name = "PATH")]
    yosys_wasm: Option<PathBuf>,
}

#[derive(Parser)]
struct DumpPathsArgs {
    /// Gate-level Verilog path synthesized with AIGPDK, SKY130, or GF180MCU.
    netlist_verilog: PathBuf,

    /// Top module name in the netlist.
    #[clap(long)]
    top_module: Option<String>,

    #[clap(flatten)]
    removed: RemovedDumpPathsOptions,

    #[clap(flatten)]
    timing: TimingOptions,

    /// Generated cell-model-IR descriptor (ADR 0019), same as `sim`/`cosim`.
    /// When set (or auto-selected from the netlist), supplies L4 timing.
    #[clap(long = "cell-descriptor", value_name = "PATH")]
    cell_descriptor: Option<PathBuf>,

    /// Build-time-embedded cell-model-IR descriptor by name (ADR 0019 D7),
    /// same as `sim`/`cosim`.
    #[clap(long = "bundled-descriptor", value_name = "NAME")]
    bundled_descriptor: Option<String>,

    /// Verilog file with the pins of cells that Jacquard doesn't know. May be repeated. The same as
    /// in `sim` and `cosim`.
    #[clap(long = "cell-library", value_name = "PATH")]
    cell_library: Vec<PathBuf>,

    /// How many paths to list, for setup and again for hold.
    #[clap(long, default_value = "5")]
    limit: std::num::NonZeroUsize,

    /// Print the paths as JSON.
    #[clap(long)]
    json: bool,
}

#[derive(Parser)]
struct XsourcesArgs {
    /// Gate-level Verilog path synthesized with AIGPDK, SKY130, or GF180MCU.
    netlist_verilog: PathBuf,

    /// Testbench configuration JSON. Required to classify undriven primary
    /// inputs (the cosim driven-set complement); without it only DFF and SRAM
    /// X-sources are emitted.
    #[clap(long)]
    config: Option<PathBuf>,

    /// Output JSON path. Writes to stdout when omitted.
    #[clap(long, short = 'o')]
    output: Option<PathBuf>,

    /// Top module name in the netlist.
    #[clap(long)]
    top_module: Option<String>,

    /// User-supplied Verilog cell-library files (same as `sim`/`cosim`).
    #[clap(long = "cell-library", value_name = "PATH")]
    cell_library: Vec<PathBuf>,

    /// Generated cell-model-IR descriptor (ADR 0019), same as `sim`/`cosim`.
    #[clap(long = "cell-descriptor", value_name = "PATH")]
    cell_descriptor: Option<PathBuf>,

    /// Build-time-embedded cell-model-IR descriptor by name (ADR 0019 D7),
    /// same as `sim`/`cosim`.
    #[clap(long = "bundled-descriptor", value_name = "NAME")]
    bundled_descriptor: Option<String>,
}

#[derive(Parser)]
struct JtagOpenocdConfigArgs {
    /// remote_bitbang TCP port — the one `cosim --jtag-server` logs
    /// (`listening on 127.0.0.1:<port>`). With `--jtag-server 0` the port
    /// is OS-assigned, so fill this in after the server prints it.
    #[clap(long, default_value = "9999")]
    port: u16,

    /// Host the server listens on (cosim binds 127.0.0.1).
    #[clap(long, default_value = "localhost")]
    host: String,

    /// TAP instruction-register length. 5 is the RISC-V Debug TAP
    /// default; check your DTM if it differs.
    #[clap(long, default_value = "5")]
    irlen: u8,

    /// Optional expected JTAG IDCODE (e.g. `0xdeadbeef`). When set,
    /// OpenOCD validates the TAP against it.
    #[clap(long)]
    expected_id: Option<String>,

    /// TAP/target chip name used in the generated config.
    #[clap(long, default_value = "jacquard")]
    chipname: String,

    /// Seconds for OpenOCD's RISC-V DMI command timeout. The GPU server is
    /// per-edge (slow) while stepping, so keep it generous.
    #[clap(long, default_value = "60")]
    dmi_timeout: u32,

    /// Write the config here instead of stdout.
    #[clap(long, short = 'o')]
    output: Option<PathBuf>,
}

#[allow(unused_variables)]
fn cmd_sim(args: SimArgs) {
    use jacquard::sim::setup;
    use jacquard::sim::vcd_io;

    let on_cpu = args.backend == SimBackend::Cpu;
    if on_cpu {
        args.refuse_unsupported_on_cpu();
    } else if args.threads.is_some() {
        usage_error(format_args!("--threads needs --backend cpu"));
    } else if !cfg!(any(feature = "metal", feature = "cuda", feature = "hip")) {
        usage_error(format_args!(
            "this binary was built without GPU support. Use --backend cpu, or build with:\n\
             \n  cargo build -r --features metal --bin jacquard   (macOS)\n\
             \n  cargo build -r --features cuda --bin jacquard    (Linux/NVIDIA)\n\
             \n  cargo build -r --features hip --bin jacquard     (Linux/AMD)"
        ));
    }
    let num_blocks = match args.num_blocks {
        Some(n) => n,
        None if on_cpu => 0,
        None => usage_error(format_args!("NUM_BLOCKS is required on a GPU")),
    };
    let timing = args.timing.options();

    // ADR 0021 §1: classify the input (gate-level netlist vs behavioral RTL)
    // and, for RTL, synthesize transparently. Returns the path to load.
    let dispatch = setup::InputDispatch {
        force_rtl: args.rtl,
        force_netlist: args.netlist,
        emit_synth: args.emit_synth.clone(),
        yosys_wasm: args.yosys_wasm.clone(),
        top_module: args.top_module.clone(),
        has_cell_hint: args.cell_descriptor.is_some()
            || !args.cell_library.is_empty()
            || args.bundled_descriptor.is_some(),
    };
    let netlist_path = match setup::resolve_netlist_input(&args.netlist_verilog, &dispatch) {
        Ok(p) => p,
        Err(e) => {
            clilog::error!("{e:#}");
            std::process::exit(1);
        }
    };

    let design_args = DesignArgs {
        netlist_verilog: netlist_path.clone(),
        top_module: args.top_module.clone(),
        level_split: args.level_split.clone(),
        num_blocks,
        json_path: args.json_path.clone(),
        timing: timing.clone(),
        xprop: args.xprop,
        xprop_undriven_inputs: false,
        cell_library: args.cell_library.clone(),
        cell_descriptor: args.cell_descriptor.clone(),
        bundled_descriptor: args.bundled_descriptor.clone(),
        trace_signals: args.trace_signals.clone(),
        extra_observable_signals: Vec::new(),
        direct_outputs: true,
        // Derived clocks are declared in a cosim config, which `sim` doesn't take.
        derived_clock_nets: Vec::new(),
        testbench: None,
    };

    let design = if on_cpu {
        setup::load_design_io_only(&design_args)
    } else {
        setup::load_design(&design_args)
    };
    report_display_limits(&design);

    // Parse input VCD. These are user-supplied paths and user-authored files, so
    // failures here are ordinary bad input, not bugs: report them the way the
    // netlist path above does rather than panicking with a backtrace.
    let input_vcd = match std::fs::File::open(&args.input_vcd) {
        Ok(f) => f,
        Err(e) => {
            clilog::error!("cannot open input VCD {}: {e}", args.input_vcd);
            std::process::exit(1);
        }
    };
    let mut bufrd = std::io::BufReader::with_capacity(65536, input_vcd);
    let header = {
        let mut vcd_parser = vcd_ng::Parser::new(&mut bufrd);
        match vcd_parser.parse_header() {
            Ok(h) => h,
            Err(e) => {
                clilog::error!(
                    "cannot parse the header of input VCD {}: {e}",
                    args.input_vcd
                );
                std::process::exit(1);
            }
        }
    };
    use std::io::{Seek, SeekFrom};
    let mut vcd_file = bufrd.into_inner();
    if let Err(e) = vcd_file.seek(SeekFrom::Start(0)) {
        clilog::error!("cannot rewind input VCD {}: {e}", args.input_vcd);
        std::process::exit(1);
    }
    let mut vcdflow = vcd_ng::FastFlow::new(vcd_file, 65536);

    // Resolve VCD scope
    let top_scope = match vcd_io::resolve_vcd_scope(
        &header.items[..],
        args.input_vcd_scope.as_deref(),
        &design.netlistdb,
        args.top_module.as_deref(),
    ) {
        Ok(s) => s,
        Err(e) => {
            clilog::error!("{e:#}");
            std::process::exit(1);
        }
    };

    // Match VCD inputs to netlist ports
    let (vcd2inp, _) = vcd_io::match_vcd_inputs(top_scope, &design.netlistdb);

    // Parse input VCD into state vectors
    let parsed = vcd_io::parse_input_vcd(
        &mut vcdflow,
        &vcd2inp,
        &design.aig,
        &design.script,
        &design.netlistdb,
        args.max_clock_edges,
        args.inputs_at_edge.unwrap_or(InputsAtEdge::New),
        &design.direct_outputs,
    );
    if args.inputs_at_edge.is_none() && parsed.edges_with_input_changes > 0 {
        clilog::warn!(
            "Inputs change at the same time as a clock edge, {} times. Those edges see the new \
             values. If the inputs came from flops on the same clock, use --inputs-at-edge old. \
             See docs/troubleshooting-vcd.md.",
            parsed.edges_with_input_changes
        );
    }

    // Set up output VCD writer. Create the parent dir first so an output
    // path under a scratch dir like `target/test-out/` doesn't fail.
    let output_vcd_path = std::path::Path::new(&args.output_vcd);
    vcd_io::ensure_parent_dir(output_vcd_path).unwrap_or_else(|e| {
        panic!(
            "Failed to create output VCD dir for {}: {}",
            args.output_vcd, e
        )
    });
    let write_buf = std::fs::File::create(&args.output_vcd)
        .unwrap_or_else(|e| panic!("Failed to create output VCD {}: {}", args.output_vcd, e));
    let write_buf = std::io::BufWriter::new(write_buf);
    let mut writer = vcd_ng::Writer::new(write_buf);
    let output_mapping = vcd_io::setup_output_vcd(
        &mut writer,
        &header,
        args.output_vcd_scope.as_deref(),
        &design.netlistdb,
        &design.aig,
        &design.script,
    );

    let input_states = parsed.input_states;
    let offsets_timestamps = parsed.offsets_timestamps;
    let num_cycles = offsets_timestamps.len();

    let report_cfg = (args.timing.report).config(
        &args.netlist_verilog,
        args.input_vcd.as_ref(),
        &timing,
        &design,
    );

    let mut write_output = |script: &jacquard::flatten::FlattenedScriptV1, states: &[u32]| {
        let split = script
            .xprop_enabled
            .then(|| vcd_io::split_xprop_states(states, script.reg_io_state_size as usize));
        let (values, xmasks) = match &split {
            Some((values, xmasks)) => (&values[..], Some(&xmasks[..])),
            None => (states, None),
        };
        let direct = design.direct_outputs.evaluate(
            &design.aig,
            script,
            &offsets_timestamps,
            (values, xmasks),
            &parsed.input_changes,
        );
        if args.timing.timed {
            vcd_io::write_output_vcd_timed(
                &mut writer,
                &output_mapping,
                &offsets_timestamps,
                values,
                xmasks,
                &direct,
                header.timescale,
            );
            return;
        }
        vcd_io::write_output_vcd(
            &mut writer,
            &output_mapping,
            &offsets_timestamps,
            values,
            xmasks,
            &direct,
        );
        if let Some(xmasks) = xmasks {
            report_x_outputs(&output_mapping, script, xmasks);
        }
    };

    if on_cpu {
        let states = sim_cpu(
            &design,
            input_states,
            &parsed.edge_times,
            args.threads(),
            &report_cfg,
        );
        write_output(&design.script, &states);
        return;
    }

    // GPU dispatch
    #[cfg(feature = "metal")]
    let gpu_states = { sim_metal(&design, &input_states, &parsed.edge_times, &report_cfg) };

    #[cfg(all(feature = "cuda", not(feature = "metal")))]
    let gpu_states = { sim_cuda(&design, &input_states, &parsed.edge_times, &report_cfg) };

    #[cfg(all(feature = "hip", not(feature = "metal"), not(feature = "cuda")))]
    let gpu_states = { sim_hip(&design, &input_states, &parsed.edge_times, &report_cfg) };

    // CPU sanity check
    #[cfg(any(feature = "metal", feature = "cuda", feature = "hip"))]
    if args.check_with_cpu {
        if design.script.xprop_enabled {
            let rio = design.script.reg_io_state_size as usize;
            let (gpu_values, gpu_xmasks) = vcd_io::split_xprop_states(&gpu_states[..], rio);
            // Build input X-masks: same initial template as expand_states_for_xprop
            let num_input_snaps = input_states.len() / rio;
            let xmask_template = vcd_io::xprop_xmask_template(&design.script);
            let mut input_xmasks = Vec::with_capacity(num_input_snaps * rio);
            for _ in 0..num_input_snaps {
                input_xmasks.extend_from_slice(&xmask_template);
            }
            jacquard::sim::cpu_reference::sanity_check_cpu_xprop(
                &design.script,
                &input_states,
                &gpu_values,
                &input_xmasks,
                &gpu_xmasks,
                num_cycles,
            );
        } else {
            jacquard::sim::cpu_reference::sanity_check_cpu(
                &design.script,
                &input_states,
                &gpu_states[..],
                num_cycles,
            );
        }
    }

    #[cfg(any(feature = "metal", feature = "cuda", feature = "hip"))]
    write_output(&design.script, &gpu_states[..]);
}

/// Say when the outputs stopped being X.
fn report_x_outputs(
    output_mapping: &jacquard::sim::vcd_io::OutputVCDMapping,
    script: &jacquard::flatten::FlattenedScriptV1,
    xmasks: &[u32],
) {
    // The first is the state at power-up.
    let mut cycles = xmasks.chunks(script.reg_io_state_size as usize).skip(1);
    let num_cycles = cycles.len();
    let x_free = cycles.position(|xmask| {
        let mut places = output_mapping.wires.iter().map(|w| w.pos);
        places.all(|pos| pos == u32::MAX || xmask[(pos >> 5) as usize] >> (pos & 31) & 1 == 0)
    });
    if let Some(cycle) = x_free {
        clilog::info!("All primary outputs X-free at cycle {}", cycle);
    } else if num_cycles > 0 {
        clilog::warn!(
            "Primary outputs still have X values at final cycle {}",
            num_cycles - 1
        );
    }
}

/// Raise an event for each assertion, `$stop`, `$finish` and `$display` whose
/// condition is high in `snapshot`, the state after `cycle_i`. Prints the displays, with
/// `time` as `$time`.
fn raise_state_events(
    script: &jacquard::flatten::FlattenedScriptV1,
    snapshot: &[u32],
    cycle_i: usize,
    time: u64,
    events: &mut jacquard::event_buffer::EventBuffer,
) {
    use jacquard::aig::SimControlType;
    use jacquard::display::Bit;
    use jacquard::event_buffer::{Event, EventBuffer, EventType};
    use jacquard::flatten::DisplayArgBit;
    use std::io::Write;

    let state = States::new(script, snapshot);
    let raise = |events: &mut EventBuffer, event_type: EventType, message_id: u32| {
        events.push(Event {
            event_type: event_type as u32,
            message_id,
            cycle: cycle_i as u32,
            ..Default::default()
        });
    };

    for &(cell_id, pos, message_id, control_type) in &script.assertion_positions {
        if state.bit(0, pos) {
            let event_type = match control_type {
                None => EventType::AssertFail,
                Some(SimControlType::Stop) => EventType::Stop,
                Some(SimControlType::Finish) => EventType::Finish,
            };
            raise(events, event_type, message_id);
            clilog::debug!(
                "[cycle {}] Assertion condition fired: cell={}, pos={}, type={:?}",
                cycle_i,
                cell_id,
                pos,
                control_type
            );
        }
    }
    let mut text = Vec::new();
    for display in &script.display_positions {
        // As in Verilog, an unknown condition is false.
        if !state.bit(0, display.enable_pos) || state.is_x(0, display.enable_pos) {
            continue;
        }
        let arg = |&arg: &DisplayArgBit| match arg {
            DisplayArgBit::Constant(bit) => bit,
            DisplayArgBit::Signal(pos) if state.is_x(0, pos) => Bit::X,
            DisplayArgBit::Signal(pos) if state.bit(0, pos) => Bit::One,
            DisplayArgBit::Signal(_) => Bit::Zero,
        };
        let args: Vec<_> = display.args.iter().map(arg).collect();
        display.message.render(&args, time, &mut text);
        raise(events, EventType::Display, display.cell_id as u32);
    }
    if !text.is_empty() {
        std::io::stdout()
            .write_all(&text)
            .expect("can't write to stdout");
    }
}

/// Warn about each `$display` whose text is missing or differs from Verilog's.
fn report_display_limits(design: &jacquard::sim::setup::LoadedDesign) {
    let mut without_text = 0;
    for display in design.aig.displays.values() {
        let Some(message) = &display.message else {
            without_text += 1;
            continue;
        };
        let src = display.src.as_deref().unwrap_or("an unknown line");
        let src = src.split('|').next().unwrap_or(src);
        if display.unclocked {
            clilog::warn!(
                "The $display at {} isn't printed, because it doesn't run on a clock edge. It's in \
                 always_comb, an initial block, or the branch of an asynchronous reset.",
                src
            );
        } else if message.has_time_as_number() {
            clilog::warn!(
                "The $display at {} prints $time in the input VCD's time unit, not in the \
                 module's.",
                src
            );
        }
    }
    if without_text > 0 {
        clilog::warn!(
            "{} $display cells have no text, so only their cell numbers are printed. Yosys's \
             write_json gives it, in {} or the file that --json-path names. The cells need the \
             same names there as in the netlist.",
            without_text,
            design.json_path.display()
        );
    }
}

/// Log how long the simulation itself took. `benchmarks/ci/run.py` reads this line.
fn log_speed(cycles: usize, start: std::time::Instant) {
    let elapsed = start.elapsed().as_secs_f64();
    clilog::info!(
        "Simulated {} cycles in {:.3} s ({:.3} us each)",
        cycles,
        elapsed,
        elapsed * 1e6 / cycles.max(1) as f64
    );
}

/// Report the timing violations of a run whose kernel gathered all of its events in
/// one buffer. The bulk launch always runs every cycle, so there is nothing to stop.
#[cfg(any(feature = "cuda", feature = "hip"))]
fn drain_timing_events(
    script: &jacquard::flatten::FlattenedScriptV1,
    states: &[u32],
    events: &jacquard::event_buffer::EventBuffer,
    report_cfg: &TimingReportConfig,
    num_cycles: usize,
) {
    use jacquard::event_buffer::{process_events, AssertConfig, MAX_EVENTS};
    let Some(mut violations) = Violations::new(script, report_cfg) else {
        return;
    };
    if events.had_overflow() {
        clilog::warn!(
            "Timing event buffer overflowed (>{} events); some violations dropped",
            MAX_EVENTS
        );
    }
    violations.with_reporting(States::new(script, states), |stats, reporting| {
        process_events(
            events,
            &AssertConfig::default(),
            stats,
            reporting,
            |_, _, _| {},
        );
    });
    violations.report(num_cycles);
}

/// Log how the simulation ended.
fn report_end(
    control: &jacquard::event_buffer::SimControl,
    cycles: usize,
    stats: &jacquard::event_buffer::SimStats,
) {
    use jacquard::event_buffer::SimControl;
    match control {
        SimControl::Continue => clilog::info!("Simulation completed {} cycles", cycles),
        SimControl::Pause => {
            clilog::info!("Simulation paused at cycle {} ($stop encountered)", cycles)
        }
        SimControl::Terminate => clilog::info!(
            "Simulation terminated at cycle {} ($finish encountered)",
            cycles
        ),
    }
    if stats.assertion_failures > 0 {
        clilog::warn!("Total assertion failures: {}", stats.assertion_failures);
    }
}

/// Checks each cycle's assertions, `$stop`, `$finish` and `$display`, for backends
/// whose kernels don't raise events of their own in the same buffer.
struct StateEvents<'a> {
    script: &'a jacquard::flatten::FlattenedScriptV1,
    edge_times: &'a [u64],
    buffer: Box<jacquard::event_buffer::EventBuffer>,
    stats: jacquard::event_buffer::SimStats,
    control: jacquard::event_buffer::SimControl,
    ended_at: Option<usize>,
}

impl<'a> StateEvents<'a> {
    fn new(script: &'a jacquard::flatten::FlattenedScriptV1, edge_times: &'a [u64]) -> Self {
        Self {
            script,
            edge_times,
            buffer: Box::new(jacquard::event_buffer::EventBuffer::new()),
            stats: Default::default(),
            control: jacquard::event_buffer::SimControl::Continue,
            ended_at: None,
        }
    }

    /// Handle the events in `snapshot`, the state after `cycle_i`. Returns false
    /// if they end the simulation.
    fn check(&mut self, snapshot: &[u32], cycle_i: usize) -> bool {
        use jacquard::event_buffer::{process_events, AssertConfig, ReportingCtx, SimControl};
        if self.script.assertion_positions.is_empty() && self.script.display_positions.is_empty() {
            return true;
        }
        self.buffer.reset();
        let time = self.edge_times[cycle_i];
        raise_state_events(self.script, snapshot, cycle_i, time, &mut self.buffer);
        match process_events(
            &self.buffer,
            &AssertConfig::default(),
            &mut self.stats,
            ReportingCtx::default(),
            |_, _, _| {},
        ) {
            SimControl::Continue => true,
            SimControl::Pause => {
                self.control = SimControl::Pause;
                true
            }
            SimControl::Terminate => {
                self.control = SimControl::Terminate;
                self.ended_at = Some(cycle_i + 1);
                false
            }
        }
    }

    fn report(&self, cycles: usize) {
        report_end(&self.control, self.ended_at.unwrap_or(cycles), &self.stats);
    }
}

/// Simulate on the CPU, with code compiled from the AIG (Decision 0030).
///
/// `states` holds the inputs. The result adds each cycle's outputs to the next
/// snapshot, as the GPU backends do.
fn sim_cpu(
    design: &jacquard::sim::setup::LoadedDesign,
    mut states: Vec<u32>,
    edge_times: &[u64],
    threads: jacquard::compiled::threads::Threads,
    report_cfg: &TimingReportConfig,
) -> Vec<u32> {
    let script = &design.script;
    let num_cycles = edge_times.len();
    let start = std::time::Instant::now();
    // `sim` takes every input from the VCD, so no input is X.
    let model = jacquard::compiled::Model::new(&design.aig, script, false);
    let plan = model.plan();
    clilog::info!(
        "Compiled {} gates, {} flops and {} RAMs into {} chunks with {} clock domains in {:.2} s",
        plan.num_gates,
        plan.num_flops,
        plan.rams.len(),
        plan.chunk_ranges.len(),
        plan.domains.len(),
        start.elapsed().as_secs_f64()
    );

    if script.xprop_enabled {
        states = jacquard::sim::vcd_io::expand_states_for_xprop(&states, script);
    }
    let slot = script.effective_state_size() as usize;
    assert_eq!(states.len(), (num_cycles + 1) * slot);
    model.write_watched(&mut states[..slot]);
    let mut runner = jacquard::compiled::threads::Runner::new(&design.aig, script, model, threads);
    let mut events = StateEvents::new(script, edge_times);
    let mut violations = Violations::new(script, report_cfg);
    let mut cycles_completed = 0;

    let start = std::time::Instant::now();
    for cycle_i in 0..num_cycles {
        let changes = runner.step(&mut states, cycle_i);
        cycles_completed = cycle_i + 1;
        if let Some(violations) = &mut violations {
            let states = States::new(script, &states[..(cycle_i + 2) * slot]);
            violations.check(states, cycle_i, changes);
        }
        if !events.check(&states[(cycle_i + 1) * slot..][..slot], cycle_i) {
            break;
        }
    }
    log_speed(cycles_completed, start);
    runner.report();
    events.report(cycles_completed);
    if let Some(violations) = violations {
        violations.report(cycles_completed);
    }
    states
}

#[cfg(feature = "metal")]
fn sim_metal(
    design: &jacquard::sim::setup::LoadedDesign,
    input_states: &[u32],
    edge_times: &[u64],
    report_cfg: &TimingReportConfig,
) -> Vec<u32> {
    use jacquard::event_buffer::{
        process_events, AssertConfig, EventBuffer, ReportingCtx, SimControl, SimStats, TimingChecks,
    };
    use jacquard::path_timing::States;
    use metal::{Device as MTLDevice, MTLResourceOptions, MTLSize};
    use ulib::{AsUPtr, AsUPtrMut, Device, UVec};

    /// Enough to hide the time it takes to start a cycle and to notice its end.
    const CYCLES_IN_FLIGHT: usize = 8;

    let script = &design.script;

    let timing = script.path_timing.as_ref();
    let mut value_check = timing.map(|timing| timing.value_check());

    let mut report_builder = report_cfg.make_builder();

    // Initialize Metal
    let mtl_device = MTLDevice::system_default().expect("No Metal device found");
    clilog::info!("Using Metal device: {}", mtl_device.name());

    // Embed the Metal kernel library at compile time (not a runtime build-tree
    // path) so a shipped / `cargo binstall`ed binary is relocatable — the same
    // pattern the cosim path uses (src/sim/cosim/metal.rs). Loading it from
    // `env!("METALLIB_PATH")` at runtime breaks any relocated binary, whose
    // build tree doesn't exist. See ADR 0018, distribution.md (Phase 1a).
    const METALLIB_BYTES: &[u8] = include_bytes!(env!("METALLIB_PATH"));
    let library = mtl_device
        .new_library_with_data(METALLIB_BYTES)
        .expect("Failed to load embedded metallib");
    let pipeline_state =
        jacquard::sim::metal_kernel::simulate_stage_pipeline(&mtl_device, &library, script);
    let command_queue = mtl_device.new_command_queue();

    let device = Device::Metal(0);
    let num_cycles = edge_times.len();

    // When xprop is enabled, expand the value-only state buffer to include X-mask
    let slot = script.effective_state_size() as usize;
    let initial_states = |values: &[u32]| {
        if script.xprop_enabled {
            jacquard::sim::vcd_io::expand_states_for_xprop(values, script)
        } else {
            values.to_vec()
        }
    };
    let mut input_states_uvec: UVec<_> = initial_states(input_states).into();
    input_states_uvec.as_mut_uptr(device);
    let mut sram_storage: UVec<u32> = UVec::new_zeroed(script.sram_storage_size as usize, device);
    // SRAM X-mask shadow: all 0xFFFFFFFF (unknown) initially when xprop enabled
    let sram_xmask_size = if script.xprop_enabled {
        script.sram_storage_size as usize
    } else {
        1 // Metal requires non-zero buffer; kernel checks is_x_capable before reading
    };
    let mut sram_xmask: UVec<u32> = if script.xprop_enabled {
        // Build on CPU then transfer to GPU — UVec::new_filled() doesn't support Metal/CUDA devices
        let v: UVec<u32> = vec![0xFFFF_FFFFu32; sram_xmask_size].into();
        v
    } else {
        UVec::new_zeroed(sram_xmask_size, device)
    };

    // Get Metal buffer pointers
    let blocks_start_ptr = script.blocks_start.as_uptr(device);
    let blocks_data_ptr = script.blocks_data.as_uptr(device);
    let sram_data_ptr = sram_storage.as_mut_uptr(device);
    let sram_xmask_ptr = sram_xmask.as_mut_uptr(device);
    let states_ptr = input_states_uvec.as_mut_uptr(device);

    let blocks_start_buffer = mtl_device.new_buffer_with_bytes_no_copy(
        blocks_start_ptr as *const _,
        (script.blocks_start.len() * std::mem::size_of::<usize>()) as u64,
        MTLResourceOptions::StorageModeShared,
        None,
    );
    let blocks_data_buffer = mtl_device.new_buffer_with_bytes_no_copy(
        blocks_data_ptr as *const _,
        (script.blocks_data.len() * std::mem::size_of::<u32>()) as u64,
        MTLResourceOptions::StorageModeShared,
        None,
    );
    let sram_data_buffer = mtl_device.new_buffer_with_bytes_no_copy(
        sram_data_ptr as *mut _ as *const _,
        (sram_storage.len() * std::mem::size_of::<u32>()) as u64,
        MTLResourceOptions::StorageModeShared,
        None,
    );
    let states_buffer = mtl_device.new_buffer_with_bytes_no_copy(
        states_ptr as *mut _ as *const _,
        (input_states_uvec.len() * std::mem::size_of::<u32>()) as u64,
        MTLResourceOptions::StorageModeShared,
        None,
    );
    let sram_xmask_buffer = mtl_device.new_buffer_with_bytes_no_copy(
        sram_xmask_ptr as *mut _ as *const _,
        (sram_xmask.len() * std::mem::size_of::<u32>()) as u64,
        MTLResourceOptions::StorageModeShared,
        None,
    );

    let timing_buffer = timing.map(|t| {
        let buf = t.violation_masks(script.reg_io_state_size as usize);
        mtl_device.new_buffer_with_data(
            buf.as_ptr() as *const _,
            (buf.len() * std::mem::size_of::<u32>()) as u64,
            MTLResourceOptions::StorageModeShared,
        )
    });

    #[repr(C)]
    struct SimParams {
        num_blocks: u64,
        num_major_stages: u64,
        num_cycles: u64,
        state_size: u64,
        current_cycle: u64,
        current_stage: u64,
    }

    let assert_config = AssertConfig::default();
    let mut sim_stats = SimStats::default();
    let mut cycles_completed = 0;
    let mut final_control = SimControl::Continue;

    let timer_sim = clilog::stimer!("simulation");
    let start = std::time::Instant::now();

    // Send cycles ahead of the one being checked, so the CPU and GPU don't wait for
    // each other on every cycle. Each has its own events, which are read in order.
    let submit = |cycle_i: usize, events: &metal::Buffer| {
        // Without a pool, Metal's objects for every cycle would stay until the end.
        objc::rc::autoreleasepool(|| {
            let command_buffer = command_queue.new_command_buffer();
            let encoder = command_buffer.new_compute_command_encoder();
            encoder.set_compute_pipeline_state(&pipeline_state);
            encoder.set_buffer(0, Some(&blocks_start_buffer), 0);
            encoder.set_buffer(1, Some(&blocks_data_buffer), 0);
            encoder.set_buffer(2, Some(&sram_data_buffer), 0);
            encoder.set_buffer(3, Some(&states_buffer), 0);
            encoder.set_buffer(5, Some(events), 0);
            // Buffer slot 6: timing masks
            encoder.set_buffer(6, timing_buffer.as_ref().map(|v| &**v), 0);
            // Buffer slot 7: SRAM X-mask shadow
            encoder.set_buffer(7, Some(&sram_xmask_buffer), 0);
            // The encoder runs its dispatches in order, so each stage sees the last.
            for stage_i in 0..script.num_major_stages {
                let params = SimParams {
                    num_blocks: script.num_blocks as u64,
                    num_major_stages: script.num_major_stages as u64,
                    num_cycles: num_cycles as u64,
                    state_size: slot as u64,
                    current_cycle: cycle_i as u64,
                    current_stage: stage_i as u64,
                };
                encoder.set_bytes(
                    4,
                    std::mem::size_of::<SimParams>() as u64,
                    &params as *const SimParams as *const _,
                );
                encoder.dispatch_thread_groups(
                    MTLSize::new(script.num_blocks as u64, 1, 1),
                    MTLSize::new(256, 1, 1),
                );
            }
            encoder.end_encoding();
            command_buffer.commit();
            command_buffer.to_owned()
        })
    };
    let event_buffers: [metal::Buffer; CYCLES_IN_FLIGHT] = std::array::from_fn(|_| {
        let size = std::mem::size_of::<EventBuffer>() as u64;
        mtl_device.new_buffer(size, MTLResourceOptions::StorageModeShared)
    });
    let events_of = |cycle_i: usize| &event_buffers[cycle_i % CYCLES_IN_FLIGHT];
    let mut in_flight = std::collections::VecDeque::new();

    for cycle_i in 0..num_cycles {
        while in_flight.len() < CYCLES_IN_FLIGHT && cycle_i + in_flight.len() < num_cycles {
            let next = cycle_i + in_flight.len();
            let buffer = events_of(next);
            // SAFETY: the last cycle that used this buffer has been checked.
            unsafe { (*(buffer.contents() as *const EventBuffer)).reset() };
            in_flight.push_back(submit(next, buffer));
        }
        let command_buffer = in_flight.pop_front().expect("a cycle in flight");
        command_buffer.wait_until_completed();
        // SAFETY: the GPU has finished with them.
        let events = unsafe { &mut *(events_of(cycle_i).contents() as *mut EventBuffer) };

        // SAFETY: the cycles still in flight only write the states after this one.
        let states = unsafe { std::slice::from_raw_parts(states_ptr, (cycle_i + 2) * slot) };
        let time = edge_times[cycle_i];
        let snapshot = &states[(cycle_i + 1) * slot..];
        raise_state_events(script, snapshot, cycle_i, time, events);

        // Process events
        let mut violation_observer_closure = report_builder
            .as_mut()
            .map(|b| move |v: jacquard::timing_report::ViolationRecord| b.observe(v));
        let reporting = ReportingCtx {
            timing: timing
                .zip(value_check.as_mut())
                .map(|(timing, value_check)| TimingChecks {
                    timing,
                    value_check,
                    states: States::new(script, states),
                }),
            violation_observer: violation_observer_closure
                .as_mut()
                .map(|f| f as &mut dyn FnMut(jacquard::timing_report::ViolationRecord)),
        };
        let control = process_events(
            events,
            &assert_config,
            &mut sim_stats,
            reporting,
            |msg_id, cycle, _data| {
                clilog::debug!("[cycle {}] Event processed: message id={}", cycle, msg_id);
            },
        );

        cycles_completed = cycle_i + 1;

        match control {
            SimControl::Continue => {}
            SimControl::Pause => {
                final_control = SimControl::Pause;
            }
            SimControl::Terminate => {
                final_control = SimControl::Terminate;
                break;
            }
        }
    }

    for command_buffer in &in_flight {
        command_buffer.wait_until_completed();
    }
    clilog::finish!(timer_sim);
    log_speed(cycles_completed, start);

    report_end(&final_control, cycles_completed, &sim_stats);
    log_ruled_out(&sim_stats);

    if let Some(builder) = report_builder {
        report_cfg.emit_report(builder, &sim_stats, cycles_completed as u32);
    }

    let mut states = input_states_uvec[..].to_vec();
    // Undo the cycles that ran after the one that ended the simulation, because the
    // callers aren't told where it ended.
    let first = cycles_completed + 1;
    let last = first + in_flight.len();
    let value_slot = script.reg_io_state_size as usize;
    let inputs = &input_states[first * value_slot..last * value_slot];
    states[first * slot..last * slot].copy_from_slice(&initial_states(inputs));
    states
}

#[cfg(feature = "cuda")]
fn sim_cuda(
    design: &jacquard::sim::setup::LoadedDesign,
    input_states: &[u32],
    edge_times: &[u64],
    report_cfg: &TimingReportConfig,
) -> Vec<u32> {
    use jacquard::event_buffer::{AssertConfig, SimStats};
    use ulib::{AsUPtrMut, Device, UVec};

    mod ucci {
        include!(concat!(env!("OUT_DIR"), "/uccbind/kernel_v1.rs"));
    }

    let script = &design.script;
    let device = Device::CUDA(0);
    let num_cycles = edge_times.len();

    // When xprop is enabled, expand the value-only state buffer to include X-mask
    let mut expanded_states = if script.xprop_enabled {
        jacquard::sim::vcd_io::expand_states_for_xprop(input_states, script)
    } else {
        input_states.to_vec()
    };
    let mut input_states_uvec: UVec<_> = expanded_states.into();
    input_states_uvec.as_mut_uptr(device);
    let mut sram_storage = UVec::new_zeroed(script.sram_storage_size as usize, device);
    // SRAM X-mask shadow: all 0xFFFFFFFF (unknown) initially when xprop enabled
    let sram_xmask_size = if script.xprop_enabled {
        script.sram_storage_size as usize
    } else {
        1 // Kernel checks is_x_capable before reading
    };
    let mut sram_xmask: UVec<u32> = if script.xprop_enabled {
        // Build on CPU then transfer to GPU — UVec::new_filled() doesn't support Metal/CUDA devices
        let v: UVec<u32> = vec![0xFFFF_FFFFu32; sram_xmask_size].into();
        v
    } else {
        UVec::new_zeroed(sram_xmask_size, device)
    };

    // Launch GPU simulation
    device.synchronize();
    let timer_sim = clilog::stimer!("simulation");
    let start = std::time::Instant::now();

    // #104: when the design has timing, dispatch the *timed* launcher
    // (event buffer + violation masks) and drain setup/hold violations into the
    // timing report. The CUDA path is a single bulk cooperative launch over all
    // cycles, so unlike Metal's per-cycle loop the event buffer is drained once
    // post-run (each event is stamped with its cycle by the kernel).
    if let Some(timing) = script.path_timing.as_ref() {
        use jacquard::event_buffer::EventBuffer;

        // Marshal the EventBuffer across the FFI as raw bytes: the generated
        // binding takes `impl AsUPtrMut<u8>` and `EventBuffer` (atomics) is not
        // `UniversalCopy`. The GPU overwrites the whole buffer, so we send a
        // zeroed UVec and copy the result back into an aligned `Box` afterward
        // for type-safe field access (no alignment assumptions on the backing).
        let ev_size = std::mem::size_of::<EventBuffer>();
        let mut event_uvec: UVec<u8> = UVec::new_zeroed(ev_size, device);
        let mut masks: UVec<u32> = timing
            .violation_masks(script.reg_io_state_size as usize)
            .into();

        ucci::simulate_v1_noninteractive_timed(
            script.num_blocks,
            script.num_major_stages,
            &script.blocks_start,
            &script.blocks_data,
            &mut sram_storage,
            &mut sram_xmask,
            num_cycles,
            script.effective_state_size() as usize,
            &mut input_states_uvec,
            &mut masks,
            &mut event_uvec,
            script.xprop_enabled as u32,
            device,
        );
        device.synchronize();
        clilog::finish!(timer_sim);
        log_speed(num_cycles, start);

        // Copy the GPU-updated event buffer back into an aligned struct.
        let mut event_box = Box::new(EventBuffer::new());
        unsafe {
            std::ptr::copy_nonoverlapping(
                event_uvec[..].as_ptr(),
                &mut *event_box as *mut EventBuffer as *mut u8,
                ev_size,
            );
        }
        drain_timing_events(
            script,
            &input_states_uvec[..],
            &event_box,
            report_cfg,
            num_cycles,
        );
    } else {
        ucci::simulate_v1_noninteractive_simple_scan(
            script.num_blocks,
            script.num_major_stages,
            &script.blocks_start,
            &script.blocks_data,
            &mut sram_storage,
            &mut sram_xmask,
            num_cycles,
            script.effective_state_size() as usize,
            &mut input_states_uvec,
            script.xprop_enabled as u32,
            device,
        );
        device.synchronize();
        clilog::finish!(timer_sim);
        log_speed(num_cycles, start);
    }

    let slot = script.effective_state_size() as usize;
    let mut events = StateEvents::new(script, edge_times);
    for (cycle_i, snapshot) in input_states_uvec[slot..].chunks(slot).enumerate() {
        if !events.check(snapshot, cycle_i) {
            break;
        }
    }
    events.report(num_cycles);

    input_states_uvec[..].to_vec()
}

#[cfg(feature = "hip")]
fn sim_hip(
    design: &jacquard::sim::setup::LoadedDesign,
    input_states: &[u32],
    edge_times: &[u64],
    report_cfg: &TimingReportConfig,
) -> Vec<u32> {
    use jacquard::event_buffer::{AssertConfig, SimStats};
    use ulib::{AsUPtrMut, Device, UVec};

    mod ucci_hip {
        include!(concat!(env!("OUT_DIR"), "/uccbind/kernel_v1_hip.rs"));
    }

    let script = &design.script;
    let device = Device::HIP(0);
    let num_cycles = edge_times.len();

    // When xprop is enabled, expand the value-only state buffer to include X-mask
    let mut expanded_states = if script.xprop_enabled {
        jacquard::sim::vcd_io::expand_states_for_xprop(input_states, script)
    } else {
        input_states.to_vec()
    };
    let mut input_states_uvec: UVec<_> = expanded_states.into();
    input_states_uvec.as_mut_uptr(device);
    let mut sram_storage = UVec::new_zeroed(script.sram_storage_size as usize, device);
    // SRAM X-mask shadow: all 0xFFFFFFFF (unknown) initially when xprop enabled
    let sram_xmask_size = if script.xprop_enabled {
        script.sram_storage_size as usize
    } else {
        1 // Kernel checks is_x_capable before reading
    };
    let mut sram_xmask: UVec<u32> = if script.xprop_enabled {
        let v: UVec<u32> = vec![0xFFFF_FFFFu32; sram_xmask_size].into();
        v
    } else {
        UVec::new_zeroed(sram_xmask_size, device)
    };

    // Launch GPU simulation
    device.synchronize();
    let timer_sim = clilog::stimer!("simulation");
    let start = std::time::Instant::now();

    // #104: timed launcher (event buffer + violation masks) when timing is on.
    // See sim_cuda for the rationale (single bulk launch → drain events once).
    if let Some(timing) = script.path_timing.as_ref() {
        use jacquard::event_buffer::EventBuffer;

        let mut event_box = Box::new(EventBuffer::new());
        let ev_size = std::mem::size_of::<EventBuffer>();
        let mut event_uvec: UVec<u8> = unsafe {
            std::slice::from_raw_parts(&*event_box as *const EventBuffer as *const u8, ev_size)
        }
        .to_vec()
        .into();
        let mut masks: UVec<u32> = timing
            .violation_masks(script.reg_io_state_size as usize)
            .into();

        ucci_hip::simulate_v1_noninteractive_timed(
            script.num_blocks,
            script.num_major_stages,
            &script.blocks_start,
            &script.blocks_data,
            &mut sram_storage,
            &mut sram_xmask,
            num_cycles,
            script.effective_state_size() as usize,
            &mut input_states_uvec,
            &mut masks,
            &mut event_uvec,
            script.xprop_enabled as u32,
            device,
        );
        device.synchronize();
        clilog::finish!(timer_sim);
        log_speed(num_cycles, start);

        unsafe {
            std::ptr::copy_nonoverlapping(
                event_uvec[..].as_ptr(),
                &mut *event_box as *mut EventBuffer as *mut u8,
                ev_size,
            );
        }
        drain_timing_events(
            script,
            &input_states_uvec[..],
            &event_box,
            report_cfg,
            num_cycles,
        );
    } else {
        ucci_hip::simulate_v1_noninteractive_simple_scan(
            script.num_blocks,
            script.num_major_stages,
            &script.blocks_start,
            &script.blocks_data,
            &mut sram_storage,
            &mut sram_xmask,
            num_cycles,
            script.effective_state_size() as usize,
            &mut input_states_uvec,
            script.xprop_enabled as u32,
            device,
        );
        device.synchronize();
        clilog::finish!(timer_sim);
        log_speed(num_cycles, start);
    }

    let slot = script.effective_state_size() as usize;
    let mut events = StateEvents::new(script, edge_times);
    for (cycle_i, snapshot) in input_states_uvec[slot..].chunks(slot).enumerate() {
        if !events.check(snapshot, cycle_i) {
            break;
        }
    }
    events.report(num_cycles);

    input_states_uvec[..].to_vec()
}

fn cmd_dump_paths(args: DumpPathsArgs) {
    use jacquard::sim::setup;

    clilog::info!("Loading design for critical path analysis...");
    let timer = clilog::stimer!("load_design");

    let design_args = DesignArgs {
        netlist_verilog: args.netlist_verilog.clone(),
        top_module: args.top_module.clone(),
        level_split: Vec::new(), // It isn't partitioned
        num_blocks: 1,           // Not needed for path analysis
        json_path: None,
        timing: args.timing.clone(),
        xprop: false,
        xprop_undriven_inputs: false,
        cell_library: args.cell_library.clone(),
        cell_descriptor: args.cell_descriptor.clone(),
        bundled_descriptor: args.bundled_descriptor.clone(),
        trace_signals: None,
        extra_observable_signals: Vec::new(),
        direct_outputs: false,
        // dump-paths is static timing analysis; no reactive scheduler, so no
        // derived-clock cut.
        derived_clock_nets: Vec::new(),
        testbench: None,
    };

    let paths = setup::worst_paths(&design_args, args.limit.get());
    clilog::finish!(timer);

    if args.json {
        let json = serde_json::to_string_pretty(&paths).expect("paths as JSON");
        println!("{json}");
    } else {
        print!("{paths}");
    }
}

/// Emit the design's X-source set as JSON. No GPU — builds only the static
/// NetlistDB + AIG, then enumerates DFF/SRAM/undriven-input X-sources.
fn cmd_xsources(args: XsourcesArgs) {
    use jacquard::sim::setup::build_netlist_and_aig;
    use jacquard::sim::x_sources::{compute_x_source_manifest, XSourceKind};
    use jacquard::testbench::TestbenchConfig;

    let (netlistdb, aig) = build_netlist_and_aig(
        &args.netlist_verilog,
        args.top_module.as_deref(),
        &args.cell_library,
        args.cell_descriptor.as_deref(),
        args.bundled_descriptor.as_deref(),
        // xsources is a static X-source enumeration; no derived-clock cut needed.
        &[],
    );

    let config: Option<TestbenchConfig> = args.config.as_ref().map(|path| {
        let file = std::fs::File::open(path)
            .unwrap_or_else(|e| panic!("opening config {}: {e}", path.display()));
        serde_json::from_reader(std::io::BufReader::new(file))
            .unwrap_or_else(|e| panic!("parsing config {}: {e}", path.display()))
    });

    let manifest = compute_x_source_manifest(
        &netlistdb,
        &aig,
        config.as_ref(),
        &args.netlist_verilog.to_string_lossy(),
    );

    // Per-kind summary on stderr (stdout stays clean JSON when piped).
    let count = |k: XSourceKind| manifest.x_sources.iter().filter(|s| s.kind == k).count();
    clilog::info!(
        "X-sources: {} total — {} unreset-dff, {} reset-dff, {} sram-read, {} undriven-input{}",
        manifest.x_sources.len(),
        count(XSourceKind::UnresetDff),
        count(XSourceKind::ResetDff),
        count(XSourceKind::SramRead),
        count(XSourceKind::UndrivenInput),
        if manifest.undriven_inputs_classified {
            ""
        } else {
            " (pass --config to classify undriven inputs)"
        }
    );

    let json = serde_json::to_string_pretty(&manifest).expect("serialize X-source manifest");
    match args.output.as_ref() {
        Some(path) => {
            std::fs::write(path, format!("{json}\n"))
                .unwrap_or_else(|e| panic!("writing {}: {e}", path.display()));
            clilog::info!(
                "Wrote {} X-source(s) to {}",
                manifest.x_sources.len(),
                path.display()
            );
        }
        None => println!("{json}"),
    }
}

fn main() {
    clilog::init_stderr_color_debug();
    clilog::set_max_print_count(clilog::Level::Warn, "NL_SV_LIT", 1);
    let cli = Cli::parse();
    #[cfg(feature = "hip")]
    jacquard::sim::amd_idle::keep_writes();

    match cli.command {
        Commands::Sim(args) => cmd_sim(args),
        Commands::Cosim(args) => cmd_cosim(args),
        Commands::DumpPaths(args) => cmd_dump_paths(args),
        Commands::Xsources(args) => cmd_xsources(args),
        Commands::JtagOpenocdConfig(args) => cmd_jtag_openocd_config(args),
    }
}

/// Emit a working OpenOCD `remote_bitbang` config for `cosim
/// --jtag-server`. Pure string generation — no design/GPU needed.
fn cmd_jtag_openocd_config(args: JtagOpenocdConfigArgs) {
    // Bound as locals so the format string captures them implicitly —
    // one place to keep template and values in sync.
    let JtagOpenocdConfigArgs {
        host,
        irlen,
        chipname,
        dmi_timeout,
        port,
        ..
    } = &args;
    let expected_id = args
        .expected_id
        .as_deref()
        .map(|id| format!(" -expected-id {id}"))
        .unwrap_or_default();
    let cfg = format!(
        "# SPDX-License-Identifier: Apache-2.0\n\
         # OpenOCD config generated by `jacquard jtag-openocd-config`.\n\
         # Drives a Jacquard `cosim --jtag-server` over remote_bitbang.\n\
         # Start the server, then: openocd -f openocd.cfg\n\
         \n\
         adapter driver remote_bitbang\n\
         remote_bitbang host {host}\n\
         remote_bitbang port {port}\n\
         transport select jtag\n\
         # The Jacquard server has no notion of clock speed (the client\n\
         # paces every bit), so adapter speed is nominal.\n\
         adapter speed 1\n\
         \n\
         set _CHIPNAME {chipname}\n\
         jtag newtap $_CHIPNAME cpu -irlen {irlen}{expected_id}\n\
         set _TARGETNAME $_CHIPNAME.cpu\n\
         target create $_TARGETNAME riscv -chain-position $_TARGETNAME\n\
         \n\
         # GPU cosim steps one bitbang transaction per edge while a client\n\
         # is attached — keep the DMI timeout generous.\n\
         riscv set_command_timeout_sec {dmi_timeout}\n\
         \n\
         init\n\
         # Bare DTM+DM fixtures with no real hart will stop here at MISA;\n\
         # `riscv dmi_read`/`dmi_write` still work. A real hart examines\n\
         # fully — uncomment to halt it:\n\
         # reset halt\n",
    );
    match args.output.as_ref() {
        Some(path) => {
            std::fs::write(path, &cfg)
                .unwrap_or_else(|e| panic!("failed to write {}: {e}", path.display()));
            clilog::info!("Wrote OpenOCD config → {}", path.display());
        }
        None => print!("{cfg}"),
    }
}

#[allow(unused_variables)]
fn cmd_cosim(args: CosimArgs) {
    {
        use jacquard::sim::cosim::{CosimOpts, EdgeSkipping};
        use jacquard::sim::setup;
        use jacquard::testbench::TestbenchConfig;

        // Load testbench config
        let file = std::fs::File::open(&args.config).expect("Failed to open config file");
        let reader = std::io::BufReader::new(file);
        let mut config: TestbenchConfig =
            serde_json::from_reader(reader).expect("Failed to parse config JSON");
        let timing = args.timing.options();
        if let Some(period) = timing.clock_period_ps {
            if let Err(e) = config.set_clock_period(period, timing.override_sdc_period_ps) {
                usage_error(format_args!("--clock-period: {e}"));
            }
        }
        if args.gpu_profile && (args.timing.report.requested() || args.output_vcd.is_some()) {
            usage_error(format_args!(
                "--gpu-profile only measures the kernels, so it doesn't work with --output-vcd, \
                 --timing-report or --timing-summary"
            ));
        }
        if args.timing.timed && args.output_vcd.is_none() && !args.timing.report.requested() {
            usage_error(format_args!(
                "--timed puts arrival times in the output VCD, so it needs --output-vcd"
            ));
        }
        clilog::info!("Loaded testbench config: {:?}", config);

        let on_cpu = args.backend == SimBackend::Cpu;
        if on_cpu {
            args.refuse_unsupported_on_cpu(&config);
        }

        // The positional netlist argument always wins; config.netlist_path
        // is informational here. Warn on a mismatch so the logs (which echo
        // the config) don't silently describe a different file than the one
        // actually being simulated — a real foot-gun when reusing a config.
        if let Some(cfg_netlist) = config.netlist_path.as_deref() {
            let cfg_path = std::path::Path::new(cfg_netlist);
            let arg_path = args.netlist_verilog.as_path();
            let same = match (cfg_path.canonicalize(), arg_path.canonicalize()) {
                (Ok(a), Ok(b)) => a == b,
                _ => cfg_path == arg_path,
            };
            if !same {
                clilog::warn!(
                    "config netlist_path ({}) differs from the positional netlist \
                     argument ({}) — the positional argument is what runs; \
                     config.netlist_path is ignored.",
                    cfg_netlist,
                    arg_path.display()
                );
            }
        }

        // The flash models only honour quad_write_cmd on a writable store, so
        // without `writable` the command is silently ignored.
        for (idx, mem) in config.effective_qspi_memory().iter().enumerate() {
            if mem.quad_write_cmd.is_some() && !mem.writable {
                clilog::warn!(
                    "QSPI memory {} sets quad_write_cmd but not writable; \
                     its quad writes will be ignored.",
                    idx
                );
            }
        }

        // Derived (on-die divided) clocks (gpu-eda/Jacquard#185): collect the
        // `net` of every `clocks[]` entry that declares one, so the clock
        // tracer stops there and takes the clock's edges from its divider.
        let derived_clock_nets = config.derived_clock_nets();

        // ADR 0021 §1: classify the input (gate-level netlist vs behavioral
        // RTL) and, for RTL, synthesize transparently. Returns the path to load.
        let dispatch = setup::InputDispatch {
            force_rtl: args.rtl,
            force_netlist: args.netlist,
            emit_synth: args.emit_synth.clone(),
            yosys_wasm: args.yosys_wasm.clone(),
            top_module: args.top_module.clone(),
            has_cell_hint: args.cell_descriptor.is_some()
                || !args.cell_library.is_empty()
                || args.bundled_descriptor.is_some(),
        };
        let netlist_path = match setup::resolve_netlist_input(&args.netlist_verilog, &dispatch) {
            Ok(p) => p,
            Err(e) => {
                clilog::error!("{e:#}");
                std::process::exit(1);
            }
        };

        let design_args = DesignArgs {
            netlist_verilog: netlist_path.clone(),
            top_module: args.top_module.clone(),
            level_split: args.level_split.clone(),
            num_blocks: args.num_blocks,
            json_path: None,
            timing: timing.clone(),
            xprop: args.xprop,
            xprop_undriven_inputs: args.xprop,
            cell_library: args.cell_library.clone(),
            cell_descriptor: args.cell_descriptor.clone(),
            bundled_descriptor: args.bundled_descriptor.clone(),
            trace_signals: args.trace_signals.clone(),
            extra_observable_signals: config.observed_nets(),
            direct_outputs: false,
            derived_clock_nets,
            testbench: Some(config.clone()),
        };

        let mut design = if on_cpu {
            setup::load_design_io_only(&design_args)
        } else {
            setup::load_design(&design_args)
        };

        let displays = design.aig.displays.len();
        if displays > 0 {
            clilog::warn!(
                "cosim doesn't print the text of $display, which this design has {} of.",
                displays
            );
        }

        // Its clocks now all have a period.
        let config = design.testbench.take().expect("cosim has a config");

        let report = &args.timing.report;
        let timing_report = (report.requested())
            .then(|| report.config(&args.netlist_verilog, &args.config, &timing, &design));

        let opts = CosimOpts {
            timing_report,
            max_clock_edges: args.max_clock_edges,
            num_blocks: args.num_blocks,
            flash_verbose: args.flash_verbose,
            check_with_cpu: args.check_with_cpu,
            gpu_profile: args.gpu_profile,
            stimulus_vcd: args.stimulus_vcd.clone(),
            output_vcd: args.output_vcd.clone(),
            timed: args.timing.timed,
            dump_dff: args.dump_dff.clone(),
            dump_dff_cycles: args.dump_dff_cycles,
            jtag_replay: args.jtag_replay.clone(),
            jtag_server: args.jtag_server,
            jtag_reconnect: args.jtag_reconnect,
            jtag_hold_cycles: args.jtag_hold_cycles,
            run_params: args.run_params.clone(),
            bus_trace_csv: args.bus_trace_csv.clone(),
            cosim_perf_json: args.cosim_perf_json.clone(),
            checkpoint_out: args.checkpoint_out.clone(),
            checkpoint_at: args.checkpoint_at.clone(),
            checkpoint_every: args.checkpoint_every,
            restore: args.restore.clone(),
            edge_skipping: if args.no_edge_skipping {
                EdgeSkipping::Off
            } else {
                EdgeSkipping::Auto
            },
        };

        if on_cpu {
            let result = jacquard::sim::cosim::run_cosim_compiled(&mut design, &config, opts);
            std::process::exit(if result.passed { 0 } else { 1 });
        }

        // The highest-priority GPU feature that was built wins: metal, cuda, hip.
        // Without one, the CPU reference backend interprets the GPU's script.
        #[cfg(feature = "metal")]
        let result = jacquard::sim::cosim::run_cosim(&mut design, &config, &opts);
        #[cfg(all(feature = "cuda", not(feature = "metal")))]
        let result = jacquard::sim::cosim::run_cosim_cuda(&mut design, &config, &opts);
        #[cfg(all(feature = "hip", not(feature = "metal"), not(feature = "cuda")))]
        let result = jacquard::sim::cosim::run_cosim_hip(&mut design, &config, &opts);
        #[cfg(not(any(feature = "metal", feature = "cuda", feature = "hip")))]
        let result = jacquard::sim::cosim::run_cosim_cpu(&mut design, &config, &opts);
        std::process::exit(if result.passed { 0 } else { 1 });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removed_options_say_what_to_use() {
        let sim = ["sim", "a.v", "in.vcd", "out.vcd", "1"];
        let dump_paths = ["dump-paths", "a.v"];
        for (command, option, advice) in [
            (&sim[..], "--enable-timing", "dump-paths"),
            (&sim[..], "--timing-clock-period", "--clock-period"),
            (&sim[..], "--timing-report-violations", "--timing-summary"),
            (&sim[..], "--timing-corner", "--corner"),
            (&sim[..], "--sdf-corner", "setup uses the latest"),
            (&sim[..], "--sdf-debug", "leave it out"),
            (&dump_paths[..], "--sdf-corner", "setup uses the latest"),
            (&dump_paths[..], "--level-split", "leave it out"),
        ] {
            let with_value = format!("{option}=1000");
            for given in [&[option][..], &[option, "1000"], &[&with_value]] {
                let args = ["jacquard"].iter().chain(command).chain(given);
                let error = Cli::try_parse_from(args)
                    .err()
                    .expect("an error")
                    .to_string();
                let (_, after) = error.split_once("this option was removed. ").unwrap();
                assert!(after.contains(advice), "{error}");
            }
        }
    }

    /// Decision 0038: a timing option is the same in every command that has it.
    #[test]
    fn commands_have_the_same_timing_options() {
        use clap::CommandFactory;
        let cli = Cli::command();
        let options = |command: &str| {
            let command = cli.find_subcommand(command).unwrap();
            let visible = command.get_arguments().filter(|arg| !arg.is_hide_set());
            visible
                .map(|arg| (arg.get_id().to_string(), arg.clone()))
                .collect::<std::collections::BTreeMap<_, _>>()
        };
        let (sim, cosim, dump_paths) = (options("sim"), options("cosim"), options("dump-paths"));
        let sources = [
            "timing_ir",
            "sdf",
            "sdc",
            "liberty",
            "corner",
            "clock_period",
            "override_sdc_period",
        ];
        let simulated = [
            "timed",
            "timing_report",
            "timing_summary",
            "timing_report_max_violations",
        ];
        let same = |a: &clap::Arg, b: &clap::Arg| {
            let text = |arg: &clap::Arg| {
                let help = (arg.get_help(), arg.get_long_help());
                format!(
                    "{help:?} {:?} {:?}",
                    arg.get_value_names(),
                    arg.get_action()
                )
            };
            assert_eq!(text(a), text(b));
        };
        for name in sources {
            same(&sim[name], &cosim[name]);
            same(&sim[name], &dump_paths[name]);
        }
        for name in simulated {
            same(&sim[name], &cosim[name]);
            assert!(!dump_paths.contains_key(name), "{name}");
        }
        // One that only some of them have would be missing from the lists above.
        for (name, _) in sim.iter().chain(&cosim).chain(&dump_paths) {
            let words = [
                "timing", "timed", "sdf", "sdc", "liberty", "corner", "period",
            ];
            if words.iter().any(|word| name.contains(word)) {
                let listed = sources.iter().chain(&simulated).any(|known| known == name);
                assert!(listed, "{name} isn't shared");
            }
        }
    }

    #[test]
    fn timing_options_that_need_each_other() {
        for command in [
            &["sim", "a.v", "in.vcd", "out.vcd", "1"][..],
            &["cosim", "a.v", "--config", "c.json"],
            &["dump-paths", "a.v"],
        ] {
            let parses = |options: &str| {
                let args = ["jacquard"].into_iter().chain(command.iter().copied());
                Cli::try_parse_from(args.chain(options.split(' '))).is_ok()
            };
            assert!(parses(
                "--sdf d.sdf --liberty l.lib --sdc d.sdc --corner slow"
            ));
            assert!(parses(
                "--timing-ir d.jtir --clock-period 9 --override-sdc-period 8"
            ));
            assert!(!parses("--sdf d.sdf --timing-ir d.jtir"));
            assert!(!parses("--timing-ir d.jtir --sdc d.sdc"));
            assert!(!parses("--timing-ir d.jtir --override-sdc-period 8"));
        }
    }
}
