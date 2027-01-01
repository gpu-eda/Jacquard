// SPDX-License-Identifier: Apache-2.0
//! The state of a compiled design, and its evaluation.

use super::codegen::{self, Code};
use super::divide::LINE;
use super::lanes;
use super::merge::{self, Merge, Profile};
use super::plan::{Plan, Program, Ram, SlotIv, StateWord, NONE};
use crate::aig::{state_pins, DriverType, AIG};
use crate::aigpdk::AIGPDK_SRAM_SIZE;
use crate::flatten::FlattenedScriptV1;
use crate::sim::violations::changed_bits;
use std::ops::Range;

/// What a run with X keeps besides the lanes of each slot.
struct XState {
    /// Where the X bits start in a snapshot, which has the values first.
    half: usize,
    /// The bits that are X in the model's `inputs`, `outputs`, `watched` and `memory`.
    inputs: Vec<u32>,
    outputs: Vec<u32>,
    watched: Vec<u32>,
    memory: Vec<u32>,
    /// The flop ranges of each clock domain.
    domain_ranges: Vec<Vec<u32>>,
    /// Clock domains whose enable is X on this edge.
    unsure: Vec<bool>,
}

/// A compiled design. Power-up state is all zeros, as on the GPU backends. With X,
/// flops and RAMs are also X until something writes them, except a flop whose data is
/// constant 0.
pub struct Model {
    plan: Plan,
    code: Code,
    state: Vec<u64>,
    next: Vec<u64>,
    /// One byte per user, kept in words so that eight can be tested at once.
    /// Bytes in a `Vec<u8>` read more simply, but ran Rocket about 12% slower.
    wake: Vec<u64>,
    inputs: Vec<u32>,
    outputs: Vec<u32>,
    /// The words of [`Plan::watched`], after the last step.
    watched: Vec<u32>,
    /// Which watched bits the last step changed, by word of the state buffer.
    changes: Vec<(u32, u32)>,
    memory: Vec<u32>,
    /// Flop ranges computed but not yet committed, by domain. The last entry holds
    /// the flops that always commit.
    waiting: Vec<Vec<u32>>,
    pending: Vec<bool>,
    /// Whether each clock domain commits on this edge.
    commits: Vec<bool>,
    /// RAMs read on this edge.
    reads: Vec<Read>,
    /// The words of [`Plan::published`], each with its X bits, after the last step.
    published: Vec<(u64, u64)>,
    /// Which of them the last step changed.
    published_changes: Vec<u32>,
    /// The flops and RAM outputs that this model computes: aigpin and slot.
    state_slots: Vec<(u32, u32)>,
    /// Only in a run with X.
    x: Option<Box<XState>>,
    /// Counts what runs, until busy neighbours are merged.
    profile: Option<Box<Profile>>,
}

struct Read {
    ram: usize,
    /// Without data, the outputs keep their values and only become X.
    data: Option<u32>,
    x: u32,
}

/// The flops, RAM outputs and RAM contents of a design between two steps, to move them
/// from one model to another.
pub struct DesignState {
    /// Each flop's and RAM output's lanes, by aigpin.
    signals: Vec<u64>,
    /// As [`Model::memory`] and [`Model::memory_x`].
    memory: Vec<u32>,
    memory_x: Vec<u32>,
}

/// Marks a pin that no model has saved. No signal has this in its lanes.
const UNSAVED: u64 = 1;

impl DesignState {
    pub fn new(aig: &AIG, xprop: bool) -> Self {
        let words = aig.srams.len() * AIGPDK_SRAM_SIZE;
        Self {
            signals: vec![UNSAVED; aig.drivers.len()],
            memory: vec![0; words],
            memory_x: vec![0; if xprop { words } else { 0 }],
        }
    }
}

