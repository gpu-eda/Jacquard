// SPDX-License-Identifier: Apache-2.0
//! Runs `sim` on one thread or several (Decision 0034).
//!
//! A run starts on one thread. When it is time to merge busy chunks, it may divide the
//! design instead, if threads look worth it. Several threads run a batch of steps at a
//! time, each into a record of its own, and the caller joins the records step by step. So
//! the caller sees the same as with one thread.

use super::cores::{performance_cores, prefer_performance_cores};
use super::divide::{assign, Division, OwnLine, Part, Published};
use super::merge::Merge;
use super::model::Model;
use crate::aig::AIG;
use crate::flatten::FlattenedScriptV1;
use std::collections::BTreeSet;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
use std::time::Instant;

/// The work in a step that is worth one thread.
const US_PER_THREAD: f64 = 1.;
/// About how long it takes to divide a design, for each gate.
const DIVIDE_US_PER_GATE: f64 = 10.;
/// How long a batch should take. Starting its threads takes about 0.1 ms.
const BATCH_US: f64 = 50_000.;
/// Go back to one thread after this many slow batches in a row.
const SLOW_BATCHES: u32 = 5;

/// On one thread, time one step out of this many, because a short step takes little longer
/// than reading the clock. It's odd, so that a clock's rising and falling edges both count.
const TIMED_STEPS: usize = 17;

/// The most threads for [`Threads::divide_at`], which can have more than there are cores.
const MAX_FORCED: usize = 16;

/// How many threads a run may use.
#[derive(Clone, Copy)]
pub struct Threads {
    pub max: usize,
    /// For tests: divide the design into `max` parts before this step, however short its
    /// steps and few the cores, and keep it divided.
    pub divide_at: Option<usize>,
}

/// The average time of recent steps, from those that were timed.
#[derive(Default)]
struct Pace {
    steps: f64,
    us: f64,
}

impl Pace {
    fn add(&mut self, since: Instant) {
        self.steps += 1.;
        self.us += since.elapsed().as_secs_f64() * 1e6;
        if self.steps >= 64. {
            self.steps /= 2.;
            self.us /= 2.;
        }
    }

    fn us_per_step(&self) -> f64 {
        self.us / self.steps.max(1.)
    }
}

/// Simulates a design from a recording of its inputs.
pub struct Runner<'a> {
    aig: &'a AIG,
    script: &'a FlattenedScriptV1,
    /// The whole design. While the design is divided, this has an old state.
    model: Model,
    team: Option<Team>,
    threads: Threads,
    pace: Pace,
    /// About how long a step takes on one thread once its chunks are merged.
    alone_us: f64,
    /// The chunks to merge if the design goes back to one thread.
    merge: Option<Merge>,
    slow_batches: u32,
    /// What the last step changed, while the design is divided.
    changes: Vec<(u32, u32)>,
}

impl<'a> Runner<'a> {
    pub fn new(
        aig: &'a AIG,
        script: &'a FlattenedScriptV1,
        model: Model,
        mut threads: Threads,
    ) -> Self {
        assert!(threads.max > 0);
        let cores = performance_cores();
        if threads.divide_at.is_some() {
            threads.max = threads.max.min(MAX_FORCED);
        } else if threads.max > cores {
            clilog::info!("Using at most {cores} threads, one for each performance core");
            threads.max = cores;
        }
        Self {
            aig,
            script,
            model,
            team: None,
            threads,
            pace: Pace::default(),
            alone_us: 0.,
            merge: None,
            slow_batches: 0,
            changes: Vec::new(),
        }
    }

    /// Run step `step` of `states`, which has a state-buffer snapshot for the start and one
    /// after each step, with every step's inputs. Adds the step's outputs to the snapshot
    /// after it. Steps have to be in order.
    ///
    /// Returns the watched flops and RAM outputs that the step changed, as
    /// [`Model::changes`] does.
    pub fn step(&mut self, states: &mut [u32], step: usize) -> &[(u32, u32)] {
        let slot = self.script.effective_state_size() as usize;
        assert_eq!(states.len() % slot, 0);
        if self.team.as_ref().is_some_and(|team| team.end() == step) {
            self.next_batch(states, slot, step);
        }
        let Some(team) = &mut self.team else {
            self.step_alone(states, slot, step);
            return self.model.changes();
        };
        let after = &mut states[(step + 1) * slot..][..slot];
        team.join_step(step, after, &mut self.changes);
        &self.changes
    }

