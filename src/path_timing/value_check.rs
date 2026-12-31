// SPDX-License-Identifier: Apache-2.0
//! Checks a timing report against the values of the cycle it's for (Decision 0033).
//!
//! A flop is reported if it has a failing path and captured a new value. The new
//! value may have come down another path. So for the reported edge, the arrivals
//! are worked out again, through only the pins that can move in that cycle. The
//! report is dropped if the flop then passes.
//!
//! A pin can move if some order of the changes at its inputs moves it, even if it
//! settles back to the same value. That allows for every glitch.
//!
//! With several clocks, data can be launched by one clock's edge and captured on another's.
//! All of them tick with the clock that they're derived from. So the check looks back over as
//! many of its ticks as the slowest path needs, and times each change from its own tick. One
//! clock is the same with one tick.
//!
//! The simulation state has a slot per clock edge: the inputs that the edge sees,
//! and the flops as the edge before left them. So the changes that an edge
//! launches are the differences between its slot and the next one.

use std::collections::{BTreeMap, HashMap};

use indexmap::IndexMap;

use super::{
    arrival_through, fails, Arc, Arrival, Clocking, Edges, Fanin, FlopTiming, Relation, SetupHold,
    Span, Walk, FS_PER_PS,
};
use crate::aig::{ClockEdge, DriverType, TopoTraverser, AIG};
use crate::flatten::FlattenedScriptV1;
use crate::timing_report::ViolationKind;

/// The simulation state after each clock edge, as a `sim` backend keeps it.
#[derive(Clone, Copy)]
pub struct States<'a> {
    pub words: &'a [u32],
    /// Words per edge.
    pub slot: usize,
    /// Where the X mask starts in a slot, if there is one.
    pub xmask: Option<usize>,
    /// The edge that the first slot belongs to.
    pub first_edge: usize,
    /// Where a slot has each word of the state, if it doesn't have them all.
    pub places: Option<&'a [u32]>,
}

impl<'a> States<'a> {
    pub fn new(script: &FlattenedScriptV1, words: &'a [u32]) -> Self {
        let slot = script.effective_state_size() as usize;
        assert_eq!(
            words.len() % slot,
            0,
            "the state isn't a whole number of slots"
        );
        Self {
            words,
            slot,
            xmask: script
                .xprop_enabled
                .then_some(script.xprop_state_offset as usize),
            first_edge: 0,
            places: None,
        }
    }

    pub(crate) fn bit(&self, edge: usize, pos: u32) -> bool {
        let word = pos as usize / 32;
        let place = self.places.map_or(word, |places| places[word] as usize);
        self.words[(edge - self.first_edge) * self.slot + place] >> (pos % 32) & 1 != 0
    }

    fn is_x(&self, edge: usize, pos: u32) -> bool {
        self.xmask
            .is_some_and(|mask| self.bit(edge, pos + mask as u32 * 32))
    }
}

/// What a value in the state comes from.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Origin {
    /// Nothing says when an input changes, so it may at any time. A slot has the
    /// values that its edge saw change, so an edge may have seen the old one.
    Input,
    /// A flop or RAM output. It changes at an edge. For a flop, `enable` is its
    /// set, its reset or a latch's enable, since clock edges read as 0 here.
    State { enable: Option<usize> },
}

#[derive(Debug, Clone, Copy)]
struct Source {
    node: usize,
    /// `None` if the simulation state doesn't have it, or if it's a clock, whose value
    /// in a slot says nothing about the time between two edges.
    pos: Option<u32>,
    origin: Origin,
}

/// A netlist pin in front of a failing flop.
#[derive(Debug, Clone)]
struct ConePin {
    /// Its value: a node and an inversion bit.
    value: usize,
    /// When it changes, for a flop or RAM output.
    launch: Option<Arrival>,
    /// Its part of `Cones::arcs`.
    arcs: std::ops::Range<usize>,
}

/// The ticks of the clock that others are derived from, and how far to look back.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Ticks {
    /// Where the state says that it ticks.
    pub pos: Vec<u32>,
    /// The time from one tick to the next.
    step_ps: u64,
    /// How many ticks before a report's edge can launch data that arrives after it.
    count: usize,
}

impl Ticks {
    /// How many ticks before an edge its check needs. One more than it looks at shows that
    /// nothing changed in between.
    pub fn history(&self) -> usize {
        self.count + 1
    }

    fn at(&self, states: &States, edge: usize) -> bool {
        self.pos.iter().any(|&pos| states.bit(edge, pos))
    }

