// SPDX-License-Identifier: Apache-2.0
//! Spike: which of Jacquard's setup reports are false? See ../false-timing-reports.md.
//!
//! Copy to `examples/` to build. Two modes:
//!
//!   names   <netlist> <top> <trace.txt> <map.tsv>
//!   analyse <netlist> <top> <ir.jtir> <period_ps> <senses.tsv> <sta slacks> <map.tsv> <run.vcd> <out prefix>
//!
//! ARRIVALS=<cycles> also writes the arrival at every failing flop's input for that many cycles.
//! NOWIRE=1 drops the delays that CVC doesn't get, as tests/mcu_soc/cvc/strip_sdf_checks.py does.
//! PLANT=flip|late|shift|still|bitflip puts in a fault that the checks have to catch.

use indexmap::IndexMap;
use jacquard::aig::{DriverType, AIG};
use jacquard::path_timing::PathTiming;
use jacquard::sim::{setup::build_netlist_and_aig, timing_ir_loader::TimingIrFile};
use netlistdb::{Direction, GeneralHierName, NetlistDB};
use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, Write};

/// Times by edge: index 0 is a rise, 1 a fall. `NONE` means that no such edge arrives.
type Edges = [i64; 2];
const NONE: i64 = i64::MIN / 4;
const NEVER: Edges = [NONE, NONE];

/// Which input edges cause which output edges.
#[derive(Clone, Copy, PartialEq)]
enum Sense {
    Pos,
    Neg,
    Both,
}

impl Sense {
    fn allows(self, from: usize, to: usize) -> bool {
        match self {
            Sense::Pos => from == to,
            Sense::Neg => from != to,
            Sense::Both => true,
        }
    }
}

#[derive(Clone, Copy)]
struct Arc {
    from: usize,
    sense: Sense,
    /// Slow delay to a rising and a falling output.
    delay: Edges,
}

#[derive(Clone, Copy)]
struct Check {
    data: usize,
    clock: usize,
    /// The data edge that this setup time is for. `None` covers both.
    edge: Option<usize>,
    setup: i64,
}

struct Design<'a> {
    db: &'a NetlistDB,
    sequential: Vec<bool>,
    /// What decides each pin: cell arcs for an output, wires for a load.
    fanin: Vec<Vec<Arc>>,
    /// When a flop output changes after the root clock edge.
    launch: HashMap<usize, Edges>,
    checks: HashMap<usize, Vec<Check>>,
    clock: HashMap<usize, i64>,
    /// Pins with every pin after its fanin, and each pin's place in that order.
    order: Vec<usize>,
    rank: Vec<usize>,
}

fn slow(values: Option<timing_ir::Vector<'_, timing_ir::TimingValue>>) -> Option<i64> {
    let v = values?.iter().next()?;
    Some((v.min().round() as i64).max(v.max().round() as i64))
}

fn pin_of(db: &NetlistDB, cell: usize, name: &str) -> Option<usize> {
    db.cell2pin
        .iter_set(cell)
        .find(|&p| db.pinnames[p].1.as_str() == name && db.pinnames[p].2.is_none())
}

