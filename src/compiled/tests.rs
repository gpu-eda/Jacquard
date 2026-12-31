// SPDX-License-Identifier: Apache-2.0
//! Compares the compiled model with a plain interpreter on random designs.

use super::Model;
use crate::aig::{DriverType, RAMBlock, AIG, DFF};
use crate::aigpdk::{AIGPDK_SRAM_ADDR_WIDTH, AIGPDK_SRAM_SIZE};
use crate::flatten::FlattenedScriptV1;
use rand::{Rng, SeedableRng};
use rand_chacha::ChaCha8Rng;
use rayon::prelude::*;
use std::ops::Range;

/// A signal's value, and whether it's X.
type Bit = (bool, bool);

fn bit_at(words: &[u32], pos: u32) -> bool {
    words[pos as usize >> 5] >> (pos & 31) & 1 != 0
}

/// Evaluates every gate on every step, in the simplest way that can be right. The
/// rules for X are those of the GPU kernels.
struct Interpreter {
    pins: Vec<Bit>,
    memory: Vec<Vec<(u32, u32)>>,
}

impl Interpreter {
    fn new(aig: &AIG, xprop: bool) -> Self {
        let mut pins = vec![(false, false); aig.drivers.len()];
        if xprop {
            for flop in aig.dffs.values().filter(|f| f.d_iv != 0) {
                pins[flop.q].1 = true;
            }
            for ram in aig.srams.values() {
                for &pin in ram.port_r_rd_data.iter().filter(|&&pin| pin != 0) {
                    pins[pin].1 = true;
                }
            }
        }
        let word = (0, if xprop { u32::MAX } else { 0 });
        Self {
            pins,
            memory: vec![vec![word; AIGPDK_SRAM_SIZE]; aig.srams.len()],
        }
    }

    fn step(
        &mut self,
        aig: &AIG,
        script: &FlattenedScriptV1,
        inputs: &[u32],
        inputs_x: &[u32],
    ) -> Vec<(u32, Bit)> {
        for (pin, driver) in aig.drivers.iter().enumerate() {
            match *driver {
                DriverType::AndGate(a, b) => {
                    let ((a, ax), (b, bx)) = (self.get(a), self.get(b));
                    self.pins[pin] = (a && b, (ax || bx) && (a || ax) && (b || bx));
                }
                DriverType::InputPort(_) => {
                    let pos = script.input_map[&pin];
                    self.pins[pin] = (bit_at(inputs, pos), bit_at(inputs_x, pos));
                }
                _ => {}
            }
        }
        let outputs = script
            .output_map
            .iter()
            .map(|(&iv, &pos)| (pos, self.get(iv)))
            .collect();
        let mut updates = Vec::new();
        let mut clock = |pin: usize, enable: Bit, new: Bit| {
            let (value, x) = if enable.0 { new } else { self.pins[pin] };
            updates.push((pin, (value, x || enable.1)));
        };
        for flop in aig.dffs.values().filter(|f| f.d_iv != 0) {
            clock(flop.q, self.get(flop.en_iv), self.get(flop.d_iv));
        }
        for (r, ram) in aig.srams.values().enumerate() {
            let word = |ivs: &[usize]| {
                (0..ivs.len()).fold((0u32, 0u32), |(value, x), bit| {
                    let (v, vx) = self.get(ivs[bit]);
                    (value | (v as u32) << bit, x | (vx as u32) << bit)
                })
            };
            let read = self.memory[r][word(&ram.port_r_addr_iv).0 as usize];
            for (bit, &pin) in ram.port_r_rd_data.iter().enumerate() {
                if pin != 0 {
                    let new = (read.0 >> bit & 1 != 0, read.1 >> bit & 1 != 0);
                    clock(pin, self.get(ram.port_r_en_iv), new);
                }
            }
            let (at, mask) = (word(&ram.port_w_addr_iv).0, word(&ram.port_w_wr_en_iv).0);
            let data = word(&ram.port_w_wr_data_iv);
            let old = &mut self.memory[r][at as usize];
            old.0 = old.0 & !mask | data.0 & mask;
            old.1 = old.1 & !mask | data.1 & mask;
        }
        for (pin, value) in updates {
            self.pins[pin] = value;
        }
        outputs
    }