    /// The edges to look at for a report at `edge`. `None` if the state doesn't go back far
    /// enough.
    fn window(&self, states: &States, edge: usize, is_hold: bool) -> Option<Window> {
        // `edge` is one too, unless the clock has edges that no flop uses.
        if !self.at(states, edge) {
            return None;
        }
        let wanted = if is_hold { self.count } else { self.history() };
        let before = (states.first_edge..edge).rev();
        let ticks: Vec<usize> = (before.filter(|&e| self.at(states, e)))
            .take(wanted)
            .collect();
        let from = match ticks.last()? {
            last if ticks.len() == wanted => last + 1,
            _ if states.first_edge == 0 => 0,
            // Something could have changed in the edges that aren't there.
            _ => return None,
        };
        let mut times = vec![Time::Unknown; edge + 1 - from];
        for (i, &tick) in ticks.iter().enumerate().filter(|&(_, &tick)| tick >= from) {
            times[tick - from] = if is_hold {
                Time::Settled
            } else {
                Time::Launched((i as u64 + 1) * self.step_ps)
            };
        }
        let end = if is_hold {
            times[edge - from] = Time::Launched(0);
            edge + 1
        } else {
            times.pop();
            edge
        };
        let is_launch = |time: &Time| matches!(time, Time::Launched(_));
        let first = from + times.iter().position(is_launch)?;
        Some(Window {
            from,
            first,
            end,
            times,
        })
    }
}

/// A failing flop whose reports can be checked.
#[derive(Debug, Clone)]
struct Endpoint {
    /// The data pin (in `Cones::pins`), the clock's arrival, and the times.
    checks: Vec<(usize, Span, SetupHold)>,
    /// The clock edge, set or reset that makes it capture.
    enable: usize,
    /// Where the state says that its clock's edge comes, or the edge that a divided clock
    /// moves on.
    clock_pos: u32,
    ticks: Ticks,
    /// Whether the check holds for each kind of report.
    setup: bool,
    hold: bool,
}

/// The logic in front of the failing flops. Pins and AIG nodes are renumbered, so
/// that a cycle only touches what matters. Node 0 is constant 0.
#[derive(Debug, Clone, Default)]
pub(super) struct Cones {
    /// In an order where every pin comes after the pins that decide it.
    pins: Vec<ConePin>,
    /// `from_pin` is a position in `pins`.
    arcs: Vec<Arc>,
    /// Clock edges are nodes too, but nothing sets them: they read as 0.
    num_nodes: usize,
    sources: Vec<Source>,
    /// And gates: the node and its two inputs, in topological order.
    gates: Vec<(usize, usize, usize)>,
    endpoints: HashMap<usize, Endpoint>,
}

