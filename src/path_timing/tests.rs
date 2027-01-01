// SPDX-License-Identifier: Apache-2.0
use super::*;
use crate::aigpdk::AIGPDKLeafPins;
use crate::sky130::SKY130LeafPins;
use cell_model_ir::{ArcSense, ClockEdge}; // rather than the timing IR's
use timing_ir::*;

/// Give each distinct pair of flop input and enable a state bit, as the script
/// builder does. The map is from flop outputs.
fn place_flops(aig: &AIG) -> IndexMap<usize, u32> {
    let mut bits = IndexMap::new();
    let mut place = |dff: &crate::aig::DFF| {
        let next = bits.len() as u32;
        (dff.q, *bits.entry((dff.d_iv, dff.en_iv)).or_insert(next))
    };
    aig.dffs.values().map(&mut place).collect()
}

pub(super) fn flop<'a>(timing: &'a PathTiming, name: &str) -> &'a FlopTiming {
    timing.flops().find(|f| f.name == name).expect("flop")
}

/// Setup 100 ps, hold 500 ps, clock-to-Q 200 to 300 ps, buffers 800 to 1000 ps.
pub(super) fn test_library() -> TimingLibrary {
    let arc = |from: &str, kind, rise, fall| LibraryArc {
        related_pin: from.to_string(),
        kind,
        rise_ps: Some(rise),
        fall_ps: Some(fall),
        sense: ArcSense::Either,
    };
    let delay = |from, kind, rise, fall| arc(from, ArcKind::Delay(kind), rise, fall);
    let check = |kind, ps| arc("CLK", ArcKind::Constraint(kind, ClockEdge::Rising), ps, ps);
    let cell = |pins: Vec<(&str, Vec<LibraryArc>)>| CellTiming {
        pins: pins
            .into_iter()
            .map(|(name, arcs)| (name.to_string(), arcs))
            .collect(),
        ..Default::default()
    };
    let mut library = TimingLibrary::default();
    library.cells.insert(
        "BUF".to_string(),
        cell(vec![(
            "Y",
            vec![delay("A", DelayKind::Combinational, 1000, 800)],
        )]),
    );
    library.cells.insert(
        "DFF".to_string(),
        cell(vec![
            (
                "D",
                vec![
                    check(ConstraintKind::Setup, 100),
                    check(ConstraintKind::Hold, 500),
                ],
            ),
            ("Q", vec![delay("CLK", DelayKind::ClockToOutput, 300, 200)]),
        ]),
    );
    library
}

/// `launch` drives `capture` through a chain of gates. Clock-to-Q is 300 ps
/// rising and 200 falling, a gate's output takes 1000 rising and 800 falling, and
/// setup is 100 rising and 400 falling.
fn chain_timing(gate: &str, senses: &[ArcSense], depth: usize) -> FlopTiming {
    let mut library = test_library();
    let mut cell = library.cells["BUF"].clone();
    let arcs = cell.pins.get_mut("Y").unwrap();
    let arc = arcs[0].clone();
    *arcs = senses
        .iter()
        .map(|&sense| LibraryArc {
            sense,
            ..arc.clone()
        })
        .collect();
    library.cells.insert(gate.to_string(), cell);
    let checks = &mut library.cells["DFF"].pins["D"];
    checks[0].fall_ps = Some(400);

    let mut source = "module top(clk, d, o);
  input clk, d;
  output o;
  wire n0;
  DFF launch (.CLK(clk), .D(d), .Q(n0));
"
    .to_string();
    for i in 0..depth {
        let next = i + 1;
        source += &format!("  wire n{next};\n  {gate} g{i} (.A(n{i}), .Y(n{next}));\n");
    }
    source += &format!("  DFF capture (.CLK(clk), .D(n{depth}), .Q(o));\nendmodule\n");
    let netlistdb = NetlistDB::from_sverilog_source(&source, None, &AIGPDKLeafPins()).unwrap();
    let aig = AIG::from_netlistdb(&netlistdb);
    let map = place_flops(&aig);
    let timing =
        StaticTiming::from_library(&aig, &netlistdb, &map, &library, 25_000).into_path_timing();
    flop(&timing, "capture").clone()
}

#[test]
fn an_inverter_chain_alternates_edges() {
    let capture = chain_timing("INV", &[ArcSense::Negative], 2);
    // Rising: 300 + 800 + 1000, then 100 of setup. Falling: 200 + 1000 + 800,
    // then 400, which is the worse of the two.
    let setup = capture.setup.unwrap();
    assert_eq!((setup.arrival_ps, setup.constraint_ps), (2000, 400));
    // Both edges need the same hold time, so the earlier one is worse.
    assert_eq!(capture.hold.unwrap().arrival_ps, 2000);

    // With one more inverter, falling comes from the rising launch.
    let setup = chain_timing("INV", &[ArcSense::Negative], 3).setup.unwrap();
    assert_eq!((setup.arrival_ps, setup.constraint_ps), (2900, 400));
}

