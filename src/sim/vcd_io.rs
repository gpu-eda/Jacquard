// SPDX-FileCopyrightText: Copyright (c) 2024 NVIDIA CORPORATION & AFFILIATES. All rights reserved.
// SPDX-License-Identifier: Apache-2.0
//! VCD input/output utilities for simulation.
//!
//! Shared VCD I/O utilities for `jacquard sim`.

use compact_str::CompactString;
use netlistdb::{Direction, GeneralPinName, NetlistDB};
use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::rc::Rc;
use vcd_ng::{Scope, ScopeItem, Var};

use crate::aig::{DriverType, AIG};
use crate::flatten::FlattenedScriptV1;
use crate::sim::direct_outputs::{DirectOutputs, DirectValues, InputChanges};

// ── VCDHier: hierarchical name representation in VCD ────────────────────────

/// Hierarchical name representation in VCD.
#[derive(PartialEq, Eq, Clone, Debug)]
pub struct VCDHier {
    pub cur: CompactString,
    pub prev: Option<Rc<VCDHier>>,
}

/// Reverse iterator of a [`VCDHier`], yielding cell names
/// from the bottom to the top module.
pub struct VCDHierRevIter<'i>(Option<&'i VCDHier>);

impl<'i> Iterator for VCDHierRevIter<'i> {
    type Item = &'i CompactString;

    #[inline]
    fn next(&mut self) -> Option<&'i CompactString> {
        let name = self.0?;
        if name.cur.is_empty() {
            return None;
        }
        let ret = &name.cur;
        self.0 = name.prev.as_ref().map(|a| a.as_ref());
        Some(ret)
    }
}

impl<'i> IntoIterator for &'i VCDHier {
    type Item = &'i CompactString;
    type IntoIter = VCDHierRevIter<'i>;

    #[inline]
    fn into_iter(self) -> VCDHierRevIter<'i> {
        VCDHierRevIter(Some(self))
    }
}

impl Hash for VCDHier {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        for s in self.iter() {
            s.hash(state);
        }
    }
}

#[allow(dead_code)]
impl VCDHier {
    #[inline]
    pub fn single(cur: CompactString) -> Self {
        VCDHier { cur, prev: None }
    }

    #[inline]
    pub fn empty() -> Self {
        VCDHier {
            cur: "".into(),
            prev: None,
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.cur.as_str() == "" && self.prev.is_none()
    }

    #[inline]
    pub fn iter(&self) -> VCDHierRevIter<'_> {
        self.into_iter()
    }
}

// ── Scope matching utilities ────────────────────────────────────────────────

/// Try to match one component in a scope path.
/// Returns the remaining scope on success, or None on failure.
pub fn match_scope_path<'i>(mut scope: &'i str, cur: &str) -> Option<&'i str> {
    if scope.is_empty() {
        return Some("");
    }
    if scope.starts_with('/') {
        scope = &scope[1..];
    }
    if scope.is_empty() {
        Some("")
    } else if scope.starts_with(cur) {
        if scope.len() == cur.len() {
            Some("")
        } else if scope.as_bytes()[cur.len()] == b'/' {
            Some(&scope[cur.len() + 1..])
        } else {
            None
        }
    } else {
        None
    }
}

/// Find a scope by its path in the VCD hierarchy.
pub fn find_top_scope<'i>(items: &'i [ScopeItem], top_scope: &'_ str) -> Option<&'i Scope> {
    for item in items {
        if let ScopeItem::Scope(scope) = item {
            if let Some(s1) = match_scope_path(top_scope, scope.identifier.as_str()) {
                return match s1 {
                    "" => Some(scope),
                    _ => find_top_scope(&scope.children[..], s1),
                };
            }
        }
    }
    None
}

/// Recursively collect all scope paths from VCD header.
pub fn collect_all_scopes<'a>(
    items: &'a [ScopeItem],
    prefix: &str,
    scopes: &mut Vec<(String, &'a Scope)>,
) {
    for item in items {
        if let ScopeItem::Scope(scope) = item {
            let scope_path = if prefix.is_empty() {
                scope.identifier.to_string()
            } else {
                format!("{}/{}", prefix, scope.identifier)
            };
            scopes.push((scope_path.clone(), scope));
            collect_all_scopes(&scope.children[..], &scope_path, scopes);
        }
    }
}

/// Get required input port names from netlistdb.
pub fn get_required_input_ports(netlistdb: &NetlistDB) -> HashSet<String> {
    let mut ports = HashSet::new();
    for i in netlistdb.cell2pin.iter_set(0) {
        if netlistdb.pindirect[i] != Direction::I {
            let port_name = netlistdb.pinnames[i].1.to_string();
            ports.insert(port_name);
        }
    }
    ports
}

/// Check if a VCD scope contains all required ports.
pub fn check_scope_contains_ports(scope: &Scope, required_ports: &HashSet<String>) -> bool {
    let mut found_ports = HashSet::new();
    for item in &scope.children {
        if let ScopeItem::Var(var) = item {
            found_ports.insert(var.reference.to_string());
        }
    }

    for port in required_ports {
        if !found_ports.contains(port) {
            return false;
        }
    }
    true
}

/// Auto-detect VCD scope containing the DUT.
pub fn auto_detect_vcd_scope<'i>(
    items: &'i [ScopeItem],
    netlistdb: &NetlistDB,
    top_module_name: &str,
) -> Option<(String, &'i Scope)> {
    let required_ports = get_required_input_ports(netlistdb);

    if required_ports.is_empty() {
        clilog::warn!("No input ports found in design - cannot auto-detect VCD scope");
        return None;
    }

    let mut all_scopes = Vec::new();
    collect_all_scopes(items, "", &mut all_scopes);

    if all_scopes.is_empty() {
        clilog::warn!("No scopes found in VCD file");
        return None;
    }

    clilog::debug!(
        "Searching for VCD scope containing {} input ports",
        required_ports.len()
    );
    clilog::debug!("Required ports: {:?}", required_ports);

    // Try common DUT scope names first
    let common_names = ["dut", "uut", "DUT", "UUT", top_module_name];
    for name in &common_names {
        for (path, scope) in &all_scopes {
            if path.ends_with(name) && check_scope_contains_ports(scope, &required_ports) {
                clilog::info!(
                    "Auto-detected VCD scope: {} (matched common pattern '{}')",
                    path,
                    name
                );
                return Some((path.clone(), *scope));
            }
        }
    }

    // Try any scope that contains all required ports
    for (path, scope) in &all_scopes {
        if check_scope_contains_ports(scope, &required_ports) {
            clilog::info!(
                "Auto-detected VCD scope: {} (contains all required ports)",
                path
            );
            return Some((path.clone(), *scope));
        }
    }

    clilog::error!("Could not auto-detect VCD scope. Available scopes:");
    for (path, _) in &all_scopes {
        clilog::error!("  - {}", path);
    }
    clilog::error!("Please specify scope manually with --input-vcd-scope");
    None
}

// ── VCD input parsing ───────────────────────────────────────────────────────

/// Which value a clock edge sees of an input that changes at the same time. The VCD
/// doesn't say which one the testbench meant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum InputsAtEdge {
    /// The new value, for a testbench that sets its inputs and then raises the clock.
    New,
    /// The value from before, for inputs that come from flops or non-blocking
    /// assignments on the same clock.
    Old,
}

/// Result of parsing input VCD: the state vectors and cycle timestamps.
pub struct ParsedInputVCD {
    /// Flattened input state vectors, one per cycle + trailing state.
    pub input_states: Vec<u32>,
    /// (offset_into_input_states, vcd_timestamp) per cycle.
    pub offsets_timestamps: Vec<(usize, u64)>,
    /// The time of each step's clock edge.
    pub edge_times: Vec<u64>,
    /// Clock edges at which another input changed too, after the starting values.
    pub edges_with_input_changes: usize,
    /// The changes of the inputs that the direct outputs depend on.
    pub input_changes: InputChanges,
}

