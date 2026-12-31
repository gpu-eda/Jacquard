// SPDX-License-Identifier: Apache-2.0
//! Compares the compiled model with a plain interpreter on random designs.

use super::Model;
use crate::aig::{DriverType, RAMBlock, AIG, DFF};
use crate::aigpdk::{AIGPDK_SRAM_ADDR_WIDTH, AIGPDK_SRAM_SIZE};
use crate::flatten::FlattenedScriptV1;
use rand::{Rng, SeedableRng};
use rand_chacha::ChaCha8Rng;
use std::ops::Range;

/// Evaluates every gate on every step, in the simplest way that can be right.
struct Interpreter {
    pins: Vec<bool>,
    memory: Vec<Vec<u32>>,
}

impl Interpreter {
    fn new(aig: &AIG) -> Self {
        Self {
            pins: vec![false; aig.drivers.len()],
            memory: vec![vec![0; AIGPDK_SRAM_SIZE]; aig.srams.len()],
        }
    }

    fn step(&mut self, aig: &AIG, script: &FlattenedScriptV1, inputs: &[u32]) -> Vec<(u32, bool)> {
        for (pin, driver) in aig.drivers.iter().enumerate() {
            match *driver {
                DriverType::AndGate(a, b) => self.pins[pin] = self.get(a) && self.get(b),
                DriverType::InputPort(_) => {
                    let pos = script.input_map[&pin];
                    self.pins[pin] = inputs[pos as usize >> 5] >> (pos & 31) & 1 != 0;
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
        for flop in aig.dffs.values() {
            if self.get(flop.en_iv) {
                updates.push((flop.q, self.get(flop.d_iv)));
            }
        }
        for (r, ram) in aig.srams.values().enumerate() {
            let word = |ivs: &[usize]| {
                (0..ivs.len()).fold(0u32, |w, bit| w | (self.get(ivs[bit]) as u32) << bit)
            };
            let read = self.memory[r][word(&ram.port_r_addr_iv) as usize];
            if self.get(ram.port_r_en_iv) {
                for (bit, &pin) in ram.port_r_rd_data.iter().enumerate() {
                    if pin != usize::MAX {
                        updates.push((pin, read >> bit & 1 != 0));
                    }
                }
            }
            let (at, mask) = (word(&ram.port_w_addr_iv), word(&ram.port_w_wr_en_iv));
            let data = word(&ram.port_w_wr_data_iv);
            let old = &mut self.memory[r][at as usize];
            *old = *old & !mask | data & mask;
        }
        for (pin, value) in updates {
            self.pins[pin] = value;
        }
        outputs
    }

    fn get(&self, iv: usize) -> bool {
        self.pins[iv >> 1] ^ (iv & 1 != 0)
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
                5 => usize::MAX, // unconnected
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
                d_iv: rng.gen_range(0..ivs),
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
        if *pin != usize::MAX {
            aig.primary_outputs.insert(pin * 2);
        }
    }
    for _ in 0..100 {
        aig.primary_outputs.insert(rng.gen_range(2..ivs));
    }
    (aig, inputs)
}

#[test]
fn matches_an_interpreter_on_random_designs() {
    // Merge in a busy spell, a quiet one, and before the first step.
    for merge_at in [None, Some(0), Some(110), Some(140)] {
        compare_with_interpreter(merge_at);
    }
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

fn compare_with_interpreter(merge_at: Option<usize>) {
    for (seed, gates) in [(1, 0), (2, 150), (3, 3000), (4, 3000), (5, 10_000)] {
        let mut rng = ChaCha8Rng::seed_from_u64(seed);
        let (aig, layout) = random_design(&mut rng, gates);
        let script = FlattenedScriptV1::io_only(&aig, layout);
        let mut model = Model::new(&aig, &script);
        assert_eq!(model.plan().num_flops, aig.dffs.len());
        assert!(
            model.plan().domains.len() >= 2,
            "the design has clock domains"
        );
        let mut reference = Interpreter::new(&aig);
        let mut snapshot = vec![0u32; script.reg_io_state_size as usize];
        let mut toggles = 0;
        let mut before = Vec::new();
        for cycle in 0..300 {
            if merge_at == Some(cycle) {
                let groups = random_groups(&mut rng, model.plan().chunk_ranges.len());
                model.merge_chunks(&groups);
                assert_eq!(model.plan().chunk_ranges.len(), groups.len());
            }
            // Quiet spells test that idle logic is skipped safely.
            if cycle % 50 < 25 {
                for _ in 0..rng.gen_range(1..8) {
                    snapshot[rng.gen_range(0..2)] ^= 1 << rng.gen_range(0..32);
                }
            }
            model.step(&snapshot);
            let expected = reference.step(&aig, &script, &snapshot);
            model.write_outputs(&mut snapshot);
            for &(pos, value) in &expected {
                assert_eq!(
                    snapshot[pos as usize >> 5] >> (pos & 31) & 1 != 0,
                    value,
                    "seed {seed}, cycle {cycle}, output {pos}, merged at {merge_at:?}"
                );
            }
            toggles += (before != expected) as usize;
            before = expected;
        }
        assert!(toggles > 30, "seed {seed} hardly changed: {toggles}");
    }
}

#[test]
fn a_busy_design_merges_its_chunks() {
    let mut rng = ChaCha8Rng::seed_from_u64(6);
    let (aig, layout) = random_design(&mut rng, 3000);
    let script = FlattenedScriptV1::io_only(&aig, layout);
    let mut model = Model::new(&aig, &script);
    let chunks = model.plan().chunk_ranges.len();
    let mut reference = Interpreter::new(&aig);
    let mut snapshot = vec![0u32; script.reg_io_state_size as usize];
    for cycle in 0..2000 {
        snapshot[0] = rng.gen();
        snapshot[1] = rng.gen();
        model.step(&snapshot);
        let expected = reference.step(&aig, &script, &snapshot);
        model.write_outputs(&mut snapshot);
        for (pos, value) in expected {
            let ours = snapshot[pos as usize >> 5] >> (pos & 31) & 1 != 0;
            assert_eq!(ours, value, "cycle {cycle}, output {pos}");
        }
    }
    let merged = model.plan().chunk_ranges.len();
    assert!(merged < chunks, "{chunks} chunks stayed apart");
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
        let script = FlattenedScriptV1::io_only(&aig, vec![1]);
        let mut model = Model::new(&aig, &script);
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
