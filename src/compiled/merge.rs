// SPDX-License-Identifier: Apache-2.0
//! Merges neighbouring chunks that nearly always run together.
//!
//! Every chunk loads its inputs, stores what others use and checks whether that
//! changed. Small chunks repay this by letting idle logic be skipped. Where nothing
//! is idle, one large chunk does the same work with fewer loads, stores and checks.
//! Which parts are busy depends on the stimulus, so the model counts first.

use super::plan::{Chunk, FlopRange, Plan, Program, StoreGroup, NONE};
use std::collections::{BTreeMap, HashSet};
use std::ops::Range;

/// What it costs to run a chunk at all, in gates.
const OVERHEAD: u64 = 200;
/// The largest chunk to make. Compiling takes longer than in proportion to size.
const MAX_GATES: u64 = 6000;
/// Merge only chunks that run in at least one step out of this many. Quiet chunks
/// have little to save, and may have run together only at power-up.
const BUSY: u64 = 4;
/// Merge once that would have saved this many gates for each gate in the design.
/// Compiling costs several times as much, so a run that ends soon after loses by
/// it, but only the time to compile.
const PAYBACK: u64 = 300;

#[derive(Clone, Default)]
struct Count {
    gates: u64,
    runs: u64,
    /// Steps that ran both this chunk and the one before it.
    with_previous: u64,
    /// The last step that ran it.
    last: u64,
}

/// How often each chunk ran, and what is needed to compile them again.
///
/// It holds the whole program, so the model drops it after merging.
pub struct Profile {
    pub program: Program,
    step: u64,
    counts: Vec<Count>,
    num_gates: u64,
    gates_run: u64,
    /// The value of `gates_run` at which to look for chunks to merge.
    next_look: u64,
}

impl Profile {
    pub fn new(program: Program) -> Self {
        let count = |chunk: &Chunk| Count {
            gates: chunk.gates.len() as u64,
            ..Default::default()
        };
        let counts: Vec<Count> = program.chunks.iter().map(count).collect();
        let num_gates = counts.iter().map(|c| c.gates).sum();
        Self {
            program,
            step: 1,
            counts,
            num_gates,
            gates_run: 0,
            // A run of a chunk saves about as many gates as it has, at most.
            next_look: PAYBACK * num_gates,
        }
    }

    /// Steps so far.
    pub fn steps(&self) -> u64 {
        self.step - 1
    }

    /// Note that `chunk` runs in this step. Chunks run in ascending order.
    pub fn count(&mut self, chunk: usize) {
        let after_previous = chunk > 0 && self.counts[chunk - 1].last == self.step;
        let count = &mut self.counts[chunk];
        count.last = self.step;
        count.runs += 1;
        count.with_previous += after_previous as u64;
        self.gates_run += count.gates;
    }

    /// End a step. Once merging is worthwhile, returns the chunks to merge, as ranges
    /// that cover all of them in order.
    pub fn end_step(&mut self) -> Option<Vec<Range<usize>>> {
        self.step += 1;
        if self.gates_run < self.next_look {
            return None;
        }
        // Looks get rarer, so their cost stays a small part of the run.
        self.next_look = self.gates_run + self.gates_run / 4;
        let (groups, saved) = self.groups();
        (saved > PAYBACK * self.num_gates).then_some(groups)
    }

    /// The best groups for what has run so far, and the gates they would have saved.
    fn groups(&self) -> (Vec<Range<usize>>, u64) {
        let mut groups: Vec<Range<usize>> = Vec::new();
        let mut saved = 0;
        // The last group's gates, and at most how many steps would have run it.
        let (mut gates, mut runs) = (0, 0);
        for (c, count) in self.counts.iter().enumerate() {
            let (own_gates, own_runs) = (count.gates, count.runs);
            let all_gates = gates + own_gates;
            let either = runs + own_runs - count.with_previous;
            let apart = runs * (OVERHEAD + gates) + own_runs * (OVERHEAD + own_gates);
            let merged = either * (OVERHEAD + all_gates);
            let busy = runs.min(own_runs) * BUSY >= self.step;
            match groups.last_mut() {
                Some(group) if busy && all_gates <= MAX_GATES && merged < apart => {
                    group.end = c + 1;
                    saved += apart - merged;
                    (gates, runs) = (all_gates, either);
                }
                _ => {
                    groups.push(c..c + 1);
                    (gates, runs) = (own_gates, own_runs);
                }
            }
        }
        (groups, saved)
    }
}