/// Resolve the top scope from VCD header, either from user-specified path or auto-detection.
/// Both failures here are ordinary bad input — a VCD whose scope doesn't match
/// the design — so they are returned rather than panicked. See
/// `docs/troubleshooting-vcd.md`, which exists because this is a common mistake.
pub fn resolve_vcd_scope<'i>(
    header_items: &'i [ScopeItem],
    input_vcd_scope: Option<&str>,
    netlistdb: &NetlistDB,
    top_module: Option<&str>,
) -> anyhow::Result<&'i Scope> {
    if let Some(scope_path) = input_vcd_scope {
        clilog::info!("Using user-specified VCD scope: {}", scope_path);
        find_top_scope(header_items, scope_path).ok_or_else(|| {
            anyhow::anyhow!(
                "the VCD has no scope '{scope_path}' (given by --input-vcd-scope). \
                 Check the scope path against the VCD's $scope declarations."
            )
        })
    } else {
        let top_module_name = top_module.unwrap_or("top");
        clilog::info!("No VCD scope specified - attempting auto-detection");

        match auto_detect_vcd_scope(header_items, netlistdb, top_module_name) {
            Some((_path, scope)) => Ok(scope),
            None => Err(anyhow::anyhow!(
                "could not work out which VCD scope holds the inputs of '{top_module_name}'. \
                 Pass --input-vcd-scope with the scope path to use. \
                 See docs/troubleshooting-vcd.md."
            )),
        }
    }
}

/// The netlist input pins that each VCD code drives, and which bit of the value each
/// takes, counted from the right. Ports that carry the same signal can share a code.
pub type VcdInputs = HashMap<u64, Vec<(usize, usize)>>;

/// Match VCD variables to netlist input ports.
///
/// Returns:
/// - `vcd2inp`: the pins that each VCD code drives
/// - `inp_port_given`: set of netlist pin IDs that were found in VCD
pub fn match_vcd_inputs(top_scope: &Scope, netlistdb: &NetlistDB) -> (VcdInputs, HashSet<usize>) {
    use sverilogparse::SVerilogRange;
    use vcd_ng::ReferenceIndex::*;

    let mut vcd2inp = VcdInputs::new();
    let mut inp_port_given = HashSet::new();

    let mut match_one_input = |var: &Var, i: Option<isize>, from_right: usize| {
        let key = (VCDHier::empty(), var.reference.as_str(), i);
        if let Some(&id) = netlistdb.pinname2id.get(&key as &dyn GeneralPinName) {
            // Accept top-level inputs (Direction::O — top-level inputs
            // "output" onto the netlist's nets) *and* top-level inouts
            // (Direction::Unknown — NetlistDB doesn't model bidir, so
            // it tags inout ports as Unknown and AIG construction
            // treats them as primary inputs). Top-level outputs
            // (Direction::I) are not stimulated and stay rejected.
            //
            // Without accepting Unknown, designs with inout chip-top
            // ports (e.g. wafer.space chip-top netlists where every
            // pad is an inout) would silently fail to absorb their
            // own primary-input stimulus VCD.
            if !matches!(netlistdb.pindirect[id], Direction::O | Direction::Unknown) {
                return;
            }
            vcd2inp
                .entry(var.code.0)
                .or_default()
                .push((id, from_right));
            inp_port_given.insert(id);
        }
    };

    for scope_item in &top_scope.children[..] {
        if let ScopeItem::Var(var) = scope_item {
            let range = match var.index {
                None if var.size == 1 => {
                    match_one_input(var, None, 0);
                    continue;
                }
                None => SVerilogRange(0, var.size as isize - 1),
                Some(BitSelect(i)) => SVerilogRange(i as isize, i as isize),
                Some(Range(a, b)) => SVerilogRange(b as isize, a as isize),
            };
            for (from_right, i) in range.enumerate() {
                match_one_input(var, Some(i), from_right);
            }
        }
    }

    // Warn about missing primary inputs
    for i in netlistdb.cell2pin.iter_set(0) {
        if netlistdb.pindirect[i] != Direction::I && !inp_port_given.contains(&i) {
            clilog::warn!(
                GATESIM_VCDI_MISSING_PI,
                "Primary input port {:?} not present in the VCD input",
                netlistdb.pinnames[i]
            );
        }
    }

    (vcd2inp, inp_port_given)
}

/// Parse input VCD flow into state vectors for simulation.
///
/// `inputs_at_edge` picks what a clock edge sees of an input that changes with it.
pub fn parse_input_vcd(
    vcdflow: &mut vcd_ng::FastFlow<std::fs::File>,
    vcd2inp: &VcdInputs,
    aig: &AIG,
    script: &FlattenedScriptV1,
    netlistdb: &NetlistDB,
    max_clock_edges: Option<usize>,
    inputs_at_edge: InputsAtEdge,
    direct_outputs: &DirectOutputs,
) -> ParsedInputVCD {
    use vcd_ng::{FFValueChange, FastFlowToken};

    let mut state = vec![0; script.reg_io_state_size as usize];
    let mut vcd_time_last_active = u64::MAX;
    let mut vcd_time = 0;
    let mut last_vcd_time_active = true;
    // What inputs change to once the edges at this time have seen their old values.
    let mut delayed_bit_changes: HashMap<u32, bool> = HashMap::new();
    // The first values in the file are where the inputs start, not changes.
    let mut seen_values = false;
    let mut starting = true;
    let mut input_changed = false;
    let mut edges_with_input_changes = 0;

    let inputs = direct_outputs.inputs(aig, script);
    let mut recorded: HashMap<u32, (u32, bool)> =
        inputs.map(|(pos, source)| (pos, (source, false))).collect();
    let mut input_changes = InputChanges::default();

    let mut input_states = Vec::new();
    let mut offsets_timestamps = Vec::new();

    loop {
        let tok = match vcdflow.next_token().unwrap() {
            Some(tok) => tok,
            // The file ended at an edge.
            None if last_vcd_time_active => FastFlowToken::Timestamp(u64::MAX),
            None => break,
        };
        match tok {
            FastFlowToken::Timestamp(t) => {
                if t == vcd_time {
                    continue;
                }
                starting &= !seen_values;
                if last_vcd_time_active {
                    input_states.extend(state.iter().copied());
                    offsets_timestamps.push((input_states.len(), vcd_time_last_active));
                    for (_, &(pe, ne)) in &aig.clock_pin2aigpins {
                        if pe != usize::MAX {
                            let p = *script.input_map.get(&pe).unwrap();
                            state[p as usize >> 5] &= !(1 << (p & 31));
                        }
                        if ne != usize::MAX {
                            let p = *script.input_map.get(&ne).unwrap();
                            state[p as usize >> 5] &= !(1 << (p & 31));
                        }
                    }
                }
                for (pos, value) in delayed_bit_changes.drain() {
                    let bit = 1u32 << (pos & 31);
                    let word = &mut state[(pos >> 5) as usize];
                    *word = if value { *word | bit } else { *word & !bit };
                }
                if let (true, Some(max_clock_edges)) = (last_vcd_time_active, max_clock_edges) {
                    if offsets_timestamps.len() >= max_clock_edges {
                        clilog::info!("reached --max-clock-edges, stop reading input vcd");
                        break;
                    }
                }
                if last_vcd_time_active {
                    vcd_time_last_active = vcd_time;
                    edges_with_input_changes += usize::from(input_changed);
                }
                input_changed = false;
                vcd_time = t;
                last_vcd_time_active = false;
            }
            FastFlowToken::Value(FFValueChange { id, bits }) => {
                seen_values = true;
                if let Some(pins) = vcd2inp.get(&id.0) {
                    for &(pin, from_right) in pins {
                        let aigpin = aig.pin2aigpin_iv[pin];
                        assert_eq!(aigpin & 1, 0);
                        let aigpin = aigpin >> 1;
                        let pos = match script.input_map.get(&aigpin).copied() {
                            Some(pos) => pos,
                            None => {
                                panic!(
                                    "input pin {:?} (netlist id {}, aigpin {}) not found in output map.",
                                    netlistdb.pinnames[pin].dbg_fmt_pin(),
                                    pin,
                                    aigpin
                                );
                            }
                        };
                        // A vector's leading zeros can be left out.
                        let bit = bits.iter().rev().nth(from_right);
                        let value = bit == Some(&b'1');
                        if let Some((source, last)) = recorded.get_mut(&pos) {
                            if *last != value {
                                *last = value;
                                input_changes.push(vcd_time, *source, value);
                            }
                        }
                        let old_value = state[(pos >> 5) as usize] >> (pos & 31) & 1 != 0;
                        let clock = aig.clock_pin2aigpins.get(&pin).copied();
                        if clock.is_none() && !starting && inputs_at_edge == InputsAtEdge::Old {
                            // It may change more than once at this time.
                            let latest = delayed_bit_changes.get(&pos).copied();
                            if latest.unwrap_or(old_value) != value {
                                input_changed = true;
                                delayed_bit_changes.insert(pos, value);
                            }
                            continue;
                        }
                        if old_value == value {
                            continue;
                        }
                        if let Some((pe, ne)) = clock {
                            if pe != usize::MAX && value {
                                last_vcd_time_active = true;
                                let p = *script.input_map.get(&pe).unwrap();
                                state[p as usize >> 5] |= 1 << (p & 31);
                            }
                            if ne != usize::MAX && !value {
                                last_vcd_time_active = true;
                                let p = *script.input_map.get(&ne).unwrap();
                                state[p as usize >> 5] |= 1 << (p & 31);
                            }
                            delayed_bit_changes.insert(pos, value);
                        } else {
                            input_changed |= !starting;
                            state[(pos >> 5) as usize] ^= 1u32 << (pos & 31);
                        }
                    }
                }
            }
        }
    }
    // A step's outputs show the edge before it, so the last edge needs a step after it.
    // If --max-clock-edges stopped the reading, this is still set.
    if !last_vcd_time_active {
        input_states.extend(state.iter().copied());
        offsets_timestamps.push((input_states.len(), vcd_time_last_active));
    }
    input_states.extend(state.iter().copied());
    clilog::info!("total number of cycles: {}", offsets_timestamps.len());

    // The limit leaves the last edge active.
    input_changes.end = if last_vcd_time_active {
        vcd_time
    } else {
        u64::MAX
    };
    let edge_times = (0..offsets_timestamps.len())
        .map(|step| input_changes.edge_time(&offsets_timestamps, step))
        .collect();
    ParsedInputVCD {
        input_states,
        edge_times,
        offsets_timestamps,
        edges_with_input_changes,
        input_changes,
    }
}