impl Model {
    /// Compile `aig`. `script` gives the place of its inputs and outputs in the
    /// state buffer, and of any flops and RAM outputs to watch, and can come from [`FlattenedScriptV1::io_only`].
    ///
    /// If `script` has X, `inputs_can_be_x` says whether inputs may be X too.
    pub fn new(aig: &AIG, script: &FlattenedScriptV1, inputs_can_be_x: bool) -> Self {
        let xprop = script.xprop_enabled;
        let x_capable = match xprop {
            true => aig.compute_x_capable_pins(inputs_can_be_x).0,
            false => Vec::new(),
        };
        let (plan, program) = Plan::new(aig, script, x_capable);
        let mut model = Self::from_plan(aig, script, plan, &program);
        model.profile = Some(Box::new(Profile::new(program)));
        model
    }

    /// Compile a plan of `aig` that is final, so nothing counts what runs.
    pub(super) fn from_plan(
        aig: &AIG,
        script: &FlattenedScriptV1,
        plan: Plan,
        program: &Program,
    ) -> Self {
        let xprop = script.xprop_enabled;
        let code = codegen::compile(program);
        assert_eq!(code.functions().len(), plan.chunk_ranges.len());
        let mut state = vec![0; plan.num_slots];
        for (pin, _) in program.x_capable.iter().enumerate().filter(|(_, &x)| x) {
            if matches!(aig.drivers[pin], DriverType::DFF(_) | DriverType::SRAM(_)) {
                let slot = program.slot_of[pin];
                // A flop with both Q and Q_N connected leaves a pin without a slot.
                if slot != NONE {
                    state[slot as usize] = lanes::signal(false, true);
                }
            }
        }
        // An opaque RAM can have output pins that aren't in its read data. They have a slot
        // and stay 0, so no model computes them.
        let state_slots = state_pins(aig.dffs.values(), aig.srams.values())
            .map(|pin| (pin as u32, program.slot_of[pin]))
            .collect();
        let x = xprop.then(|| {
            Box::new(XState {
                watched: gather_words(&state, &plan.watched, read_x),
                half: script.xprop_state_offset as usize,
                inputs: vec![0; plan.input_slots.len().div_ceil(32)],
                outputs: vec![0; plan.outputs.len()],
                memory: vec![u32::MAX; plan.rams.len() * AIGPDK_SRAM_SIZE],
                domain_ranges: domain_ranges(&plan),
                unsure: vec![false; plan.domains.len()],
            })
        });
        Model {
            watched: gather_words(&state, &plan.watched, read_bit),
            changes: Vec::new(),
            published: gather_published(&state, &plan),
            published_changes: Vec::new(),
            state_slots,
            state,
            next: vec![0; plan.num_flops],
            wake: vec![u64::MAX; plan.wakes.count.div_ceil(8)],
            inputs: vec![0; plan.input_slots.len().div_ceil(32)],
            outputs: vec![0; plan.outputs.len()],
            memory: vec![0; plan.rams.len() * AIGPDK_SRAM_SIZE],
            waiting: vec![Vec::new(); plan.domains.len() + 1],
            pending: vec![false; plan.ranges.len()],
            commits: vec![false; plan.domains.len()],
            reads: Vec::new(),
            x,
            profile: None,
            plan,
            code,
        }
    }

    pub fn plan(&self) -> &Plan {
        &self.plan
    }

    /// The RAMs' contents, [`AIGPDK_SRAM_SIZE`] words each, in `AIG::srams` order.
    pub fn memory(&self) -> &[u32] {
        &self.memory
    }

    /// Change the RAMs before the first [`step`](Self::step). Later changes go
    /// unnoticed by a RAM whose ports are still.
    pub fn memory_mut(&mut self) -> &mut [u32] {
        &mut self.memory
    }

    /// Whether a flop is X. `index` is its place in `AIG::dffs`.
    pub fn flop_is_x(&self, index: usize) -> bool {
        lanes::is_x(self.state[self.plan.flop_slots[index] as usize])
    }

    /// Which bits of [`memory`](Self::memory) are X. Empty in a run without X.
    pub fn memory_x(&self) -> &[u32] {
        self.x.as_ref().map_or(&[], |x| &x.memory)
    }

    /// As [`memory_mut`](Self::memory_mut), with the bits that are X if the run has X.
    pub fn memory_and_x_mut(&mut self) -> (&mut [u32], Option<&mut [u32]>) {
        let x = self.x.as_mut().map(|x| &mut x.memory[..]);
        (&mut self.memory, x)
    }