impl<'a> Design<'a> {
    fn new(
        db: &'a NetlistDB,
        aig: &AIG,
        ir: &timing_ir::TimingIR<'_>,
        senses: Option<&HashMap<(String, String, String), Sense>>,
        plant: &str,
    ) -> Self {
        let cells: HashMap<String, usize> = (1..db.num_cells)
            .map(|c| (db.cellnames[c].dbg_fmt_hier(), c))
            .collect();
        let sequential: Vec<bool> = (0..db.num_cells)
            .map(|c| aig.dffs.contains_key(&c) || aig.srams.contains_key(&c))
            .collect();
        let mut fanin: Vec<Vec<Arc>> = vec![Vec::new(); db.num_pins];
        let mut wires = vec![0i64; db.num_pins];
        let (mut unmatched, mut no_sense) = (0, BTreeMap::<String, usize>::new());

        for arc in ir.timing_arcs().iter().flatten() {
            let Some(&cell) = arc.cell_instance().and_then(|c| cells.get(c)) else {
                eprintln!("UNMATCHED {arc:?}");
                unmatched += 1;
                continue;
            };
            let (from_name, to_name) = (arc.driver_pin().unwrap(), arc.load_pin().unwrap());
            let (Some(from), Some(to)) = (pin_of(db, cell, from_name), pin_of(db, cell, to_name))
            else {
                eprintln!("UNMATCHED {arc:?}");
                unmatched += 1;
                continue;
            };
            let (rise, fall) = (slow(arc.rise_delay()), slow(arc.fall_delay()));
            let (Some(rise), Some(fall)) = (rise.or(fall), fall.or(rise)) else {
                continue;
            };
            let (sense, delay) = match senses {
                None => (Sense::Both, [rise.max(fall); 2]),
                Some(table) => {
                    let ty = db.celltypes[cell].to_string();
                    let key = (ty.clone(), from_name.to_string(), to_name.to_string());
                    let mut sense = table.get(&key).copied().unwrap_or_else(|| {
                        *no_sense.entry(ty.clone()).or_default() += 1;
                        Sense::Both
                    });
                    // Planted fault: treat one kind of NAND as a buffer.
                    if plant == "flip" && ty.starts_with("sky130_fd_sc_hd__nand2_") {
                        sense = Sense::Pos;
                    }
                    (sense, [rise, fall])
                }
            };
            fanin[to].push(Arc { from, sense, delay });
        }
        for wire in ir.interconnect_delays().iter().flatten() {
            let Some((cell, pin)) = wire.to_pin().and_then(|t| t.rsplit_once('/')) else {
                continue;
            };
            let Some(to) = cells.get(cell).and_then(|&c| pin_of(db, c, pin)) else {
                continue;
            };
            if let Some(delay) = slow(wire.delay()) {
                wires[to] = wires[to].max(delay);
            }
        }
        let mut clock = HashMap::new();
        for record in ir.clock_arrivals().iter().flatten() {
            let cell = record.cell_instance().and_then(|c| cells.get(c));
            let pin = cell.and_then(|&c| pin_of(db, c, record.clk_pin()?));
            if let (Some(pin), Some(at)) = (pin, slow(record.arrival())) {
                clock.insert(pin, at);
            }
        }
        let mut checks: HashMap<usize, Vec<Check>> = HashMap::new();
        for check in ir.setup_hold_checks().iter().flatten() {
            let Some(&cell) = check.cell_instance().and_then(|c| cells.get(c)) else {
                continue;
            };
            let (Some(data), Some(clk), Some(setup)) = (
                pin_of(db, cell, check.d_pin().unwrap()),
                pin_of(db, cell, check.clk_pin().unwrap()),
                slow(check.setup()),
            ) else {
                continue;
            };
            // opensta-to-ir labels a check with the edge of the data pin, not of the clock.
            let edge = usize::from(check.edge() == timing_ir::CheckEdge::Negedge);
            checks.entry(cell).or_default().push(Check {
                data,
                clock: clk,
                edge: senses.map(|_| edge),
                setup,
            });
        }

        let mut launch = HashMap::new();
        let no_wires = std::env::var("NOWIRE").is_ok();
        if no_wires {
            wires.fill(0);
            // The script also drops cells with a `$` in their name, most of them clock buffers.
            let dropped = |pin: usize| db.cellnames[db.pin2cell[pin]].dbg_fmt_hier().contains('$');
            for (_, arcs) in fanin
                .iter_mut()
                .enumerate()
                .filter(|(pin, _)| dropped(*pin))
            {
                arcs.iter_mut().for_each(|arc| arc.delay = [0; 2]);
            }
        }

        // Loads take their driver's arrival plus the wire.
        let mut drivers: Vec<Vec<usize>> = vec![Vec::new(); db.num_nets];
        for pin in 0..db.num_pins {
            if db.pindirect[pin] == Direction::O {
                drivers[db.pin2net[pin]].push(pin);
            }
        }
        for pin in (0..db.num_pins).filter(|&p| db.pindirect[p] != Direction::O) {
            let delay = [wires[pin]; 2];
            let arc = |&from: &usize| Arc {
                from,
                sense: Sense::Pos,
                delay,
            };
            fanin[pin] = drivers[db.pin2net[pin]].iter().map(arc).collect();
        }
        if no_wires {
            // The IR's clock arrivals include the wires, so walk the clock tree again.
            let root = pin_of(db, 0, "io$clk$i").unwrap();
            let mut at = vec![NEVER; db.num_pins];
            let mut tree = fanin.clone();
            for &cell in aig.dffs.keys() {
                for pin in db
                    .cell2pin
                    .iter_set(cell)
                    .filter(|&p| db.pindirect[p] == Direction::O)
                {
                    tree[pin].clear();
                }
            }
            for pin in topological(&tree).0 {
                at[pin] = if pin == root {
                    [0, NONE]
                } else {
                    latest(&tree[pin], |from| at[from])
                };
            }
            clock.iter_mut().for_each(|(&pin, time)| *time = at[pin][0]);
            // CVC's SRAM model reads in 0 ps, so here its outputs do have a launch time.
            for &cell in aig.srams.keys() {
                let time = at[pin_of(db, cell, "CLKin").unwrap()][0];
                let outputs = db
                    .cell2pin
                    .iter_set(cell)
                    .filter(|&p| db.pindirect[p] == Direction::O);
                launch.extend(outputs.map(|pin| (pin, [time; 2])));
            }
        }

        for &cell in aig.dffs.keys() {
            let clocks: Vec<usize> = checks[&cell].iter().map(|c| c.clock).collect();
            for pin in db.cell2pin.iter_set(cell) {
                if db.pindirect[pin] != Direction::O {
                    continue;
                }
                for arc in fanin[pin].iter().filter(|a| clocks.contains(&a.from)) {
                    let at = clock[&arc.from];
                    launch.insert(pin, [at + arc.delay[0], at + arc.delay[1]]);
                }
            }
        }

        let mut untimed = BTreeMap::<String, usize>::new();
        for pin in 0..db.num_pins {
            let cell = db.pin2cell[pin];
            if db.pindirect[pin] != Direction::O {
                continue;
            }
            if cell == 0 || sequential[cell] {
                fanin[pin].clear();
            } else if fanin[pin].is_empty() {
                let inputs = db.cell2pin.iter_set(cell);
                fanin[pin] = inputs
                    .filter(|&p| db.pindirect[p] == Direction::I)
                    .map(|from| Arc {
                        from,
                        sense: Sense::Both,
                        delay: [0; 2],
                    })
                    .collect();
                if !fanin[pin].is_empty() {
                    *untimed.entry(db.celltypes[cell].to_string()).or_default() += 1;
                }
            }
        }

        let (order, loops) = topological(&fanin);
        let mut rank = vec![0; db.num_pins];
        for (i, &pin) in order.iter().enumerate() {
            rank[pin] = i;
        }
        println!(
            "design: {} IR arcs unmatched, {loops} loops cut, no sense for {no_sense:?}, untimed gates {untimed:?}",
            unmatched
        );
        assert_eq!(loops, 0, "the walks below assume no loops");
        Self {
            db,
            sequential,
            fanin,
            launch,
            checks,
            clock,
            order,
            rank,
        }
    }