// ── X-propagation state buffer helpers ───────────────────────────────────────

/// Build the per-snapshot X-mask template for the power-up state.
///
/// A bit is X (`1`) iff its state position is a genuine X-source read by
/// combinational logic — i.e. an uninitialised DFF Q or an SRAM read-data
/// position in `input_map`. Primary input ports (driven externally) and
/// constant-mapped DFFs (whose Q is pinned to `const_zero_pos`) are known
/// (`0`). Positions not read as combinational inputs are left `0` (they are
/// never consumed at cycle 0, so their seed value is irrelevant).
///
/// This is *not* "all-X except `input_map`": `input_map` includes the DFF-Q
/// feedback positions, so clearing all of it would mark uninitialised DFFs as
/// known and X would never originate (#95 — the bug that made `--xprop`
/// silently two-state for any sequential design).
pub fn xprop_xmask_template(script: &FlattenedScriptV1) -> Vec<u32> {
    let rio = script.reg_io_state_size as usize;
    // const_zero_pos is the guaranteed-zero padding bit at input_layout.len()
    // (flatten.rs); constant-0/1 DFFs pin their Q there and must stay known.
    let const_zero_pos = script.input_layout.len() as u32;

    let mut xmask_template = vec![0u32; rio];
    for (&net, &pos) in &script.input_map {
        // Primary inputs are the only nets `input_layout` maps to their own
        // position (flatten.rs co-assigns `input_layout[pos] = net` with
        // `input_map[net] = pos`); DFF-Q / SRAM nets have no such entry. So an
        // O(1) layout probe distinguishes them without a net-set allocation.
        let is_primary_input = script.input_layout.get(pos as usize) == Some(&net);
        if pos == const_zero_pos || is_primary_input {
            continue;
        }
        xmask_template[(pos >> 5) as usize] |= 1u32 << (pos & 31);
    }
    xmask_template
}

/// X-mask template for the reactive `cosim` path (#95 phase 3).
///
/// Same as [`xprop_xmask_template`] but ALSO marks every primary-input
/// position as X: in a reactive run an input is undriven until a model /
/// clock / reset / constant drives it, so it starts unknown. `state_prep`
/// clears the X-mask of each bit it drives every edge, so genuinely-driven
/// inputs resolve to known while truly-undriven ones stay X. (The matching
/// cone-analysis flag is `DesignArgs::xprop_undriven_inputs`, which makes
/// those input cones X-capable so the kernel actually reads the input X-mask.)
pub fn xprop_xmask_template_cosim(script: &FlattenedScriptV1) -> Vec<u32> {
    let mut xmask = xprop_xmask_template(script);
    for (pos, &net) in script.input_layout.iter().enumerate() {
        if net != usize::MAX {
            xmask[pos >> 5] |= 1u32 << (pos as u32 & 31);
        }
    }
    xmask
}

/// Create the parent directory of an output path if it has one.
///
/// `sim`/`cosim` output files (VCD, bus-trace CSV, UART events) may be
/// configured to land in a scratch dir like `target/test-out/`; create it so
/// the writers don't fail. No-op for bare filenames (empty parent).
pub fn ensure_parent_dir(path: &std::path::Path) -> std::io::Result<()> {
    // `parent()` is `Some("")` for a bare filename — skip those (nothing to create).
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    Ok(())
}

/// The input `value_states` has `(num_cycles + 1)` snapshots of `reg_io_state_size` words.
/// The output has `(num_cycles + 1)` snapshots of `2 * reg_io_state_size` words:
/// `[values | xmask]` where X-mask marks genuine X-sources (uninitialised DFF
/// Q / SRAM reads) as unknown and primary inputs as known. See
/// [`xprop_xmask_template`].
pub fn expand_states_for_xprop(value_states: &[u32], script: &FlattenedScriptV1) -> Vec<u32> {
    let rio = script.reg_io_state_size as usize;
    let num_snapshots = value_states.len() / rio;
    assert_eq!(value_states.len(), num_snapshots * rio);

    let xmask_template = xprop_xmask_template(script);

    let mut expanded = Vec::with_capacity(num_snapshots * rio * 2);
    for snap_i in 0..num_snapshots {
        // Value portion
        expanded.extend_from_slice(&value_states[snap_i * rio..(snap_i + 1) * rio]);
        // X-mask portion
        expanded.extend_from_slice(&xmask_template);
    }
    expanded
}

/// Extract value-only states from a doubled GPU output buffer.
///
/// Input has `(num_cycles + 1)` snapshots of `2 * reg_io_state_size` words.
/// Returns separate value and X-mask arrays, each with the same layout as the
/// original value-only state buffer (indexed by `offsets_timestamps` offsets).
pub fn split_xprop_states(gpu_states: &[u32], reg_io_state_size: usize) -> (Vec<u32>, Vec<u32>) {
    let eff = reg_io_state_size * 2;
    let num_snapshots = gpu_states.len() / eff;
    assert_eq!(gpu_states.len(), num_snapshots * eff);

    let mut values = Vec::with_capacity(num_snapshots * reg_io_state_size);
    let mut xmasks = Vec::with_capacity(num_snapshots * reg_io_state_size);
    for snap_i in 0..num_snapshots {
        let base = snap_i * eff;
        values.extend_from_slice(&gpu_states[base..base + reg_io_state_size]);
        xmasks.extend_from_slice(&gpu_states[base + reg_io_state_size..base + eff]);
    }
    (values, xmasks)
}

