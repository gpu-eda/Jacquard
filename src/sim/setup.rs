// SPDX-FileCopyrightText: Copyright (c) 2024 NVIDIA CORPORATION & AFFILIATES. All rights reserved.
// SPDX-License-Identifier: Apache-2.0
//! Design loading pipeline: netlist → AIG → staged → script → SDF.
//!
//! Shared between all simulation binaries.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use crate::aig::{DriverType, AIG};
use crate::aigpdk::AIGPDKLeafPins;
use crate::cell_library::{ChainedPinProvider, RuntimeCellLibrary};
use crate::display::extract_display_info_from_json;
use crate::flatten::{resolve_corner, FlattenedScriptV1};
use crate::liberty_parser::{resolve_timing_library, LibraryCorner, TimingLibrary};
use crate::path_timing::{Clocking, PathTiming, StaticTiming, WorstPaths};
use crate::pdk::{detect_library_from_file, CellLibrary};
use crate::pe::{process_partitions, Partition};
use crate::repcut::RCHyperGraph;
use crate::sim::clocking::{self, SdcClocks};
use crate::sim::timing_ir_loader::TimingIrFile;
use crate::sky130::SKY130LeafPins;
use crate::staging::{build_staged_aigs, StagedAIG};
use crate::testbench::TestbenchConfig;
use crate::timing_report::ClockOverride;
use indexmap::IndexMap;
use netlistdb::NetlistDB;
use opensta_to_ir::opensta::{CornerSpec, DEFAULT_CORNER};
use rayon::prelude::*;

/// Parameters for loading a design.
#[derive(Default)]
pub struct DesignArgs {
    pub netlist_verilog: PathBuf,
    pub top_module: Option<String>,
    pub level_split: Vec<usize>,
    pub num_blocks: usize,
    pub json_path: Option<PathBuf>,
    /// The options that say how the design is timed.
    pub timing: TimingOptions,
    /// Enable selective X-propagation.
    pub xprop: bool,
    /// Treat undriven primary inputs as X sources (#95 phase 3). Set by the
    /// reactive `cosim` path, where a primary input the testbench leaves
    /// undriven reads X; its forward cone must be X-capable for that X to
    /// propagate. OFF for `sim` (inputs always come from the VCD = known), so
    /// the static path pays no extra X-aware cost. Only meaningful with `xprop`.
    pub xprop_undriven_inputs: bool,
    /// User-supplied Verilog cell library files. Each is parsed at
    /// startup via `sverilogparse` and made available to the netlist
    /// reader through `ChainedPinProvider`. Sibling
    /// `<file>.cells.toml` manifests are autoloaded for per-cell
    /// `kind` annotations. See ADR 0010 and
    /// `docs/plans/archive/declarative-cell-metadata.md`.
    pub cell_library: Vec<PathBuf>,
    /// Optional `--trace-signals <PATH>` — file with one
    /// hierarchical signal name per line. Resolved against
    /// `netlistdb.netname2id` after AIG construction; each resolved
    /// aigpin is registered into `aig.extra_observable_names` so the
    /// existing VCD-emission path surfaces it as a top-level wire.
    /// See `src/sim/trace_signals.rs` for the file format and
    /// resolution semantics.
    pub trace_signals: Option<PathBuf>,
    /// Optional `--cell-descriptor <PATH>` — a generated cell-model-IR
    /// descriptor (ADR 0019). When set, GF180 combinational cells the
    /// descriptor models are built from its pre-decomposed AIG instead of the
    /// hardcoded vendored `functional.v` path. Absent = today's behaviour.
    pub cell_descriptor: Option<PathBuf>,
    /// Optional `--bundled-descriptor <NAME>` — select a build-time-embedded
    /// cell-model-IR descriptor (ADR 0019 D7) by name (e.g. `gf180mcu_7t`)
    /// instead of pointing at an on-disk file. `cell_descriptor` (an explicit
    /// file) takes precedence when both are set. Absent = today's behaviour.
    pub bundled_descriptor: Option<String>,
    /// Additional hierarchical signal names to register as observable,
    /// supplied programmatically rather than from a file. Any feature
    /// that needs specific nets to have state-buffer slots before
    /// partitioning should populate this (the bus-trace feature uses it
    /// to surface a configured bus's pins). Registered through the same
    /// path as `trace_signals`.
    pub extra_observable_signals: Vec<String>,
    /// Internal net names of config-declared *derived* (on-die divided) clocks
    /// (gpu-eda/Jacquard#185). Populated by `cmd_cosim` from the testbench
    /// `clocks[]` entries with a `net`. The clock tracer stops at each of these
    /// nets and takes the clock's edges from its divider (see
    /// `AIG::derived_clocks`). Empty = no derived clocks (every non-cosim path
    /// and any cosim without them).
    pub derived_clock_nets: Vec<String>,
    /// The `cosim` config, which says which clocks slacks are for. Without it they're all for
    /// one period.
    pub testbench: Option<TestbenchConfig>,
}

/// What gives a run its delays, for errors. [`TimingOptions::has_source`] says whether one does.
pub const SOURCES_OF_DELAYS: &str = "--timing-ir, --sdf, --liberty or --timed";

/// The timing options of `sim`, `cosim` and `dump-paths`, which mean the same in each
/// (Decision 0038).
#[derive(clap::Args, Debug, Clone, Default)]
pub struct TimingOptions {
    /// Take the design's delays from a timing file (.jtir), which `opensta-to-ir` makes from an
    /// SDF file. It has the clock arrivals and the SDC's clocks too.
    #[clap(long, value_name = "PATH")]
    pub timing_ir: Option<PathBuf>,

    /// Take the design's delays from an SDF file. The same as `--timing-ir` with this file
    /// converted when the run starts. Needs OpenSTA and `--liberty`, and `--sdc` for the clocks.
    #[clap(long, value_name = "PATH", conflicts_with = "timing_ir")]
    pub sdf: Option<PathBuf>,

    /// The SDC file with the design's clocks, for converting `--sdf`. Without it, the time that
    /// each clock takes to reach each flop isn't known.
    #[clap(
        long,
        value_name = "PATH",
        requires = "sdf",
        conflicts_with = "timing_ir"
    )]
    pub sdc: Option<PathBuf>,

    /// Liberty file of the cell library. `--sdf` needs it. Without a timing file, every delay
    /// comes from the cell library: from its cell-model descriptor if it has one, as SKY130,
    /// GF180MCU and SG13G2 do, or else from this file.
    #[clap(long, value_name = "PATH")]
    pub liberty: Option<PathBuf>,

    /// Process corner of the delays. Needed if the timing file has several. Cells that the file
    /// lacks take the cell library's corner of the same name, or else its default. Without a
    /// timing file, the cell library has to have the corner.
    #[clap(long, value_name = "NAME")]
    pub corner: Option<String>,

    /// Clock period in picoseconds. `sim` and `dump-paths` check every path against it. `cosim`
    /// runs the clock at it, instead of the config's `clock_period_ps`. If the config has a
    /// `clocks` list, one of those has to have this period, or the first has to have none.
    /// Without this option, periods come from the config or the SDC.
    #[clap(id = "clock_period", long = "clock-period", value_name = "PS")]
    pub clock_period_ps: Option<u64>,

    /// Allow `--clock-period` to differ from the SDC's clocks. Give the period in picoseconds
    /// that the SDC has, so that a later change of the SDC still stops the run.
    #[clap(
        id = "override_sdc_period",
        long = "override-sdc-period",
        value_name = "SDC_PERIOD",
        requires = "clock_period"
    )]
    pub override_sdc_period_ps: Option<u64>,

    /// `--timed`, which also takes delays from the cell library if nothing else gives them.
    #[clap(skip)]
    pub timed: bool,
}