impl Cones {
    /// Every place in the simulation state that the check reads.
    pub(super) fn state_bits(&self) -> impl Iterator<Item = u32> + '_ {
        self.sources
            .iter()
            .filter_map(|s| s.pos)
            .chain(self.clocks())
    }

    fn clocks(&self) -> impl Iterator<Item = u32> + '_ {
        let ticks = self.ticks().flat_map(|ticks| ticks.pos.iter().copied());
        ticks.chain(self.endpoints.values().map(|e| e.clock_pos))
    }

    pub(super) fn ticks(&self) -> impl Iterator<Item = &Ticks> + '_ {
        self.endpoints.values().map(|e| &e.ticks)
    }

    pub(super) fn move_state_bits(&mut self, place: &HashMap<u32, u32>) {
        for pos in self.sources.iter_mut().filter_map(|s| s.pos.as_mut()) {
            *pos = place[pos];
        }
        for endpoint in self.endpoints.values_mut() {
            endpoint.clock_pos = place[&endpoint.clock_pos];
            for pos in &mut endpoint.ticks.pos {
                *pos = place[pos];
            }
        }
    }

    pub(super) fn new<'a>(
        aig: &AIG,
        input_map: &IndexMap<usize, u32>,
        fanin: &Fanin,
        walk: &Walk,
        failing: impl Iterator<Item = (&'a FlopTiming, u64)>,
        clocking: &Clocking,
    ) -> Self {
        let mut cones = Cones::default();
        // The failing flops whose reports the check could rule out, with their endpoints.
        let mut clocks = Clocks::new(aig);
        let failing: Vec<(&FlopTiming, u32, Ticks)> = failing
            .filter_map(|(flop, longest_ps)| {
                let flag = clocks.only_edge(aig.dffs[&flop.cell].clock_en_iv)?;
                let ticks = clocks.ticks(flag, input_map, clocking, flop, longest_ps)?;
                Some((flop, *input_map.get(&flag)?, ticks))
            })
            .collect();
        let checks = |flop: &FlopTiming| {
            let checks = fanin.tables.checks.get(&flop.cell);
            checks.into_iter().flatten().copied()
        };

        // The pins that reach a failing flop's data input.
        let mut wanted = vec![false; aig.pin2aigpin_iv.len()];
        for (flop, ..) in &failing {
            checks(flop).for_each(|c| wanted[c.data_pin] = true);
        }
        let mut arcs = Vec::new();
        for &pin in walk.order.iter().rev() {
            if wanted[pin] && !fanin.is_launch(pin) {
                fanin.arcs(pin, &mut arcs);
                arcs.iter().for_each(|arc| wanted[arc.from_pin] = true);
            }
        }

        let mut nodes = Nodes::new(aig);
        let mut place = vec![usize::MAX; wanted.len()];
        // Pins behind logic that the AIG doesn't have, where any change could hide.
        let mut opaque = Vec::new();
        for &pin in walk.order.iter().filter(|&&pin| wanted[pin]) {
            let launch = fanin.is_launch(pin).then_some(walk.arrival[pin]);
            let first = cones.arcs.len();
            let iv = aig.pin2aigpin_iv[pin];
            let mut is_opaque = iv == usize::MAX;
            if launch.is_none() {
                fanin.arcs(pin, &mut arcs);
                for arc in &arcs {
                    let from_pin = place[arc.from_pin];
                    // The walk cut a loop here, so this pin comes too late.
                    if from_pin == usize::MAX {
                        is_opaque = true;
                        continue;
                    }
                    is_opaque |= opaque[from_pin];
                    cones.arcs.push(Arc { from_pin, ..*arc });
                }
            }
            place[pin] = cones.pins.len();
            opaque.push(is_opaque);
            cones.pins.push(ConePin {
                value: if is_opaque { 0 } else { nodes.want(iv) },
                launch,
                arcs: first..cones.arcs.len(),
            });
        }

        let mut wanted_flops = Vec::new();
        for (flop, clock_pos, ticks) in failing {
            let dff = &aig.dffs[&flop.cell];
            let checks: Vec<_> = checks(flop)
                .map(|check| {
                    let clock = fanin.tables.clock_arrivals.get(&check.clock_pin);
                    let clock = clock.copied().unwrap_or_default();
                    (place[check.data_pin], clock, check)
                })
                .collect();
            if checks.iter().any(|&(pin, ..)| opaque[pin]) {
                continue;
            }
            // With one clock, only the last launch has a known time.
            let setup = ticks.count == 1 || matches!(clocking, Clocking::Several(_));
            // Setup has to pass, or the logic may still be settling when the edge comes.
            let hold = flop.setup.is_none_or(|setup| setup.slack_ps >= 0);
            if !setup && !hold {
                continue;
            }
            let endpoint = Endpoint {
                checks,
                enable: nodes.want(dff.en_iv),
                clock_pos,
                setup,
                hold,
                ticks,
            };
            wanted_flops.push((flop.cell, endpoint));
        }
        let (numbering, on_clock) = nodes.number(&mut cones, input_map);
        let value = |iv: usize| numbering[iv >> 1] << 1 | iv & 1;
        for pin in &mut cones.pins {
            pin.value = value(pin.value);
        }
        for (cell, mut endpoint) in wanted_flops {
            endpoint.enable = value(endpoint.enable);
            // A clock used as data has a value that the check doesn't know.
            let data = |&(pin, ..): &(usize, _, _)| cones.pins[pin].value >> 1;
            if !endpoint.checks.iter().any(|check| on_clock[data(check)]) {
                cones.endpoints.insert(cell, endpoint);
            }
        }
        cones
    }
}

/// The AIG pins that a cycle's values are needed for.
struct Nodes<'a> {
    aig: &'a AIG,
    /// By AIG pin.
    wanted: Vec<bool>,
}

impl<'a> Nodes<'a> {
    fn new(aig: &'a AIG) -> Self {
        let mut wanted = vec![false; aig.num_aigpins + 1];
        wanted[0] = true;
        Self { aig, wanted }
    }

