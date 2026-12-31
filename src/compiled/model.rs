// SPDX-License-Identifier: Apache-2.0
//! The state of a compiled design, and its evaluation.

use super::codegen::{self, Code};
use super::merge::{self, Profile};
use super::plan::{OutputWord, Plan, Ram, SlotIv, NONE};
use crate::aig::AIG;
use crate::aigpdk::AIGPDK_SRAM_SIZE;
use crate::flatten::FlattenedScriptV1;
use std::ops::Range;

/// Every bit of a slot holds the same value, so a change test is a comparison.
fn splat(bit: bool) -> u64 {
    (bit as u64).wrapping_neg()
}

/// A compiled design. Power-up state is all zeros, as on the GPU backends.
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
    memory: Vec<u32>,
    /// Flop ranges computed but not yet committed, by domain. The last entry holds
    /// the flops that always commit.
    waiting: Vec<Vec<u32>>,
    pending: Vec<bool>,
    /// Whether each clock domain commits on this edge.
    commits: Vec<bool>,
    /// RAMs read on this edge, with their data.
    reads: Vec<(usize, u32)>,
    /// Counts what runs, until busy neighbours are merged.
    profile: Option<Box<Profile>>,
}

impl Model {
    /// Compile `aig`. `script` gives the place of its inputs and outputs in the
    /// state buffer, and can come from [`FlattenedScriptV1::io_only`].
    pub fn new(aig: &AIG, script: &FlattenedScriptV1) -> Self {
        let (plan, program) = Plan::new(aig, script);
        let code = codegen::compile(&program);
        assert_eq!(code.functions().len(), plan.chunk_ranges.len());
        Model {
            state: vec![0; plan.num_slots],
            next: vec![0; plan.num_flops],
            wake: vec![u64::MAX; plan.num_wakes.div_ceil(8)],
            inputs: vec![0; plan.input_slots.len().div_ceil(32)],
            outputs: vec![0; plan.outputs.len()],
            memory: vec![0; plan.rams.len() * AIGPDK_SRAM_SIZE],
            waiting: vec![Vec::new(); plan.domains.len() + 1],
            pending: vec![false; plan.ranges.len()],
            commits: vec![false; plan.domains.len()],
            reads: Vec::new(),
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

    /// Take the input words at the start of a state-buffer snapshot, then evaluate.
    pub fn step(&mut self, inputs: &[u32]) {
        self.set_inputs(inputs);
        self.run_chunks();
        // The enables and outputs show the design before the edge, so read them
        // before the RAMs and flops change.
        for (commit, &enable) in self.commits.iter_mut().zip(&self.plan.domains) {
            *commit = read_bit(&self.state, enable);
        }
        self.read_outputs();
        self.run_rams();
        self.commit_flops();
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
        self.code = codegen::compile(&program);
        clilog::info!(
            "Merged {} chunks into {} after {} steps, in {:.2} s",
            old_chunks,
            groups.len(),
            steps,
            start.elapsed().as_secs_f64()
        );
    }

    /// Copy the outputs into their words of a state-buffer snapshot.
    pub fn write_outputs(&self, snapshot: &mut [u32]) {
        for (OutputWord { word, .. }, &value) in self.plan.outputs.iter().zip(&self.outputs) {
            snapshot[*word] = value;
        }
    }

    fn set_inputs(&mut self, words: &[u32]) {
        for word in 0..self.inputs.len() {
            let mut changed = words[word] ^ self.inputs[word];
            self.inputs[word] = words[word];
            while changed != 0 {
                let bit = changed.trailing_zeros();
                changed &= changed - 1;
                // The bits past the last input are padding.
                match self.plan.input_slots.get(word * 32 + bit as usize) {
                    None | Some(&NONE) => {}
                    Some(&slot) => {
                        self.state[slot as usize] = splat(words[word] >> bit & 1 != 0);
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
        for (w, OutputWord { bits, .. }) in self.plan.outputs.iter().enumerate() {
            if clear_wake(&mut self.wake, self.plan.output_wake_base + w) {
                self.outputs[w] = bits.iter().fold(0, |word, &(iv, bit)| {
                    word | (read_bit(&self.state, iv) as u32) << bit
                });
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
            let gather = |ivs: &[SlotIv]| {
                ivs.iter().rev().fold(0u32, |word, &iv| {
                    word << 1 | read_bit(&self.state, iv) as u32
                })
            };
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
            let data = read_bit(&self.state, *read_en).then(|| memory[gather(read_addr) as usize]);
            let mask = gather(write_en);
            if mask != 0 {
                let word = &mut memory[gather(write_addr) as usize];
                let new = *word & !mask | gather(write_data) & mask;
                if *word != new {
                    *word = new;
                    set_wake(&mut self.wake, flag);
                }
            }
            if let Some(data) = data {
                self.reads.push((r, data));
            }
        }
        // One RAM's data can feed another's ports, which must see the old value, so
        // change nothing until every RAM has read its inputs.
        for (r, data) in self.reads.drain(..) {
            for (bit, &slot) in self.plan.rams[r].read_data.iter().enumerate() {
                if slot != NONE {
                    let value = splat(data >> bit & 1 != 0);
                    if std::mem::replace(&mut self.state[slot as usize], value) != value {
                        wake_users(&self.plan, &mut self.wake, slot as usize);
                    }
                }
            }
        }
    }

    fn commit_flops(&mut self) {
        for (domain, ranges) in self.waiting.iter_mut().enumerate() {
            if !self.commits.get(domain).copied().unwrap_or(true) {
                continue;
            }
            for r in ranges.drain(..) {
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
}

fn read_bit(state: &[u64], iv: SlotIv) -> bool {
    (state[(iv >> 1) as usize] ^ iv as u64) & 1 != 0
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
