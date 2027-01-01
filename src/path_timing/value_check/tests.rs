// SPDX-License-Identifier: Apache-2.0
use super::*;
use crate::aigpdk::AIGPDKLeafPins;
use crate::path_timing::tests::{flop, test_library};
use crate::path_timing::{ClockTree, PathTiming, StaticTiming};
use cell_model_ir::ArcSense;
use netlistdb::{GeneralHierName, NetlistDB};
use rand::{rngs::StdRng, seq::SliceRandom, Rng, SeedableRng};
use std::collections::BTreeSet;

/// `launch` drives `capture` through a chain of buffers and an AND gate, whose
/// other input is `side`. The clock rises on even edges.
struct Bench {
    aig: AIG,
    netlistdb: NetlistDB,
    timing: PathTiming,
    map: IndexMap<usize, u32>,
    words: Vec<u32>,
    xmask: Option<usize>,
}

const EDGES: usize = 8;
/// A slot has a word of values and then a word of X.
const SLOT: usize = 2;

impl Bench {
    /// Clock-to-Q is 300 ps, a buffer 1000 ps and setup 100 ps. Hold is 500 ps.
    fn new(depth: usize, clock_period_ps: u64) -> Self {
        Self::with_capture(
            depth,
            clock_period_ps,
            "DFF capture (.CLK(clk), .D(n), .Q(o));",
        )
    }

    fn with_capture(depth: usize, clock_period_ps: u64, capture: &str) -> Self {
        let mut source = "module top(clk, clk2, d, s, r, o);
  input clk, clk2, d, s, r;
  output o;
  wire b, n, nclk, n0;
  INV inv (.A(clk), .Y(nclk));
  DFF launch (.CLK(clk), .D(d), .Q(n0));
  DFF side (.CLK(clk), .D(s), .Q(b));
"
        .to_string();
        for i in 0..depth {
            let next = i + 1;
            source += &format!("  wire n{next};\n  BUF g{i} (.A(n{i}), .Y(n{next}));\n");
        }
        source += &format!("  AND2_00_0 gate (.A(n{depth}), .B(b), .Y(n));\n  {capture}\n");
        source += "endmodule\n";
        let netlistdb = NetlistDB::from_sverilog_source(&source, None, &AIGPDKLeafPins()).unwrap();
        let aig = AIG::from_netlistdb(&netlistdb);
        let held = (1..=aig.num_aigpins)
            .filter(|&pin| !matches!(aig.drivers[pin], DriverType::AndGate(..)));
        let map: IndexMap<usize, u32> = held.zip(0..).collect();
        let mut library = test_library();
        // A flop with a set and reset has the same timing.
        let dff = library.cells["DFF"].clone();
        library.cells.insert("DFFSR".to_string(), dff);
        let timing = StaticTiming::from_library(&aig, &netlistdb, &map, &library, clock_period_ps)
            .into_path_timing();
        let mut bench = Self {
            aig,
            netlistdb,
            timing,
            map,
            words: vec![0; EDGES * SLOT],
            xmask: None,
        };
        let clocks: Vec<usize> = (1..=bench.aig.num_aigpins)
            .filter(|&pin| matches!(bench.aig.drivers[pin], DriverType::InputClockFlag(..)))
            .collect();
        for flag in clocks {
            let DriverType::InputClockFlag(_, falling) = bench.aig.drivers[flag] else {
                unreachable!()
            };
            (usize::from(falling)..EDGES)
                .step_by(2)
                .for_each(|edge| bench.flip(flag, edge..edge + 1));
        }
        bench
    }

    fn flip(&mut self, aigpin: usize, edges: std::ops::Range<usize>) {
        edges.for_each(|edge| self.words[edge * SLOT] ^= 1 << self.map[&aigpin]);
    }

    fn q(&self, name: &str) -> usize {
        self.aig.dffs[&flop(&self.timing, name).cell].q
    }