    /// Ask for a value and everything that decides it. Gives `iv` back.
    fn want(&mut self, iv: usize) -> usize {
        let mut stack = vec![iv >> 1];
        while let Some(pin) = stack.pop() {
            if std::mem::replace(&mut self.wanted[pin], true) {
                continue;
            }
            match self.aig.drivers[pin] {
                DriverType::AndGate(a, b) => stack.extend([a >> 1, b >> 1]),
                DriverType::DFF(cell) => stack.push(self.aig.dffs[&cell].en_iv >> 1),
                _ => {}
            }
        }
        iv
    }

    /// Number the nodes in topological order and fill in the tables for them. Also
    /// gives which nodes depend on a clock edge.
    fn number(
        self,
        cones: &mut Cones,
        input_map: &IndexMap<usize, u32>,
    ) -> (Vec<usize>, Vec<bool>) {
        let wanted: Vec<usize> = (0..self.wanted.len()).filter(|&p| self.wanted[p]).collect();
        let mut numbering = vec![usize::MAX; self.wanted.len()];
        for (node, &pin) in wanted.iter().enumerate() {
            numbering[pin] = node;
        }
        let value = |iv: usize| numbering[iv >> 1] << 1 | iv & 1;
        cones.num_nodes = wanted.len();
        let mut on_clock = vec![false; wanted.len()];
        for (node, &pin) in wanted.iter().enumerate() {
            let origin = match self.aig.drivers[pin] {
                DriverType::Tie0 => continue,
                DriverType::AndGate(a, b) => {
                    let (a, b) = (value(a), value(b));
                    on_clock[node] = on_clock[a >> 1] || on_clock[b >> 1];
                    cones.gates.push((node, a, b));
                    continue;
                }
                DriverType::InputClockFlag(..) => {
                    on_clock[node] = true;
                    continue;
                }
                DriverType::InputPort(_) => Origin::Input,
                DriverType::SRAM(_) => Origin::State { enable: None },
                DriverType::DFF(cell) => Origin::State {
                    enable: Some(value(self.aig.dffs[&cell].en_iv)),
                },
            };
            let is_clock = matches!(self.aig.drivers[pin], DriverType::InputPort(port)
                if self.aig.clock_pin2aigpins.contains_key(&port));
            cones.sources.push(Source {
                node,
                pos: input_map.get(&pin).copied().filter(|_| !is_clock),
                origin,
            });
        }
        (numbering, on_clock)
    }
}

/// Finds the clock edge that an enable waits for. Many flops share one.
struct Clocks<'a> {
    aig: &'a AIG,
    traverser: TopoTraverser,
    known: HashMap<usize, Option<usize>>,
    /// The flags of each clock pin.
    flags: BTreeMap<usize, Vec<usize>>,
}

impl<'a> Clocks<'a> {
    fn new(aig: &'a AIG) -> Self {
        let mut flags: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for (flag, driver) in aig.drivers.iter().enumerate() {
            if let DriverType::InputClockFlag(source, _) = driver {
                flags.entry(*source).or_default().push(flag);
            }
        }
        Self {
            aig,
            flags,
            traverser: TopoTraverser::new(aig.num_aigpins),
            known: HashMap::new(),
        }
    }

    fn edge(&self, flag: usize) -> ClockEdge {
        let DriverType::InputClockFlag(source, falling) = self.aig.drivers[flag] else {
            panic!("{flag} isn't a clock edge");
        };
        let falling = falling != 0;
        ClockEdge { source, falling }
    }

    /// How far to look back for a flop that captures at `flag`. `longest_ps` is the most time
    /// that any path to it has.
    fn ticks(
        &self,
        flag: usize,
        input_map: &IndexMap<usize, u32>,
        clocking: &Clocking,
        flop: &FlopTiming,
        longest_ps: u64,
    ) -> Option<Ticks> {
        let edge = self.edge(flag);
        let (flags, step_ps) = match clocking {
            // There may be a falling edge whose time isn't known.
            Clocking::One(period_ps) => ((!edge.falling).then_some(vec![flag])?, *period_ps),
            Clocking::Several(tree) => {
                let (root, period_ps) = tree.root(edge)?;
                let flags = self.flags.get(&root)?.clone();
                let both = |f: &usize| self.edge(*f).falling != self.edge(flags[0]).falling;
                let ticks = if flags.iter().any(both) { 2 } else { 1 };
                (flags, period_ps / ticks)
            }
        };
        let pos = flags.iter().map(|flag| input_map.get(flag).copied());
        // Data launched longer ago than this is in time, even down the slowest path.
        let late_ps = flop
            .setup
            .map_or(0, |setup| (-setup.slack_ps).max(0) as u64);
        let count = (longest_ps + late_ps).div_ceil(step_ps).max(2) - 1;
        Some(Ticks {
            pos: pos.collect::<Option<_>>()?,
            step_ps,
            count: count as usize,
        })
    }

