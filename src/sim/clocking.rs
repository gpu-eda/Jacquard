// SPDX-License-Identifier: Apache-2.0
//! Which clocks a design's paths are timed against, from the testbench's config.

use crate::aig::{ClockEdge, DividerFlop, AIG};
use crate::path_timing::{ClockTree, Clocking};
use crate::sim::trace_signals::resolve_net_id;
use crate::sim::x_sources::input_gpio_index;
use crate::testbench::{ClockConfig, OverridesSdc, TestbenchConfig};
use crate::timing_report::ClockOverride;
use netlistdb::{Direction, GeneralHierName, GeneralPinName, NetlistDB};
pub use sdc::SdcClocks;
use sdc::{Comparison, Ours};
use std::collections::BTreeSet;

mod sdc;

/// The clocks that a run uses, once they're checked against the timing file's SDC.
pub struct Settled {
    pub clocking: Clocking,
    /// Where the user made them differ from the SDC.
    pub overrides: Vec<ClockOverride>,
}

/// Stop if nothing gives the period of a clock that comes from outside.
pub fn require_periods(config: &TestbenchConfig) -> Result<(), String> {
    let clocks = config.effective_clocks();
    let mut inputs = clocks.iter().filter(|clock| !clock.is_derived()).peekable();
    if inputs.peek().is_none() {
        return Err("the config's `clocks` has no clock that comes from outside".to_string());
    }
    match inputs.find(|clock| clock.period_ps.is_none()) {
        None => Ok(()),
        Some(clock) => Err(format!(
            "nothing gives the period of clock {}. Give it in the config or with `--clock-period`, \
             or use a timing file that has the SDC's clocks",
            clock.name.as_deref().unwrap_or("without a name")
        )),
    }
}

/// Work out how the design's clocks relate, from the netlist, the config, and the SDC's clocks
/// if the timing file has them. Fills in the periods that the config leaves out, and fails if
/// it disagrees with the SDC.
pub fn settle(
    aig: &AIG,
    netlistdb: &NetlistDB,
    config: &mut TestbenchConfig,
    sdc: Option<&SdcClocks>,
) -> Result<Settled, String> {
    let mut comparison = Comparison::new(sdc);
    let inputs = Clocks::new(aig, netlistdb, config);
    let mut periods = Vec::new();
    for (index, clock) in inputs.list.iter().enumerate() {
        let source = inputs.source(clock).filter(|_| !clock.is_derived());
        let Some(source) = source else { continue };
        if !inputs.is_used(source) && !sdc.is_some_and(|sdc| sdc.has(source)) {
            continue;
        }
        let settled_ps = comparison.check(&Ours {
            name: clock.name.as_deref().unwrap_or("without a name"),
            source,
            parent: None,
            period_ps: clock.period_ps,
            overrides_sdc: clock.overrides_sdc,
        })?;
        if let (None, Some(period_ps)) = (clock.period_ps, settled_ps) {
            clilog::info!(
                "Clock {:?}: period {period_ps} ps, from the SDC",
                clock.name
            );
            periods.push((index, period_ps));
        }
    }
    for (index, period_ps) in periods {
        config.fill_clock_period(index, period_ps);
    }
    require_periods(config)?;

    let clocks = Clocks::new(aig, netlistdb, config);
    let main_period_ps = config.system_clock_period_ps();
    let mut tree = ClockTree::new(main_period_ps);
    let missing: Vec<&ClockConfig> = (clocks.list.iter())
        .filter(|clock| clocks.add(&mut tree, clock).is_none())
        .collect();
    for clock in clocks.parents_first() {
        match clock {
            Divided::ByScheduler {
                clock,
                source,
                parent,
            } => {
                comparison.check(&Ours {
                    name: clock.name.as_deref().or(clock.net.as_deref()).unwrap_or(""),
                    source,
                    parent,
                    period_ps: clocks.period_ps(clock, 0),
                    overrides_sdc: clock.overrides_sdc,
                })?;
            }
            Divided::ByFlop { net, .. } => {
                if clocks
                    .add_divider(&mut tree, &clock, &mut comparison)?
                    .is_none()
                {
                    clilog::warn!(
                        "Divided clock {} comes from a clock that isn't in the config. Paths on \
                         it aren't checked for timing",
                        netlistdb.netnames[net].dbg_fmt_pin()
                    );
                }
            }
        }
    }
    if let Some(sdc) = sdc {
        clocks.leave_out_hold(&mut tree, sdc);
    }

    let lone_edge = clocks.edges.first().filter(|_| clocks.edges.len() == 1);
    let clocking = match lone_edge.map(|&edge| tree.relation(edge, edge)) {
        Some(None) => Clocking::One(main_period_ps),
        Some(Some(own)) if own.hold => Clocking::One(own.setup_ps),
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
    };
    Ok(Settled {
        clocking,
        overrides: comparison.overrides,
    })
}