    /// Hold a flop at 1 in these slots.
    fn set(mut self, name: &str, slots: std::ops::Range<usize>) -> Self {
        self.flip(self.q(name), slots);
        self
    }

    /// Hold a primary input at 1 in these slots.
    fn input(mut self, name: &str, slots: std::ops::Range<usize>) -> Self {
        let pin = (1..=self.aig.num_aigpins).find(|&pin| match self.aig.drivers[pin] {
            DriverType::InputPort(port) => self.netlistdb.pinnames[port].1.as_str() == name,
            _ => false,
        });
        self.flip(pin.expect("input"), slots);
        self
    }

    fn x(mut self, name: &str, slots: std::ops::Range<usize>) -> Self {
        self.xmask = Some(1);
        slots.for_each(|edge| self.words[edge * SLOT + 1] |= 1 << self.map[&self.q(name)]);
        self
    }

    /// The state, with `capture` taking a new value at each of these edges.
    fn words_with_captures(&self, at: &[usize]) -> Vec<u32> {
        let pos = flop(&self.timing, "capture").state_pos;
        let mut words = self.words.clone();
        for &edge in at {
            for slot in edge + 1..EDGES {
                words[slot * SLOT] ^= 1 << pos;
            }
        }
        words
    }

    fn rules_out(&self, kind: ViolationKind, edge: usize) -> bool {
        let capture = flop(&self.timing, "capture");
        let check = match kind {
            ViolationKind::Setup => &capture.setup,
            ViolationKind::Hold => &capture.hold,
        };
        assert!(fails(check), "nothing to rule out: {check:?}");
        let words = self.words_with_captures(&[edge]);
        let states = States {
            words: &words,
            slot: SLOT,
            xmask: self.xmask,
            first_edge: 0,
            places: None,
        };
        let mut check = self.timing.value_check();
        check.rules_out(&states, edge, capture, kind)
    }

    /// For the report at edge 4. The edge at 2 launches, and shows in slot 3.
    fn rules_out_setup(&self) -> bool {
        self.rules_out(ViolationKind::Setup, 4)
    }
}

/// 30 buffers take 30.3 ns, against a 25 ns clock.
fn late() -> Bench {
    Bench::new(30, 25_000)
}

#[test]
fn a_change_down_the_slow_path_is_late() {
    let bench = late().set("side", 0..8).set("launch", 3..8);
    assert!(!bench.rules_out_setup());
}

#[test]
fn a_change_down_another_path_is_not_late() {
    assert!(late()
        .set("side", 3..8)
        .set("launch", 0..8)
        .rules_out_setup());
    // The slow path moved a period earlier, or moves only after the report.
    assert!(late()
        .set("side", 0..8)
        .set("launch", 1..8)
        .rules_out_setup());
    assert!(late()
        .set("side", 0..8)
        .set("launch", 5..8)
        .rules_out_setup());
}

#[test]
fn a_gate_blocks_only_if_it_stays_shut() {
    assert!(late().set("launch", 3..8).rules_out_setup());
    // Opening or closing in the same cycle could let a glitch through.
    assert!(!late()
        .set("launch", 3..8)
        .set("side", 3..8)
        .rules_out_setup());
    assert!(!late()
        .set("launch", 3..8)
        .set("side", 0..3)
        .rules_out_setup());
}

#[test]
fn a_flop_that_changes_at_another_time_keeps_the_report() {
    // At the falling edge, in the reported cycle and in the one before.
    assert!(!late()
        .set("side", 0..8)
        .set("launch", 4..8)
        .rules_out_setup());
    assert!(!late()
        .set("side", 0..8)
        .set("launch", 2..8)
        .rules_out_setup());
}

