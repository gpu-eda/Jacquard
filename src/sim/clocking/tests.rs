use super::*;
use crate::path_timing::Relation;
use crate::sim::setup::{load_design_io_only, DesignArgs};
use std::path::Path;

fn clocking_of(aig: &AIG, netlistdb: &NetlistDB, config: &TestbenchConfig) -> Clocking {
    let mut config = config.clone();
    settle(aig, netlistdb, &mut config, None).unwrap().clocking
}

/// The clocks of `tests/derived_clock_crossing`: a pad clock, two that flops divide from its
/// rising and falling edge, and one divided again.
#[test]
fn the_config_gives_each_pair_its_time() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/derived_clock_crossing");
    let json = std::fs::read_to_string(dir.join("sim_config.json")).unwrap();
    let config: TestbenchConfig = serde_json::from_str(&json).unwrap();
    let design = load_design_io_only(&DesignArgs {
        netlist_verilog: dir.join("dut_synth.gv"),
        derived_clock_nets: config.derived_clock_nets(),
        ..Default::default()
    });
    let Clocking::Several(tree) = clocking_of(&design.aig, &design.netlistdb, &config) else {
        panic!("it has several clocks");
    };
    let list = config.effective_clocks();
    let clocks = Clocks::new(&design.aig, &design.netlistdb, &config);
    let rise = |name: &str| {
        let clock = list.iter().find(|c| c.name.as_deref() == Some(name));
        let source = clocks.source(clock.unwrap()).unwrap();
        ClockEdge {
            source,
            falling: false,
        }
    };
    for (launch, capture, setup_ps, hold) in [
        ("clk", "clk", 15_625, true),
        ("clkdiv", "clkdiv", 31_250, true),
        ("clkdiv4", "clkdiv4", 62_500, true),
        ("clk", "clkdiv", 15_625, true),
        ("clkdiv", "clk", 15_625, true),
        ("clk", "clkdiv_n", 7_812, false),
        ("clkdiv_n", "clkdiv", 7_812, false),
        ("clkdiv4", "clkdiv", 31_250, true),
        ("clkdiv4", "clk", 15_625, true),
    ] {
        let relation = tree.relation(rise(launch), rise(capture));
        assert_eq!(
            relation,
            Some(Relation { setup_ps, hold }),
            "{launch} to {capture}"
        );
    }
}

/// The clock config of a small design whose divided clock comes from `divider`.
fn scheduled(flops: &str, clocks: &str) -> (AIG, NetlistDB, TestbenchConfig) {
    let clk = r#"{"gpio": 0, "period_ps": 10000, "name": "clk"}"#;
    small_design(flops, &format!("{clk}, {clocks}"))
}

/// As [`scheduled`], with all of the config's `clocks`.
fn small_design(flops: &str, clocks: &str) -> (AIG, NetlistDB, TestbenchConfig) {
    let source = format!(
        "module top(clk, en, d, o);
  input clk, en, d;
  output o;
  wire div, q;
  AND2_00_0 divider (.A(clk), .B(en), .Y(div));
  {flops}
  BUF b (.A(q), .Y(o));
endmodule
"
    );
    let pins = crate::aigpdk::AIGPDKLeafPins();
    let netlistdb = NetlistDB::from_sverilog_source(&source, None, &pins).unwrap();
    let descriptor = crate::bundled_descriptors::load("aigpdk").unwrap();
    let config = format!(
        r#"{{"clock_gpio": 0, "reset_gpio": 1, "reset_active_high": true, "reset_cycles": 1,
            "num_cycles": 1, "port_mapping": {{"inputs": {{"0": "clk"}}}},
            "clocks": [{clocks}]}}"#
    );
    let config: TestbenchConfig = serde_json::from_str(&config).unwrap();
    let nets = config.derived_clock_nets();
    let aig =
        AIG::from_netlistdb_with_cells_and_descriptor(&netlistdb, None, Some(&descriptor), &nets);
    (aig, netlistdb, config)
}

const DIV: &str = r#"{"net": "div", "derived_from": "clk", "divide_by": 4}"#;

