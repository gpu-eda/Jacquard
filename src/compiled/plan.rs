// SPDX-License-Identifier: Apache-2.0
//! Cuts an AIG into chunks, and lays out the state they share.
//!
//! Gates are ordered depth first from the flops, then cut into chunks. A value
//! used only inside its chunk stays in a register. The rest get a slot in the
//! state: flops first, then other sources, then shared gates.

use crate::aig::{DriverType, RAMBlock, AIG, DFF};
use crate::aigpdk::AIGPDK_SRAM_ADDR_WIDTH;
use crate::flatten::FlattenedScriptV1;
use std::ops::Range;

/// Gates per chunk. Smaller chunks skip more idle logic but share more values.
const CHUNK_GATES: usize = 200;
/// An enable that at least this many flops share is a clock domain.
const DOMAIN_FLOPS: usize = 64;
/// Marks a pin that has no slot, or a state bit that has none.
pub const NONE: u32 = u32::MAX;

/// A slot and an inversion flag, encoded like an AIG operand: `slot << 1 | invert`.
pub type SlotIv = u32;

/// Shared gates that wake the same users when any of them changes.
pub struct StoreGroup {
    pub pins: Vec<usize>,
    pub wakes: Vec<u32>,
}

/// Computes a flop's next value.
pub struct NextValue {
    pub flop: u32,
    pub d_iv: usize,
    /// `(enable, own output pin)` for a flop outside any clock domain, which
    /// holds its value while the enable is low.
    pub hold: Option<(usize, usize)>,
}

#[derive(Default)]
pub struct Chunk {
    /// `(pin, operand, operand)` in topological order.
    pub gates: Vec<(usize, usize, usize)>,
    pub stores: Vec<StoreGroup>,
    pub next: Vec<NextValue>,
}

/// Consecutive flops computed by one chunk in one domain.
pub struct FlopRange {
    pub flops: Range<usize>,
    /// Index into [`Plan::domains`], or its length if the flops always commit.
    pub domain: usize,
}

pub struct Ram {
    pub read_addr: [SlotIv; AIGPDK_SRAM_ADDR_WIDTH],
    pub read_en: SlotIv,
    /// Slots, or [`NONE`] for an unconnected bit.
    pub read_data: [u32; 32],
    pub write_addr: [SlotIv; AIGPDK_SRAM_ADDR_WIDTH],
    pub write_en: [SlotIv; 32],
    pub write_data: [SlotIv; 32],
}

/// One 32-bit word of the state buffer.
pub struct StateWord {
    pub word: usize,
    pub bits: Vec<(SlotIv, u32)>,
}

/// What the code generator needs. The model doesn't, so it can be dropped once
/// no more code will be generated.
pub struct Program {
    pub chunks: Vec<Chunk>,
    /// Chunk that computes each gate, [`NONE`] for anything else.
    pub chunk_of: Vec<u32>,
    /// Slot of each pin, [`NONE`] if it's only used inside its chunk.
    pub slot_of: Vec<u32>,
    /// Whether each pin can be X. Empty in a run without X.
    pub x_capable: Vec<bool>,
}

/// The layout of the state, and what wakes what.
pub struct Plan {
    pub num_slots: usize,
    pub num_flops: usize,
    /// Slot of each flop, in the order of `AIG::dffs`.
    pub flop_slots: Vec<u32>,
    pub num_gates: usize,
    pub ranges: Vec<FlopRange>,
    /// The part of `ranges` that each chunk computes.
    pub chunk_ranges: Vec<Range<usize>>,
    /// Enable of each clock domain.
    pub domains: Vec<SlotIv>,
    /// Users of source slot `s` are `wake_items[wake_start[s]..wake_start[s + 1]]`.
    pub wake_start: Vec<u32>,
    pub wake_items: Vec<u32>,
    /// Slot fed by each bit of the state buffer's input words, or [`NONE`].
    pub input_slots: Vec<u32>,
    pub rams: Vec<Ram>,
    pub outputs: Vec<StateWord>,
    /// Flops and RAM outputs that have a place in the state buffer. Timing reports
    /// read them there.
    pub watched: Vec<StateWord>,
    /// Slots of the flops and RAM outputs that other models read, up to 64 to a word.
    pub published: Vec<Vec<u32>>,
    /// Wake flags cover the chunks, then the RAMs, the output words, the watched words
    /// and the published words.
    pub ram_wake_base: usize,
    pub output_wake_base: usize,
    pub watch_wake_base: usize,
    pub publish_wake_base: usize,
    pub num_wakes: usize,
}