#[test]
fn x_keeps_the_report_unless_a_gate_blocks_it() {
    let bench = || late().set("launch", 0..8);
    assert!(bench().set("side", 0..8).rules_out_setup());
    assert!(!bench()
        .set("side", 0..8)
        .x("launch", 3..4)
        .rules_out_setup());
    assert!(bench().x("launch", 3..4).rules_out_setup());
    assert!(!bench().x("side", 3..4).rules_out_setup());
}

#[test]
fn a_report_needs_two_clock_edges() {
    let bench = late().set("side", 0..8);
    assert!(
        !bench.rules_out(ViolationKind::Setup, 0),
        "nothing launched it"
    );
    assert!(
        !bench.rules_out(ViolationKind::Setup, 5),
        "the clock didn't rise"
    );
    assert!(bench.rules_out(ViolationKind::Setup, 2));
}

#[test]
fn a_path_over_two_periods_keeps_the_report() {
    // 30.3 ns and 100 ps of setup are two periods of 15.2 ns.
    assert!(Bench::new(30, 15_200).rules_out_setup());
    assert!(!Bench::new(30, 15_199).rules_out_setup());
}

#[test]
fn hold_looks_at_the_changes_of_the_same_edge() {
    let hold = |bench: Bench| bench.rules_out(ViolationKind::Hold, 4);
    let near = || Bench::new(0, 25_000).set("side", 0..8);
    assert!(!hold(near().set("launch", 5..8)));
    assert!(hold(near().set("launch", 3..8)));
    assert!(
        !hold(near().set("launch", 4..8)),
        "changed at the falling edge"
    );
    // If setup fails too, the logic may not have settled.
    assert!(!hold(Bench::new(0, 250).set("side", 0..8)));
}

#[test]
fn an_active_set_or_reset_keeps_the_report() {
    let reset = || {
        let capture = "DFFSR capture (.CLK(clk), .D(n), .S(1'b1), .R(r), .Q(o));";
        Bench::with_capture(30, 25_000, capture)
    };
    assert!(reset().input("r", 0..8).rules_out_setup());
    assert!(!reset().rules_out_setup());
    assert!(!reset().input("r", 3..8).rules_out_setup(), "released");
}

/// The simulation toggles a clock port after it takes each slot's values, so the port
/// reads 0 throughout.
#[test]
fn a_clock_used_as_data_keeps_the_report() {
    let gated = "wire m; AND2_00_0 g (.A(n), .B(clk), .Y(m));
  DFF capture (.CLK(clk), .D(m), .Q(o));";
    let bench = Bench::with_capture(0, 25_000, gated).set("side", 0..8);
    assert!(!bench.set("launch", 5..8).rules_out(ViolationKind::Hold, 4));

    let reset = "DFFSR capture (.CLK(clk), .D(n), .S(1'b1), .R(nclk), .Q(o));";
    assert!(!Bench::with_capture(30, 25_000, reset).rules_out_setup());
}

#[test]
fn an_input_that_changes_with_the_clock_may_still_let_a_change_through() {
    let gated = "wire m; AND2_00_0 g (.A(n), .B(r), .Y(m));
  DFF capture (.CLK(clk), .D(m), .Q(o));";
    let bench = || {
        Bench::with_capture(0, 25_000, gated)
            .set("side", 0..8)
            .set("launch", 5..8)
    };
    assert!(bench().rules_out(ViolationKind::Hold, 4), "shut all along");
    assert!(bench().input("r", 0..3).rules_out(ViolationKind::Hold, 4));
    assert!(!bench().input("r", 0..4).rules_out(ViolationKind::Hold, 4));
}

#[test]
#[should_panic(expected = "didn't change")]
fn a_report_for_a_flop_that_did_not_change_is_a_mistake() {
    let bench = late();
    let states = States {
        words: &bench.words,
        slot: SLOT,
        xmask: None,
        first_edge: 0,
        places: None,
    };
    let capture = flop(&bench.timing, "capture");
    let mut check = bench.timing.value_check();
    check.rules_out(&states, 4, capture, ViolationKind::Setup);
}

