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
//! Rise and fall aren't tracked separately. The latest arrival uses the slower
//! of the two and the earliest uses the faster, so a check can be pessimistic
//! but doesn't miss a failure for that reason.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use indexmap::IndexMap;
use netlistdb::{Direction, GeneralHierName, NetlistDB};

use crate::aig::AIG;
use crate::liberty_parser::{CellTiming, TimingLibrary};
use crate::timing_report::ViolationKind;

/// A range of times in picoseconds: a delay, or an arrival after the clock edge.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Span {
    pub earliest: i64,
    pub latest: i64,
}

impl Span {
    pub fn new(earliest: i64, latest: i64) -> Self {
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

    /// The range covering a rise and a fall delay. `None` means that the source
    /// has no value for that edge.
    fn of_edges(rise: Option<Span>, fall: Option<Span>) -> Self {
        match (rise, fall) {
            (Some(r), Some(f)) => r.union(f),
            (one, other) => one.or(other).unwrap_or_default(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Arc {
    from_pin: usize,
    delay: Span,
}

#[derive(Debug, Clone, Copy)]
struct SetupHold {
    data_pin: usize,
    clock_pin: usize,
    setup_ps: i64,
    hold_ps: i64,
}

/// The delays of a design, by netlist pin.
struct DelayTables {
    /// For each output pin, the arcs that reach it through its cell.
    arcs: Vec<Vec<Arc>>,
    /// For each load pin, the wire delay from its driver.
    wires: Vec<Span>,
    /// Clock arrival at a clock pin. Empty if the source doesn't have any.
    clock_arrivals: HashMap<usize, Span>,
    /// Setup and hold checks, by cell.
    checks: HashMap<usize, Vec<SetupHold>>,
}

impl DelayTables {
    fn new(netlistdb: &NetlistDB) -> Self {
        Self {
            arcs: vec![Vec::new(); netlistdb.num_pins],
            wires: vec![Span::default(); netlistdb.num_pins],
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
                    let edge = |ps: Option<u64>| ps.map(|ps| Span::new(ps as i64, ps as i64));
                    let delay = Span::of_edges(edge(arc.cell_rise_ps), edge(arc.cell_fall_ps));
                    // Liberty allows several pins in one `related_pin`.
                    for related in arc.related_pin.split_whitespace() {
                        for from_pin in find_pins(netlistdb, cell, related) {
                            self.arcs[to].push(Arc { from_pin, delay });
                        }
                    }
                }
            }
        }
        true
    }
}

fn library_checks(netlistdb: &NetlistDB, cell: usize, timing: &CellTiming) -> Vec<SetupHold> {
    let mut checks: BTreeMap<(usize, usize), (i64, i64)> = BTreeMap::new();
    for (name, pin) in &timing.pins {
        for arc in &pin.timing_arcs {
            let is_setup = match arc.timing_type.as_deref() {
                Some("setup_rising" | "setup_falling") => true,
                Some("hold_rising" | "hold_falling") => false,
                _ => continue,
            };
            let ps = arc
                .rise_constraint_ps
                .unwrap_or(0)
                .max(arc.fall_constraint_ps.unwrap_or(0)) as i64;
            for data_pin in find_pins(netlistdb, cell, name) {
                for clock_pin in find_pins(netlistdb, cell, &arc.related_pin) {
                    let entry = checks.entry((data_pin, clock_pin)).or_default();
                    let slot = if is_setup { &mut entry.0 } else { &mut entry.1 };
                    *slot = (*slot).max(ps);
                }
            }
        }
    }
    checks
        .into_iter()
        .map(|((data_pin, clock_pin), (setup_ps, hold_ps))| SetupHold {
            data_pin,
            clock_pin,
            setup_ps,
            hold_ps,
        })
        .collect()
}

/// The pins of `cell` called `name`: one for `D` or `A[3]`, or every bit of a
/// bus given by its bare name.
fn find_pins<'a>(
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

/// The arrival at every pin, or `None` if no clocked path reaches it. Paths from
/// primary inputs don't count, because nothing says when an input changes.
fn propagate(
    netlistdb: &NetlistDB,
    tables: &DelayTables,
    sequential: &[bool],
) -> Vec<Option<Span>> {
    // The first driver of each net, and the rest where there are several.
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

    // The arcs that decide a pin's arrival. For a load pin they are its wires.
    let fanin = |pin: usize, out: &mut Vec<Arc>| {
        out.clear();
        if netlistdb.pindirect[pin] == Direction::O {
            let cell = netlistdb.pin2cell[pin];
            if cell != 0 && !sequential[cell] {
                out.extend_from_slice(&tables.arcs[pin]);
            }
        } else {
            let net = netlistdb.pin2net[pin];
            let others = other_drivers.get(&net).map_or(&[][..], Vec::as_slice);
            let drivers = std::iter::once(&driver[net]).chain(others);
            out.extend(drivers.filter(|&&d| d != usize::MAX).map(|&from_pin| Arc {
                from_pin,
                delay: tables.wires[pin],
            }));
        }
    };

    // When a flop or RAM output changes: the clock's arrival plus clock-to-Q.
    // Arcs from set and reset pins aren't launches.
    let launch = |pin: usize| -> Option<Span> {
        let cell = netlistdb.pin2cell[pin];
        let checks = tables.checks.get(&cell).map_or(&[][..], Vec::as_slice);
        tables.arcs[pin]
            .iter()
            .filter(|arc| checks.is_empty() || checks.iter().any(|c| c.clock_pin == arc.from_pin))
            .map(|arc| {
                let clock = tables.clock_arrivals.get(&arc.from_pin);
                clock.copied().unwrap_or_default().after(arc.delay)
            })
            .reduce(Span::union)
    };

    #[derive(Clone, Copy, PartialEq)]
    enum Mark {
        New,
        Open,
        Done,
    }
    let mut mark = vec![Mark::New; netlistdb.num_pins];
    let mut arrival: Vec<Option<Span>> = vec![None; netlistdb.num_pins];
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
            let cell = netlistdb.pin2cell[pin];
            if netlistdb.pindirect[pin] == Direction::O && cell != 0 && sequential[cell] {
                arrival[pin] = launch(pin);
                mark[pin] = Mark::Done;
                stack.pop();
                continue;
            }
            fanin(pin, &mut arcs);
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
                arrival[pin] = arcs
                    .iter()
                    .filter_map(|arc| Some(arrival[arc.from_pin]?.after(arc.delay)))
                    .reduce(Span::union);
                mark[pin] = Mark::Done;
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
    arrival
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

/// A flop's worst setup and hold checks. `None` if no clocked path reaches it.
#[derive(Debug, Clone)]
pub struct FlopTiming {
    /// The flop's hierarchical name.
    pub name: String,
    /// Where its captured value is in the simulation state.
    pub state_pos: u32,
    pub setup: Option<EndpointCheck>,
    pub hold: Option<EndpointCheck>,
}

impl FlopTiming {
    /// The name used in violation messages and reports.
    pub fn site(&self) -> String {
        let (word, bit) = (self.state_pos / 32, self.state_pos % 32);
        format!("{}[bit {bit}] [word={word}]", self.name)
    }
}

fn fails(check: &Option<EndpointCheck>) -> bool {
    check.is_some_and(|c| c.slack_ps < 0)
}

/// Every arrival and check of a design, for one clock period.
#[derive(Debug, Clone, Default)]
pub struct PathTiming {
    pub clock_period_ps: u64,
    /// Flops by state word, in bit order.
    flops: BTreeMap<u32, Vec<FlopTiming>>,
    /// Latest arrival at each netlist pin, 0 if no clocked path reaches it.
    latest: Vec<u64>,
}

impl PathTiming {
    /// Timing from per-cell-type library delays, before layout.
    pub fn from_library(
        aig: &AIG,
        netlistdb: &NetlistDB,
        input_map: &IndexMap<usize, u32>,
        library: &TimingLibrary,
        clock_period_ps: u64,
    ) -> Self {
        let mut tables = DelayTables::new(netlistdb);
        for cell in 1..netlistdb.num_cells {
            tables.add_library_cell(netlistdb, cell, library, is_sequential(aig, cell));
        }
        handle_untimed(&mut tables, netlistdb, aig);
        Self::new(aig, netlistdb, input_map, &tables, clock_period_ps)
    }

    /// Timing from a timing-IR document, at one corner. Cells that the document
    /// doesn't cover take their delays from `fallback`.
    #[allow(clippy::too_many_arguments)]
    pub fn from_ir(
        aig: &AIG,
        netlistdb: &NetlistDB,
        input_map: &IndexMap<usize, u32>,
        ir: &timing_ir::TimingIR<'_>,
        clock_period_ps: u64,
        corner_index: u32,
        fallback: Option<&TimingLibrary>,
        debug: bool,
    ) -> Self {
        let mut tables = DelayTables::new(netlistdb);
        let cells = ir_cell_ids(netlistdb, ir);
        let span = |values| ir_corner(values, corner_index);
        let mut covered = vec![false; netlistdb.num_cells];

        for check in ir.setup_hold_checks().iter().flatten() {
            let Some(&cell) = check.cell_instance().and_then(|c| cells.get(c)) else {
                continue;
            };
            let (Some(data), Some(clock)) = (check.d_pin(), check.clk_pin()) else {
                continue;
            };
            let worst = |values| span(values).map_or(0, |s: Span| s.latest);
            for data_pin in find_pins(netlistdb, cell, data) {
                for clock_pin in find_pins(netlistdb, cell, clock) {
                    tables.checks.entry(cell).or_default().push(SetupHold {
                        data_pin,
                        clock_pin,
                        setup_ps: worst(check.setup()),
                        hold_ps: worst(check.hold()),
                    });
                }
            }
        }
        for arc in ir.timing_arcs().iter().flatten() {
            let Some(&cell) = arc.cell_instance().and_then(|c| cells.get(c)) else {
                continue;
            };
            let (Some(from), Some(to)) = (arc.driver_pin(), arc.load_pin()) else {
                continue;
            };
            let delay = Span::of_edges(span(arc.rise_delay()), span(arc.fall_delay()));
            for to_pin in find_pins(netlistdb, cell, to) {
                for from_pin in find_pins(netlistdb, cell, from) {
                    tables.arcs[to_pin].push(Arc { from_pin, delay });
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
            for pin in find_pins(netlistdb, cell, name) {
                // A net with several drivers has a record for each.
                let wire = &mut tables.wires[pin];
                *wire = if *wire == Span::default() {
                    delay
                } else {
                    wire.union(delay)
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
            if debug {
                let name = netlistdb.cellnames[cell].dbg_fmt_hier();
                clilog::debug!("No timing-IR delays for {name}");
            }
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
        Self::new(aig, netlistdb, input_map, &tables, clock_period_ps)
    }

    fn new(
        aig: &AIG,
        netlistdb: &NetlistDB,
        input_map: &IndexMap<usize, u32>,
        tables: &DelayTables,
        clock_period_ps: u64,
    ) -> Self {
        let sequential: Vec<bool> = (0..netlistdb.num_cells)
            .map(|cell| is_sequential(aig, cell))
            .collect();
        let arrival = propagate(netlistdb, tables, &sequential);

        let mut flops = Vec::with_capacity(aig.dffs.len());
        let (mut unplaced, mut unskewed) = (0usize, 0usize);
        for (&cell, dff) in &aig.dffs {
            // Look the flop up by its output. Flops with the same input but
            // different enables have a state bit each. One with a constant input
            // never changes, and has none.
            let Some(&state_pos) = input_map.get(&dff.q).filter(|_| dff.d_iv > 1) else {
                unplaced += 1;
                continue;
            };
            let mut flop = FlopTiming {
                name: netlistdb.cellnames[cell].dbg_fmt_hier(),
                state_pos,
                setup: None,
                hold: None,
            };
            for check in tables.checks.get(&cell).into_iter().flatten() {
                let Some(data) = arrival[check.data_pin] else {
                    continue;
                };
                let clock = tables.clock_arrivals.get(&check.clock_pin).copied();
                unskewed += usize::from(clock.is_none());
                let clock = clock.unwrap_or_default();

                let latest = data.latest - clock.earliest;
                keep_worst(
                    &mut flop.setup,
                    EndpointCheck {
                        arrival_ps: latest,
                        constraint_ps: check.setup_ps,
                        slack_ps: clock_period_ps as i64 - latest - check.setup_ps,
                    },
                );
                let earliest = data.earliest - clock.latest;
                keep_worst(
                    &mut flop.hold,
                    EndpointCheck {
                        arrival_ps: earliest,
                        constraint_ps: check.hold_ps,
                        slack_ps: earliest - check.hold_ps,
                    },
                );
            }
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

        let latest = arrival
            .iter()
            .map(|a| a.map_or(0, |s| s.latest.max(0) as u64))
            .collect();
        let timing = Self {
            clock_period_ps,
            flops: by_state_word(flops),
            latest,
        };
        let count = |f: fn(&FlopTiming) -> bool| timing.flops().filter(|flop| f(flop)).count();
        clilog::info!(
            "Path timing at a {clock_period_ps} ps clock: {} flops, {} with clocked paths, \
             {} fail setup, {} fail hold",
            timing.flops().count(),
            count(|f| f.setup.is_some()),
            count(|f| fails(&f.setup)),
            count(|f| fails(&f.hold))
        );
        timing
    }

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
            .filter_map(move |flop| {
                let check = match kind {
                    ViolationKind::Setup => flop.setup,
                    ViolationKind::Hold => flop.hold,
                };
                Some((flop, check.filter(|c| c.slack_ps < 0)?))
            })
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

/// Gate outputs with no delays pass signals through in 0 ps, so that the paths
/// through them are still checked. Paths from a flop or RAM with none can't be.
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
                delay: Span::default(),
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
fn ir_cell_ids(netlistdb: &NetlistDB, ir: &timing_ir::TimingIR<'_>) -> HashMap<String, usize> {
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

/// The value at a corner in picoseconds. A record that lacks the corner uses its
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
    let (fast, slow) = (value.min().round() as i64, value.max().round() as i64);
    Some(Span::new(fast.min(slow), fast.max(slow)))
}

#[cfg(test)]
mod tests;
