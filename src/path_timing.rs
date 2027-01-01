// SPDX-License-Identifier: Apache-2.0
//! Static path delays, computed once on the host (Decision 0031).
//!
//! Walks the netlist from every flop and RAM output to find the earliest and
//! latest arrival at each pin, then checks each flop's setup and hold. The GPU
//! kernels only need to know which flops fail ([`PathTiming::violation_masks`]),
//! and report one when it captures a new value.
//!
//! The walk uses netlist pins, not AIG pins. The AIG folds buffers and
//! inverters into the pin that drives them, so it can't tell a branch with hold
//! buffers from one without.
//!
//! Rising and falling edges have their own arrivals (Decision 0032). An arc's
//! sense says which input edge causes which output edge. An arc without one lets
//! either cause either, so a check can be pessimistic but doesn't miss a failure
//! for that reason.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use cell_model_ir::ArcSense;
use indexmap::IndexMap;
use netlistdb::{Direction, GeneralHierName, NetlistDB};

use crate::aig::AIG;
use crate::liberty_parser::{CellTiming, TimingLibrary};
use crate::timing_report::ViolationKind;

mod clocks;
mod trace;
mod value_check;
pub use clocks::{ClockTree, Clocking, Relation, TimedEdge};
use trace::Tracer;
pub use trace::{PathStep, TracedPath, WorstPaths};
use value_check::Cones;
pub use value_check::{States, Ticks, ValueCheck};

/// Femtoseconds per picosecond. The walk adds up femtoseconds, because rounding
/// every delay on a long path to a picosecond could hide a failure.
const FS_PER_PS: i64 = 1000;

fn fs(ps: f64) -> i64 {
    (ps * FS_PER_PS as f64).round() as i64
}

/// To the nearest picosecond.
fn to_ps(fs: i64) -> i64 {
    (fs + FS_PER_PS / 2).div_euclid(FS_PER_PS)
}

/// A range of times in femtoseconds: a delay, or an arrival after the clock edge.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Span {
    earliest: i64,
    latest: i64,
}

impl Span {
    fn new(earliest: i64, latest: i64) -> Self {
        Self { earliest, latest }
    }

    fn after(self, delay: Span) -> Self {
        Self::new(self.earliest + delay.earliest, self.latest + delay.latest)
    }

    fn union(self, other: Span) -> Self {
        Self::new(
            self.earliest.min(other.earliest),
            self.latest.max(other.latest),
        )
    }
}

/// One value for a rising edge and one for a falling edge.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Edges<T> {
    rise: T,
    fall: T,
}

impl<T: Copy> Edges<T> {
    fn both(value: T) -> Self {
        Self {
            rise: value,
            fall: value,
        }
    }

    fn zip<U: Copy, V>(self, other: Edges<U>, f: impl Fn(T, U) -> V) -> Edges<V> {
        Edges {
            rise: f(self.rise, other.rise),
            fall: f(self.fall, other.fall),
        }
    }

    fn swapped(self) -> Self {
        Self {
            rise: self.fall,
            fall: self.rise,
        }
    }
}

impl<T: Copy + Default> Edges<T> {
    /// Values from a source that may lack one edge, which then takes the other's.
    fn known(rise: Option<T>, fall: Option<T>) -> Self {
        Self {
            rise: rise.or(fall).unwrap_or_default(),
            fall: fall.or(rise).unwrap_or_default(),
        }
    }
}

/// When a pin can rise and fall. `None` if no clocked path makes that edge.
type Arrival = Edges<Option<Span>>;

fn either(a: Option<Span>, b: Option<Span>) -> Option<Span> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.union(b)),
        (one, other) => one.or(other),
    }
}

#[derive(Debug, Clone, Copy)]
struct Arc {
    from_pin: usize,
    /// By output edge.
    delay: Edges<Span>,
    sense: ArcSense,
}

impl Arc {
    /// The output edges that the input's edges cause.
    fn carry(&self, input: Arrival) -> Arrival {
        let cause = match self.sense {
            ArcSense::Positive => input,
            ArcSense::Negative => input.swapped(),
            ArcSense::Either => Edges::both(either(input.rise, input.fall)),
        };
        cause.zip(self.delay, |at, delay| Some(at?.after(delay)))
    }
}

fn merge(a: Arrival, b: Arrival) -> Arrival {
    a.zip(b, either)
}

/// The arrival at a pin that these arcs decide. The static walk and the value check
/// share it, because the check is only right if both follow paths the same way.
fn arrival_through(arcs: &[Arc], arrival: &[Arrival]) -> Arrival {
    arcs.iter()
        .map(|arc| arc.carry(arrival[arc.from_pin]))
        .fold(Arrival::default(), merge)
}

#[derive(Debug, Clone, Copy)]
struct SetupHold {
    data_pin: usize,
    clock_pin: usize,
    /// By data edge, in femtoseconds.
    setup: Edges<i64>,
    hold: Edges<i64>,
}

/// Setup and hold times as they're read, one data edge at a time.
#[derive(Default)]
struct CheckTimes {
    setup: Edges<Option<i64>>,
    hold: Edges<Option<i64>>,
}