/// Fails if a run without a config or an SDC has no `--clock-period`.
pub fn require_one_period(given_ps: Option<u64>) -> Result<(), String> {
    given_ps.map_or_else(
        || SdcClocks::default().shared_period().map(|_| ()),
        |_| Ok(()),
    )
}

/// Settle on one period for every path, for a run without a config: `sim` and `dump-paths`.
/// `given_ps` and `overrides_ps` are `--clock-period` and `--override-sdc-period`. Fails if they
/// disagree with the SDC's clocks.
pub fn settle_one_period(
    aig: &AIG,
    given_ps: Option<u64>,
    overrides_ps: Option<u64>,
    sdc: Option<&SdcClocks>,
) -> Result<Settled, String> {
    if !aig.derived_clocks.is_empty() {
        clilog::warn!(
            "The design divides its own clocks, but only `cosim` gives each clock its own period. \
             Every path is checked against one here, so violations can be false or missing"
        );
    }
    let no_clocks = SdcClocks::default();
    let sdc = sdc.unwrap_or(&no_clocks);
    let (period_ps, overrides) = match given_ps {
        Some(given_ps) => (given_ps, sdc.compare_one_period(given_ps, overrides_ps)?),
        None => (sdc.shared_period()?, Vec::new()),
    };
    Ok(Settled {
        clocking: Clocking::One(period_ps),
        overrides,
    })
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

/// A clock made from another one of the design.
enum Divided<'a> {
    ByScheduler {
        clock: &'a ClockConfig,
        source: usize,
        parent: Option<usize>,
    },
    ByFlop {
        net: usize,
        flop: DividerFlop,
        source: usize,
        /// The clock edge that the flop captures on.
        edge: ClockEdge,
    },
}

impl Divided<'_> {
    fn source(&self) -> usize {
        match *self {
            Self::ByScheduler { source, .. } | Self::ByFlop { source, .. } => source,
        }
    }

    fn parent(&self) -> Option<usize> {
        match *self {
            Self::ByScheduler { parent, .. } => parent,
            Self::ByFlop { edge, .. } => Some(edge.source),
        }
    }
}

struct Clocks<'a> {
    aig: &'a AIG,
    netlistdb: &'a NetlistDB,
    config: &'a TestbenchConfig,
    list: Vec<ClockConfig>,
    /// Every edge that a flop or RAM uses.
    edges: BTreeSet<ClockEdge>,
}

impl<'a> Clocks<'a> {
    fn new(aig: &'a AIG, netlistdb: &'a NetlistDB, config: &'a TestbenchConfig) -> Self {
        Self {
            aig,
            netlistdb,
            config,
            list: config.effective_clocks(),
            edges: aig.clock_edges.values().copied().collect(),
        }
    }