#[test]
fn a_buffer_chain_keeps_its_edges() {
    let capture = chain_timing("BUF", &[ArcSense::Positive], 2);
    // Rising: 300 + 2000 + 100. Falling: 200 + 1600 + 400.
    let setup = capture.setup.unwrap();
    assert_eq!((setup.arrival_ps, setup.constraint_ps), (2300, 100));
    assert_eq!(capture.hold.unwrap().arrival_ps, 1800);
}

/// An arc with no sense takes the worst of both input edges, and so does a gate
/// such as an XOR that has an arc of each sense.
#[test]
fn an_arc_without_a_sense_takes_the_worst_edge() {
    for senses in [
        &[ArcSense::Either][..],
        &[ArcSense::Positive, ArcSense::Negative],
    ] {
        let capture = chain_timing("INV", senses, 2);
        // Latest falling: 300 + 1000 + 800. Earliest falling: 200 + 800 + 800.
        let setup = capture.setup.unwrap();
        assert_eq!((setup.arrival_ps, setup.constraint_ps), (2100, 400));
        assert_eq!(capture.hold.unwrap().arrival_ps, 1800);
    }
}

/// `launch` drives `near` directly, `held` through two buffers and `far`
/// through `depth` buffers. `launch` itself is fed by a primary input.
fn library_timing(depth: usize, clock_period_ps: u64) -> (AIG, PathTiming) {
    let mut chain = String::new();
    for i in 0..depth {
        let from = if i == 0 {
            "q".to_string()
        } else {
            format!("n{}", i - 1)
        };
        chain += &format!("  wire n{i};\n  BUF chain{i} (.A({from}), .Y(n{i}));\n");
    }
    let source = format!(
        "module top(clk, d, o1, o2, o3);
  input clk;
  input d;
  output o1;
  output o2;
  output o3;
  wire q;
  wire h0;
  wire h1;
{chain}
  DFF launch (.CLK(clk), .D(d), .Q(q));
  DFF near (.CLK(clk), .D(q), .Q(o1));
  BUF hold0 (.A(q), .Y(h0));
  BUF hold1 (.A(h0), .Y(h1));
  DFF held (.CLK(clk), .D(h1), .Q(o2));
  DFF far (.CLK(clk), .D(n{}), .Q(o3));
endmodule
",
        depth - 1
    );
    let netlistdb = NetlistDB::from_sverilog_source(&source, None, &AIGPDKLeafPins()).unwrap();
    let aig = AIG::from_netlistdb(&netlistdb);
    let map = place_flops(&aig);
    let timing =
        StaticTiming::from_library(&aig, &netlistdb, &map, &test_library(), clock_period_ps)
            .into_path_timing();
    (aig, timing)
}

#[test]
fn branches_before_a_buffer_are_timed_separately() {
    let (aig, timing) = library_timing(3, 25_000);
    // The AIG sees one signal here, so all three flops share a state bit.
    let inputs: BTreeSet<usize> = aig.dffs.values().map(|d| d.d_iv).collect();
    assert_eq!(inputs.len(), 2, "launch, and the other three");

    let near = flop(&timing, "near").hold.unwrap();
    assert_eq!((near.arrival_ps, near.slack_ps), (200, -300));
    let held = flop(&timing, "held").hold.unwrap();
    assert_eq!((held.arrival_ps, held.slack_ps), (1800, 1300));
    let setup = flop(&timing, "held").setup.unwrap();
    assert_eq!((setup.arrival_ps, setup.slack_ps), (2300, 22_600));

    let pos = flop(&timing, "near").state_pos;
    assert_eq!(timing.violation_masks(1), [0, 1 << pos]);
    let failing: Vec<_> = timing.failures(ViolationKind::Hold, 0, u32::MAX).collect();
    assert_eq!(failing.len(), 1);
    assert_eq!(failing[0].0.site(), format!("near[bit {pos}] [word=0]"));
    assert!(timing
        .failures(ViolationKind::Hold, 0, !(1 << pos))
        .next()
        .is_none());
}

/// #281: the kernel forgot arrivals at every boomerang stage, so a path like
/// this one passed.
#[test]
fn a_path_longer_than_the_clock_fails_setup() {
    let (_, timing) = library_timing(30, 25_000);
    let far = flop(&timing, "far").setup.unwrap();
    assert_eq!((far.arrival_ps, far.slack_ps), (30_300, -5_400));

    // Longer than the 65.5 ns that 16 bits of picoseconds can hold.
    let (_, timing) = library_timing(100, 25_000);
    assert_eq!(flop(&timing, "far").setup.unwrap().arrival_ps, 100_300);
}

