// SPDX-License-Identifier: Apache-2.0
//! Print the setup and hold slack of every flop that has a clocked path, for
//! `scripts/compare_slack.py`. Fields are separated by tabs, in picoseconds.
//!
//! Usage: flop_slack <netlist> <top> <timing IR> <clock period in ps>

use indexmap::IndexMap;
use jacquard::path_timing::PathTiming;
use jacquard::sim::{setup::build_netlist_and_aig, timing_ir_loader::TimingIrFile};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [netlist, top, ir, period] = args.as_slice() else {
        eprintln!("usage: flop_slack <netlist> <top> <timing IR> <clock period in ps>");
        std::process::exit(2);
    };
    let period = period.parse().expect("clock period in ps");
    let (netlistdb, aig) = build_netlist_and_aig(netlist.as_ref(), Some(top), &[], None, None, &[]);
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
        period,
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
