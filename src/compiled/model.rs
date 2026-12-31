// SPDX-License-Identifier: Apache-2.0
//! The state of a compiled design, and its evaluation.

use super::codegen::{self, Code};
use super::lanes;
use super::merge::{self, Profile};
use super::plan::{Plan, Ram, SlotIv, StateWord, NONE};
use crate::aig::{DriverType, AIG};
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
        let code = codegen::compile(&program);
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
            state,
            next: vec![0; plan.num_flops],
            wake: vec![u64::MAX; plan.num_wakes.div_ceil(8)],
            inputs: vec![0; plan.input_slots.len().div_ceil(32)],
            outputs: vec![0; plan.outputs.len()],
            memory: vec![0; plan.rams.len() * AIGPDK_SRAM_SIZE],
            waiting: vec![Vec::new(); plan.domains.len() + 1],
            pending: vec![false; plan.ranges.len()],
            commits: vec![false; plan.domains.len()],
            reads: Vec::new(),
            x,
            profile: Some(Box::new(Profile::new(program))),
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

    /// Take the inputs from a state-buffer snapshot, then evaluate.
    pub fn step(&mut self, snapshot: &[u32]) {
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
        if let Some(groups) = self.profile.as_mut().and_then(|p| p.end_step()) {
            self.merge_chunks(&groups);
        }
    }

    /// Make each of `groups` one chunk. Call this once, between two steps.
    pub(super) fn merge_chunks(&mut self, groups: &[Range<usize>]) {
        let start = std::time::Instant::now();
        let profile = self.profile.take().expect("chunks merge only once");
        let (steps, mut program) = (profile.steps(), profile.program);
        let old_chunks = program.chunks.len();
        merge::merge(&mut self.plan, &mut program, groups);
        // Run everything in the next step, as at power-up. That computes every flop's
        // next value again, including those that wait for their domain's enable.
        self.wake = vec![u64::MAX; self.plan.num_wakes.div_ceil(8)];
        self.waiting.iter_mut().for_each(Vec::clear);
        self.pending = vec![false; self.plan.ranges.len()];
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
            if clear_wake(&mut self.wake, self.plan.output_wake_base + w) {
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
            if !clear_wake(&mut self.wake, self.plan.watch_wake_base + w) {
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

    fn run_rams(&mut self) {
        for (r, ram) in self.plan.rams.iter().enumerate() {
            let flag = self.plan.ram_wake_base + r;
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
