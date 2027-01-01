// SPDX-FileCopyrightText: Copyright (c) 2024 NVIDIA CORPORATION & AFFILIATES. All rights reserved.
// SPDX-License-Identifier: Apache-2.0
//! Liberty (.lib) **timing** extraction (L4 — per-cell-type
//! characterization).
//!
//! The low-level tokenizer and generic group/attribute parser now live in
//! the [`liberty_parse`] crate — the single Liberty front-end in the repo
//! (ADR 0019 D6). This module no longer parses bytes: it parses with
//! `liberty_parse::parse` and **walks** the resulting `LibertyGroup` tree
//! (see the private `walk` module) to project it onto the timing types
//! below. It extracts the scalar timing values used in `aigpdk.lib` and
//! SKY130-style libraries:
//! - Cell delays (cell_rise, cell_fall) for combinational cells
//! - Setup/hold constraints for sequential cells (DFF, DFFSR)
//! - Clock-to-Q delays for sequential cells
//! - SRAM timing (read delays, setup/hold)
//!
//! The public `TimingLibrary` / `CellTiming` / `PinTiming` / `TimingArc`
//! API is unchanged; only the parsing internals moved.

use cell_model_ir::ArcSense;
use indexmap::IndexMap;
use std::fs;
use std::path::Path;

/// Timing arc from an input pin to an output pin.
#[derive(Debug, Clone, Default)]
pub struct TimingArc {
    /// Related (input) pin name
    pub related_pin: String,
    /// Timing type (e.g., "setup_rising", "hold_rising", "rising_edge")
    pub timing_type: Option<String>,
    /// Cell rise delay in picoseconds
    pub cell_rise_ps: Option<u64>,
    /// Cell fall delay in picoseconds
    pub cell_fall_ps: Option<u64>,
    /// Rise constraint (for setup/hold) in picoseconds
    pub rise_constraint_ps: Option<u64>,
    /// Fall constraint (for setup/hold) in picoseconds
    pub fall_constraint_ps: Option<u64>,
    /// Which output edge an input edge causes
    pub sense: ArcSense,
}

/// Timing information for a single pin.
#[derive(Debug, Clone, Default)]
pub struct PinTiming {
    /// Pin name
    pub name: String,
    /// Pin direction ("input", "output", "internal")
    pub direction: String,
    /// Whether this pin is a clock
    pub is_clock: bool,
    /// Timing arcs from/to this pin
    pub timing_arcs: Vec<TimingArc>,
}

/// Timing information for a cell.
#[derive(Debug, Clone, Default)]
pub struct CellTiming {
    /// Cell name
    pub name: String,
    /// Pin timing information, keyed by pin name
    pub pins: IndexMap<String, PinTiming>,
}