    fn step_alone(&mut self, states: &mut [u32], slot: usize, step: usize) {
        let steps_left = states.len() / slot - 2 - step;
        let (before, after) = states[step * slot..].split_at_mut(slot);
        let start = (self.threads.max > 1 && step % TIMED_STEPS == 0).then(Instant::now);
        let merge = self.model.evaluate(before);
        self.model.write_outputs(after);
        self.model.write_watched(after);
        if let Some(start) = start {
            self.pace.add(start);
        }
        if let Some(at) = self.threads.divide_at.filter(|&at| at > step) {
            if at == step + 1 && self.threads.max > 1 {
                self.divide(self.threads.max, step + 1);
            }
        } else if let Some(merge) = merge {
            self.alone_us = self.pace.us_per_step() * merge.time_left();
            let count = self.useful_threads(steps_left);
            if count > 1 && self.divide(count, step + 1) {
                self.merge = Some(merge);
            } else {
                self.model.merge_chunks(&merge.groups);
                // Chunks merge only once, so the design won't be divided later either.
                self.threads.max = 1;
            }
        }
    }

    /// How many threads are worth using for the rest of the run.
    fn useful_threads(&self, steps_left: usize) -> usize {
        if self.threads.max == 1 {
            return 1;
        }
        let count = self
            .threads
            .max
            .min((self.alone_us / US_PER_THREAD) as usize);
        if count < 2 {
            clilog::info!(
                "Staying on one thread, because a step takes only about {:.1} us",
                self.alone_us
            );
            return 1;
        }
        let gained = steps_left as f64 * self.alone_us * (1. - 1. / count as f64);
        if gained < self.model.plan().num_gates as f64 * DIVIDE_US_PER_GATE {
            clilog::info!("Staying on one thread, because the run ends soon");
            return 1;
        }
        count
    }

    /// Divide the design for up to `count` threads, before `step`. Returns whether it could.
    fn divide(&mut self, count: usize, step: usize) -> bool {
        let start = Instant::now();
        let profile = self.model.profile().expect("the chunks haven't merged");
        let owners = assign(self.aig, profile, count);
        if owners.iter().all(|&owner| owner == 0) {
            clilog::info!("Staying on one thread, because the design can't be divided");
            return false;
        }
        let division = Division::new(self.aig, self.script, &self.model, &owners);
        let words = self.model.recorded_words();
        let team = Team::new(division, step, self.alone_us, words);
        let gates = team.parts.iter().map(|p| p.model.plan().num_gates);
        clilog::info!(
            "Divided the design for {} threads after {} steps, in {:.2} s. Gates in each: {:?}",
            team.parts.len(),
            step,
            start.elapsed().as_secs_f64(),
            gates.collect::<Vec<_>>()
        );
        self.team = Some(team);
        true
    }

    /// Run a batch from `step`, or go back to one thread.
    fn next_batch(&mut self, states: &[u32], slot: usize, step: usize) {
        let team = self.team.as_mut().expect("the design is divided");
        let ran = !team.batch.is_empty();
        if ran && team.batch_us > self.alone_us && self.threads.divide_at.is_none() {
            self.slow_batches += 1;
        } else {
            self.slow_batches = 0;
        }
        if self.slow_batches == SLOW_BATCHES {
            clilog::info!(
                "Going back to one thread after {} steps: with {} threads a step takes {:.2} us, \
                 and with one about {:.2}",
                step,
                team.parts.len(),
                team.batch_us,
                self.alone_us
            );
            self.go_back();
            return;
        }
        let steps_left = states.len() / slot - 1 - step;
        assert!(steps_left > 0, "there is no step {step}");
        let steps = (BATCH_US / team.batch_us.max(0.1)) as usize;
        team.run(states, slot, step..step + steps.clamp(1, steps_left));
    }

