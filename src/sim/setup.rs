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
use crate::flatten::FlattenedScriptV1;
use crate::path_timing::{Clocking, PathTiming};
use crate::pdk::{detect_library_from_file, CellLibrary};
use crate::pe::{process_partitions, Partition};
use crate::repcut::RCHyperGraph;
use crate::sim::clocking::{self, SdcClocks};
use crate::sim::timing_ir_loader::TimingIrFile;
use crate::sky130::SKY130LeafPins;
use crate::staging::{build_staged_aigs, StagedAIG};
use crate::testbench::TestbenchConfig;
use crate::timing_report::ClockOverride;
use netlistdb::NetlistDB;
use rayon::prelude::*;

/// Parameters for loading a design.
#[derive(Default)]
pub struct DesignArgs {
    pub netlist_verilog: PathBuf,
    pub top_module: Option<String>,
    pub level_split: Vec<usize>,
    pub num_blocks: usize,
    pub json_path: Option<PathBuf>,
    pub sdf: Option<PathBuf>,
    pub sdf_corner: String,
    pub sdf_debug: bool,
    /// How many of the worst timing paths to keep for reading.
    pub worst_paths: usize,
    /// Clock period in picoseconds, for a design with a source of delays.
    pub clock_period_ps: Option<u64>,
    /// Enable selective X-propagation.
    pub xprop: bool,
    /// Treat undriven primary inputs as X sources (#95 phase 3). Set by the
    /// reactive `cosim` path, where a primary input the testbench leaves
    /// undriven reads X; its forward cone must be X-capable for that X to
    /// propagate. OFF for `sim` (inputs always come from the VCD = known), so
    /// the static path pays no extra X-aware cost. Only meaningful with `xprop`.
    pub xprop_undriven_inputs: bool,
    /// Path to Liberty library file for timing data (pre-layout, no SDF needed).
    pub liberty: Option<PathBuf>,
    /// Path to a Jacquard timing-IR (.jtir) file. Mutually exclusive with `sdf`.
    pub timing_ir: Option<PathBuf>,
    /// Optional `--timing-corner <NAME>`. When set, the IR's corner of
    /// that name is selected; when unset, corner index 0 (the first
    /// declared corner) is used.
    pub timing_corner: Option<String>,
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
    /// Optional `--corner <NAME>` — the ADR 0019 D5 PVT corner to read L4
    /// timing from in the descriptor-driven no-SDF pre-layout timing path.
    /// Names a corner in the resolved descriptor's corner set; absent uses the
    /// descriptor's `default_corner`. Distinct from `timing_corner`, which
    /// selects a corner in a per-design timing IR (ADR 0002).
    pub corner: Option<String>,
    /// `--timed` requested pre-layout timing without an SDF/IR. Triggers the
    /// no-SDF timing path (ADR 0019 D5) to source L4 from the cell-model-IR
    /// descriptor even when `--liberty` is absent. When false, that path fires
    /// only if `--liberty` was passed (legacy opt-in).
    pub timed: bool,
    /// Internal net names of config-declared *derived* (on-die divided) clocks
    /// (gpu-eda/Jacquard#185). Populated by `cmd_cosim` from the testbench
    /// `clocks[]` entries with a `net`. The clock tracer stops at each of these
    /// nets and takes the clock's edges from its divider (see
    /// `AIG::derived_clocks`). Empty = no derived clocks (every non-cosim path
    /// and any cosim without them).
    pub derived_clock_nets: Vec<String>,
    /// Says which clocks the slacks from `timing_ir` are for. Without it they're all for
    /// `clock_period_ps`.
    pub testbench: Option<TestbenchConfig>,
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

impl DesignArgs {
    /// Whether to look for the design's delays. `timed` is enough: they can come from a
    /// cell library's descriptor.
    fn has_timing_source(&self) -> bool {
        self.timing_ir.is_some() || self.sdf.is_some() || self.liberty.is_some() || self.timed
    }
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
    let clocks = settle_clocks(&aig, &netlistdb, args);
    let mut script = FlattenedScriptV1::io_only(&aig, input_layout(&aig), args.xprop);
    if args.has_timing_source() {
        let first_flop = script.place_flops(&aig);
        load_timing(&mut script, &aig, &netlistdb, args, &clocks);
        script.keep_report_bits(first_flop);
    }
    LoadedDesign {
        netlistdb,
        aig,
        script,
        json_path,
        testbench: clocks.testbench,
        clock_overrides: clocks.overrides,
    }
}

/// Load a design through the full pipeline: netlist → AIG → staged → script.
///
/// Detects cell library (AIGPDK, SKY130, or GF180MCU), loads display info
/// from JSON, builds the flattened script, and optionally loads SDF timing
/// data.
pub fn load_design(args: &DesignArgs) -> LoadedDesign {
    let (netlistdb, aig, json_path) = load_aig(args);
    let clocks = settle_clocks(&aig, &netlistdb, args);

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

    if args.has_timing_source() {
        load_timing(&mut script, &aig, &netlistdb, args, &clocks);
    }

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
        testbench: clocks.testbench,
        clock_overrides: clocks.overrides,
    }
}

