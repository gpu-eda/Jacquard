// SPDX-License-Identifier: Apache-2.0
//! Divides a running design into parts that each have a model of their own
//! (Decision 0034).
//!
//! A part owns some of the flops, RAMs and outputs, and has a copy of all the logic that
//! they need. In each step it reads what the others changed in the step before, evaluates,
//! and then publishes its own changes. The caller has to keep the parts in step: every part
//! calls [`Part::pull`] before any calls [`Part::publish`], and the other way round.

use super::merge::Profile;
use super::model::{DesignState, Model};
use super::plan::{Plan, NONE};
use crate::aig::{state_pins, DriverType, EndpointGroup, AIG};
use crate::flatten::FlattenedScriptV1;
use crate::repcut::RCHyperGraph;
use crate::staging::StagedAIG;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Keeps a value in cache lines of its own. Apple's are 128 bytes, and x86 fetches its
/// 64-byte lines in pairs.
#[repr(align(128))]
#[derive(Default)]
pub(super) struct OwnLine<T>(pub T);

/// The bytes that [`OwnLine`] keeps apart.
pub(super) const LINE: usize = std::mem::align_of::<OwnLine<()>>();
/// How many published words fit in them.
const LINE_WORDS: usize = LINE / std::mem::size_of::<AtomicU64>();

/// What a part publishes. Only the part itself writes here.
#[derive(Default)]
pub(super) struct Published {
    /// The last step that changed anything. Steps count from 1.
    changed: OwnLine<AtomicU64>,
    /// The words of [`Plan::published`], then the X bits of the first ones.
    words: Vec<OwnLine<[AtomicU64; LINE_WORDS]>>,
    /// How many words there are of values, and of X bits.
    values: usize,
    x_words: usize,
}

impl Published {
    fn new(initial: &[(u64, u64)], x_words: usize) -> Self {
        let values = initial.len();
        let mut words = Vec::new();
        words.resize_with((values + x_words).div_ceil(LINE_WORDS), OwnLine::default);
        let published = Self {
            changed: Default::default(),
            words,
            values,
            x_words,
        };
        for (w, &word) in initial.iter().enumerate() {
            published.set(w, word);
        }
        published
    }

    fn word(&self, w: usize) -> &AtomicU64 {
        &self.words[w / LINE_WORDS].0[w % LINE_WORDS]
    }

    fn set(&self, w: usize, (values, x): (u64, u64)) {
        self.word(w).store(values, Relaxed);
        if w < self.x_words {
            self.word(self.values + w).store(x, Relaxed);
        } else {
            assert_eq!(x, 0, "an X that isn't published");
        }
    }

    fn get(&self, w: usize) -> (u64, u64) {
        let x = match w < self.x_words {
            true => self.word(self.values + w).load(Relaxed),
            false => 0,
        };
        (self.word(w).load(Relaxed), x)
    }
}

/// A published word that a part reads.
struct Import {
    word: usize,
    /// The part's own slot for each bit, or [`NONE`].
    slots: Vec<u32>,
    seen: (u64, u64),
}

/// The part of a design that one model evaluates. Parts can be neighbours in memory, and
/// each changes in a thread of its own.
pub(super) struct Part {
    pub model: Model,
    /// Which of the design's RAMs each of the model's is.
    rams: Vec<usize>,
    /// What it reads of each other part.
    imports: Vec<(usize, Vec<Import>)>,
    /// Aligns the part.
    _own_line: OwnLine<()>,
}

impl Part {
    /// Read what the others changed in the step before `step`.
    pub fn pull(&mut self, all: &[Published], step: u64) {
        for (owner, imports) in &mut self.imports {
            let published = &all[*owner];
            if published.changed.0.load(Relaxed) + 1 != step {
                continue;
            }
            for import in imports {
                let new = published.get(import.word);
                let old = std::mem::replace(&mut import.seen, new);
                let mut changed = (old.0 ^ new.0) | (old.1 ^ new.1);
                while changed != 0 {
                    let bit = changed.trailing_zeros();
                    changed &= changed - 1;
                    let slot = import.slots[bit as usize];
                    if slot != NONE {
                        let (value, x) = (new.0 >> bit & 1 != 0, new.1 >> bit & 1 != 0);
                        self.model.set_imported(slot, value, x);
                    }
                }
            }
        }
    }

