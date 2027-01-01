// SPDX-License-Identifier: Apache-2.0
//! Outputs that logic alone connects to an input.
//!
//! `sim` takes one step for each clock edge. A step works out the outputs from the flops
//! before its edge and the inputs at it, and they're written at the time of the edge
//! before. That's right for the flops, but an input may have changed in between. So these
//! outputs are worked out again after the run, from the flops in the stored states and the
//! recorded inputs, at each time that one of those inputs changes.

use crate::aig::{DriverType, TopoTraverser, AIG};
use crate::flatten::FlattenedScriptV1;
use indexmap::IndexMap;
use std::collections::BTreeMap;

/// The changes of the inputs that these outputs depend on, in order of time. There can be
/// one for every bit of a wide input in every cycle, so each takes only 4 bytes.
#[derive(Debug, Default)]
pub struct InputChanges {
    /// Each time, and where its changes end.
    times: Vec<(u64, usize)>,
    /// An index in [`DirectOutputs::sources`], with the value in the lowest bit.
    changes: Vec<u32>,
    /// The time of the edge that --max-clock-edges stopped at, or `u64::MAX`.
    pub end: u64,
}

impl InputChanges {
    pub fn push(&mut self, time: u64, source: u32, value: bool) {
        self.changes.push(source << 1 | value as u32);
        let end = self.changes.len();
        match self.times.last_mut() {
            Some(last) if last.0 == time => last.1 = end,
            _ => self.times.push((time, end)),
        }
    }

    /// The time of a step's clock edge. It labels the step after it.
    pub fn edge_time(&self, offsets_timestamps: &[(usize, u64)], step: usize) -> u64 {
        (offsets_timestamps.get(step + 1)).map_or(self.end, |&(_, time)| time)
    }

    /// Each time, with its changes.
    fn iter(&self) -> impl Iterator<Item = (u64, &[u32])> {
        let mut start = 0;
        self.times.iter().map(move |&(time, end)| {
            let changes = &self.changes[start..end];
            start = end;
            (time, changes)
        })
    }
}

/// The logic between the inputs and these outputs.
#[derive(Debug, Default)]
pub struct DirectOutputs {
    /// AIG pins in topological order: first the sources, then the gates.
    sources: Vec<usize>,
    gates: Vec<Gate>,
    /// Where each output's value is, counting the sources and then the gates.
    outputs: IndexMap<usize, usize>,
}

#[derive(Debug)]
struct Gate {
    /// An index, with the inversion in the lowest bit.
    a: u32,
    b: u32,
}

/// A value for each of 64 times, and whether it's X.
type Lanes = (u64, u64);

fn inverted((value, x): Lanes, iv: u32) -> Lanes {
    (if iv & 1 != 0 { !value } else { value }, x)
}

fn and((a, a_x): Lanes, (b, b_x): Lanes) -> Lanes {
    // X unless the other input is 0.
    (a & b, (a_x | b_x) & (a | a_x) & (b | b_x))
}

impl DirectOutputs {
    pub fn new(aig: &AIG) -> Self {
        let mut from_input = vec![false; aig.num_aigpins + 1];
        for pin in 1..=aig.num_aigpins {
            from_input[pin] = match aig.drivers[pin] {
                DriverType::InputPort(_) => true,
                DriverType::AndGate(a, b) => {
                    assert!(a >> 1 < pin && b >> 1 < pin, "the AIG isn't in order");
                    from_input[a >> 1] || from_input[b >> 1]
                }
                _ => false,
            };
        }

        let outputs = aig.primary_outputs.iter().map(|&iv| iv >> 1);
        let output_pins: Vec<usize> = outputs.filter(|&pin| from_input[pin]).collect();
        let cone = TopoTraverser::new(aig.num_aigpins).topo_traverse(aig, Some(&output_pins), None);
        let (gate_pins, mut sources): (Vec<usize>, Vec<usize>) = (cone.into_iter())
            .partition(|&pin| matches!(aig.drivers[pin], DriverType::AndGate(..)));
        // The traversal leaves out the constant.
        sources.push(0);

        let mut index = vec![u32::MAX; aig.num_aigpins + 1];
        for (i, &pin) in sources.iter().chain(&gate_pins).enumerate() {
            index[pin] = i as u32;
        }
        let operand = |iv: usize| index[iv >> 1] << 1 | (iv & 1) as u32;
        let gate = |&pin: &usize| match aig.drivers[pin] {
            DriverType::AndGate(a, b) => Gate {
                a: operand(a),
                b: operand(b),
            },
            _ => unreachable!(),
        };
        let gates = gate_pins.iter().map(gate).collect();
        let outputs = output_pins.iter();
        let outputs = outputs.map(|&pin| (pin, index[pin] as usize)).collect();
        Self {
            sources,
            gates,
            outputs,
        }
    }