    fn arrivals(&self) -> Vec<Edges> {
        let mut at = vec![NEVER; self.db.num_pins];
        for &pin in &self.order {
            at[pin] = match self.launch.get(&pin) {
                Some(&launch) => launch,
                None => latest(&self.fanin[pin], |from| at[from]),
            };
        }
        at
    }

    /// The latest that each data edge may arrive at a flop's input.
    fn limit(&self, check: &Check, period: i64) -> i64 {
        period + self.clock[&check.clock] - check.setup
    }

    fn slack(&self, cell: usize, at: &[Edges], period: i64) -> Option<i64> {
        self.checks[&cell]
            .iter()
            .flat_map(|check| {
                let edges = [0, 1]
                    .into_iter()
                    .filter(|&e| check.edge.is_none_or(|c| c == e));
                edges.map(|e| (at[check.data][e], self.limit(check, period)))
            })
            .filter(|(at, _)| *at > NONE / 2)
            .map(|(at, limit)| limit - at)
            .min()
    }

    /// For every pin that reaches a flop's data input, how late a change there makes
    /// the flop: longest delay to the input minus the limit. Positive launch time plus
    /// this means a failing path.
    fn lateness(&self, cell: usize, period: i64) -> HashMap<usize, Edges> {
        let mut late: HashMap<usize, Edges> = HashMap::new();
        for check in &self.checks[&cell] {
            let entry = late.entry(check.data).or_insert(NEVER);
            for e in 0..2 {
                if check.edge.is_none_or(|c| c == e) {
                    entry[e] = entry[e].max(-self.limit(check, period));
                }
            }
        }
        let mut seen: std::collections::HashSet<usize> = late.keys().copied().collect();
        let mut stack: Vec<usize> = seen.iter().copied().collect();
        let mut cone = Vec::new();
        while let Some(pin) = stack.pop() {
            cone.push(pin);
            stack.extend(
                self.fanin[pin]
                    .iter()
                    .map(|a| a.from)
                    .filter(|&f| seen.insert(f)),
            );
        }
        cone.sort_by_key(|&pin| std::cmp::Reverse(self.rank[pin]));
        for pin in cone {
            let here = late.get(&pin).copied().unwrap_or(NEVER);
            for arc in &self.fanin[pin] {
                let entry = late.entry(arc.from).or_insert(NEVER);
                for to in 0..2 {
                    for from in 0..2 {
                        if here[to] > NONE / 2 && arc.sense.allows(from, to) {
                            entry[from] = entry[from].max(here[to] + arc.delay[to]);
                        }
                    }
                }
            }
        }
        late
    }
}

fn latest(fanin: &[Arc], at: impl Fn(usize) -> Edges) -> Edges {
    let mut out = NEVER;
    for arc in fanin {
        let input = at(arc.from);
        for (to, slot) in out.iter_mut().enumerate() {
            for (from, &t) in input.iter().enumerate() {
                if t > NONE / 2 && arc.sense.allows(from, to) {
                    *slot = (*slot).max(t + arc.delay[to]);
                }
            }
        }
    }
    out
}

