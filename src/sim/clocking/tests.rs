use super::*;
use crate::path_timing::Relation;
use crate::sim::setup::{load_design_io_only, DesignArgs};
use std::path::Path;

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
    let Clocking::Several(tree) = from_config(&design.aig, &design.netlistdb, &config) else {
        panic!("it has several clocks");
    };
    let list = config.effective_clocks();
    let edges = design.aig.clock_edges.values().copied().collect();
    let clocks = Clocks {
        aig: &design.aig,
        netlistdb: &design.netlistdb,
        config: &config,
        list: list.clone(),
        edges: &edges,
    };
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
            "clocks": [{{"gpio": 0, "period_ps": 10000, "name": "clk"}}, {clocks}]}}"#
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
    let Clocking::Several(tree) = from_config(&aig, &netlistdb, &config) else {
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
    let clocking = from_config(&aig, &netlistdb, &config);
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
        let Clocking::Several(tree) = from_config(&aig, &netlistdb, &config) else {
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