    /// Publish what this part changed in `step`.
    pub fn publish(&self, own: &Published, step: u64) {
        let changes = self.model.published_changes();
        for &w in changes {
            own.set(w as usize, self.model.published()[w as usize]);
        }
        if !changes.is_empty() {
            own.changed.0.store(step, Relaxed);
        }
    }

    /// Whether this part reads anything of `other`.
    pub fn reads(&self, other: usize) -> bool {
        self.imports.iter().any(|&(owner, _)| owner == other)
    }
}

/// A design in parts, and what they publish.
pub(super) struct Division {
    pub parts: Vec<Part>,
    pub published: Vec<Published>,
}

/// Give each of the design's endpoints to one of up to `parts` parts, with about the same
/// work in each. Endpoints are numbered as in [`AIG::get_endpoint_group`].
pub(super) fn assign(aig: &AIG, profile: &Profile, parts: usize) -> Vec<usize> {
    /// How much more work than its share a part can have.
    const IMBALANCE: f64 = 0.03;
    let staged = StagedAIG::from_full_aig(aig);
    let parts = parts.min(staged.num_endpoint_groups());
    if parts < 2 {
        return vec![0; staged.num_endpoint_groups()];
    }
    let owners = RCHyperGraph::from_activity(aig, &staged, &profile.gate_runs())
        .partition_with(parts, IMBALANCE, false);
    // A part can be left without anything, so close the gaps.
    let mut number: BTreeMap<usize, usize> = owners.iter().map(|&o| (o, 0)).collect();
    for (new, number) in number.values_mut().enumerate() {
        *number = new;
    }
    owners.into_iter().map(|owner| number[&owner]).collect()
}

/// What one part has of the design.
#[derive(Default)]
struct Share {
    dffs: Vec<usize>,
    rams: Vec<usize>,
    /// Operands that it computes for the outputs.
    outputs: Vec<usize>,
    /// The pins that its flops, RAMs and outputs depend on, up to other flops and RAMs.
    used: Vec<bool>,
}

/// Sort the endpoints by the part that owns them.
fn shares(aig: &AIG, script: &FlattenedScriptV1, owners: &[usize]) -> Vec<Share> {
    assert_eq!(owners.len(), aig.num_endpoint_groups());
    let count = owners.iter().max().map_or(1, |&last| last + 1);
    let mut shares: Vec<Share> = Vec::new();
    shares.resize_with(count, || Share {
        used: vec![false; aig.drivers.len()],
        ..Default::default()
    });
    // Several endpoints can read one output. The first one's owner computes it.
    let mut output_owned = vec![false; aig.drivers.len() * 2];
    let (first_dff, first_ram) = (
        aig.primary_outputs.len(),
        aig.primary_outputs.len() + aig.dffs.len(),
    );
    for (endpoint, &owner) in owners.iter().enumerate() {
        let share = &mut shares[owner];
        let mut output = |iv: usize| {
            if script.output_map.contains_key(&iv)
                && !std::mem::replace(&mut output_owned[iv], true)
            {
                share.outputs.push(iv);
                share.used[iv >> 1] = true;
            }
        };
        let group = aig.get_endpoint_group(endpoint);
        match group {
            EndpointGroup::PrimaryOutput(iv) => output(iv),
            EndpointGroup::DFF(_) => {
                share.dffs.push(endpoint - first_dff);
                group.for_each_input(|pin| share.used[pin] = true);
            }
            EndpointGroup::RAMBlock(_) => {
                share.rams.push(endpoint - first_ram);
                group.for_each_input(|pin| share.used[pin] = true);
            }
            EndpointGroup::SimControl(control) => control.outputs().for_each(output),
            EndpointGroup::Display(display) => {
                output(display.enable_iv);
                display.args_iv.iter().copied().for_each(output);
            }
            EndpointGroup::StagedIOPin(_) => unreachable!("the design isn't staged"),
        }
    }
    for Share { used, .. } in &mut shares {
        // Pins are in topological order, so one pass is enough. It takes less time than a
        // `TopoTraverser`.
        for pin in (0..used.len()).rev() {
            if let (true, &DriverType::AndGate(a, b)) = (used[pin], &aig.drivers[pin]) {
                assert!(a >> 1 < pin && b >> 1 < pin);
                used[a >> 1] = true;
                used[b >> 1] = true;
            }
        }
    }
    let outputs: usize = shares.iter().map(|s| s.outputs.len()).sum();
    assert_eq!(outputs, script.output_map.len(), "outputs without an owner");
    shares
}