    /// Take the inputs from a state-buffer snapshot, then evaluate. Merges busy chunks
    /// when that is worthwhile.
    pub fn step(&mut self, snapshot: &[u32]) {
        if let Some(merge) = self.evaluate(snapshot) {
            self.merge_chunks(&merge.groups);
        }
    }

    /// As [`step`](Self::step), but if it's time to merge chunks, leave that to the caller.
    pub(super) fn evaluate(&mut self, snapshot: &[u32]) -> Option<Merge> {
        self.set_inputs(snapshot);
        self.run_chunks();
        // The enables and outputs show the design before the edge, so read them
        // before the RAMs and flops change.
        for (commit, &enable) in self.commits.iter_mut().zip(&self.plan.domains) {
            *commit = read_bit(&self.state, enable);
        }
        if let Some(x) = &mut self.x {
            for (unsure, &enable) in x.unsure.iter_mut().zip(&self.plan.domains) {
                *unsure = read_x(&self.state, enable);
            }
        }
        self.read_outputs();
        self.run_rams();
        self.commit_flops();
        self.compare_watched();
        self.compare_published();
        self.profile.as_mut()?.end_step()
    }

    /// Make each of `groups` one chunk. Call this once, between two steps.
    pub(super) fn merge_chunks(&mut self, groups: &[Range<usize>]) {
        let start = std::time::Instant::now();
        let profile = self.profile.take().expect("chunks merge only once");
        let (steps, mut program) = (profile.steps(), profile.program);
        let old_chunks = program.chunks.len();
        merge::merge(&mut self.plan, &mut program, groups);
        self.wake_everything();
        if let Some(x) = &mut self.x {
            x.domain_ranges = domain_ranges(&self.plan);
        }
        self.code = codegen::compile(&program);
        clilog::info!(
            "Merged {} chunks into {} after {} steps, in {:.2} s",
            old_chunks,
            groups.len(),
            steps,
            start.elapsed().as_secs_f64()
        );
    }

    /// Run everything in the next step, as at power-up. That computes every flop's
    /// next value again, including those that wait for their domain's enable.
    fn wake_everything(&mut self) {
        self.wake = vec![u64::MAX; self.plan.wakes.count.div_ceil(8)];
        self.waiting.iter_mut().for_each(Vec::clear);
        self.pending = vec![false; self.plan.ranges.len()];
    }

    /// What has run so far, until busy chunks merge.
    pub(super) fn profile(&self) -> Option<&Profile> {
        self.profile.as_deref()
    }

    /// Copy the flops, RAM outputs and RAMs that this model computes. `rams` says which
    /// of the design's RAMs each of its own is.
    pub(super) fn save(&self, to: &mut DesignState, rams: &[usize]) {
        assert_eq!(rams.len(), self.plan.rams.len());
        for &(pin, slot) in &self.state_slots {
            let old = std::mem::replace(&mut to.signals[pin as usize], self.state[slot as usize]);
            assert_eq!(old, UNSAVED, "two models compute aigpin {pin}");
        }
        copy_rams(&self.memory, own_rams(rams), &mut to.memory);
        if let Some(x) = &self.x {
            copy_rams(&x.memory, own_rams(rams), &mut to.memory_x);
        }
    }

    /// Take over a design between two steps. `rams` is as in [`save`](Self::save), and
    /// `imported` are the pins and slots of the state that other models compute.
    pub(super) fn load(&mut self, from: &DesignState, rams: &[usize], imported: &[(u32, u32)]) {
        assert_eq!(rams.len(), self.plan.rams.len());
        for &(pin, slot) in self.state_slots.iter().chain(imported) {
            let signal = from.signals[pin as usize];
            assert_ne!(signal, UNSAVED, "no model computed aigpin {pin}");
            self.state[slot as usize] = signal;
        }
        let places = || own_rams(rams).map(|(own, design)| (design, own));
        copy_rams(&from.memory, places(), &mut self.memory);
        self.watched = gather_words(&self.state, &self.plan.watched, read_bit);
        if let Some(x) = &mut self.x {
            copy_rams(&from.memory_x, places(), &mut x.memory);
            x.watched = gather_words(&self.state, &self.plan.watched, read_x);
        }
        self.published = gather_published(&self.state, &self.plan);
        self.wake_everything();
    }