/// The timing file and the clocks of a run.
#[derive(Default)]
struct RunClocks {
    timing_ir: Option<TimingIrFile>,
    /// `None` if there's no timing file, or if it's too old to say.
    sdc: Option<SdcClocks>,
    /// `None` for `sim`, which has one period.
    clocking: Option<Clocking>,
    testbench: Option<TestbenchConfig>,
    overrides: Vec<ClockOverride>,
}

/// Load the timing file, and settle the clocks of `cosim` with it. Exits if that fails, before
/// the slow part of loading a design.
fn settle_clocks(aig: &AIG, netlistdb: &NetlistDB, args: &DesignArgs) -> RunClocks {
    let timing_ir = args.timing_ir.as_deref().and_then(read_timing_ir);
    let sdc =
        (timing_ir.as_ref()).and_then(|file| SdcClocks::from_ir(aig, netlistdb, &file.view()));
    let mut clocks = RunClocks {
        timing_ir,
        sdc,
        testbench: args.testbench.clone(),
        ..Default::default()
    };
    let Some(config) = &mut clocks.testbench else {
        return clocks;
    };
    let (Some(file), Some(path)) = (&clocks.timing_ir, &args.timing_ir) else {
        or_exit(clocking::require_periods(config));
        return clocks;
    };
    if clocks.sdc.is_none() {
        clilog::warn!(
            "{} doesn't say which clocks its SDC has, so they aren't compared with the config's. \
             {}",
            path.display(),
            how_to_convert_again(&file.view(), path)
        );
    }
    let settled = or_exit(clocking::settle(
        aig,
        netlistdb,
        config,
        clocks.sdc.as_ref(),
    ));
    clocks.clocking = Some(settled.clocking);
    clocks.overrides = settled.overrides;
    clocks
}

fn or_exit<T>(result: Result<T, String>) -> T {
    result.unwrap_or_else(|why| {
        eprintln!("Error: {why}");
        std::process::exit(1);
    })
}

fn read_timing_ir(path: &Path) -> Option<TimingIrFile> {
    let file = TimingIrFile::from_path(path)
        .map_err(|e| clilog::warn!("Failed to load timing IR: {e}"))
        .ok()?;
    warn_if_outdated(&file.view(), path);
    Some(file)
}

