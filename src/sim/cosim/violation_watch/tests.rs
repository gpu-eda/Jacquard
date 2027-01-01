use super::*;
use crate::aig::DriverType;
use crate::compiled::Model;
use crate::sim::setup::{load_design_io_only, DesignArgs, LoadedDesign, TimingOptions};
use rand::{rngs::StdRng, Rng, SeedableRng};
use std::path::Path;

/// The file's made-up delays need about this long. So some flops fail, and the values rule
/// out some of their reports, for setup and hold.
const PERIOD: u64 = 26_000;

fn load(xprop: bool) -> LoadedDesign {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    load_design_io_only(&DesignArgs {
        netlist_verilog: root.join("multi_mem_cosim/multi_mem_dut_synth.gv"),
        timing: TimingOptions {
            timing_ir: Some(root.join("kernel_variants/multi_mem.jtir")),
            clock_period_ps: Some(PERIOD),
            ..Default::default()
        },
        xprop,
        ..Default::default()
    })
}

/// The state before each edge and after the last, as `sim` keeps it. The inputs change
/// now and then, so that values rule some reports out. The clock stops for a while too. Also gives each edge's changes.
fn run(design: &LoadedDesign, edges: usize) -> (Vec<u32>, Vec<Vec<(u32, u32)>>) {
    let script = &design.script;
    let slot = script.effective_state_size() as usize;
    let mut rng = StdRng::seed_from_u64(7);
    let mut states = vec![0; (edges + 1) * slot];
    let mut inputs = vec![false; script.input_layout.len()];
    for edge in 0..=edges {
        let stopped = edge % 100 > 70;
        for (pos, &pin) in script.input_layout.iter().enumerate() {
            let value = match design.aig.drivers[pin] {
                DriverType::InputClockFlag(_, falling) => {
                    !stopped && edge % 2 == usize::from(falling != 0)
                }
                _ => {
                    inputs[pos] ^= rng.gen_bool(0.05);
                    inputs[pos]
                }
            };
            states[edge * slot + pos / 32] |= u32::from(value) << (pos % 32);
        }
    }
    let mut model = Model::new(&design.aig, script, false);
    model.write_watched(&mut states[..slot]);
    let mut changes = Vec::new();
    for edge in 0..edges {
        let (before, after) = states[edge * slot..].split_at_mut(slot);
        model.step(before);
        model.write_watched(after);
        changes.push(model.changes().to_vec());
    }
    (states, changes)
}

fn config(path: &Path) -> TimingReportConfig {
    TimingReportConfig {
        json_path: Some(path.to_path_buf()),
        text_summary: false,
        max_violations: None,
        metadata: Default::default(),
    }
}

/// The report from the short history, and the most edges that it held.
fn watch(design: &LoadedDesign, states: &[u32], first_edge: usize, max: usize) -> (String, usize) {
    let dir = tempfile::tempdir().unwrap();
    let config = config(&dir.path().join("watch.json"));
    let slot = design.script.effective_state_size() as usize;
    let mut watch = ViolationWatch::new(&design.script, &config, first_edge).unwrap();
    watch.max_history = max;
    let edges = states.len() / slot - 1;
    let inputs = design.script.input_layout.len().div_ceil(32);
    let mut most = 0;
    for edge in 0..edges {
        let (before, after) = states[edge * slot..][..2 * slot].split_at(slot);
        watch.on_edge(before);
        if edge + 1 == edges {
            // Cosim hasn't got the next edge's inputs, so nothing may read them.
            let mut after = after.to_vec();
            for (after, before) in after.iter_mut().zip(before).take(inputs) {
                *after = !before;
            }
            watch.end_batch(&after);
        }
        most = most.max(watch.edges());
    }
    watch.finish(edges);
    let report = std::fs::read_to_string(config.json_path.unwrap()).unwrap();
    (report, most)
}