// ── VCD output writing ──────────────────────────────────────────────────────

/// A wire in the output VCD.
pub struct OutputWire {
    pub aigpin: usize,
    /// Bit in the simulation state, or `u32::MAX` if `aigpin` is a constant.
    pub pos: u32,
    pub id: vcd_ng::IdCode,
    /// How long after its clock edge the wire settles, in picoseconds. 0 if the
    /// run has no timing, or `cosim` runs without `--timed`.
    pub arrival_ps: u64,
}

/// Information needed to write output VCD.
pub struct OutputVCDMapping {
    pub wires: Vec<OutputWire>,
}

/// Output changes that haven't been written yet. A wire can settle after the next
/// clock edge, and a VCD's timestamps have to go up.
#[derive(Default)]
pub struct PendingChanges {
    /// (time, index in [`OutputVCDMapping::wires`], value)
    changes: Vec<(u64, usize, vcd_ng::Value)>,
    written_to: Option<u64>,
}

impl PendingChanges {
    pub fn push(&mut self, time: u64, wire: usize, value: vcd_ng::Value) {
        self.changes.push((time, wire, value));
    }

    /// Write the changes from before `time`, in order. Call it with each edge's
    /// time before adding that edge's changes, and with `u64::MAX` at the end.
    pub fn write_before<W: std::io::Write>(
        &mut self,
        time: u64,
        writer: &mut vcd_ng::Writer<W>,
        mapping: &OutputVCDMapping,
    ) {
        // Stable, so changes at one time stay in the order they were added.
        self.changes.sort_by_key(|&(t, _, _)| t);
        let ready = self.changes.partition_point(|&(t, _, _)| t < time);
        for (t, wire, value) in self.changes.drain(..ready) {
            // Clock jitter can move an edge to before the one it follows.
            let t = self.written_to.map_or(t, |last| last.max(t));
            if self.written_to != Some(t) {
                writer.timestamp(t).unwrap();
                self.written_to = Some(t);
            }
            writer.change_scalar(mapping.wires[wire].id, value).unwrap();
        }
    }
}

/// Define a wire for each output port and each extra observable, inside the
/// writer's current scope.
fn add_output_wires<W: std::io::Write>(
    writer: &mut vcd_ng::Writer<W>,
    netlistdb: &NetlistDB,
    aig: &AIG,
    script: &FlattenedScriptV1,
) -> OutputVCDMapping {
    let mut wires = Vec::new();
    for pin in netlistdb.cell2pin.iter_set(0) {
        if netlistdb.pindirect[pin] != Direction::I {
            continue;
        }
        let aigpin = aig.pin2aigpin_iv[pin];
        let name = netlistdb.pinnames[pin].dbg_fmt_pin().to_string();
        if matches!(aig.drivers[aigpin >> 1], DriverType::InputPort(_)) {
            clilog::info!("skipped output for port {name} as it is a pass-through of input port.");
            continue;
        }
        let output_pos = if aigpin <= 1 {
            u32::MAX
        } else {
            *script.output_map.get(&aigpin).unwrap()
        };
        wires.push(OutputWire {
            aigpin,
            pos: output_pos,
            id: writer.add_wire(1, &name).unwrap(),
            arrival_ps: arrival_at(script, pin),
        });
    }

    emit_extra_observables(writer, aig, script, &mut wires);
    OutputVCDMapping { wires }
}

/// When a netlist pin settles, or 0 if the run has no timing.
fn arrival_at(script: &FlattenedScriptV1, pin: usize) -> u64 {
    script.path_timing.as_ref().map_or(0, |t| t.latest_at(pin))
}

/// Set up output VCD writer: add wire definitions and build output mapping.
pub fn setup_output_vcd(
    writer: &mut vcd_ng::Writer<std::io::BufWriter<std::fs::File>>,
    header: &vcd_ng::Header,
    output_vcd_scope: Option<&str>,
    netlistdb: &NetlistDB,
    aig: &AIG,
    script: &FlattenedScriptV1,
) -> OutputVCDMapping {
    use vcd_ng::SimulationCommand;

    if let Some((ratio, unit)) = header.timescale {
        writer.timescale(ratio, unit).unwrap();
    }
    let output_vcd_scope_str = output_vcd_scope.unwrap_or("gem_top_module");
    let scope_parts = output_vcd_scope_str.split('/').collect::<Vec<_>>();
    for &scope in &scope_parts {
        writer.add_module(scope).unwrap();
    }

    let mapping = add_output_wires(writer, netlistdb, aig, script);

    for _ in 0..scope_parts.len() {
        writer.upscope().unwrap();
    }
    writer.enddefinitions().unwrap();
    writer.begin(SimulationCommand::Dumpvars).unwrap();

    mapping
}

/// Append wire definitions for `aig.extra_observable_names` onto an
/// existing output mapping. Used by both `setup_output_vcd` and
/// `setup_cosim_output_vcd` so the bidir-pad split (`<port>__out` /
/// `<port>__oe`) and any future named observables show up identically
/// in regular sim and cosim VCDs.
///
/// Must be called inside the active VCD scope (between `add_module`
/// and `upscope`/`enddefinitions`) so the wires land in the same
/// scope as the standard cell-0 outputs.
fn emit_extra_observables<W: std::io::Write>(
    writer: &mut vcd_ng::Writer<W>,
    aig: &AIG,
    script: &FlattenedScriptV1,
    wires: &mut Vec<OutputWire>,
) {
    for (&aigpin, names) in aig.extra_observable_names.iter() {
        // Resolve the GPU state position. Constant aigpins (0/1) are
        // emitted with `u32::MAX` (special-cased in write_output_vcd
        // to use the aigpin value directly). Anything in
        // `primary_outputs` should also be in `script.output_map`;
        // skip with a warning if the partitioner dropped it (e.g.
        // dead-stripped const cone).
        let output_pos = if aigpin <= 1 {
            u32::MAX
        } else if let Some(&pos) = script.output_map.get(&aigpin) {
            pos
        } else {
            clilog::warn!(
                "extra observable {:?} (aigpin {}) has no output_map entry; \
                 partitioner may have stripped its cone",
                names,
                aigpin
            );
            continue;
        };
        for observable in names {
            wires.push(OutputWire {
                aigpin,
                pos: output_pos,
                id: writer.add_wire(1, &observable.name).unwrap(),
                arrival_ps: arrival_at(script, observable.pin),
            });
        }
    }
}

/// Set up output VCD writer for cosim: uses explicit timescale (1ps) instead of VCD header.
///
/// Same output port enumeration as `setup_output_vcd`, but takes timescale directly
/// (cosim has no input VCD header to copy from). Without `timed`, every wire changes at its clock
/// edge, even if the run has timing for its reports.
pub fn setup_cosim_output_vcd<W: std::io::Write>(
    writer: &mut vcd_ng::Writer<W>,
    netlistdb: &NetlistDB,
    aig: &AIG,
    script: &FlattenedScriptV1,
    timed: bool,
) -> OutputVCDMapping {
    use vcd_ng::SimulationCommand;

    writer.timescale(1, vcd_ng::TimescaleUnit::PS).unwrap();
    writer.add_module("top").unwrap();

    let mut mapping = add_output_wires(writer, netlistdb, aig, script);
    if !timed {
        for wire in &mut mapping.wires {
            wire.arrival_ps = 0;
        }
    }

    writer.upscope().unwrap();
    writer.enddefinitions().unwrap();
    writer.begin(SimulationCommand::Dumpvars).unwrap();

    clilog::info!(
        "Cosim output VCD: {} output signals registered (timescale=1ps)",
        mapping.wires.len()
    );

    mapping
}

