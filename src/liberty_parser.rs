// SPDX-FileCopyrightText: Copyright (c) 2024 NVIDIA CORPORATION & AFFILIATES. All rights reserved.
// SPDX-License-Identifier: Apache-2.0
//! Delays and checks of each cell type (L4), from a Liberty (`.lib`) file or from a cell-model
//! descriptor. Both give the same [`TimingLibrary`].
//!
//! [`liberty_parse`] reads the file (Decision 0019 D6). Only the first value of each table counts.

use cell_model_ir::{ArcKind, ArcSense};
use indexmap::IndexMap;
use liberty_parse::timing::pin_arcs;
use liberty_parse::LibertyGroup;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

/// A delay from an input pin to an output pin, or a check of a data pin against a clock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimingArc {
    /// The input pin, or the clock of a check. Liberty allows several, with spaces between them.
    pub related_pin: String,
    pub kind: ArcKind,
    /// Delay to the output's rising edge, or the check's time for a rising data edge.
    pub rise_ps: Option<u64>,
    /// The same for the falling edge.
    pub fall_ps: Option<u64>,
    /// Which output edge an input edge causes
    pub sense: ArcSense,
}

/// Timing information for a cell.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CellTiming {
    /// Cell name
    pub name: String,
    /// The arcs to each pin that has any, by pin name
    pub pins: IndexMap<String, Vec<TimingArc>>,
}

impl CellTiming {
    fn add_arc(&mut self, pin: &str, arc: TimingArc) {
        self.pins.entry(pin.to_string()).or_default().push(arc);
    }
}

/// A Liberty timing library containing cell timing data.
#[derive(Debug, Clone, Default)]
pub struct TimingLibrary {
    /// Library name
    pub name: String,
    /// Cells in the library, keyed by cell name
    pub cells: IndexMap<String, CellTiming>,
}

/// Which process corner to take from a cell library.
#[derive(Debug, Clone, Copy)]
pub enum LibraryCorner<'a> {
    /// The library's own default.
    Default,
    /// This one. It's an error if the library doesn't have it.
    Named(&'a str),
    /// This one, or else the default with a warning. For cells that a timing file lacks at its
    /// corner of that name.
    LikeTimingFile(&'a str),
}

/// The [`TimingLibrary`] for a run, for timing before layout and for cells that a timing IR lacks.
///
/// The first of these that there is (Decisions 0019 D5 and 0040):
/// 1. **`--liberty <path>`.** Cells of the design that it lacks come from the descriptor.
/// 2. **A cell-model descriptor:** `--cell-descriptor <path>`, `--bundled-descriptor <name>`, or the
///    one that fits the netlist's cells.
/// 3. **AIGPDK's library.**
///
/// `cell_types` is the netlist's cell-type set. Fails on a corner that the library doesn't
/// have, or a Liberty file that doesn't load. Panics with an actionable message on a bad
/// `--cell-descriptor` path/unknown bundled name (via [`crate::bundled_descriptors::resolve`]),
/// or an ambiguous auto-select.
pub fn resolve_timing_library<'a>(
    cell_types: impl Iterator<Item = &'a str> + Clone,
    cell_descriptor: Option<&Path>,
    bundled_descriptor: Option<&str>,
    corner: LibraryCorner,
    liberty: Option<&Path>,
) -> Result<TimingLibrary, String> {
    let descriptor = crate::bundled_descriptors::resolve(cell_descriptor, bundled_descriptor)
        .or_else(|| {
            crate::bundled_descriptors::auto_select(cell_types.clone())
                .unwrap_or_else(|e| panic!("{e}"))
        });
    if let (Some(ir), None) = (&descriptor, liberty) {
        return descriptor_timing(ir, corner);
    }
    let mut library = match liberty {
        Some(path) => TimingLibrary::from_file(path)
            .map_err(|e| format!("loading --liberty {}: {e}", path.display()))?,
        None => TimingLibrary::load_aigpdk().expect("Failed to load default AIGPDK library"),
    };
    match corner {
        LibraryCorner::Named(name) => {
            return Err(format!(
                "the cell library {} has one corner, without a name, so --corner {name} can't \
                 choose it. Leave the option out",
                library.name
            ))
        }
        // The user chose the Liberty file, so it's for the right corner.
        LibraryCorner::LikeTimingFile(name) if liberty.is_none() => {
            warn_no_corner(&library.name, name)
        }
        _ => {}
    }
    if let Some(ir) = &descriptor {
        library.add_lacking_cells(cell_types, ir, corner)?;
    }
    Ok(library)
}

