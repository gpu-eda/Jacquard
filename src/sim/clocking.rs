// SPDX-License-Identifier: Apache-2.0
//! Which clocks a design's paths are timed against, from the testbench's config.

use crate::aig::{ClockEdge, AIG};
use crate::path_timing::{ClockTree, Clocking};
use crate::sim::trace_signals::resolve_net_id;
use crate::sim::x_sources::parse_gpio_index;
use crate::testbench::{ClockConfig, TestbenchConfig};
use netlistdb::{GeneralPinName, NetlistDB};
use std::collections::BTreeSet;

/// One period if every flop and RAM uses the same edge of the same clock. Otherwise the
/// config's clocks, and how the divided ones come from the others.
pub fn from_config(aig: &AIG, netlistdb: &NetlistDB, config: &TestbenchConfig) -> Clocking {
    let edges: BTreeSet<ClockEdge> = aig.clock_edges.values().copied().collect();
    let clocks = Clocks {
        aig,
        netlistdb,
        config,
        list: config.effective_clocks(),
        edges: &edges,
    };
    let main_period_ps = config.system_clock_period_ps();
    let mut tree = ClockTree::new(main_period_ps);
    for (i, clock) in clocks.list.iter().enumerate() {
        if clocks.add(&mut tree, clock).is_none() {
            clilog::warn!(
                "Clock config[{i}] ({:?}) wasn't found in the design, or isn't complete. Paths \
                 on it aren't checked for timing",
                clock.name
            );
        }
    }
    match edges.first() {
        Some(&edge) if edges.len() == 1 => {
            let own = tree.relation(edge, edge).map(|own| own.setup_ps);
            Clocking::One(own.unwrap_or(main_period_ps))
        }
        _ => Clocking::Several(tree),
    }
}

struct Clocks<'a> {
    aig: &'a AIG,
    netlistdb: &'a NetlistDB,
    config: &'a TestbenchConfig,
    list: Vec<ClockConfig>,
    /// Every edge that a flop or RAM uses.
    edges: &'a BTreeSet<ClockEdge>,
}

impl Clocks<'_> {
    fn add(&self, tree: &mut ClockTree, clock: &ClockConfig) -> Option<()> {
        let (source, period_ps) = (self.source(clock)?, self.period_ps(clock, 0)?);
        if !clock.is_derived() {
            tree.add_input(source, period_ps);
            return Some(());
        }
        let moves_on = match self.aig.derived_clocks.get(&self.net(clock)?)? {
            Some(divider) => {
                let edge = ClockTree::edge_of_cell(self.aig, self.netlistdb, divider.cellid)?;
                [edge; 2]
            }
            // The scheduler divides it, and both start with a rising edge.
            None => {
                let source = self.source(self.parent(clock)?)?;
                let odd = clock.divide_by? % 2 == 1;
                [false, odd].map(|falling| ClockEdge { source, falling })
            }
        };
        tree.add_divided(source, period_ps, moves_on);
        Some(())
    }

    fn net(&self, clock: &ClockConfig) -> Option<usize> {
        resolve_net_id(self.netlistdb, clock.net.as_deref()?)
    }

    /// The pin that drives a clock, as in [`ClockEdge::source`].
    fn source(&self, clock: &ClockConfig) -> Option<usize> {
        if clock.is_derived() {
            return AIG::net_driver_pin(self.netlistdb, self.net(clock)?);
        }
        let gpio = clock.gpio?;
        let named = (self.config.port_mapping.as_ref())
            .and_then(|ports| ports.inputs.get(&gpio.to_string()));
        let mut sources = self.edges.iter().map(|edge| edge.source);
        sources.find(|&pin| {
            let name = self.netlistdb.pinnames[pin].dbg_fmt_pin();
            let is_input = self.netlistdb.pin2cell[pin] == 0;
            is_input && (named == Some(&name) || parse_gpio_index(&name, "gpio_in") == Some(gpio))
        })
    }

    fn parent(&self, clock: &ClockConfig) -> Option<&ClockConfig> {
        let name = clock.derived_from.as_deref()?;
        self.list.iter().find(|c| c.name.as_deref() == Some(name))
    }

    /// `None` if a parent is missing, or if clocks are derived from each other.
    fn period_ps(&self, clock: &ClockConfig, depth: usize) -> Option<u64> {
        if !clock.is_derived() {
            return Some(clock.period_ps());
        }
        if depth > self.list.len() {
            return None;
        }
        let parent_ps = self.period_ps(self.parent(clock)?, depth + 1)?;
        Some(parent_ps * u64::from(clock.divide_by?))
    }
}

#[cfg(test)]
mod tests;
