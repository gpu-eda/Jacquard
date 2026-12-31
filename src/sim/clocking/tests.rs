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
    let nets = |config: &TestbenchConfig| {
        let clocks = config.effective_clocks().into_iter();
        clocks.filter_map(|clock| clock.net).collect()
    };
    let design = load_design_io_only(&DesignArgs {
        netlist_verilog: dir.join("dut_synth.gv"),
        derived_clock_nets: nets(&config),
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