    /// Go back to one thread for the rest of the run.
    pub(super) fn go_back(&mut self) {
        let team = self.team.take().expect("the design is divided");
        if let Some(merge) = self.merge.take() {
            self.model.merge_chunks(&merge.groups);
        }
        let division = Division {
            parts: team.parts,
            published: team.published,
        };
        division.join(self.aig, self.script, &mut self.model);
        self.threads = Threads {
            max: 1,
            divide_at: None,
        };
    }

    /// Whether the design is divided.
    #[cfg(test)]
    pub(super) fn is_divided(&self) -> bool {
        self.team.is_some()
    }

    /// Log how fast the threads were.
    pub fn report(&self) {
        if let Some(team) = self.team.as_ref().filter(|team| team.steps > 0) {
            clilog::info!(
                "{} threads took {:.3} us for each of their {} steps",
                team.parts.len(),
                team.total_us / team.steps as f64,
                team.steps
            );
        }
    }
}

/// What one part computes in a batch. Its thread is the only one to write here.
#[derive(Default)]
struct Record {
    /// [`Model::record`] of each step.
    words: Vec<u32>,
    /// [`Model::changes`] of each step, which comes first.
    changes: Vec<(usize, u32, u32)>,
}

/// How far a part is. Steps count from 1.
#[derive(Default)]
struct Progress {
    /// The last step for which it has read the others' state.
    pulled: OwnLine<AtomicU64>,
    /// The last step that it has published.
    published: OwnLine<AtomicU64>,
}

/// Where a recorded word goes.
struct Place {
    part: usize,
    /// Its place in a step's record.
    from: usize,
    /// Its word in the state buffer.
    to: usize,
    /// Parts can share a word, with different bits. Whether this is the first part.
    first: bool,
}

/// The parts of a divided design, with a thread for each.
struct Team {
    parts: Vec<Part>,
    published: Vec<Published>,
    progress: Vec<Progress>,
    records: Vec<Record>,
    places: Vec<Place>,
    /// How many words each part records in a step.
    strides: Vec<usize>,
    /// The next of each part's changes to join.
    next_change: Vec<usize>,
    /// The step of the run that the parts call 0.
    start: usize,
    /// The steps in the records.
    batch: Range<usize>,
    /// The time for each step in the last batch.
    batch_us: f64,
    total_us: f64,
    steps: usize,
}

impl Team {
    /// Take over at step `start`. `words` are the words that a model of the whole design
    /// records, and `guess_us` is a first guess at the time for a step.
    fn new(division: Division, start: usize, guess_us: f64, words: Vec<usize>) -> Self {
        let Division {
            mut parts,
            published,
        } = division;
        parts.iter_mut().for_each(|p| p.model.keep_lines_apart());
        let mut seen = BTreeSet::new();
        let mut places = Vec::new();
        for (part, Part { model, .. }) in parts.iter().enumerate() {
            for (from, to) in model.recorded_words().into_iter().enumerate() {
                places.push(Place {
                    part,
                    from,
                    to,
                    first: seen.insert(to),
                });
            }
        }
        assert_eq!(seen, words.into_iter().collect(), "words without a part");
        let count = parts.len();
        Self {
            strides: (parts.iter())
                .map(|p| p.model.recorded_words().len())
                .collect(),
            progress: (0..count).map(|_| Progress::default()).collect(),
            records: (0..count).map(|_| Record::default()).collect(),
            next_change: vec![0; count],
            parts,
            published,
            places,
            start,
            batch: start..start,
            batch_us: guess_us,
            total_us: 0.,
            steps: 0,
        }
    }

    /// The step after the last one that has run.
    fn end(&self) -> usize {
        self.batch.end
    }

