//! The clocks that a timing file's SDC has, and how the clocks that `cosim` runs compare
//! with them (Decision 0037).

use crate::aig::AIG;
use crate::path_timing::{find_pins, ir_cell_ids};
use crate::testbench::OverridesSdc;
use crate::timing_report::ClockOverride;
use netlistdb::NetlistDB;
use std::collections::{BTreeMap, BTreeSet};

/// Periods closer than this are the same, because a config has whole picoseconds.
const SAME_PS: f64 = 1.0;

/// The clocks of an SDC by the pin that drives them, as in [`crate::aig::ClockEdge::source`].
#[derive(Debug, Default)]
pub struct SdcClocks {
    by_source: BTreeMap<usize, Vec<SdcClock>>,
    /// Whether the timing file has any clock at all. It hasn't if it was made without an SDC.
    any: bool,
    periods: BTreeSet<u64>,
    /// Sources that aren't pins or ports of the netlist, with their clocks.
    not_in_netlist: Vec<String>,
}

#[derive(Debug)]
struct SdcClock {
    name: String,
    period_ps: f64,
    propagated: bool,
}

/// What the config, or else the netlist, says about a clock.
pub(super) struct Ours<'a> {
    pub name: &'a str,
    pub source: usize,
    /// The source of the clock that it's divided from, which has to be checked first.
    pub parent: Option<usize>,
    pub period_ps: Option<u64>,
    pub overrides_sdc: Option<OverridesSdc>,
}

/// Compares the clocks of a run with the SDC's, one at a time.
pub(super) struct Comparison<'a> {
    sdc: Option<&'a SdcClocks>,
    /// The SDC's period over ours, by source. A divided clock is compared by its ratio to its
    /// parent, so that rounding the parent's period or overriding it makes no difference.
    scales: BTreeMap<usize, f64>,
    pub overrides: Vec<ClockOverride>,
}

impl<'a> Comparison<'a> {
    pub fn new(sdc: Option<&'a SdcClocks>) -> Self {
        Self {
            // Without an SDC there's nothing to disagree with.
            sdc: sdc.filter(|sdc| !sdc.has_none()),
            scales: BTreeMap::new(),
            overrides: Vec::new(),
        }
    }

    /// The period to use for a clock, or why it can't be used. `None` if nothing says.
    pub fn check(&mut self, ours: &Ours) -> Result<Option<u64>, String> {
        let Some(sdc) = self.sdc else {
            return Ok(ours.period_ps);
        };
        let of_parent = ours.parent.and_then(|parent| self.scales.get(&parent));
        let scale = of_parent.copied().unwrap_or(1.0);
        let theirs_ps = sdc.compare(ours, scale)?;
        let from_sdc = || theirs_ps.map(|theirs| (theirs / scale).round() as u64);
        let period_ps = ours.period_ps.or_else(from_sdc);
        let own_scale = match (theirs_ps, period_ps) {
            (Some(theirs), Some(period_ps)) => theirs / period_ps as f64,
            _ => scale,
        };
        self.scales.insert(ours.source, own_scale);
        // An override that isn't needed is an error, so this one is.
        if let (Some(_), Some(period_ps)) = (ours.overrides_sdc, period_ps) {
            let theirs = match theirs_ps {
                Some(theirs) => format!("the SDC's {} ps", theirs.round()),
                None => "an SDC that doesn't define it".to_string(),
            };
            clilog::warn!(
                "Clock {} runs at {period_ps} ps, overriding {theirs}",
                ours.name
            );
            self.overrides.push(ClockOverride {
                clock: ours.name.to_string(),
                sdc_period_ps: theirs_ps.map(|theirs| theirs.round() as u64),
                period_ps,
            });
        }
        Ok(period_ps)
    }
}

impl SdcClocks {
    /// `None` if the timing file is too old to say.
    pub fn from_ir(aig: &AIG, netlistdb: &NetlistDB, ir: &timing_ir::TimingIR) -> Option<Self> {
        let version = ir.schema_version()?;
        if (version.major(), version.minor()) < (0, 4) {
            return None;
        }
        let mut found = Self::default();
        // Working this out is slow on a large design, and clocks on ports don't need it.
        let mut cells = None;
        for clock in ir.clocks().iter().flatten() {
            found.any = true;
            let name = clock.name().unwrap_or_default();
            let mut is_used = false;
            for full_name in clock.sources().iter().flatten() {
                // A port has no '/', and belongs to cell 0.
                let (cell, pin) = match full_name.rsplit_once('/') {
                    Some((cell, pin)) => {
                        let cells = cells.get_or_insert_with(|| ir_cell_ids(netlistdb, ir));
                        (cells.get(cell).copied(), pin)
                    }
                    None => (Some(0), full_name),
                };
                let pins = cell.into_iter().flat_map(|c| find_pins(netlistdb, c, pin));
                let pins: Vec<usize> = pins.collect();
                if pins.is_empty() {
                    found.not_in_netlist.push(format!("{full_name} ({name})"));
                }
                for pin in pins {
                    let on_path = aig.clock_path_sources.get(&pin).copied();
                    is_used |= on_path.is_some();
                    // A port may only be used to divide other clocks.
                    let is_port = netlistdb.pin2cell[pin] == 0;
                    let Some(source) = on_path.or(is_port.then_some(pin)) else {
                        continue;
                    };
                    found.by_source.entry(source).or_default().push(SdcClock {
                        name: name.to_string(),
                        period_ps: clock.period(),
                        propagated: clock.propagated(),
                    });
                }
            }
            if is_used {
                found.periods.insert(clock.period().round() as u64);
            } else {
                clilog::info!("No flop uses clock {name} of the SDC");
            }
        }
        Some(found)
    }