    /// Leave a gap after everything that a step writes, so that a thread that runs this
    /// model doesn't share a cache line with another thread's model.
    pub(super) fn keep_lines_apart(&mut self) {
        fn pad<T>(items: &mut Vec<T>) {
            items.reserve_exact(LINE.div_ceil(std::mem::size_of::<T>()));
        }
        // Name every field, so that a new one isn't forgotten.
        let Self {
            plan: _,
            code: _,
            state,
            next,
            wake,
            inputs,
            outputs,
            watched,
            changes,
            memory,
            waiting,
            pending,
            commits,
            reads,
            published,
            published_changes,
            state_slots: _,
            x,
            profile: _,
        } = self;
        pad(state);
        pad(next);
        pad(wake);
        pad(inputs);
        pad(outputs);
        pad(watched);
        pad(changes);
        pad(memory);
        waiting.iter_mut().for_each(pad);
        pad(waiting);
        pad(pending);
        pad(commits);
        pad(reads);
        pad(published);
        pad(published_changes);
        if let Some(x) = x {
            let XState {
                half: _,
                inputs,
                outputs,
                watched,
                memory,
                domain_ranges: _,
                unsure,
            } = &mut **x;
            pad(inputs);
            pad(outputs);
            pad(watched);
            pad(memory);
            pad(unsure);
        }
    }

    /// Change a slot that another model computes.
    pub(super) fn set_imported(&mut self, slot: u32, value: bool, x: bool) {
        let signal = lanes::signal(value, x);
        set_slot(&self.plan, &mut self.state, &mut self.wake, slot, signal);
    }

    /// The words of [`Plan::published`], each with its X bits.
    pub(super) fn published(&self) -> &[(u64, u64)] {
        &self.published
    }

    /// Which words of [`published`](Self::published) the last step changed.
    pub(super) fn published_changes(&self) -> &[u32] {
        &self.published_changes
    }

    /// The words of a state-buffer snapshot that [`record`](Self::record) gives.
    pub(super) fn recorded_words(&self) -> Vec<usize> {
        let words = || (self.plan.outputs.iter().chain(&self.plan.watched)).map(|w| w.word);
        let x = (self.x.iter()).flat_map(|x| words().map(move |word| x.half + word));
        words().chain(x).collect()
    }

    /// Add the outputs, and the watched flops and RAM outputs, to the end of `record`.
    pub(super) fn record(&self, record: &mut Vec<u32>) {
        record.extend_from_slice(&self.outputs);
        record.extend_from_slice(&self.watched);
        if let Some(x) = &self.x {
            record.extend_from_slice(&x.outputs);
            record.extend_from_slice(&x.watched);
        }
    }

    /// The watched flops and RAM outputs that the last step changed: a word of the
    /// state buffer and its bits, in order. From X to X isn't a change.
    pub fn changes(&self) -> &[(u32, u32)] {
        &self.changes
    }

    /// Copy the watched flops and RAM outputs into a state-buffer snapshot. Before the
    /// first step, that's their state at power-up.
    pub fn write_watched(&self, snapshot: &mut [u32]) {
        let x = self.x.as_ref().map(|x| (x.half, &x.watched[..]));
        write_words(&self.plan.watched, &self.watched, x, snapshot);
    }

    /// Copy the outputs into their words of a state-buffer snapshot.
    pub fn write_outputs(&self, snapshot: &mut [u32]) {
        let x = self.x.as_ref().map(|x| (x.half, &x.outputs[..]));
        write_words(&self.plan.outputs, &self.outputs, x, snapshot);
    }

