// SPDX-FileCopyrightText: Copyright (c) 2026 ChipFlow
// SPDX-License-Identifier: Apache-2.0

//! Which scheduler edges cosim can skip, and the logic it evaluates in their
//! place (Decision 0028).
//!
//! An edge that changes no flop still moves the output pins: an evaluation
//! computes outputs from the flop values before its edge, so the edge after is
//! what shows the peripheral models the new ones. The plan therefore holds the
//! *cone* of the pins that the GPU peripherals read, which
//! `csrc/peripherals/output_cone.h` evaluates in the peripheral dispatch of the
//! edge before.

use std::collections::BTreeSet;

use netlistdb::{GeneralHierName, NetlistDB};

use super::{BitOp, GpioMapping};
use crate::aig::{DriverType, AIG, DFF};
use crate::flatten::FlattenedScriptV1;
use crate::testbench::TestbenchConfig;

/// Most values (constant 0, leaves and AND gates) a cone can have. Mirrors
/// `JQ_CONE_MAX_VALUES` in `csrc/peripherals/output_cone.h`.
const MAX_CONE_VALUES: usize = 1024;

/// How a run treats edges that change no flop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeSkipping {
    /// Skip them when the design and the run allow it.
    Auto,
    /// Evaluate every edge in full.
    Off,
    /// Skip them without evaluating the output pins. Wrong: the control that
    /// shows the equivalence tests can fail.
    #[cfg(test)]
    WithoutPins,
}

/// The skippable edges of a schedule, and the cone evaluated in their place.
#[derive(Debug, Clone)]
pub(super) struct EdgeSkipPlan {
    /// For each scheduler edge of the period, whether it changes no flop.
    idle: Vec<bool>,
    /// The cone buffer, as `output_cone.h` lays it out.
    pub(super) cone: Vec<u32>,
}

/// The [`EdgeSkipPlan::cone`] of a run that skips nothing.
#[cfg(any(feature = "metal", feature = "cuda", feature = "hip"))]
pub(super) const EMPTY_CONE: [u32; 4] = [0; 4];

/// The pins that GPU peripherals read and drive, as state bit positions.
pub(super) struct PeripheralPins {
    read: BTreeSet<u32>,
    driven: BTreeSet<u32>,
}

impl PeripheralPins {
    /// `observed` are the output positions that observe-only models read.
    pub(super) fn new(
        config: &TestbenchConfig,
        gpio_map: &GpioMapping,
        observed: impl Iterator<Item = u32>,
    ) -> Result<Self, String> {
        let mut read: BTreeSet<u32> = observed.collect();
        let mut driven = BTreeSet::new();
        for mem in config.effective_qspi_memory() {
            for gpio in [mem.clk_gpio, mem.csn_gpio] {
                let pos = gpio_map.output_bits.get(&gpio);
                read.insert(*pos.ok_or(format!("memory pin GPIO {gpio} is not an output"))?);
            }
            for gpio in mem.d0_gpio..mem.d0_gpio + 4 {
                read.extend(gpio_map.output_bits.get(&gpio));
                driven.extend(gpio_map.input_bits.get(&gpio));
            }
        }
        Ok(Self { read, driven })
    }
}

/// The edges of a batch that a backend evaluates, each with the number of edges
/// it skips after it.
pub(super) fn evaluated_edges(
    plan: Option<&EdgeSkipPlan>,
    schedule_offset: usize,
    batch: usize,
) -> impl Iterator<Item = (usize, usize)> + '_ {
    let skips = move |e: usize| plan.is_some_and(|p| p.skips(schedule_offset, e, batch));
    (0..batch).filter(move |&e| !skips(e)).map(move |e| {
        let skipped = (e + 1..batch).take_while(|&next| skips(next)).count();
        (e, skipped)
    })
}

impl EdgeSkipPlan {
    /// Whether to skip edge `edge` of a batch. The CPU drives inputs before the
    /// first edge and reads the state after the last, so neither is skipped. Nor
    /// is the one before the last, whose output slot the last one copies to its
    /// input slot: with it, the state between batches is the same as when every
    /// edge is evaluated, down to the outputs that nothing reads.
    fn skips(&self, schedule_offset: usize, edge: usize, batch: usize) -> bool {
        edge > 0 && edge + 2 < batch && self.idle[(schedule_offset + edge) % self.idle.len()]
    }