impl CheckTimes {
    fn build(self, data_pin: usize, clock_pin: usize) -> SetupHold {
        SetupHold {
            data_pin,
            clock_pin,
            setup: Edges::known(self.setup.rise, self.setup.fall),
            hold: Edges::known(self.hold.rise, self.hold.fall),
        }
    }
}

/// The delays of a design, by netlist pin.
struct DelayTables {
    /// For each output pin, the arcs that reach it through its cell.
    arcs: Vec<Vec<Arc>>,
    /// For each load pin, the wire delay from its driver.
    wires: Vec<Edges<Span>>,
    /// Clock arrival at a clock pin. Empty if the source doesn't have any.
    clock_arrivals: HashMap<usize, Span>,
    /// Setup and hold checks, by cell.
    checks: HashMap<usize, Vec<SetupHold>>,
}

impl DelayTables {
    /// 0 if the source of delays doesn't have one.
    fn clock_arrival(&self, clock_pin: usize) -> Span {
        let arrival = self.clock_arrivals.get(&clock_pin);
        arrival.copied().unwrap_or_default()
    }

    fn new(netlistdb: &NetlistDB) -> Self {
        Self {
            arcs: vec![Vec::new(); netlistdb.num_pins],
            wires: vec![Edges::default(); netlistdb.num_pins],
            clock_arrivals: HashMap::new(),
            checks: HashMap::new(),
        }
    }

    /// Add a cell's timing from a library. False if the library lacks the cell.
    fn add_library_cell(
        &mut self,
        netlistdb: &NetlistDB,
        cell: usize,
        library: &TimingLibrary,
        sequential: bool,
    ) -> bool {
        let Some(timing) = library.get_cell(netlistdb.celltypes[cell].as_str()) else {
            return false;
        };
        let checks = library_checks(netlistdb, cell, timing);
        if !checks.is_empty() {
            self.checks.insert(cell, checks);
        }
        for (name, pin) in &timing.pins {
            for to in find_pins(netlistdb, cell, name) {
                for arc in &pin.timing_arcs {
                    let is_delay = match arc.timing_type.as_deref() {
                        None
                        | Some(
                            "combinational" | "combinational_rise" | "combinational_fall"
                            | "three_state_enable",
                        ) => !sequential,
                        Some("rising_edge" | "falling_edge") => sequential,
                        _ => false,
                    };
                    if !is_delay {
                        continue;
                    }
                    let edge =
                        |ps: Option<u64>| ps.map(|ps| Span::new(fs(ps as f64), fs(ps as f64)));
                    let delay = Edges::known(edge(arc.cell_rise_ps), edge(arc.cell_fall_ps));
                    // Liberty allows several pins in one `related_pin`.
                    for related in arc.related_pin.split_whitespace() {
                        for from_pin in find_pins(netlistdb, cell, related) {
                            self.arcs[to].push(Arc {
                                from_pin,
                                delay,
                                sense: arc.sense,
                            });
                        }
                    }
                }
            }
        }
        true
    }
}

fn library_checks(netlistdb: &NetlistDB, cell: usize, timing: &CellTiming) -> Vec<SetupHold> {
    let mut checks: BTreeMap<(usize, usize), CheckTimes> = BTreeMap::new();
    for (name, pin) in &timing.pins {
        for arc in &pin.timing_arcs {
            let is_setup = match arc.timing_type.as_deref() {
                Some("setup_rising" | "setup_falling") => true,
                Some("hold_rising" | "hold_falling") => false,
                _ => continue,
            };
            let time = |ps: Option<u64>| ps.map(|ps| fs(ps as f64));
            let times = Edges {
                rise: time(arc.rise_constraint_ps),
                fall: time(arc.fall_constraint_ps),
            };
            for data_pin in find_pins(netlistdb, cell, name) {
                for clock_pin in find_pins(netlistdb, cell, &arc.related_pin) {
                    let entry = checks.entry((data_pin, clock_pin)).or_default();
                    let slot = if is_setup {
                        &mut entry.setup
                    } else {
                        &mut entry.hold
                    };
                    *slot = slot.zip(times, Option::max);
                }
            }
        }
    }
    checks
        .into_iter()
        .map(|((data, clock), times)| times.build(data, clock))
        .collect()
}

/// The pins of `cell` called `name`: one for `D` or `A[3]`, or every bit of a
/// bus given by its bare name.
pub(crate) fn find_pins<'a>(
    netlistdb: &'a NetlistDB,
    cell: usize,
    name: &'a str,
) -> impl Iterator<Item = usize> + 'a {
    let (base, bit) = match name.strip_suffix(']').and_then(|n| n.rsplit_once('[')) {
        Some((base, bit)) => (base, bit.parse::<isize>().ok()),
        None => (name, None),
    };
    netlistdb.cell2pin.iter_set(cell).filter(move |&pin| {
        let (_, pin_name, pin_bit) = &netlistdb.pinnames[pin];
        pin_name.as_str() == base && (bit.is_none() || *pin_bit == bit)
    })
}