    fn set_inputs(&mut self, snapshot: &[u32]) {
        for word in 0..self.inputs.len() {
            let values = snapshot[word];
            let mut changed = values ^ std::mem::replace(&mut self.inputs[word], values);
            let mut unknown = 0;
            if let Some(x) = &mut self.x {
                unknown = snapshot[x.half + word];
                changed |= unknown ^ std::mem::replace(&mut x.inputs[word], unknown);
            }
            while changed != 0 {
                let bit = changed.trailing_zeros();
                changed &= changed - 1;
                // The bits past the last input are padding.
                match self.plan.input_slots.get(word * 32 + bit as usize) {
                    None | Some(&NONE) => {}
                    Some(&slot) => {
                        self.state[slot as usize] =
                            lanes::signal(values >> bit & 1 != 0, unknown >> bit & 1 != 0);
                        wake_users(&self.plan, &mut self.wake, slot as usize);
                    }
                }
            }
        }
    }

    fn run_chunks(&mut self) {
        if *ALWAYS {
            self.wake.fill(u64::MAX);
        }
        let state = self.state.as_mut_ptr();
        let next = self.next.as_mut_ptr();
        let functions = self.code.functions();
        for group in 0..functions.len().div_ceil(8) {
            // A chunk can wake a later one in its own group, so look again after each.
            loop {
                let flags = u64::from_le(self.wake[group]);
                if flags == 0 {
                    break;
                }
                let chunk = group * 8 + flags.trailing_zeros() as usize / 8;
                clear_wake(&mut self.wake, chunk);
                let Some(run) = functions.get(chunk) else {
                    continue; // padding after the last chunk, set at power-up
                };
                if let Some(profile) = &mut self.profile {
                    profile.count(chunk);
                }
                // SAFETY: the code indexes only slots, flops and wake flags of the
                // plan that these arrays were sized from.
                unsafe { run(state, next, self.wake.as_mut_ptr().cast()) };
                for r in self.plan.chunk_ranges[chunk].clone() {
                    if !std::mem::replace(&mut self.pending[r], true) {
                        self.waiting[self.plan.ranges[r].domain].push(r as u32);
                    }
                }
            }
        }
    }

    fn read_outputs(&mut self) {
        for (w, StateWord { bits, .. }) in self.plan.outputs.iter().enumerate() {
            if clear_wake(&mut self.wake, self.plan.wakes.outputs + w) {
                self.outputs[w] = gather_bits(&self.state, bits, read_bit);
                if let Some(x) = &mut self.x {
                    x.outputs[w] = gather_bits(&self.state, bits, read_x);
                }
            }
        }
    }

    fn compare_watched(&mut self) {
        self.changes.clear();
        for (w, StateWord { word, bits }) in self.plan.watched.iter().enumerate() {
            if !clear_wake(&mut self.wake, self.plan.wakes.watched + w) {
                continue;
            }
            let new = gather_bits(&self.state, bits, read_bit);
            let old = std::mem::replace(&mut self.watched[w], new);
            let (mut old_x, mut new_x) = (0, 0);
            if let Some(x) = &mut self.x {
                new_x = gather_bits(&self.state, bits, read_x);
                old_x = std::mem::replace(&mut x.watched[w], new_x);
            }
            let changed = changed_bits((old, old_x), (new, new_x));
            if changed != 0 {
                self.changes.push((*word as u32, changed));
            }
        }
    }

    fn compare_published(&mut self) {
        self.published_changes.clear();
        for (w, slots) in self.plan.published.iter().enumerate() {
            if clear_wake(&mut self.wake, self.plan.wakes.published + w) {
                let new = gather_word(&self.state, slots);
                if std::mem::replace(&mut self.published[w], new) != new {
                    self.published_changes.push(w as u32);
                }
            }
        }
    }