impl TimingOptions {
    /// Whether to look for the design's delays.
    pub fn has_source(&self) -> bool {
        self.timing_ir.is_some() || self.sdf.is_some() || self.liberty.is_some() || self.timed
    }
}

/// Result of loading a design: everything needed for simulation.
pub struct LoadedDesign {
    pub netlistdb: NetlistDB,
    pub aig: AIG,
    pub script: FlattenedScriptV1,
    /// Path to JSON file with display format strings.
    pub json_path: PathBuf,
    /// The `cosim` config to run, with every clock's period.
    pub testbench: Option<TestbenchConfig>,
    /// Where its clocks differ from the timing file's SDC on purpose.
    pub clock_overrides: Vec<ClockOverride>,
}

/// Build just the `NetlistDB` and `AIG` from a netlist — the feature-
/// independent front half of [`load_design`], without staging, partitioning,
/// or GPU script generation. Used by `load_design` and by the `jacquard
/// xsources` subcommand, which needs only the static AIG to enumerate
/// X-sources (issue #98).
pub fn build_netlist_and_aig(
    netlist_verilog: &Path,
    top_module: Option<&str>,
    cell_library: &[PathBuf],
    cell_descriptor: Option<&Path>,
    bundled_descriptor: Option<&str>,
    derived_clock_nets: &[String],
) -> (NetlistDB, AIG) {
    // Detect cell library
    let lib = detect_library_from_file(netlist_verilog).expect("Failed to read netlist file");
    clilog::info!("Detected cell library: {}", lib);

    if lib == CellLibrary::Mixed {
        panic!("Mixed cells from multiple PDKs in netlist not supported");
    }

    // Load any user-supplied runtime cell libraries (`--cell-library`).
    // Empty when no flags were passed; in that case the chained
    // provider degenerates to its built-in fallback.
    let runtime_lib = if cell_library.is_empty() {
        RuntimeCellLibrary::default()
    } else {
        let loaded = RuntimeCellLibrary::from_files(cell_library)
            .unwrap_or_else(|e| panic!("loading --cell-library: {e}"));
        clilog::info!(
            "Loaded {} cell-library pin entries, {} kind annotations from --cell-library",
            loaded.pin_entry_count(),
            loaded.kind_entry_count()
        );
        loaded
    };

    let netlistdb = match lib {
        CellLibrary::SKY130 => {
            let provider = ChainedPinProvider {
                runtime: &runtime_lib,
                fallback: &SKY130LeafPins,
            };
            NetlistDB::from_sverilog_file(netlist_verilog, top_module, &provider)
                .expect("cannot build netlist")
        }
        // GF180MCU (7t5v0 + 9t5v0). Combinational + sequential paths
        // (DFFs, latches, scan, clock-gating) are all wired through
        // `AIG::from_netlistdb` → `gf180mcu_postprocess`.
        CellLibrary::GF180MCU => {
            let provider = ChainedPinProvider {
                runtime: &runtime_lib,
                fallback: &crate::gf180mcu::GF180MCULeafPins,
            };
            NetlistDB::from_sverilog_file(netlist_verilog, top_module, &provider)
                .expect("cannot build netlist")
        }
        CellLibrary::AIGPDK | CellLibrary::Mixed => {
            let provider = ChainedPinProvider {
                runtime: &runtime_lib,
                fallback: &AIGPDKLeafPins(),
            };
            NetlistDB::from_sverilog_file(netlist_verilog, top_module, &provider)
                .expect("cannot build netlist")
        }
    };

    // Runtime cell library is consulted both for pin tables (above,
    // via ChainedPinProvider) and for `kind` metadata (here, by
    // AIG::from_netlistdb_with_cells). For `kind = "ram"` cells
    // outside the vendored PDKs, AIG construction allocates opaque
    // RAMBlock slots whose outputs are X-source. See ADR 0010.
    let cell_lib_ref = if runtime_lib.is_empty() {
        None
    } else {
        Some(&runtime_lib)
    };

    // ADR 0019: optional cell-model-IR descriptor. Precedence (D8 + C3.2):
    //   1. explicit `--cell-descriptor <path>` file (incl. proprietary),
    //   2. explicit `--bundled-descriptor <name>` selector,
    //   3. auto-match the netlist's cell-name prefixes against the bundled
    //      descriptors' declared D8 `library.prefixes` (the C3.2 default —
    //      a 9t netlist now auto-selects the 9t descriptor, fixing #130),
    //   4. legacy per-PDK path (`None`) when nothing matches — today's
    //      behaviour, kept so non-GF180 designs stay green (C3.3 cutover).
    // When supplied, GF180 combinational cells the descriptor models are
    // spliced from its pre-decomposed AIG instead of the hardcoded
    // `functional.v` path. The `.cells.toml` hand-override (ADR 0010) is a
    // separate runtime-library layer (`cell_lib_ref`) and composes orthogonally.
    let descriptor = crate::bundled_descriptors::resolve(cell_descriptor, bundled_descriptor)
        .or_else(|| {
            crate::bundled_descriptors::auto_select(netlistdb.celltypes.iter().map(|s| s.as_str()))
                .unwrap_or_else(|e| panic!("{e}"))
        })
        // ADR 0019 C3.3c: no prefix-keyed descriptor matched → the AIGPDK
        // default fallback (mirrors `pdk::resolve_library`, where AIGPDK is the
        // default verdict). Harmless for unknown netlists: only cells whose
        // type the AIGPDK descriptor models are spliced; the rest fall through
        // to the legacy path.
        .or_else(crate::bundled_descriptors::default_fallback);
    if let Some(ir) = &descriptor {
        clilog::info!(
            "Loaded cell-model-IR descriptor '{}' ({} cells)",
            ir.library.name,
            ir.cells.len()
        );
    }
    let aig = AIG::from_netlistdb_with_cells_and_descriptor(
        &netlistdb,
        cell_lib_ref,
        descriptor.as_ref(),
        derived_clock_nets,
    );
    (netlistdb, aig)
}

// ============================================================================
// Input dispatch (ADR 0021 §1): behavioral RTL vs gate-level netlist.
// ============================================================================

