//! Timing violations in cosim (Decision 0035).
//!
//! The backend records the state around each edge. This keeps the few edges that the
//! value check looks back over, and only the words that reports read.

use crate::flatten::FlattenedScriptV1;
use crate::path_timing::States;
use crate::sim::violations::{changed_bits, TimingReportConfig, Violations};
use std::collections::{BTreeSet, VecDeque};

/// How many edges to keep for a clock that has stopped. After that, its next reports
/// can't be checked against the values, so they're kept.
const MAX_HISTORY: usize = 65_536;
/// Fewer, if the edges are large: 256 MB in all.
const MAX_HISTORY_WORDS: usize = 64 << 20;

/// The last edges on which a clock ticked, as many as its checks need.
struct Clock {
    pos: Vec<u32>,
    ticks: VecDeque<usize>,
    needed: usize,
}

pub struct ViolationWatch<'a> {
    violations: Violations<'a>,
    /// The words of a snapshot that reports read: values, then the X bits of the same words.
    words: Vec<u32>,
    /// Where `words` has each word of a snapshot.
    places: Vec<u32>,
    /// The state words that can fail, with their places.
    checked: Vec<(u32, usize)>,
    /// Where the X bits start in a snapshot.
    xmask: Option<usize>,
    /// How many words at the start of a snapshot, and of its X bits, are inputs.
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
        let violations = Violations::new(script, report)?;
        let values: BTreeSet<u32> = timing.report_bits().iter().map(|pos| pos / 32).collect();
        let xmask = (script.xprop_enabled).then_some(script.xprop_state_offset as usize);
        let x_bits = xmask.map(|start| values.iter().map(move |word| word + start as u32));
        let words: Vec<u32> = (values.iter().copied())
            .chain(x_bits.into_iter().flatten())
            .collect();
        let mut places = vec![u32::MAX; script.effective_state_size() as usize];
        for (place, &word) in words.iter().enumerate() {
            places[word as usize] = place as u32;
        }
        let can_fail =
            (values.iter().copied().zip(0..)).filter(|&(word, _)| violations.can_fail(word));
        let clocks = timing.report_clocks().into_iter();
        Some(Self {
            checked: can_fail.collect(),
            max_history: MAX_HISTORY.min(MAX_HISTORY_WORDS / words.len().max(1)),
            violations,
            words,
            places,
            xmask,
            input_words: script.input_layout.len().div_ceil(32),
            history: Vec::new(),
            first_edge,
            clocks: clocks
                .map(|ticks| Clock {
                    needed: ticks.history(),
                    ticks: VecDeque::new(),
                    pos: ticks.pos,
                })
                .collect(),
            after: Vec::new(),
            changes: Vec::new(),
        })
    }

    fn edges(&self) -> usize {
        self.history.len() / self.words.len()
    }

    /// Take the state before the next edge, with the inputs that it sees. This checks the
    /// edge before it, because that edge's hold checks need those inputs. Then it doesn't
    /// matter how a run is divided into batches.
    pub fn on_edge(&mut self, before: &[u32]) {
        if self.words.is_empty() {
            return;
        }
        self.history
            .extend(self.words.iter().map(|&w| before[w as usize]));
        self.check_last();
    }

    /// Take the state after the last edge so far, in case the run ends here.
    pub fn end_batch(&mut self, after: &[u32]) {
        if self.words.is_empty() {
            return;
        }
        let last = self.history.len() - self.words.len();
        let xmask = self.xmask.unwrap_or(usize::MAX);
        self.after.clear();
        let words = self.words.iter().zip(&self.history[last..]);
        self.after.extend(words.map(|(&word, &before)| {
            // No later edge has said what its inputs are, so they stay.
            let is_input = word as usize % xmask < self.input_words;
            if is_input {
                before
            } else {
                after[word as usize]
            }
        }));
    }

    /// Check the last edge that has a state after it.
    fn check_last(&mut self) {
        let (slot, edges) = (self.words.len(), self.edges());
        if edges < 2 {
            return;
        }
        let edge = self.first_edge + edges - 2;
        let states = States {
            words: &self.history,
            slot,
            xmask: self.xmask,
            first_edge: self.first_edge,
            places: Some(&self.places),
        };
        let (old, new) = self.history[(edges - 2) * slot..].split_at(slot);
        let x_bits = |slot: &[u32], place| self.xmask.map_or(0, |_| slot[slot.len() / 2 + place]);
        self.changes.clear();
        for &(word, place) in &self.checked {
            let changed = changed_bits(
                (old[place], x_bits(old, place)),
                (new[place], x_bits(new, place)),
            );
            if changed != 0 {
                self.changes.push((word, changed));
            }
        }
        for clock in &mut self.clocks {
            if clock.pos.iter().any(|&pos| states.bit(edge, pos)) {
                clock.ticks.push_back(edge);
                if clock.ticks.len() > clock.needed {
                    clock.ticks.pop_front();
                }
            }
        }
        self.violations.check(states, edge, &self.changes);
        self.forget();
    }

    /// Drop the edges that no later check looks at.
    fn forget(&mut self) {
        let edges = self.edges();
        let last = self.first_edge + edges - 1;
        let needed = self.clocks.iter().map(|clock| match clock.ticks.front() {
            Some(&edge) if clock.ticks.len() == clock.needed => edge,
            // Until it has ticked that often, it may need everything so far.
            _ => self.first_edge,
        });
        let needed = needed.min();
        let mut keep = needed.unwrap_or(last).max(self.first_edge);
        if edges >= self.max_history {
            keep = keep.max((last + 1 - self.max_history / 2).min(last));
        }
        // Moving the rest costs time, so wait until it's the smaller part.
        let drop = keep - self.first_edge;
        if drop * 2 >= edges {
            self.history.drain(..drop * self.words.len());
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
