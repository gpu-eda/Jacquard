// SPDX-License-Identifier: Apache-2.0
//! The paths behind the worst slacks, for `dump-paths`.
//!
//! A path is found by walking back from the flop's data pin. At each pin, one of the
//! arcs gives exactly the arrival that the walk forwards worked out.

use std::fmt;

use serde::Serialize;

use super::{to_ps, Arc, ArcSense, Arrival, Edges, EndpointCheck, Fanin, Span, Walk};
use super::{FlopChecks, FlopTiming};
use crate::timing_report::ViolationKind;
use netlistdb::GeneralPinName;

/// One pin on a path, and when its value changes there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PathStep {
    /// The hierarchical name of the pin.
    pub pin: String,
    pub cell_type: String,
    /// `None` at the launching flop's clock pin.
    pub rising: Option<bool>,
    /// From the pin before, through a cell for an output and along a wire for an input.
    pub delay_ps: i64,
    /// After the clock edge that launches the path.
    pub arrival_ps: i64,
}

/// The path that decides a flop's worst setup or hold slack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TracedPath {
    /// The capturing flop.
    pub flop: String,
    pub slack_ps: i64,
    /// The setup or hold time.
    pub constraint_ps: i64,
    /// From the launching to the capturing clock edge. Hold has none.
    pub time_ps: u64,
    /// When the capturing clock edge reaches the flop, after leaving its source.
    pub clock_arrival_ps: i64,
    /// From the launching flop's clock pin to the capturing flop's data pin.
    pub steps: Vec<PathStep>,
}

/// The flops with the least slack, with their paths. The worst come first.
#[derive(Debug, Clone, Default, Serialize)]
pub struct WorstPaths {
    pub setup: Vec<TracedPath>,
    pub hold: Vec<TracedPath>,
}

pub(super) struct Tracer<'a> {
    fanin: &'a Fanin<'a>,
    checks: &'a FlopChecks<'a>,
    /// The place of each pin in [`Walk::order`]. A path only goes back to pins with an earlier
    /// one, as the walk did where it cut a loop.
    place: Vec<usize>,
}

impl<'a> Tracer<'a> {
    pub(super) fn new(fanin: &'a Fanin<'a>, checks: &'a FlopChecks<'a>, walk: &Walk) -> Self {
        let mut place = vec![usize::MAX; walk.order.len()];
        for (at, &pin) in walk.order.iter().enumerate() {
            place[pin] = at;
        }
        Self {
            fanin,
            checks,
            place,
        }
    }

    pub(super) fn worst(&self, flops: &[FlopTiming], limit: usize) -> WorstPaths {
        let of = |kind: ViolationKind| {
            let mut ranked: Vec<(&FlopTiming, EndpointCheck)> = (flops.iter())
                .filter_map(|flop| Some((flop, flop.check(kind)?)))
                .collect();
            ranked.sort_by(|(a, x), (b, y)| (x.slack_ps, &a.name).cmp(&(y.slack_ps, &b.name)));
            (ranked.into_iter().take(limit))
                .map(|(flop, check)| self.trace(flop, kind, check))
                .collect()
        };
        WorstPaths {
            setup: of(ViolationKind::Setup),
            hold: of(ViolationKind::Hold),
        }
    }

    fn trace(&self, flop: &FlopTiming, kind: ViolationKind, worst: EndpointCheck) -> TracedPath {
        let is_setup = matches!(kind, ViolationKind::Setup);
        let mut found = None;
        self.checks
            .each(flop.cell, |check, launch, data, clock, relation| {
                let Some(relation) = relation else { return };
                // One data edge at a time, to see which gave the slack.
                for rising in [true, false] {
                    let one = only(data, rising);
                    let (setup, hold) = check.check(one, clock, relation);
                    if found.is_none() && (if is_setup { setup } else { hold }) == Some(worst) {
                        let clock = if is_setup {
                            clock.earliest
                        } else {
                            clock.latest
                        };
                        found = Some((check.data_pin, launch, rising, clock, relation));
                    }
                }
            });
        let (data_pin, launch, rising, clock, relation) = found.expect("the check of a slack");
        TracedPath {
            flop: flop.name.clone(),
            slack_ps: worst.slack_ps,
            constraint_ps: worst.constraint_ps,
            time_ps: if is_setup { relation.setup_ps } else { 0 },
            clock_arrival_ps: to_ps(clock),
            steps: self.steps(data_pin, launch, rising, is_setup),
        }
    }