/// Work out the design's path timing, from the first source of delays that `args` have.
fn load_timing(
    script: &mut FlattenedScriptV1,
    aig: &AIG,
    netlistdb: &NetlistDB,
    args: &DesignArgs,
    clocks: &RunClocks,
) {
    // Load timing IR if provided (preferred path, per docs/architecture/decisions/0006-sdf-preprocessing-model.md).
    if let Some(ref ir_path) = args.timing_ir {
        // `settle_clocks` has warned that it didn't load.
        let Some(ir_file) = &clocks.timing_ir else {
            return;
        };
        let clocking = clocks
            .clocking
            .clone()
            .unwrap_or_else(|| one_period(aig, args.clock_period_ps, clocks.sdc.as_ref()).into());
        clilog::info!(
            "Loading timing IR: {:?} (clock_period={}ps)",
            ir_path,
            clocking.main_period_ps()
        );
        apply_timing_ir(
            script,
            aig,
            netlistdb,
            ir_file,
            clocking,
            args.liberty.as_deref(),
            args.timing_corner.as_deref(),
            args.cell_descriptor.as_deref(),
            args.bundled_descriptor.as_deref(),
            args.corner.as_deref(),
            args.worst_paths,
            args.sdf_debug,
        );
    } else if let Some(ref sdf_path) = args.sdf {
        // Per ADR 0006 § Amendment: --sdf is processed by subprocessing
        // `opensta-to-ir` (and through it OpenSTA). This is the shipping
        // mechanism, not an interim bridge. The hand-rolled `load_sdf`
        // path is gone; only `cosim_metal.rs` still ships an unrelated
        // pre-converted-IR-only path.
        load_sdf_via_opensta_to_ir(
            script,
            aig,
            netlistdb,
            sdf_path,
            &args.netlist_verilog,
            args.liberty.as_deref(),
            args.top_module.as_deref(),
            args.clock_period_ps,
            args.timing_corner.as_deref(),
            args.cell_descriptor.as_deref(),
            args.bundled_descriptor.as_deref(),
            args.corner.as_deref(),
            args.worst_paths,
            args.sdf_debug,
        );
    } else {
        // Pre-layout (no-SDF, no-IR) timing. ADR 0019 D5: source per-cell-type L4
        // from the cell-model-IR descriptor (explicit > bundled > netlist-prefix
        // auto-select), with `--liberty` as an explicit `.lib` override and AIGPDK
        // as the default — one implementation via `resolve_timing_library`. The
        // trigger stays opt-in so functional runs pay no timing cost: fire when
        // `--liberty` was passed (legacy) or `--timed` requested it (the D5 case —
        // timing from the embedded descriptor with no `--liberty`).
        let lib = crate::liberty_parser::resolve_timing_library(
            netlistdb.celltypes.iter().map(|s| s.as_str()),
            args.cell_descriptor.as_deref(),
            args.bundled_descriptor.as_deref(),
            args.corner.as_deref(),
            args.liberty.as_deref(),
        );
        let clock_ps = one_period(aig, args.clock_period_ps, None);
        clilog::info!(
            "Loading pre-layout timing '{}' (clock_period={}ps)",
            lib.name,
            clock_ps
        );
        script.path_timing = Some(PathTiming::from_library(
            aig,
            netlistdb,
            &script.input_map,
            &lib,
            clock_ps,
            args.worst_paths,
        ));
    }
}

/// The period that `sim` checks every path against: the user's, or else the one that all
/// clocks of the timing file's SDC share. Exits if there is none.
fn one_period(aig: &AIG, clock_period_ps: Option<u64>, sdc: Option<&SdcClocks>) -> u64 {
    if !aig.derived_clocks.is_empty() {
        clilog::warn!(
            "The design divides its own clocks, but `sim` checks every path against one period, \
             so timing reports can be false or missing. `cosim` gives each clock its own"
        );
    }
    let in_sdc = sdc.map(|sdc| sdc.periods().clone()).unwrap_or_default();
    match (clock_period_ps, in_sdc.first()) {
        (Some(given), first) => {
            if first.is_some() && !in_sdc.contains(&given) {
                clilog::warn!(
                    "--clock-period is {given} ps, but the clocks of the timing file's SDC have \
                     {in_sdc:?}"
                );
            }
            given
        }
        (None, Some(&period_ps)) if in_sdc.len() == 1 => {
            clilog::info!("Clock period: {period_ps} ps, from the timing file's SDC");
            period_ps
        }
        (None, first) => {
            let why = match first {
                Some(_) => format!("the timing file's clocks have several periods: {in_sdc:?} ps"),
                None => "nothing else gives it".to_string(),
            };
            or_exit(Err(format!(
                "timing checks need --clock-period <ps>, because {why}"
            )))
        }
    }
}