#[test]
fn paths_from_inputs_are_not_checked() {
    let (_, timing) = library_timing(1, 25_000);
    let launch = flop(&timing, "launch");
    assert!(launch.setup.is_none() && launch.hold.is_none());
}

fn inv_chain_timing(clock_arrivals: &[(&str, f64)], clock_period_ps: u64) -> PathTiming {
    let path = std::path::Path::new("tests/timing_test/sky130_timing/inv_chain.v");
    let netlistdb = NetlistDB::from_sverilog_file(path, None, &SKY130LeafPins).unwrap();
    ir_chain(&netlistdb, clock_arrivals, false, clock_period_ps)
}

fn ir_chain(
    netlistdb: &NetlistDB,
    clock_arrivals: &[(&str, f64)],
    per_edge: bool,
    clock_period_ps: u64,
) -> PathTiming {
    let aig = AIG::from_netlistdb(netlistdb);
    let buffer = build_inv_chain_ir(clock_arrivals, per_edge);
    let ir = root_as_timing_ir(&buffer).unwrap();
    let map = place_flops(&aig);
    StaticTiming::from_ir(&aig, netlistdb, &map, &ir, clock_period_ps, 0, None).into_path_timing()
}

/// Two registers on one data bus, written by different gated clocks.
#[test]
fn flops_with_one_input_and_two_enables_have_their_own_bits() {
    let source = "module top(clk, e0, e1, o0, o1);
  input clk, e0, e1;
  output o0, o1;
  wire q, c0, c1;
  DFF launch (.CLK(clk), .D(o0), .Q(q));
  CKLNQD gate0 (.CP(clk), .E(e0), .Q(c0));
  CKLNQD gate1 (.CP(clk), .E(e1), .Q(c1));
  DFF r0 (.CLK(c0), .D(q), .Q(o0));
  DFF r1 (.CLK(c1), .D(q), .Q(o1));
endmodule
";
    let netlistdb = NetlistDB::from_sverilog_source(source, None, &AIGPDKLeafPins()).unwrap();
    let aig = AIG::from_netlistdb(&netlistdb);
    let map = place_flops(&aig);
    let timing = StaticTiming::from_library(&aig, &netlistdb, &map, &test_library(), 25_000)
        .into_path_timing();
    let (r0, r1) = (flop(&timing, "r0"), flop(&timing, "r1"));
    assert_ne!(r0.state_pos, r1.state_pos);
    for reg in [r0, r1] {
        let mut failing = timing.failures(ViolationKind::Hold, 0, 1 << reg.state_pos);
        assert_eq!(failing.next().unwrap().0.name, reg.name);
        assert!(failing.next().is_none());
    }
}

/// A library that lists a gate but has no delays for it.
#[test]
fn paths_through_a_gate_without_delays_are_checked() {
    let source = "module top(clk, d, o);
  input clk, d;
  output o;
  wire q, n;
  DFF launch (.CLK(clk), .D(d), .Q(q));
  BUF gate (.A(q), .Y(n));
  DFF capture (.CLK(clk), .D(n), .Q(o));
endmodule
";
    let netlistdb = NetlistDB::from_sverilog_source(source, None, &AIGPDKLeafPins()).unwrap();
    let aig = AIG::from_netlistdb(&netlistdb);
    let mut library = test_library();
    let gate = library.cells.get_mut("BUF").unwrap();
    gate.pins.get_mut("Y").unwrap().clear();
    let timing = StaticTiming::from_library(&aig, &netlistdb, &place_flops(&aig), &library, 25_000)
        .into_path_timing();
    let capture = flop(&timing, "capture");
    assert_eq!(capture.setup.unwrap().arrival_ps, 300);
    assert_eq!(capture.hold.unwrap().arrival_ps, 200);
}

/// Liberty allows several pins in one `related_pin`, for checks as well as delays.
#[test]
fn a_check_against_several_pins_counts_for_each() {
    let source = "module top(clk, d, o);
  input clk, d;
  output o;
  wire q;
  DFF launch (.CLK(clk), .D(d), .Q(q));
  DFF capture (.CLK(clk), .D(q), .Q(o));
endmodule
";
    let netlistdb = NetlistDB::from_sverilog_source(source, None, &AIGPDKLeafPins()).unwrap();
    let aig = AIG::from_netlistdb(&netlistdb);
    let mut library = test_library();
    for check in &mut library.cells["DFF"].pins["D"] {
        check.related_pin = "GATE CLK".to_string();
    }
    let timing = StaticTiming::from_library(&aig, &netlistdb, &place_flops(&aig), &library, 25_000)
        .into_path_timing();
    let capture = flop(&timing, "capture");
    assert_eq!(capture.setup.unwrap().constraint_ps, 100);
    assert_eq!(capture.hold.unwrap().constraint_ps, 500);
}

