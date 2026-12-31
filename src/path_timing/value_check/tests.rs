// SPDX-License-Identifier: Apache-2.0
use super::*;
use crate::aigpdk::AIGPDKLeafPins;
use crate::path_timing::tests::{flop, test_library};
use crate::path_timing::PathTiming;
use netlistdb::NetlistDB;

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
        let timing = PathTiming::from_library(&aig, &netlistdb, &map, &library, clock_period_ps);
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