/// Call `write` with the outputs that change at each edge, as indices in the mapping, and
/// at each time between edges that one changes. `xmasks` has the X bits of `states`.
/// The flag says whether it's an edge.
fn for_each_change(
    output_mapping: &OutputVCDMapping,
    offsets_timestamps: &[(usize, u64)],
    states: &[u32],
    xmasks: Option<&[u32]>,
    direct: &DirectValues,
    mut write: impl FnMut(u64, bool, &[(usize, vcd_ng::Value)]),
) {
    use vcd_ng::Value;

    let wires = &output_mapping.wires;
    let direct_index: Vec<Option<usize>> =
        wires.iter().map(|wire| direct.index(wire.aigpin)).collect();
    let direct_wires: Vec<(usize, usize)> = (direct_index.iter().enumerate())
        .filter_map(|(i, &index)| Some((i, index?)))
        .collect();
    let mut last: Vec<Option<Value>> = vec![None; wires.len()];
    let mut changes = Vec::new();
    let mut x_output_count = 0u64;
    let mut set = |changes: &mut Vec<(usize, Value)>, i: usize, (value, is_x): (bool, bool)| {
        let value = if is_x { Value::X } else { value.into() };
        if last[i].replace(value) != Some(value) {
            x_output_count += is_x as u64;
            changes.push((i, value));
        }
    };

    let mut t = 0;
    for (i, &(offset, edge)) in offsets_timestamps.iter().enumerate() {
        if edge == u64::MAX {
            continue;
        }
        let bit =
            |words: &[u32], pos: u32| words[offset + (pos >> 5) as usize] >> (pos & 31) & 1 != 0;
        let recomputed = direct.times.get(t) == Some(&edge);
        for (i, wire) in wires.iter().enumerate() {
            let value = match (direct_index[i], wire.pos) {
                (Some(index), _) if recomputed => direct.at(index, t),
                (_, u32::MAX) => {
                    assert!(wire.aigpin <= 1);
                    (wire.aigpin == 1, false)
                }
                (_, pos) => (bit(states, pos), xmasks.is_some_and(|xm| bit(xm, pos))),
            };
            set(&mut changes, i, value);
        }
        write(edge, true, &changes);
        changes.clear();
        t += recomputed as usize;

        let next_edge = offsets_timestamps
            .get(i + 1)
            .map_or(u64::MAX, |&(_, time)| time);
        while let Some(&time) = direct.times.get(t).filter(|&&time| time < next_edge) {
            for &(i, index) in &direct_wires {
                set(&mut changes, i, direct.at(index, t));
            }
            if !changes.is_empty() {
                write(time, false, &changes);
                changes.clear();
            }
            t += 1;
        }
    }
    if x_output_count > 0 {
        clilog::warn!(
            "VCD output contains {} X-value transitions across all signals",
            x_output_count
        );
    }
}

/// Write simulation results to output VCD. With `xmasks`, the bits set there are X.
pub fn write_output_vcd(
    writer: &mut vcd_ng::Writer<std::io::BufWriter<std::fs::File>>,
    output_mapping: &OutputVCDMapping,
    offsets_timestamps: &[(usize, u64)],
    states: &[u32],
    xmasks: Option<&[u32]>,
    direct: &DirectValues,
) {
    clilog::info!("write out vcd");
    for_each_change(
        output_mapping,
        offsets_timestamps,
        states,
        xmasks,
        direct,
        |time, _, changes| {
            writer.timestamp(time).unwrap();
            for &(i, value) in changes {
                writer
                    .change_scalar(output_mapping.wires[i].id, value)
                    .unwrap();
            }
        },
    );
}

/// Write output signals as VCD, each transition placed when the signal settles:
/// its clock edge plus the wire's `arrival_ps`.
///
/// `timescale` is the VCD timescale (ratio, unit) for converting ps to VCD time.
pub fn write_output_vcd_timed<W: std::io::Write>(
    writer: &mut vcd_ng::Writer<W>,
    output_mapping: &OutputVCDMapping,
    offsets_timestamps: &[(usize, u64)],
    states: &[u32],
    xmask_states: Option<&[u32]>,
    direct: &DirectValues,
    timescale: Option<(u32, vcd_ng::TimescaleUnit)>,
) {
    clilog::info!("write out timed vcd");

    // Compute how many picoseconds each VCD time unit represents.
    // E.g., timescale=(1, PS) → 1 ps/unit, (1, NS) → 1000 ps/unit.
    let ps_per_vcd_unit: f64 = match timescale {
        Some((ratio, unit)) => {
            // divisor: units-per-second. PS=1e12, NS=1e9.
            // ps_per_vcd_unit = ratio * (PS_divisor / unit_divisor)
            let ps_divisor = vcd_ng::TimescaleUnit::PS.divisor() as f64;
            let unit_divisor = unit.divisor() as f64;
            (ratio as f64) * (ps_divisor / unit_divisor)
        }
        None => 1.0, // Assume 1ps if no timescale
    };

    let mut pending = PendingChanges::default();
    let mut transitions = 0;
    // An input can change again before an output has settled. Keep the output's changes in order.
    let mut latest = vec![0; output_mapping.wires.len()];
    for_each_change(
        output_mapping,
        offsets_timestamps,
        states,
        xmask_states,
        direct,
        |time, is_edge, changes| {
            pending.write_before(time, writer, output_mapping);
            transitions += changes.len();
            for &(i, value) in changes {
                // The delay is from a clock edge.
                let arrival_ps = if is_edge {
                    output_mapping.wires[i].arrival_ps
                } else {
                    0
                };
                let delay = (arrival_ps as f64 / ps_per_vcd_unit).round() as u64;
                latest[i] = (time + delay).max(latest[i]);
                pending.push(latest[i], i, value);
            }
        },
    );

    pending.write_before(u64::MAX, writer, output_mapping);

    clilog::info!("Timed VCD: {} transitions written", transitions);
}

// ── Stimulus VCD (for cosim primary input capture) ──────────────────────────

/// Mapping of primary input signals to VCD variable IDs for stimulus VCD output.
pub struct StimulusVCDMapping {
    /// (state_bit_pos, vcd_variable_id, is_clock_pin)
    pub signals: Vec<(u32, vcd_ng::IdCode, bool)>,
    /// Clock period in picoseconds (for timestamp generation).
    pub clock_period_ps: u64,
}

/// Set up a stimulus VCD writer: register all primary input signals and build mapping.
///
/// Iterates all `DriverType::InputPort` entries in the AIG to find every primary
/// input signal. Clock pins are identified via `aig.clock_pin2aigpins`.
/// Internal clock flag signals (`DriverType::InputClockFlag`) are excluded since
/// they are AIG-internal and not real ports.
pub fn setup_stimulus_vcd(
    writer: &mut vcd_ng::Writer<std::io::BufWriter<std::fs::File>>,
    netlistdb: &NetlistDB,
    aig: &AIG,
    script: &FlattenedScriptV1,
    clock_period_ps: u64,
) -> StimulusVCDMapping {
    use vcd_ng::SimulationCommand;

    writer.timescale(1, vcd_ng::TimescaleUnit::PS).unwrap();
    writer.add_module("top").unwrap();

    let mut signals = Vec::new();

    for (aigpin_idx, driv) in aig.drivers.iter().enumerate() {
        if let DriverType::InputPort(pinid) = driv {
            if let Some(&pos) = script.input_map.get(&aigpin_idx) {
                let pn = &netlistdb.pinnames[*pinid];
                let base_name = pn.pin_type();
                let index = pn
                    .bus_id()
                    .map(|i| vcd_ng::ReferenceIndex::BitSelect(i as i32));
                let is_clock = aig.clock_pin2aigpins.contains_key(pinid);
                let vid = writer
                    .add_var(vcd_ng::VarType::Wire, 1, base_name, index)
                    .unwrap();
                signals.push((pos, vid, is_clock));
                clilog::debug!(
                    "stimulus VCD: pin '{}' pos={} clock={}",
                    pn.dbg_fmt_pin(),
                    pos,
                    is_clock
                );
            }
        }
    }

    writer.upscope().unwrap();
    writer.enddefinitions().unwrap();
    writer.begin(SimulationCommand::Dumpvars).unwrap();

    // Write initial values (all 0)
    for &(_, vid, _) in &signals {
        writer.change_scalar(vid, vcd_ng::Value::V0).unwrap();
    }
    writer.end().unwrap();

    clilog::info!(
        "Stimulus VCD: {} primary input signals registered (clock_period={}ps)",
        signals.len(),
        clock_period_ps
    );

    StimulusVCDMapping {
        signals,
        clock_period_ps,
    }
}