/// What decides each pin's arrival.
struct Fanin<'a> {
    netlistdb: &'a NetlistDB,
    tables: DelayTables,
    sequential: Vec<bool>,
    /// The first driver of each net, and the rest where there are several.
    driver: Vec<usize>,
    other_drivers: HashMap<usize, Vec<usize>>,
}

impl<'a> Fanin<'a> {
    fn new(netlistdb: &'a NetlistDB, tables: DelayTables, sequential: Vec<bool>) -> Self {
        let mut driver = vec![usize::MAX; netlistdb.num_nets];
        let mut other_drivers: HashMap<usize, Vec<usize>> = HashMap::new();
        for pin in 0..netlistdb.num_pins {
            if netlistdb.pindirect[pin] == Direction::O {
                let net = netlistdb.pin2net[pin];
                if driver[net] == usize::MAX {
                    driver[net] = pin;
                } else {
                    other_drivers.entry(net).or_default().push(pin);
                }
            }
        }
        Self {
            netlistdb,
            tables,
            sequential,
            driver,
            other_drivers,
        }
    }

    /// Whether the pin is a flop's or a RAM's output, where paths start.
    fn is_launch(&self, pin: usize) -> bool {
        let cell = self.netlistdb.pin2cell[pin];
        self.netlistdb.pindirect[pin] == Direction::O && cell != 0 && self.sequential[cell]
    }

    /// The arcs from a flop's or RAM's clock to one of its outputs. Arcs from set and
    /// reset pins aren't launches.
    fn launch_arcs(&self, pin: usize) -> impl Iterator<Item = &Arc> {
        let cell = self.netlistdb.pin2cell[pin];
        let checks = self.tables.checks.get(&cell).map_or(&[][..], Vec::as_slice);
        let is_clock = |pin| checks.is_empty() || checks.iter().any(|c| c.clock_pin == pin);
        (self.tables.arcs[pin].iter()).filter(move |arc| is_clock(arc.from_pin))
    }

    /// When a flop or RAM output changes: the clock's arrival plus clock-to-Q. Only
    /// counts the clock pins that `from` accepts.
    fn launch(&self, pin: usize, from: impl Fn(usize) -> bool) -> Arrival {
        self.launch_arcs(pin)
            .filter(|arc| from(arc.from_pin))
            .map(|arc| {
                let clock = Edges::both(self.tables.clock_arrival(arc.from_pin));
                clock.zip(arc.delay, |clock, delay| Some(clock.after(delay)))
            })
            .fold(Arrival::default(), merge)
    }

    /// The arrivals at every pin of what one clock edge launches. `order` is [`Walk::order`].
    fn arrivals_from(&self, order: &[usize], from: impl Fn(usize) -> bool) -> Vec<Arrival> {
        let mut arrival = vec![Arrival::default(); order.len()];
        let mut arcs = Vec::new();
        for &pin in order {
            arrival[pin] = if self.is_launch(pin) {
                self.launch(pin, &from)
            } else {
                self.arcs(pin, &mut arcs);
                arrival_through(&arcs, &arrival)
            };
        }
        arrival
    }

    /// The arcs that decide a pin's arrival. For a load pin they are its wires.
    fn arcs(&self, pin: usize, out: &mut Vec<Arc>) {
        out.clear();
        if self.netlistdb.pindirect[pin] == Direction::O {
            let cell = self.netlistdb.pin2cell[pin];
            if cell != 0 && !self.sequential[cell] {
                out.extend_from_slice(&self.tables.arcs[pin]);
            }
        } else {
            let net = self.netlistdb.pin2net[pin];
            let others = self.other_drivers.get(&net).map_or(&[][..], Vec::as_slice);
            let drivers = std::iter::once(&self.driver[net]).chain(others);
            out.extend(drivers.filter(|&&d| d != usize::MAX).map(|&from_pin| Arc {
                from_pin,
                delay: self.tables.wires[pin],
                sense: ArcSense::Positive,
            }));
        }
    }
}

/// The arrivals at every pin.
struct Walk {
    arrival: Vec<Arrival>,
    /// Every pin, after the pins that decide it.
    order: Vec<usize>,
}

/// Work out the arrivals at every pin. Paths from primary inputs don't count,
/// because nothing says when an input changes.
fn propagate(fanin: &Fanin) -> Walk {
    let netlistdb = fanin.netlistdb;
    #[derive(Clone, Copy, PartialEq)]
    enum Mark {
        New,
        Open,
        Done,
    }
    let mut mark = vec![Mark::New; netlistdb.num_pins];
    let mut arrival = vec![Arrival::default(); netlistdb.num_pins];
    let mut order = Vec::with_capacity(netlistdb.num_pins);
    let mut loops = 0usize;
    let mut arcs = Vec::new();
    let mut stack: Vec<usize> = Vec::new();
    for root in 0..netlistdb.num_pins {
        stack.push(root);
        while let Some(&pin) = stack.last() {
            if mark[pin] == Mark::Done {
                stack.pop();
                continue;
            }
            if fanin.is_launch(pin) {
                arrival[pin] = fanin.launch(pin, |_| true);
                mark[pin] = Mark::Done;
                order.push(pin);
                stack.pop();
                continue;
            }
            fanin.arcs(pin, &mut arcs);
            if mark[pin] == Mark::New {
                mark[pin] = Mark::Open;
                for arc in &arcs {
                    match mark[arc.from_pin] {
                        Mark::New => stack.push(arc.from_pin),
                        Mark::Open => loops += 1,
                        Mark::Done => {}
                    }
                }
            } else {
                arrival[pin] = arrival_through(&arcs, &arrival);
                mark[pin] = Mark::Done;
                order.push(pin);
                stack.pop();
            }
        }
    }
    if loops > 0 {
        clilog::warn!(
            "Path timing: {loops} combinational loops in the netlist were cut; \
             paths around them aren't timed"
        );
    }
    Walk { arrival, order }
}