fn topological(fanin: &[Vec<Arc>]) -> (Vec<usize>, usize) {
    let (mut state, mut order, mut loops) = (vec![0u8; fanin.len()], Vec::new(), 0);
    for root in 0..fanin.len() {
        let mut stack = vec![root];
        while let Some(&pin) = stack.last() {
            match state[pin] {
                0 => {
                    state[pin] = 1;
                    for arc in &fanin[pin] {
                        match state[arc.from] {
                            0 => stack.push(arc.from),
                            1 => loops += 1,
                            _ => {}
                        }
                    }
                }
                1 => {
                    state[pin] = 2;
                    order.push(pin);
                    stack.pop();
                }
                _ => {
                    stack.pop();
                }
            }
        }
    }
    (order, loops)
}

/// The values of every AIG pin before and after a clock edge, and which can move.
struct Values {
    before: Vec<bool>,
    after: Vec<bool>,
    /// False if no order of the source changes can move the pin, even briefly.
    moves: Vec<bool>,
}

impl Values {
    fn of(&self, iv: usize) -> (bool, bool, bool) {
        let (pin, invert) = (iv >> 1, iv & 1 != 0);
        (
            self.before[pin] ^ invert,
            self.after[pin] ^ invert,
            self.moves[pin],
        )
    }

    fn evaluate(&mut self, aig: &AIG) {
        for pin in 1..=aig.num_aigpins {
            if let DriverType::AndGate(a, b) = aig.drivers[pin] {
                let ((a0, a1, am), (b0, b1, bm)) = (self.of(a), self.of(b));
                self.before[pin] = a0 && b0;
                self.after[pin] = a1 && b1;
                // A steady 0 on one side holds the output, whatever the other does.
                self.moves[pin] = (am || bm) && (am || a1) && (bm || b1);
            } else {
                self.moves[pin] = self.before[pin] != self.after[pin];
            }
        }
    }
}

fn names(args: &[String]) {
    let (db, aig) = build_netlist_and_aig(args[0].as_ref(), Some(&args[1]), &[], None, None, &[]);
    let mut trace = std::fs::File::create(&args[2]).unwrap();
    let mut map = std::fs::File::create(&args[3]).unwrap();
    let mut wanted: Vec<usize> = Vec::new();
    for &cell in aig.dffs.keys().chain(aig.srams.keys()) {
        wanted.extend(
            db.cell2pin
                .iter_set(cell)
                .filter(|&p| db.pindirect[p] == Direction::O),
        );
    }
    // Top-level inputs drive their nets from cell 0.
    wanted.extend(
        db.cell2pin
            .iter_set(0)
            .filter(|&p| db.pindirect[p] == Direction::O),
    );
    for pin in wanted {
        let (hier, name, bit) = &db.netnames[db.pin2net[pin]];
        assert!(hier.is_empty());
        let name = match bit {
            Some(bit) => format!("{name}[{bit}]"),
            None => name.to_string(),
        };
        writeln!(trace, "{name}").unwrap();
        writeln!(map, "{name}\t{pin}").unwrap();
    }
}

fn read_senses(path: &str) -> HashMap<(String, String, String), Sense> {
    let text = std::fs::read_to_string(path).unwrap();
    text.lines()
        .map(|line| {
            let f: Vec<&str> = line.split('\t').collect();
            let sense = match f[3] {
                "p" => Sense::Pos,
                "n" => Sense::Neg,
                _ => Sense::Both,
            };
            ((f[0].into(), f[1].into(), f[2].into()), sense)
        })
        .collect()
}

fn read_sta(path: &str) -> HashMap<String, f64> {
    let text = std::fs::read_to_string(path).unwrap();
    text.lines()
        .filter_map(|line| {
            let f: Vec<&str> = line.split('\t').collect();
            let cell = f[0].strip_suffix("/D")?.replace('\\', "");
            let slack: f64 = f[1].parse().ok()?;
            (slack.abs() < 1e6).then_some((cell, slack * 1000.0))
        })
        .collect()
}

fn quantiles(what: &str, mut v: Vec<f64>) {
    v.sort_by(f64::total_cmp);
    let q = |p: f64| v[(p * (v.len() - 1) as f64) as usize];
    println!(
        "{what}: n {} min {:.0} p10 {:.0} median {:.0} p90 {:.0} max {:.0}",
        v.len(),
        q(0.0),
        q(0.1),
        q(0.5),
        q(0.9),
        q(1.0)
    );
}

/// A flop that fails, and the flops that launch its failing paths, by launch edge.
struct Failing {
    flop: usize,
    launches: Vec<(u32, [bool; 2])>,
}

const COUNTS: [&str; 9] = [
    "1 merged",
    "2 merged + filter",
    "3 rise/fall",
    "4 rise/fall + filter",
    "4b rise/fall + filter by launch edge",
    "5 rise/fall + values, allowing glitches",
    "6 rise/fall + values, ignoring glitches",
    "7 late change that the flop's value doesn't show",
    "8 same, ignoring glitches",
];