#[test]
fn ir_chain_adds_up_cells_and_wires() {
    // Slowest: 350 clock-to-Q, 827 through the inverters, 161 of wire.
    // Fastest: 330, 667 and 161.
    let timing = inv_chain_timing(&[], 10_000);
    let out = flop(&timing, "dff_out");
    let setup = out.setup.unwrap();
    assert_eq!((setup.arrival_ps, setup.constraint_ps), (1338, 85));
    assert_eq!(setup.slack_ps, 10_000 - 1338 - 85);
    let hold = out.hold.unwrap();
    // A negative hold time loosens the check.
    assert_eq!((hold.arrival_ps, hold.constraint_ps), (1158, -28));
    assert_eq!(hold.slack_ps, 1186);
    assert!(timing
        .failures(ViolationKind::Setup, 0, u32::MAX)
        .next()
        .is_none());

    let timing = inv_chain_timing(&[], 1_400);
    let failing: Vec<_> = timing.failures(ViolationKind::Setup, 0, u32::MAX).collect();
    assert_eq!(failing.len(), 1);
    assert_eq!(
        (failing[0].0.name.as_str(), failing[0].1.slack_ps),
        ("dff_out", -23)
    );
}

/// The same chain with senses, a last wire that is 10 ps slower to fall, and a
/// check for falling data of 120 ps setup and -40 ps hold.
#[test]
fn ir_edges_are_timed_separately() {
    let path = std::path::Path::new("tests/timing_test/sky130_timing/inv_chain.v");
    let netlistdb = NetlistDB::from_sverilog_file(path, None, &SKY130LeafPins).unwrap();
    let timing = ir_chain(&netlistdb, &[], true, 10_000);
    let out = flop(&timing, "dff_out");
    // Rising: 350 + 747 + 161. Falling: 330 + 747 + 171.
    let setup = out.setup.unwrap();
    assert_eq!((setup.arrival_ps, setup.constraint_ps), (1248, 120));
    let hold = out.hold.unwrap();
    assert_eq!((hold.arrival_ps, hold.constraint_ps), (1258, -28));
}

/// A cell that the IR leaves out must not affect others of the same type.
#[test]
fn an_uncovered_cell_leaves_its_type_alone() {
    let path = std::path::Path::new("tests/timing_test/sky130_timing/inv_chain.v");
    let source = std::fs::read_to_string(path).unwrap();
    let spare =
        "  wire spare;\n  sky130_fd_sc_hd__inv_1 spare_inv (.A(CLK), .Y(spare));\nendmodule";
    let source = source.replacen("endmodule", spare, 1);
    let netlistdb = NetlistDB::from_sverilog_source(&source, None, &SKY130LeafPins).unwrap();
    let timing = ir_chain(&netlistdb, &[], false, 10_000);
    assert_eq!(flop(&timing, "dff_out").setup.unwrap().arrival_ps, 1338);
}

#[test]
fn clock_skew_counts_at_both_ends() {
    let timing = inv_chain_timing(&[("dff_in", 100.0), ("dff_out", 230.0)], 10_000);
    let out = flop(&timing, "dff_out");
    assert_eq!(out.setup.unwrap().arrival_ps, 1338 + 100 - 230);
    assert_eq!(out.hold.unwrap().slack_ps, 1186 + 100 - 230);

    // The same delay on both clocks changes nothing.
    let timing = inv_chain_timing(&[("dff_in", 2000.0), ("dff_out", 2000.0)], 10_000);
    assert_eq!(flop(&timing, "dff_out").hold.unwrap().slack_ps, 1186);
}