    /// The flops and RAM outputs that the stored states have to include.
    pub fn stored_sources<'a>(&'a self, aig: &'a AIG) -> impl Iterator<Item = usize> + 'a {
        self.sources
            .iter()
            .copied()
            .filter(|&pin| matches!(aig.drivers[pin], DriverType::DFF(_) | DriverType::SRAM(_)))
    }

    /// The place of each input to record, and its index for [`InputChanges::push`].
    pub fn inputs<'a>(
        &'a self,
        aig: &'a AIG,
        script: &'a FlattenedScriptV1,
    ) -> impl Iterator<Item = (u32, u32)> + 'a {
        let inputs = (self.sources.iter().enumerate())
            .filter(|(_, &pin)| matches!(aig.drivers[pin], DriverType::InputPort(_)));
        inputs.filter_map(|(i, pin)| Some((*script.input_map.get(pin)?, i as u32)))
    }

    /// Leave every output as the run has it.
    pub fn no_values(&self) -> DirectValues<'_> {
        DirectValues {
            direct: self,
            times: Vec::new(),
            lanes: Vec::new(),
        }
    }

    /// Work these outputs out at every time that the run's own values may be wrong.
    ///
    /// `offsets_timestamps`, and the states with their X bits, are as for the output VCD.
    pub fn evaluate(
        &self,
        aig: &AIG,
        script: &FlattenedScriptV1,
        offsets_timestamps: &[(usize, u64)],
        (states, xmasks): (&[u32], Option<&[u32]>),
        changes: &InputChanges,
    ) -> DirectValues<'_> {
        let mut batch = Batch {
            lanes: vec![(0, 0); self.sources.len() + self.gates.len()],
            values: self.no_values(),
        };
        if changes.times.is_empty() {
            return batch.values;
        }
        let slot = script.reg_io_state_size as usize;
        // The flops and RAM outputs in each word of the state, and the word when last read.
        let mut words: BTreeMap<usize, Word> = BTreeMap::new();
        for (source, pin) in self.sources.iter().enumerate() {
            let driver = &aig.drivers[*pin];
            let Some(&pos) = script.input_map.get(pin) else {
                // These are always 0. A RAM can have outputs that nothing drives.
                assert!(
                    matches!(driver, DriverType::Tie0 | DriverType::SRAM(_)),
                    "{driver:?} has no place in the state"
                );
                continue;
            };
            let (word, bit) = ((pos >> 5) as usize, pos & 31);
            match driver {
                DriverType::DFF(_) | DriverType::SRAM(_) => {
                    words.entry(word).or_default().stored.push((bit, source));
                }
                // Only an input that the VCD doesn't drive is X.
                _ => batch.set(
                    source,
                    false,
                    xmasks.is_some_and(|xmasks| xmasks[word] >> bit & 1 != 0),
                ),
            }
        }

        let mut changes_left = changes.iter().peekable();
        for (i, &(offset, edge)) in offsets_timestamps.iter().enumerate() {
            if edge == u64::MAX {
                continue;
            }
            while let Some((_, now)) = changes_left.next_if(|&(time, _)| time <= edge) {
                batch.apply(now);
            }
            let next_edge = changes.edge_time(offsets_timestamps, i);
            if changes_left
                .peek()
                .is_none_or(|&(time, _)| time > next_edge)
            {
                // The step at the next edge saw the same inputs.
                continue;
            }
            // The state after this edge is the one that the step at the next edge starts from.
            let flops = offset - slot;
            for (&i, word) in &mut words {
                let now = (
                    states[flops + i],
                    xmasks.map_or(0, |xmasks| xmasks[flops + i]),
                );
                let last = word.last.replace(now);
                let changed = last.map_or(u32::MAX, |last| (last.0 ^ now.0) | (last.1 ^ now.1));
                for &(bit, source) in &word.stored {
                    if changed >> bit & 1 != 0 {
                        batch.set(source, now.0 >> bit & 1 != 0, now.1 >> bit & 1 != 0);
                    }
                }
            }
            batch.add(edge);
            while let Some((time, now)) = changes_left.next_if(|&(time, _)| time < next_edge) {
                batch.apply(now);
                batch.add(time);
            }
        }
        if batch.lane() > 0 {
            batch.finish();
        }
        batch.values
    }
}

