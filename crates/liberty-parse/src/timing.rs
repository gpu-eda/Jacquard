// SPDX-License-Identifier: Apache-2.0

//! The delays and checks of a pin.
//!
//! Jacquard reads a `--liberty` file with this, and `liberty-to-cellir` makes descriptors with it,
//! so that a library gives the same timing either way.

use cell_model_ir::{ArcKind, ArcSense};

use crate::{Attribute, LibertyGroup};

/// What a `timing ()` group gives: a delay to its pin, or a check of it.
#[derive(Debug, Clone, PartialEq)]
pub struct LibertyArc<'a> {
    /// The input pin, or the clock of a check. Liberty allows several, with spaces between them.
    pub related_pin: &'a str,
    pub kind: ArcKind,
    /// Which output edge an input edge causes. A check has none.
    pub sense: ArcSense,
    /// The first value for the pin's rising edge, in picoseconds. The other edge can have one alone.
    pub rise_ps: Option<f64>,
    /// The same for the falling edge.
    pub fall_ps: Option<f64>,
}

/// The arcs of a `pin` group. Groups without values, and of other types such as
/// `min_pulse_width`, are left out. Fails on a value that isn't a number.
pub fn pin_arcs(pin: &LibertyGroup, ps_per_unit: f64) -> Result<Vec<LibertyArc<'_>>, String> {
    let mut arcs = Vec::new();
    for timing in pin.groups_of_type("timing") {
        let text = |name| {
            let value = timing.attr(name).and_then(Attribute::first_string);
            value.map(|v| v.trim_matches('"'))
        };
        let timing_type = text("timing_type");
        let kind = ArcKind::from_liberty(timing_type);
        let (Some(related_pin), Some(kind)) = (text("related_pin"), kind) else {
            continue;
        };
        let (rise, fall, sense) = match kind {
            ArcKind::Delay(_) => {
                let sense = ArcSense::from_liberty(text("timing_sense"), timing_type);
                ("cell_rise", "cell_fall", sense)
            }
            ArcKind::Constraint(..) => ("rise_constraint", "fall_constraint", ArcSense::Either),
        };
        let ps = |table| match timing.group_of_type(table) {
            Some(table) => match table.first_table_value() {
                Ok(value) => Ok(value.map(|v| v * ps_per_unit)),
                Err(e) => Err(format!("pin {}: {e}", pin.first_name().unwrap_or(""))),
            },
            None => Ok(None),
        };
        let (rise_ps, fall_ps) = (ps(rise)?, ps(fall)?);
        if rise_ps.is_some() || fall_ps.is_some() {
            arcs.push(LibertyArc {
                related_pin,
                kind,
                sense,
                rise_ps,
                fall_ps,
            });
        }
    }
    Ok(arcs)
}