/// An IR with the delays of `tests/timing_test/inv_chain_pnr/inv_chain_test.sdf`,
/// and a clock arrival for each flop given. `per_edge` adds what IR 0.3 can say
/// about edges; see `ir_edges_are_timed_separately`.
fn build_inv_chain_ir(clock_arrivals: &[(&str, f64)], per_edge: bool) -> Vec<u8> {
    // SDF typ values per inverter, picosecond IOPATH (rise, fall):
    // index → (rise_typ_ps, fall_typ_ps)
    let inv_iopath: [(f64, f64); 16] = [
        (50.0, 40.0),
        (52.0, 42.0),
        (51.0, 41.0),
        (53.0, 43.0),
        (50.0, 40.0),
        (54.0, 44.0),
        (51.0, 41.0),
        (52.0, 42.0),
        (50.0, 40.0),
        (53.0, 43.0),
        (51.0, 41.0),
        (54.0, 44.0),
        (52.0, 42.0),
        (51.0, 41.0),
        (50.0, 40.0),
        (53.0, 43.0),
    ];

    // SDF wire delays (rise typ used as the single IR value).
    // (from_pin, to_pin, delay_ps)
    let wires: [(&'static str, &'static str, f64); 17] = [
        ("dff_in/Q", "i0/A", 15.0),
        ("i0/Y", "i1/A", 8.0),
        ("i1/Y", "i2/A", 9.0),
        ("i2/Y", "i3/A", 8.0),
        ("i3/Y", "i4/A", 10.0),
        ("i4/Y", "i5/A", 8.0),
        ("i5/Y", "i6/A", 9.0),
        ("i6/Y", "i7/A", 8.0),
        ("i7/Y", "i8/A", 11.0),
        ("i8/Y", "i9/A", 8.0),
        ("i9/Y", "i10/A", 9.0),
        ("i10/Y", "i11/A", 8.0),
        ("i11/Y", "i12/A", 10.0),
        ("i12/Y", "i13/A", 8.0),
        ("i13/Y", "i14/A", 9.0),
        ("i14/Y", "i15/A", 8.0),
        ("i15/Y", "dff_out/D", 15.0),
    ];

    let mut b = flatbuffers::FlatBufferBuilder::with_capacity(4096);

    // Single corner.
    let cn = b.create_string("default");
    let cp = b.create_string("typ");
    let corner = Corner::create(
        &mut b,
        &CornerArgs {
            name: Some(cn),
            process: Some(cp),
            voltage: 1.8,
            temperature: 25.0,
        },
    );
    let corners_vec = b.create_vector(&[corner]);

    let prov_t = b.create_string("test");
    let prov_f = b.create_string("inv_chain_synthetic");
    let prov = Provenance::create(
        &mut b,
        &ProvenanceArgs {
            source_tool: Some(prov_t),
            source_file: Some(prov_f),
            origin: Origin::Asserted,
        },
    );
    let cond_empty = b.create_string("");

    // Helper: build a per-arc TimingValue vector with a given max ps.
    macro_rules! tv_vec {
        ($b:expr, $ps:expr) => {{
            let arr = [TimingValue::new(0, $ps, $ps, $ps)];
            $b.create_vector(&arr)
        }};
    }

    // Build timing arcs.
    let mut arcs_offsets = Vec::new();
    for (idx, (rise_ps, fall_ps)) in inv_iopath.iter().enumerate() {
        let ci = b.create_string(&format!("i{}", idx));
        let dp = b.create_string("A");
        let lp = b.create_string("Y");
        let rv = tv_vec!(b, *rise_ps);
        let fv = tv_vec!(b, *fall_ps);
        arcs_offsets.push(TimingArc::create(
            &mut b,
            &TimingArcArgs {
                cell_instance: Some(ci),
                driver_pin: Some(dp),
                load_pin: Some(lp),
                rise_delay: Some(rv),
                fall_delay: Some(fv),
                condition: Some(cond_empty),
                provenance: Some(prov),
                sense: if per_edge {
                    timing_ir::ArcSense::Negative
                } else {
                    timing_ir::ArcSense::Unknown
                },
            },
        ));
    }
    // dff_in CLK→Q (350, 330)
    {
        let ci = b.create_string("dff_in");
        let dp = b.create_string("CLK");
        let lp = b.create_string("Q");
        let rv = tv_vec!(b, 350.0);
        let fv = tv_vec!(b, 330.0);
        arcs_offsets.push(TimingArc::create(
            &mut b,
            &TimingArcArgs {
                cell_instance: Some(ci),
                driver_pin: Some(dp),
                load_pin: Some(lp),
                rise_delay: Some(rv),
                fall_delay: Some(fv),
                condition: Some(cond_empty),
                provenance: Some(prov),
                ..Default::default()
            },
        ));
    }
    // dff_out CLK→Q (360, 340)
    {
        let ci = b.create_string("dff_out");
        let dp = b.create_string("CLK");
        let lp = b.create_string("Q");
        let rv = tv_vec!(b, 360.0);
        let fv = tv_vec!(b, 340.0);
        arcs_offsets.push(TimingArc::create(
            &mut b,
            &TimingArcArgs {
                cell_instance: Some(ci),
                driver_pin: Some(dp),
                load_pin: Some(lp),
                rise_delay: Some(rv),
                fall_delay: Some(fv),
                condition: Some(cond_empty),
                provenance: Some(prov),
                ..Default::default()
            },
        ));
    }
    let arcs_vec = b.create_vector(&arcs_offsets);

    // Build interconnects.
    let mut ic_offsets = Vec::new();
    for (from, to, delay_ps) in wires.iter() {
        let net = b.create_string("");
        let fp = b.create_string(from);
        let tp = b.create_string(to);
        let dv = tv_vec!(b, *delay_ps);
        let slow_fall = per_edge && *to == "dff_out/D";
        let rise_delay = slow_fall.then(|| tv_vec!(b, *delay_ps));
        let fall_delay = slow_fall.then(|| tv_vec!(b, *delay_ps + 10.0));
        ic_offsets.push(InterconnectDelay::create(
            &mut b,
            &InterconnectDelayArgs {
                net: Some(net),
                from_pin: Some(fp),
                to_pin: Some(tp),
                delay: Some(dv),
                provenance: Some(prov),
                rise_delay,
                fall_delay,
            },
        ));
    }
    let ic_vec = b.create_vector(&ic_offsets);

    // Build setup/hold checks (dff_in: setup=80, hold=-30; dff_out:
    // setup=85, hold=-28).
    let mut sh_offsets = Vec::new();
    let mut checks = vec![
        ("dff_in", CheckEdge::Posedge, 80.0_f64, -30.0_f64),
        ("dff_out", CheckEdge::Posedge, 85.0_f64, -28.0_f64),
    ];
    if per_edge {
        checks.push(("dff_out", CheckEdge::Negedge, 120.0, -40.0));
    }
    for (cell, edge, setup_ps, hold_ps) in checks {
        let ci = b.create_string(cell);
        let dp = b.create_string("D");
        let cp = b.create_string("CLK");
        let cond = b.create_string("");
        let sv = tv_vec!(b, setup_ps);
        let hv = tv_vec!(b, hold_ps);
        sh_offsets.push(SetupHoldCheck::create(
            &mut b,
            &SetupHoldCheckArgs {
                cell_instance: Some(ci),
                d_pin: Some(dp),
                clk_pin: Some(cp),
                edge,
                setup: Some(sv),
                hold: Some(hv),
                condition: Some(cond),
                provenance: Some(prov),
            },
        ));
    }
    let sh_vec = b.create_vector(&sh_offsets);

    // Optional ClockArrival records for Pillar B Stage 2 testing.
    let mut ca_offsets = Vec::new();
    for (cell, arr_ps) in clock_arrivals {
        let ci = b.create_string(cell);
        let cp = b.create_string("CLK");
        let av = tv_vec!(b, *arr_ps);
        ca_offsets.push(ClockArrival::create(
            &mut b,
            &ClockArrivalArgs {
                cell_instance: Some(ci),
                clk_pin: Some(cp),
                arrival: Some(av),
                provenance: Some(prov),
            },
        ));
    }
    let ca_vec = b.create_vector(&ca_offsets);

    let ve_vec = b.create_vector::<flatbuffers::WIPOffset<VendorExtension>>(&[]);

    let gt = b.create_string("inv_chain test fixture");
    let gv = b.create_string(env!("CARGO_PKG_VERSION"));
    let if_vec = b.create_vector::<flatbuffers::WIPOffset<&str>>(&[]);
    let sv_root = SchemaVersion::new(SCHEMA_MAJOR, SCHEMA_MINOR, SCHEMA_PATCH);

    let ir = TimingIR::create(
        &mut b,
        &TimingIRArgs {
            schema_version: Some(&sv_root),
            corners: Some(corners_vec),
            timing_arcs: Some(arcs_vec),
            interconnect_delays: Some(ic_vec),
            setup_hold_checks: Some(sh_vec),
            clock_arrivals: Some(ca_vec),
            vendor_extensions: Some(ve_vec),
            generator_tool: Some(gt),
            generator_version: Some(gv),
            input_files: Some(if_vec),
            ..Default::default()
        },
    );
    finish_timing_ir_buffer(&mut b, ir);
    b.finished_data().to_vec()
}