struct Trace {
    /// (values of the traced pins, in map order) after each rising clock edge
    cycles: Vec<Vec<u64>>,
}

impl Trace {
    fn bit(&self, cycle: usize, i: usize) -> bool {
        self.cycles[cycle][i / 64] >> (i % 64) & 1 != 0
    }
}

/// One sample for each rising edge of `clock`: the values just before the next one.
fn read_trace(path: &str, index: &HashMap<String, Vec<usize>>, count: usize, clock: &str) -> Trace {
    let mut ids: HashMap<Vec<u8>, Vec<usize>> = HashMap::new();
    let mut clock_id = Vec::new();
    let (mut seen, mut cycles) = (vec![false; count], Vec::new());
    let mut now = vec![0u64; count.div_ceil(64)];
    let mut previous = now.clone();
    let (mut unknown, mut started) = (0usize, false);
    for line in std::io::BufReader::new(std::fs::File::open(path).unwrap()).split(b'\n') {
        let line = line.unwrap();
        let line = line.trim_ascii();
        if line.starts_with(b"$var") {
            let text = String::from_utf8_lossy(line).into_owned();
            let f: Vec<&str> = text.split_whitespace().collect();
            let name = f[4..f.len() - 1].concat().replace('\\', "");
            if name == clock {
                clock_id = f[3].as_bytes().to_vec();
            }
            for &i in index.get(&name).into_iter().flatten() {
                if !seen[i] {
                    seen[i] = true;
                    ids.entry(f[3].as_bytes().to_vec()).or_default().push(i);
                }
            }
        } else if line.starts_with(b"#") {
            previous.clone_from(&now);
        } else if let Some((&value @ (b'0' | b'1' | b'x' | b'z'), id)) = line.split_first() {
            if id == clock_id {
                if value == b'1' {
                    if started {
                        cycles.push(previous.clone());
                    }
                    started = true;
                }
                // The clock is itself a traced input. Its value isn't used.
                continue;
            }
            unknown += usize::from(value > b'1');
            for &i in ids.get(id).into_iter().flatten() {
                now[i / 64] = now[i / 64] & !(1 << (i % 64)) | u64::from(value == b'1') << (i % 64);
            }
        }
    }
    let missing: Vec<&String> = index
        .iter()
        .filter(|(_, v)| v.iter().any(|&i| !seen[i]))
        .map(|(n, _)| n)
        .collect();
    println!(
        "trace: {} cycles, {} of {count} signals missing {:?}, {unknown} x or z values",
        cycles.len(),
        missing.len(),
        &missing[..missing.len().min(12)]
    );
    Trace { cycles }
}

