// SPDX-License-Identifier: Apache-2.0
//! Which clocks a design's paths are timed against, from the testbench's config.

use crate::aig::{ClockEdge, DividerFlop, AIG};
use crate::path_timing::{ClockTree, Clocking};
use crate::sim::trace_signals::resolve_net_id;
use crate::sim::x_sources::input_gpio_index;
use crate::testbench::{ClockConfig, TestbenchConfig};
use netlistdb::{GeneralHierName, GeneralPinName, NetlistDB};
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
    let missing: Vec<&ClockConfig> = (clocks.list.iter())
        .filter(|clock| clocks.add(&mut tree, clock).is_none())
        .collect();
    clocks.add_divided(&mut tree);
    match edges.first() {
        Some(&edge) if edges.len() == 1 => {
            let own = tree.relation(edge, edge).map(|own| own.setup_ps);
            Clocking::One(own.unwrap_or(main_period_ps))
        }
        _ => {
            for clock in missing {
                clilog::warn!(
                    "Clock {:?} of the config wasn't found in the design, or isn't complete. \
                     Paths on it aren't checked for timing",
                    clock.name
                );
            }
            Clocking::Several(tree)
        }
    }
}

/// The flop that makes a derived clock of the config, if one does.
pub(crate) fn declared_divider(
    aig: &AIG,
    netlistdb: &NetlistDB,
    clock: &ClockConfig,
) -> Option<usize> {
    let net = resolve_net_id(netlistdb, clock.net.as_deref()?)?;
    aig.declared_dividers.get(&net).copied()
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
        if declared_divider(self.aig, self.netlistdb, clock).is_some() {
            // `add_divided` adds it.
            return Some(());
        }
        // If it's divided, the scheduler does that, and its phase may not match the design's
        // (Decision 0027). So nothing is known about paths to other clocks.
        tree.add_input(self.source(clock)?, self.period_ps(clock, 0)?);
        Some(())
    }

    /// Add the clocks that flops make.
    fn add_divided(&self, tree: &mut ClockTree) {
        for (&net, &flop) in &self.aig.derived_clocks {
            if self.add_divider(tree, net, flop).is_none() {
                clilog::warn!(
                    "Divided clock {} comes from a clock that isn't in the config. Paths on \
                     it aren't checked for timing",
                    self.netlistdb.netnames[net].dbg_fmt_pin()
                );
            }
        }
    }

    /// `None` if its parent isn't in the tree.
    fn add_divider(&self, tree: &mut ClockTree, net: usize, flop: DividerFlop) -> Option<()> {
        let source = AIG::net_driver_pin(self.netlistdb, net)?;
        let edge = (self.aig).clock_edge_of_cell(self.netlistdb, flop.cellid)?;
        let parent_ps = tree.period_ps(edge.source)?;
        let is_declared = |clock: &&ClockConfig| {
            declared_divider(self.aig, self.netlistdb, clock) == Some(flop.cellid)
        };
        let declared = self.list.iter().find(is_declared);
        let declared_ps = declared.and_then(|clock| self.period_ps(clock, 0));
        if let (Some(clock), None) = (declared, declared_ps) {
            clilog::warn!(
                "Clock {:?} of the config has no `divide_by`, or its `derived_from` ({:?}) isn't \
                 the name of another clock there, so its period is ignored",
                clock.name,
                clock.derived_from
            );
        }
        // It changes at most once for each edge of its parent.
        let period_ps = declared_ps.unwrap_or(2 * parent_ps);
        let origin = match (
            declared_ps,
            self.aig.divides_by_two(self.netlistdb, net, flop),
        ) {
            (Some(_), _) => "from the config",
            (None, true) => "twice its parent's, because the flop only inverts itself",
            (None, false) => {
                "the least it can be. If it's longer, give its `divide_by` in the config, or \
                 timing reports may be false"
            }
        };
        clilog::info!(
            "Divided clock {} from flop {}: period {} ps, {}",
            self.netlistdb.netnames[net].dbg_fmt_pin(),
            self.netlistdb.cellnames[flop.cellid].dbg_fmt_hier(),
            period_ps,
            origin
        );
        tree.add_divided(source, period_ps, [edge; 2]);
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
        let mut sources = self.edges.iter().map(|edge| edge.source);
        sources.find(|&pin| {
            let name = self.netlistdb.pinnames[pin].dbg_fmt_pin();
            let is_input = self.netlistdb.pin2cell[pin] == 0;
            is_input && input_gpio_index(&name, self.config.port_mapping.as_ref()) == Some(gpio)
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