    fn run_rams(&mut self) {
        for (r, ram) in self.plan.rams.iter().enumerate() {
            let flag = self.plan.wakes.rams + r;
            // With the same ports and contents as last time, it would read the same data.
            if !clear_wake(&mut self.wake, flag) {
                continue;
            }
            let gather = |ivs: &[SlotIv]| gather(&self.state, ivs, read_bit);
            let Ram {
                read_addr,
                read_en,
                write_addr,
                write_en,
                write_data,
                ..
            } = ram;
            let memory = &mut self.memory[r * AIGPDK_SRAM_SIZE..][..AIGPDK_SRAM_SIZE];
            // A read sees the contents from before a write on the same edge.
            let enabled = read_bit(&self.state, *read_en);
            // An X address or write enable counts as its value, as on the GPU.
            let unsure = self.x.is_some() && read_x(&self.state, *read_en);
            if enabled || unsure {
                let at = gather(read_addr) as usize;
                self.reads.push(Read {
                    ram: r,
                    data: enabled.then(|| memory[at]),
                    x: match &self.x {
                        _ if unsure => u32::MAX,
                        Some(x) => x.memory[r * AIGPDK_SRAM_SIZE + at],
                        None => 0,
                    },
                });
            }
            let mask = gather(write_en);
            if mask != 0 {
                let at = gather(write_addr) as usize;
                let mut write = |word: &mut u32, data: u32| {
                    let new = *word & !mask | data & mask;
                    if std::mem::replace(word, new) != new {
                        set_wake(&mut self.wake, flag);
                    }
                };
                write(&mut memory[at], gather(write_data));
                if let Some(x) = &mut self.x {
                    let data = self::gather(&self.state, write_data, read_x);
                    write(&mut x.memory[r * AIGPDK_SRAM_SIZE + at], data);
                }
            }
        }
        // One RAM's data can feed another's ports, which must see the old value, so
        // change nothing until every RAM has read its inputs.
        for read in self.reads.drain(..) {
            for (bit, &slot) in self.plan.rams[read.ram].read_data.iter().enumerate() {
                if slot != NONE {
                    let value = match read.data {
                        Some(data) => data >> bit & 1 != 0,
                        None => lanes::value(self.state[slot as usize]),
                    };
                    let signal = lanes::signal(value, read.x >> bit & 1 != 0);
                    set_slot(&self.plan, &mut self.state, &mut self.wake, slot, signal);
                }
            }
        }
    }

    fn commit_flops(&mut self) {
        let x = self.x.take();
        for domain in 0..self.waiting.len() {
            // The flops past the last domain always commit.
            let commits = self.commits.get(domain).copied().unwrap_or(true);
            if let Some(x) = x.as_ref().filter(|x| x.unsure.get(domain) == Some(&true)) {
                self.make_domain_x(domain, commits, &x.domain_ranges[domain]);
            } else if commits {
                for r in self.waiting[domain].drain(..) {
                    self.pending[r as usize] = false;
                    for flop in self.plan.ranges[r as usize].flops.clone() {
                        // Flop slots come first in the state, in the order of `next`.
                        if self.state[flop] != self.next[flop] {
                            self.state[flop] = self.next[flop];
                            wake_users(&self.plan, &mut self.wake, flop);
                        }
                    }
                }
            }
        }
        self.x = x;
    }

    /// After an edge that may or may not have clocked a domain, all its flops are X.
    /// Their values still follow the enable's value.
    fn make_domain_x(&mut self, domain: usize, commits: bool, ranges: &[u32]) {
        for &r in ranges {
            // A later edge has to commit them, even if their next values don't change.
            if !std::mem::replace(&mut self.pending[r as usize], true) {
                self.waiting[domain].push(r);
            }
            for flop in self.plan.ranges[r as usize].flops.clone() {
                let from = if commits { &self.next } else { &self.state };
                let signal = lanes::signal(lanes::value(from[flop]), true);
                set_slot(
                    &self.plan,
                    &mut self.state,
                    &mut self.wake,
                    flop as u32,
                    signal,
                );
            }
        }
    }
}

fn domain_ranges(plan: &Plan) -> Vec<Vec<u32>> {
    let mut of = vec![Vec::new(); plan.domains.len()];
    for (r, range) in plan.ranges.iter().enumerate() {
        // The flops that always commit have no enable to be X.
        if let Some(ranges) = of.get_mut(range.domain) {
            ranges.push(r as u32);
        }
    }
    of
}