#[cfg(test)]
mod xprop_tests {
    #![allow(clippy::identity_op)]
    use super::*;
    use indexmap::IndexMap;

    /// Build a minimal FlattenedScriptV1 for xprop buffer tests.
    ///
    /// Models the real flatten layout: primary inputs occupy `input_layout`
    /// (and `input_map`) at their bit positions; uninitialised DFF Q nets are
    /// also in `input_map` (they are read by combinational logic) at their
    /// storage positions — these are the X-sources. `const_zero_pos` is
    /// `input_layout.len()` (flatten.rs).
    ///
    /// `input_positions`: bit positions of primary input ports (kept known)
    /// `output_positions`: bit positions of uninitialised DFF Q (X-sources)
    /// `rio`: reg_io_state_size in u32 words
    fn make_xprop_test_script(
        rio: u32,
        input_positions: &[u32],
        output_positions: &[u32],
    ) -> FlattenedScriptV1 {
        // input_layout maps position → net for primary inputs (MAX elsewhere).
        let layout_len = input_positions
            .iter()
            .copied()
            .max()
            .map(|m| m as usize + 1)
            .unwrap_or(0);
        let mut input_layout = vec![usize::MAX; layout_len];
        let mut input_map = IndexMap::new();
        for (i, &pos) in input_positions.iter().enumerate() {
            // Use distinct AIG pin IDs (even numbers for non-inverted)
            let net = i * 2 + 100;
            input_layout[pos as usize] = net;
            input_map.insert(net, pos);
        }
        let mut output_map = IndexMap::new();
        for (i, &pos) in output_positions.iter().enumerate() {
            // DFF Q is read by combinational logic → in input_map (X-source);
            // DFF D writeout net → output_map.
            input_map.insert(i * 2 + 200, pos);
            output_map.insert(i * 2 + 300, pos);
        }
        FlattenedScriptV1 {
            num_blocks: 0,
            num_major_stages: 0,
            blocks_start: Vec::<usize>::new().into(),
            blocks_data: Vec::<u32>::new().into(),
            reg_io_state_size: rio,
            sram_storage_size: 0,
            sram_cell_storage_offsets: indexmap::IndexMap::new(),
            input_layout,
            output_map,
            input_map,
            stages_blocks_parts: Vec::new(),
            assertion_positions: Vec::new(),
            display_positions: Vec::new(),
            path_timing: None,
            xprop_enabled: true,
            partition_x_capable: Vec::new(),
            xprop_state_offset: rio,
        }
    }

    #[test]
    fn test_expand_split_roundtrip() {
        // 2-word state, 1 input at bit 0, 1 DFF output at bit 32
        let rio = 2;
        let script = make_xprop_test_script(rio, &[0], &[32]);

        // 3 snapshots (2 cycles + trailing), value states only
        let value_states: Vec<u32> = vec![
            0x0000_0001,
            0x0000_0000, // snap 0: input bit 0 = 1
            0x0000_0001,
            0x0000_0001, // snap 1: input bit 0 = 1, dff bit 0 = 1
            0x0000_0000,
            0x0000_0001, // snap 2: input bit 0 = 0, dff bit 0 = 1
        ];

        let expanded = expand_states_for_xprop(&value_states, &script);
        assert_eq!(expanded.len(), 3 * rio as usize * 2);

        // Split back
        let (values, xmasks) = split_xprop_states(&expanded, rio as usize);
        assert_eq!(values.len(), value_states.len());
        assert_eq!(values, value_states, "values should match original");

        // X-mask template: all-known except X-sources. bit 0 = primary input
        // → known; bit 32 = uninitialised DFF Q (word 1 bit 0) → X.
        // Word 0 of xmask: no X-source → 0x0000_0000
        // Word 1 of xmask: DFF Q at bit 0 → 0x0000_0001
        for snap in 0..3 {
            let xm_word0 = xmasks[snap * rio as usize];
            let xm_word1 = xmasks[snap * rio as usize + 1];
            assert_eq!(
                xm_word0, 0x0000_0000,
                "snap {}: word 0 has no X-source (bit 0 is a primary input)",
                snap
            );
            assert_eq!(
                xm_word1, 0x0000_0001,
                "snap {}: word 1 bit 0 is the uninitialised DFF Q → X",
                snap
            );
        }
    }

    #[test]
    fn test_split_preserves_cycle_structure() {
        let rio = 3usize;
        let num_snaps = 4usize;
        let eff = rio * 2;

        // Build a doubled buffer manually with known patterns
        let mut gpu_states = Vec::with_capacity(num_snaps * eff);
        for snap in 0..num_snaps {
            // Value section: fill with snap index
            for w in 0..rio {
                gpu_states.push((snap * 100 + w) as u32);
            }
            // Xmask section: fill with snap index + 1000
            for w in 0..rio {
                gpu_states.push((snap * 100 + w + 1000) as u32);
            }
        }

        let (values, xmasks) = split_xprop_states(&gpu_states, rio);
        assert_eq!(values.len(), num_snaps * rio);
        assert_eq!(xmasks.len(), num_snaps * rio);

        for snap in 0..num_snaps {
            for w in 0..rio {
                assert_eq!(
                    values[snap * rio + w],
                    (snap * 100 + w) as u32,
                    "snap {} word {} value mismatch",
                    snap,
                    w
                );
                assert_eq!(
                    xmasks[snap * rio + w],
                    (snap * 100 + w + 1000) as u32,
                    "snap {} word {} xmask mismatch",
                    snap,
                    w
                );
            }
        }
    }

    #[test]
    fn test_expand_xmask_template() {
        // 4-word state with various input/output positions
        let rio = 4;
        // Inputs at bits 0, 5, 64 (word 0 bits 0,5; word 2 bit 0)
        // DFF outputs at bits 32, 33, 96 (word 1 bits 0,1; word 3 bit 0)
        let script = make_xprop_test_script(rio, &[0, 5, 64], &[32, 33, 96]);

        let value_states = vec![0u32; rio as usize]; // 1 snapshot, all zeros
        let expanded = expand_states_for_xprop(&value_states, &script);

        assert_eq!(expanded.len(), 2 * rio as usize);

        // Check xmask template (second half of expanded). All-known except
        // X-sources: primary inputs (bits 0,5,64) known; DFF Q (bits 32,33,96) X.
        let xmask = &expanded[rio as usize..];

        // Word 0: primary inputs at bits 0,5 → known; no X-source → 0
        assert_eq!(xmask[0], 0, "word 0: bits 0,5 are primary inputs (known)");

        // Word 1: DFF Q at bits 32,33 → word 1 bits 0,1 are X
        assert_eq!(
            xmask[1],
            (1u32 << 0) | (1u32 << 1),
            "word 1: DFF Q bits 0,1 → X"
        );

        // Word 2: primary input at bit 64 → known; no X-source → 0
        assert_eq!(xmask[2], 0, "word 2: bit 0 (=bit 64) is a primary input");

        // Word 3: DFF Q at bit 96 → word 3 bit 0 is X
        assert_eq!(xmask[3], 1u32 << 0, "word 3: DFF Q bit 0 → X");
    }
}

#[cfg(test)]
mod timing_arrival_tests {
    use super::*;

    fn test_wire(index: usize, pos: u32, arrival_ps: u64) -> OutputWire {
        OutputWire {
            aigpin: 2 * (index + 1),
            pos,
            id: vcd_ng::IdCode(index as _),
            arrival_ps,
        }
    }