    fn get(&self, iv: usize) -> Bit {
        let (value, x) = self.pins[iv >> 1];
        (value ^ (iv & 1 != 0), x)
    }
}

/// A model and an interpreter of the same design.
struct Pair<'a> {
    aig: &'a AIG,
    script: &'a FlattenedScriptV1,
    model: Model,
    reference: Interpreter,
}

impl<'a> Pair<'a> {
    fn new(aig: &'a AIG, script: &'a FlattenedScriptV1) -> Self {
        let xprop = script.xprop_enabled;
        Self {
            aig,
            script,
            model: Model::new(aig, script, true),
            reference: Interpreter::new(aig, xprop),
        }
    }

    /// Step both, and return the outputs, which must be the same.
    fn step(&mut self, inputs: &[u32], inputs_x: &[u32], when: &str) -> Vec<(u32, Bit)> {
        let half = self.script.reg_io_state_size as usize;
        let mut snapshot = vec![0; 2 * half];
        snapshot[..inputs.len()].copy_from_slice(inputs);
        snapshot[half..][..inputs_x.len()].copy_from_slice(inputs_x);
        self.model.step(&snapshot);
        self.model.write_outputs(&mut snapshot);
        let before = self.watched();
        let mut changes = vec![0; half];
        for &(word, bits) in self.model.changes() {
            changes[word as usize] = bits;
        }
        self.model.write_watched(&mut snapshot);
        let (values, x) = snapshot.split_at(half);
        let expected = self.reference.step(self.aig, self.script, inputs, inputs_x);
        for &(pos, bit) in &expected {
            let ours = (bit_at(values, pos), bit_at(x, pos));
            assert_eq!(ours, bit, "(value, x) of output {pos}, {when}");
        }
        for ((pos, old), (_, new)) in before.into_iter().zip(self.watched()) {
            let ours = (bit_at(values, pos), bit_at(x, pos));
            assert_eq!(ours, new, "(value, x) of state bit {pos}, {when}");
            // From X to X isn't a change.
            let changed = !(old.1 && new.1) && old != new;
            assert_eq!(bit_at(&changes, pos), changed, "state bit {pos}, {when}");
        }
        expected
    }

    /// The interpreter's flops and RAM outputs that have a place in the state.
    fn watched(&self) -> Vec<(u32, Bit)> {
        let is_state = |pin: usize| {
            matches!(
                self.aig.drivers[pin],
                DriverType::DFF(_) | DriverType::SRAM(_)
            )
        };
        let places = self.script.input_map.iter();
        places
            .filter(|(&pin, _)| is_state(pin))
            .map(|(&pin, &pos)| (pos, self.reference.pins[pin]))
            .collect()
    }
}