/// Overrides and options for the `sim`/`cosim` input classifier
/// ([`resolve_netlist_input`]).
pub struct InputDispatch {
    /// `--rtl`: force the synthesis path regardless of detection.
    pub force_rtl: bool,
    /// `--netlist`: force direct-structural loading, skipping detection.
    pub force_netlist: bool,
    /// `--emit-synth <path>`: dump the intermediate gate-level netlist.
    pub emit_synth: Option<PathBuf>,
    /// Explicit `yosys.wasm` path for synthesis (else env / discovery).
    pub yosys_wasm: Option<PathBuf>,
    /// Top module passed to synthesis (from `--top-module`).
    pub top_module: Option<String>,
    /// True when the user supplied `--cell-descriptor`, `--cell-library`, or
    /// `--bundled-descriptor` — i.e. they have already described a non-built-in
    /// PDK, so unrecognized cells are expected input, not an error.
    pub has_cell_hint: bool,
}

/// Classify a `sim`/`cosim` netlist input (ADR 0021 §1) and return the path to
/// actually load: the original file for a gate-level netlist, or a freshly
/// synthesized `.gv` for behavioral RTL.
///
/// Dispatch:
/// - `--netlist` → load `design` directly (skip detection).
/// - `--rtl` → synthesize `design`, load the result.
/// - otherwise: attempt a structural parse (`sverilogparse`). If it parses,
///   the input is gate-level — every instantiated leaf cell is tested against
///   the built-in stdcell recognizers. All recognized (or the user supplied a
///   cell hint) → load directly; any unrecognized → error toward
///   `--cell-descriptor` (it is already a netlist, not synthesized). If the
///   structural parse fails, the input is behavioral → synthesize; a synthesis
///   failure surfaces *both* the structural and Yosys diagnostics.
pub fn resolve_netlist_input(design: &Path, d: &InputDispatch) -> anyhow::Result<PathBuf> {
    use anyhow::bail;

    if d.force_netlist && d.force_rtl {
        bail!("--rtl and --netlist are mutually exclusive");
    }
    if d.force_netlist {
        clilog::info!(
            "{}: --netlist → loading as gate-level directly",
            design.display()
        );
        return Ok(design.to_path_buf());
    }
    if d.force_rtl {
        clilog::info!("{}: --rtl → synthesizing", design.display());
        return synth_input(design, d);
    }

    match sverilogparse::SVerilog::parse_file(design) {
        Ok(sv) => {
            let unrecognized = unrecognized_cells(&sv);
            if unrecognized.is_empty() || d.has_cell_hint {
                clilog::info!(
                    "{}: gate-level netlist → simulating directly",
                    design.display()
                );
                Ok(design.to_path_buf())
            } else {
                bail!(
                    "{}: gate-level netlist with unrecognized cell type(s): {}. \
                     This is already a netlist (not behavioral RTL), so it is not \
                     synthesized. Pass `--cell-descriptor <path>` (ADR 0019) to \
                     describe the cell library, or `--cell-library <file.v>` for \
                     pin definitions. Use `--rtl` to force synthesis instead.",
                    design.display(),
                    unrecognized.join(", ")
                );
            }
        }
        Err(parse_err) => {
            clilog::info!(
                "{}: not structural Verilog → treating as behavioral RTL",
                design.display()
            );
            synth_input(design, d).map_err(|synth_err| {
                anyhow::anyhow!(
                    "{design}: could not load as a gate-level netlist, and \
                     synthesizing it as behavioral RTL also failed.\n  \
                     - structural parse error: {parse_err}\n  \
                     - synthesis error: {synth_err:#}",
                    design = design.display()
                )
            })
        }
    }
}

/// Instantiated leaf-cell types not matched by any built-in stdcell recognizer.
/// Submodule instantiations (types that are themselves defined modules in the
/// same file) are excluded — only leaf cells are classified.
fn unrecognized_cells(sv: &sverilogparse::SVerilog) -> Vec<String> {
    let defined: BTreeSet<&str> = sv.modules.iter().map(|(name, _)| name.as_str()).collect();
    let mut out: BTreeSet<String> = BTreeSet::new();
    for (_, m) in &sv.modules {
        for cell in &m.cells {
            let ty = cell.macro_name.as_str();
            if defined.contains(ty) {
                continue; // hierarchical submodule, not a leaf cell
            }
            if !is_recognized_cell(ty) {
                out.insert(ty.to_string());
            }
        }
    }
    out.into_iter().collect()
}

/// True if `celltype` belongs to a built-in stdcell library (SKY130, GF180MCU,
/// or AIGPDK) — the families [`detect_library`] dispatches on.
fn is_recognized_cell(celltype: &str) -> bool {
    crate::sky130::is_sky130_cell(celltype)
        || crate::gf180mcu::is_gf180mcu_cell(celltype)
        || crate::sky130::is_aigpdk_cell(celltype)
}

/// Synthesize `design` via the embedded Yosys engine, or (without the `synth`
/// feature) return an actionable message pointing at a synth-enabled build.
#[allow(unused_variables)]
fn synth_input(design: &Path, d: &InputDispatch) -> anyhow::Result<PathBuf> {
    #[cfg(feature = "synth")]
    {
        let opts = crate::synth::SynthOptions {
            top_module: d.top_module.clone(),
            yosys_wasm: d.yosys_wasm.clone(),
            keep_assertions: true,
            emit_synth: d.emit_synth.clone(),
        };
        let out = crate::synth::synthesize(design, &opts)?;
        clilog::info!(
            "{}: behavioral RTL → synthesized [YoWASP Yosys, functional QoR] → {}",
            design.display(),
            out.display()
        );
        Ok(out)
    }
    #[cfg(not(feature = "synth"))]
    {
        anyhow::bail!(
            "{}: input looks like behavioral RTL, but this jacquard binary was \
             built without synthesis support. Rebuild with `--features synth` \
             (or use a release binary, which bundles it) to synthesize RTL \
             on-the-fly, or pass a pre-synthesized gate-level netlist. If this \
             really is a gate-level netlist that failed to parse, fix the syntax \
             or pass `--netlist` to force direct loading.",
            design.display()
        )
    }
}