    /// Work out the plan for a design and schedule, or why every edge has to be
    /// evaluated. `slot_words` is the size of one state slot.
    pub(super) fn new(
        aig: &AIG,
        netlistdb: &NetlistDB,
        script: &FlattenedScriptV1,
        gpio_map: &GpioMapping,
        per_edge_ops: &[Vec<BitOp>],
        pins: &PeripheralPins,
        slot_words: usize,
    ) -> Result<Self, String> {
        let design = Design { aig, script };
        let cell = |id: usize| netlistdb.cellnames[id].dbg_fmt_hier();
        design.check_untriggered(cell)?;

        // An asynchronous set or reset acts between clock edges. On a divider
        // that makes a clock edge, so nothing but the CPU may drive it.
        for divider in aig.derived_clocks.values().flatten() {
            let id = divider.cellid;
            let mut cone = design.async_control_cone(&aig.dffs[&id], &mut design.unvisited());
            if !cone.all(|pin| design.is_cpu_input(pin, pins)) {
                return Err(format!(
                    "the design can reset the clock divider {} between clock edges",
                    cell(id)
                ));
            }
        }
        // On any flop, a memory's data could assert one on a skipped edge only,
        // and an unknown one makes the flop unknown on the next edge of any kind.
        let known: BTreeSet<u32> = (per_edge_ops.iter().flatten())
            .map(|op| op.position)
            .collect();
        let mut visited = design.unvisited();
        for (&id, dff) in &aig.dffs {
            for pin in design.async_control_cone(dff, &mut visited) {
                let pos = design.input_pos(pin);
                if pos.is_some_and(|p| pins.driven.contains(&p)) {
                    return Err(format!("a memory can set or reset {} directly", cell(id)));
                }
                if script.xprop_enabled && !pos.is_some_and(|p| known.contains(&p)) {
                    return Err(format!(
                        "under --xprop, the asynchronous set or reset of {} can be unknown",
                        cell(id)
                    ));
                }
            }
        }

        let mut roots = Vec::new();
        for i in 0..aig.num_endpoint_groups() {
            aig.get_endpoint_group(i)
                .for_each_input(|pin| roots.push(pin));
        }
        let mut live_flags = BTreeSet::new();
        for pin in design.cone(roots, None, &mut design.unvisited()) {
            let Some(&pos) = script.input_map.get(&pin) else {
                continue;
            };
            match aig.drivers[pin] {
                DriverType::InputClockFlag(..) => {
                    live_flags.insert(pos);
                }
                DriverType::InputPort(_) => {
                    let mut domains = gpio_map.clock_domains.iter();
                    if let Some(d) = domains.find(|d| d.clock_input_pos == Some(pos)) {
                        return Err(format!("clock {} feeds logic", d.name));
                    }
                }
                _ => {}
            }
        }
        let idle: Vec<bool> = per_edge_ops
            .iter()
            .map(|ops| {
                !ops.iter()
                    .any(|op| op.value != 0 && live_flags.contains(&op.position))
            })
            .collect();
        if !idle.contains(&true) {
            return Err("every edge triggers a flop or memory".to_string());
        }

        let cone = design.output_cone(pins, slot_words)?;
        Ok(Self { idle, cone })
    }

    /// Edges skipped and scheduled per period, and gates evaluated instead.
    pub(super) fn describe(&self) -> String {
        format!(
            "skipping {} of every {} edges, which change no flop ({} AND gates drive the \
             peripheral pins)",
            self.idle.iter().filter(|&&i| i).count(),
            self.idle.len(),
            self.cone[1]
        )
    }

    /// Drop the cone, so that skipped edges don't move the output pins.
    #[cfg(test)]
    pub(super) fn without_pins(self) -> Self {
        let cone = vec![0; 4];
        Self { cone, ..self }
    }

    /// Evaluate the cone on the CPU backend's state, both slots.
    pub(super) fn eval_cone(&self, states: &mut [u32]) {
        extern "C" {
            fn jq_output_cone_eval_host(states: *mut u32, cone: *const u32);
        }
        // SAFETY: `output_cone` built the buffer from positions inside `states`
        // and kept it within `MAX_CONE_VALUES`.
        unsafe { jq_output_cone_eval_host(states.as_mut_ptr(), self.cone.as_ptr()) }
    }
}

struct Design<'a> {
    aig: &'a AIG,
    script: &'a FlattenedScriptV1,
}