    /// The flag for the only clock edge that `clock_en_iv` depends on.
    fn only_edge(&mut self, clock_en_iv: usize) -> Option<usize> {
        let aig = self.aig;
        *self.known.entry(clock_en_iv >> 1).or_insert_with(|| {
            let enable = vec![clock_en_iv >> 1];
            let logic = self.traverser.topo_traverse(aig, Some(&enable), None);
            let mut flags = logic.into_iter().filter_map(|pin| match aig.drivers[pin] {
                DriverType::InputClockFlag(..) => Some(pin),
                _ => None,
            });
            match (flags.next(), flags.next()) {
                (Some(flag), None) => Some(flag),
                _ => None,
            }
        })
    }
}

/// What's known about a value between two edges.
#[derive(Debug, Clone, Copy, Default)]
struct Value {
    before: bool,
    after: bool,
    /// Whether any order of the changes in front of it can move it. Always true if
    /// `before` and `after` differ.
    moves: bool,
    /// Whether it depends on something that the check has no answer for.
    unsure: bool,
    /// How long before the report's edge the last change in front of it was launched, in ps.
    launched_ps: Option<u64>,
    /// Whether something in front of it changes more than once, so that `before` and
    /// `after` don't say which way it moves.
    repeats: bool,
}

impl Value {
    fn inverted(self, invert: bool) -> Self {
        Self {
            before: self.before ^ invert,
            after: self.after ^ invert,
            ..self
        }
    }

    fn and(self, other: Self) -> Self {
        let last = |v: Self| v.launched_ps.filter(|_| v.moves);
        Self {
            launched_ps: last(self).into_iter().chain(last(other)).min(),
            repeats: self.repeats || other.repeats,
            before: self.before && other.before,
            after: self.after && other.after,
            // A steady 0 on one side holds the output, whatever the other does.
            moves: (self.moves || other.moves) && self.ever_set() && other.ever_set(),
            unsure: (self.unsure || other.unsure)
                && !self.is_steady_zero()
                && !other.is_steady_zero(),
        }
    }

    fn is_steady_zero(self) -> bool {
        !self.unsure && !self.ever_set()
    }

    /// Whether it's 1 at any time.
    fn ever_set(self) -> bool {
        self.after || self.moves
    }
}

/// What it means for a report if a flop changes at an edge.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Time {
    /// Its change was launched this long before the report's edge, in ps.
    Launched(u64),
    /// Its change can't matter any more.
    Settled,
    /// It wasn't launched when the static check assumes.
    Unknown,
}

/// The edges that decide a report.
#[derive(Debug, Clone, PartialEq)]
struct Window {
    from: usize,
    /// The first edge whose changes are followed.
    first: usize,
    /// The slot after the last one.
    end: usize,
    /// For each edge from `from` until `end`.
    times: Vec<Time>,
}

/// One cycle's arrivals. Many flops can be reported in the same cycle.
struct Cycle {
    window: Option<Window>,
    nodes: Vec<Value>,
    arrival: Vec<Arrival>,
}

/// Checks reports, in the order that the run makes them.
pub struct ValueCheck<'a> {
    cones: &'a Cones,
    /// The last cycle for each kind of report (hold is true), each clock, by its place in the
    /// state, and each number of ticks. Clocks that share an edge have windows of their own.
    cycles: HashMap<(bool, u32, usize), Cycle>,
}

impl<'a> ValueCheck<'a> {
    pub(super) fn new(cones: &'a Cones) -> Self {
        Self {
            cones,
            cycles: HashMap::new(),
        }
    }