/// Depth-first topological order of the gates that `roots` depend on.
fn order_gates(aig: &AIG, roots: &[usize]) -> Vec<usize> {
    let mut seen = vec![false; aig.drivers.len()];
    let mut order = Vec::new();
    let mut stack = Vec::new();
    for &root in roots {
        stack.push((root, false));
        while let Some((pin, inputs_done)) = stack.pop() {
            if inputs_done {
                order.push(pin);
                continue;
            }
            let DriverType::AndGate(a, b) = aig.drivers[pin] else {
                continue;
            };
            if std::mem::replace(&mut seen[pin], true) {
                continue;
            }
            stack.extend([(pin, true), (b >> 1, false), (a >> 1, false)]);
        }
    }
    order
}

/// The operands that the script gives a place as outputs, in the order of their places.
fn sorted_outputs(script: &FlattenedScriptV1) -> Vec<(usize, u32)> {
    let mut outputs: Vec<(usize, u32)> =
        script.output_map.iter().map(|(&iv, &p)| (iv, p)).collect();
    outputs.sort_unstable_by_key(|&(_, pos)| pos);
    outputs
}

/// A flop that is 0 from power-up on. It's never X, as on the GPU backends.
fn is_constant(flop: &DFF) -> bool {
    flop.d_iv == 0
}

pub(super) fn ram_inputs(ram: &RAMBlock) -> impl Iterator<Item = usize> + '_ {
    std::iter::once(ram.port_r_en_iv)
        .chain(ram.port_r_addr_iv)
        .chain(ram.port_w_addr_iv)
        .chain(ram.port_w_wr_en_iv)
        .chain(ram.port_w_wr_data_iv)
}

/// The distinct users of each pin, in ascending order.
struct Users {
    start: Vec<u32>,
    items: Vec<u32>,
}

impl Users {
    /// `pairs` are `(pin, user)`, with the users in ascending order.
    fn new(pairs: &[(u32, u32)], num_pins: usize) -> Self {
        assert!(pairs.is_sorted_by_key(|&(_, user)| user));
        // A pin's repeats of one user are consecutive among that pin's pairs.
        let mut last = vec![NONE; num_pins];
        let mut start = vec![0u32; num_pins + 1];
        for &(pin, user) in pairs {
            if std::mem::replace(&mut last[pin as usize], user) != user {
                start[pin as usize + 1] += 1;
            }
        }
        for pin in 0..num_pins {
            start[pin + 1] += start[pin];
        }
        let mut items = vec![0; start[num_pins] as usize];
        let mut fill = start.clone();
        last.fill(NONE);
        for &(pin, user) in pairs {
            if std::mem::replace(&mut last[pin as usize], user) != user {
                items[fill[pin as usize] as usize] = user;
                fill[pin as usize] += 1;
            }
        }
        Self { start, items }
    }

    fn of(&self, pin: usize) -> &[u32] {
        &self.items[self.start[pin] as usize..self.start[pin + 1] as usize]
    }
}

/// The run loop scans the chunks' wake flags eight at a time, so the RAMs' flags
/// start on a multiple of eight.
fn ram_wake_base(chunks: usize) -> usize {
    chunks.next_multiple_of(8)
}

impl Plan {
    /// Move the wake flags after the chunks' to fit a new number of chunks.
    pub fn set_wake_bases(&mut self, chunks: usize) {
        self.ram_wake_base = ram_wake_base(chunks);
        self.output_wake_base = self.ram_wake_base + self.rams.len();
        self.watch_wake_base = self.output_wake_base + self.outputs.len();
        self.publish_wake_base = self.watch_wake_base + self.watched.len();
        self.num_wakes = self.publish_wake_base + self.published.len();
    }