#[test]
fn a_short_history_gives_the_same_report() {
    for xprop in [false, true] {
        let design = load(xprop);
        let slot = design.script.effective_state_size() as usize;
        let edges = 1_001;
        let (mut states, changes) = run(&design, edges);
        // The last edge's hold checks see the inputs stay.
        let inputs = design.script.input_layout.len().div_ceil(32);
        states.copy_within(
            (edges - 1) * slot..(edges - 1) * slot + inputs,
            edges * slot,
        );

        let dir = tempfile::tempdir().unwrap();
        let config = config(&dir.path().join("whole.json"));
        let mut whole = Violations::new(&design.script, &config).unwrap();
        for (edge, changes) in changes.iter().enumerate() {
            let states = States::new(&design.script, &states[..(edge + 2) * slot]);
            whole.check(states, edge, changes);
        }
        whole.report(edges);
        let expected = std::fs::read_to_string(config.json_path.unwrap()).unwrap();
        let json: serde_json::Value = serde_json::from_str(&expected).unwrap();
        for field in ["setup_violations", "setup_ruled_out", "hold_violations"] {
            assert!(json["stats"][field].as_u64().unwrap() > 0, "no {field}");
        }

        let (report, most) = watch(&design, &states, 0, MAX_HISTORY);
        assert!(
            report == expected,
            "the reports differ, with xprop = {xprop}"
        );
        assert!(most < 100, "{most} edges were kept");
    }
}

/// The last edge of a run has no later one to say what its inputs are, so they stay.
#[test]
fn the_last_edge_keeps_its_inputs() {
    let design = load(false);
    let slot = design.script.effective_state_size() as usize;
    let inputs = design.script.input_layout.len().div_ceil(32);
    let (states, _) = run(&design, 400);
    for edges in (1..400).step_by(2) {
        let mut stay = states[..(edges + 1) * slot].to_vec();
        stay.copy_within(
            (edges - 1) * slot..(edges - 1) * slot + inputs,
            edges * slot,
        );
        // One more edge, with nothing new in it, says so.
        let last = stay[edges * slot..].to_vec();
        stay.extend(last);
        let count = |states: &[u32]| {
            let report = watch(&design, states, 0, MAX_HISTORY).0;
            let json: serde_json::Value = serde_json::from_str(&report).unwrap();
            json["violations"].clone()
        };
        assert_eq!(
            count(&states[..(edges + 1) * slot]),
            count(&stay),
            "after {edges} edges"
        );
    }
}

/// With too little history a report can't be checked, so it's kept.
#[test]
fn a_full_history_only_adds_reports() {
    let design = load(false);
    let (states, _) = run(&design, 500);
    let count = |max| {
        let json: serde_json::Value =
            serde_json::from_str(&watch(&design, &states, 0, max).0).unwrap();
        let count = |field: &str| json["stats"][field].as_u64().unwrap();
        (count("setup_violations"), count("setup_ruled_out"))
    };
    let (all, short) = (count(MAX_HISTORY), count(2));
    assert_eq!(all.0 + all.1, short.0 + short.1);
    assert!(short.0 > all.0);
}

/// A restored run starts at a later edge.
#[test]
fn edges_count_from_the_first() {
    let design = load(false);
    let (states, _) = run(&design, 500);
    let cycles = |first| -> Vec<u64> {
        let json: serde_json::Value =
            serde_json::from_str(&watch(&design, &states, first, MAX_HISTORY).0).unwrap();
        let violations = json["violations"].as_array().unwrap().iter();
        violations.map(|v| v["cycle"].as_u64().unwrap()).collect()
    };
    let later: Vec<u64> = cycles(5_000).iter().map(|c| c - 5_000).collect();
    assert_eq!(cycles(0), later);
}

/// A run restored partway through may keep more reports than the whole run, but never fewer.
#[test]
fn a_restored_run_loses_no_reports() {
    let design = load(false);
    let slot = design.script.effective_state_size() as usize;
    let (states, _) = run(&design, 200);
    let reports = |first: usize| -> BTreeSet<String> {
        let report = watch(&design, &states[first * slot..], first, MAX_HISTORY).0;
        let json: serde_json::Value = serde_json::from_str(&report).unwrap();
        let violations = json["violations"].as_array().unwrap().iter();
        violations
            .map(|v| {
                format!(
                    "{:06} {} {}",
                    v["cycle"].as_u64().unwrap(),
                    v["kind"],
                    v["site"]
                )
            })
            .collect()
    };
    let whole = reports(0);
    let mut added = 0;
    for first in 1..150 {
        let restored = reports(first);
        let expected: BTreeSet<String> = whole.range(format!("{first:06}")..).cloned().collect();
        let lost: Vec<_> = expected.difference(&restored).collect();
        assert!(lost.is_empty(), "restored at {first}, lost {lost:?}");
        added += restored.len() - expected.len();
    }
    assert!(
        added > 0,
        "the restored runs had all the history they needed"
    );
}