    #[test]
    fn a_change_after_the_next_edge_is_written_in_order() {
        let mapping = OutputVCDMapping {
            wires: vec![test_wire(0, 0, 7000), test_wire(1, 1, 300)],
        };
        let mut out = Vec::new();
        let mut writer = vcd_ng::Writer::new(&mut out);
        let mut pending = PendingChanges::default();
        for (edge, wire) in [(5000, 0), (10_000, 1)] {
            pending.write_before(edge, &mut writer, &mapping);
            let settles = edge + mapping.wires[wire].arrival_ps;
            pending.push(settles, wire, vcd_ng::Value::V1);
        }
        pending.write_before(u64::MAX, &mut writer, &mapping);
        drop(writer);
        let text = String::from_utf8(out).unwrap();
        let lines: Vec<&str> = text.split_whitespace().collect();
        assert_eq!(lines, ["#10300", "1\"", "#12000", "1!"]);
    }

    #[test]
    fn test_write_output_vcd_timed_basic() {
        // Set up a minimal output VCD scenario with known arrivals.
        // 2 output signals at word positions 0 and 1.
        // Cycle 0 → cycle 1: both flip, with arrival 350ps and 885ps.
        // VCD timescale = 1ps, so arrival directly maps to VCD units.
        use std::io::BufWriter;

        // Create output mapping: 2 signals, bit positions 0 and 32
        let output_mapping = OutputVCDMapping {
            wires: vec![
                test_wire(0, 0, 350),  // signal A in word 0
                test_wire(1, 32, 885), // signal B in word 1
            ],
        };

        // 2 snapshots: rio=2 words each (just values, no xprop)
        // offsets are into value-only buffer
        let offsets_timestamps: Vec<(usize, u64)> = vec![
            (0, 0),     // cycle 0 at t=0
            (2, 10000), // cycle 1 at t=10000ps (clock edge)
        ];
        // State values: snap 0 all zeros, snap 1 both bits set
        let states: Vec<u32> = vec![
            0x0000_0000,
            0x0000_0000, // snap 0: A=0, B=0
            0x0000_0001,
            0x0000_0001, // snap 1: A=1, B=1
        ];

        // Write to in-memory buffer
        let mut buf = Vec::new();
        {
            let bufwriter = BufWriter::new(&mut buf);
            let mut writer = vcd_ng::Writer::new(bufwriter);

            writer.timescale(1, vcd_ng::TimescaleUnit::PS).unwrap();
            writer.add_module("test").unwrap();
            writer.add_wire(1, "A").unwrap();
            writer.add_wire(1, "B").unwrap();
            writer.upscope().unwrap();
            writer.enddefinitions().unwrap();
            writer.begin(vcd_ng::SimulationCommand::Dumpvars).unwrap();

            write_output_vcd_timed(
                &mut writer,
                &output_mapping,
                &offsets_timestamps,
                &states,
                None,
                &DirectOutputs::default().no_values(),
                Some((1, vcd_ng::TimescaleUnit::PS)),
            );
            // drop writer+bufwriter to flush
        }

        let vcd_output = String::from_utf8(buf).unwrap();

        // Verify the output contains transitions at the correct offset timestamps:
        // A flips at 10000 + 350 = 10350ps
        // B flips at 10000 + 885 = 10885ps
        // A should come before B (sorted by timestamp)
        assert!(
            vcd_output.contains("#10350"),
            "expected timestamp 10350 for signal A, got:\n{}",
            vcd_output
        );
        assert!(
            vcd_output.contains("#10885"),
            "expected timestamp 10885 for signal B, got:\n{}",
            vcd_output
        );
        // Verify ordering: 10350 before 10885 in the output
        let pos_a = vcd_output.find("#10350").unwrap();
        let pos_b = vcd_output.find("#10885").unwrap();
        assert!(
            pos_a < pos_b,
            "signal A (350ps arrival) should appear before B (885ps arrival)"
        );
    }

    #[test]
    fn test_write_output_vcd_timed_ns_timescale() {
        // With timescale=1ns, arrival of 500ps should add 1 VCD unit
        // (500ps / 1000 ps_per_ns = 0.5, rounded to 1)
        use std::io::BufWriter;

        let output_mapping = OutputVCDMapping {
            wires: vec![test_wire(0, 0, 500)],
        };

        let offsets_timestamps: Vec<(usize, u64)> = vec![
            (0, 0),
            (1, 10), // 10ns clock edge
        ];
        let states: Vec<u32> = vec![0, 1]; // bit 0 flips

        let mut buf = Vec::new();
        {
            let bufwriter = BufWriter::new(&mut buf);
            let mut writer = vcd_ng::Writer::new(bufwriter);
            writer.timescale(1, vcd_ng::TimescaleUnit::NS).unwrap();
            writer.add_module("test").unwrap();
            writer.add_wire(1, "A").unwrap();
            writer.upscope().unwrap();
            writer.enddefinitions().unwrap();
            writer.begin(vcd_ng::SimulationCommand::Dumpvars).unwrap();

            write_output_vcd_timed(
                &mut writer,
                &output_mapping,
                &offsets_timestamps,
                &states,
                None,
                &DirectOutputs::default().no_values(),
                Some((1, vcd_ng::TimescaleUnit::NS)),
            );
            // drop writer+bufwriter to flush
        }

        let vcd_output = String::from_utf8(buf).unwrap();

        // 500ps / 1000 ps_per_ns = 0.5, rounds to 1 → timestamp = 10 + 1 = 11
        assert!(
            vcd_output.contains("#11"),
            "500ps arrival at 1ns timescale should produce t=11, got:\n{}",
            vcd_output
        );
    }

    #[test]
    fn test_write_output_vcd_timed_zero_arrival() {
        // Arrival = 0 means transition at clock edge (no offset)
        use std::io::BufWriter;

        let output_mapping = OutputVCDMapping {
            wires: vec![test_wire(0, 0, 0)],
        };

        let offsets_timestamps: Vec<(usize, u64)> = vec![(0, 0), (1, 5000)];
        let states: Vec<u32> = vec![0, 1];

        let mut buf = Vec::new();
        {
            let bufwriter = BufWriter::new(&mut buf);
            let mut writer = vcd_ng::Writer::new(bufwriter);
            writer.timescale(1, vcd_ng::TimescaleUnit::PS).unwrap();
            writer.add_module("test").unwrap();
            writer.add_wire(1, "A").unwrap();
            writer.upscope().unwrap();
            writer.enddefinitions().unwrap();
            writer.begin(vcd_ng::SimulationCommand::Dumpvars).unwrap();

            write_output_vcd_timed(
                &mut writer,
                &output_mapping,
                &offsets_timestamps,
                &states,
                None,
                &DirectOutputs::default().no_values(),
                Some((1, vcd_ng::TimescaleUnit::PS)),
            );
            // drop writer+bufwriter to flush
        }

        let vcd_output = String::from_utf8(buf).unwrap();

        // Zero arrival → transition at clock edge = 5000ps
        assert!(
            vcd_output.contains("#5000"),
            "zero arrival should place transition at clock edge, got:\n{}",
            vcd_output
        );
    }

