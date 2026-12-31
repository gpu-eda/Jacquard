//! Timing violations in cosim (Decision 0035).
//!
//! The backend records the state around each edge. This keeps the few edges that the
//! value check looks back over, and only the words that reports read.

use crate::flatten::FlattenedScriptV1;
use crate::path_timing::States;
use crate::sim::violations::{changed_bits, TimingReportConfig, Violations};
use std::collections::BTreeSet;

/// How many edges to keep for a clock that has stopped. After that, its next reports
/// can't be checked against the values, so they're kept.
const MAX_HISTORY: usize = 65_536;

/// The last two edges on which a clock rose.
struct Clock {
    pos: u32,
    rises: [Option<usize>; 2],
}

pub struct ViolationWatch<'a> {
    violations: Violations<'a>,
    /// The state words that reports read, in order.
    words: Vec<u32>,
    /// Where `history` has each state word.
    places: Vec<u32>,
    /// Where the X mask starts in a snapshot.
    xmask: Option<usize>,
    /// The words before inputs end and flops start.
    input_words: usize,
    /// The state before each edge, from `first_edge` on.
    history: Vec<u32>,
    first_edge: usize,
    max_history: usize,
    clocks: Vec<Clock>,
    /// The state after the last edge, to end the history with.
    after: Vec<u32>,
    changes: Vec<(u32, u32)>,
}

impl<'a> ViolationWatch<'a> {
    /// `None` if the run has no timing. `first_edge` is the first that will be recorded.
    pub fn new(
        script: &'a FlattenedScriptV1,
        report: &'a TimingReportConfig,
        first_edge: usize,
    ) -> Option<Self> {
        let timing = script.path_timing.as_ref()?;
        let words: BTreeSet<u32> = timing.report_bits().iter().map(|pos| pos / 32).collect();
        let words: Vec<u32> = words.into_iter().collect();
        let mut places = vec![u32::MAX; script.reg_io_state_size as usize];
        for (place, &word) in words.iter().enumerate() {
            places[word as usize] = place as u32;
        }
        let clocks = timing.report_clocks().into_iter();
        Some(Self {
            violations: Violations::new(script, report)?,
            words,
            places,
            xmask: script
                .xprop_enabled
                .then_some(script.xprop_state_offset as usize),
            input_words: script.input_layout.len().div_ceil(32),
            history: Vec::new(),
            first_edge,
            max_history: MAX_HISTORY,
            clocks: clocks
                .map(|pos| Clock {
                    pos,
                    rises: [None; 2],
                })
                .collect(),
            after: Vec::new(),
            changes: Vec::new(),
        })
    }

    fn slot(&self) -> usize {
        self.words.len() * (1 + usize::from(self.xmask.is_some()))
    }

    fn edges(&self) -> usize {
        self.history.len() / self.slot()
    }

    /// Take the state before and after the next edge. The edge itself is checked when
    /// the one after it comes, because a hold check needs the inputs that one sees.
    /// Then it doesn't matter how a run is divided into batches.
    pub fn on_edge(&mut self, before: &[u32], after: &[u32]) {
        if self.words.is_empty() {
            return;
        }
        let halves = [Some(0), self.xmask];
        for start in halves.into_iter().flatten() {
            let words = self.words.iter().map(|&w| before[start + w as usize]);
            self.history.extend(words);
        }
        self.check_last();
        self.after.clear();
        for start in halves.into_iter().flatten() {
            // No later edge has said what its inputs are, so they stay.
            self.after.extend(self.words.iter().map(|&w| {
                let state = if (w as usize) < self.input_words {
                    before
                } else {
                    after
                };
                state[start + w as usize]
            }));
        }
    }

    /// Check the last edge that has a state after it.
    fn check_last(&mut self) {
        let (slot, edges) = (self.slot(), self.edges());
        if edges < 2 {
            return;
        }
        let edge = self.first_edge + edges - 2;
        let (old, new) = self.history[(edges - 2) * slot..].split_at(slot);
        let x = self.words.len();
        self.changes.clear();
        for (i, &word) in self.words.iter().enumerate() {
            let (old_x, new_x) = match self.xmask {
                Some(_) => (old[x + i], new[x + i]),
                None => (0, 0),
            };
            let changed = changed_bits((old[i], old_x), (new[i], new_x));
            if changed != 0 {
                self.changes.push((word, changed));
            }
        }
        for clock in &mut self.clocks {
            let word = old[self.places[clock.pos as usize / 32] as usize];
            if word >> (clock.pos % 32) & 1 != 0 {
                clock.rises = [clock.rises[1], Some(edge)];
            }
        }
        let states = States {
            words: &self.history,
            slot,
            xmask: self.xmask.map(|_| x),
            first_edge: self.first_edge,
            places: Some(&self.places),
        };
        self.violations.check(states, edge, &self.changes);
        self.forget();
    }

    /// Drop the edges that no later check looks at.
    fn forget(&mut self) {
        let last = self.first_edge + self.edges() - 1;
        let needed = self.clocks.iter().map(|clock| clock.rises[0]);
        // Without two rises, a clock may need everything so far.
        let needed = needed.map(|e| e.unwrap_or(self.first_edge)).min();
        let keep = needed
            .unwrap_or(last)
            .max((last + 1).saturating_sub(self.max_history));
        // Moving the rest costs time, so wait until it's the smaller part.
        let drop = keep - self.first_edge;
        if drop * 2 > self.edges() {
            self.history.drain(..drop * self.slot());
            self.first_edge = keep;
        }
    }

    /// Check the last edge of the run, and write the reports.
    pub fn finish(mut self, edges_run: usize) {
        if !self.after.is_empty() {
            self.history.append(&mut self.after);
            self.check_last();
        }
        self.violations.report(edges_run);
    }
}

#[cfg(test)]
#[path = "violation_watch/tests.rs"]
mod tests;