impl Design<'_> {
    /// A `visited` set for [`Self::cone`] with no pin in it.
    fn unvisited(&self) -> Vec<bool> {
        vec![false; self.aig.num_aigpins + 1]
    }

    /// The pins that `roots` depend on within one evaluation, `roots` included.
    /// Stops at `stop`, and at pins already in `visited`.
    fn cone(&self, roots: Vec<usize>, stop: Option<usize>, visited: &mut [bool]) -> Vec<usize> {
        let mut stack = roots;
        let mut cone = Vec::new();
        while let Some(pin) = stack.pop() {
            if pin == 0 || Some(pin) == stop || std::mem::replace(&mut visited[pin], true) {
                continue;
            }
            cone.push(pin);
            if let DriverType::AndGate(a, b) = self.aig.drivers[pin] {
                stack.extend([a >> 1, b >> 1]);
            }
        }
        cone
    }

    /// The non-gate pins that a flop's asynchronous set and reset depend on.
    fn async_control_cone(
        &self,
        dff: &DFF,
        visited: &mut [bool],
    ) -> impl Iterator<Item = usize> + '_ {
        let clock = Some(dff.clock_en_iv >> 1);
        self.cone(vec![dff.en_iv >> 1], clock, visited)
            .into_iter()
            .filter(|&pin| !matches!(self.aig.drivers[pin], DriverType::AndGate(..)))
    }

    /// The state position of a design input, `None` for any other pin.
    fn input_pos(&self, pin: usize) -> Option<u32> {
        match self.aig.drivers[pin] {
            DriverType::InputPort(_) => self.script.input_map.get(&pin).copied(),
            _ => None,
        }
    }

    /// Whether a pin is a design input that only changes between batches.
    fn is_cpu_input(&self, pin: usize, pins: &PeripheralPins) -> bool {
        self.input_pos(pin)
            .is_some_and(|p| !pins.driven.contains(&p))
    }

    /// Check that nothing is triggered on an edge with no clock flag set, apart
    /// from flops held in an asynchronous set or reset. Those hold their value,
    /// and logic reading them already sees it.
    fn check_untriggered(&self, cell: impl Fn(usize) -> String) -> Result<(), String> {
        let aig = self.aig;
        // The clock of a divided clock's flops comes from its divider's enable,
        // where an asynchronous reset counts as inactive: `EdgeSkipPlan::new`
        // checks that one can only act between batches.
        let dividers: std::collections::BTreeMap<usize, (usize, usize)> = aig
            .derived_clocks
            .values()
            .flatten()
            .map(|d| &aig.dffs[&d.cellid])
            .filter(|dff| dff.en_iv >> 1 != dff.clock_en_iv >> 1)
            .map(|dff| (dff.en_iv >> 1, (dff.en_iv, dff.clock_en_iv)))
            .collect();

        // Each pin's value with every clock flag at 0, if that settles it.
        let mut known: Vec<Option<bool>> = vec![None; aig.num_aigpins + 1];
        known[0] = Some(false);
        let get = |known: &[Option<bool>], iv: usize| known[iv >> 1].map(|v| v ^ (iv & 1 == 1));
        for pin in 1..=aig.num_aigpins {
            known[pin] = if let Some(&(en_iv, clock_en_iv)) = dividers.get(&pin) {
                assert!(clock_en_iv >> 1 < pin, "AIG pins are in topological order");
                get(&known, clock_en_iv).map(|v| v ^ (en_iv & 1 == 1))
            } else {
                match aig.drivers[pin] {
                    DriverType::AndGate(a, b) => match (get(&known, a), get(&known, b)) {
                        (Some(false), _) | (_, Some(false)) => Some(false),
                        (Some(true), Some(true)) => Some(true),
                        _ => None,
                    },
                    DriverType::InputClockFlag(..) | DriverType::Tie0 => Some(false),
                    DriverType::InputPort(_) | DriverType::DFF(_) | DriverType::SRAM(_) => None,
                }
            };
        }
        let idle = |iv: usize| get(&known, iv) == Some(false);
        let busy = |what: &str, id: usize| {
            Err(format!("{what} {} can act without a clock edge", cell(id)))
        };
        for (&id, dff) in &aig.dffs {
            if !idle(dff.clock_en_iv) {
                return busy("latch or flop", id);
            }
        }
        for (&id, ram) in &aig.srams {
            if !idle(ram.port_r_en_iv) || !ram.port_w_wr_en_iv.iter().all(|&iv| idle(iv)) {
                return busy("memory", id);
            }
        }
        for (&id, control) in &aig.simcontrols {
            if !idle(control.condition_iv) {
                return busy("assertion", id);
            }
        }
        for (&id, display) in &aig.displays {
            if !idle(display.enable_iv) {
                return busy("display", id);
            }
        }
        Ok(())
    }

    /// The cone of the output pins that peripherals read, as `output_cone.h`
    /// lays it out.
    fn output_cone(&self, pins: &PeripheralPins, slot_words: usize) -> Result<Vec<u32>, String> {
        let is_state = |pos: u32| self.script.input_map.values().any(|&p| p == pos);
        let mut outs = Vec::new();
        for &pos in &pins.read {
            let mut drivers = (self.aig.primary_outputs.iter())
                .filter(|iv| self.script.output_map.get(*iv) == Some(&pos));
            match (drivers.next(), drivers.next()) {
                (Some(&iv), None) if !is_state(pos) => outs.push((iv, pos)),
                _ => return Err("a peripheral reads an output that shares its state bit".into()),
            }
        }

        let roots = outs.iter().map(|(iv, _)| iv >> 1).collect();
        let mut cone = self.cone(roots, None, &mut self.unvisited());
        // AIG pins are in topological order.
        cone.sort_unstable();
        extern "C" {
            fn jq_output_cone_max_values() -> u32;
        }
        // SAFETY: returns a constant.
        let evaluator_max = unsafe { jq_output_cone_max_values() };
        assert_eq!(evaluator_max as usize, MAX_CONE_VALUES);
        if cone.len() + 1 > MAX_CONE_VALUES {
            return Err(format!(
                "the peripheral pins depend on {} gates and flops (at most {})",
                cone.len(),
                MAX_CONE_VALUES - 1
            ));
        }

        let out_slot = 32 * u32::try_from(slot_words).expect("state slot exceeds u32 bits");
        let (mut leaves, mut ands) = (Vec::new(), Vec::new());
        for &pin in &cone {
            let pos = self.script.input_map.get(&pin).copied();
            match (&self.aig.drivers[pin], pos) {
                (&DriverType::AndGate(a, b), _) => ands.push((pin, a, b)),
                // Written by the evaluated edge, so read from the output slot.
                (DriverType::DFF(_) | DriverType::SRAM(_), Some(pos)) => {
                    leaves.push((pin, pos + out_slot))
                }
                // Driven into the input slot, the same on every edge of a batch.
                (DriverType::InputPort(_), Some(pos)) if !pins.driven.contains(&pos) => {
                    leaves.push((pin, pos))
                }
                (DriverType::InputPort(_), Some(_)) => {
                    return Err("a peripheral pin depends on another within one edge".into())
                }
                (driver, _) => {
                    return Err(format!("a peripheral pin depends on {driver:?}"));
                }
            }
        }

        for (_, pos) in &mut outs {
            *pos += out_slot;
        }
        let xmask_words = self.script.xprop_state_offset;
        for &(_, pos) in leaves.iter().chain(&outs) {
            let in_slot = pos % out_slot + 32 * xmask_words < out_slot;
            assert!(in_slot && pos < 2 * out_slot, "cone leaves its state slot");
        }

        let mut words = vec![
            leaves.len() as u32,
            ands.len() as u32,
            outs.len() as u32,
            xmask_words,
        ];
        words.extend(leaves.iter().map(|&(_, pos)| pos));
        // Numbered as it goes, so an input that comes after its gate panics.
        let mut index = std::collections::BTreeMap::from([(0, 0)]);
        index.extend(leaves.iter().map(|l| l.0).zip(1u32..));
        let value = |index: &std::collections::BTreeMap<usize, u32>, iv: usize| {
            index[&(iv >> 1)] << 1 | (iv & 1) as u32
        };
        for &(pin, a, b) in &ands {
            words.extend([value(&index, a), value(&index, b)]);
            index.insert(pin, index.len() as u32);
        }
        words.extend(outs.iter().flat_map(|&(iv, pos)| [value(&index, iv), pos]));
        Ok(words)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{build_gpio_mapping, run_cosim_cpu, CosimOpts};
    use super::*;
    use crate::sim::setup::{load_design, DesignArgs, LoadedDesign};
    use std::path::{Path, PathBuf};

    fn load(netlist: PathBuf, derived_clock_nets: Vec<String>, xprop: bool) -> LoadedDesign {
        load_design(&DesignArgs {
            netlist_verilog: netlist,
            top_module: None,
            level_split: Vec::new(),
            num_blocks: 1,
            json_path: None,
            sdf: None,
            sdf_corner: "typ".into(),
            sdf_debug: false,
            clock_period_ps: None,
            xprop,
            xprop_undriven_inputs: xprop,
            liberty: None,
            timing_ir: None,
            timing_corner: None,
            cell_library: Vec::new(),
            trace_signals: None,
            cell_descriptor: None,
            bundled_descriptor: None,
            extra_observable_signals: Vec::new(),
            corner: None,
            timed: false,
            derived_clock_nets,
        })
    }

    /// The plan for a design with inputs `clk`, `rst_n`, `d` and outputs `q`,
    /// `sck`, whose memory is clocked by `sck`, selected by `q` and drives `d`.
    /// Edges alternate between falling and rising `clk`.
    fn plan(body: &str, derived: &[&str], xprop: bool) -> Result<EdgeSkipPlan, String> {
        let dir = tempfile::tempdir().unwrap();
        let netlist = dir.path().join("top.gv");
        let source = format!(
            "module top(clk, rst_n, d, q, sck);
               input clk; input rst_n; input d; output q; output sck;
               wire clk; wire rst_n; wire d; wire q; wire sck;
               wire a; wire b; wire c;
               {body}
             endmodule"
        );
        std::fs::write(&netlist, source).unwrap();
        let derived = derived.iter().map(|s| s.to_string()).collect();
        let design = load(netlist, derived, xprop);
        let config: TestbenchConfig = serde_json::from_str(
            r#"{"clock_gpio": 0, "reset_gpio": 1, "reset_active_high": false, "reset_cycles": 2, "num_cycles": 8,
                "flash": {"clk_gpio": 3, "csn_gpio": 2, "d0_gpio": 4},
                "port_mapping": {"inputs": {"0": "clk", "1": "rst_n", "4": "d"},
                                 "outputs": {"2": "q", "3": "sck"}}}"#,
        )
        .unwrap();
        let (aig, script) = (&design.aig, &design.script);
        let netlistdb = &design.netlistdb;
        let gpio_map = build_gpio_mapping(aig, netlistdb, script, config.port_mapping.as_ref());
        let op = |position: u32, value: bool| BitOp {
            position,
            value: value as u32,
        };
        let per_edge_ops: Vec<Vec<BitOp>> = [false, true]
            .into_iter()
            .map(|rising| {
                let mut ops = vec![op(gpio_map.input_bits[&1], true)];
                for d in &gpio_map.clock_domains {
                    ops.extend(d.clock_input_pos.map(|p| op(p, rising)));
                    ops.extend(d.posedge_flag_bits.iter().map(|&p| op(p, rising)));
                    ops.extend(d.negedge_flag_bits.iter().map(|&p| op(p, !rising)));
                }
                ops
            })
            .collect();
        let pins = PeripheralPins::new(&config, &gpio_map, std::iter::empty()).unwrap();
        let slot = script.effective_state_size() as usize;
        EdgeSkipPlan::new(
            aig,
            netlistdb,
            script,
            &gpio_map,
            &per_edge_ops,
            &pins,
            slot,
        )
    }

    const FLOPS: &str = "DFFSR f0 (.CLK(clk), .D(d), .R(rst_n), .S(1'h1), .Q(a));
         DFFSR f1 (.CLK(clk), .D(a), .R(rst_n), .S(1'h1), .Q(q));";

    #[test]
    fn skips_the_edge_no_flop_uses() {
        let body = format!("{FLOPS} AND2_00_0 g (.A(a), .B(q), .Y(sck));");
        for xprop in [false, true] {
            let plan = plan(&body, &[], xprop).unwrap();
            assert_eq!(plan.idle, [true, false]);
            // First, second-to-last and last edges are evaluated.
            let edges = |batch| Vec::from_iter(evaluated_edges(Some(&plan), 0, batch));
            assert_eq!(edges(8), [(0, 0), (1, 1), (3, 1), (5, 0), (6, 0), (7, 0)]);
            assert_eq!(edges(1), [(0, 0)]);
            assert_eq!(evaluated_edges(None, 0, 8).count(), 8);
        }
    }

    #[test]
    fn refuses_designs_that_break_a_rule() {
        let refused = |body: &str, derived: &[&str], xprop: bool, want: &str| {
            let reason = plan(body, derived, xprop).expect_err(want);
            assert!(reason.contains(want), "want `{want}`, got `{reason}`");
        };
        let sck = "AND2_00_0 g (.A(a), .B(q), .Y(sck));";
        refused(
            &format!("{FLOPS} AND2_00_0 g (.A(clk), .B(q), .Y(sck));"),
            &[],
            false,
            "clk feeds logic",
        );
        refused(
            &format!(
                "{FLOPS} {sck} INV i (.A(clk), .Y(b));
                 DFF f2 (.CLK(b), .D(a), .Q(c));"
            ),
            &[],
            false,
            "every edge triggers",
        );
        refused(
            &format!("{FLOPS} AND2_00_0 g (.A(d), .B(q), .Y(sck));"),
            &[],
            false,
            "depends on another within one edge",
        );
        // `b` divides `clk`, and the flop `a` resets the divider.
        let divided = |reset: &str| {
            format!(
                "{sck} DFFSR f0 (.CLK(clk), .D(d), .R(rst_n), .S(1'h1), .Q(a));
                 INV i (.A(b), .Y(c));
                 DFFSR divider (.CLK(clk), .D(c), .R({reset}), .S(1'h1), .Q(b));
                 DFFSR f1 (.CLK(b), .D(a), .R(rst_n), .S(1'h1), .Q(q));"
            )
        };
        refused(&divided("a"), &["b"], false, "clock divider");
        assert_eq!(
            plan(&divided("rst_n"), &["b"], false).unwrap().idle,
            [true, false]
        );
        // An unknown asynchronous reset only matters with X-propagation.
        let reset_by_flop = format!(
            "{sck} DFFSR f0 (.CLK(clk), .D(d), .R(rst_n), .S(1'h1), .Q(a));
             DFFSR f1 (.CLK(clk), .D(d), .R(a), .S(1'h1), .Q(q));"
        );
        refused(&reset_by_flop, &[], true, "can be unknown");
        assert!(plan(&reset_by_flop, &[], false).is_ok());
        let reset_by_memory = reset_by_flop.replace(".R(a)", ".R(d)");
        refused(&reset_by_memory, &[], false, "a memory can set or reset");
    }

    /// A latch is open whenever its enable is high, on any edge.
    #[test]
    fn refuses_a_latch() {
        let lib = "gf180mcu_fd_sc_mcu7t5v0";
        let body = format!(
            "{lib}__dffrnq_1 f0 (.CLK(clk), .D(d), .RN(rst_n), .Q(a));
             {lib}__dffrnq_1 f1 (.CLK(clk), .D(b), .RN(rst_n), .Q(q));
             {lib}__buf_1 g (.I(q), .Z(sck));"
        );
        let latch = format!("{lib}__latq_1 l (.D(a), .E(q), .Q(b));");
        let wire = format!("{lib}__buf_1 l (.I(a), .Z(b));");
        assert!(plan(&format!("{body} {wire}"), &[], false).is_ok());
        let reason = plan(&format!("{body} {latch}"), &[], false).unwrap_err();
        assert!(reason.contains("without a clock edge"), "{reason}");
    }

    /// Skipping must not change a run that talks to memories. Without the
    /// output pins it does, which shows that the comparison can fail.
    #[test]
    fn skipping_needs_the_output_pins() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/qspi_shared_bus");
        let config = std::fs::read_to_string(root.join("sim_config.json")).unwrap();
        let config: TestbenchConfig = serde_json::from_str(&config).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let final_state = |edge_skipping: EdgeSkipping| {
            let mut design = load(root.join("shared_bus_dut_synth.gv"), Vec::new(), false);
            let out = dir.path().join(format!("{edge_skipping:?}"));
            let opts = CosimOpts {
                timing_report: None,
                max_clock_edges: Some(200),
                num_blocks: 1,
                flash_verbose: false,
                check_with_cpu: false,
                gpu_profile: false,
                clock_period: None,
                stimulus_vcd: None,
                output_vcd: None,
                dump_dff: None,
                dump_dff_cycles: 0,
                jtag_replay: None,
                jtag_server: None,
                jtag_reconnect: false,
                jtag_hold_cycles: 4,
                run_params: None,
                bus_trace_csv: None,
                cosim_perf_json: None,
                checkpoint_out: Some(out.clone()),
                checkpoint_at: vec![200],
                checkpoint_every: None,
                restore: None,
                edge_skipping,
            };
            run_cosim_cpu(&mut design, &config, &opts);
            std::fs::read(out.join("design_state.bin")).unwrap()
        };
        let full = final_state(EdgeSkipping::Off);
        assert!(
            final_state(EdgeSkipping::Auto) == full,
            "skipping changed the run"
        );
        assert!(
            final_state(EdgeSkipping::WithoutPins) != full,
            "the control passed"
        );
    }
}