/// A random design with clock domains, flops with their own enables, constant
/// inputs and RAMs whose few addresses collide often.
fn random_design(rng: &mut ChaCha8Rng, gates: usize) -> (AIG, Vec<usize>) {
    let (num_inputs, num_flops, num_rams) = (40, 400, 3);
    let mut drivers = vec![DriverType::Tie0];
    let mut add = |driver| {
        drivers.push(driver);
        drivers.len() - 1
    };
    let inputs: Vec<usize> = (0..num_inputs)
        .map(|i| add(DriverType::InputPort(i)))
        .collect();
    let qs: Vec<usize> = (0..num_flops).map(|i| add(DriverType::DFF(i))).collect();
    let ram_data: Vec<[usize; 32]> = (0..num_rams)
        .map(|r| {
            std::array::from_fn(|bit| match bit {
                5 => 0, // unconnected
                _ => add(DriverType::SRAM(r)),
            })
        })
        .collect();
    for _ in 0..gates {
        let last = drivers.len();
        // Recent pins give depth, and any pin gives sharing.
        let mut operand = || {
            let from = if rng.gen_bool(0.3) { last - 30 } else { 0 };
            rng.gen_range(from * 2..last * 2)
        };
        let gate = DriverType::AndGate(operand(), operand());
        drivers.push(gate);
    }
    let ivs = drivers.len() * 2;
    let shared = [rng.gen_range(2..ivs), inputs[0] * 2, inputs[1] * 2 + 1];

    let mut aig = AIG {
        num_aigpins: drivers.len() - 1,
        drivers,
        ..Default::default()
    };
    for (i, &q) in qs.iter().enumerate() {
        let en_iv = match i % 8 {
            0..=1 => shared[0],
            2..=3 => shared[1],
            4..=5 => shared[2],
            6 => 1,
            _ => rng.gen_range(0..ivs),
        };
        aig.dffs.insert(
            i,
            DFF {
                // A constant flop in a clock domain, and one outside.
                d_iv: if i == 0 || i == 7 {
                    0
                } else {
                    rng.gen_range(0..ivs)
                },
                en_iv,
                clock_en_iv: en_iv,
                q,
            },
        );
    }
    // Half the RAM inputs come straight from a RAM's data, with no gate between.
    let ram_input = |rng: &mut ChaCha8Rng| match rng.gen_range(0..64) {
        bit if bit < 32 && bit != 5 => {
            ram_data[rng.gen_range(0..num_rams)][bit] * 2 + rng.gen_range(0..2)
        }
        _ => rng.gen_range(0..ivs),
    };
    for (r, &port_r_rd_data) in ram_data.iter().enumerate() {
        let mut address = || -> [usize; AIGPDK_SRAM_ADDR_WIDTH] {
            std::array::from_fn(|bit| match bit {
                0 | 12 => ram_input(rng),
                _ => 0,
            })
        };
        let (port_r_addr_iv, port_w_addr_iv) = (address(), address());
        aig.srams.insert(
            r,
            RAMBlock {
                port_r_addr_iv,
                port_r_en_iv: inputs[2 + r] * 2,
                port_r_rd_data,
                port_w_addr_iv,
                port_w_wr_en_iv: std::array::from_fn(|bit| match bit % 2 {
                    0 => inputs[5 + r] * 2,
                    _ => rng.gen_range(0..ivs),
                }),
                port_w_wr_data_iv: std::array::from_fn(|_| ram_input(rng)),
            },
        );
    }
    // Watch the whole state, and some of the logic.
    for pin in qs.iter().chain(ram_data.iter().flatten()) {
        if *pin != 0 {
            aig.primary_outputs.insert(pin * 2);
        }
    }
    for _ in 0..100 {
        aig.primary_outputs.insert(rng.gen_range(2..ivs));
    }
    (aig, inputs)
}

/// Compare with and without X, merging in a busy spell, a quiet one, and before the
/// first step.
#[test]
fn matches_an_interpreter_on_random_designs() {
    [None, Some(0), Some(110), Some(140)]
        .into_par_iter()
        .for_each(|merge_at| {
            compare_with_interpreter(merge_at, false);
            compare_with_interpreter(merge_at, true);
        });
}

/// Neighbouring chunks in groups of one to five.
fn random_groups(rng: &mut ChaCha8Rng, chunks: usize) -> Vec<Range<usize>> {
    let mut groups = Vec::new();
    let mut start = 0;
    while start < chunks {
        let end = chunks.min(start + rng.gen_range(1..=5));
        groups.push(start..end);
        start = end;
    }
    groups
}