    /// The value of each named input bit in each slot: the start, each rising edge after
    /// it, the step that shows the last one's outputs, and the state after that. Also how
    /// many edges had an input change with them.
    fn inputs_in_slots(
        ports: &str,
        vars: &str,
        changes: &str,
        bits: &[(&str, Option<isize>)],
        inputs_at_edge: InputsAtEdge,
        max_clock_edges: Option<usize>,
    ) -> (Vec<Vec<u8>>, usize) {
        let source = format!(
            "module top(clk, a, d, q);\n  input clk, a;\n  {ports}\n  output q;\n  \
             DFF ff (.CLK(clk), .D(a), .Q(q));\nendmodule\n"
        );
        let pins = crate::aigpdk::AIGPDKLeafPins();
        let netlistdb = NetlistDB::from_sverilog_source(&source, None, &pins).unwrap();
        let aig = AIG::from_netlistdb(&netlistdb);
        let script = FlattenedScriptV1::io_only(&aig, (1..=aig.num_aigpins).collect(), false);

        let header = format!(
            "$timescale 1ps $end\n$scope module top $end\n$var wire 1 ! clk $end\n{vars}\n\
             $upscope $end\n$enddefinitions $end\n"
        );
        let mut file = tempfile::NamedTempFile::new().unwrap();
        std::io::Write::write_all(&mut file, (header + changes).as_bytes()).unwrap();
        let mut reader = std::io::BufReader::new(file.reopen().unwrap());
        let header = vcd_ng::Parser::new(&mut reader).parse_header().unwrap();
        let ScopeItem::Scope(top) = &header.items[0] else {
            panic!("no scope")
        };
        let (vcd2inp, _) = match_vcd_inputs(top, &netlistdb);
        let parsed = parse_input_vcd(
            &mut vcd_ng::FastFlow::new(file.reopen().unwrap(), 4096),
            &vcd2inp,
            &aig,
            &script,
            &netlistdb,
            max_clock_edges,
            inputs_at_edge,
            &DirectOutputs::default(),
        );
        if max_clock_edges.is_none() {
            let last_edge = changes
                .split('#')
                .filter(|change| change.contains("1!"))
                .filter_map(|change| change.lines().next()?.parse().ok())
                .next_back();
            let last_output = parsed.offsets_timestamps.last().map(|&(_, time)| time);
            assert_eq!(last_output, last_edge, "the last edge has no output");
        }
        let slots = parsed
            .input_states
            .chunks(script.reg_io_state_size as usize);
        let values = |&(name, index): &(&str, Option<isize>)| {
            let key = (VCDHier::empty(), name, index);
            let pin = netlistdb.pinname2id[&key as &dyn GeneralPinName];
            let pos = script.input_map[&(aig.pin2aigpin_iv[pin] >> 1)];
            slots
                .clone()
                .map(|slot| crate::sim::models::read_bit(slot, pos))
                .collect()
        };
        (
            bits.iter().map(values).collect(),
            parsed.edges_with_input_changes,
        )
    }

    /// `inputs_in_slots` for a single input `d`.
    fn d_in_slots(
        changes: &str,
        inputs_at_edge: InputsAtEdge,
        max_clock_edges: Option<usize>,
    ) -> (Vec<u8>, usize) {
        let (mut values, edges) = inputs_in_slots(
            "input d;",
            "$var wire 1 \" d $end",
            changes,
            &[("d", None)],
            inputs_at_edge,
            max_clock_edges,
        );
        (values.remove(0), edges)
    }

    /// Writers can leave out a vector's leading zeros, as Icarus Verilog does. The 10 here
    /// also has two spaces after it.
    #[test]
    fn a_vector_without_its_leading_zeros() {
        let changes =
            "#0\n0!\nb1111 \"\n#10\n1!\n#20\n0!\nb10  \"\n#30\n1!\n#40\n0!\nb0 \"\n#50\n1!\n#60\n";
        for (range, left_to_right) in [("[3:0]", [3, 2, 1, 0]), ("[0:3]", [0, 1, 2, 3])] {
            let (bits, _) = inputs_in_slots(
                &format!("input {range} d;"),
                &format!("$var wire 4 \" d {range} $end"),
                changes,
                &left_to_right.map(|i| ("d", Some(i))),
                InputsAtEdge::New,
                None,
            );
            // 1111, then 0010, then 0000.
            let expected = [
                [1, 1, 0, 0, 0, 0],
                [1, 1, 0, 0, 0, 0],
                [1, 1, 1, 0, 0, 0],
                [1, 1, 0, 0, 0, 0],
            ];
            assert_eq!(bits, expected, "{range}");
        }
    }

    #[test]
    fn ports_that_share_a_code() {
        let (bits, _) = inputs_in_slots(
            "input d;",
            "$var wire 1 \" a $end\n$var wire 1 \" d $end",
            "#0\n0!\n0\"\n#5\n1\"\n#10\n1!\n#20\n",
            &[("a", None), ("d", None)],
            InputsAtEdge::New,
            None,
        );
        assert_eq!(bits[0], bits[1]);
        assert!(bits[0].contains(&1));
    }

    /// Rising edges at 10, 30 and 50. `d` rises with the first and falls with the third.
    const CHANGES_WITH_CLOCK: &str = "#0\n0!\n0\"\n#10\n1!\n1\"\n#20\n0!\n#30\n1!\n#40\n0!\n\
                                      #50\n0\"\n1!\n#60\n0!\n#70\n";

    #[test]
    fn an_input_that_changes_with_the_clock() {
        let slots = |choice| d_in_slots(CHANGES_WITH_CLOCK, choice, None);
        assert_eq!(slots(InputsAtEdge::New), (vec![0, 1, 1, 0, 0, 0], 2));
        assert_eq!(slots(InputsAtEdge::Old), (vec![0, 0, 1, 1, 0, 0], 2));
    }

    #[test]
    fn a_shortened_run_keeps_the_changes_of_its_last_edge() {
        let slots = |choice| d_in_slots(CHANGES_WITH_CLOCK, choice, Some(2)).0;
        assert_eq!(slots(InputsAtEdge::New), [0, 1, 1]);
        assert_eq!(slots(InputsAtEdge::Old), [0, 0, 1]);
    }

    /// The first values count from the start, even with an edge and at a late time.
    #[test]
    fn inputs_that_change_between_edges_are_the_same_either_way() {
        for start in ["#0", "#5"] {
            let recorded = format!(
                "{start}\n1!\n1\"\n#10\n0!\n#15\n0\"\n#20\n1!\n#25\n1\"\n#30\n0!\n#40\n1!\n#50\n"
            );
            for choice in [InputsAtEdge::New, InputsAtEdge::Old] {
                let (slots, changed) = d_in_slots(&recorded, choice, None);
                assert!(
                    slots.ends_with(&[1, 0, 1, 1, 1]),
                    "{start} {choice:?}: {slots:?}"
                );
                assert_eq!(changed, 0);
            }
        }
    }

    #[test]
    fn an_input_can_change_twice_at_one_time() {
        // Up and back down with the edge at 10, then down, up and down at 30.
        let recorded =
            "#0\n0!\n0\"\n#10\n1!\n1\"\n0\"\n#15\n1\"\n#20\n0!\n#30\n0\"\n1!\n1\"\n0\"\n\
                        #40\n0!\n#50\n1!\n#60\n";
        let slots = |choice| d_in_slots(recorded, choice, None).0;
        assert_eq!(slots(InputsAtEdge::Old), [0, 0, 1, 0, 0, 0]);
        assert_eq!(slots(InputsAtEdge::New), [0, 0, 0, 0, 0, 0]);
    }

    /// `inputs_in_slots` checks that the edge at 30 has an output.
    #[test]
    fn a_recording_that_stops_at_an_edge() {
        let recorded = "#0\n0!\n0\"\n#10\n1!\n#20\n0!\n#30\n1!\n1\"\n";
        let slots = |choice| d_in_slots(recorded, choice, None);
        assert_eq!(slots(InputsAtEdge::New), (vec![0, 0, 1, 1, 1], 1));
        assert_eq!(slots(InputsAtEdge::Old), (vec![0, 0, 0, 1, 1], 1));
        // The limit is the same with a time after the last edge.
        for end in ["", "#40\n"] {
            let recorded = format!("{recorded}{end}");
            let (limited, _) = d_in_slots(&recorded, InputsAtEdge::New, Some(3));
            assert_eq!(limited, [0, 0, 1, 1], "{end:?}");
        }
    }

    #[test]
    fn a_value_written_again_is_not_a_change() {
        let recorded = "#0\n0!\n1\"\n#10\n1!\n1\"\n#20\n0!\n#30\n1!\n1\"\n#40\n";
        for choice in [InputsAtEdge::New, InputsAtEdge::Old] {
            assert_eq!(d_in_slots(recorded, choice, None), (vec![1; 5], 0));
        }
    }
}