/// The scheduler divides a clock that no flop does. Its phase isn't the design's, so it's only
/// related to itself.
#[test]
fn a_clock_that_the_scheduler_divides_stands_alone() {
    let flops = "wire p; DFF a (.CLK(clk), .D(d), .Q(p)); DFF b1 (.CLK(div), .D(p), .Q(q));";
    let (aig, netlistdb, config) = scheduled(flops, DIV);
    let Clocking::Several(tree) = clocking_of(&aig, &netlistdb, &config) else {
        panic!("it has two clocks");
    };
    let edges: BTreeSet<ClockEdge> = aig.clock_edges.values().copied().collect();
    let own = |&edge: &ClockEdge| tree.relation(edge, edge).unwrap().setup_ps;
    assert_eq!(edges.iter().map(own).sum::<u64>(), 50_000);
    let (&a, &b) = (edges.first().unwrap(), edges.last().unwrap());
    assert_eq!((tree.relation(a, b), tree.relation(b, a)), (None, None));
}

/// Its period counts even if no flop uses its parent.
#[test]
fn a_lone_divided_clock_keeps_its_period() {
    let (aig, netlistdb, config) = scheduled("DFF b1 (.CLK(div), .D(d), .Q(q));", DIV);
    let clocking = clocking_of(&aig, &netlistdb, &config);
    assert!(matches!(clocking, Clocking::One(40_000)), "{clocking:?}");
}

/// Nothing in the netlist says simply that two flops divide by 4 together. So without
/// `divide_by`, the clock gets the shortest period it can have.
#[test]
fn a_longer_divide_ratio_has_to_be_given() {
    let flops = "wire a, b, n, p; INV i (.A(b), .Y(n));
        DFF d1 (.CLK(clk), .D(n), .Q(a)); DFF d2 (.CLK(clk), .D(a), .Q(b));
        DFF x (.CLK(b), .D(d), .Q(p)); DFF y (.CLK(clk), .D(p), .Q(q));";
    let own_period = |clocks: &str| {
        let (aig, netlistdb, config) = scheduled(flops, clocks);
        let Clocking::Several(tree) = clocking_of(&aig, &netlistdb, &config) else {
            panic!("it has two clocks");
        };
        let (&net, _) = aig.derived_clocks.first().unwrap();
        tree.period_ps(AIG::net_driver_pin(&netlistdb, net).unwrap())
    };
    let spare = r#"{"gpio": 5, "period_ps": 7000, "name": "spare"}"#;
    assert_eq!(own_period(spare), Some(20_000));
    let given = r#"{"net": "b", "derived_from": "clk", "divide_by": 4}"#;
    assert_eq!(own_period(given), Some(40_000));
    // The ratio means nothing without its parent, so take the shortest period.
    let lost = r#"{"net": "b", "derived_from": "typo", "divide_by": 4}"#;
    assert_eq!(own_period(lost), Some(20_000));
}

/// A clock of an SDC: its name, source, period, and whether it's propagated.
type InSdc = (&'static str, &'static str, f64, bool);

/// Settle a design with a buffered clock `clk`, `div_q` that halves it, and `b`, which two
/// flops divide by 4.
fn settled(clocks: &str, sdc: &[InSdc]) -> Result<(TestbenchConfig, Settled), String> {
    let flops = "wire ck, dn, div_q, a, b, n, p, r; BUF ckbuf (.A(clk), .Y(ck));
        INV i1 (.A(div_q), .Y(dn)); DFF halver (.CLK(ck), .D(dn), .Q(div_q));
        INV i2 (.A(b), .Y(n)); DFF d1 (.CLK(ck), .D(n), .Q(a)); DFF d2 (.CLK(ck), .D(a), .Q(b));
        DFF x (.CLK(div_q), .D(d), .Q(p)); DFF y (.CLK(b), .D(p), .Q(r));
        DFF z (.CLK(ck), .D(r), .Q(q));";
    settle_design(flops, clocks, sdc)
}