#[derive(Default)]
struct Word {
    /// The bit and source of each.
    stored: Vec<(u32, usize)>,
    last: Option<(u32, u32)>,
}

/// Up to 64 times that are worked out together.
struct Batch<'a> {
    /// The sources, then the gates.
    lanes: Vec<Lanes>,
    values: DirectValues<'a>,
}

impl Batch<'_> {
    fn lane(&self) -> usize {
        self.values.times.len() % 64
    }

    /// Set a source from this time on.
    fn set(&mut self, source: usize, value: bool, x: bool) {
        let from_now = u64::MAX << self.lane();
        let set = |word: &mut u64, bit| {
            *word = if bit {
                *word | from_now
            } else {
                *word & !from_now
            };
        };
        set(&mut self.lanes[source].0, value);
        set(&mut self.lanes[source].1, x);
    }

    fn apply(&mut self, changes: &[u32]) {
        for &change in changes {
            let source = (change >> 1) as usize;
            let x = self.lanes[source].1 >> self.lane() & 1 != 0;
            self.set(source, change & 1 != 0, x);
        }
    }

    /// Work the outputs out with the sources as they are now.
    fn add(&mut self, time: u64) {
        self.values.times.push(time);
        if self.lane() == 0 {
            self.finish();
        }
    }

    fn finish(&mut self) {
        let Batch { lanes, values } = self;
        let direct = values.direct;
        let (sources, gates) = (direct.sources.len(), &direct.gates);
        for (i, gate) in gates.iter().enumerate() {
            lanes[sources + i] = and(
                inverted(lanes[gate.a as usize >> 1], gate.a),
                inverted(lanes[gate.b as usize >> 1], gate.b),
            );
        }
        let results = direct.outputs.values().map(|&i| lanes[i]);
        values.lanes.extend(results);
        // The next time starts from the last one.
        let last = |word: u64| if word >> 63 != 0 { u64::MAX } else { 0 };
        for (value, x) in &mut lanes[..sources] {
            (*value, *x) = (last(*value), last(*x));
        }
    }
}

/// What [`DirectOutputs::evaluate`] worked out.
#[derive(Debug)]
pub struct DirectValues<'a> {
    /// In order. An edge is only here if one of the inputs changes before the next one's step.
    pub times: Vec<u64>,
    direct: &'a DirectOutputs,
    /// For each 64 times, the value of every output.
    lanes: Vec<Lanes>,
}