    fn at(&self, source: usize) -> &[SdcClock] {
        self.by_source.get(&source).map_or(&[], Vec::as_slice)
    }

    /// Whether the timing file was made without an SDC.
    pub(super) fn has_none(&self) -> bool {
        !self.any
    }

    /// Whether the clock arrivals include the clock's tree, which hold checks need.
    pub(super) fn knows_tree(&self, source: usize) -> bool {
        let clocks = self.at(source);
        !clocks.is_empty() && clocks.iter().all(|clock| clock.propagated)
    }

    /// The different periods, in whole picoseconds, of the clocks that flops use.
    pub fn periods(&self) -> &BTreeSet<u64> {
        &self.periods
    }

    pub(super) fn has(&self, source: usize) -> bool {
        self.by_source.contains_key(&source)
    }

    /// The SDC's period for a clock, `None` if it may leave the clock out, or how the two
    /// disagree. `scale` is the parent's.
    fn compare(&self, ours: &Ours, scale: f64) -> Result<Option<f64>, String> {
        let name = ours.name;
        let theirs = self.at(ours.source);
        let Some(first) = theirs.first() else {
            return match ours.overrides_sdc {
                Some(OverridesSdc::Missing) => Ok(None),
                Some(OverridesSdc::Period { period_ps }) => Err(format!(
                    "clock {name} overrides a period of {period_ps} ps, but the timing file's SDC \
                     doesn't define the clock"
                )),
                None => Err(format!(
                    "flops use clock {name}, but the timing file's SDC doesn't define it. Add it \
                     to the SDC and convert again. To run without it, and without checking hold \
                     on it, give the clock an entry with `\"overrides_sdc\": \"missing\"` in the \
                     config's `clocks`{}",
                    self.not_found()
                )),
            };
        };
        let described = theirs
            .iter()
            .map(|clock| format!("{} ps ({})", clock.period_ps.round(), clock.name))
            .collect::<Vec<_>>()
            .join(" and ");
        let find = |period_ps: f64| {
            let mut periods = theirs.iter().map(|clock| clock.period_ps);
            periods.find(|&theirs| same(theirs, period_ps))
        };
        let expected = match ours.overrides_sdc {
            Some(OverridesSdc::Missing) => {
                return Err(format!(
                    "clock {name} has `\"overrides_sdc\": \"missing\"`, but the timing file's SDC \
                     defines it: {described}. Remove the override"
                ))
            }
            Some(OverridesSdc::Period { period_ps }) => Some(period_ps),
            None => None,
        };
        let Some(period_ps) = ours.period_ps else {
            if let Some(expected) = expected {
                return Err(format!(
                    "clock {name} overrides the SDC's period of {expected} ps, but the config \
                     gives no other"
                ));
            }
            if theirs.iter().all(|c| same(c.period_ps, first.period_ps)) {
                return Ok(Some(first.period_ps));
            }
            return Err(format!(
                "the timing file's SDC gives clock {name} several periods: {described}. Give the \
                 one to use in the config"
            ));
        };
        let wanted = period_ps as f64 * scale;
        match (find(wanted), expected) {
            (Some(theirs), None) => Ok(Some(theirs)),
            (Some(_), Some(expected)) => Err(format!(
                "clock {name} overrides the SDC's period of {expected} ps, but it agrees with \
                 the SDC: {described}. Remove the override"
            )),
            (None, Some(expected)) => find(expected as f64).map(Some).ok_or_else(|| {
                format!(
                    "clock {name} overrides a period of {expected} ps, but the timing file's SDC \
                     now has {described}. Check which is right"
                )
            }),
            (None, None) => {
                let theirs = first.period_ps.round();
                Err(format!(
                    "clock {name} would run at {} ps, but the timing file's SDC has {described}. \
                     Change one of them. If it's meant to differ, add `\"overrides_sdc\": {{ \
                     \"period_ps\": {theirs} }}` to the clock's entry in the config's `clocks`, or \
                     `--override-sdc-period {theirs}` if the period comes from `--clock-period`",
                    wanted.round()
                ))
            }
        }
    }

    /// Names the SDC's clocks that are on no pin of the netlist, for an error.
    fn not_found(&self) -> String {
        if self.not_in_netlist.is_empty() {
            return String::new();
        }
        format!(
            ". The SDC has clocks on pins that the netlist doesn't have, maybe because they're on \
             a module instead of a cell: {}",
            self.not_in_netlist.join(", ")
        )
    }
}

fn same(a: f64, b: f64) -> bool {
    (a - b).abs() < SAME_PS
}