    /// Run `batch`, whose inputs are in `states`.
    fn run(&mut self, states: &[u32], slot: usize, batch: Range<usize>) {
        assert_eq!(batch.start, self.batch.end);
        let start = Instant::now();
        let shared = Shared {
            published: &self.published,
            progress: &self.progress,
            readers: (0..self.parts.len())
                .map(|p| {
                    let reads = |&r: &usize| self.parts[r].reads(p);
                    (0..self.parts.len()).filter(reads).collect()
                })
                .collect(),
            states,
            slot,
            batch: batch.clone(),
            start: self.start,
            stopped: AtomicBool::new(false),
        };
        let shared = &shared;
        std::thread::scope(|scope| {
            // Starting a thread can fail, and those that run already would wait for it.
            let _guard = StopOthers(&shared.stopped);
            let mut parts = self.parts.iter_mut().zip(&mut self.records).enumerate();
            let (_, (own_part, own_record)) = parts.next().expect("at least one part");
            for (p, (part, record)) in parts {
                scope.spawn(move || {
                    prefer_performance_cores();
                    shared.run_part(p, part, record);
                });
            }
            shared.run_part(0, own_part, own_record);
        });
        let us = start.elapsed().as_secs_f64() * 1e6;
        self.batch_us = us / batch.len() as f64;
        self.total_us += us;
        self.steps += batch.len();
        self.batch = batch;
        self.next_change.fill(0);
    }

    /// Put what the parts recorded for `step` into the snapshot after it, and give what it
    /// changed, by word.
    fn join_step(&mut self, step: usize, after: &mut [u32], changes: &mut Vec<(u32, u32)>) {
        assert!(self.batch.contains(&step));
        let at = step - self.batch.start;
        for place in &self.places {
            let word = self.records[place.part].words[at * self.strides[place.part] + place.from];
            match place.first {
                true => after[place.to] = word,
                false => after[place.to] |= word,
            }
        }
        changes.clear();
        for (record, next) in self.records.iter().zip(&mut self.next_change) {
            while let Some(&(at, word, bits)) = record.changes.get(*next) {
                assert!(at >= step, "a step was left out");
                if at != step {
                    break;
                }
                changes.push((word, bits));
                *next += 1;
            }
        }
        changes.sort_unstable();
        changes.dedup_by(|next, kept| {
            let same = next.0 == kept.0;
            if same {
                kept.1 |= next.1;
            }
            same
        });
    }
}

/// What the threads share in a batch.
struct Shared<'a> {
    published: &'a [Published],
    progress: &'a [Progress],
    /// The parts that read each part's state.
    readers: Vec<Vec<usize>>,
    states: &'a [u32],
    slot: usize,
    batch: Range<usize>,
    /// See [`Team::start`].
    start: usize,
    /// Set if a thread panics, so that the others don't wait for it.
    stopped: AtomicBool,
}

impl Shared<'_> {
    fn run_part(&self, p: usize, part: &mut Part, record: &mut Record) {
        let _guard = StopOthers(&self.stopped);
        let read: Vec<usize> = (0..self.progress.len())
            .filter(|&owner| part.reads(owner))
            .collect();
        // Records lie side by side in memory, so work on one that doesn't.
        let mut own = std::mem::take(record);
        own.words.clear();
        own.changes.clear();
        for at in self.batch.clone() {
            let step = (at - self.start) as u64 + 1;
            for &owner in &read {
                self.wait(&self.progress[owner].published, step - 1);
            }
            part.pull(self.published, step);
            self.progress[p].pulled.0.store(step, Release);

            let merge = part
                .model
                .evaluate(&self.states[at * self.slot..][..self.slot]);
            assert!(merge.is_none(), "parts have merged their chunks already");
            part.model.record(&mut own.words);
            let changes = part.model.changes().iter();
            own.changes
                .extend(changes.map(|&(word, bits)| (at, word, bits)));

            for &reader in &self.readers[p] {
                self.wait(&self.progress[reader].pulled, step);
            }
            part.publish(&self.published[p], step);
            self.progress[p].published.0.store(step, Release);
        }
        *record = own;
    }

    /// Wait until a part's progress is at `step`.
    fn wait(&self, progress: &OwnLine<AtomicU64>, step: u64) {
        let mut spins = 0;
        while progress.0.load(Acquire) < step {
            std::hint::spin_loop();
            spins += 1;
            if spins == 2000 {
                // It's taking long. The other thread may be waiting for this core.
                assert!(!self.stopped.load(Relaxed), "another thread panicked");
                std::thread::yield_now();
                spins = 0;
            }
        }
    }
}

struct StopOthers<'a>(&'a AtomicBool);

impl Drop for StopOthers<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.store(true, Relaxed);
        }
    }
}