/// One check at a flop. `slack_ps` is negative if it fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EndpointCheck {
    /// Data arrival, measured from this flop's own clock arrival.
    pub arrival_ps: i64,
    /// The setup or hold time.
    pub constraint_ps: i64,
    pub slack_ps: i64,
}

impl SetupHold {
    /// The worst setup and hold for data that arrives when `data` says. There's no hold if
    /// the clocks never come together.
    fn check(
        &self,
        data: Arrival,
        clock: Span,
        clocks: Relation,
    ) -> (Option<EndpointCheck>, Option<EndpointCheck>) {
        let time_ps = clocks.setup_ps as i64;
        let (mut worst_setup, mut worst_hold) = (None, None);
        for (data, setup, hold) in [
            (data.rise, self.setup.rise, self.hold.rise),
            (data.fall, self.setup.fall, self.hold.fall),
        ] {
            let Some(data) = data else { continue };
            // Round the slack down, so that a failure stays one, and make
            // the arrival agree with it.
            let latest = data.latest - clock.earliest;
            let slack = time_ps * FS_PER_PS - latest - setup;
            let (slack_ps, setup_ps) = (slack.div_euclid(FS_PER_PS), to_ps(setup));
            keep_worst(
                &mut worst_setup,
                EndpointCheck {
                    arrival_ps: time_ps - setup_ps - slack_ps,
                    constraint_ps: setup_ps,
                    slack_ps,
                },
            );
            if !clocks.hold {
                continue;
            }
            let slack = data.earliest - clock.latest - hold;
            let (slack_ps, hold_ps) = (slack.div_euclid(FS_PER_PS), to_ps(hold));
            keep_worst(
                &mut worst_hold,
                EndpointCheck {
                    arrival_ps: slack_ps + hold_ps,
                    constraint_ps: hold_ps,
                    slack_ps,
                },
            );
        }
        (worst_setup, worst_hold)
    }
}

/// A flop's worst setup and hold checks, over both data edges. `None` if no clocked path reaches it.
#[derive(Debug, Clone)]
pub struct FlopTiming {
    /// The flop's cell in the netlist.
    pub cell: usize,
    /// The flop's hierarchical name.
    pub name: String,
    /// Where its captured value is in the simulation state.
    pub state_pos: u32,
    pub setup: Option<EndpointCheck>,
    pub hold: Option<EndpointCheck>,
    /// The most time that any path to it has.
    pub longest_ps: u64,
}

impl FlopTiming {
    fn fails(&self) -> bool {
        fails(&self.setup) || fails(&self.hold)
    }

    fn check(&self, kind: ViolationKind) -> Option<EndpointCheck> {
        match kind {
            ViolationKind::Setup => self.setup,
            ViolationKind::Hold => self.hold,
        }
    }

    /// The name used in violation messages and reports.
    pub fn site(&self) -> String {
        let (word, bit) = (self.state_pos / 32, self.state_pos % 32);
        format!("{}[bit {bit}] [word={word}]", self.name)
    }
}

fn fails(check: &Option<EndpointCheck>) -> bool {
    check.is_some_and(|c| c.slack_ps < 0)
}

/// Every arrival and check of a design.
#[derive(Debug, Clone, Default)]
pub struct PathTiming {
    /// The main clock's period.
    pub clock_period_ps: u64,
    /// Flops by state word, in bit order.
    flops: BTreeMap<u32, Vec<FlopTiming>>,
    /// Latest arrival at each netlist pin, 0 if no clocked path reaches it.
    latest: Vec<u64>,
    /// The logic in front of the failing flops, to check reports against.
    cones: Cones,
}

/// What one clock edge launches.
struct Launch {
    edge: TimedEdge,
    /// At each pin. `None` if no other edge launches anything, so it's the whole [`Walk`]'s.
    arrival: Option<Vec<Arrival>>,
}

/// The design's arrivals and slacks, before anything runs. [`PathTiming`] is made from it, for a
/// simulation's reports.
pub struct StaticTiming<'a> {
    aig: &'a AIG,
    input_map: &'a IndexMap<usize, u32>,
    clocking: Clocking,
    fanin: Fanin<'a>,
    walk: Walk,
    /// In order of their edges.
    launches: Vec<Launch>,
    flops: Vec<FlopTiming>,
}