/// Convert SDF → IR via `opensta-to-ir` (subprocesses OpenSTA), then
/// consume the IR through [`apply_timing_ir`].
///
/// Subprocess wrapper per ADR 0006 § Amendment. Requires Liberty +
/// Verilog (OpenSTA links the design from these). Per WS-RH.1, missing
/// or out-of-date OpenSTA — and missing Liberty when `--sdf` was
/// requested — are hard errors, not silent fall-throughs.
#[allow(clippy::too_many_arguments)]
pub fn load_sdf_via_opensta_to_ir(
    script: &mut FlattenedScriptV1,
    aig: &AIG,
    netlistdb: &NetlistDB,
    sdf_path: &Path,
    verilog_path: &Path,
    liberty_path: Option<&Path>,
    top_module: Option<&str>,
    clock_period_ps: Option<u64>,
    corner_name: Option<&str>,
    cell_descriptor: Option<&Path>,
    bundled_descriptor: Option<&str>,
    l4_corner: Option<&str>,
    worst_paths: usize,
    debug: bool,
) {
    let liberty_path = liberty_path.unwrap_or_else(|| {
        panic!(
            "--sdf requires --liberty <PATH>. OpenSTA needs the Liberty library to link the \
             design. Alternatively, pre-convert the SDF with `opensta-to-ir` and pass the \
             result via --timing-ir."
        );
    });

    let clock_ps = one_period(aig, clock_period_ps, None);

    let located = opensta_to_ir::opensta::locate_and_check(None).unwrap_or_else(|e| {
        panic!("--sdf requires OpenSTA: {e}");
    });
    if located.version > opensta_to_ir::opensta::MAX_TESTED_OPENSTA_VERSION {
        clilog::warn!(
            "Detected OpenSTA v{}, newer than the latest tested version v{}. \
             Please report any timing discrepancies.",
            located.version,
            opensta_to_ir::opensta::MAX_TESTED_OPENSTA_VERSION
        );
    }

    let top = top_module.unwrap_or_else(|| {
        verilog_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("top")
    });

    let corners = vec![opensta_to_ir::opensta::CornerSpec::single_default(vec![
        liberty_path.to_path_buf(),
    ])];
    let verilog_paths = vec![verilog_path.to_path_buf()];
    let invocation = opensta_to_ir::opensta::Invocation {
        corners: &corners,
        verilog: &verilog_paths,
        sdf: Some(sdf_path),
        spef: None,
        sdc: None,
        top,
        generator_version: env!("CARGO_PKG_VERSION"),
    };

    clilog::info!(
        "Loading SDF via opensta-to-ir (OpenSTA v{}): {:?} (clock_period={}ps)",
        located.version,
        sdf_path,
        clock_ps
    );

    let doc = opensta_to_ir::opensta::run(&located.binary, &invocation, false, false)
        .unwrap_or_else(|e| panic!("opensta-to-ir failed processing {sdf_path:?}: {e}"));

    let (ir_buf, _stats) = opensta_to_ir::builder::build_ir(&doc, env!("CARGO_PKG_VERSION"), None);
    let ir_file = TimingIrFile::from_bytes(ir_buf)
        .unwrap_or_else(|e| panic!("opensta-to-ir produced invalid IR: {e}"));

    // OpenSTA needed the Liberty file, so it's always the override here.
    apply_timing_ir(
        script,
        aig,
        netlistdb,
        &ir_file,
        clock_ps,
        Some(liberty_path),
        corner_name,
        cell_descriptor,
        bundled_descriptor,
        l4_corner,
        worst_paths,
        debug,
    );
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

/// Compute the design's path timing from a timing IR.
#[allow(clippy::too_many_arguments)]
fn apply_timing_ir(
    script: &mut FlattenedScriptV1,
    aig: &AIG,
    netlistdb: &NetlistDB,
    ir_file: &TimingIrFile,
    clocking: impl Into<Clocking>,
    liberty_fallback_path: Option<&Path>,
    corner_name: Option<&str>,
    cell_descriptor: Option<&Path>,
    bundled_descriptor: Option<&str>,
    l4_corner: Option<&str>,
    worst_paths: usize,
    debug: bool,
) {
    // ADR 0019 D5: cells absent from the timing IR fall back to the cell-model-
    // IR descriptor's L4 (explicit > bundled > netlist-prefix auto-select), with
    // `--liberty` as the override. The per-instance IR stays PRIMARY (ADR 0002).
    let liberty_fallback = Some(crate::liberty_parser::resolve_timing_library(
        netlistdb.celltypes.iter().map(|s| s.as_str()),
        cell_descriptor,
        bundled_descriptor,
        l4_corner,
        liberty_fallback_path,
    ));

    let ir = ir_file.view();
    let corner_index = crate::flatten::resolve_corner_index(&ir, corner_name)
        .unwrap_or_else(|e| panic!("--timing-corner: {e}"));
    script.path_timing = Some(PathTiming::from_ir(
        aig,
        netlistdb,
        &script.input_map,
        &ir,
        clocking,
        corner_index,
        liberty_fallback.as_ref(),
        worst_paths,
        debug,
    ));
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
