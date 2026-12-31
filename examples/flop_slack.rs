// SPDX-License-Identifier: Apache-2.0
//! Print the setup and hold slack of every flop that has a clocked path, for
//! `scripts/compare_slack.py`. Fields are separated by tabs, in picoseconds.
//!
//! Usage: flop_slack <netlist> <top> <timing IR> <clock period in ps, or cosim config> [<cell library>...]

use indexmap::IndexMap;
use jacquard::path_timing::{Clocking, PathTiming};
use jacquard::sim::{clocking, setup::build_netlist_and_aig, timing_ir_loader::TimingIrFile};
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
    let config: Option<TestbenchConfig> = clocks.ends_with(".json").then(|| {
        let json = std::fs::read_to_string(clocks).expect("cosim config");
        serde_json::from_str(&json).expect("cosim config")
    });
    let derived: Vec<String> = (config.iter().flat_map(|c| c.effective_clocks()))
        .filter_map(|clock| clock.net)
        .collect();
    let (netlistdb, aig) = build_netlist_and_aig(
        netlist.as_ref(),
        Some(top),
        &libraries,
        None,
        None,
        &derived,
    );
    let clocking = match &config {
        Some(config) => clocking::from_config(&aig, &netlistdb, config),
        None => Clocking::One(clocks.parse().expect("clock period in ps")),
    };
    let ir = TimingIrFile::from_path(ir.as_ref()).expect("timing IR");

    // Any distinct position does, because nothing here runs.
    let mut positions = IndexMap::new();
    for dff in aig.dffs.values() {
        let next = positions.len() as u32;
        positions.entry(dff.q).or_insert(next);
    }
    let timing = PathTiming::from_ir(
        &aig,
        &netlistdb,
        &positions,
        &ir.view(),
        clocking,
        0,
        None,
        false,
    );
    for flop in timing.flops() {
        if let (Some(setup), Some(hold)) = (flop.setup, flop.hold) {
            println!("{}\t{}\t{}", flop.name, setup.slack_ps, hold.slack_ps);
        }
    }
}