/// Load the netlist and register everything that needs a place in the state:
/// traced signals, extra observables and `$display` formats.
fn load_aig(args: &DesignArgs) -> (NetlistDB, AIG, PathBuf) {
    let (netlistdb, mut aig) = build_netlist_and_aig(
        &args.netlist_verilog,
        args.top_module.as_deref(),
        &args.cell_library,
        args.cell_descriptor.as_deref(),
        args.bundled_descriptor.as_deref(),
        &args.derived_clock_nets,
    );

    // Register user-supplied trace signals (--trace-signals). Must
    // run before staging/partitioning so the resolved aigpins land
    // in primary_outputs and get state-buffer slots. Unresolved
    // names log warnings but don't abort.
    if let Some(trace_path) = args.trace_signals.as_ref() {
        match crate::sim::trace_signals::read_trace_file(trace_path) {
            Ok(names) => {
                let (registered, dropped) =
                    crate::sim::trace_signals::register_trace_signals(&mut aig, &netlistdb, &names);
                clilog::info!(
                    "--trace-signals: registered {} signal(s), dropped {} (file: {})",
                    registered,
                    dropped,
                    trace_path.display()
                );
            }
            Err(e) => {
                clilog::warn!("--trace-signals: {}; skipping", e);
            }
        }
    }

    // Register programmatic extra observables (e.g. bus-trace pins).
    // Same ordering constraint as --trace-signals: must run before
    // staging so the resolved aigpins get state-buffer slots.
    if !args.extra_observable_signals.is_empty() {
        let (registered, dropped) = crate::sim::trace_signals::register_trace_signals(
            &mut aig,
            &netlistdb,
            &args.extra_observable_signals,
        );
        clilog::info!(
            "observed nets: registered {} signal(s), dropped {}",
            registered,
            dropped
        );
    }

    // Load display format info from JSON if available
    let json_path = args
        .json_path
        .clone()
        .unwrap_or_else(|| args.netlist_verilog.with_extension("json"));
    if json_path.exists() {
        match extract_display_info_from_json(&json_path) {
            Ok(display_info) => {
                if !display_info.is_empty() {
                    clilog::info!(
                        "Loaded {} display format strings from {:?}",
                        display_info.len(),
                        json_path
                    );
                    aig.populate_display_info(&display_info);
                }
            }
            Err(e) => {
                clilog::warn!("Could not load display info from JSON: {}", e);
            }
        }
    }
    (netlistdb, aig, json_path)
}

/// Every primary input and clock flag, in state-buffer order.
fn input_layout(aig: &AIG) -> Vec<usize> {
    let mut input_layout = Vec::new();
    for (i, driv) in aig.drivers.iter().enumerate() {
        if let DriverType::InputPort(_) | DriverType::InputClockFlag(_, _) = driv {
            input_layout.push(i);
        }
    }
    input_layout
}

/// Load a design for the compiled CPU backend, which needs no partitions. The
/// script holds only the layout of the inputs and outputs, and of what timing reports read.
pub fn load_design_io_only(args: &DesignArgs) -> LoadedDesign {
    let (netlistdb, aig, json_path) = load_aig(args);
    let timing = or_exit(settle_timing(
        &aig,
        &netlistdb,
        args,
        args.timing.has_source(),
    ));
    let mut script = FlattenedScriptV1::io_only(&aig, input_layout(&aig), args.xprop);
    if let Some(delays) = &timing.delays {
        let first_flop = script.place_flops(&aig);
        script.path_timing = Some(delays.path_timing(&script.input_map, &aig, &netlistdb));
        script.keep_report_bits(first_flop);
    }
    LoadedDesign {
        netlistdb,
        aig,
        script,
        json_path,
        testbench: timing.testbench,
        clock_overrides: timing.overrides,
    }
}

/// The design's paths with the least slack, with the library's delays if the options give no
/// source. Nothing runs, so the design isn't partitioned.
pub fn worst_paths(args: &DesignArgs, limit: usize) -> WorstPaths {
    let (netlistdb, aig, _) = load_aig(args);
    let timing = or_exit(settle_timing(&aig, &netlistdb, args, true));
    let mut script = FlattenedScriptV1::io_only(&aig, input_layout(&aig), false);
    script.place_flops(&aig);
    let delays = (timing.delays).expect("it was asked for delays");
    delays
        .static_timing(&script.input_map, &aig, &netlistdb)
        .worst_paths(limit)
}

/// Load a design through the full pipeline: netlist → AIG → staged → script.
///
/// Detects cell library (AIGPDK, SKY130, or GF180MCU), loads display info
/// from JSON, builds the flattened script, and optionally loads SDF timing
/// data.
pub fn load_design(args: &DesignArgs) -> LoadedDesign {
    let (netlistdb, aig, json_path) = load_aig(args);
    let timing = or_exit(settle_timing(
        &aig,
        &netlistdb,
        args,
        args.timing.has_source(),
    ));

    let stageds = build_staged_aigs(&aig, &args.level_split);

    let parts_in_stages: Vec<Vec<Partition>> = generate_partitions(&aig, &stageds, 0);
    clilog::info!(
        "# of effective partitions in each stage: {:?}",
        parts_in_stages
            .iter()
            .map(|ps| ps.len())
            .collect::<Vec<_>>()
    );

    let input_layout = input_layout(&aig);

    let staged_refs: Vec<_> = stageds.iter().map(|(_, _, staged)| staged).collect();
    let parts_refs: Vec<_> = parts_in_stages.iter().map(|ps| ps.as_slice()).collect();

    let mut script = if args.xprop {
        let (x_capable, stats) = aig.compute_x_capable_pins(args.xprop_undriven_inputs);
        clilog::info!(
            "X-propagation: {}/{} pins ({:.1}%) X-capable, {} fixpoint iterations",
            stats.num_x_capable_pins,
            stats.total_pins,
            if stats.total_pins > 0 {
                stats.num_x_capable_pins as f64 / stats.total_pins as f64 * 100.0
            } else {
                0.0
            },
            stats.fixpoint_iterations
        );
        FlattenedScriptV1::from_with_xprop(
            &aig,
            &staged_refs,
            &parts_refs,
            args.num_blocks,
            input_layout,
            &x_capable,
        )
    } else {
        FlattenedScriptV1::from(
            &aig,
            &staged_refs,
            &parts_refs,
            args.num_blocks,
            input_layout,
        )
    };

    if args.xprop {
        let x_parts = script.partition_x_capable.iter().filter(|&&x| x).count();
        let total_parts = script.partition_x_capable.len();
        clilog::info!(
            "X-propagation: {}/{} partitions X-aware",
            x_parts,
            total_parts
        );
    }

    script.path_timing = (timing.delays.as_ref())
        .map(|delays| delays.path_timing(&script.input_map, &aig, &netlistdb));

    // Print script hash
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut s = DefaultHasher::new();
    script.blocks_data.hash(&mut s);
    clilog::info!("Script hash: {}", s.finish());

    LoadedDesign {
        netlistdb,
        aig,
        script,
        json_path,
        testbench: timing.testbench,
        clock_overrides: timing.overrides,
    }
}

/// How a run is timed.
struct RunTiming {
    /// `None` if the run has no source of delays.
    delays: Option<Delays>,
    /// The `cosim` config, with every clock's period.
    testbench: Option<TestbenchConfig>,
    overrides: Vec<ClockOverride>,
}

/// Where a run's delays come from, and the clocks that its paths are checked against.
struct Delays {
    file: Option<TimingIrFile>,
    /// The index of the timing file's corner to use.
    corner: u32,
    /// For the cells that the file lacks (Decision 0002), or for all of them without one.
    library: TimingLibrary,
    clocking: Clocking,
}