#[test]
fn flops_on_other_clock_edges_keep_the_report() {
    let falling = "DFF capture (.CLK(nclk), .D(n), .Q(o));";
    let bench = Bench::with_capture(30, 25_000, falling);
    assert!(!bench.rules_out(ViolationKind::Setup, 5));
    assert!(!bench.rules_out(ViolationKind::Setup, 4));
}

/// One check serves a whole run, and keeps the last cycle's arrivals.
#[test]
fn the_next_cycle_is_worked_out_again() {
    let bench = late().set("side", 0..8).set("launch", 3..8);
    let capture = flop(&bench.timing, "capture");
    let words = bench.words_with_captures(&[2, 4, 6]);
    let states = States {
        words: &words,
        slot: SLOT,
        xmask: None,
        first_edge: 0,
        places: None,
    };
    let mut check = bench.timing.value_check();
    let mut at = |edge| check.rules_out(&states, edge, capture, ViolationKind::Setup);
    assert_eq!([at(2), at(4), at(4), at(6)], [true, false, false, true]);
}

/// The gate rule, against every value that the inputs can take on the way.
#[test]
fn a_gate_moves_if_some_order_of_changes_moves_it() {
    let bools = [false, true];
    let inputs: Vec<Value> = bools
        .iter()
        .flat_map(|&before| bools.map(|after| (before, after)))
        .flat_map(|(before, after)| bools.map(|glitch| (before, after, glitch)))
        .map(|(before, after, glitch)| Value {
            before,
            after,
            moves: glitch || before != after,
            unsure: false,
            ..Default::default()
        })
        .collect();
    // A moving input is 0 and 1 at some time, and nothing says when.
    let levels = |v: Value| {
        if v.moves {
            vec![false, true]
        } else {
            vec![v.after]
        }
    };
    for &a in &inputs {
        for &b in &inputs {
            let mut seen: Vec<bool> = Vec::new();
            for x in levels(a) {
                seen.extend(levels(b).into_iter().map(|y| x && y));
            }
            let moves = seen.contains(&true) && seen.contains(&false);
            assert_eq!(a.and(b).moves, moves, "{a:?} and {b:?}");
        }
    }
}

/// The clocks of the random circuits: a clock, its falling edge, and one that a flop divides
/// from each.
const CLOCKS: [&str; 4] = ["clk", "clk_n", "gck", "gck_n"];

/// Whether a clock ticks at an edge. The first clock rises on even edges.
fn ticks(clock: usize, edge: usize) -> bool {
    match clock {
        0 => edge % 2 == 0,
        1 => edge % 2 == 1,
        2 => edge % 4 == 0,
        _ => edge % 4 == 1,
    }
}

#[derive(Clone, Copy)]
enum Gate {
    Buf(usize),
    Inv(usize),
    And(usize, usize),
}

/// Flops on each clock, random logic, and a flop on each clock that captures its result.
struct Circuit {
    /// Clock of each source flop. They drive the first nets.
    sources: Vec<usize>,
    /// Each drives the next net.
    gates: Vec<Gate>,
    /// The net and clock of each capturing flop.
    captures: Vec<(usize, usize)>,
}

impl Circuit {
    fn new(rng: &mut StdRng) -> Self {
        let sources: Vec<usize> = (0..8).map(|i| i % 4).collect();
        let mut gates = Vec::new();
        for i in 0..rng.gen_range(4..16) {
            let nets = sources.len() + i;
            // Mostly the newest nets, for some long paths.
            let mut net = || rng.gen_range(nets.saturating_sub(5)..nets);
            let (a, b) = (net(), net());
            gates.push(match rng.gen_range(0..5) {
                0 | 1 => Gate::Buf(a),
                2 => Gate::Inv(a),
                _ => Gate::And(a, b),
            });
        }
        let nets = sources.len() + gates.len();
        let captures = (0..12).map(|i| (rng.gen_range(0..nets), i % 4)).collect();
        Self {
            sources,
            gates,
            captures,
        }
    }