fn read_bit(state: &[u64], iv: SlotIv) -> bool {
    lanes::value(state[(iv >> 1) as usize]) ^ (iv & 1 != 0)
}

fn read_x(state: &[u64], iv: SlotIv) -> bool {
    lanes::is_x(state[(iv >> 1) as usize])
}

/// A word with one bit for each of `ivs`.
fn gather(state: &[u64], ivs: &[SlotIv], read: fn(&[u64], SlotIv) -> bool) -> u32 {
    ivs.iter()
        .rev()
        .fold(0, |word, &iv| word << 1 | read(state, iv) as u32)
}

/// A word of the state buffer.
fn gather_bits(state: &[u64], bits: &[(SlotIv, u32)], read: fn(&[u64], SlotIv) -> bool) -> u32 {
    bits.iter()
        .fold(0, |word, &(iv, bit)| word | (read(state, iv) as u32) << bit)
}

fn gather_words(state: &[u64], words: &[StateWord], read: fn(&[u64], SlotIv) -> bool) -> Vec<u32> {
    words
        .iter()
        .map(|word| gather_bits(state, &word.bits, read))
        .collect()
}

/// The values and the X bits of up to 64 slots.
fn gather_word(state: &[u64], slots: &[u32]) -> (u64, u64) {
    slots.iter().rev().fold((0, 0), |(values, x), &slot| {
        let lanes = state[slot as usize];
        (
            values << 1 | lanes::value(lanes) as u64,
            x << 1 | lanes::is_x(lanes) as u64,
        )
    })
}

fn gather_published(state: &[u64], plan: &Plan) -> Vec<(u64, u64)> {
    let words = plan.published.iter();
    words.map(|slots| gather_word(state, slots)).collect()
}

/// Pairs of a model's own RAM and the design's.
fn own_rams(rams: &[usize]) -> impl Iterator<Item = (usize, usize)> + '_ {
    rams.iter().copied().enumerate()
}

/// Copy whole RAMs. `pairs` are the RAM's places in `from` and `to`.
fn copy_rams(from: &[u32], pairs: impl Iterator<Item = (usize, usize)>, to: &mut [u32]) {
    let words = |ram: usize| ram * AIGPDK_SRAM_SIZE..(ram + 1) * AIGPDK_SRAM_SIZE;
    for (source, target) in pairs {
        to[words(target)].copy_from_slice(&from[words(source)]);
    }
}

/// Copy words to their places in a snapshot. `x` has their X bits, and where those start.
fn write_words(
    words: &[StateWord],
    values: &[u32],
    x: Option<(usize, &[u32])>,
    snapshot: &mut [u32],
) {
    for (w, StateWord { word, .. }) in words.iter().enumerate() {
        snapshot[*word] = values[w];
        if let Some((half, x)) = x {
            snapshot[half + *word] = x[w];
        }
    }
}

static ALWAYS: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| codegen::spike("JQ_ALWAYS"));

/// Change a slot, and wake its users if that makes a difference.
fn set_slot(plan: &Plan, state: &mut [u64], wake: &mut [u64], slot: u32, signal: u64) {
    if std::mem::replace(&mut state[slot as usize], signal) != signal {
        wake_users(plan, wake, slot as usize);
    }
}

fn wake_users(plan: &Plan, wake: &mut [u64], slot: usize) {
    let users = plan.wake_start[slot] as usize..plan.wake_start[slot + 1] as usize;
    for &user in &plan.wake_items[users] {
        set_wake(wake, user as usize);
    }
}

/// The byte that generated code writes for `user`, as a mask of its word.
fn wake_mask(user: usize) -> u64 {
    u64::from_ne_bytes(std::array::from_fn(|b| if b == user % 8 { 1 } else { 0 }))
}

fn set_wake(wake: &mut [u64], user: usize) {
    wake[user / 8] |= wake_mask(user);
}

/// Clear a user's flag, and return whether it was set.
fn clear_wake(wake: &mut [u64], user: usize) -> bool {
    let word = &mut wake[user / 8];
    let set = *word & wake_mask(user) != 0;
    *word &= !(wake_mask(user) * 0xFF);
    set
}