/// Make each of `groups` one chunk. Slots and flops keep their numbers. Wake flags and
/// flop ranges don't.
pub fn merge(plan: &mut Plan, program: &mut Program, groups: &[Range<usize>]) {
    let old_chunks = program.chunks.len();
    assert_eq!(groups.last().map(|g| g.end), Some(old_chunks));
    assert!(groups.windows(2).all(|g| g[0].end == g[1].start));

    let mut new_user = vec![NONE; plan.num_wakes];
    for (new, group) in groups.iter().enumerate() {
        new_user[group.clone()].fill(new as u32);
    }
    let old_base = plan.ram_wake_base;
    plan.set_wake_bases(groups.len());
    for (i, new) in new_user[old_base..].iter_mut().enumerate() {
        *new = (plan.ram_wake_base + i) as u32;
    }
    // Users are in ascending order, and stay so, which puts repeats side by side.
    let renumber = |users: &[u32]| {
        let mut users: Vec<u32> = users.iter().map(|&u| new_user[u as usize]).collect();
        users.dedup();
        users
    };

    let mut wake_start = vec![0];
    let mut wake_items = Vec::new();
    for users in plan.wake_start.windows(2) {
        let users = &plan.wake_items[users[0] as usize..users[1] as usize];
        wake_items.extend(renumber(users));
        wake_start.push(wake_items.len() as u32);
    }
    (plan.wake_start, plan.wake_items) = (wake_start, wake_items);

    // Neighbouring ranges of one chunk and domain can commit as one.
    let mut ranges: Vec<FlopRange> = Vec::new();
    let mut chunk_ranges = Vec::with_capacity(groups.len());
    for group in groups {
        let first = ranges.len();
        let old = plan.chunk_ranges[group.start].start..plan.chunk_ranges[group.end - 1].end;
        for range in &plan.ranges[old] {
            match ranges[first..].last_mut() {
                Some(last) if last.domain == range.domain => last.flops.end = range.flops.end,
                _ => ranges.push(FlopRange {
                    flops: range.flops.clone(),
                    domain: range.domain,
                }),
            }
        }
        chunk_ranges.push(first..ranges.len());
    }
    (plan.ranges, plan.chunk_ranges) = (ranges, chunk_ranges);

    // The model reads the domains' enables, so they need their slots.
    let enables: HashSet<u32> = plan.domains.iter().map(|iv| iv >> 1).collect();
    let mut old = std::mem::take(&mut program.chunks).into_iter();
    for (new, group) in groups.iter().enumerate() {
        let mut merged = Chunk::default();
        let mut stores: BTreeMap<Vec<u32>, Vec<usize>> = BTreeMap::new();
        for chunk in old.by_ref().take(group.len()) {
            merged.gates.extend(chunk.gates);
            merged.next.extend(chunk.next);
            for store in chunk.stores {
                let mut wakes = renumber(&store.wakes);
                // A chunk only wakes later ones, so its own number can only be first.
                if wakes.first() == Some(&(new as u32)) {
                    wakes.remove(0);
                }
                let mut pins = store.pins;
                if wakes.is_empty() {
                    // Only this chunk uses these values, so they can stay in registers.
                    pins.retain(|&pin| enables.contains(&program.slot_of[pin]));
                }
                if !pins.is_empty() {
                    stores.entry(wakes).or_default().extend(pins);
                }
            }
        }
        for &(pin, ..) in &merged.gates {
            program.chunk_of[pin] = new as u32;
        }
        merged.stores = stores
            .into_iter()
            .map(|(wakes, pins)| StoreGroup { pins, wakes })
            .collect();
        program.chunks.push(merged);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Groups for chunks of 200 gates after 100 steps. `ran(chunk, step)` says what
    /// ran.
    fn groups(chunks: usize, ran: impl Fn(usize, usize) -> bool) -> Vec<Range<usize>> {
        let chunk = || Chunk {
            gates: vec![(0, 0, 0); 200],
            ..Default::default()
        };
        let mut profile = Profile::new(Program {
            chunks: (0..chunks).map(|_| chunk()).collect(),
            chunk_of: Vec::new(),
            slot_of: Vec::new(),
            x_capable: Vec::new(),
        });
        for step in 0..100 {
            (0..chunks)
                .filter(|&c| ran(c, step))
                .for_each(|c| profile.count(c));
            profile.step += 1;
        }
        profile.groups().0
    }

    #[test]
    fn merges_chunks_that_run_together() {
        assert_eq!(groups(4, |_, _| true), [0..4]);
        // A clock with two edges leaves every chunk idle half the time.
        assert_eq!(groups(4, |_, step| step % 2 == 0), [0..4]);
        assert_eq!(groups(4, |c, step| c < 2 || step == 0), [0..2, 2..3, 3..4]);
    }

    #[test]
    fn keeps_other_chunks_apart() {
        assert_eq!(groups(2, |c, step| step % 2 == c), [0..1, 1..2]);
        assert_eq!(groups(2, |_, step| step == 0), [0..1, 1..2]);
        // Each neighbour differs a little, so all of them together would run too often.
        let drifting = groups(8, |c, step| (c * 12..c * 12 + 40).contains(&step));
        assert!(drifting.len() > 1, "{drifting:?}");
    }

    #[test]
    fn limits_the_size() {
        let groups = groups(100, |_, _| true);
        assert!(groups.iter().all(|g| g.len() as u64 * 200 <= MAX_GATES));
        assert_eq!(groups.len(), 4);
    }
}
