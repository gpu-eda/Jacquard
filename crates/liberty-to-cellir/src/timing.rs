// SPDX-License-Identifier: Apache-2.0

//! L4 — timing characterization, corner-keyed (Decision 0019 D5).
//!
//! Projects a cell's Liberty `timing()` groups onto
//! [`cell_model_ir::CellTiming`]: combinational + clock→output delay arcs
//! ([`cell_model_ir::DelayArc`]), setup/hold/recovery/removal constraint arcs
//! ([`cell_model_ir::ConstraintArc`]), and SRAM/macro timing
//! ([`cell_model_ir::SramTiming`]). Every number is a
//! [`cell_model_ir::TimingValue`] naming the corner by index — for a
//! single-corner input `.lib` there is exactly one corner and `min`/`typ`/`max`
//! are equal (no within-corner derate is available from one library).
//!
//! ## Units
//!
//! Liberty values are in the library's `time_unit` (GF180 / SKY130 use
//! `1ns`); the IR carries true **picoseconds** as `f64`, so this module scales
//! by the `time_unit` factor and keeps full `f64` precision.
//!
//! ## Scalar extraction
//!
//! Real `.lib` timing tables are 2-D `cell_rise (template) { values(...) }`
//! LUTs. The schema's `TimingValue` is a single representative scalar, so only
//! the first table entry counts. [`liberty_parse::timing`] reads it, as it does
//! for Jacquard's `--liberty` files.

use cell_model_ir::{ArcKind, CellTiming, ConstraintArc, Corner, DelayArc, TimingValue};
use liberty_parse::timing::pin_arcs;
use liberty_parse::LibertyGroup;

/// Derive a single [`Corner`] from a Liberty library name such as
/// `gf180mcu_fd_sc_mcu7t5v0__tt_025C_5v00` (or a SKY130
/// `sky130_fd_sc_hd__ss_100C_1v40`). Returns `None` if no `__<process>_...`
/// suffix is recognisable.
pub fn corner_from_library_name(lib_name: &str) -> Option<Corner> {
    // The corner suffix is the trailing `<process>_<temp>_<volt>` after the
    // last `__`.
    let suffix = lib_name.rsplit("__").next()?;
    let parts: Vec<&str> = suffix.split('_').collect();
    if parts.len() < 3 {
        return None;
    }
    let process = parts[0].to_string();
    // Only accept known process labels to avoid misreading a cell name.
    if !matches!(process.as_str(), "ss" | "tt" | "ff" | "sf" | "fs") {
        return None;
    }
    let temperature = parse_temp(parts[1])?;
    let voltage = parse_voltage(parts[2])?;
    Some(Corner {
        name: suffix.to_string(),
        process,
        voltage,
        temperature,
    })
}

/// Derive a single [`Corner`] from a Liberty `library` group's PVT metadata
/// (Decision 0019 D5, C3.1b): the `operating_conditions` group named by
/// `default_operating_conditions` (or the sole one present) gives the corner
/// name + process/voltage/temperature; `nom_process`/`nom_voltage`/
/// `nom_temperature` are per-field fallbacks. If neither source yields a
/// voltage+temperature, falls back to the GF180/SKY130-style filename heuristic
/// ([`corner_from_library_name`]).
///
/// This is the correct general source for *any* commercial Liberty: GF130's
/// `GF013bcd_sc6_1p5_a0_TT_1P50V_25C_max` carries no filename corner suffix but
/// declares `operating_conditions(TT_1P50V_25C) { process; temperature; voltage }`
/// in the library header — so the filename heuristic alone emitted zero corners
/// (and hence no L4) for it.
pub fn corner_from_library(lib: &LibertyGroup) -> Option<Corner> {
    let lib_name = lib.first_name().unwrap_or("");
    corner_from_pvt(lib, lib_name).or_else(|| corner_from_library_name(lib_name))
}