fn settle_design(
    flops: &str,
    clocks: &str,
    sdc: &[InSdc],
) -> Result<(TestbenchConfig, Settled), String> {
    let (aig, netlistdb, mut config) = small_design(flops, clocks);
    let ir = ir_with_clocks(sdc);
    let found = SdcClocks::from_ir(&aig, &netlistdb, &ir.view()).expect("the file has clocks");
    let settled = settle(&aig, &netlistdb, &mut config, Some(&found))?;
    Ok((config, settled))
}

/// The periods of all clocks, in order of length.
fn periods_of(settled: Settled) -> Vec<u64> {
    let Clocking::Several(tree) = settled.clocking else {
        panic!("it has several clocks");
    };
    let mut periods = tree.periods();
    periods.sort_unstable();
    periods
}

fn ir_with_clocks(sdc: &[InSdc]) -> crate::sim::timing_ir_loader::TimingIrFile {
    use opensta_to_ir::dump::{ClockRecord, DumpDocument, DumpHeader, DumpRecord};
    let clock = |&(name, source, period, propagated): &InSdc| {
        DumpRecord::Clock(ClockRecord {
            name: name.to_string(),
            period,
            rise: 0.0,
            fall: period / 2.0,
            generated: false,
            propagated,
            sources: vec![source.to_string()],
        })
    };
    let doc = DumpDocument {
        header: DumpHeader {
            format_version: 1,
            generator_tool: String::new(),
            generator_opensta: String::new(),
            input_files: Vec::new(),
            sdf_annotated: None,
        },
        records: sdc.iter().map(clock).collect(),
    };
    let (buffer, _) = opensta_to_ir::builder::build_ir(&doc, "test", None);
    crate::sim::timing_ir_loader::TimingIrFile::from_bytes(buffer).unwrap()
}

/// The SDC defines `clk` after its buffer, as it does for a pad.
const SDC: [InSdc; 3] = [
    ("core", "ckbuf/Y", 10_000.0, true),
    ("half", "halver/Q", 20_000.0, true),
    ("quarter", "d2/Q", 40_000.0, true),
];
const NO_PERIOD: &str = r#"{"gpio": 0, "name": "clk"}"#;

fn refusal(clocks: &str, sdc: &[InSdc]) -> String {
    settled(clocks, sdc).err().expect("it has to stop")
}

#[test]
fn the_sdc_gives_periods_that_the_config_lacks() {
    let (config, settled) = settled(NO_PERIOD, &SDC).unwrap();
    assert_eq!(config.system_clock_period_ps(), 10_000);
    assert!(settled.overrides.is_empty());
    assert_eq!(periods_of(settled), [10_000, 20_000, 40_000]);
}

#[test]
fn a_difference_from_the_sdc_stops_the_run() {
    let other_period = r#"{"gpio": 0, "name": "clk", "period_ps": 9000}"#;
    let why = refusal(other_period, &SDC);
    assert!(
        why.contains("9000 ps") && why.contains("10000 ps (core)"),
        "{why}"
    );
    let why = refusal(NO_PERIOD, &SDC[..2]);
    assert!(why.contains("doesn't define it"), "{why}");
    let why = refusal(
        r#"{"gpio": 0, "name": "clk", "period_ps": 10000}"#,
        &SDC[1..],
    );
    assert!(
        why.contains("clock clk") && why.contains("doesn't define it"),
        "{why}"
    );

    let ratio = format!(
        r#"{NO_PERIOD}, {{"net": "b", "name": "q", "derived_from": "clk", "divide_by": 8}}"#
    );
    let why = refusal(&ratio, &SDC);
    assert!(why.contains("clock q would run at 80000 ps"), "{why}");
    // The netlist shows that this one divides by 2.
    let mut wrong_half = SDC;
    wrong_half[1].2 = 40_000.0;
    let why = refusal(NO_PERIOD, &wrong_half);
    assert!(
        why.contains("20000 ps") && why.contains("40000 ps (half)"),
        "{why}"
    );

    let two = [SDC[0], ("test", "clk", 50_000.0, true), SDC[1], SDC[2]];
    let why = refusal(NO_PERIOD, &two);
    assert!(why.contains("several periods"), "{why}");
}