impl Delays {
    fn static_timing<'a>(
        &self,
        input_map: &'a IndexMap<usize, u32>,
        aig: &'a AIG,
        netlistdb: &'a NetlistDB,
    ) -> StaticTiming<'a> {
        let (library, clocking) = (&self.library, self.clocking.clone());
        match &self.file {
            Some(file) => StaticTiming::from_ir(
                aig,
                netlistdb,
                input_map,
                &file.view(),
                clocking,
                self.corner,
                Some(library),
            ),
            None => StaticTiming::from_library(aig, netlistdb, input_map, library, clocking),
        }
    }
    fn path_timing(
        &self,
        input_map: &IndexMap<usize, u32>,
        aig: &AIG,
        netlistdb: &NetlistDB,
    ) -> PathTiming {
        self.static_timing(input_map, aig, netlistdb)
            .into_path_timing()
    }
}

const NO_SDC_TO_OVERRIDE: &str = "--override-sdc-period has no SDC to override. It needs a timing \
                                  file that was made with one, or --sdf with --sdc";

/// Find the run's delays, and settle its clocks with the SDC's. This comes before the slow part of
/// loading a design, so that a bad option stops the run early.
fn settle_timing(
    aig: &AIG,
    netlistdb: &NetlistDB,
    args: &DesignArgs,
    needs_delays: bool,
) -> Result<RunTiming, String> {
    let options = &args.timing;
    if options.sdf.is_some() && options.sdc.is_none() {
        // These would fail after the conversion, which can take minutes.
        if options.override_sdc_period_ps.is_some() {
            return Err(NO_SDC_TO_OVERRIDE.to_string());
        }
        match &args.testbench {
            Some(config) => clocking::require_periods(config)?,
            None => clocking::require_one_period(options.clock_period_ps)?,
        }
    }
    let file = match (&options.timing_ir, &options.sdf) {
        (Some(path), _) => Some(read_timing_ir(path)?),
        (None, Some(path)) => Some(convert_sdf(args, &netlistdb.name, path)?),
        (None, None) => None,
    };
    let sdc = (file.as_ref()).and_then(|file| SdcClocks::from_ir(aig, netlistdb, &file.view()));
    if let (Some(file), None, Some(path)) = (&file, &sdc, &options.timing_ir) {
        clilog::warn!(
            "{} doesn't say which clocks its SDC has, so they aren't compared with the run's. {}",
            path.display(),
            how_to_convert_again(&file.view(), path)
        );
    }
    if options.override_sdc_period_ps.is_some() && sdc.as_ref().is_none_or(SdcClocks::has_none) {
        return Err(NO_SDC_TO_OVERRIDE.to_string());
    }

    let mut testbench = args.testbench.clone();
    if !needs_delays {
        if options.corner.is_some() {
            return Err(format!(
                "--corner needs a source of delays: {SOURCES_OF_DELAYS}"
            ));
        }
        match &testbench {
            Some(config) => clocking::require_periods(config)?,
            // Without a config, it only checks timing.
            None if options.clock_period_ps.is_some() => {
                return Err(format!(
                    "--clock-period needs a source of delays: {SOURCES_OF_DELAYS}"
                ))
            }
            None => {}
        }
        return Ok(RunTiming {
            delays: None,
            testbench,
            overrides: Vec::new(),
        });
    }
    let settled = match &mut testbench {
        Some(config) => clocking::settle(aig, netlistdb, config, sdc.as_ref())?,
        None => clocking::settle_one_period(
            aig,
            options.clock_period_ps,
            options.override_sdc_period_ps,
            sdc.as_ref(),
        )?,
    };

    let given = options.corner.as_deref();
    let in_file = match &file {
        Some(file) => Some(resolve_corner(&file.view(), given)?),
        None => None,
    };
    let library_corner = match (in_file, given) {
        (Some((_, DEFAULT_CORNER)), _) | (None, None) => LibraryCorner::Default,
        (Some((_, name)), _) => LibraryCorner::LikeTimingFile(name),
        (None, Some(name)) => LibraryCorner::Named(name),
    };
    // Decision 0019 D5 has the order in which these count.
    let library = resolve_timing_library(
        netlistdb.celltypes.iter().map(|s| s.as_str()),
        args.cell_descriptor.as_deref(),
        args.bundled_descriptor.as_deref(),
        library_corner,
        options.liberty.as_deref(),
    )?;
    if let Some(path) = ignored_liberty(options, &library) {
        clilog::warn!(
            "--liberty {} isn't used, because {} has a cell-model descriptor, which comes first. \
             To use another library, give a descriptor made from it with --cell-descriptor",
            path.display(),
            library.name
        );
    }
    let corner = in_file.map_or(0, |(index, _)| index);
    Ok(RunTiming {
        delays: Some(Delays {
            file,
            corner,
            library,
            clocking: settled.clocking,
        }),
        testbench,
        overrides: settled.overrides,
    })
}

/// The `--liberty` file, if the run takes nothing from it. Converting an SDF does.
fn ignored_liberty<'a>(options: &'a TimingOptions, library: &TimingLibrary) -> Option<&'a Path> {
    let unused = library.from_descriptor && options.sdf.is_none();
    options.liberty.as_deref().filter(|_| unused)
}

fn or_exit<T>(result: Result<T, String>) -> T {
    result.unwrap_or_else(|why| {
        eprintln!("Error: {why}");
        std::process::exit(1);
    })
}

fn read_timing_ir(path: &Path) -> Result<TimingIrFile, String> {
    let file = TimingIrFile::from_path(path).map_err(|e| format!("--timing-ir: {e}"))?;
    clilog::info!("Loaded timing file {}", path.display());
    warn_if_outdated(&file.view(), path);
    Ok(file)
}