/// A descriptor's timing at the corner.
fn descriptor_timing(
    ir: &cell_model_ir::CellModelIr,
    corner: LibraryCorner,
) -> Result<TimingLibrary, String> {
    let corner_name = match corner {
        LibraryCorner::LikeTimingFile(name) if ir.corner_index(name).is_none() => {
            warn_no_corner(&ir.library.name, name);
            &ir.default_corner
        }
        LibraryCorner::Named(name) | LibraryCorner::LikeTimingFile(name) => name,
        LibraryCorner::Default => &ir.default_corner,
    };
    let corner_index = ir.corner_index(corner_name).ok_or_else(|| {
        let known: Vec<&str> = ir.corners.iter().map(|c| c.name.as_str()).collect();
        format!(
            "the cell library {} has no corner {corner_name}. It has: {}",
            ir.library.name,
            known.join(", ")
        )
    })?;
    clilog::info!(
        "L4 timing from cell-model-IR descriptor '{}' at corner '{}' (index {})",
        ir.library.name,
        corner_name,
        corner_index
    );
    Ok(TimingLibrary::from_cell_model_ir(ir, corner_index))
}

fn warn_no_corner(library: &str, corner: &str) {
    clilog::warn!(
        "The cell library {library} has no corner {corner}. Cells that the timing file lacks take \
         their delays from its default corner"
    );
}

impl TimingLibrary {
    /// Load a Liberty library from a file path.
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, String> {
        let content =
            fs::read_to_string(path.as_ref()).map_err(|e| format!("Failed to read file: {}", e))?;
        Self::parse(&content)
    }