#[test]
fn an_override_has_to_match_the_sdc() {
    let clock = |period: u32, sdc: &str| {
        format!(r#"{{"gpio": 0, "name": "clk", "period_ps": {period}, "overrides_sdc": {sdc}}}"#)
    };
    let (config, faster) = settled(&clock(8000, r#"{"period_ps": 10000}"#), &SDC).unwrap();
    assert_eq!(config.system_clock_period_ps(), 8000);
    let expected = ClockOverride {
        clock: "clk".to_string(),
        sdc_period_ps: Some(10_000),
        period_ps: 8000,
    };
    assert_eq!(faster.overrides, [expected]);
    // The divided clocks keep their ratios, so they need no override.
    assert_eq!(periods_of(faster), [8000, 16_000, 32_000]);

    let why = refusal(&clock(8000, r#"{"period_ps": 12000}"#), &SDC);
    assert!(why.contains("now has"), "{why}");
    let why = refusal(&clock(10_000, r#"{"period_ps": 10000}"#), &SDC);
    assert!(why.contains("agrees with"), "{why}");
    let why = refusal(&clock(10_000, r#""missing""#), &SDC);
    assert!(why.contains("defines it"), "{why}");
}

#[test]
fn hold_needs_the_delays_of_the_clock_tree() {
    let own_holds = |clocks: &str, sdc: &[InSdc]| {
        let Clocking::Several(tree) = settled(clocks, sdc).unwrap().1.clocking else {
            panic!("it has several clocks");
        };
        let mut own = tree.own_relations();
        own.sort_by_key(|relation| relation.setup_ps);
        own.iter().map(|relation| relation.hold).collect::<Vec<_>>()
    };
    assert_eq!(own_holds(NO_PERIOD, &SDC), [true; 3]);
    let mut ideal = SDC;
    ideal[1].3 = false;
    assert_eq!(own_holds(NO_PERIOD, &ideal), [true, false, true]);

    let left_out = format!(
        r#"{NO_PERIOD}, {{"net": "b", "derived_from": "clk", "divide_by": 4, "overrides_sdc": "missing"}}"#
    );
    assert_eq!(own_holds(&left_out, &SDC[..2]), [true, true, false]);
    // Without an SDC there's nothing to disagree with.
    let given = r#"{"gpio": 0, "name": "clk", "period_ps": 10000}"#;
    assert_eq!(own_holds(given, &[]), [false; 3]);
}

/// With one clock, every path has the same period, but hold still depends on its tree.
#[test]
fn a_lone_clock_that_is_not_propagated_has_no_hold() {
    let (aig, netlistdb, mut config) = scheduled(
        "DFF a (.CLK(clk), .D(d), .Q(q));",
        r#"{"gpio": 5, "period_ps": 7000}"#,
    );
    for (propagated, one) in [(true, true), (false, false)] {
        let ir = ir_with_clocks(&[("clk", "clk", 10_000.0, propagated)]);
        let sdc = SdcClocks::from_ir(&aig, &netlistdb, &ir.view()).unwrap();
        let clocking = settle(&aig, &netlistdb, &mut config, Some(&sdc))
            .unwrap()
            .clocking;
        assert_eq!(matches!(clocking, Clocking::One(10_000)), one);
        if let Clocking::Several(tree) = clocking {
            assert!(!tree.own_relations()[0].hold);
        }
    }
}

#[test]
fn a_period_has_to_come_from_somewhere() {
    let (aig, netlistdb, mut config) = scheduled("DFF a (.CLK(clk), .D(d), .Q(q));", DIV);
    config.clocks.as_mut().unwrap()[0].period_ps = None;
    assert!(require_periods(&config).unwrap_err().contains("clock clk"));
    assert!(settle(&aig, &netlistdb, &mut config, None).is_err());
}

/// 48 MHz is 20,833.33 ps, and a config has whole picoseconds.
#[test]
fn rounding_a_period_is_not_a_difference() {
    let mut sdc = SDC;
    for (clock, ratio) in sdc.iter_mut().zip([1.0, 2.0, 4.0]) {
        clock.2 = ratio * 1e6 / 48.0;
    }
    let ratio = r#"{"net": "b", "derived_from": "clk", "divide_by": 4}"#;
    for clk in [
        NO_PERIOD,
        r#"{"gpio": 0, "name": "clk", "period_ps": 20833}"#,
    ] {
        let (_, settled) = settled(&format!("{clk}, {ratio}"), &sdc).unwrap();
        assert_eq!(periods_of(settled), [20_833, 41_666, 83_332]);
    }
}

/// `b` divides by 4, and `h` halves it.
const CHAIN: &str = "wire a, b, n, h, hn; INV i (.A(b), .Y(n));
    DFF d1 (.CLK(clk), .D(n), .Q(a)); DFF d2 (.CLK(clk), .D(a), .Q(b));
    INV j (.A(h), .Y(hn)); DFF d3 (.CLK(b), .D(hn), .Q(h)); DFF x (.CLK(h), .D(d), .Q(q));";

#[test]
fn an_override_carries_down_to_divided_clocks() {
    // The SDC thinks that `b` divides by 2.
    let sdc = [
        ("clk", "clk", 10_000.0, true),
        ("b", "d2/Q", 20_000.0, true),
        ("h", "d3/Q", 40_000.0, true),
    ];
    let b = r#"{"net": "b", "derived_from": "clk", "divide_by": 4, "overrides_sdc": {"period_ps": 20000}}"#;
    let (_, settled) = settle_design(CHAIN, &format!("{NO_PERIOD}, {b}"), &sdc).unwrap();
    assert_eq!(settled.overrides.len(), 1);
    assert_eq!(periods_of(settled), [10_000, 40_000, 80_000]);

    // The override says which of the SDC's two periods it replaces.
    let two = [
        ("fast", "clk", 5000.0, true),
        ("clk", "clk", 10_000.0, true),
        ("b", "d2/Q", 40_000.0, true),
        ("h", "d3/Q", 80_000.0, true),
    ];
    let clk =
        r#"{"gpio": 0, "name": "clk", "period_ps": 8000, "overrides_sdc": {"period_ps": 10000}}"#;
    let (_, settled) = settle_design(CHAIN, clk, &two).unwrap();
    assert_eq!(periods_of(settled), [8000, 16_000 * 2, 64_000]);
}

/// The config lists a clock that the scheduler divides before the flop-made clock that it
/// comes from.
#[test]
fn parents_are_compared_first() {
    let flops = "wire n, h, p; INV i (.A(h), .Y(n)); DFF d1 (.CLK(clk), .D(n), .Q(h));
        DFF x (.CLK(h), .D(d), .Q(p)); DFF y (.CLK(div), .D(p), .Q(q));";
    let sdc = [
        ("clk", "clk", 10_000.0, true),
        ("h", "d1/Q", 20_000.0, true),
        ("gate", "divider/Y", 40_000.0, true),
    ];
    let clocks = r#"{"net": "div", "derived_from": "h", "divide_by": 2},
        {"net": "h", "name": "h", "derived_from": "clk", "divide_by": 2},
        {"gpio": 0, "name": "clk", "period_ps": 8000, "overrides_sdc": {"period_ps": 10000}}"#;
    let (_, settled) = settle_design(flops, clocks, &sdc).unwrap();
    assert_eq!(periods_of(settled), [8000, 16_000, 32_000]);
}

#[test]
fn a_scheduled_clock_without_a_ratio_is_compared() {
    let flops = "DFF x (.CLK(div), .D(d), .Q(q));";
    let sdc = [
        ("clk", "clk", 10_000.0, true),
        ("gate", "divider/Y", 40_000.0, true),
    ];
    let clocks = format!(r#"{NO_PERIOD}, {{"net": "div", "derived_from": "clk"}}"#);
    let why = settle_design(flops, &clocks, &sdc).err().unwrap();
    assert!(
        why.contains("10000 ps") && why.contains("40000 ps"),
        "{why}"
    );
    // With no flop on it, there's nothing to compare.
    let unused = "DFF x (.CLK(clk), .D(div), .Q(q));";
    settle_design(unused, &clocks, &sdc[..1]).unwrap();
}

#[test]
fn a_clock_on_a_missing_pin_is_named() {
    let flops = "DFF x (.CLK(clk), .D(d), .Q(q));";
    let sdc = [("inner", "u/ck", 10_000.0, true)];
    let why = settle_design(flops, NO_PERIOD, &sdc).err().unwrap();
    assert!(why.contains("u/ck (inner)"), "{why}");
}

/// The top-level period belongs to the first clock from outside, wherever it is in the list.
#[test]
fn the_top_level_period_is_compared_too() {
    let (aig, netlistdb, mut config) = small_design(
        "DFF x (.CLK(clk), .D(d), .Q(q));",
        &format!(r#"{{"net": "div", "derived_from": "clk", "divide_by": 2}}, {NO_PERIOD}"#),
    );
    let ir = ir_with_clocks(&SDC_ON_PORT);
    let sdc = SdcClocks::from_ir(&aig, &netlistdb, &ir.view()).unwrap();
    let mut settled = config.clone();
    settle(&aig, &netlistdb, &mut settled, Some(&sdc)).unwrap();
    assert_eq!(settled.system_clock_period_ps(), 10_000);

    config.clock_period_ps = Some(40_000);
    require_periods(&config).unwrap();
    assert_eq!(config.effective_clocks()[1].period_ps(), 40_000);
    let why = settle(&aig, &netlistdb, &mut config, Some(&sdc))
        .err()
        .unwrap();
    assert!(why.contains("40000 ps"), "{why}");

    config.clocks = Some(Vec::new());
    assert!(require_periods(&config).is_err());
}
const SDC_ON_PORT: [InSdc; 1] = [("clk", "clk", 10_000.0, true)];

/// `sim` and `dump-paths` check every path of a design against one period. `sdc` has the clocks.
fn one_period(
    given_ps: Option<u64>,
    overrides_ps: Option<u64>,
    sdc: &[InSdc],
) -> Result<(u64, Vec<ClockOverride>), String> {
    let (aig, netlistdb, _) = small_design(
        "wire p; DFF a (.CLK(clk), .D(d), .Q(p)); DFF b1 (.CLK(en), .D(p), .Q(q));",
        NO_PERIOD,
    );
    let ir = ir_with_clocks(sdc);
    let found = SdcClocks::from_ir(&aig, &netlistdb, &ir.view());
    let settled = settle_one_period(&aig, given_ps, overrides_ps, found.as_ref())?;
    let Clocking::One(period_ps) = settled.clocking else {
        panic!("it has one period");
    };
    Ok((period_ps, settled.overrides))
}

#[test]
fn one_period_has_to_be_in_the_sdc() {
    let clk = ("core", "clk", 10_000.0, true);
    let both = [clk, ("test", "en", 50_000.4, true)];
    assert_eq!(one_period(None, None, &[clk]), Ok((10_000, vec![])));
    assert_eq!(one_period(Some(10_000), None, &both), Ok((10_000, vec![])));
    assert_eq!(one_period(Some(50_000), None, &both), Ok((50_000, vec![])));
    // Without an SDC there's nothing to compare it with.
    assert_eq!(one_period(Some(7000), None, &[]), Ok((7000, vec![])));

    let refusal = |given, overrides| one_period(given, overrides, &both).unwrap_err();
    let why = refusal(None, None);
    assert!(why.contains("several periods"), "{why}");
    let why = refusal(Some(8000), None);
    assert!(
        why.contains("10000 ps (core) and 50000 ps (test)")
            && why.contains("--override-sdc-period 10000"),
        "{why}"
    );
}

#[test]
fn one_period_can_override_the_sdc() {
    let sdc = [
        ("core", "clk", 10_000.0, true),
        ("test", "en", 50_000.0, true),
    ];
    let expected = ClockOverride {
        clock: "test".to_string(),
        sdc_period_ps: Some(50_000),
        period_ps: 8000,
    };
    let overridden = one_period(Some(8000), Some(50_000), &sdc);
    assert_eq!(overridden, Ok((8000, vec![expected])));

    let why = one_period(Some(8000), Some(9000), &sdc).unwrap_err();
    assert!(why.contains("SDC has 10000 ps (core)"), "{why}");
    let why = one_period(Some(10_000), Some(50_000), &sdc).unwrap_err();
    assert!(why.contains("isn't needed"), "{why}");
}