/// Convert SDF → IR via `opensta-to-ir`, which subprocesses OpenSTA. This is the shipping
/// mechanism, not an interim bridge (ADR 0006 § Amendment).
///
/// Requires Liberty + Verilog (OpenSTA links the design from these). Per WS-RH.1, missing
/// or out-of-date OpenSTA — and missing Liberty when `--sdf` was
/// requested — are hard errors, not silent fall-throughs. So is an SDF that gives none of the
/// delays of `top`, the design's top module.
fn convert_sdf(args: &DesignArgs, top: &str, sdf_path: &Path) -> Result<TimingIrFile, String> {
    let options = &args.timing;
    let liberty_path = options.liberty.as_deref().ok_or(
        "--sdf requires --liberty <PATH>. OpenSTA needs the Liberty library to link the \
         design. Alternatively, pre-convert the SDF with `opensta-to-ir` and pass the \
         result via --timing-ir.",
    )?;

    // OpenSTA doesn't say which file it couldn't read.
    let inputs = [
        ("--sdf", Some(sdf_path)),
        ("--sdc", options.sdc.as_deref()),
        ("--liberty", Some(liberty_path)),
    ];
    for (option, path) in inputs {
        if let Some(path) = path {
            std::fs::File::open(path)
                .map_err(|e| format!("{option}: reading {}: {e}", path.display()))?;
        }
    }

    let located = opensta_to_ir::opensta::locate_and_check(None)
        .map_err(|e| format!("--sdf requires OpenSTA: {e}"))?;
    if located.version > opensta_to_ir::opensta::MAX_TESTED_OPENSTA_VERSION {
        clilog::warn!(
            "Detected OpenSTA v{}, newer than the latest tested version v{}. \
             Please report any timing discrepancies.",
            located.version,
            opensta_to_ir::opensta::MAX_TESTED_OPENSTA_VERSION
        );
    }
    if options.sdc.is_none() {
        clilog::warn!(
            "--sdf without --sdc gives no clock arrivals, so each clock is taken to reach all of \
             its flops at once, and timing violations can be false or missing"
        );
    }

    let corner = options.corner.as_deref().unwrap_or(DEFAULT_CORNER);
    let corners = [CornerSpec::named(corner, vec![liberty_path.to_path_buf()])];
    let verilog_paths = [args.netlist_verilog.clone()];
    let invocation = opensta_to_ir::opensta::Invocation {
        corners: &corners,
        verilog: &verilog_paths,
        sdf: Some(sdf_path),
        spef: None,
        sdc: options.sdc.as_deref(),
        top,
        generator_version: env!("CARGO_PKG_VERSION"),
    };

    clilog::info!(
        "Converting {} with OpenSTA v{}",
        sdf_path.display(),
        located.version
    );
    let converted = opensta_to_ir::opensta::run(&located.binary, &invocation, false, false)
        .map_err(|e| format!("converting {}: {e}", sdf_path.display()))?;
    if !converted.warnings.is_empty() {
        clilog::warn!("{}", converted.warnings);
    }
    if let Some(annotated) = converted.doc.header.sdf_annotated {
        clilog::info!("{}: {annotated}", sdf_path.display());
    }
    let (ir_buf, _stats) =
        opensta_to_ir::builder::build_ir(&converted.doc, env!("CARGO_PKG_VERSION"), None);
    Ok(TimingIrFile::from_bytes(ir_buf).expect("opensta-to-ir makes valid files"))
}

/// Warn about an IR file from an older `opensta-to-ir`, and say how to replace it.
fn warn_if_outdated(ir: &timing_ir::TimingIR<'_>, path: &Path) {
    let version = ir
        .schema_version()
        .map(|v| (v.major(), v.minor(), v.patch()));
    let problem = match version {
        Some(v) if v >= (0, 3, 1) => return,
        Some(v) if v >= (0, 3, 0) => "can have wrong clock arrivals at flops on falling edges",
        Some(v) if v >= (0, 2, 1) => {
            "doesn't say which way each gate switches, so long paths look slower than they are"
        }
        _ => "can have wrong minimum delays and clock arrivals",
    };
    clilog::warn!(
        "{} comes from an older opensta-to-ir and {problem}, so expect false or missing \
         violations. {}",
        path.display(),
        how_to_convert_again(ir, path)
    );
}

fn how_to_convert_again(ir: &timing_ir::TimingIR<'_>, path: &Path) -> String {
    if ir.conversion().is_some() {
        format!("Run `opensta-to-ir --refresh {}`", path.display())
    } else {
        "Convert the SDF again with `opensta-to-ir`".to_string()
    }
}

/// Invoke the mt-kahypar partitioner.
fn run_par(hg: &RCHyperGraph, num_parts: usize) -> Vec<Vec<usize>> {
    clilog::debug!("invoking partitioner (#parts {})", num_parts);
    // mt-kahypar requires k >= 2, handle k=1 manually
    if num_parts == 1 {
        return vec![(0..hg.num_vertices()).collect()];
    }
    // The last retry in `generate_partitions` asks for one endpoint per part.
    // mt-kahypar may still group endpoints, and being deterministic it would
    // group them the same way on every retry, so the loop might never end.
    if num_parts >= hg.num_vertices() {
        return (0..hg.num_vertices()).map(|i| vec![i]).collect();
    }

    let parts_ids = hg.partition(num_parts);
    let mut parts = vec![vec![]; num_parts];
    for (i, part_id) in parts_ids.into_iter().enumerate() {
        parts[part_id].push(i);
    }
    parts
}

/// Generate partitions from the AIG and staged AIGs.
///
/// Iteratively partitions endpoints using mt-kahypar hypergraph partitioning.
/// `max_stage_degrad` controls how many degradation layers are allowed
/// during partition merging (0 = no degradation).
fn generate_partitions(
    aig: &AIG,
    stageds: &[(usize, usize, StagedAIG)],
    max_stage_degrad: usize,
) -> Vec<Vec<Partition>> {
    stageds
        .iter()
        .map(|&(l, r, ref staged)| {
            clilog::info!(
                "interactive partitioning stage {}-{}",
                l,
                match r {
                    usize::MAX => "max".to_string(),
                    r => format!("{}", r),
                }
            );

            let mut parts_good: Vec<(Vec<usize>, Partition)> = Vec::new();
            let mut unrealized_endpoints =
                (0..staged.num_endpoint_groups()).collect::<Vec<_>>();
            let mut division = 600;

            while !unrealized_endpoints.is_empty() {
                division = (division / 2).max(1);
                let num_parts = unrealized_endpoints.len().div_ceil(division);
                clilog::info!(
                    "current: {} endpoints, try {} parts",
                    unrealized_endpoints.len(),
                    num_parts
                );
                let staged_ur = staged.to_endpoint_subset(&unrealized_endpoints);
                let hg_ur = RCHyperGraph::from_staged_aig(aig, &staged_ur);
                let mut parts_indices = run_par(&hg_ur, num_parts);
                for idcs in &mut parts_indices {
                    for i in idcs {
                        *i = unrealized_endpoints[*i];
                    }
                }
                let parts_try = parts_indices
                    .par_iter()
                    .map(|endpts| Partition::build_one(aig, staged, endpts))
                    .collect::<Vec<_>>();
                let mut new_unrealized_endpoints = Vec::new();
                for (idx, part_opt) in parts_indices.into_iter().zip(parts_try.into_iter()) {
                    match part_opt {
                        Some(part) => {
                            parts_good.push((idx, part));
                        }
                        None => {
                            if idx.len() == 1 {
                                panic!("A single endpoint still cannot map, you need to increase level cut granularity.");
                            }
                            for endpt_i in idx {
                                new_unrealized_endpoints.push(endpt_i);
                            }
                        }
                    }
                }
                new_unrealized_endpoints.sort_unstable();
                unrealized_endpoints = new_unrealized_endpoints;
            }

            clilog::info!(
                "interactive partition completed: {} in total. merging started.",
                parts_good.len()
            );

            let (parts_indices_good, prebuilt): (Vec<_>, Vec<_>) =
                parts_good.into_iter().unzip();
            let mut effective_parts = process_partitions(
                aig,
                staged,
                parts_indices_good,
                Some(prebuilt),
                max_stage_degrad,
            )
            .unwrap();
            // Drop any empty (zero-boomerang-stage) partition before it reaches
            // the flattener. mt-kahypar can leave a requested part-id with no
            // vertices when the part count is high relative to the graph's
            // structure; such a partition realizes no endpoints (no work), but
            // `FlattenedScriptV1::from` indexes `part.stages[0]` unconditionally
            // (flatten.rs) and panics with "index out of bounds: len is 0" on it.
            // Dropping them is correctness-neutral and hardens the partition →
            // flatten boundary for any high-part-count path (finer partitioning,
            // large `--num-blocks`).
            effective_parts.retain(|p| !p.stages.is_empty());
            clilog::info!("after merging: {} parts.", effective_parts.len());
            effective_parts
        })
        .collect::<Vec<_>>()
}