    /// Whether the values show that `flop` can't have failed at `edge`, where the
    /// kernel reported it.
    pub fn rules_out(
        &mut self,
        states: &States,
        edge: usize,
        flop: &FlopTiming,
        kind: ViolationKind,
    ) -> bool {
        // The kernel's own condition. If it doesn't hold here, the state is being read
        // from the wrong place, and real reports could be dropped.
        let captured = |edge| {
            let (value, x) = (
                states.bit(edge, flop.state_pos),
                states.is_x(edge, flop.state_pos),
            );
            (value && !x, x)
        };
        assert_ne!(
            captured(edge),
            captured(edge + 1),
            "{} was reported at edge {edge} but didn't change",
            flop.name
        );
        let cones = self.cones;
        let Some(endpoint) = cones.endpoints.get(&flop.cell) else {
            return false;
        };
        let clock_pos = endpoint.clock_pos;
        let is_hold = kind == ViolationKind::Hold;
        let applies = if is_hold {
            endpoint.hold
        } else {
            endpoint.setup
        };
        // Without its clock, it changed by a set or reset.
        if !applies || !states.bit(edge, clock_pos) {
            return false;
        }
        let Some(window) = endpoint.ticks.window(states, edge, is_hold) else {
            return false;
        };
        let cycle = self
            .cycles
            .entry((is_hold, clock_pos, endpoint.ticks.count))
            .or_insert_with(|| Cycle {
                window: None,
                nodes: vec![Value::default(); cones.num_nodes],
                arrival: vec![Arrival::default(); cones.pins.len()],
            });
        if cycle.window.as_ref() != Some(&window) {
            cycle.evaluate(cones, states, window);
        }

        if !cycle.value(endpoint.enable).is_steady_zero() {
            return false;
        }
        endpoint.checks.iter().all(|&(pin, clock, check)| {
            if cycle.value(cones.pins[pin].value).unsure {
                return false;
            }
            let clocks = Relation {
                // The arrivals already count from the report's edge.
                setup_ps: 0,
                hold: true,
            };
            let (setup, hold) = check.check(cycle.arrival[pin], clock, clocks);
            !fails(if is_hold { &hold } else { &setup })
        })
    }
}

impl Cycle {
    fn value(&self, iv: usize) -> Value {
        self.nodes[iv >> 1].inverted(iv & 1 != 0)
    }

    fn evaluate(&mut self, cones: &Cones, states: &States, window: Window) {
        let (first, end) = (window.first, window.end);
        let Time::Launched(first_ps) = window.times[first - window.from] else {
            panic!("nothing is launched at edge {first}");
        };
        for source in &cones.sources {
            let unknown = Value {
                moves: true,
                unsure: true,
                ..Default::default()
            };
            self.nodes[source.node] = source.pos.map_or(unknown, |pos| {
                let changes = |edge: usize| states.bit(edge, pos) != states.bit(edge + 1, pos);
                let is_input = source.origin == Origin::Input;
                let mut value = Value {
                    before: states.bit(first, pos),
                    after: states.bit(end, pos),
                    // An input may have changed just after the edge that saw it change.
                    moves: is_input && first > states.first_edge && changes(first - 1),
                    unsure: (window.from..=end).any(|e| states.is_x(e, pos)),
                    ..Default::default()
                };
                for (edge, time) in (window.from..).zip(&window.times) {
                    if !changes(edge) {
                        continue;
                    }
                    value.moves |= edge >= first;
                    match time {
                        _ if is_input => {}
                        Time::Launched(ps) => {
                            value.repeats |= value.launched_ps.is_some();
                            value.launched_ps = Some(*ps);
                        }
                        Time::Settled => {}
                        Time::Unknown => value.unsure = true,
                    }
                }
                value
            });
        }
        self.evaluate_gates(cones);

        // Sets and resets are logic too, so they need a first pass. A flop with
        // one that's active changes at no particular time.
        let mut any = false;
        for source in &cones.sources {
            if let Origin::State { enable: Some(iv) } = source.origin {
                if !self.value(iv).is_steady_zero() {
                    self.nodes[source.node].unsure = true;
                    any = true;
                }
            }
        }
        if any {
            self.evaluate_gates(cones);
        }

        for (i, pin) in cones.pins.iter().enumerate() {
            let value = self.value(pin.value);
            self.arrival[i] = match pin.launch {
                _ if !value.moves => Arrival::default(),
                Some(launch) => {
                    let ago = value.launched_ps.unwrap_or(first_ps) as i64 * FS_PER_PS;
                    let launched = |span: Span| Span::new(span.earliest - ago, span.latest - ago);
                    let rises = value.after || !value.before || value.repeats;
                    let falls = !value.after || value.before || value.repeats;
                    Edges {
                        rise: launch.rise.filter(|_| rises).map(launched),
                        fall: launch.fall.filter(|_| falls).map(launched),
                    }
                }
                None => arrival_through(&cones.arcs[pin.arcs.clone()], &self.arrival),
            };
        }
        self.window = Some(window);
    }

    fn evaluate_gates(&mut self, cones: &Cones) {
        for &(node, a, b) in &cones.gates {
            self.nodes[node] = self.value(a).and(self.value(b));
        }
    }
}

#[cfg(test)]
mod tests;