    fn verilog(&self) -> String {
        let nets = self.sources.len() + self.gates.len();
        let mut v = "module top(clk, d, o);
  input clk, d;
  output o;
  wire clk_n, div, div_n, gck;
  INV i0 (.A(clk), .Y(clk_n));
  INV i1 (.A(div), .Y(div_n));
  DFF divider (.CLK(clk), .D(div_n), .Q(div));
  BUF b0 (.A(div), .Y(gck));
  wire div2, div2_n, gck_n;
  INV i2 (.A(div2), .Y(div2_n));
  DFF divider2 (.CLK(clk_n), .D(div2_n), .Q(div2));
  BUF b1 (.A(div2), .Y(gck_n));
"
        .to_string();
        (0..nets).for_each(|net| v += &format!("  wire n{net};\n"));
        for (i, &clock) in self.sources.iter().enumerate() {
            v += &format!("  DFF s{i} (.CLK({}), .D(d), .Q(n{i}));\n", CLOCKS[clock]);
        }
        for (i, gate) in self.gates.iter().enumerate() {
            let y = self.sources.len() + i;
            v += &match gate {
                Gate::Buf(a) => format!("  BUF g{i} (.A(n{a}), .Y(n{y}));\n"),
                Gate::Inv(a) => format!("  INV g{i} (.A(n{a}), .Y(n{y}));\n"),
                Gate::And(a, b) => format!("  AND2_00_0 g{i} (.A(n{a}), .B(n{b}), .Y(n{y}));\n"),
            };
        }
        for (i, &(net, clock)) in self.captures.iter().enumerate() {
            let clock = CLOCKS[clock];
            v += &format!("  wire q{i};\n  DFF c{i} (.CLK({clock}), .D(n{net}), .Q(q{i}));\n");
        }
        v + "  BUF last (.A(q0), .Y(o));\nendmodule\n"
    }

    /// When each net changes, in ps, if the sources change at these edges. An output takes 300
    /// ps to rise from a flop and 200 to fall.
    fn waves(
        &self,
        initial: &[bool],
        changes: &[Vec<usize>],
        half_ps: i64,
        (rise, fall): (i64, i64),
    ) -> Vec<Wave> {
        let mut waves: Vec<Wave> = Vec::new();
        for (&start, edges) in initial.iter().zip(changes) {
            let mut value = start;
            let mut times = Vec::new();
            for &edge in edges {
                value = !value;
                times.push(edge as i64 * half_ps + if value { 300 } else { 200 });
            }
            waves.push(Wave { start, times });
        }
        for gate in &self.gates {
            let wave = match *gate {
                Gate::Buf(a) => Wave::of(&[&waves[a]], |v| v[0], rise, fall),
                Gate::Inv(a) => Wave::of(&[&waves[a]], |v| !v[0], 0, 0),
                Gate::And(a, b) => Wave::of(&[&waves[a], &waves[b]], |v| v[0] && v[1], 0, 0),
            };
            waves.push(wave);
        }
        waves
    }
}

struct Wave {
    start: bool,
    /// When it changes.
    times: Vec<i64>,
}

impl Wave {
    fn at(&self, time: i64) -> bool {
        self.start ^ (self.times.iter().filter(|&&t| t <= time).count() % 2 == 1)
    }

    fn of(inputs: &[&Wave], gate: impl Fn(&[bool]) -> bool, rise: i64, fall: i64) -> Self {
        let value = |time| gate(&inputs.iter().map(|wave| wave.at(time)).collect::<Vec<_>>());
        let events: BTreeSet<i64> = inputs.iter().flat_map(|w| w.times.clone()).collect();
        let start = value(i64::MIN);
        let mut last = start;
        let mut times: Vec<i64> = Vec::new();
        for event in events {
            if value(event) == last {
                continue;
            }
            last = !last;
            let time = event + if last { rise } else { fall };
            // A pulse that the slower edge swallows.
            if times.last().is_some_and(|&t| t >= time) {
                times.pop();
            } else {
                times.push(time);
            }
        }
        Wave { start, times }
    }
}