#[cfg(test)]
mod partition_determinism_tests {
    use super::*;
    use rand::{Rng, SeedableRng};
    use std::fmt::Write;

    /// A netlist of `n` flops, each fed by a chain of ANDs over flops
    /// picked by a seeded RNG. Large enough to need several partitions.
    fn random_flop_netlist(n: usize) -> String {
        const FAN_IN: usize = 4;
        let mut rng = rand_chacha::ChaCha8Rng::seed_from_u64(1);
        let mut pick = || rng.gen_range(0..n);
        let mut v = format!(
            "module top(clk, y);\n  input clk;\n  output y;\n  wire [{}:0] q;\n",
            n - 1
        );
        for i in 0..n {
            writeln!(
                v,
                "  wire [{FAN_IN}:0] t{i};\n  INV i{i} (.A(q[{}]), .Y(t{i}[0]));",
                pick()
            )
            .unwrap();
            for level in 0..FAN_IN {
                writeln!(
                    v,
                    "  AND2_00_0 a{i}_{level} (.A(t{i}[{level}]), .B(q[{}]), .Y(t{i}[{}]));",
                    pick(),
                    level + 1
                )
                .unwrap();
            }
            writeln!(v, "  DFF f{i} (.CLK(clk), .D(t{i}[{FAN_IN}]), .Q(q[{i}]));").unwrap();
        }
        v.push_str("  assign y = q[0];\nendmodule\n");
        v
    }

    #[test]
    fn one_part_per_endpoint_never_groups() {
        let dir = tempdir::TempDir::new("jacquard-partition-test").unwrap();
        let path = dir.path().join("flops.gv");
        std::fs::write(&path, random_flop_netlist(50)).unwrap();
        let (_netlistdb, aig) = build_netlist_and_aig(&path, None, &[], None, None, &[]);
        let stageds = build_staged_aigs(&aig, &[]);
        let hg = RCHyperGraph::from_staged_aig(&aig, &stageds[0].2);
        let parts = run_par(&hg, hg.num_vertices());
        assert_eq!(parts.len(), hg.num_vertices());
        assert!(parts.iter().all(|part| part.len() == 1));
    }

    #[test]
    fn partitioning_is_deterministic() {
        let dir = tempdir::TempDir::new("jacquard-partition-test").unwrap();
        let path = dir.path().join("flops.gv");
        std::fs::write(&path, random_flop_netlist(1000)).unwrap();

        // Rebuild everything each time, so that a dependence on HashMap order
        // anywhere before partitioning shows up too.
        let partition = || {
            let (_netlistdb, aig) = build_netlist_and_aig(&path, None, &[], None, None, &[]);
            let stageds = build_staged_aigs(&aig, &[]);
            assert!(
                stageds[0].2.num_endpoint_groups() > 600,
                "design is too small to exercise the partitioner"
            );
            format!("{:?}", generate_partitions(&aig, &stageds, 0))
        };
        let first = partition();
        for run in 1..3 {
            // `assert!`, not `assert_eq!`: the partitions print as megabytes.
            assert!(partition() == first, "run {run} partitioned differently");
        }
    }
}

#[cfg(test)]
mod input_dispatch_tests {
    //! ADR 0021 §1 input classifier — the three dispatch branches.
    use super::*;
    use std::io::Write;

    fn write_tmp(name: &str, body: &str) -> (tempdir::TempDir, PathBuf) {
        let dir = tempdir::TempDir::new("jacquard-dispatch-test").unwrap();
        let path = dir.path().join(name);
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(body.as_bytes()).unwrap();
        (dir, path)
    }

    fn dispatch(has_cell_hint: bool) -> InputDispatch {
        InputDispatch {
            force_rtl: false,
            force_netlist: false,
            emit_synth: None,
            yosys_wasm: None,
            top_module: None,
            has_cell_hint,
        }
    }

    // A structural gate-level netlist of only recognized (AIGPDK) cells.
    const GATELEVEL_AIGPDK: &str = "\
module top(a, clk, y);
  input a;
  input clk;
  output y;
  wire w;
  INV g0 (.A(a), .Y(w));
  DFF g1 (.D(w), .CK(clk), .Q(y));
endmodule
";

    // A structural netlist referencing an unknown (non-built-in) cell type.
    const GATELEVEL_UNKNOWN: &str = "\
module top(a, y);
  input a;
  output y;
  FOO_UNKNOWN_CELL g0 (.A(a), .Y(y));
endmodule
";

    // Behavioral RTL — `always` is not structural, so `sverilogparse` rejects it.
    const BEHAVIORAL_RTL: &str = "\
module counter(clk, q);
  input clk;
  output reg [3:0] q;
  always @(posedge clk) q <= q + 1;
endmodule
";

    #[test]
    fn branch_gate_level_recognized_simulates_directly() {
        let (_d, path) = write_tmp("gate.v", GATELEVEL_AIGPDK);
        // Structural parse must succeed (precondition for this branch).
        assert!(sverilogparse::SVerilog::parse_file(&path).is_ok());
        let out = resolve_netlist_input(&path, &dispatch(false)).expect("recognized netlist loads");
        assert_eq!(out, path, "recognized gate-level netlist loads as-is");
    }

    #[test]
    fn branch_unknown_cells_errors_toward_cell_descriptor() {
        let (_d, path) = write_tmp("unknown.v", GATELEVEL_UNKNOWN);
        assert!(sverilogparse::SVerilog::parse_file(&path).is_ok());
        let err = resolve_netlist_input(&path, &dispatch(false))
            .expect_err("unknown-cell netlist must error");
        let msg = format!("{err:#}");
        assert!(
            msg.contains("FOO_UNKNOWN_CELL"),
            "lists the unknown cell: {msg}"
        );
        assert!(
            msg.contains("--cell-descriptor"),
            "points at --cell-descriptor: {msg}"
        );
    }

    #[test]
    fn unknown_cells_accepted_when_user_supplies_a_cell_hint() {
        // A user PDK (e.g. IHP sg13g2) is passed via --cell-library/--cell-descriptor;
        // its cells aren't built-in recognizers, so has_cell_hint suppresses the error.
        let (_d, path) = write_tmp("unknown.v", GATELEVEL_UNKNOWN);
        let out = resolve_netlist_input(&path, &dispatch(true))
            .expect("cell-hint suppresses unknown-cell error");
        assert_eq!(out, path);
    }