impl DirectValues<'_> {
    /// Where an output's values are, or `None` if the run's own are right.
    pub fn index(&self, iv: usize) -> Option<usize> {
        let index = self.direct.outputs.get_index_of(&(iv >> 1));
        index.map(|i| i << 1 | iv & 1)
    }

    /// The value at `times[t]`, and whether it's X.
    pub fn at(&self, index: usize, t: usize) -> (bool, bool) {
        let (value, x) = self.lanes[(t / 64) * self.direct.outputs.len() + (index >> 1)];
        let (value, x) = inverted((value, x), (index & 1) as u32);
        (value >> (t % 64) & 1 != 0, x >> (t % 64) & 1 != 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::{rngs::StdRng, Rng, SeedableRng};

    /// 0, 1 or X.
    type Level = Option<bool>;

    /// What a pin is, worked out in the simplest way that can be right.
    fn level(aig: &AIG, sources: &[Level], iv: usize) -> Level {
        let pin = iv >> 1;
        let value = match aig.drivers[pin] {
            DriverType::AndGate(a, b) => match (level(aig, sources, a), level(aig, sources, b)) {
                (Some(false), _) | (_, Some(false)) => Some(false),
                (Some(true), Some(true)) => Some(true),
                _ => None,
            },
            _ => sources[pin],
        };
        value.map(|value| value ^ (iv & 1 != 0))
    }

    #[test]
    fn random_logic_matches_an_interpreter() {
        for (seed, xprop, stopped) in [(1, false, false), (2, true, false), (3, true, true)] {
            compare(&mut StdRng::seed_from_u64(seed), xprop, stopped);
        }
    }

    fn compare(rng: &mut StdRng, xprop: bool, stopped: bool) {
        let (inputs, flops) = (1..=6, 7..=46);
        // The last has no place in the state.
        let undriven = 47;
        let mut drivers = vec![DriverType::Tie0];
        drivers.extend(inputs.clone().map(DriverType::InputPort));
        drivers.extend(flops.clone().map(DriverType::DFF));
        drivers.push(DriverType::SRAM(0));
        for _ in 0..60 {
            let mut operand = || rng.gen_range(0..drivers.len() * 2);
            let gate = DriverType::AndGate(operand(), operand());
            drivers.push(gate);
        }
        let mut aig = AIG {
            num_aigpins: drivers.len() - 1,
            drivers,
            ..Default::default()
        };
        aig.primary_outputs.extend(2..aig.drivers.len() * 2);
        let direct = DirectOutputs::new(&aig);

        let slot = 2;
        let place = |pin: usize| pin as u32 - 1;
        let mut script = FlattenedScriptV1::io_only(&aig, Vec::new(), false);
        script.input_map = (1..undriven).map(|pin| (pin, place(pin))).collect();
        script.reg_io_state_size = slot as u32;

        // An edge every 10, and at most one change of each input at each time. The inputs
        // change at some edges, and don't change at all between others.
        let edges = 200;
        let end = edges as u64 * 10;
        let mut changes = InputChanges {
            end: if stopped { end } else { u64::MAX },
            ..Default::default()
        };
        let records: Vec<(u32, u32)> = direct.inputs(&aig, &script).collect();
        let mut waves: Vec<Vec<bool>> = vec![vec![false; aig.drivers.len()]];
        for time in 1..=end {
            let mut wave = waves.last().unwrap().clone();
            for pin in inputs.clone().filter(|_| time / 50 % 3 != 0) {
                if rng.gen_bool(0.05) {
                    wave[pin] = !wave[pin];
                    let record = records.iter().find(|&&(pos, _)| pos == place(pin));
                    if let Some(&(_, source)) = record {
                        changes.push(time, source, wave[pin]);
                    }
                }
            }
            waves.push(wave);
        }

        // Slot i is the state after edge i, where step i + 1 starts.
        let states: Vec<u32> = (0..(edges + 1) * slot).map(|_| rng.gen()).collect();
        let mut xmasks: Vec<u32> = states
            .iter()
            .map(|_| rng.gen::<u32>() & rng.gen::<u32>())
            .collect();
        for word in xmasks.iter_mut().step_by(slot) {
            // The VCD doesn't drive the last input.
            *word = *word & !0x3f | 0x20;
        }
        let offsets_timestamps: Vec<(usize, u64)> = (0..edges)
            .map(|i| ((i + 1) * slot, i as u64 * 10))
            .collect();
        let values = direct.evaluate(
            &aig,
            &script,
            &offsets_timestamps,
            (&states, xprop.then_some(&xmasks[..])),
            &changes,
        );

        assert!(values.times.len() > 128 && values.times.is_sorted());
        let mut seen = std::collections::HashSet::new();
        for (t, &time) in values.times.iter().enumerate() {
            let edge = (time as usize / 10).min(edges - 1);
            let bit = |words: &[u32], pin| {
                let pos = place(pin) as usize;
                words[edge * slot + pos / 32] >> (pos % 32) & 1 != 0
            };
            let mut sources = vec![Some(false); aig.drivers.len()];
            for pin in 1..undriven {
                let x = xprop && bit(&xmasks, pin);
                let value = match inputs.contains(&pin) {
                    true => waves[time as usize][pin],
                    false => bit(&states, pin),
                };
                sources[pin] = (!x).then_some(value);
            }
            for &iv in &aig.primary_outputs {
                let Some(index) = values.index(iv) else {
                    continue;
                };
                let (value, x) = values.at(index, t);
                let expected = level(&aig, &sources, iv);
                assert_eq!((!x).then_some(value), expected, "{iv} at {time}");
                seen.insert(expected);
            }
        }
        assert_eq!(seen.len(), if xprop { 3 } else { 2 });

        // Every time that a recorded input changes is there, except at an edge.
        let between = changes
            .iter()
            .map(|(time, _)| time)
            .filter(|time| time % 10 != 0);
        for time in between {
            assert!(
                values.times.binary_search(&time).is_ok(),
                "nothing at {time}"
            );
        }
    }
}