/// Build a [`Corner`] from the library's `operating_conditions` / `nom_*`
/// metadata. Returns `None` if no voltage *and* temperature can be read (the
/// caller then tries the filename heuristic).
fn corner_from_pvt(lib: &LibertyGroup, lib_name: &str) -> Option<Corner> {
    let oc = select_operating_conditions(lib);

    let nom_voltage = lib.attr("nom_voltage").and_then(|a| a.first_number());
    let nom_temperature = lib.attr("nom_temperature").and_then(|a| a.first_number());
    let nom_process = lib.attr("nom_process").and_then(|a| a.first_number());

    let oc_voltage = oc
        .and_then(|g| g.attr("voltage"))
        .and_then(|a| a.first_number());
    let oc_temperature = oc
        .and_then(|g| g.attr("temperature"))
        .and_then(|a| a.first_number());

    let voltage = oc_voltage.or(nom_voltage)?;
    let temperature = oc_temperature.or(nom_temperature)?;

    // Corner name: prefer the `operating_conditions` group name (GF130's
    // `TT_1P50V_25C`, GF180's `gf180mcu_..__tt_025C_5v00`); else the filename
    // suffix; else the library name itself.
    let oc_name = oc.and_then(|g| g.first_name()).map(str::to_string);
    let name = oc_name
        .clone()
        .or_else(|| corner_from_library_name(lib_name).map(|c| c.name))
        .unwrap_or_else(|| lib_name.to_string());

    // Process *label* (`ss`/`tt`/`ff`/...): the operating_conditions `process`
    // attribute is a numeric multiplier (`1`), not a label, so the human label
    // lives in the corner / library name. Fall back to the numeric process.
    let process = process_label_from_name(name.as_str())
        .or_else(|| process_label_from_name(lib_name))
        .or_else(|| {
            oc.and_then(|g| g.attr("process"))
                .and_then(|a| a.first_number())
                .map(format_num)
        })
        .or_else(|| nom_process.map(format_num))
        .unwrap_or_else(|| "nom".to_string());

    Some(Corner {
        name,
        process,
        voltage: voltage as f32,
        temperature: temperature as f32,
    })
}

/// The `operating_conditions` group named by `default_operating_conditions`,
/// or the sole group present, or the first in source order. `None` if the
/// library declares no operating conditions.
fn select_operating_conditions(lib: &LibertyGroup) -> Option<&LibertyGroup> {
    if let Some(def) = lib
        .attr("default_operating_conditions")
        .and_then(|a| a.first_string())
    {
        let def = def.trim().trim_matches('"');
        if let Some(g) = lib
            .groups_of_type("operating_conditions")
            .find(|g| g.first_name() == Some(def))
        {
            return Some(g);
        }
    }
    // No (or unresolved) default: take the first declared, deterministically.
    lib.groups_of_type("operating_conditions").next()
}

/// Extract a known process label (`ss`/`tt`/`ff`/`sf`/`fs`) from a corner or
/// library name by scanning its `_`/` `-delimited tokens (case-insensitive).
fn process_label_from_name(name: &str) -> Option<String> {
    name.split(['_', ' '])
        .map(|t| t.to_lowercase())
        .find(|t| matches!(t.as_str(), "ss" | "tt" | "ff" | "sf" | "fs"))
}

/// Render a Liberty numeric attribute compactly (`1.0` ⇒ `1`).
fn format_num(n: f64) -> String {
    if n.fract() == 0.0 {
        format!("{}", n as i64)
    } else {
        format!("{n}")
    }
}

/// Parse a Liberty corner temperature token: `025C` ⇒ 25.0, `n40C` ⇒ -40.0,
/// `125C` ⇒ 125.0.
fn parse_temp(tok: &str) -> Option<f32> {
    let t = tok.trim_end_matches(['C', 'c']);
    let (neg, digits) = if let Some(rest) = t.strip_prefix('n') {
        (true, rest)
    } else if let Some(rest) = t.strip_prefix('m') {
        (true, rest)
    } else {
        (false, t)
    };
    let v: f32 = digits.parse().ok()?;
    Some(if neg { -v } else { v })
}