fn compare_with_interpreter(merge_at: Option<usize>, xprop: bool) {
    for (seed, gates) in [(1, 0), (2, 150), (3, 3000), (4, 3000), (5, 10_000)] {
        let mut rng = ChaCha8Rng::seed_from_u64(seed);
        let (aig, layout) = random_design(&mut rng, gates);
        let mut script = FlattenedScriptV1::io_only(&aig, layout, xprop);
        script.place_flops(&aig);
        let mut pair = Pair::new(&aig, &script);
        assert_eq!(pair.model.plan().num_flops, aig.dffs.len());
        assert!(
            pair.model.plan().domains.len() >= 2,
            "the design has clock domains"
        );
        let (mut inputs, mut inputs_x) = ([0u32; 2], [0u32; 2]);
        let (mut toggles, mut known, mut unknown) = (0, 0, 0);
        let mut before = Vec::new();
        for cycle in 0..300 {
            if merge_at == Some(cycle) {
                let groups = random_groups(&mut rng, pair.model.plan().chunk_ranges.len());
                pair.model.merge_chunks(&groups);
                assert_eq!(pair.model.plan().chunk_ranges.len(), groups.len());
            }
            // Quiet spells test that idle logic is skipped safely.
            if cycle % 50 < 25 {
                for _ in 0..rng.gen_range(1..8) {
                    inputs[rng.gen_range(0..2)] ^= 1 << rng.gen_range(0..32);
                }
                if xprop && rng.gen_bool(0.3) {
                    inputs_x[rng.gen_range(0..2)] ^= 1 << rng.gen_range(0..32);
                }
            }
            let when = format!("seed {seed}, cycle {cycle}, merged at {merge_at:?}");
            let outputs = pair.step(&inputs, &inputs_x, &when);
            unknown += outputs.iter().filter(|(_, bit)| bit.1).count();
            known += outputs.iter().filter(|(_, bit)| !bit.1).count();
            toggles += (before != outputs) as usize;
            before = outputs;
        }
        assert!(toggles > 30, "seed {seed} hardly changed: {toggles}");
        assert!(
            known > 1000 && (unknown > 1000) == xprop,
            "{known} {unknown}"
        );
    }
}

#[test]
fn a_busy_design_merges_its_chunks() {
    let mut rng = ChaCha8Rng::seed_from_u64(6);
    let (aig, layout) = random_design(&mut rng, 3000);
    let script = FlattenedScriptV1::io_only(&aig, layout, false);
    let mut pair = Pair::new(&aig, &script);
    let chunks = pair.model.plan().chunk_ranges.len();
    for cycle in 0..2000 {
        let inputs = [rng.gen(), rng.gen()];
        pair.step(&inputs, &[0; 2], &format!("cycle {cycle}"));
    }
    let merged = pair.model.plan().chunk_ranges.len();
    assert!(merged < chunks, "{chunks} chunks stayed apart");
}

