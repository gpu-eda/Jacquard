// SPDX-License-Identifier: Apache-2.0
use super::*;
use crate::aigpdk::AIGPDKLeafPins;
use crate::liberty_parser::{PinTiming, TimingArc as LibraryArc};
use crate::sky130::SKY130LeafPins;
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

fn flop<'a>(timing: &'a PathTiming, name: &str) -> &'a FlopTiming {
    timing.flops().find(|f| f.name == name).expect("flop")
}

/// Setup 100 ps, hold 500 ps, clock-to-Q 200 to 300 ps, buffers 800 to 1000 ps.
fn test_library() -> TimingLibrary {
    let delay = |from: &str, kind: Option<&str>, rise, fall| LibraryArc {
        related_pin: from.to_string(),
        timing_type: kind.map(String::from),
        cell_rise_ps: Some(rise),
        cell_fall_ps: Some(fall),
        ..Default::default()
    };
    let check = |kind: &str, ps| LibraryArc {
        related_pin: "CLK".to_string(),
        timing_type: Some(kind.to_string()),
        rise_constraint_ps: Some(ps),
        fall_constraint_ps: Some(ps),
        ..Default::default()
    };
    let cell = |pins: Vec<(&str, Vec<LibraryArc>)>| CellTiming {
        pins: pins
            .into_iter()
            .map(|(name, timing_arcs)| {
                let pin = PinTiming {
                    name: name.to_string(),
                    timing_arcs,
                    ..Default::default()
                };
                (name.to_string(), pin)
            })
            .collect(),
        ..Default::default()
    };
    let mut library = TimingLibrary::default();
    library.cells.insert(
        "BUF".to_string(),
        cell(vec![("Y", vec![delay("A", None, 1000, 800)])]),
    );
    library.cells.insert(
        "DFF".to_string(),
        cell(vec![
            (
                "D",
                vec![check("setup_rising", 100), check("hold_rising", 500)],
            ),
            ("Q", vec![delay("CLK", Some("rising_edge"), 300, 200)]),
        ]),
    );
    library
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
    let timing = PathTiming::from_library(&aig, &netlistdb, &map, &test_library(), clock_period_ps);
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
    ir_chain(&netlistdb, clock_arrivals, clock_period_ps)
}

fn ir_chain(
    netlistdb: &NetlistDB,
    clock_arrivals: &[(&str, f64)],
    clock_period_ps: u64,
) -> PathTiming {
    let aig = AIG::from_netlistdb(netlistdb);
    let buffer = build_inv_chain_ir_with_arrivals(clock_arrivals);
    let ir = root_as_timing_ir(&buffer).unwrap();
    let map = place_flops(&aig);
    PathTiming::from_ir(&aig, netlistdb, &map, &ir, clock_period_ps, 0, None, false)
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
    let timing = PathTiming::from_library(&aig, &netlistdb, &map, &test_library(), 25_000);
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
    gate.pins.get_mut("Y").unwrap().timing_arcs.clear();
    let timing = PathTiming::from_library(&aig, &netlistdb, &place_flops(&aig), &library, 25_000);
    let capture = flop(&timing, "capture");
    assert_eq!(capture.setup.unwrap().arrival_ps, 300);
    assert_eq!(capture.hold.unwrap().arrival_ps, 200);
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

/// A cell that the IR leaves out must not affect others of the same type.
#[test]
fn an_uncovered_cell_leaves_its_type_alone() {
    let path = std::path::Path::new("tests/timing_test/sky130_timing/inv_chain.v");
    let source = std::fs::read_to_string(path).unwrap();
    let spare =
        "  wire spare;\n  sky130_fd_sc_hd__inv_1 spare_inv (.A(CLK), .Y(spare));\nendmodule";
    let source = source.replacen("endmodule", spare, 1);
    let netlistdb = NetlistDB::from_sverilog_source(&source, None, &SKY130LeafPins).unwrap();
    let timing = ir_chain(&netlistdb, &[], 10_000);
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
/// and a clock arrival for each flop given.
fn build_inv_chain_ir_with_arrivals(clock_arrivals: &[(&str, f64)]) -> Vec<u8> {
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
        ic_offsets.push(InterconnectDelay::create(
            &mut b,
            &InterconnectDelayArgs {
                net: Some(net),
                from_pin: Some(fp),
                to_pin: Some(tp),
                delay: Some(dv),
                provenance: Some(prov),
            },
        ));
    }
    let ic_vec = b.create_vector(&ic_offsets);

    // Build setup/hold checks (dff_in: setup=80, hold=-30; dff_out:
    // setup=85, hold=-28).
    let mut sh_offsets = Vec::new();
    for (cell, setup_ps, hold_ps) in [
        ("dff_in", 80.0_f64, -30.0_f64),
        ("dff_out", 85.0_f64, -28.0_f64),
    ] {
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
                edge: CheckEdge::Posedge,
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
        },
    );
    finish_timing_ir_buffer(&mut b, ir);
    b.finished_data().to_vec()
}