fn edge_of(aig: &AIG, clocking: &Clocking, clock_pin: usize) -> TimedEdge {
    clocking.timed_edge(aig.clock_edges.get(&clock_pin).copied())
}

impl<'a> StaticTiming<'a> {
    /// Timing from per-cell-type library delays, before layout.
    pub fn from_library(
        aig: &'a AIG,
        netlistdb: &'a NetlistDB,
        input_map: &'a IndexMap<usize, u32>,
        library: &TimingLibrary,
        clocking: impl Into<Clocking>,
    ) -> Self {
        let mut tables = DelayTables::new(netlistdb);
        for cell in 1..netlistdb.num_cells {
            tables.add_library_cell(netlistdb, cell, library, is_sequential(aig, cell));
        }
        handle_untimed(&mut tables, netlistdb, aig);
        Self::new(aig, netlistdb, input_map, tables, clocking.into())
    }

    /// Timing from a timing-IR document, at one corner. Cells that the document
    /// doesn't cover take their delays from `fallback`.
    pub fn from_ir(
        aig: &'a AIG,
        netlistdb: &'a NetlistDB,
        input_map: &'a IndexMap<usize, u32>,
        ir: &timing_ir::TimingIR<'_>,
        clocking: impl Into<Clocking>,
        corner_index: u32,
        fallback: Option<&TimingLibrary>,
    ) -> Self {
        let mut tables = DelayTables::new(netlistdb);
        let cells = ir_cell_ids(netlistdb, ir);
        let span = |values| ir_corner(values, corner_index);
        let mut covered = vec![false; netlistdb.num_cells];

        let mut check_times: BTreeMap<(usize, usize, usize), CheckTimes> = BTreeMap::new();
        for check in ir.setup_hold_checks().iter().flatten() {
            let Some(&cell) = check.cell_instance().and_then(|c| cells.get(c)) else {
                continue;
            };
            let (Some(data), Some(clock)) = (check.d_pin(), check.clk_pin()) else {
                continue;
            };
            let worst = |values| span(values).map(|s: Span| s.latest);
            let (setup, hold) = (worst(check.setup()), worst(check.hold()));
            for data_pin in find_pins(netlistdb, cell, data) {
                for clock_pin in find_pins(netlistdb, cell, clock) {
                    let times = check_times.entry((cell, data_pin, clock_pin)).or_default();
                    // The record's edge is the data edge.
                    let (on_setup, on_hold) = match check.edge() {
                        timing_ir::CheckEdge::Negedge => {
                            (&mut times.setup.fall, &mut times.hold.fall)
                        }
                        _ => (&mut times.setup.rise, &mut times.hold.rise),
                    };
                    *on_setup = (*on_setup).max(setup);
                    *on_hold = (*on_hold).max(hold);
                }
            }
        }
        for ((cell, data_pin, clock_pin), times) in check_times {
            let checks = tables.checks.entry(cell).or_default();
            checks.push(times.build(data_pin, clock_pin));
        }
        for arc in ir.timing_arcs().iter().flatten() {
            let Some(&cell) = arc.cell_instance().and_then(|c| cells.get(c)) else {
                continue;
            };
            let (Some(from), Some(to)) = (arc.driver_pin(), arc.load_pin()) else {
                continue;
            };
            let delay = Edges::known(span(arc.rise_delay()), span(arc.fall_delay()));
            let sense = match arc.sense() {
                timing_ir::ArcSense::Positive => ArcSense::Positive,
                timing_ir::ArcSense::Negative => ArcSense::Negative,
                _ => ArcSense::Either,
            };
            for to_pin in find_pins(netlistdb, cell, to) {
                for from_pin in find_pins(netlistdb, cell, from) {
                    tables.arcs[to_pin].push(Arc {
                        from_pin,
                        delay,
                        sense,
                    });
                    covered[cell] = true;
                }
            }
        }
        for wire in ir.interconnect_delays().iter().flatten() {
            // Wires to a top-level port have no '/', and belong to cell 0.
            let Some(to) = wire.to_pin() else { continue };
            let (cell, name) = match to.rsplit_once('/') {
                Some((cell, name)) => (cells.get(cell).copied(), name),
                None => (Some(0), to),
            };
            let (Some(cell), Some(delay)) = (cell, span(wire.delay())) else {
                continue;
            };
            let delay = Edges {
                rise: span(wire.rise_delay()).unwrap_or(delay),
                fall: span(wire.fall_delay()).unwrap_or(delay),
            };
            for pin in find_pins(netlistdb, cell, name) {
                // A net with several drivers has a record for each.
                let wire = &mut tables.wires[pin];
                *wire = if *wire == Edges::default() {
                    delay
                } else {
                    wire.zip(delay, Span::union)
                };
            }
        }
        for record in ir.clock_arrivals().iter().flatten() {
            let Some(&cell) = record.cell_instance().and_then(|c| cells.get(c)) else {
                continue;
            };
            let (Some(clock), Some(arrival)) = (record.clk_pin(), span(record.arrival())) else {
                continue;
            };
            for pin in find_pins(netlistdb, cell, clock) {
                tables.clock_arrivals.insert(pin, arrival);
            }
        }

        // Flops with delays but no checks take their checks from the library.
        for &cell in aig.dffs.keys().filter(|&&c| covered[c]) {
            let library = fallback.and_then(|l| l.get_cell(&netlistdb.celltypes[cell]));
            if let (false, Some(timing)) = (tables.checks.contains_key(&cell), library) {
                let checks = library_checks(netlistdb, cell, timing);
                tables.checks.insert(cell, checks);
            }
        }

        let mut from_library = 0usize;
        for cell in (1..netlistdb.num_cells).filter(|&c| !covered[c]) {
            // The tag limits how many are printed, because a layout has many fill cells.
            clilog::debug!(
                NO_DELAYS,
                "The timing file has no delays for cell {}",
                netlistdb.cellnames[cell].dbg_fmt_hier()
            );
            let sequential = is_sequential(aig, cell);
            if fallback.is_some_and(|l| tables.add_library_cell(netlistdb, cell, l, sequential)) {
                from_library += 1;
            }
        }
        clilog::info!(
            "Timing IR covers {} cells; {from_library} more use library delays",
            covered.iter().filter(|&&c| c).count()
        );
        handle_untimed(&mut tables, netlistdb, aig);
        Self::new(aig, netlistdb, input_map, tables, clocking.into())
    }