/// Simulates random circuits event by event, and checks that a report is kept whenever data
/// really changes too close to its edge.
#[test]
fn a_real_violation_is_never_ruled_out() {
    const EDGES: usize = 24;
    let mut rng = StdRng::seed_from_u64(11);
    // Real and ruled out, for setup and hold.
    let (mut real, mut ruled_out) = ([0; 2], [0; 2]);
    let mut across = [0; 2];
    for _ in 0..400 {
        let circuit = Circuit::new(&mut rng);
        let period_ps = rng.gen_range(6..40) * 200;
        let half_ps = period_ps as i64 / 2;
        let activity = *[0.1, 0.3, 0.9].choose(&mut rng).unwrap();
        // A buffer's times to rise and fall.
        let (rise, fall) = *[(1000, 800), (300, 1500)].choose(&mut rng).unwrap();
        let mut library = test_library();
        let arcs = &mut library.cells["BUF"].pins.get_mut("Y").unwrap().timing_arcs;
        arcs[0].cell_rise_ps = Some(rise);
        arcs[0].cell_fall_ps = Some(fall);
        arcs[0].sense = ArcSense::Positive;
        let buffer = (rise as i64, fall as i64);
        let netlistdb =
            NetlistDB::from_sverilog_source(&circuit.verilog(), None, &AIGPDKLeafPins()).unwrap();
        let descriptor = crate::bundled_descriptors::load("aigpdk").unwrap();
        let aig = AIG::from_netlistdb_with_cells_and_descriptor(
            &netlistdb,
            None,
            Some(&descriptor),
            &["gck".to_string(), "gck_n".to_string()],
        );
        let cell = |name: &str| {
            let mut cells = aig.dffs.keys();
            *(cells.find(|&&c| netlistdb.cellnames[c].dbg_fmt_hier() == name)).unwrap()
        };
        let edge_of = |name: &str| aig.clock_edge_of_cell(&netlistdb, cell(name)).unwrap();
        let mut tree = ClockTree::new(period_ps);
        tree.add_input(edge_of("s0").source, period_ps);
        tree.add_divided(edge_of("s2").source, 2 * period_ps, [edge_of("divider"); 2]);
        tree.add_divided(
            edge_of("s3").source,
            2 * period_ps,
            [edge_of("divider2"); 2],
        );
        let held = (1..=aig.num_aigpins)
            .filter(|&pin| !matches!(aig.drivers[pin], DriverType::AndGate(..)));
        let map: IndexMap<usize, u32> = held.zip(0..).collect();
        let clocking = Clocking::Several(tree);
        let timing = StaticTiming::from_library(&aig, &netlistdb, &map, &library, clocking)
            .into_path_timing();

        // The sources change at some of their clock's edges.
        let initial: Vec<bool> = circuit.sources.iter().map(|_| rng.gen()).collect();
        let changes: Vec<Vec<usize>> = (circuit.sources.iter())
            .map(|&clock| {
                let edges = (0..EDGES).filter(|&edge| ticks(clock, edge));
                edges.filter(|_| rng.gen_bool(activity)).collect()
            })
            .collect();
        let slot = map.len().div_ceil(32);
        let mut words = vec![0u32; (EDGES + 1) * slot];
        let mut put = |edge: usize, pin: usize, value: bool| {
            let pos = map[&pin] as usize;
            words[edge * slot + pos / 32] |= u32::from(value) << (pos % 32);
        };
        for edge in 0..=EDGES {
            for pin in 1..=aig.num_aigpins {
                if let DriverType::InputClockFlag(_, falling) = aig.drivers[pin] {
                    put(edge, pin, ticks(usize::from(falling), edge));
                }
            }
            // They're 1 after the edges where their clocks rise.
            put(
                edge,
                aig.dffs[&cell("divider")].q,
                matches!(edge % 4, 1 | 2),
            );
            put(
                edge,
                aig.dffs[&cell("divider2")].q,
                matches!(edge % 4, 2 | 3),
            );
            for (i, &start) in initial.iter().enumerate() {
                let count = changes[i].iter().filter(|&&at| at < edge).count();
                put(
                    edge,
                    aig.dffs[&cell(&format!("s{i}"))].q,
                    start ^ (count % 2 == 1),
                );
            }
        }

        let mut check = timing.value_check();
        for edge in 8..EDGES {
            let now = edge as i64 * half_ps;
            let launched = |keep: &dyn Fn(usize) -> bool| -> Vec<Vec<usize>> {
                let kept =
                    |edges: &Vec<usize>| edges.iter().copied().filter(|&e| keep(e)).collect();
                changes.iter().map(kept).collect()
            };
            let before = circuit.waves(&initial, &launched(&|e| e < edge), half_ps, buffer);
            let both = circuit.waves(&initial, &launched(&|e| e <= edge), half_ps, buffer);
            for (i, &(net, clock)) in circuit.captures.iter().enumerate() {
                if !ticks(clock, edge) {
                    continue;
                }
                let capture = flop(&timing, &format!("c{i}"));
                // The report says that it took a new value at this edge.
                let pos = capture.state_pos as usize;
                let mut words = words.clone();
                (edge + 1..=EDGES).for_each(|e| words[e * slot + pos / 32] ^= 1 << (pos % 32));
                let states = States {
                    words: &words,
                    slot,
                    xmask: None,
                    first_edge: 0,
                    places: None,
                };
                let late = before[net].times.iter().any(|&t| t > now - 100);
                // Data that was late anyway is setup's problem.
                let early = !late && both[net].times.iter().any(|&t| t > now && t < now + 500);
                let kinds = [
                    (ViolationKind::Setup, &capture.setup, late),
                    (ViolationKind::Hold, &capture.hold, early),
                ];
                for (k, (kind, slack, violated)) in kinds.into_iter().enumerate() {
                    if !fails(slack) {
                        // Then nothing is reported, so the slack has to be right too.
                        assert!(
                            !violated,
                            "{kind:?} of c{i} passes but fails at edge {edge}"
                        );
                        continue;
                    }
                    let is_ruled_out = check.rules_out(&states, edge, capture, kind);
                    let verilog = || circuit.verilog();
                    assert!(
                        !(is_ruled_out && violated),
                        "{kind:?} of c{i} at edge {edge}, {period_ps} ps\n{}",
                        verilog()
                    );
                    real[k] += usize::from(violated);
                    ruled_out[k] += usize::from(is_ruled_out);
                    across[k] += usize::from(!is_ruled_out && !violated);
                }
            }
        }
    }
    eprintln!("real {real:?}, ruled out {ruled_out:?}, kept anyway {across:?}");
    for count in [real, ruled_out].concat() {
        assert!(count > 50, "real {real:?}, ruled out {ruled_out:?}");
    }
}

/// A gate changes with the last of its inputs that move, and more than once if one does.
#[test]
fn a_gate_keeps_the_last_launch() {
    let moving = |launched_ps, repeats| Value {
        after: true,
        moves: true,
        launched_ps: Some(launched_ps),
        repeats,
        ..Default::default()
    };
    let both = moving(700, false).and(moving(300, true));
    assert_eq!((both.launched_ps, both.repeats), (Some(300), true));
    let steady = Value {
        moves: false,
        ..moving(300, false)
    };
    assert_eq!(moving(700, false).and(steady).launched_ps, Some(700));
}