/// X comes and goes on a clock enable and a RAM's data while everything else is still,
/// so that nothing but the X can wake what depends on it.
#[test]
fn x_alone_reaches_flops_and_rams() {
    const ENABLE: u32 = 1;
    const DATA: u32 = 2;
    let mut drivers = vec![DriverType::Tie0];
    drivers.extend((0..2).map(DriverType::InputPort));
    let data = 2 * 2;
    // Enough flops with a gate each for several chunks, all in one clock domain.
    let flops = 600;
    let first_q = drivers.len();
    drivers.extend((0..flops).map(DriverType::DFF));
    let first_gate = drivers.len();
    // A flop holds the data, inverted for every other one.
    drivers.extend((0..flops).map(|i| DriverType::AndGate(data + i % 2, 1)));
    let read_data = std::array::from_fn(|_| {
        drivers.push(DriverType::SRAM(0));
        drivers.len() - 1
    });
    let mut aig = AIG {
        num_aigpins: drivers.len() - 1,
        drivers,
        ..Default::default()
    };
    for i in 0..flops {
        let flop = DFF {
            d_iv: (first_gate + i) * 2,
            en_iv: 2,
            clock_en_iv: 2,
            q: first_q + i,
        };
        aig.dffs.insert(i, flop);
        aig.primary_outputs.insert((first_q + i) * 2);
    }
    let ram = RAMBlock {
        port_r_addr_iv: [0; AIGPDK_SRAM_ADDR_WIDTH],
        port_r_en_iv: 1,
        port_r_rd_data: read_data,
        port_w_addr_iv: [0; AIGPDK_SRAM_ADDR_WIDTH],
        port_w_wr_en_iv: [1; 32],
        port_w_wr_data_iv: [data; 32],
    };
    aig.srams.insert(0, ram);
    aig.primary_outputs.extend(read_data.map(|pin| pin * 2));

    let script = FlattenedScriptV1::io_only(&aig, vec![1, 2], true);
    for merge in [false, true] {
        let mut pair = Pair::new(&aig, &script);
        let chunks = pair.model.plan().chunk_ranges.len();
        assert!(chunks > 1);
        assert_eq!(pair.model.plan().domains.len(), 1);
        if merge {
            pair.model.merge_chunks(&[0..chunks]);
        }
        // How many outputs are X before each edge: 600 flops, then 32 RAM bits.
        let mut unknown = Vec::new();
        for (edge, x) in [0, 0, 0, ENABLE, 0, 0, DATA, DATA, DATA, 0, 0, 0]
            .into_iter()
            .enumerate()
        {
            let outputs = pair.step(&[ENABLE | DATA], &[x], &format!("edge {edge}, {merge}"));
            unknown.push(outputs.iter().filter(|(_, bit)| bit.1).count());
        }
        assert_eq!(
            unknown,
            [632, 32, 0, 0, 600, 0, 0, 600, 632, 632, 32, 0],
            "merged: {merge}"
        );
    }
}

/// A RAM wired straight to another's read data takes the value from before the edge,
/// whichever comes first.
#[test]
fn chained_rams_read_before_the_edge() {
    for first in [0, 1] {
        let mut drivers = vec![DriverType::Tie0, DriverType::InputPort(0)];
        let data: [[usize; 32]; 2] = std::array::from_fn(|r| {
            std::array::from_fn(|_| {
                drivers.push(DriverType::SRAM(r));
                drivers.len() - 1
            })
        });
        let mut aig = AIG {
            num_aigpins: drivers.len() - 1,
            drivers,
            ..Default::default()
        };
        // RAM 0 stores the input. RAM 1 stores what RAM 0 last read.
        let sources = [[2; 32], data[0].map(|pin| pin * 2)];
        for r in [first, 1 - first] {
            aig.srams.insert(
                r,
                RAMBlock {
                    port_r_addr_iv: [0; AIGPDK_SRAM_ADDR_WIDTH],
                    port_r_en_iv: 1,
                    port_r_rd_data: data[r],
                    port_w_addr_iv: [0; AIGPDK_SRAM_ADDR_WIDTH],
                    port_w_wr_en_iv: [1; 32],
                    port_w_wr_data_iv: sources[r],
                },
            );
        }
        let watched = data[1][0] * 2;
        aig.primary_outputs.insert(watched);
        let script = FlattenedScriptV1::io_only(&aig, vec![1], false);
        let mut model = Model::new(&aig, &script, false);
        let mut snapshot = vec![0; script.reg_io_state_size as usize];
        let pos = script.output_map[&watched] as usize;
        let seen: Vec<u32> = (0..7)
            .map(|cycle| {
                snapshot[0] = (cycle == 0) as u32;
                model.step(&snapshot);
                model.write_outputs(&mut snapshot);
                snapshot[pos >> 5] >> (pos & 31) & 1
            })
            .collect();
        // Two edges through each RAM.
        assert_eq!(seen, [0, 0, 0, 0, 1, 0, 0], "RAM {first} first");
    }
}