    fn new(
        aig: &'a AIG,
        netlistdb: &'a NetlistDB,
        input_map: &'a IndexMap<usize, u32>,
        tables: DelayTables,
        clocking: Clocking,
    ) -> Self {
        let sequential = (0..netlistdb.num_cells)
            .map(|cell| is_sequential(aig, cell))
            .collect();
        let fanin = Fanin::new(netlistdb, tables, sequential);
        let walk = propagate(&fanin);
        let edge_of = |pin| edge_of(aig, &clocking, pin);
        let pins = walk.order.iter().filter(|&&pin| fanin.is_launch(pin));
        let arcs = pins.flat_map(|&pin| fanin.launch_arcs(pin));
        let edges: BTreeSet<_> = arcs.map(|arc| edge_of(arc.from_pin)).collect();
        let several = edges.len() > 1;
        let launches = (edges.into_iter())
            .map(|edge| Launch {
                edge,
                arrival: several
                    .then(|| fanin.arrivals_from(&walk.order, |pin| edge_of(pin) == edge)),
            })
            .collect();
        let mut timing = Self {
            aig,
            input_map,
            clocking,
            fanin,
            walk,
            launches,
            flops: Vec::new(),
        };
        timing.flops = timing.check_flops();
        timing
    }

    fn check_flops(&self) -> Vec<FlopTiming> {
        let tables = &self.fanin.tables;
        let mut flops = Vec::with_capacity(self.aig.dffs.len());
        let (mut unplaced, mut unskewed, mut unrelated) = (0usize, 0usize, 0usize);
        for (&cell, dff) in &self.aig.dffs {
            // Look the flop up by its output. Flops with the same input but
            // different enables have a state bit each. One with a constant input
            // never changes, and has none.
            let Some(&state_pos) = self.input_map.get(&dff.q).filter(|_| dff.d_iv > 1) else {
                unplaced += 1;
                continue;
            };
            let mut flop = FlopTiming {
                cell,
                name: self.fanin.netlistdb.cellnames[cell].dbg_fmt_hier(),
                state_pos,
                setup: None,
                hold: None,
                longest_ps: 0,
            };
            let mut is_unrelated = false;
            unskewed += (tables.checks.get(&cell).into_iter().flatten())
                .filter(|check| self.walk.arrival[check.data_pin] != Arrival::default())
                .filter(|check| !tables.clock_arrivals.contains_key(&check.clock_pin))
                .count();
            self.each_check(cell, |check, _, data, clock, relation| {
                let Some(relation) = relation else {
                    is_unrelated = true;
                    return;
                };
                flop.longest_ps = flop.longest_ps.max(relation.setup_ps);
                let (setup, hold) = check.check(data, clock, relation);
                if let Some(setup) = setup {
                    keep_worst(&mut flop.setup, setup);
                }
                if let Some(hold) = hold {
                    keep_worst(&mut flop.hold, hold);
                }
            });
            unrelated += usize::from(is_unrelated);
            flops.push(flop);
        }
        if unplaced > 0 {
            clilog::debug!("Path timing: {unplaced} flops aren't in the simulation state");
        }
        if unskewed > 0 && !tables.clock_arrivals.is_empty() {
            clilog::warn!(
                "Path timing: {unskewed} checks have no clock arrival and assume 0 ps, \
                 although others have one"
            );
        }

        if unrelated > 0 {
            clilog::info!(
                "Path timing: {unrelated} flops have paths from clocks that aren't related \
                 to their own, which aren't checked"
            );
        }

        let count = |f: fn(&FlopTiming) -> bool| flops.iter().filter(|flop| f(flop)).count();
        clilog::info!(
            "Path timing at a {} ps clock: {} flops, {} with clocked paths, \
             {} fail setup, {} fail hold",
            self.clocking.main_period_ps(),
            flops.len(),
            count(|f| f.setup.is_some()),
            count(|f| fails(&f.setup)),
            count(|f| fails(&f.hold))
        );
        flops
    }