    /// Every divided clock that flops use, with each after the clock that it comes from.
    fn parents_first(&self) -> Vec<Divided<'_>> {
        let by_scheduler = self.list.iter().filter_map(|clock| {
            let by_flop = declared_divider(self.aig, self.netlistdb, clock).is_some();
            let source = self
                .source(clock)
                .filter(|_| clock.is_derived() && !by_flop)?;
            let parent = self.parent(clock).and_then(|parent| self.source(parent));
            self.is_used(source).then_some(Divided::ByScheduler {
                clock,
                source,
                parent,
            })
        });
        let by_flop = self.aig.derived_clocks.iter().filter_map(|(&net, &flop)| {
            let source = AIG::net_driver_pin(self.netlistdb, net)?;
            let edge = self.aig.clock_edge_of_cell(self.netlistdb, flop.cellid)?;
            Some(Divided::ByFlop {
                net,
                flop,
                source,
                edge,
            })
        });
        let mut waiting: Vec<_> = by_scheduler.chain(by_flop).collect();
        let mut ordered = Vec::new();
        while !waiting.is_empty() {
            let is_ready = |clock: &Divided| {
                let mut others = waiting.iter().map(Divided::source);
                !others.any(|other| Some(other) == clock.parent())
            };
            // Clocks that come from each other have no order.
            let next = waiting.iter().position(is_ready).unwrap_or(0);
            ordered.push(waiting.remove(next));
        }
        ordered
    }

    /// Hold needs the delays of a clock's tree, which the timing file has only for the clocks
    /// that its SDC propagates.
    fn leave_out_hold(&self, tree: &mut ClockTree, sdc: &SdcClocks) {
        if sdc.has_none() {
            clilog::warn!(
                "The timing file has no clocks, so it was made without an SDC. Its clocks can't \
                 be compared, and hold isn't checked, because clock tree delays aren't known"
            );
        }
        let sources: BTreeSet<usize> = self.edges.iter().map(|edge| edge.source).collect();
        for source in sources {
            if tree.period_ps(source).is_none() || sdc.knows_tree(source) {
                continue;
            }
            tree.leave_out_hold(source);
            if !sdc.has_none() {
                clilog::warn!(
                    "Hold isn't checked on clock {}: the SDC doesn't define or doesn't propagate \
                     it (`set_propagated_clock`), so its tree's delays aren't known",
                    self.netlistdb.pinnames[source].dbg_fmt_pin()
                );
            }
        }
    }

    fn add(&self, tree: &mut ClockTree, clock: &ClockConfig) -> Option<()> {
        if declared_divider(self.aig, self.netlistdb, clock).is_some() {
            // `add_divider` adds it.
            return Some(());
        }
        // If it's divided, the scheduler does that, and its phase may not match the design's
        // (Decision 0027). So nothing is known about paths to other clocks.
        tree.add_input(self.source(clock)?, self.period_ps(clock, 0)?);
        Some(())
    }

    /// Add a clock that a flop makes. `None` if its parent isn't in the tree.
    fn add_divider(
        &self,
        tree: &mut ClockTree,
        clock: &Divided,
        comparison: &mut Comparison,
    ) -> Result<Option<()>, String> {
        let &Divided::ByFlop {
            net,
            flop,
            source,
            edge,
        } = clock
        else {
            return Ok(None);
        };
        let Some(parent_ps) = tree.period_ps(edge.source) else {
            return Ok(None);
        };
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
        let halves = self.aig.divides_by_two(self.netlistdb, net, flop);
        // It changes at most once for each edge of its parent.
        let least_ps = 2 * parent_ps;
        let overrides_sdc = declared.and_then(|clock| clock.overrides_sdc);
        let known_ps = match (declared_ps, overrides_sdc) {
            (Some(period_ps), _) => Some(period_ps),
            (None, Some(OverridesSdc::Missing)) => Some(least_ps),
            (None, _) => halves.then_some(least_ps),
        };
        let net_name = self.netlistdb.netnames[net].dbg_fmt_pin();
        let settled_ps = comparison.check(&Ours {
            name: declared
                .and_then(|c| c.name.as_deref())
                .unwrap_or(&net_name),
            source,
            parent: Some(edge.source),
            period_ps: known_ps,
            overrides_sdc,
        })?;
        let period_ps = settled_ps.unwrap_or(least_ps);
        let origin = match (declared_ps, known_ps, settled_ps) {
            (Some(_), ..) => "from the config",
            _ if halves => "twice its parent's, because the flop only inverts itself",
            (None, None, Some(_)) => "from the SDC",
            _ => {
                "the least it can be. If it's longer, give its `divide_by` in the config, or \
                 timing reports may be false"
            }
        };
        clilog::info!(
            "Divided clock {} from flop {}: period {} ps, {}",
            net_name,
            self.netlistdb.cellnames[flop.cellid].dbg_fmt_hier(),
            period_ps,
            origin
        );
        tree.add_divided(source, period_ps, [edge; 2]);
        Ok(Some(()))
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
        let is_ours = |&pin: &usize| {
            let name = self.netlistdb.pinnames[pin].dbg_fmt_pin();
            self.netlistdb.pin2cell[pin] == 0
                && input_gpio_index(&name, self.config.port_mapping.as_ref()) == Some(gpio)
        };
        let mut used = self.edges.iter().map(|edge| edge.source);
        // A clock can also be used just to divide others, so then look at every input.
        let is_input = |&pin: &usize| self.netlistdb.pindirect[pin] == Direction::O;
        let mut inputs = self.netlistdb.cell2pin.iter_set(0).filter(is_input);
        used.find(is_ours).or_else(|| inputs.find(is_ours))
    }

    fn is_used(&self, source: usize) -> bool {
        self.edges.iter().any(|edge| edge.source == source)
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
        let is_by_flop = || declared_divider(self.aig, self.netlistdb, clock).is_some();
        let ratio = match clock.divide_by {
            None if is_by_flop() => return None,
            // The scheduler runs it like this too.
            None => 1,
            Some(ratio) => ratio.max(1),
        };
        Some(parent_ps * u64::from(ratio))
    }
}

#[cfg(test)]
mod tests;