    #[test]
    fn force_netlist_skips_detection() {
        let (_d, path) = write_tmp("weird.v", GATELEVEL_UNKNOWN);
        let mut d = dispatch(false);
        d.force_netlist = true;
        let out = resolve_netlist_input(&path, &d).expect("--netlist bypasses classification");
        assert_eq!(out, path);
    }

    #[test]
    fn behavioral_rtl_is_not_structural() {
        // The routing precondition for the synth branch: behavioral constructs
        // trip the structural parser (ADR 0021 §1).
        let (_d, path) = write_tmp("counter.v", BEHAVIORAL_RTL);
        assert!(
            sverilogparse::SVerilog::parse_file(&path).is_err(),
            "behavioral RTL must fail the structural parse"
        );
    }

    #[cfg(not(feature = "synth"))]
    #[test]
    fn behavioral_rtl_without_synth_feature_gives_actionable_message() {
        let (_d, path) = write_tmp("counter.v", BEHAVIORAL_RTL);
        let err = resolve_netlist_input(&path, &dispatch(false))
            .expect_err("RTL without synth support must error");
        let msg = format!("{err:#}");
        assert!(
            msg.contains("--features synth"),
            "points at synth build: {msg}"
        );
    }

    #[test]
    fn unrecognized_cells_excludes_hierarchical_submodules() {
        // A submodule instantiation whose type is a defined module is not a leaf
        // cell and must not be flagged as unrecognized.
        let src = "\
module leaf(a, y); input a; output y; INV g (.A(a), .Y(y)); endmodule
module top(a, y); input a; output y; leaf u0 (.a(a), .y(y)); endmodule
";
        let sv = sverilogparse::SVerilog::parse_str(src).expect("structural parse");
        assert!(
            unrecognized_cells(&sv).is_empty(),
            "submodule `leaf` and recognized `INV` yield no unrecognized cells"
        );
    }
}

#[cfg(test)]
mod timing_options_tests {
    use super::*;

    const DIVIDED: &str = "tests/derived_clock_crossing";

    /// Settle the timing of a design in the repo, for `cosim` if it has a config.
    fn settled(
        netlist: &str,
        config: Option<&str>,
        timing: TimingOptions,
    ) -> Result<RunTiming, String> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let testbench: Option<TestbenchConfig> = config.map(|path| {
            let json = std::fs::read_to_string(root.join(path)).unwrap();
            serde_json::from_str(&json).unwrap()
        });
        let args = DesignArgs {
            netlist_verilog: root.join(netlist),
            derived_clock_nets: (testbench.as_ref())
                .map_or(vec![], TestbenchConfig::derived_clock_nets),
            timing: TimingOptions {
                timing_ir: timing.timing_ir.map(|path| root.join(path)),
                liberty: timing.liberty.map(|path| root.join(path)),
                ..timing
            },
            testbench,
            ..Default::default()
        };
        let (netlistdb, aig, _) = load_aig(&args);
        settle_timing(&aig, &netlistdb, &args, args.timing.has_source())
    }

    fn refusal(netlist: &str, timing: TimingOptions) -> String {
        settled(netlist, None, timing)
            .err()
            .expect("it has to stop")
    }

    /// Library delays are checked against the config's clocks, as a timing file's are.
    #[test]
    fn cosim_has_its_own_clocks_with_library_delays() {
        let netlist = format!("{DIVIDED}/dut_synth.gv");
        let config = format!("{DIVIDED}/sim_config.json");
        let liberty = Some(PathBuf::from("aigpdk/aigpdk.lib"));
        for (timed, liberty) in [(true, None), (false, liberty)] {
            let options = TimingOptions {
                timed,
                liberty,
                ..Default::default()
            };
            let run = settled(&netlist, Some(&config), options).unwrap();
            let clocking = run.delays.unwrap().clocking;
            assert!(matches!(clocking, Clocking::Several(_)), "{clocking:?}");
        }
        let run = settled(&netlist, Some(&config), TimingOptions::default()).unwrap();
        assert!(run.delays.is_none());
    }

    /// Decision 0019 D5: a library's descriptor comes before `--liberty`.
    #[test]
    fn an_unused_liberty_file_is_noticed() {
        let liberty = PathBuf::from("aigpdk/aigpdk.lib");
        let ignored = |netlist: &str, sdf: bool| {
            let options = TimingOptions {
                liberty: Some(liberty.clone()),
                clock_period_ps: Some(8000),
                ..Default::default()
            };
            let run = settled(netlist, None, options.clone()).unwrap();
            let options = TimingOptions {
                sdf: sdf.then(|| "design.sdf".into()),
                ..options
            };
            ignored_liberty(&options, &run.delays.unwrap().library).is_some()
        };
        let sky130 = "tests/timing_test/inv_chain_pnr/inv_chain.v";
        assert!(ignored(sky130, false));
        assert!(!ignored(sky130, true));
        let aigpdk = "tests/multi_mem_cosim/multi_mem_dut_synth.gv";
        assert!(!ignored(aigpdk, false));
    }

    #[test]
    fn options_without_anything_to_act_on_are_errors() {
        let netlist = "tests/multi_mem_cosim/multi_mem_dut_synth.gv";
        let with_file = TimingOptions {
            // It's from before timing files had the SDC's clocks.
            timing_ir: Some("tests/kernel_variants/multi_mem.jtir".into()),
            clock_period_ps: Some(8000),
            ..Default::default()
        };
        assert!(settled(netlist, None, with_file.clone()).is_ok());
        let why = refusal(
            netlist,
            TimingOptions {
                override_sdc_period_ps: Some(9000),
                ..with_file.clone()
            },
        );
        assert!(why.contains("no SDC to override"), "{why}");
        let corner = Some("slow".to_string());
        let why = refusal(
            netlist,
            TimingOptions {
                corner: corner.clone(),
                ..with_file
            },
        );
        assert!(why.contains("no corner slow. It has: default"), "{why}");
        let why = refusal(
            netlist,
            TimingOptions {
                corner,
                ..Default::default()
            },
        );
        assert!(why.contains("--corner needs a source of delays"), "{why}");
        let why = refusal(
            netlist,
            TimingOptions {
                clock_period_ps: Some(8000),
                ..Default::default()
            },
        );
        assert!(
            why.contains("--clock-period needs a source of delays"),
            "{why}"
        );
        let why = refusal(
            netlist,
            TimingOptions {
                timing_ir: Some("no/such/file".into()),
                ..Default::default()
            },
        );
        assert!(why.contains("--timing-ir: reading"), "{why}");
        let why = refusal(
            netlist,
            TimingOptions {
                sdf: Some("no/such/file".into()),
                clock_period_ps: Some(8000),
                ..Default::default()
            },
        );
        assert!(why.contains("--sdf requires --liberty"), "{why}");
        let why = refusal(
            netlist,
            TimingOptions {
                sdf: Some("no/such/file".into()),
                ..Default::default()
            },
        );
        assert!(why.contains("need --clock-period"), "{why}");
    }
}