fn analyse(args: &[String]) {
    let plant = std::env::var("PLANT").unwrap_or_default();
    let (db, aig) = build_netlist_and_aig(args[0].as_ref(), Some(&args[1]), &[], None, None, &[]);
    let file = TimingIrFile::from_path(args[2].as_ref()).unwrap();
    let period: i64 = args[3].parse().unwrap();
    let senses = read_senses(&args[4]);
    // OpenSTA ran at 25 ns. Every path takes one period, so its slacks move with it.
    let mut sta = read_sta(&args[5]);
    sta.values_mut()
        .for_each(|slack| *slack += (period - 25_000) as f64);

    // Part 1: static arrivals, and how they compare with OpenSTA.
    let merged = Design::new(&db, &aig, &file.view(), None, &plant);
    let mut split = Design::new(&db, &aig, &file.view(), Some(&senses), &plant);
    if plant == "late" {
        // Planted fault: 20 ns on one input of a flop that passes easily.
        let pin = split.checks[&db
            .cellname2id
            .iter()
            .find(|(n, _)| n.dbg_fmt_hier() == "_55090_")
            .unwrap()
            .1][0]
            .data;
        split.fanin[pin][0].delay = [20_000; 2];
    }
    let flops: Vec<usize> = aig.dffs.keys().copied().collect();
    let flop_of: HashMap<usize, usize> = flops.iter().enumerate().map(|(i, &c)| (c, i)).collect();
    let name = |i: usize| db.cellnames[flops[i]].dbg_fmt_hier();
    let slacks = |design: &Design| -> Vec<Option<i64>> {
        let at = design.arrivals();
        // `PathTiming` leaves out flops with a constant input. They never change.
        let slack = |&c: &usize| {
            design
                .slack(c, &at, period)
                .filter(|_| aig.dffs[&c].d_iv > 1)
        };
        flops.iter().map(slack).collect()
    };
    let (slack_merged, slack_split) = (slacks(&merged), slacks(&split));

    let mut map = IndexMap::new();
    for dff in aig.dffs.values() {
        let next = map.len() as u32;
        map.entry(dff.q).or_insert(next);
    }
    let shipped = PathTiming::from_ir(&aig, &db, &map, &file.view(), period as u64, 0, None, false);
    let shipped: HashMap<&str, Option<i64>> = shipped
        .flops()
        .map(|f| (f.name.as_str(), f.setup.map(|c| c.slack_ps)))
        .collect();
    let differ = (0..flops.len())
        .filter(|&i| shipped.get(name(i).as_str()).copied().flatten() != slack_merged[i])
        .count();
    println!(
        "merged walk against PathTiming: {differ} of {} flops differ",
        flops.len()
    );

    let mut out = std::fs::File::create(format!("{}.slacks.tsv", args[8])).unwrap();
    writeln!(out, "flop\tmerged\trise_fall\topensta").unwrap();
    let show = |v: Option<i64>| v.map_or("-".into(), |v| v.to_string());
    for i in 0..flops.len() {
        let sta = sta.get(&name(i)).map_or("-".into(), |v| format!("{v:.0}"));
        writeln!(
            out,
            "{}\t{}\t{}\t{sta}",
            name(i),
            show(slack_merged[i]),
            show(slack_split[i])
        )
        .unwrap();
    }
    for (what, slack) in [("merged", &slack_merged), ("rise/fall", &slack_split)] {
        let pairs: Vec<(usize, f64, f64)> = (0..flops.len())
            .filter_map(|i| Some((i, slack[i]? as f64, *sta.get(&name(i))?)))
            .collect();
        let fails = |v: f64| v < 0.0;
        println!(
            "{what}: {} fail, OpenSTA {}, missed {}, extra {}, worst slack {:.0} (OpenSTA {:.0}), more slack than OpenSTA by >2 ps: {}",
            pairs.iter().filter(|p| fails(p.1)).count(),
            pairs.iter().filter(|p| fails(p.2)).count(),
            pairs.iter().filter(|p| fails(p.2) && !fails(p.1)).count(),
            pairs.iter().filter(|p| fails(p.1) && !fails(p.2)).count(),
            pairs.iter().map(|p| p.1).fold(f64::MAX, f64::min),
            pairs.iter().map(|p| p.2).fold(f64::MAX, f64::min),
            pairs.iter().filter(|p| p.1 > p.2 + 2.0).count(),
        );
        quantiles(
            "  slack minus OpenSTA's, ps",
            pairs.iter().map(|p| p.1 - p.2).collect(),
        );
    }

    // Part 2: the flops that launch the failing paths.
    let find_failing = |design: &Design, slack: &[Option<i64>]| -> Vec<Failing> {
        let fails = (0..flops.len()).filter(|&i| slack[i].is_some_and(|s| s < 0));
        fails
            .map(|flop| {
                let late = design.lateness(flops[flop], period);
                let mut launches = Vec::new();
                let mut worst = NONE;
                for (&pin, &extra) in &late {
                    let Some(&at) = design.launch.get(&pin) else {
                        continue;
                    };
                    let edges = [0, 1].map(|e| extra[e] > NONE / 2 && at[e] + extra[e] > 0);
                    worst = worst.max(at[0] + extra[0]).max(at[1] + extra[1]);
                    let from = flop_of.get(&db.pin2cell[pin]);
                    if let (Some(&from), true) = (from, edges != [false, false]) {
                        launches.push((from as u32, edges));
                    }
                }
                // The backward walk has to agree with the forward one.
                assert_eq!(-worst, slack[flop].unwrap());
                Failing { flop, launches }
            })
            .collect()
    };
    let failing_merged = find_failing(&merged, &slack_merged);
    let failing = find_failing(&split, &slack_split);
    for (what, list) in [("merged", &failing_merged), ("rise/fall", &failing)] {
        if !list.is_empty() {
            let sizes = list.iter().map(|f| f.launches.len() as f64).collect();
            quantiles(
                &format!("{what}: flops launching failing paths, per endpoint"),
                sizes,
            );
        }
    }
    let flops_past =
        |slack: &[Option<i64>], by: i64| slack.iter().flatten().filter(|&&s| s < -by).count();
    println!(
        "paths over two periods: merged {}, rise/fall {}",
        flops_past(&slack_merged, period),
        flops_past(&slack_split, period)
    );

    // The slack of each launching flop's worst path, to compare with `report_checks -from`.
    let mut pairs = std::fs::File::create(format!("{}.pairs.tsv", args[8])).unwrap();
    for f in &failing {
        for (&pin, extra) in &split.lateness(flops[f.flop], period) {
            let Some(at) = split.launch.get(&pin) else {
                continue;
            };
            let slack = -(at[0] + extra[0]).max(at[1] + extra[1]);
            writeln!(
                pairs,
                "{}\t{}\t{slack}",
                db.cellnames[db.pin2cell[pin]].dbg_fmt_hier(),
                name(f.flop)
            )
            .unwrap();
        }
    }

    // What reaches flops from sources that have no launch time.
    let mut other = [[0usize; 4]; 2];
    let fails: Vec<bool> = slack_split
        .iter()
        .map(|s| s.is_some_and(|s| s < 0))
        .collect();
    let mut reach: Vec<[bool; 2]> = vec![[false; 2]; flops.len()];
    // The largest SRAM launch time, clock arrival included, that each flop could take.
    let mut ram_room = Vec::new();
    for i in 0..flops.len() {
        let late = split.lateness(flops[i], period);
        let mut ram_worst = NONE;
        for (&pin, extra) in &late {
            let cell = db.pin2cell[pin];
            if db.pindirect[pin] != Direction::O {
                continue;
            }
            if cell == 0 {
                reach[i][1] = true;
            } else if split.sequential[cell] && !flop_of.contains_key(&cell) {
                reach[i][0] = true;
                ram_worst = ram_worst.max(extra[0]).max(extra[1]);
            }
        }
        let row = &mut other[usize::from(fails[i])];
        row[0] += 1;
        row[1] += usize::from(reach[i][0]);
        row[2] += usize::from(reach[i][1]);
        if ram_worst > NONE / 2 {
            ram_room.push(-ram_worst as f64);
        }
    }
    println!(
        "flops [all, reached from SRAM, reached from inputs]: passing {:?}, failing {:?}",
        &other[0][..3],
        &other[1][..3]
    );
    quantiles(
        "latest SRAM output change that a flop could take, ps after the root clock edge",
        ram_room,
    );

    // Part 3: the run.
    let mut index: HashMap<String, Vec<usize>> = HashMap::new();
    let mut pins = Vec::new();
    for line in std::fs::read_to_string(&args[6]).unwrap().lines() {
        let (name, pin) = line.split_once('\t').unwrap();
        index.entry(name.into()).or_default().push(pins.len());
        pins.push(pin.parse::<usize>().unwrap());
    }
    let mut trace = read_trace(&args[7], &index, pins.len(), "io$clk$i");
    // Traced pins that are flop outputs come first, in flop order.
    for (i, &cell) in flops.iter().enumerate() {
        assert_eq!(db.pin2cell[pins[i]], cell);
    }
    if plant == "bitflip" {
        trace.cycles[2000][3] ^= 1 << 7;
    }
    let sources: Vec<(usize, usize, bool)> = pins
        .iter()
        .enumerate()
        .filter_map(|(i, &pin)| {
            let cell = db.pin2cell[pin];
            let iv = match flop_of.get(&cell) {
                Some(&f) => aig.dffs[&flops[f]].q << 1,
                None => aig.pin2aigpin_iv[pin],
            };
            (iv > 1 && iv != usize::MAX).then_some((i, iv >> 1, iv & 1 != 0))
        })
        .collect();
    let size = aig.num_aigpins + 1;
    let mut values = Values {
        before: vec![false; size],
        after: vec![false; size],
        moves: vec![false; size],
    };
    let mut covered = vec![false; size];
    sources.iter().for_each(|s| covered[s.1] = true);
    for pin in 1..size {
        if let DriverType::InputClockFlag(..) = aig.drivers[pin] {
            values.before[pin] = true;
            values.after[pin] = true;
        } else if !matches!(aig.drivers[pin], DriverType::AndGate(..)) && !covered[pin] {
            println!("  untraced AIG source {pin} {:?}", aig.drivers[pin]);
        }
    }

    // Only the logic in front of failing flops needs arrivals.
    let mut wanted = vec![false; db.num_pins];
    for f in &failing {
        split
            .lateness(flops[f.flop], period)
            .keys()
            .for_each(|&p| wanted[p] = true);
    }
    let cone: Vec<usize> = split.order.iter().copied().filter(|&p| wanted[p]).collect();
    println!(
        "logic in front of failing flops: {} of {} pins",
        cone.len(),
        db.num_pins
    );
    let mut at_moves = vec![NEVER; db.num_pins];
    let mut at_settled = vec![NEVER; db.num_pins];

    let first = 13; // after reset is released
    let mut totals: BTreeMap<&str, (usize, Vec<bool>)> = COUNTS
        .iter()
        .map(|&what| (what, (0, vec![false; flops.len()])))
        .collect();
    let mut count = |what: &str, flop: usize| {
        let entry = totals.get_mut(what).unwrap();
        entry.0 += 1;
        entry.1[flop] = true;
    };
    let mut mismatches = 0usize;
    let mut unsound = 0usize;
    let mut events =
        std::io::BufWriter::new(std::fs::File::create(format!("{}.events.tsv", args[8])).unwrap());
    writeln!(
        events,
        "cycle\tflop\tchanged\tfilter\tglitch_safe_slack_ps\tsettled_slack_ps"
    )
    .unwrap();
    let dump: usize = std::env::var("ARRIVALS").map_or(0, |v| v.parse().unwrap());
    let mut arrivals = std::io::BufWriter::new(
        std::fs::File::create(format!("{}.arrivals.tsv", args[8])).unwrap(),
    );
    writeln!(
        arrivals,
        "cycle\tflop\tstatic_ps\tglitch_safe_ps\tsettled_ps"
    )
    .unwrap();
    let end = if dump > 0 {
        dump.min(trace.cycles.len())
    } else {
        trace.cycles.len()
    };
    let static_at = split.arrivals();
    for k in first..end {
        let changed = |cycle: usize, i: usize| trace.bit(cycle, i) != trace.bit(cycle - 1, i);
        // Planted faults: look one cycle too far back for the launch, or never see one.
        let launched = |i: usize| match plant.as_str() {
            "shift" => changed(k - 2, i),
            "still" => false,
            _ => changed(k - 1, i),
        };
        let kept = |f: &Failing, by_edge: bool| {
            f.launches.iter().any(|&(l, edges)| {
                let edge = usize::from(!trace.bit(k - 1, l as usize));
                launched(l as usize) && (!by_edge || edges[edge])
            })
        };
        for f in &failing_merged {
            if changed(k, f.flop) {
                count("1 merged", f.flop);
                if kept(f, false) {
                    count("2 merged + filter", f.flop);
                }
            }
        }

        for &(i, pin, invert) in &sources {
            // The simulator changes inputs together with the edge that captures them.
            let input = usize::from(db.pin2cell[pins[i]] == 0);
            values.before[pin] = trace.bit(k - 2 + input, i) ^ invert;
            values.after[pin] = trace.bit(k - 1 + input, i) ^ invert;
        }
        values.evaluate(&aig);
        for (i, &cell) in flops.iter().enumerate() {
            let dff = &aig.dffs[&cell];
            let next = if values.of(dff.en_iv).1 {
                values.of(dff.d_iv).1
            } else {
                trace.bit(k - 1, i)
            };
            if next != trace.bit(k, i) {
                mismatches += 1;
                eprintln!("MISMATCH {k} {} {}", name(i), db.celltypes[cell]);
            }
        }
        for &pin in &cone {
            let iv = aig.pin2aigpin_iv[pin];
            let (before, after, moves) = if iv == usize::MAX {
                (false, true, true)
            } else {
                values.of(iv)
            };
            let edge = usize::from(!after);
            let (mut safe, mut settled) = (NEVER, NEVER);
            if let Some(launch) = split.launch.get(&pin) {
                if before != after {
                    safe[edge] = launch[edge];
                    settled = safe;
                }
            } else {
                if moves {
                    safe = latest(&split.fanin[pin], |p| at_moves[p]);
                }
                if before != after {
                    settled[edge] = latest(&split.fanin[pin], |p| at_settled[p])[edge];
                }
            }
            at_moves[pin] = safe;
            at_settled[pin] = settled;
        }
        for f in &failing {
            let safe = split.slack(flops[f.flop], &at_moves, period);
            let settled = split.slack(flops[f.flop], &at_settled, period);
            if dump > 0 && safe.is_some() {
                let pin = split.checks[&flops[f.flop]][0].data;
                let [all, safe, settled] =
                    [&static_at, &at_moves, &at_settled].map(|at| at[pin][0].max(at[pin][1]));
                writeln!(
                    arrivals,
                    "{k}\t{}\t{all}\t{safe}\t{}",
                    name(f.flop),
                    show((settled > NONE / 2).then_some(settled))
                )
                .unwrap();
            }
            let late = safe.is_some_and(|s| s < 0);
            let keep = kept(f, false);
            unsound += usize::from(late && !keep);
            let new_value = changed(k, f.flop);
            if new_value || late {
                let (new_value, keep) = (u8::from(new_value), u8::from(keep));
                writeln!(
                    events,
                    "{k}\t{}\t{new_value}\t{keep}\t{}\t{}",
                    name(f.flop),
                    show(safe),
                    show(settled)
                )
                .unwrap();
            }
            if !new_value {
                if late {
                    count("7 late change that the flop's value doesn't show", f.flop);
                }
                if settled.is_some_and(|s| s < 0) {
                    count("8 same, ignoring glitches", f.flop);
                }
                continue;
            }
            count("3 rise/fall", f.flop);
            if keep {
                count("4 rise/fall + filter", f.flop);
            }
            if kept(f, true) {
                count("4b rise/fall + filter by launch edge", f.flop);
            }
            if late {
                count("5 rise/fall + values, allowing glitches", f.flop);
            }
            if settled.is_some_and(|s| s < 0) {
                count("6 rise/fall + values, ignoring glitches", f.flop);
            }
        }
    }
    println!("next-state mismatches over the run: {mismatches}");
    println!("late changes that the filter would drop: {unsound}");
    for (what, (n, flops)) in &totals {
        println!(
            "{what}: {n} reports, {} flops",
            flops.iter().filter(|&&f| f).count()
        );
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args[0].as_str() {
        "names" => names(&args[1..]),
        "analyse" => analyse(&args[1..]),
        other => panic!("unknown mode {other}"),
    }
}