/// Parse a Liberty corner voltage token: `5v00` ⇒ 5.0, `1v80` ⇒ 1.8,
/// `1v62` ⇒ 1.62.
fn parse_voltage(tok: &str) -> Option<f32> {
    let replaced = tok.replacen('v', ".", 1).replacen('V', ".", 1);
    replaced.parse().ok()
}

/// Build the L4 [`CellTiming`] for one cell at `corner_index`. Returns `None`
/// if the cell carries no timing arcs, and an error if it has a value that isn't a number.
pub fn build_cell_timing(
    cell: &LibertyGroup,
    corner_index: u32,
    ps_scale: f64,
) -> Result<Option<CellTiming>, String> {
    let mut delays: Vec<DelayArc> = Vec::new();
    let mut constraints: Vec<ConstraintArc> = Vec::new();

    for pin in cell.groups_of_type("pin") {
        let Some(pin_name) = pin.first_name() else {
            continue;
        };
        for arc in pin_arcs(pin, ps_scale)? {
            let value = |ps: Option<f64>| -> Vec<TimingValue> {
                let value = |v| TimingValue {
                    corner_index,
                    min: v,
                    typ: v,
                    max: v,
                };
                ps.map(value).into_iter().collect()
            };
            let (rise, fall) = (value(arc.rise_ps), value(arc.fall_ps));
            match arc.kind {
                ArcKind::Constraint(kind, edge) => constraints.push(ConstraintArc {
                    data_pin: pin_name.to_string(),
                    related_pin: arc.related_pin.to_string(),
                    kind,
                    edge,
                    rise,
                    fall,
                }),
                ArcKind::Delay(kind) => delays.push(DelayArc {
                    from_pin: arc.related_pin.to_string(),
                    to_pin: pin_name.to_string(),
                    kind,
                    rise,
                    fall,
                    sense: arc.sense,
                }),
            }
        }
    }

    if delays.is_empty() && constraints.is_empty() {
        return Ok(None);
    }
    Ok(Some(CellTiming {
        delays,
        constraints,
        sram: None,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cell_model_ir::{ArcSense, ClockEdge, ConstraintKind, DelayKind};

    #[test]
    fn corner_parse_gf180() {
        let c = corner_from_library_name("gf180mcu_fd_sc_mcu7t5v0__tt_025C_5v00").unwrap();
        assert_eq!(c.name, "tt_025C_5v00");
        assert_eq!(c.process, "tt");
        assert_eq!(c.temperature, 25.0);
        assert_eq!(c.voltage, 5.0);
    }

    #[test]
    fn corner_parse_negative_temp_and_sub_volt() {
        let c = corner_from_library_name("gf180mcu_fd_sc_mcu9t5v0__ss_n40C_1v62").unwrap();
        assert_eq!(c.process, "ss");
        assert_eq!(c.temperature, -40.0);
        assert!((c.voltage - 1.62).abs() < 1e-5);
    }

    #[test]
    fn corner_parse_sky130() {
        let c = corner_from_library_name("sky130_fd_sc_hd__ss_100C_1v40").unwrap();
        assert_eq!(c.process, "ss");
        assert_eq!(c.temperature, 100.0);
        assert!((c.voltage - 1.40).abs() < 1e-5);
    }

    #[test]
    fn non_corner_name_is_none() {
        assert!(corner_from_library_name("some_random_lib").is_none());
    }

    /// GF130-shaped header: the corner is in `operating_conditions` + `nom_*`,
    /// NOT the (non-suffixed) library name. The filename heuristic returns
    /// `None` here, so this is the path that fixes `corners=0` for GF130.
    #[test]
    fn corner_from_gf130_operating_conditions() {
        let src = r#"
        library(GF013bcd_sc6_1p5_a0_TT_1P50V_25C_max) {
          time_unit : 1ns ;
          nom_process : 1 ;
          nom_temperature : 25 ;
          nom_voltage : 1.5 ;
          operating_conditions(TT_1P50V_25C) {
            process : 1 ;
            temperature : 25 ;
            voltage : 1.5 ;
          }
          default_operating_conditions : TT_1P50V_25C ;
          cell(x) { }
        }
        "#;
        let lib = liberty_parse::parse(src).unwrap();
        // The library name carries no recognisable corner suffix.
        assert!(corner_from_library_name(lib.first_name().unwrap()).is_none());
        let c = corner_from_library(&lib).expect("PVT-derived corner");
        assert_eq!(c.name, "TT_1P50V_25C");
        assert_eq!(c.process, "tt");
        assert_eq!(c.temperature, 25.0);
        assert!((c.voltage - 1.5).abs() < 1e-6);
    }

    /// GF180-shaped header: `operating_conditions` is present too (in the
    /// top-level lib), so the corner is now Liberty-derived, not filename-derived.
    #[test]
    fn corner_from_gf180_operating_conditions() {
        let src = r#"
        library(gf180mcu_fd_sc_mcu7t5v0__tt_025C_5v00) {
          nom_process : 1 ;
          nom_temperature : 25 ;
          nom_voltage : 5 ;
          operating_conditions(gf180mcu_fd_sc_mcu7t5v0__tt_025C_5v00) {
            process : 1 ;
            temperature : 25 ;
            voltage : 5 ;
          }
          cell(x) { }
        }
        "#;
        let lib = liberty_parse::parse(src).unwrap();
        let c = corner_from_library(&lib).expect("corner");
        assert_eq!(c.name, "gf180mcu_fd_sc_mcu7t5v0__tt_025C_5v00");
        assert_eq!(c.process, "tt");
        assert_eq!(c.temperature, 25.0);
        assert!((c.voltage - 5.0).abs() < 1e-6);
    }

    /// nom_* present but no operating_conditions group: still derive a corner.
    #[test]
    fn corner_from_nom_only() {
        let src = r#"
        library(mylib_ss) {
          nom_process : 1 ;
          nom_temperature : 125 ;
          nom_voltage : 1.08 ;
          cell(x) { }
        }
        "#;
        let lib = liberty_parse::parse(src).unwrap();
        let c = corner_from_library(&lib).expect("nom-derived corner");
        // No operating_conditions name → falls back to the library name.
        assert_eq!(c.name, "mylib_ss");
        assert_eq!(c.process, "ss");
        assert_eq!(c.temperature, 125.0);
        assert!((c.voltage - 1.08).abs() < 1e-6);
    }

    /// No PVT metadata at all, but a GF180-style filename corner suffix in the
    /// library name → the filename heuristic still applies (no regression).
    #[test]
    fn corner_falls_back_to_library_name() {
        let src = r#"
        library(gf180mcu_fd_sc_mcu9t5v0__ss_n40C_1v62) {
          cell(x) { }
        }
        "#;
        let lib = liberty_parse::parse(src).unwrap();
        let c = corner_from_library(&lib).expect("filename corner");
        assert_eq!(c.process, "ss");
        assert_eq!(c.temperature, -40.0);
        assert!((c.voltage - 1.62).abs() < 1e-5);
    }

    /// A logic-only library with no PVT and no corner-suffixed name → no corner.
    #[test]
    fn corner_from_library_none_when_no_pvt() {
        let src = r#"
        library(some_random_lib) {
          cell(x) { }
        }
        "#;
        let lib = liberty_parse::parse(src).unwrap();
        assert!(corner_from_library(&lib).is_none());
    }

    fn parse_cell(src: &str) -> LibertyGroup {
        let lib = liberty_parse::parse(src).expect("parse");
        let cell = lib.groups_of_type("cell").next().unwrap().clone();
        cell
    }

    #[test]
    fn combinational_delay_arc_extracted() {
        let src = r#"
        library(demo) {
          cell(demo__inv) {
            pin(A) { direction : input ; }
            pin(Y) {
              direction : output ;
              timing() {
                related_pin : "A" ; timing_sense : negative_unate ;
                cell_rise(scalar) { values("0.05"); }
                cell_fall(scalar) { values("0.04"); }
              }
            }
          }
        }
        "#;
        let cell = parse_cell(src);
        let t = build_cell_timing(&cell, 0, 1000.0).unwrap().unwrap();
        assert_eq!(t.delays.len(), 1);
        let arc = &t.delays[0];
        assert_eq!(arc.from_pin, "A");
        assert_eq!(arc.to_pin, "Y");
        assert_eq!(arc.kind, DelayKind::Combinational);
        assert_eq!(arc.sense, ArcSense::Negative);
        // 0.05 ns -> 50 ps.
        assert!((arc.rise[0].typ - 50.0).abs() < 1e-9);
        assert_eq!(arc.rise[0].corner_index, 0);
        assert_eq!(arc.rise[0].min, arc.rise[0].max);
    }

    #[test]
    fn dff_setup_hold_clk_to_q_extracted() {
        let src = r#"
        library(demo) {
          cell(demo__dff) {
            pin(CLK) { direction : input ; clock : true ; }
            pin(D) {
              direction : input ;
              timing() {
                related_pin : "CLK" ; timing_type : setup_rising ;
                rise_constraint(scalar) { values("0.08"); }
                fall_constraint(scalar) { values("0.075"); }
              }
              timing() {
                related_pin : "CLK" ; timing_type : hold_rising ;
                rise_constraint(scalar) { values("0.02"); }
                fall_constraint(scalar) { values("0.02"); }
              }
            }
            pin(Q) {
              direction : output ;
              timing() {
                related_pin : "CLK" ; timing_type : rising_edge ;
                cell_rise(scalar) { values("0.15"); }
                cell_fall(scalar) { values("0.14"); }
              }
            }
          }
        }
        "#;
        let cell = parse_cell(src);
        let t = build_cell_timing(&cell, 0, 1000.0).unwrap().unwrap();
        // setup + hold constraints on D.
        assert_eq!(t.constraints.len(), 2);
        let setup = t
            .constraints
            .iter()
            .find(|c| c.kind == ConstraintKind::Setup)
            .unwrap();
        assert_eq!(setup.data_pin, "D");
        assert_eq!(setup.related_pin, "CLK");
        assert_eq!(setup.edge, ClockEdge::Rising);
        assert!((setup.rise[0].typ - 80.0).abs() < 1e-9);
        let hold = t
            .constraints
            .iter()
            .find(|c| c.kind == ConstraintKind::Hold)
            .unwrap();
        assert!((hold.rise[0].typ - 20.0).abs() < 1e-9);
        // clock→Q delay.
        assert_eq!(t.delays.len(), 1);
        assert_eq!(t.delays[0].kind, DelayKind::ClockToOutput);
        assert!((t.delays[0].rise[0].typ - 150.0).abs() < 1e-9);
    }

    #[test]
    fn width_and_period_checks_are_skipped() {
        let src = r#"
        library(demo) {
          cell(demo__dff) {
            pin(CLK) {
              direction : input ; clock : true ;
              timing() {
                related_pin : "CLK" ; timing_type : min_pulse_width ;
                rise_constraint(scalar) { values("0.5"); }
                fall_constraint(scalar) { values("0.5"); }
              }
            }
          }
        }
        "#;
        let cell = parse_cell(src);
        // No setup/hold/delay → no timing.
        assert_eq!(build_cell_timing(&cell, 0, 1000.0), Ok(None));
    }
}