/// A Liberty timing library containing cell timing data.
#[derive(Debug, Clone, Default)]
pub struct TimingLibrary {
    /// Library name
    pub name: String,
    /// Time unit (e.g., "1ps")
    pub time_unit: String,
    /// Cells in the library, keyed by cell name
    pub cells: IndexMap<String, CellTiming>,
    /// Whether it comes from a cell-model descriptor, not a Liberty file.
    pub from_descriptor: bool,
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

/// Resolve the runtime [`TimingLibrary`] a run should consume, applying the
/// ADR 0019 D5 precedence. `src/sim/setup.rs` uses it for timing before
/// layout, and for cells that a timing IR lacks.
///
/// Precedence:
/// 1. **descriptor L4** — cell-model-IR (ADR 0019): explicit
///    `--cell-descriptor <path>` > `--bundled-descriptor <name>` >
///    netlist-cell-prefix auto-select.
/// 2. **`--liberty <path>`** — an explicit runtime `.lib` parse, kept as an
///    override for libraries without a bundled/auto-selectable descriptor.
/// 3. **AIGPDK default** — `aigpdk/aigpdk.lib`, matching `pdk::resolve_library`.
///
/// `cell_types` is the netlist's cell-type set, used only for the auto-select
/// tier. Fails on a corner that the library doesn't have, or a Liberty file that
/// doesn't load. Panics with an actionable message on a bad `--cell-descriptor`
/// path/unknown bundled name (via [`crate::bundled_descriptors::resolve`]), or an
/// ambiguous auto-select.
pub fn resolve_timing_library<'a>(
    cell_types: impl Iterator<Item = &'a str>,
    cell_descriptor: Option<&Path>,
    bundled_descriptor: Option<&str>,
    corner: LibraryCorner,
    liberty: Option<&Path>,
) -> Result<TimingLibrary, String> {
    let descriptor = crate::bundled_descriptors::resolve(cell_descriptor, bundled_descriptor)
        .or_else(|| {
            crate::bundled_descriptors::auto_select(cell_types).unwrap_or_else(|e| panic!("{e}"))
        });
    if let Some(ir) = descriptor {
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
        return Ok(TimingLibrary::from_cell_model_ir(&ir, corner_index));
    }
    let library = match liberty {
        Some(path) => TimingLibrary::from_file(path)
            .map_err(|e| format!("loading --liberty {}: {e}", path.display()))?,
        None => TimingLibrary::load_aigpdk().expect("Failed to load default AIGPDK library"),
    };
    match corner {
        LibraryCorner::Named(name) => Err(format!(
            "the cell library {} has one corner, without a name, so --corner {name} can't choose \
             it. Leave the option out",
            library.name
        )),
        // The user chose the Liberty file, so it's for the right corner.
        LibraryCorner::LikeTimingFile(name) if liberty.is_none() => {
            warn_no_corner(&library.name, name);
            Ok(library)
        }
        _ => Ok(library),
    }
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
    /// are consumed directly (the IR is already ps; `time_unit` is *not*
    /// re-applied).
    pub fn from_cell_model_ir(ir: &cell_model_ir::CellModelIr, corner_index: u32) -> Self {
        // Pick the TimingValue for the selected corner; fall back to the first
        // entry if the arc was characterized at a different corner set.
        let pick = |vals: &[cell_model_ir::TimingValue]| -> Option<u64> {
            vals.iter()
                .find(|v| v.corner_index == corner_index)
                .or_else(|| vals.first())
                .map(|v| v.typ.round() as u64)
        };

        let mut lib = TimingLibrary {
            name: ir.library.name.clone(),
            time_unit: "1ps".to_string(),
            cells: IndexMap::new(),
            from_descriptor: true,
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
                let timing_type = match arc.kind {
                    cell_model_ir::DelayKind::Combinational => None,
                    // `rising_edge`, whichever edge the cell's clock uses.
                    cell_model_ir::DelayKind::ClockToOutput => Some("rising_edge".to_string()),
                };
                let pin = ct
                    .pins
                    .entry(arc.to_pin.clone())
                    .or_insert_with(|| PinTiming {
                        name: arc.to_pin.clone(),
                        direction: "output".to_string(),
                        is_clock: false,
                        timing_arcs: Vec::new(),
                    });
                pin.timing_arcs.push(TimingArc {
                    related_pin: arc.from_pin.clone(),
                    timing_type,
                    cell_rise_ps: pick(&arc.rise),
                    cell_fall_ps: pick(&arc.fall),
                    rise_constraint_ps: None,
                    fall_constraint_ps: None,
                    sense: arc.sense,
                });
            }

            for arc in &timing.constraints {
                // Liberty's names for the timing types.
                let edge = match arc.edge {
                    cell_model_ir::ClockEdge::Rising => "rising",
                    cell_model_ir::ClockEdge::Falling => "falling",
                };
                let timing_type = match arc.kind {
                    cell_model_ir::ConstraintKind::Setup => Some(format!("setup_{edge}")),
                    cell_model_ir::ConstraintKind::Hold => Some(format!("hold_{edge}")),
                    cell_model_ir::ConstraintKind::Recovery => Some(format!("recovery_{edge}")),
                    cell_model_ir::ConstraintKind::Removal => Some(format!("removal_{edge}")),
                };
                let pin = ct
                    .pins
                    .entry(arc.data_pin.clone())
                    .or_insert_with(|| PinTiming {
                        name: arc.data_pin.clone(),
                        direction: "input".to_string(),
                        is_clock: false,
                        timing_arcs: Vec::new(),
                    });
                pin.timing_arcs.push(TimingArc {
                    related_pin: arc.related_pin.clone(),
                    timing_type,
                    cell_rise_ps: None,
                    cell_fall_ps: None,
                    rise_constraint_ps: pick(&arc.rise),
                    fall_constraint_ps: pick(&arc.fall),
                    sense: ArcSense::Either,
                });
            }

            lib.cells.insert(cell.cell_type.clone(), ct);
        }

        lib
    }

    /// Parse Liberty content from a string.
    ///
    /// Errors if the parser succeeded structurally but extracted zero
    /// cells — this is the silent-failure mode that issue #2 of the
    /// timing-correctness review called out, and the WS5 deliverable in
    /// `docs/plans/archive/phase-0-ir-and-oracle.md`. The structural parser
    /// already rejects input without a `library` block, so this check
    /// only fires when the input was real-shaped Liberty that yielded no
    /// usable cells.
    ///
    /// Test fixtures that intentionally provide skeletal Liberty content
    /// can use [`Self::parse_unchecked`] to bypass the check.
    pub fn parse(content: &str) -> Result<Self, String> {
        let lib = Self::parse_unchecked(content)?;
        if lib.cells.is_empty() {
            return Err(format!(
                "Liberty input ({} bytes) parsed structurally but yielded no cells. \
                 This indicates a parser issue or unrecognised dialect. Investigate \
                 the input, or call TimingLibrary::parse_unchecked if zero-cell parses \
                 are intentional here.",
                content.len()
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
        Ok(walk::walk_library(&root))
    }

    /// Get timing for a cell by name.
    pub fn get_cell(&self, name: &str) -> Option<&CellTiming> {
        self.cells.get(name)
    }
}

/// Tree-walking extraction from the generic Liberty AST.
///
/// The low-level tokenizer and group/attribute parser now live in the
/// `liberty-parse` crate (the single Liberty front-end — ADR 0019 D6).
/// This module's job is purely to *walk* the resulting [`LibertyGroup`]
/// tree and project it onto the timing types (`TimingLibrary`,
/// `CellTiming`, `PinTiming`, `TimingArc`). No timing semantics changed in
/// the refactor: the same groups/attributes are read, the same scalar
/// extraction and ps conversion are applied.
mod walk {
    use super::{CellTiming, PinTiming, TimingArc, TimingLibrary};
    use liberty_parse::LibertyGroup;

    /// Parse a floating point value and convert to picoseconds (integer).
    ///
    /// The Liberty file uses `time_unit : "1ps"`, so values are already in
    /// ps; we only round to the nearest integer. Ported verbatim from the
    /// former `LibertyParser::parse_float_to_ps`.
    fn parse_float_to_ps(value: &str) -> u64 {
        let value = value.trim().trim_matches('"');
        if let Ok(f) = value.parse::<f64>() {
            // time_unit is 1ps, so no scale factor — just round to integer ps.
            f.round() as u64
        } else {
            0
        }
    }

    /// Extract the first scalar from a timing-table group such as
    /// `cell_rise (scalar) { values ("1.0"); }`.
    ///
    /// Mirrors the former parser: find the `values` attribute and take the
    /// first numeric token, splitting on commas/quotes so a list-valued
    /// `values ("a, b, c")` yields its first entry. 2-D lookup tables (no
    /// scalar leading value, or absent `values`) yield `None`, matching the
    /// old "skip and use default timing" behaviour.
    fn extract_scalar_ps(table: &LibertyGroup) -> Option<u64> {
        let values = table.attr("values")?;
        let first = values.first_string()?;
        // `first_string` already returns the de-quoted text of the first
        // value. A list packed in one quoted string ("a, b, c") still needs
        // splitting on the separators the old parser split on.
        let token = first
            .trim_start()
            .trim_start_matches('"')
            .split([',', '"', ')'])
            .next()
            .unwrap_or("")
            .trim();
        if token.is_empty() {
            None
        } else {
            Some(parse_float_to_ps(token))
        }
    }

    /// Walk a `timing () { ... }` group into a [`TimingArc`].
    fn walk_timing_arc(timing: &LibertyGroup) -> TimingArc {
        let mut arc = TimingArc::default();

        if let Some(rp) = timing.attr("related_pin").and_then(|a| a.first_string()) {
            arc.related_pin = rp.trim_matches('"').to_string();
        }
        if let Some(tt) = timing.attr("timing_type").and_then(|a| a.first_string()) {
            arc.timing_type = Some(tt.trim_matches('"').to_string());
        }
        let sense = timing.attr("timing_sense").and_then(|a| a.first_string());
        arc.sense = cell_model_ir::ArcSense::from_liberty(sense, arc.timing_type.as_deref());

        // Timing tables are nested groups: cell_rise / cell_fall /
        // rise_constraint / fall_constraint. Use the FIRST of each (the old
        // parser overwrote on repeats too, so first-wins vs last-wins only
        // differs for malformed duplicate tables; first is what extraction
        // would observe walking in order).
        for table in &timing.groups {
            let slot = match table.group_type.as_str() {
                "cell_rise" => &mut arc.cell_rise_ps,
                "cell_fall" => &mut arc.cell_fall_ps,
                "rise_constraint" => &mut arc.rise_constraint_ps,
                "fall_constraint" => &mut arc.fall_constraint_ps,
                _ => continue,
            };
            if slot.is_none() {
                if let Some(ps) = extract_scalar_ps(table) {
                    *slot = Some(ps);
                }
            }
        }

        arc
    }

    /// Walk a `pin (...) { ... }` or `bus (...) { ... }` group into a
    /// [`PinTiming`]. Buses are treated like pins for timing purposes
    /// (their direction + timing arcs), matching the former `parse_bus`.
    fn walk_pin(pin_group: &LibertyGroup) -> PinTiming {
        let mut pin = PinTiming {
            name: pin_group.first_name().unwrap_or("").to_string(),
            ..Default::default()
        };

        if let Some(dir) = pin_group.attr("direction").and_then(|a| a.first_string()) {
            pin.direction = dir.trim_matches('"').to_string();
        }
        if let Some(clk) = pin_group.attr("clock").and_then(|a| a.first_string()) {
            pin.is_clock = clk.trim_matches('"') == "true";
        }

        for timing in pin_group.groups_of_type("timing") {
            pin.timing_arcs.push(walk_timing_arc(timing));
        }

        pin
    }

    /// Walk a `cell (...) { ... }` group into a [`CellTiming`].
    fn walk_cell(cell_group: &LibertyGroup) -> CellTiming {
        let mut cell = CellTiming {
            name: cell_group.first_name().unwrap_or("").to_string(),
            ..Default::default()
        };

        // `pin` and `bus` groups both carry pin-level timing. Walk them in
        // source order; later definitions overwrite earlier ones by name,
        // matching the former insert-by-name behaviour.
        for child in &cell_group.groups {
            match child.group_type.as_str() {
                "pin" | "bus" => {
                    let pin = walk_pin(child);
                    cell.pins.insert(pin.name.clone(), pin);
                }
                _ => {}
            }
        }

        cell
    }

    /// Project a parsed Liberty `library` group onto a [`TimingLibrary`].
    pub(super) fn walk_library(root: &LibertyGroup) -> TimingLibrary {
        let mut lib = TimingLibrary {
            name: root.first_name().unwrap_or("").to_string(),
            ..Default::default()
        };

        if let Some(tu) = root.attr("time_unit").and_then(|a| a.first_string()) {
            lib.time_unit = tu.trim_matches('"').to_string();
        }

        for cell_group in root.groups_of_type("cell") {
            let cell = walk_cell(cell_group);
            lib.cells.insert(cell.name.clone(), cell);
        }

        lib
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl CellTiming {
        /// Get the maximum propagation delay through this cell (for combinational cells).
        /// Returns (rise_delay_ps, fall_delay_ps).
        fn max_combinational_delay(&self) -> (u64, u64) {
            let mut max_rise = 0u64;
            let mut max_fall = 0u64;

            for pin in self.pins.values() {
                if pin.direction == "output" {
                    for arc in &pin.timing_arcs {
                        if arc.timing_type.is_none()
                            || arc.timing_type.as_deref() == Some("combinational")
                        {
                            if let Some(rise) = arc.cell_rise_ps {
                                max_rise = max_rise.max(rise);
                            }
                            if let Some(fall) = arc.cell_fall_ps {
                                max_fall = max_fall.max(fall);
                            }
                        }
                    }
                }
            }

            (max_rise, max_fall)
        }

        /// Get setup time for data pin relative to clock (for sequential cells).
        /// Returns (rise_setup_ps, fall_setup_ps) for rising edge of clock.
        fn setup_time(&self, data_pin: &str) -> Option<(u64, u64)> {
            let pin = self.pins.get(data_pin)?;
            for arc in &pin.timing_arcs {
                if arc.timing_type.as_deref() == Some("setup_rising") {
                    return Some((
                        arc.rise_constraint_ps.unwrap_or(0),
                        arc.fall_constraint_ps.unwrap_or(0),
                    ));
                }
            }
            None
        }

        /// Get hold time for data pin relative to clock (for sequential cells).
        /// Returns (rise_hold_ps, fall_hold_ps) for rising edge of clock.
        fn hold_time(&self, data_pin: &str) -> Option<(u64, u64)> {
            let pin = self.pins.get(data_pin)?;
            for arc in &pin.timing_arcs {
                if arc.timing_type.as_deref() == Some("hold_rising") {
                    return Some((
                        arc.rise_constraint_ps.unwrap_or(0),
                        arc.fall_constraint_ps.unwrap_or(0),
                    ));
                }
            }
            None
        }

        /// Get clock-to-Q delay for output pin (for sequential cells).
        /// Returns (rise_delay_ps, fall_delay_ps).
        fn clock_to_q(&self, output_pin: &str) -> Option<(u64, u64)> {
            let pin = self.pins.get(output_pin)?;
            for arc in &pin.timing_arcs {
                if arc.timing_type.as_deref() == Some("rising_edge") {
                    return Some((arc.cell_rise_ps.unwrap_or(0), arc.cell_fall_ps.unwrap_or(0)));
                }
            }
            None
        }
    }

    #[test]
    fn test_parse_aigpdk() {
        let lib = TimingLibrary::load_aigpdk().expect("Failed to load AIGPDK library");

        assert_eq!(lib.name, "aigpdk");
        assert_eq!(lib.time_unit, "1ps");

        let inverter = lib.cells["INV"].max_combinational_delay();
        assert_eq!(inverter, (0, 0)); // 0.0001ps rounds to 0
        let dff = &lib.cells["DFF"];
        assert_eq!(dff.setup_time("D"), Some((0, 0)));
        assert_eq!(dff.hold_time("D"), Some((0, 0)));
        assert_eq!(dff.clock_to_q("Q"), Some((0, 0)));
        for gate in ["00_0", "01_0", "10_0", "11_0", "11_1"] {
            let gate = &lib.cells[&format!("AND2_{gate}")];
            assert_eq!(gate.max_combinational_delay(), (1, 1), "{}", gate.name);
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
          values ("50.0");
        }
        cell_fall (scalar) {
          values ("45.0");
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
          values ("80.0");
        }
        fall_constraint (scalar) {
          values ("75.0");
        }
      }
    }
    pin ("Q") {
      direction : output;
      timing () {
        related_pin : "CLK";
        timing_type : rising_edge;
        cell_rise (scalar) {
          values ("150.0");
        }
        cell_fall (scalar) {
          values ("140.0");
        }
      }
    }
  }
}
"#;

        let lib = TimingLibrary::parse(sky130_lib).expect("Failed to parse SKY130-style library");

        // Check library name
        assert_eq!(lib.name, "sky130_fd_sc_hd__tt_025C_1v80");
        assert_eq!(lib.time_unit, "1ns");

        // Check inverter cell
        let inv_cell = lib.get_cell("sky130_fd_sc_hd__inv_1");
        assert!(inv_cell.is_some(), "Missing inverter cell");
        let inv = inv_cell.unwrap();
        let (rise, fall) = inv.max_combinational_delay();
        assert_eq!(rise, 50); // 50ns
        assert_eq!(fall, 45); // 45ns

        // Check DFF cell
        let dff_cell = lib.get_cell("sky130_fd_sc_hd__dfxtp_1");
        assert!(dff_cell.is_some(), "Missing DFF cell");
        let dff = dff_cell.unwrap();

        // Check setup time
        let setup = dff.setup_time("D");
        assert!(setup.is_some(), "Missing setup time");
        let (rise_setup, fall_setup) = setup.unwrap();
        assert_eq!(rise_setup, 80);
        assert_eq!(fall_setup, 75);

        // Check clock-to-Q
        let clk_q = dff.clock_to_q("Q");
        assert!(clk_q.is_some(), "Missing clock-to-Q");
        let (rise_q, fall_q) = clk_q.unwrap();
        assert_eq!(rise_q, 150);
        assert_eq!(fall_q, 140);
    }

    /// `TimingLibrary::from_cell_model_ir` (ADR 0019 D5) must project the IR's
    /// corner-keyed L4 arcs onto the same aggregate views the runtime consumes
    /// (`max_combinational_delay` / `clock_to_q` / `setup_time` / `hold_time`),
    /// selecting the requested corner and rounding `typ` ps to integer.
    #[test]
    fn from_cell_model_ir_projects_selected_corner() {
        use cell_model_ir::{
            CellKind, CellModel, CellTiming as IrCellTiming, ClockEdge, ConstraintArc,
            ConstraintKind, DelayArc, DelayKind, Direction as IrDir, LibraryMeta, Pin, TimingValue,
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
        assert_eq!(cell.clock_to_q("Q"), Some((150, 141))); // 150.4→150, 140.6→141
        assert_eq!(cell.setup_time("D"), Some((80, 75)));
        assert_eq!(cell.hold_time("D"), Some((20, 18)));

        // Select the `ss` corner (index 0) and confirm the other derate.
        let lib_ss = TimingLibrary::from_cell_model_ir(&ir, 0);
        let cell_ss = lib_ss.get_cell("demo_dff").unwrap();
        assert_eq!(cell_ss.clock_to_q("Q"), Some((300, 280)));
        assert_eq!(cell_ss.setup_time("D"), Some((160, 150)));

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
                .clock_to_q("Q")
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
            err.contains("yielded no cells"),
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
