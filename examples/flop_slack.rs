// SPDX-License-Identifier: Apache-2.0
//! Print the setup and hold slack of every flop that has a clocked path, for
//! `scripts/compare_slack.py`. Fields are separated by tabs, in picoseconds.
//!
//! Usage: flop_slack <netlist> <top> <timing IR> <clock period in ps, or cosim config> [<cell library>...]

use indexmap::IndexMap;
use jacquard::path_timing::{Clocking, EndpointCheck, StaticTiming};
use jacquard::sim::clocking::{self, SdcClocks};
use jacquard::sim::{setup::build_netlist_and_aig, timing_ir_loader::TimingIrFile};
use jacquard::testbench::TestbenchConfig;
use std::path::PathBuf;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [netlist, top, ir, clocks, libraries @ ..] = args.as_slice() else {
        eprintln!(
            "usage: flop_slack <netlist> <top> <timing IR> <clock period in ps, or cosim config> [<cell library>...]"
        );
        std::process::exit(2);
    };
    let libraries: Vec<PathBuf> = libraries.iter().map(PathBuf::from).collect();
    let mut config: Option<TestbenchConfig> = clocks.ends_with(".json").then(|| {
        let json = std::fs::read_to_string(clocks).expect("cosim config");
        serde_json::from_str(&json).expect("cosim config")
    });
    let derived = (config.as_ref()).map_or(vec![], TestbenchConfig::derived_clock_nets);
    let (netlistdb, aig) = build_netlist_and_aig(
        netlist.as_ref(),
        Some(top),
        &libraries,
        None,
        None,
        &derived,
    );
    let ir = TimingIrFile::from_path(ir.as_ref()).expect("timing IR");
    let clocking = match &mut config {
        Some(config) => {
            let sdc = SdcClocks::from_ir(&aig, &netlistdb, &ir.view());
            let settled = clocking::settle(&aig, &netlistdb, config, sdc.as_ref());
            settled.unwrap_or_else(|e| panic!("{e}")).clocking
        }
        None => Clocking::One(clocks.parse().expect("clock period in ps")),
    };

    // Any distinct position does, because nothing here runs.
    let mut positions = IndexMap::new();
    for dff in aig.dffs.values() {
        let next = positions.len() as u32;
        positions.entry(dff.q).or_insert(next);
    }
    let timing = StaticTiming::from_ir(
        &aig,
        &netlistdb,
        &positions,
        &ir.view(),
        clocking,
        0,
        None,
        false,
    )
    .into_path_timing();
    for flop in timing.flops() {
        // A path between opposite clock edges has no hold check.
        let slack = |s: Option<EndpointCheck>| s.map_or("inf".into(), |s| s.slack_ps.to_string());
        if flop.setup.is_some() || flop.hold.is_some() {
            println!("{}\t{}\t{}", flop.name, slack(flop.setup), slack(flop.hold));
        }
    }
}