/// Marks a pin that no flop or RAM changes.
const NOBODY: usize = usize::MAX;

/// The part that computes each flop and RAM output.
fn homes(aig: &AIG, shares: &[Share]) -> Vec<usize> {
    let mut home = vec![NOBODY; aig.drivers.len()];
    for (p, share) in shares.iter().enumerate() {
        let dffs = share.dffs.iter().map(|&i| &aig.dffs[i]);
        let rams = share.rams.iter().map(|&i| &aig.srams[i]);
        for pin in state_pins(dffs, rams) {
            assert_eq!(home[pin], NOBODY, "two parts compute aigpin {pin}");
            home[pin] = p;
        }
    }
    home
}

/// The pins that each part publishes, up to 64 to a word, and how many of its words have
/// X bits. Pins with the same readers are together, so that a reader needs few words.
fn exports(shares: &[Share], home: &[usize], x_capable: &[bool]) -> Vec<(Vec<Vec<usize>>, usize)> {
    let mut exports = vec![Vec::new(); shares.len()];
    for (pin, &owner) in home.iter().enumerate().filter(|&(_, &h)| h != NOBODY) {
        let reads = |&p: &usize| p != owner && shares[p].used[pin];
        let readers: Vec<usize> = (0..shares.len()).filter(reads).collect();
        if !readers.is_empty() {
            let is_known = !x_capable.get(pin).copied().unwrap_or(false);
            exports[owner].push((is_known, readers, pin));
        }
    }
    let words = |mut pins: Vec<(bool, Vec<usize>, usize)>| {
        // The words with X come first, and hold no pins without.
        pins.sort_unstable();
        let mut words = Vec::new();
        let mut x_words = 0;
        for same in pins.chunk_by(|a, b| a.0 == b.0) {
            words.extend(same.chunks(64).map(|w| w.iter().map(|p| p.2).collect()));
            if !same[0].0 {
                x_words = words.len();
            }
        }
        (words, x_words)
    };
    exports.into_iter().map(words).collect()
}

/// The design of one part. Pins keep their numbers.
fn part_aig(aig: &AIG, share: &Share, home: &[usize], part: usize) -> AIG {
    let mut own = AIG {
        num_aigpins: aig.num_aigpins,
        drivers: aig.drivers.clone(),
        ..Default::default()
    };
    for (pin, &owner) in home.iter().enumerate() {
        if owner != NOBODY && owner != part {
            // To this part, another's state is an input. One that it doesn't read is a
            // flop's pin without the flop, which gets no slot, so using it is an error.
            own.drivers[pin] = match share.used[pin] {
                true => DriverType::InputPort(usize::MAX),
                false => DriverType::DFF(usize::MAX),
            };
        }
    }
    let copy = |&i: &usize| aig.dffs.get_index(i).map(|(&k, v)| (k, v.clone()));
    own.dffs = share.dffs.iter().filter_map(copy).collect();
    let copy = |&i: &usize| aig.srams.get_index(i).map(|(&k, v)| (k, v.clone()));
    own.srams = share.rams.iter().filter_map(copy).collect();
    own
}