/// Rounding goes against the flop: a failure by a fraction of a picosecond is
/// still one.
#[test]
fn slack_rounds_down() {
    assert_eq!((fs(0.4), fs(-0.4)), (400, -400));
    assert_eq!((to_ps(499), to_ps(500), to_ps(-501)), (0, 1, -1));
    // The latest arrival is 1338 ps, and setup takes 85.
    let slack = |skew| {
        let arrivals = [("dff_in", skew), ("dff_out", 0.0)];
        let timing = inv_chain_timing(&arrivals, 1423);
        flop(&timing, "dff_out").setup.unwrap().slack_ps
    };
    assert_eq!(slack(0.0), 0);
    assert_eq!(slack(0.3), -1);
}

/// Flops on `clk`, on its falling edge, on `div` (`clk` / 2) and on a separate `tck`. Each
/// `<from>_to_<to>` flop gets its data through a buffer from the flop named `<from>`.
fn clocks_timing(several: bool) -> PathTiming {
    clocks_timing_with_paths(several, 0).0
}

fn clocks_timing_with_paths(several: bool, paths: usize) -> (PathTiming, WorstPaths) {
    let clocks = ["clk", "clk_n", "gck", "tck"];
    let mut source = "module top(clk, tck, d, o);
  input clk, tck, d;
  output o;
  wire clk_n, div, div_n, gck;
  INV i0 (.A(clk), .Y(clk_n));
  INV i1 (.A(div), .Y(div_n));
  DFF divider (.CLK(clk), .D(div_n), .Q(div));
  BUF b0 (.A(div), .Y(gck));
"
    .to_string();
    for from in clocks {
        source += &format!("  wire q_{from}, n_{from};\n");
        source += &format!("  DFF {from} (.CLK({from}), .D(d), .Q(q_{from}));\n");
        source += &format!("  BUF b_{from} (.A(q_{from}), .Y(n_{from}));\n");
        for to in clocks {
            source += &format!("  wire o_{from}_{to};\n  DFF {from}_to_{to} ");
            source += &format!("(.CLK({to}), .D(n_{from}), .Q(o_{from}_{to}));\n");
        }
    }
    // Paths from two clocks, the slower one through one more buffer.
    source += "  wire late, both, o_both;
  BUF b1 (.A(n_gck), .Y(late));
  AND2_00_0 a0 (.A(n_clk), .B(late), .Y(both));
  DFF mixed (.CLK(gck), .D(both), .Q(o_both));
  // And from an unrelated clock as well as its own.
  wire crossing, o_crossing;
  AND2_00_0 a1 (.A(n_clk), .B(n_tck), .Y(crossing));
  DFF crossed (.CLK(tck), .D(crossing), .Q(o_crossing));
  BUF b2 (.A(o_both), .Y(o));
endmodule
";
    let netlistdb = NetlistDB::from_sverilog_source(&source, None, &AIGPDKLeafPins()).unwrap();
    let descriptor = crate::bundled_descriptors::load("aigpdk").unwrap();
    let divided = ["gck".to_string()];
    let aig = AIG::from_netlistdb_with_cells_and_descriptor(
        &netlistdb,
        None,
        Some(&descriptor),
        &divided,
    );
    let edge = |cell: &str| {
        let cell = aig
            .dffs
            .keys()
            .find(|&&c| netlistdb.cellnames[c].dbg_fmt_hier() == cell);
        aig.clock_edge_of_cell(&netlistdb, *cell.unwrap()).unwrap()
    };
    let clocking = if several {
        let mut tree = ClockTree::new(10_000);
        tree.add_input(edge("clk").source, 10_000);
        tree.add_input(edge("tck").source, 70_000);
        tree.add_divided(edge("gck").source, 20_000, [edge("divider"); 2]);
        Clocking::Several(tree)
    } else {
        Clocking::One(10_000)
    };
    let map = place_flops(&aig);
    let timing = StaticTiming::from_library(&aig, &netlistdb, &map, &test_library(), clocking);
    let paths = timing.worst_paths(paths);
    (timing.into_path_timing(), paths)
}