    /// The path that gives a pin's latest arrival, or its earliest.
    fn steps(&self, end: usize, launch: usize, rising: bool, latest: bool) -> Vec<PathStep> {
        let arrival = self.checks.launched(launch);
        let time = |span: Span| if latest { span.latest } else { span.earliest };
        let (mut pin, mut rising) = (end, rising);
        let mut steps = Vec::new();
        let mut arcs = Vec::new();
        loop {
            let at = time(edge(arrival[pin], rising).expect("an arrival on a path"));
            let is_launch = self.fanin.is_launch(pin);
            if is_launch {
                arcs.clear();
                arcs.extend(self.fanin.launch_arcs(pin).copied());
            } else {
                self.fanin.arcs(pin, &mut arcs);
            }
            let cause = arcs.iter().find_map(|arc| {
                let delay = time(edge(arc.delay, rising));
                if is_launch {
                    let from_clock = self.checks.launches(launch, arc.from_pin);
                    let clock = time(self.checks.clock_arrival(arc.from_pin));
                    return (from_clock && clock + delay == at).then_some((arc, None, clock));
                }
                if self.place[arc.from_pin] >= self.place[pin] {
                    return None;
                }
                causes(arc, rising).iter().find_map(|&from_rising| {
                    let from = time(edge(arrival[arc.from_pin], from_rising)?);
                    (from + delay == at).then_some((arc, Some(from_rising), from))
                })
            });
            let (arc, from_rising, from) = cause.expect("an arc that gives the arrival");
            steps.push(self.step(pin, Some(rising), at - from, at));
            pin = arc.from_pin;
            let Some(from_rising) = from_rising else {
                steps.push(self.step(pin, None, 0, from));
                break;
            };
            rising = from_rising;
        }
        steps.reverse();
        steps
    }

    fn step(&self, pin: usize, rising: Option<bool>, delay: i64, arrival: i64) -> PathStep {
        let netlistdb = self.fanin.netlistdb;
        PathStep {
            pin: netlistdb.pinnames[pin].dbg_fmt_pin(),
            cell_type: netlistdb.celltypes[netlistdb.pin2cell[pin]].to_string(),
            rising,
            delay_ps: to_ps(delay),
            arrival_ps: to_ps(arrival),
        }
    }
}

fn edge<T>(edges: Edges<T>, rising: bool) -> T {
    if rising {
        edges.rise
    } else {
        edges.fall
    }
}

fn only(data: Arrival, rising: bool) -> Arrival {
    Edges {
        rise: data.rise.filter(|_| rising),
        fall: data.fall.filter(|_| !rising),
    }
}

/// The input edges that cause an arc's output edge.
fn causes(arc: &Arc, rising: bool) -> &'static [bool] {
    match (arc.sense, rising) {
        (ArcSense::Either, _) => &[true, false],
        (ArcSense::Positive, true) | (ArcSense::Negative, false) => &[true],
        (ArcSense::Positive, false) | (ArcSense::Negative, true) => &[false],
    }
}

impl fmt::Display for WorstPaths {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (kind, paths) in [("setup", &self.setup), ("hold", &self.hold)] {
            writeln!(f, "=== Worst {kind} slacks ===")?;
            if paths.is_empty() {
                writeln!(f, "\nNo flop has a {kind} check on a clocked path.\n")?;
            }
            for (i, path) in paths.iter().enumerate() {
                let failed = if path.slack_ps < 0 { " (fails)" } else { "" };
                writeln!(f, "\n#{} {}", i + 1, path.flop)?;
                writeln!(f, "   {kind} slack {} ps{failed}", path.slack_ps)?;
                writeln!(
                    f,
                    "   {} ps between the clock edges, {} ps for the clock to arrive, {kind} time {} ps",
                    path.time_ps, path.clock_arrival_ps, path.constraint_ps
                )?;
                writeln!(f, "   {:>9} {:>9}  edge  pin", "arrival", "delay")?;
                for step in &path.steps {
                    let edge = match step.rising {
                        Some(true) => "rise",
                        Some(false) => "fall",
                        None => "clock",
                    };
                    let (at, delay) = (step.arrival_ps, step.delay_ps);
                    let (pin, cell) = (&step.pin, &step.cell_type);
                    writeln!(f, "   {at:>9} {delay:>9}  {edge:<5} {pin} ({cell})")?;
                }
            }
            writeln!(f)?;
        }
        Ok(())
    }
}