    /// Take the design's cells that this library has no arcs for from a descriptor, with a warning
    /// that names them. Cells without timing there, such as fill cells, aren't worth one.
    fn add_lacking_cells<'a>(
        &mut self,
        cell_types: impl Iterator<Item = &'a str>,
        ir: &cell_model_ir::CellModelIr,
        corner: LibraryCorner,
    ) -> Result<(), String> {
        // A netlist names a type once per cell.
        let cell_types: BTreeSet<&str> = cell_types.collect();
        let lacking: Vec<&str> = (cell_types.into_iter())
            .filter(|&name| {
                let timed = |cell: &cell_model_ir::CellModel| {
                    let has_arcs = |t: &cell_model_ir::CellTiming| {
                        !t.delays.is_empty() || !t.constraints.is_empty()
                    };
                    cell.cell_type == name && cell.timing.as_ref().is_some_and(has_arcs)
                };
                self.cells.get(name).is_none_or(|c| c.pins.is_empty()) && ir.cells.iter().any(timed)
            })
            .collect();
        if lacking.is_empty() {
            return Ok(());
        }
        let mut descriptor = descriptor_timing(ir, corner)?;
        clilog::warn!(
            "{} has no timing for {} of the design's cell types. Where a timing file doesn't \
             cover them either, they use the descriptor of {}, which can be for another corner: {}",
            self.name,
            lacking.len(),
            descriptor.name,
            lacking.join(", ")
        );
        for name in lacking {
            self.cells.extend(descriptor.cells.swap_remove_entry(name));
        }
        Ok(())
    }

    /// Load the default AIGPDK library.
    pub fn load_aigpdk() -> Result<Self, String> {
        // Embedded, because the source tree isn't there when a released binary runs.
        Self::parse(include_str!("../aigpdk/aigpdk.lib"))
    }

    /// Project a cell-model-IR descriptor's L4 timing (ADR 0019 D5) onto a
    /// [`TimingLibrary`], selecting one corner.
    ///
    /// This is the descriptor-driven counterpart of [`Self::from_file`]: instead
    /// of parsing a `.lib` at runtime, the per-cell-type timing is taken from
    /// the IR's pre-extracted, corner-keyed [`cell_model_ir::CellTiming`] arcs.
    /// It has the same arcs as a parsed `.lib`, so its users needn't know which it came from.
    ///
    /// `corner_index` selects which within-corner derate triple to read; the
    /// **typ** value is rounded to integer ps (the legacy `TimingLibrary` is
    /// integer-ps and the runtime's `u16` raw-ps would round anyway — ADR 0019
    /// D5 notes the sub-ns difference vs the oracle's `.lib` parse). Picoseconds
    /// are consumed directly.
    pub fn from_cell_model_ir(ir: &cell_model_ir::CellModelIr, corner_index: u32) -> Self {
        // Pick the TimingValue for the selected corner; fall back to the first
        // entry if the arc was characterized at a different corner set.
        let pick = |vals: &[cell_model_ir::TimingValue]| -> Option<u64> {
            vals.iter()
                .find(|v| v.corner_index == corner_index)
                .or_else(|| vals.first())
                .map(|v| whole_ps(v.typ))
        };

        let mut lib = TimingLibrary {
            name: ir.library.name.clone(),
            cells: IndexMap::new(),
        };

        for cell in &ir.cells {
            let Some(timing) = &cell.timing else {
                continue;
            };
            let mut ct = CellTiming {
                name: cell.cell_type.clone(),
                pins: IndexMap::new(),
            };

            for arc in &timing.delays {
                let new = TimingArc {
                    related_pin: arc.from_pin.clone(),
                    kind: ArcKind::Delay(arc.kind),
                    rise_ps: pick(&arc.rise),
                    fall_ps: pick(&arc.fall),
                    sense: arc.sense,
                };
                ct.add_arc(&arc.to_pin, new);
            }

            for arc in &timing.constraints {
                let new = TimingArc {
                    related_pin: arc.related_pin.clone(),
                    kind: ArcKind::Constraint(arc.kind, arc.edge),
                    rise_ps: pick(&arc.rise),
                    fall_ps: pick(&arc.fall),
                    sense: ArcSense::Either,
                };
                ct.add_arc(&arc.data_pin, new);
            }

            lib.cells.insert(cell.cell_type.clone(), ct);
        }

        lib
    }

    /// Parse Liberty content from a string.
    ///
    /// Fails if it has no cells, because every delay would then silently be
    /// missing. The top-level file of a library that keeps each cell in a file
    /// of its own, as GF180MCU does, is such a one.
    ///
    /// Test fixtures that intentionally provide skeletal Liberty content
    /// can use [`Self::parse_unchecked`] to bypass the check.
    pub fn parse(content: &str) -> Result<Self, String> {
        let lib = Self::parse_unchecked(content)?;
        if lib.cells.is_empty() {
            return Err(format!(
                "the library {} has no cells in this file. Some libraries, such as GF180MCU, keep \
                 each cell in a file of its own. Jacquard needs one file with all of them",
                lib.name
            ));
        }
        Ok(lib)
    }

    /// Parse Liberty content without the non-empty-cells sanity check.
    ///
    /// For test fixtures that intentionally provide minimal Liberty input,
    /// or for callers that have already validated the input by other means.
    /// Production paths should prefer [`Self::parse`].
    pub fn parse_unchecked(content: &str) -> Result<Self, String> {
        let root = liberty_parse::parse(content)?;
        read_library(&root)
    }

    /// Get timing for a cell by name.
    pub fn get_cell(&self, name: &str) -> Option<&CellTiming> {
        self.cells.get(name)
    }
}

/// The timing of a parsed Liberty file.
fn read_library(root: &LibertyGroup) -> Result<TimingLibrary, String> {
    let mut lib = TimingLibrary {
        name: root.first_name().unwrap_or("").to_string(),
        ..Default::default()
    };
    let ps_per_unit = liberty_parse::ps_per_time_unit(root)?;
    for cell_group in root.groups_of_type("cell") {
        let mut cell = CellTiming {
            name: cell_group.first_name().unwrap_or("").to_string(),
            ..Default::default()
        };
        let is_pin = |group: &&LibertyGroup| matches!(group.group_type.as_str(), "pin" | "bus");
        for pin in cell_group.groups.iter().filter(is_pin) {
            let arcs =
                pin_arcs(pin, ps_per_unit).map_err(|e| format!("cell {}, {e}", cell.name))?;
            for arc in arcs {
                let new = TimingArc {
                    related_pin: arc.related_pin.to_string(),
                    kind: arc.kind,
                    rise_ps: arc.rise_ps.map(whole_ps),
                    fall_ps: arc.fall_ps.map(whole_ps),
                    sense: arc.sense,
                };
                cell.add_arc(pin.first_name().unwrap_or(""), new);
            }
        }
        lib.cells.insert(cell.name.clone(), cell);
    }
    Ok(lib)
}