#[test]
fn slack_allows_for_the_pair_of_clocks() {
    let timing = clocks_timing(true);
    // Every one of these paths is the same, so only the time that it has differs.
    let setup = |name: &str| flop(&timing, name).setup.map(|check| check.slack_ps);
    let path_ps = 10_000 - setup("clk_to_clk").unwrap();
    assert!(path_ps > 0);
    for (name, time_ps) in [
        ("clk_n_to_clk_n", 10_000),
        ("clk_to_clk_n", 5_000),
        ("clk_n_to_clk", 5_000),
        ("gck_to_gck", 20_000),
        ("clk_to_gck", 10_000),
        ("gck_to_clk", 10_000),
        ("clk_n_to_gck", 5_000),
        ("tck_to_tck", 70_000),
    ] {
        assert_eq!(setup(name), Some(time_ps - path_ps), "{name}");
        let hold = flop(&timing, name).hold.is_some();
        assert_eq!(hold, time_ps != 5_000, "{name} has a hold check");
    }
    // A path from an unrelated clock doesn't hide one from a flop's own.
    assert_eq!(setup("crossed"), Some(70_000 - path_ps));
    // Nothing relates these.
    for name in ["clk_to_tck", "tck_to_clk", "tck_to_gck"] {
        assert_eq!(setup(name), None, "{name}");
        assert!(flop(&timing, name).hold.is_none(), "{name}");
    }
}