    /// Plan the logic behind the script's outputs, the flops and the RAMs.
    /// `script` gives only places in the state buffer: of each input and output, and of any
    /// flops and RAM outputs to watch.
    /// `x_capable` says which pins can be X, and is empty in a run without X.
    pub fn new(aig: &AIG, script: &FlattenedScriptV1, x_capable: Vec<bool>) -> (Self, Program) {
        let mut roots = Vec::new();
        for flop in aig.dffs.values() {
            roots.extend([flop.d_iv >> 1, flop.en_iv >> 1]);
        }
        for ram in aig.srams.values() {
            roots.extend(ram_inputs(ram).map(|iv| iv >> 1));
        }
        roots.extend(sorted_outputs(script).iter().map(|&(iv, _)| iv >> 1));
        let order = order_gates(aig, &roots);
        let chunks: Vec<&[usize]> = order.chunks(CHUNK_GATES).collect();
        Self::from_chunks(aig, script, x_capable, &chunks, &[])
    }

    /// As [`new`](Self::new), with the gates already cut into chunks. The chunks hold
    /// every gate that is needed, in topological order.
    /// `published` are the pins of [`Plan::published`], which must be flops or RAM outputs.
    pub fn from_chunks(
        aig: &AIG,
        script: &FlattenedScriptV1,
        mut x_capable: Vec<bool>,
        chunk_pins: &[impl AsRef<[usize]>],
        published: &[Vec<usize>],
    ) -> (Self, Program) {
        let num_pins = aig.drivers.len();
        let xprop = !x_capable.is_empty();
        if xprop {
            assert_eq!(x_capable.len(), num_pins);
            for flop in aig.dffs.values().filter(|f| is_constant(f)) {
                x_capable[flop.q] = false;
            }
        }
        let outputs = sorted_outputs(script);
        let num_gates = chunk_pins.iter().map(|pins| pins.as_ref().len()).sum();

        let mut chunk_of = vec![NONE; num_pins];
        // Flops need a chunk to compute them, even in a design without gates.
        let mut chunks: Vec<Chunk> = Vec::new();
        chunks.resize_with(chunk_pins.len().max(1), Chunk::default);
        for (c, pins) in chunk_pins.iter().enumerate() {
            for &pin in pins.as_ref() {
                let DriverType::AndGate(a, b) = aig.drivers[pin] else {
                    unreachable!("only gates are ordered")
                };
                chunk_of[pin] = c as u32;
                chunks[c].gates.push((pin, a, b));
            }
        }

        // Clock domains: the enables that many flops share.
        let mut enables: Vec<usize> = aig.dffs.values().map(|f| f.en_iv).collect();
        enables.sort_unstable();
        let domain_ivs: Vec<usize> = enables
            .chunk_by(|a, b| a == b)
            .filter(|same| same.len() >= DOMAIN_FLOPS && same[0] > 1)
            .map(|same| same[0])
            .collect();
        let always = domain_ivs.len();

        // A flop's next value is computed where its data is, or its enable if that
        // comes later. Flops are numbered by chunk, so a chunk's flops are together.
        let gate_chunk = |iv: usize| match chunk_of[iv >> 1] {
            NONE => 0,
            c => c as usize,
        };
        let mut flops: Vec<(usize, usize, usize)> = aig
            .dffs
            .values()
            .enumerate()
            .map(|(i, f)| match domain_ivs.binary_search(&f.en_iv) {
                // An X enable makes its whole domain X, but not a constant flop.
                _ if xprop && is_constant(f) => (gate_chunk(f.en_iv), always, i),
                Ok(domain) => (gate_chunk(f.d_iv), domain, i),
                Err(_) => (gate_chunk(f.d_iv).max(gate_chunk(f.en_iv)), always, i),
            })
            .collect();
        flops.sort_unstable();

        let mut ranges: Vec<FlopRange> = Vec::new();
        let mut chunk_ranges = Vec::with_capacity(chunks.len());
        let mut at = 0;
        for c in 0..chunks.len() {
            let first = ranges.len();
            while at < flops.len() && flops[at].0 == c {
                let domain = flops[at].1;
                let len = flops[at..]
                    .iter()
                    .take_while(|f| (f.0, f.1) == (c, domain))
                    .count();
                ranges.push(FlopRange {
                    flops: at..at + len,
                    domain,
                });
                at += len;
            }
            chunk_ranges.push(first..ranges.len());
        }
        assert_eq!(at, flops.len(), "every flop belongs to a chunk");

        // Who has to run again when a pin changes.
        let ram_wake_base = ram_wake_base(chunks.len());
        let output_wake_base = ram_wake_base + aig.srams.len();
        let mut pairs: Vec<(u32, u32)> = Vec::with_capacity(num_gates * 2);
        // Pins read by something other than a chunk, which therefore need a slot.
        let mut shared = vec![false; num_pins];
        for (c, chunk) in chunks.iter_mut().enumerate() {
            for &(_, a, b) in &chunk.gates {
                pairs.extend([((a >> 1) as u32, c as u32), ((b >> 1) as u32, c as u32)]);
            }
            let Some(first) = ranges[chunk_ranges[c].clone()].first() else {
                continue;
            };
            let last = &ranges[chunk_ranges[c].end - 1];
            for (at, &(_, domain, i)) in flops[first.flops.start..last.flops.end].iter().enumerate()
            {
                let f = &aig.dffs[i];
                let hold = (domain == always).then_some((f.en_iv, f.q));
                pairs.push(((f.d_iv >> 1) as u32, c as u32));
                if let Some((en_iv, _)) = hold {
                    // A change of `q` alone can't change the result: it's either `d`
                    // or `q` itself, which the last commit made equal.
                    pairs.push(((en_iv >> 1) as u32, c as u32));
                }
                chunk.next.push(NextValue {
                    flop: (first.flops.start + at) as u32,
                    d_iv: f.d_iv,
                    hold,
                });
            }
        }
        for (r, ram) in aig.srams.values().enumerate() {
            for iv in ram_inputs(ram) {
                pairs.push(((iv >> 1) as u32, (ram_wake_base + r) as u32));
                shared[iv >> 1] = true;
            }
        }
        let output_words: Vec<&[(usize, u32)]> =
            outputs.chunk_by(|a, b| a.1 >> 5 == b.1 >> 5).collect();
        for (w, bits) in output_words.iter().enumerate() {
            for &(iv, _) in *bits {
                pairs.push(((iv >> 1) as u32, (output_wake_base + w) as u32));
                shared[iv >> 1] = true;
            }
        }
        for &iv in &domain_ivs {
            shared[iv >> 1] = true;
        }
        let places = script.input_map.iter();
        let mut watched: Vec<(usize, u32)> = places
            .filter(|(&pin, _)| {
                matches!(aig.drivers[pin], DriverType::DFF(_) | DriverType::SRAM(_))
            })
            .map(|(&pin, &pos)| (pin << 1, pos))
            .collect();
        watched.sort_unstable_by_key(|&(_, pos)| pos);
        let watched_words: Vec<&[(usize, u32)]> =
            watched.chunk_by(|a, b| a.1 >> 5 == b.1 >> 5).collect();
        let watch_wake_base = output_wake_base + output_words.len();
        for (w, bits) in watched_words.iter().enumerate() {
            let user = (watch_wake_base + w) as u32;
            pairs.extend(bits.iter().map(|&(iv, _)| ((iv >> 1) as u32, user)));
        }
        let publish_wake_base = watch_wake_base + watched_words.len();
        for (w, pins) in published.iter().enumerate() {
            assert!(pins.len() <= 64);
            for &pin in pins {
                assert!(matches!(
                    aig.drivers[pin],
                    DriverType::DFF(_) | DriverType::SRAM(_)
                ));
                pairs.push((pin as u32, (publish_wake_base + w) as u32));
            }
        }
        let users = Users::new(&pairs, num_pins);

        // Slots: flops in commit order, then the other sources, then shared gates.
        let mut slot_of = vec![NONE; num_pins];
        for (slot, &(_, _, i)) in flops.iter().enumerate() {
            let q = aig.dffs[i].q;
            assert!(matches!(aig.drivers[q], DriverType::DFF(_)));
            assert_eq!(slot_of[q], NONE, "two flops drive aigpin {q}");
            slot_of[q] = slot as u32;
        }
        let mut num_slots = flops.len();
        let mut source_pins: Vec<usize> = flops.iter().map(|&(_, _, i)| aig.dffs[i].q).collect();
        let mut input_slots = vec![NONE; script.input_layout.len()];
        for (pin, driver) in aig.drivers.iter().enumerate() {
            match driver {
                DriverType::AndGate(..) => continue,
                // A flop with both Q and Q_N connected leaves behind a pin that no
                // flop drives. It gets no slot, so using it is an error.
                DriverType::DFF(_) => continue,
                DriverType::InputPort(_) | DriverType::InputClockFlag(..) => {
                    if let Some(&pos) = script.input_map.get(&pin) {
                        input_slots[pos as usize] = num_slots as u32;
                    }
                }
                DriverType::SRAM(_) | DriverType::Tie0 => {}
            }
            slot_of[pin] = num_slots as u32;
            source_pins.push(pin);
            num_slots += 1;
        }
        let mut wake_start = vec![0u32];
        let mut wake_items = Vec::new();
        for &pin in &source_pins {
            wake_items.extend_from_slice(users.of(pin));
            wake_start.push(wake_items.len() as u32);
        }

        for (c, chunk) in chunks.iter_mut().enumerate() {
            let mut stores: Vec<(&[u32], usize)> = Vec::new();
            for &(pin, ..) in &chunk.gates {
                // Its own chunk comes first if it's there, as the others are later.
                let all = users.of(pin);
                let wakes = all.strip_prefix(&[c as u32]).unwrap_or(all);
                if !wakes.is_empty() || shared[pin] {
                    assert!(
                        wakes.first().is_none_or(|&u| u > c as u32),
                        "a gate can only wake a later chunk"
                    );
                    slot_of[pin] = num_slots as u32;
                    num_slots += 1;
                    stores.push((wakes, pin));
                }
            }
            stores.sort();
            chunk.stores = stores
                .chunk_by(|a, b| a.0 == b.0)
                .map(|group| StoreGroup {
                    pins: group.iter().map(|&(_, pin)| pin).collect(),
                    wakes: group[0].0.to_vec(),
                })
                .collect();
        }

        let slot_iv = |iv: usize| -> SlotIv {
            let slot = slot_of[iv >> 1];
            assert_ne!(slot, NONE, "aigpin {} has no slot", iv >> 1);
            slot << 1 | (iv & 1) as u32
        };
        let rams = aig
            .srams
            .values()
            .map(|ram| Ram {
                read_addr: ram.port_r_addr_iv.map(slot_iv),
                read_en: slot_iv(ram.port_r_en_iv),
                read_data: ram.port_r_rd_data.map(|pin| match pin {
                    0 | usize::MAX => NONE,
                    pin => slot_of[pin],
                }),
                write_addr: ram.port_w_addr_iv.map(slot_iv),
                write_en: ram.port_w_wr_en_iv.map(slot_iv),
                write_data: ram.port_w_wr_data_iv.map(slot_iv),
            })
            .collect();
        let place = |words: &[&[(usize, u32)]]| -> Vec<StateWord> {
            let word = |bits: &&[(usize, u32)]| StateWord {
                word: (bits[0].1 >> 5) as usize,
                bits: bits.iter().map(|&(iv, p)| (slot_iv(iv), p & 31)).collect(),
            };
            words.iter().map(word).collect()
        };
        let (outputs, watched) = (place(&output_words), place(&watched_words));

        let published: Vec<Vec<u32>> = published
            .iter()
            .map(|pins| pins.iter().map(|&pin| slot_iv(pin << 1) >> 1).collect())
            .collect();

        let plan = Plan {
            num_slots,
            num_flops: flops.len(),
            flop_slots: aig.dffs.values().map(|f| slot_of[f.q]).collect(),
            num_gates,
            domains: domain_ivs.iter().map(|&iv| slot_iv(iv)).collect(),
            num_wakes: publish_wake_base + published.len(),
            ranges,
            chunk_ranges,
            wake_start,
            wake_items,
            input_slots,
            rams,
            outputs,
            watched,
            published,
            ram_wake_base,
            output_wake_base,
            watch_wake_base,
            publish_wake_base,
        };
        let program = Program {
            chunks,
            chunk_of,
            slot_of,
            x_capable,
        };
        (plan, program)
    }
}