fn whole_ps(ps: f64) -> u64 {
    ps.round() as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use cell_model_ir::{ClockEdge, ConstraintKind, DelayKind};

    impl CellTiming {
        /// The worst rise and fall times of the arcs of this kind, at any output.
        fn max_delay(&self, kind: DelayKind) -> Option<(u64, u64)> {
            let arcs = self.pins.values().flatten();
            arcs.filter(|arc| arc.kind == ArcKind::Delay(kind))
                .map(|arc| (arc.rise_ps.unwrap(), arc.fall_ps.unwrap()))
                .reduce(|a, b| (a.0.max(b.0), a.1.max(b.1)))
        }

        /// A data pin's times for the clock's rising edge.
        fn check(&self, data_pin: &str, kind: ConstraintKind) -> Option<(u64, u64)> {
            let kind = ArcKind::Constraint(kind, ClockEdge::Rising);
            let mut arcs = self.pins.get(data_pin)?.iter();
            let arc = arcs.find(|arc| arc.kind == kind)?;
            Some((arc.rise_ps?, arc.fall_ps?))
        }
    }

    #[test]
    fn test_parse_aigpdk() {
        let lib = TimingLibrary::load_aigpdk().expect("Failed to load AIGPDK library");

        assert_eq!(lib.name, "aigpdk");

        let inverter = lib.cells["INV"]
            .max_delay(DelayKind::Combinational)
            .unwrap();
        assert_eq!(inverter, (0, 0)); // 0.0001ps rounds to 0
        let dff = &lib.cells["DFF"];
        assert_eq!(dff.check("D", ConstraintKind::Setup), Some((0, 0)));
        assert_eq!(dff.check("D", ConstraintKind::Hold), Some((0, 0)));
        assert_eq!(dff.max_delay(DelayKind::ClockToOutput), Some((0, 0)));
        for gate in ["00_0", "01_0", "10_0", "11_0", "11_1"] {
            let gate = &lib.cells[&format!("AND2_{gate}")];
            assert_eq!(
                gate.max_delay(DelayKind::Combinational).unwrap(),
                (1, 1),
                "{}",
                gate.name
            );
        }
    }

    #[test]
    fn test_parse_sky130_format() {
        // Test SKY130-style liberty format with quoted names
        let sky130_lib = r#"
library ("sky130_fd_sc_hd__tt_025C_1v80") {
  time_unit : "1ns";
  cell ("sky130_fd_sc_hd__inv_1") {
    pin ("A") {
      direction : input;
    }
    pin ("Y") {
      direction : output;
      timing () {
        related_pin : "A";
        cell_rise (scalar) {
          values ("0.050");
        }
        cell_fall (scalar) {
          values ("0.045");
        }
      }
    }
  }
  cell ("sky130_fd_sc_hd__dfxtp_1") {
    pin ("CLK") {
      direction : input;
      clock : true;
    }
    pin ("D") {
      direction : input;
      timing () {
        related_pin : "CLK";
        timing_type : setup_rising;
        rise_constraint (scalar) {
          values ("0.080");
        }
        fall_constraint (scalar) {
          values ("0.075");
        }
      }
    }
    pin ("Q") {
      direction : output;
      timing () {
        related_pin : "CLK";
        timing_type : rising_edge;
        cell_rise (scalar) {
          values ("0.150");
        }
        cell_fall (scalar) {
          values ("0.140");
        }
      }
    }
  }
}
"#;

        let lib = TimingLibrary::parse(sky130_lib).expect("Failed to parse SKY130-style library");

        // Check library name
        assert_eq!(lib.name, "sky130_fd_sc_hd__tt_025C_1v80");

        // Check inverter cell
        let inv_cell = lib.get_cell("sky130_fd_sc_hd__inv_1");
        assert!(inv_cell.is_some(), "Missing inverter cell");
        let inv = inv_cell.unwrap();
        let (rise, fall) = inv.max_delay(DelayKind::Combinational).unwrap();
        assert_eq!(rise, 50); // 0.050 ns
        assert_eq!(fall, 45); // 0.045 ns

        // Check DFF cell
        let dff_cell = lib.get_cell("sky130_fd_sc_hd__dfxtp_1");
        assert!(dff_cell.is_some(), "Missing DFF cell");
        let dff = dff_cell.unwrap();

        // Check setup time
        let setup = dff.check("D", ConstraintKind::Setup);
        assert!(setup.is_some(), "Missing setup time");
        let (rise_setup, fall_setup) = setup.unwrap();
        assert_eq!(rise_setup, 80);
        assert_eq!(fall_setup, 75);

        // Check clock-to-Q
        let clk_q = dff.max_delay(DelayKind::ClockToOutput);
        assert!(clk_q.is_some(), "Missing clock-to-Q");
        let (rise_q, fall_q) = clk_q.unwrap();
        assert_eq!(rise_q, 150);
        assert_eq!(fall_q, 140);
    }

    /// `TimingLibrary::from_cell_model_ir` (ADR 0019 D5) must project the IR's
    /// corner-keyed L4 arcs onto the same aggregate views the runtime consumes
    /// (delays and checks),
    /// selecting the requested corner and rounding `typ` ps to integer.
    #[test]
    fn from_cell_model_ir_projects_selected_corner() {
        use cell_model_ir::{
            CellKind, CellModel, CellTiming as IrCellTiming, ConstraintArc, DelayArc,
            Direction as IrDir, LibraryMeta, Pin, TimingValue,
        };
        let mut ir = cell_model_ir::CellModelIr::new(LibraryMeta {
            name: "demo".into(),
            prefixes: vec!["demo_".into()],
        });
        ir.corners = vec![
            cell_model_ir::Corner {
                name: "ss".into(),
                process: "ss".into(),
                voltage: 1.0,
                temperature: 125.0,
            },
            cell_model_ir::Corner {
                name: "tt".into(),
                process: "tt".into(),
                voltage: 1.2,
                temperature: 25.0,
            },
        ];
        ir.default_corner = "tt".into();
        // Per-corner triple: index 0 (ss) slower, index 1 (tt) typical. The
        // `.4`/`.6` values verify integer rounding too.
        let tv = |ci: u32, v: f64| TimingValue {
            corner_index: ci,
            min: v,
            typ: v,
            max: v,
        };
        let dff = CellModel {
            cell_type: "demo_dff".into(),
            kind: CellKind::Dff,
            pins: vec![
                Pin {
                    name: "CLK".into(),
                    direction: IrDir::Input,
                },
                Pin {
                    name: "D".into(),
                    direction: IrDir::Input,
                },
                Pin {
                    name: "Q".into(),
                    direction: IrDir::Output,
                },
            ],
            logic: None,
            sequential: None,
            timing: Some(IrCellTiming {
                delays: vec![DelayArc {
                    from_pin: "CLK".into(),
                    to_pin: "Q".into(),
                    kind: DelayKind::ClockToOutput,
                    rise: vec![tv(0, 300.0), tv(1, 150.4)],
                    fall: vec![tv(0, 280.0), tv(1, 140.6)],
                    sense: ArcSense::Either,
                }],
                constraints: vec![
                    ConstraintArc {
                        data_pin: "D".into(),
                        related_pin: "CLK".into(),
                        kind: ConstraintKind::Setup,
                        edge: ClockEdge::Rising,
                        rise: vec![tv(0, 160.0), tv(1, 80.0)],
                        fall: vec![tv(0, 150.0), tv(1, 75.0)],
                    },
                    ConstraintArc {
                        data_pin: "D".into(),
                        related_pin: "CLK".into(),
                        kind: ConstraintKind::Hold,
                        edge: ClockEdge::Rising,
                        rise: vec![tv(0, 40.0), tv(1, 20.0)],
                        fall: vec![tv(0, 36.0), tv(1, 18.0)],
                    },
                ],
                sram: None,
            }),
        };
        ir.cells.push(dff);

        // Select the `tt` corner (index 1) and confirm projection + rounding.
        let lib = TimingLibrary::from_cell_model_ir(&ir, 1);
        let cell = lib.get_cell("demo_dff").expect("cell projected");
        assert_eq!(cell.max_delay(DelayKind::ClockToOutput), Some((150, 141))); // 150.4→150, 140.6→141
        assert_eq!(cell.check("D", ConstraintKind::Setup), Some((80, 75)));
        assert_eq!(cell.check("D", ConstraintKind::Hold), Some((20, 18)));

        // Select the `ss` corner (index 0) and confirm the other derate.
        let lib_ss = TimingLibrary::from_cell_model_ir(&ir, 0);
        let cell_ss = lib_ss.get_cell("demo_dff").unwrap();
        assert_eq!(
            cell_ss.max_delay(DelayKind::ClockToOutput),
            Some((300, 280))
        );
        assert_eq!(cell_ss.check("D", ConstraintKind::Setup), Some((160, 150)));

        // `--corner` picks one by name.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("demo.json");
        ir.write_to(&path).unwrap();
        let clock_to_q = |corner| {
            let library =
                resolve_timing_library(std::iter::empty(), Some(&path), None, corner, None)?;
            let (rise, _) = library
                .get_cell("demo_dff")
                .unwrap()
                .max_delay(DelayKind::ClockToOutput)
                .unwrap();
            Ok::<u64, String>(rise)
        };
        assert_eq!(clock_to_q(LibraryCorner::Default), Ok(150));
        assert_eq!(clock_to_q(LibraryCorner::Named("ss")), Ok(300));
        assert_eq!(clock_to_q(LibraryCorner::LikeTimingFile("ss")), Ok(300));
        assert_eq!(clock_to_q(LibraryCorner::LikeTimingFile("ff")), Ok(150));
        let why = clock_to_q(LibraryCorner::Named("ff")).unwrap_err();
        assert!(why.contains("no corner ff. It has: ss, tt"), "{why}");
        // A Liberty file has one corner, without a name.
        let in_liberty = |corner| {
            resolve_timing_library(std::iter::empty(), None, None, corner, None).map(|_| ())
        };
        assert_eq!(in_liberty(LibraryCorner::LikeTimingFile("ff")), Ok(()));
        assert!(in_liberty(LibraryCorner::Named("ff")).is_err());
    }

    /// Liberty input that looks real but contains no cells. `parse` should
    /// fail loudly rather than silently succeed with an empty library.
    #[test]
    fn parse_rejects_library_input_with_zero_cells() {
        let no_cells = r#"library(test) {
            technology(cmos);
            time_unit : "1ps";
        }"#;
        let err = TimingLibrary::parse(no_cells)
            .expect_err("expected parse() to reject zero-cell Liberty input");
        assert!(
            err.contains("test has no cells"),
            "unexpected error message: {err}"
        );
    }

    /// `parse_unchecked` is the explicit opt-out for fixtures that
    /// intentionally provide skeletal Liberty content.
    #[test]
    fn parse_unchecked_accepts_zero_cell_library() {
        let no_cells = r#"library(test) {
            technology(cmos);
            time_unit : "1ps";
        }"#;
        let lib = TimingLibrary::parse_unchecked(no_cells)
            .expect("parse_unchecked should accept zero-cell Liberty");
        assert!(lib.cells.is_empty());
    }

    /// Decision 0040: `--liberty` comes before a descriptor, which adds only cells that it lacks.
    #[test]
    fn a_given_liberty_file_comes_before_the_descriptor() {
        let sky = crate::bundled_descriptors::load("sky130").expect("sky130 descriptor must load");
        if sky.library.prefixes.is_empty() {
            eprintln!("skipping: sky130 submodule absent at build time");
            return;
        }
        let inverter = "sky130_fd_sc_hd__inv_2";
        let flop = "sky130_fd_sc_hd__dfxtp_1";
        let cells = [inverter, flop, "sky130_fd_sc_hd__fill_1"];
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mine.lib");
        let arc = r#"timing() { related_pin : "A"; cell_rise(scalar) { values("4321"); }
                                                  cell_fall(scalar) { values("4321"); } }"#;
        let library = format!(
            "library(mine) {{ time_unit : \"1ps\"; cell({inverter}) {{ \
             pin(A) {{ direction : input; }} pin(Y) {{ direction : output; {arc} }} }} }}"
        );
        std::fs::write(&path, library).unwrap();
        let resolve = |corner, liberty: Option<&Path>| {
            resolve_timing_library(cells.iter().copied(), None, None, corner, liberty)
        };

        let mine = resolve(LibraryCorner::Default, Some(&path)).unwrap();
        let descriptor = resolve(LibraryCorner::Default, None).unwrap();
        let rise = |l: &TimingLibrary| l.cells[inverter].pins["Y"][0].rise_ps;
        assert_eq!(rise(&mine), Some(4321));
        assert_ne!(rise(&descriptor), Some(4321));
        let debug = |l: &TimingLibrary| format!("{:?}", l.cells[flop]);
        assert_eq!(debug(&mine), debug(&descriptor));
        assert_eq!(
            mine.cells.len(),
            2,
            "only the design's cells, and no fill cells"
        );

        // It has one corner. A file that can't be read isn't passed over either.
        let corner = sky.default_corner.as_str();
        assert!(resolve(LibraryCorner::Named(corner), Some(&path)).is_err());
        assert!(resolve(LibraryCorner::LikeTimingFile(corner), Some(&path)).is_ok());
        assert!(resolve(LibraryCorner::Default, Some(Path::new("no/such.lib"))).is_err());
    }

    /// A cell of its own library, in which output `Y` has these `timing ()` groups.
    fn library_of(cell: &str, timing: &str) -> String {
        format!(
            "library(mine) {{ cell({cell}) {{ pin(A) {{ direction : input; }}
             pin(Y) {{ direction : output; {timing} }} }} }}"
        )
    }

    const DELAYS: &str = r#"cell_rise(t) { values("0.02"); } cell_fall(t) { values("0.03"); }"#;

    /// Decision 0040: `--liberty` has the numbers that the library's descriptor would have at the
    /// file's corner. No cell of these libraries differs.
    #[test]
    fn a_library_gives_the_same_arcs_both_ways() {
        let libraries = [
            "gf180mcu_fd_sc_mcu7t5v0/liberty/gf180mcu_fd_sc_mcu7t5v0__tt_025C_5v00.lib",
            "gf180mcu_fd_sc_mcu9t5v0/liberty/gf180mcu_fd_sc_mcu9t5v0__tt_025C_5v00.lib",
            "sky130_fd_sc_hd/timing/sky130_fd_sc_hd__tt_025C_1v80.lib.json",
            "IHP-Open-PDK/ihp-sg13g2/libs.ref/sg13g2_stdcell/lib/sg13g2_stdcell_typ_1p20V_25C.lib",
        ];
        for library in libraries {
            let vendor = Path::new(env!("CARGO_MANIFEST_DIR")).join("vendor");
            let path = vendor.join(library);
            if !path.exists() {
                // A submodule that's there has to have the file.
                let submodule = vendor.join(library.split('/').next().unwrap());
                let mut files = fs::read_dir(submodule).into_iter().flatten();
                assert!(files.next().is_none(), "no {library}");
                eprintln!("skipping {library}: submodule absent");
                continue;
            }
            // This also puts together the libraries that keep each cell in its own file.
            let root = liberty_to_cellir::load::load_library(&path).unwrap();
            let liberty = read_library(&root).unwrap();
            let ir = liberty_to_cellir::convert::convert_library(&root, Vec::new()).unwrap();
            let descriptor = TimingLibrary::from_cell_model_ir(&ir.ir, 0);
            // The descriptor leaves out cells without timing, such as fill cells.
            let timed: Vec<&CellTiming> = (liberty.cells.values())
                .filter(|cell| !cell.pins.is_empty())
                .collect();
            assert!(timed.len() > 50, "{library}: {} cells", timed.len());
            assert_eq!(timed.len(), descriptor.cells.len(), "{library}");
            for cell in timed {
                assert_eq!(descriptor.get_cell(&cell.name), Some(cell), "{library}");
            }
        }
    }

    #[test]
    fn every_delay_to_an_output_counts() {
        use DelayKind::*;
        for (timing_type, kind) in [
            ("combinational", Combinational),
            ("combinational_fall", Combinational),
            ("three_state_enable", Combinational),
            ("three_state_enable_rise", Combinational),
            ("three_state_disable_fall", Combinational),
            ("falling_edge", ClockToOutput),
            ("clear", ClockToOutput),
        ] {
            let timing = format!(
                "timing() {{ related_pin : \"A\"; timing_type : {timing_type}; {DELAYS} }}"
            );
            let lib = TimingLibrary::parse(&library_of("c", &timing)).unwrap();
            // In nanoseconds, because the file has no unit.
            assert_eq!(
                lib.cells["c"].max_delay(kind),
                Some((20, 30)),
                "{timing_type}"
            );
        }
    }

    #[test]
    fn an_arc_without_values_is_no_arc() {
        for tables in ["", r#"cell_rise(t) { } cell_fall(t) { values(""); }"#] {
            let timing = format!("timing() {{ related_pin : \"A\"; {tables} }}");
            let lib = TimingLibrary::parse(&library_of("c", &timing)).unwrap();
            assert!(lib.cells["c"].pins.is_empty(), "{lib:?}");
        }
    }

    #[test]
    fn a_damaged_liberty_file_is_an_error() {
        let arc = format!("timing() {{ related_pin : \"A\"; {DELAYS} }}");
        let whole = library_of("c", &arc);
        let why = |text: &str| TimingLibrary::parse(text).unwrap_err();
        assert!(TimingLibrary::parse(&whole).is_ok());
        let cut_off = why(&whole[..whole.len() / 2]);
        assert!(cut_off.contains("ends inside"), "{cut_off}");
        let bad_value = why(&whole.replace("0.02", "0.0z"));
        assert!(
            bad_value.contains("cell c, pin Y: cell_rise has 0.0z"),
            "{bad_value}"
        );
        let bad_unit = why(&whole.replace("cell(c)", "time_unit : \"1xs\"; cell(c)"));
        assert!(bad_unit.contains("1xs"), "{bad_unit}");
    }

    /// Decision 0040 fills in cells that the file lacks. One without arcs is as good as lacking.
    #[test]
    fn a_cell_without_arcs_takes_the_descriptors() {
        let inverter = "INV";
        let arc = format!("timing() {{ related_pin : \"A\"; {DELAYS} }}");
        let corner = "nom_voltage : 1.8; nom_temperature : 25; cell(";
        let described = library_of(inverter, &arc).replace("cell(", corner);
        let root = liberty_parse::parse(&described).unwrap();
        let described = liberty_to_cellir::convert::convert_library(&root, Vec::new()).unwrap();
        let mut mine = TimingLibrary::parse(&library_of(inverter, "")).unwrap();
        let cells = std::iter::once(inverter);
        mine.add_lacking_cells(cells, &described.ir, LibraryCorner::Default)
            .unwrap();
        let delay = mine.cells[inverter].max_delay(DelayKind::Combinational);
        assert_eq!(delay, Some((20, 30)));
    }

    /// ADR 0019 D5: a built-in-PDK design with **no `--liberty`** must get its
    /// L4 timing from the embedded cell-model-IR descriptor. A SKY130 cell-type
    /// set auto-selects the SKY130 descriptor through `resolve_timing_library`
    /// (no `cell_descriptor`/`bundled_descriptor`/`liberty` supplied), yielding a
    /// non-empty timing library named after that descriptor — proving the no-
    /// `--liberty` timed path is served entirely from the embedded descriptor.
    #[test]
    fn no_liberty_timed_run_gets_l4_from_embedded_descriptor() {
        // SKY130 may be empty in a submodule-absent build; only assert when its
        // declared prefix is present (mirrors the bundled_descriptors tests).
        let sky = crate::bundled_descriptors::load("sky130").expect("sky130 descriptor must load");
        if sky.library.prefixes.is_empty() {
            eprintln!("skipping: sky130 submodule absent at build time");
            return;
        }

        let cells = [
            "sky130_fd_sc_hd__inv_2",
            "sky130_fd_sc_hd__nand2_1",
            "sky130_fd_sc_hd__dfxtp_1",
        ];
        // No cell_descriptor, no bundled_descriptor, no --corner, no --liberty:
        // the netlist prefix alone selects the embedded SKY130 descriptor.
        let lib = resolve_timing_library(
            cells.iter().copied(),
            None,
            None,
            LibraryCorner::Default,
            None,
        )
        .unwrap();

        assert!(
            lib.name.starts_with("sky130_fd_sc_hd__"),
            "expected the SKY130 descriptor library, got '{}'",
            lib.name
        );
        assert!(
            !lib.cells.is_empty(),
            "descriptor L4 must yield a non-empty timing library"
        );
        // The DFF cell must carry real timing arcs (setup/hold + clock→Q), i.e.
        // the L4 projection is populated, not a hollow shell.
        let dff = lib
            .cells
            .get("sky130_fd_sc_hd__dfxtp_1")
            .expect("SKY130 D-flop must be present in the descriptor L4");
        assert!(
            !dff.pins.is_empty(),
            "SKY130 D-flop must carry timing pins from descriptor L4"
        );
    }
}