/// The path from `clk` is a buffer shorter than the one from `gck`, but has half the time.
#[test]
fn a_flop_has_its_worst_slack_over_the_launching_clocks() {
    let timing = clocks_timing(true);
    let mixed = flop(&timing, "mixed").setup.unwrap();
    let short = flop(&timing, "clk_to_gck").setup.unwrap();
    // The gate has no delay in this library. The longer path in the shorter time would
    // have 1,000 ps less.
    assert_eq!(mixed.slack_ps, short.slack_ps);
    assert_eq!(mixed.arrival_ps, short.arrival_ps);
}

/// One period for every path, as when there's one clock.
#[test]
fn one_clock_gives_every_path_the_same_time() {
    let timing = clocks_timing(false);
    let slacks: BTreeSet<_> = ["clk_to_clk", "clk_to_clk_n", "clk_n_to_clk"]
        .map(|name| flop(&timing, name).setup.unwrap().slack_ps)
        .into();
    assert_eq!(slacks.len(), 1);
}

/// Every slack has a path, whose delays add up to it.
#[test]
fn worst_paths_explain_the_slacks() {
    for several in [true, false] {
        let (timing, paths) = clocks_timing_with_paths(several, usize::MAX);
        for (kind, paths) in [
            (ViolationKind::Setup, &paths.setup),
            (ViolationKind::Hold, &paths.hold),
        ] {
            let checked = timing.flops().filter(|f| f.check(kind).is_some());
            assert_eq!(paths.len(), checked.count());
            assert!(paths.is_sorted_by_key(|path| path.slack_ps));
            for path in paths {
                let check = flop(&timing, &path.flop).check(kind).unwrap();
                assert_eq!(path.slack_ps, check.slack_ps);
                let (first, last) = (path.steps.first().unwrap(), path.steps.last().unwrap());
                assert!(first.pin.ends_with(":CLK") && first.rising.is_none());
                assert_eq!(last.pin, format!("{}:D", path.flop));
                // This library has whole picoseconds.
                let delays: i64 = path.steps.iter().map(|step| step.delay_ps).sum();
                assert_eq!(first.arrival_ps + delays, last.arrival_ps);
                let margin = path.time_ps as i64 + path.clock_arrival_ps - last.arrival_ps;
                let slack = match kind {
                    ViolationKind::Setup => margin - path.constraint_ps,
                    ViolationKind::Hold => -margin - path.constraint_ps,
                };
                assert_eq!(slack, path.slack_ps, "{path:?}");
            }
        }
    }
}

#[test]
fn a_worst_path_starts_at_the_clock_that_decides_the_slack() {
    let (_, worst) = clocks_timing_with_paths(true, usize::MAX);
    let start = |name: &str| {
        let mut paths = worst.setup.iter();
        let path = paths.find(|path| path.flop == name).unwrap();
        (path.steps[0].pin.clone(), path.time_ps)
    };
    // The path from `gck` is longer, but has twice the time.
    assert_eq!(start("mixed"), ("clk:CLK".to_string(), 10_000));
    // The other path comes from an unrelated clock.
    assert_eq!(start("crossed"), ("tck:CLK".to_string(), 70_000));
}

#[test]
fn a_worst_path_has_the_edges_of_its_gates() {
    let (_, worst) = clocks_timing_with_paths(false, usize::MAX);
    let mut paths = worst.setup.iter();
    let path = paths.find(|path| path.flop == "clk_to_clk").unwrap();
    let steps: Vec<_> = (path.steps.iter())
        .map(|step| (step.pin.as_str(), step.rising, step.delay_ps))
        .collect();
    assert_eq!(
        steps,
        [
            ("clk:CLK", None, 0),
            ("clk:Q", Some(true), 300),
            ("b_clk:A", Some(true), 0),
            ("b_clk:Y", Some(true), 1000),
            ("clk_to_clk:D", Some(true), 0),
        ]
    );
}

#[test]
fn only_the_paths_asked_for_are_kept() {
    let paths = |count| clocks_timing_with_paths(true, count).1;
    assert!(paths(0).setup.is_empty() && paths(0).hold.is_empty());
    let (two, all) = (paths(2), paths(usize::MAX));
    assert_eq!(
        (two.setup.as_slice(), two.hold.as_slice()),
        (&all.setup[..2], &all.hold[..2])
    );
}