    fn edge_of(&self, clock_pin: usize) -> TimedEdge {
        edge_of(self.aig, &self.clocking, clock_pin)
    }

    /// The arrivals at every pin of what the edge launches.
    fn launched<'s>(&'s self, launch: &'s Launch) -> &'s [Arrival] {
        launch.arrival.as_deref().unwrap_or(&self.walk.arrival)
    }

    /// Call `f` for each of a flop's checks and each launching edge that has a path to it, with
    /// the data and clock arrivals, and how the two clocks relate.
    fn each_check<'s>(
        &'s self,
        cell: usize,
        mut f: impl FnMut(&SetupHold, &'s Launch, Arrival, Span, Option<Relation>),
    ) {
        let tables = &self.fanin.tables;
        for check in tables.checks.get(&cell).into_iter().flatten() {
            let capture = self.edge_of(check.clock_pin);
            let clock = tables.clock_arrival(check.clock_pin);
            for launch in &self.launches {
                let data = self.launched(launch)[check.data_pin];
                if data != Arrival::default() {
                    let relation = self.clocking.relation(launch.edge, capture);
                    f(check, launch, data, clock, relation);
                }
            }
        }
    }

    /// The flops with the least slack, at most `limit` for setup and for hold, with their paths.
    pub fn worst_paths(&self, limit: usize) -> WorstPaths {
        Tracer::new(self).worst(limit)
    }

    /// What a simulation needs to report violations.
    pub fn into_path_timing(self) -> PathTiming {
        let latest = (self.walk.arrival.iter())
            .map(|a| either(a.rise, a.fall).map_or(0, |s| to_ps(s.latest).max(0) as u64))
            .collect();
        let failing = self.flops.iter().filter(|f| f.fails());
        let (aig, clocking) = (self.aig, &self.clocking);
        let cones = Cones::new(
            aig,
            self.input_map,
            &self.fanin,
            &self.walk,
            failing,
            clocking,
        );
        PathTiming {
            clock_period_ps: self.clocking.main_period_ps(),
            flops: by_state_word(self.flops),
            latest,
            cones,
        }
    }
}

impl PathTiming {
    #[cfg(test)]
    pub fn from_flops(clock_period_ps: u64, flops: Vec<FlopTiming>) -> Self {
        Self {
            clock_period_ps,
            flops: by_state_word(flops),
            ..Default::default()
        }
    }

    /// Every flop in the simulation state, in state order.
    pub fn flops(&self) -> impl Iterator<Item = &FlopTiming> {
        self.flops.values().flatten()
    }

    /// The state bits that reports read: the failing flops, and what decides whether
    /// their reports hold.
    pub fn report_bits(&self) -> BTreeSet<u32> {
        let failing = self.flops().filter(|f| f.fails()).map(|f| f.state_pos);
        failing.chain(self.cones.state_bits()).collect()
    }

    /// Each clock that the checks look back over, with the longest look back.
    pub fn report_clocks(&self) -> Vec<Ticks> {
        // In order, so the longest comes last among those of one clock.
        let ticks: BTreeSet<&Ticks> = self.cones.ticks().collect();
        let mut longest: Vec<Ticks> = Vec::new();
        for ticks in ticks {
            longest.retain(|other| !other.same_clock(ticks));
            longest.push(ticks.clone());
        }
        longest
    }

    /// Move the state bits to `place`, which has to know all of
    /// [`report_bits`](Self::report_bits). Drops the flops that pass.
    pub fn move_report_bits(&mut self, place: &HashMap<u32, u32>) {
        let flops = std::mem::take(&mut self.flops).into_values().flatten();
        let failing = flops.filter(|f| f.fails()).map(|flop| FlopTiming {
            state_pos: place[&flop.state_pos],
            ..flop
        });
        self.flops = by_state_word(failing.collect());
        self.cones.move_state_bits(place);
    }

    /// A check of this timing's reports against the values of their cycle.
    pub fn value_check(&self) -> ValueCheck<'_> {
        ValueCheck::new(&self.cones)
    }

    /// Latest arrival at a netlist pin, or 0 if no clocked path reaches it.
    pub fn latest_at(&self, pin: usize) -> u64 {
        self.latest[pin]
    }

    /// Two words per state word: the flops that fail setup, then those that
    /// fail hold. The kernels report one of these when its value changes.
    pub fn violation_masks(&self, num_state_words: usize) -> Vec<u32> {
        let mut masks = vec![0u32; num_state_words * 2];
        for flop in self.flops() {
            let (word, bit) = (flop.state_pos as usize / 32, flop.state_pos % 32);
            masks[word * 2] |= u32::from(fails(&flop.setup)) << bit;
            masks[word * 2 + 1] |= u32::from(fails(&flop.hold)) << bit;
        }
        masks
    }

    /// The flops that fail `kind` among the given bits of a state word.
    pub fn failures(
        &self,
        kind: ViolationKind,
        word: u32,
        bits: u32,
    ) -> impl Iterator<Item = (&FlopTiming, EndpointCheck)> {
        let flops = self.flops.get(&word).into_iter().flatten();
        flops
            .filter(move |flop| bits >> (flop.state_pos % 32) & 1 != 0)
            .filter_map(move |flop| Some((flop, flop.check(kind).filter(|c| c.slack_ps < 0)?)))
    }
}