/// The whole design's places in the state buffer, for what a part has.
fn part_script(
    script: &FlattenedScriptV1,
    own: &AIG,
    share: &Share,
    home: &[usize],
    part: usize,
) -> FlattenedScriptV1 {
    let xprop = script.xprop_enabled;
    let mut places = FlattenedScriptV1::io_only(own, script.input_layout.clone(), xprop);
    places.reg_io_state_size = script.reg_io_state_size;
    places.xprop_state_offset = script.xprop_state_offset;
    let is_own = |pin: usize| home.get(pin).is_none_or(|&h| h == NOBODY || h == part);
    places.input_map = (script.input_map.iter())
        .filter(|(&pin, _)| is_own(pin))
        .map(|(&pin, &pos)| (pin, pos))
        .collect();
    let outputs = share.outputs.iter();
    places.output_map = outputs.map(|iv| (*iv, script.output_map[iv])).collect();
    places
}

impl Division {
    /// Divide the design that `model` runs, between two steps. `owners` has the part of
    /// each endpoint, as from [`assign`]. Busy chunks are merged at the same time, so
    /// `model` must not have merged any.
    pub fn new(aig: &AIG, script: &FlattenedScriptV1, model: &Model, owners: &[usize]) -> Self {
        let profile = model.profile().expect("the model hasn't merged chunks yet");
        let mut state = DesignState::new(aig, script.xprop_enabled);
        model.save(&mut state, &every_ram(aig));

        let shares = shares(aig, script, owners);
        let home = homes(aig, &shares);
        // What can be X depends on the whole design. A part can't work it out.
        let x_capable = &profile.program.x_capable;
        let exports = exports(&shares, &home, x_capable);

        let new_part = |p: usize| {
            let share = &shares[p];
            let own = part_aig(aig, share, &home, p);
            let places = part_script(script, &own, share, &home, p);
            let chunks = profile.part(&share.used).merged();
            let (words, x_words) = &exports[p];
            let (plan, program) =
                Plan::from_chunks(&own, &places, x_capable.clone(), &chunks, words);
            let slot = |pin: usize| match home[pin] != p && share.used[pin] {
                true => program.slot_of[pin],
                false => NONE,
            };
            let imported: Vec<(u32, u32)> = (0..home.len())
                .filter(|&pin| home[pin] != NOBODY && slot(pin) != NONE)
                .map(|pin| (pin as u32, slot(pin)))
                .collect();
            let imports_of = |owner: usize| -> Vec<Import> {
                let words = exports[owner].0.iter().enumerate();
                words
                    .map(|(word, pins)| Import {
                        word,
                        slots: pins.iter().map(|&pin| slot(pin)).collect(),
                        seen: (0, 0),
                    })
                    .filter(|import| import.slots.iter().any(|&slot| slot != NONE))
                    .collect()
            };
            let imports: Vec<(usize, Vec<Import>)> = (0..shares.len())
                .filter(|&owner| owner != p)
                .map(|owner| (owner, imports_of(owner)))
                .filter(|(_, imports)| !imports.is_empty())
                .collect();
            let published_slots = imports.iter().flat_map(|(_, imports)| imports);
            let covered = published_slots.flat_map(|i| i.slots.iter().filter(|&&s| s != NONE));
            assert_eq!(covered.count(), imported.len(), "an import isn't published");

            let mut model = Model::from_plan(&own, &places, plan, &program);
            model.load(&state, &share.rams, &imported);
            let published = Published::new(model.published(), *x_words);
            let part = Part {
                model,
                rams: share.rams.clone(),
                imports,
                _own_line: OwnLine(()),
            };
            (part, published)
        };
        // Compiling takes most of the time, and uses every core for one part already.
        let (mut parts, published): (Vec<Part>, Vec<Published>) =
            (0..shares.len()).map(new_part).unzip();
        for part in &mut parts {
            for (owner, imports) in &mut part.imports {
                for import in imports {
                    import.seen = published[*owner].get(import.word);
                }
            }
        }
        Division { parts, published }
    }

    /// Give the design back to a model of all of it.
    pub fn join(&self, aig: &AIG, script: &FlattenedScriptV1, model: &mut Model) {
        let mut state = DesignState::new(aig, script.xprop_enabled);
        for part in &self.parts {
            part.model.save(&mut state, &part.rams);
        }
        model.load(&state, &every_ram(aig), &[]);
    }
}

fn every_ram(aig: &AIG) -> Vec<usize> {
    (0..aig.srams.len()).collect()
}