fn by_state_word(mut flops: Vec<FlopTiming>) -> BTreeMap<u32, Vec<FlopTiming>> {
    flops.sort_by(|a, b| (a.state_pos, &a.name).cmp(&(b.state_pos, &b.name)));
    let mut words: BTreeMap<u32, Vec<FlopTiming>> = BTreeMap::new();
    for flop in flops {
        words.entry(flop.state_pos / 32).or_default().push(flop);
    }
    words
}

fn keep_worst(worst: &mut Option<EndpointCheck>, check: EndpointCheck) {
    if worst.is_none_or(|w| check.slack_ps < w.slack_ps) {
        *worst = Some(check);
    }
}

fn is_sequential(aig: &AIG, cell: usize) -> bool {
    aig.dffs.contains_key(&cell) || aig.srams.contains_key(&cell)
}

/// Gate outputs with no delays pass either edge through in 0 ps, so that the
/// paths through them are still checked. Paths from a flop or RAM with none can't be.
fn handle_untimed(tables: &mut DelayTables, netlistdb: &NetlistDB, aig: &AIG) {
    let (mut gates, mut launches) = (BTreeSet::new(), BTreeSet::new());
    for to in 0..netlistdb.num_pins {
        let cell = netlistdb.pin2cell[to];
        let is_output = netlistdb.pindirect[to] == Direction::O;
        if cell == 0 || !is_output || !tables.arcs[to].is_empty() {
            continue;
        }
        let cell_type = netlistdb.celltypes[cell].as_str();
        if is_sequential(aig, cell) {
            launches.insert(cell_type);
            continue;
        }
        let pins = netlistdb.cell2pin.iter_set(cell);
        tables.arcs[to] = pins
            .filter(|&pin| netlistdb.pindirect[pin] == Direction::I)
            .map(|from_pin| Arc {
                from_pin,
                delay: Edges::default(),
                sense: ArcSense::Either,
            })
            .collect();
        if !tables.arcs[to].is_empty() {
            gates.insert(cell_type);
        }
    }
    if !gates.is_empty() {
        clilog::warn!("Path timing: no delays for these gates, using 0 ps: {gates:?}");
    }
    if !launches.is_empty() {
        clilog::warn!(
            "Path timing: no delays for these flops and RAMs, so paths from them \
             aren't checked: {launches:?}"
        );
    }
}

/// Netlist cells by the instance path that the IR uses, which separates levels
/// with '/'. If the netlist has one more level at the top, it's dropped.
pub(crate) fn ir_cell_ids(
    netlistdb: &NetlistDB,
    ir: &timing_ir::TimingIR<'_>,
) -> HashMap<String, usize> {
    let mut paths: Vec<(String, usize)> = (1..netlistdb.num_cells)
        .map(|cell| (netlistdb.cellnames[cell].dbg_fmt_hier(), cell))
        .collect();

    let arcs = ir.timing_arcs().into_iter().flatten();
    let checks = ir.setup_hold_checks().into_iter().flatten();
    let named: HashSet<&str> = arcs
        .filter_map(|a| a.cell_instance())
        .chain(checks.filter_map(|c| c.cell_instance()))
        .collect();
    fn below_top(path: &str) -> Option<&str> {
        path.split_once('/').map(|(_, rest)| rest)
    }
    let as_is = paths
        .iter()
        .filter(|(p, _)| named.contains(p.as_str()))
        .count();
    let stripped = paths
        .iter()
        .filter(|(p, _)| below_top(p).is_some_and(|p| named.contains(p)))
        .count();
    if stripped > as_is {
        clilog::info!("The timing IR leaves out the netlist's top level of hierarchy");
        for (path, _) in &mut paths {
            if let Some(rest) = below_top(path) {
                *path = rest.to_string();
            }
        }
    }
    paths.into_iter().collect()
}

/// The value at a corner. A record that lacks the corner uses its
/// first one, so that single-corner records work with any corner choice.
fn ir_corner(
    values: Option<timing_ir::Vector<'_, timing_ir::TimingValue>>,
    corner_index: u32,
) -> Option<Span> {
    let values = values?;
    let at = |index| values.iter().find(|v| v.corner_index() == index);
    let value = at(corner_index)
        .or_else(|| at(0))
        .or_else(|| values.iter().next())?;
    // `min` and `max` are the fast and slow conditions, not the sizes of the
    // values. A hold time is often larger in the fast one.
    let (fast, slow) = (fs(value.min()), fs(value.max()));
    Some(Span::new(fast.min(slow), fast.max(slow)))
}

#[cfg(test)]
mod tests;
