// SPDX-License-Identifier: Apache-2.0
//! SPIKE: run one design on several threads, one `Model` each. Not for `main`.
//!
//! Each thread owns some flops, RAMs and outputs, and has its own copy of all the
//! logic they need. Once per step it reads the state that other threads changed.

use super::Model;
use crate::aig::{DriverType, AIG};
use crate::flatten::FlattenedScriptV1;
use crate::repcut::RCHyperGraph;
use crate::staging::StagedAIG;
use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::*};
use std::time::Instant;

#[repr(align(128))]
struct Padded<T>(T);

/// What one thread tells the others.
struct Mailbox {
    /// Steps whose results are published, and steps whose inputs have been read.
    done: Padded<AtomicU32>,
    pulled: Padded<AtomicU32>,
    /// The last step that changed `words`.
    changed: Padded<AtomicU32>,
    words: Vec<Padded<[AtomicU64; 16]>>,
}

struct Part {
    model: Model,
    /// For each exported bit of every other part: our slot, or NONE.
    imports: Vec<Vec<u32>>,
    seen: Vec<Vec<u64>>,
    /// (position in this part's snapshot, position in the whole design's).
    outputs: Vec<(u32, u32)>,
    gates: usize,
}

fn env(name: &str, default: f64) -> f64 {
    std::env::var(name).map_or(default, |v| v.parse().unwrap())
}

fn wait(flag: &AtomicU32, step: u32) {
    let mut spins = 0u32;
    while flag.load(Acquire) < step {
        std::hint::spin_loop();
        spins += 1;
        if spins > 20_000 {
            std::thread::yield_now();
            spins = 0;
        }
    }
}

/// How often each gate runs, from a short run on one thread.
fn activity(aig: &AIG, script: &FlattenedScriptV1, states: &[u32], steps: usize) -> Vec<f32> {
    let slot = script.reg_io_state_size as usize;
    let mut model = Model::new(aig, script);
    model.never_merge();
    for i in 0..steps {
        model.step(&states[i * slot..][..slot]);
    }
    model.gate_runs(aig.drivers.len())
}

pub fn run(aig: &AIG, script: &FlattenedScriptV1, mut states: Vec<u32>, steps: usize) -> Vec<u32> {
    let threads = env("JQ_THREADS", 2.) as usize;
    let slot = script.reg_io_state_size as usize;
    let start = Instant::now();
    let weights = (env("JQ_ACT", 0.) > 0.).then(|| {
        activity(
            aig,
            script,
            &states,
            ((steps as f64 * env("JQ_ACT", 0.)) as usize).max(100),
        )
    });
    let staged = StagedAIG::from_full_aig(aig);
    let owner: Vec<usize> = RCHyperGraph::weighted(aig, &staged, weights.as_deref())
        .partition_eps(threads, env("JQ_EPS", 0.03));
    let (outs, flops) = (aig.primary_outputs.len(), aig.dffs.len());

    // Build each part's design: its endpoints, and everything they need.
    let mut parts_aig = Vec::new();
    for t in 0..threads {
        let mut sub = AIG {
            num_aigpins: aig.num_aigpins,
            drivers: aig.drivers.clone(),
            ..Default::default()
        };
        for (i, &iv) in aig.primary_outputs.iter().enumerate() {
            if owner[i] == t {
                sub.primary_outputs.insert(iv);
            }
        }
        for (i, (&k, f)) in aig.dffs.iter().enumerate() {
            if owner[outs + i] == t {
                sub.dffs.insert(k, f.clone());
            }
        }
        for (i, (&k, r)) in aig.srams.iter().enumerate() {
            if owner[outs + flops + i] == t {
                sub.srams.insert(k, r.clone());
            }
        }
        parts_aig.push(sub);
    }
    // Who owns each state pin, and which pins each part reads.
    let mut home = vec![usize::MAX; aig.drivers.len()];
    for (t, sub) in parts_aig.iter().enumerate() {
        for f in sub.dffs.values() {
            home[f.q] = t;
        }
        for r in sub.srams.values() {
            for &p in r
                .port_r_rd_data
                .iter()
                .filter(|&&p| p != 0 && p != usize::MAX)
            {
                home[p] = t;
            }
        }
    }
    let mut reads = Vec::new();
    let mut gates = Vec::new();
    for sub in &parts_aig {
        let mut used = vec![false; aig.drivers.len()];
        for f in sub.dffs.values() {
            used[f.d_iv >> 1] = true;
            used[f.en_iv >> 1] = true;
        }
        for r in sub.srams.values() {
            super::plan::ram_inputs(r).for_each(|iv| used[iv >> 1] = true);
        }
        sub.primary_outputs
            .iter()
            .for_each(|&iv| used[iv >> 1] = true);
        let (mut n, mut w) = (0, 0.);
        for pin in (0..used.len()).rev() {
            if let (true, DriverType::AndGate(a, b)) = (used[pin], &aig.drivers[pin]) {
                used[a >> 1] = true;
                used[b >> 1] = true;
                n += 1;
                w += weights.as_ref().map_or(1., |w| w[pin] as f64);
            }
        }
        reads.push(used);
        gates.push((n, w));
    }
    // Exported pins of each part, in a fixed order.
    let exports: Vec<Vec<usize>> = (0..threads)
        .map(|t| {
            (0..home.len())
                .filter(|&p| home[p] == t && (0..threads).any(|r| r != t && reads[r][p]))
                .collect()
        })
        .collect();
    let mailboxes: Vec<Mailbox> = exports
        .iter()
        .map(|e| Mailbox {
            done: Padded(AtomicU32::new(0)),
            pulled: Padded(AtomicU32::new(0)),
            changed: Padded(AtomicU32::new(0)),
            words: (0..e.len().div_ceil(1024))
                .map(|_| Padded(std::array::from_fn(|_| AtomicU64::new(0))))
                .collect(),
        })
        .collect();

    let parts: Vec<UnsafeCell<Part>> = parts_aig
        .into_iter()
        .enumerate()
        .map(|(t, mut sub)| {
            for pin in 0..home.len() {
                if home[pin] != usize::MAX && home[pin] != t {
                    // An input if we read it, else a pin without a slot.
                    sub.drivers[pin] = if reads[t][pin] {
                        DriverType::InputPort(usize::MAX)
                    } else {
                        DriverType::DFF(0)
                    };
                }
            }
            let io = FlattenedScriptV1::io_only(&sub, script.input_layout.clone());
            let mut model = Model::new(&sub, &io);
            model.export(&exports[t]);
            let imports = (0..threads)
                .map(|o| {
                    let ours = |&p: &usize| {
                        if o != t && reads[t][p] {
                            model.slot(p)
                        } else {
                            u32::MAX
                        }
                    };
                    exports[o].iter().map(ours).collect()
                })
                .collect();
            UnsafeCell::new(Part {
                imports,
                seen: exports
                    .iter()
                    .map(|e| vec![0; e.len().div_ceil(64)])
                    .collect(),
                outputs: io
                    .output_map
                    .iter()
                    .map(|(iv, &p)| (p, script.output_map[iv]))
                    .collect(),
                gates: gates[t].0,
                model,
            })
        })
        .collect();
    let all: usize = aig
        .drivers
        .iter()
        .filter(|d| matches!(d, DriverType::AndGate(..)))
        .count();
    let sum: usize = gates.iter().map(|g| g.0).sum();
    let work: f64 = gates.iter().map(|g| g.1).sum();
    let most = gates.iter().map(|g| g.1).fold(0., f64::max);
    let base: f64 = {
        let mut any = vec![false; home.len()];
        reads
            .iter()
            .for_each(|r| r.iter().enumerate().for_each(|(i, &u)| any[i] |= u));
        (0..home.len())
            .filter(|&i| any[i] && matches!(aig.drivers[i], DriverType::AndGate(..)))
            .map(|i| weights.as_ref().map_or(1., |w| w[i] as f64))
            .sum()
    };
    println!(
        "SPIKE {threads} threads: gates {all}, sum {sum}, copied work {:.1}%, slowest/mean {:.2}, ideal speedup {:.2}, exported bits {:?}, set up in {:.2} s",
        (work / base - 1.) * 100.,
        most * threads as f64 / work,
        base / most,
        exports.iter().map(Vec::len).collect::<Vec<_>>(),
        start.elapsed().as_secs_f64()
    );
    println!(
        "SPIKE gates per part {:?}",
        parts
            .iter()
            .map(|p| unsafe { (*p.get()).gates })
            .collect::<Vec<_>>()
    );

    struct Share<T>(T);
    unsafe impl<T> Sync for Share<T> {}
    let shared = Share((parts, &states[..], mailboxes));
    let shared = &shared;
    let results: Vec<(Vec<u32>, Vec<f64>, [f64; 2])> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..threads)
            .map(|t| {
                s.spawn(move || {
                    #[cfg(target_os = "macos")]
                    unsafe {
                        extern "C" {
                            fn pthread_set_qos_class_self_np(q: u32, r: i32) -> i32;
                        }
                        pthread_set_qos_class_self_np(0x21, 0);
                    }
                    let Share((parts, states, mail)) = shared;
                    // SAFETY: only this thread touches its part.
                    let part = unsafe { &mut *parts[t].get() };
                    let words = part.model.snapshot_words();
                    let mut out = vec![0u32; words * steps];
                    let mut marks = vec![];
                    let mut buf = vec![0u32; words.max(slot)];
                    let begin = Instant::now();
                    let time = env("JQ_TIME", 0.) > 0.;
                    let mut spent = [0f64; 2];
                    for i in 0..steps {
                        let step = i as u32;
                        for (o, m) in mail.iter().enumerate() {
                            if o == t {
                                continue;
                            }
                            if time {
                                let w = Instant::now();
                                wait(&m.done.0, step);
                                spent[0] += w.elapsed().as_secs_f64();
                            } else {
                                wait(&m.done.0, step);
                            }
                            if step == 0 || m.changed.0.load(Relaxed) != step {
                                continue;
                            }
                            for (w, seen) in part.seen[o].iter_mut().enumerate() {
                                let now = m.words[w / 16].0[w % 16].load(Relaxed);
                                let mut diff = now ^ *seen;
                                *seen = now;
                                while diff != 0 {
                                    let bit = diff.trailing_zeros();
                                    diff &= diff - 1;
                                    let slot = part.imports[o][w * 64 + bit as usize];
                                    if slot != u32::MAX {
                                        part.model.poke(slot, now >> bit & 1 != 0);
                                    }
                                }
                            }
                        }
                        mail[t].pulled.0.store(step + 1, Release);
                        part.model.step(&states[i * slot..][..slot]);
                        part.model.write_outputs(&mut buf);
                        out[i * words..][..words].copy_from_slice(&buf[..words]);
                        for (o, m) in mail.iter().enumerate() {
                            if o != t {
                                if time {
                                    let w = Instant::now();
                                    wait(&m.pulled.0, step + 1);
                                    spent[1] += w.elapsed().as_secs_f64();
                                } else {
                                    wait(&m.pulled.0, step + 1);
                                }
                            }
                        }
                        let mut any = false;
                        for (w, change) in part.model.take_exports() {
                            let word = &mail[t].words[w / 16].0[w % 16];
                            word.store(word.load(Relaxed) ^ change, Relaxed);
                            any = true;
                        }
                        if any {
                            mail[t].changed.0.store(step + 1, Relaxed);
                        }
                        mail[t].done.0.store(step + 1, Release);
                        if (i + 1) % (steps / 10).max(1) == 0 {
                            marks.push(begin.elapsed().as_secs_f64());
                        }
                    }
                    (out, marks, spent)
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let tenth = (steps / 10).max(1) as f64;
    let marks = &results[0].1;
    let mut each: Vec<f64> = marks
        .windows(2)
        .map(|w| (w[1] - w[0]) / tenth * 1e6)
        .collect();
    let late: Vec<f64> = each.split_off(each.len() / 2);
    let best = late.iter().copied().fold(f64::MAX, f64::min);
    println!(
        "SPIKE whole run {:.3} us, later half: mean {:.3} us, best tenth {:.3} us per step",
        marks[marks.len() - 1] / (tenth * marks.len() as f64) * 1e6,
        late.iter().sum::<f64>() / late.len() as f64,
        best
    );
    if env("JQ_TIME", 0.) > 0. {
        for (t, r) in results.iter().enumerate() {
            println!(
                "SPIKE thread {t}: waited {:.2} us per step for results, {:.2} for readers",
                r.2[0] / steps as f64 * 1e6,
                r.2[1] / steps as f64 * 1e6
            );
        }
    }
    let Share((parts, _, _)) = shared;
    let maps: Vec<Vec<(u32, u32)>> = parts
        .iter()
        .map(|p| unsafe { (*p.get()).outputs.clone() })
        .collect();
    let word_counts: Vec<usize> = parts
        .iter()
        .map(|p| unsafe { (*p.get()).model.snapshot_words() })
        .collect();
    for ((out, ..), (map, words)) in results.iter().zip(maps.iter().zip(word_counts)) {
        for i in 0..steps {
            for &(from, to) in map {
                let bit = out[i * words + from as usize / 32] >> (from % 32) & 1;
                let word = &mut states[(i + 1) * slot + to as usize / 32];
                *word = *word & !(1 << (to % 32)) | bit << (to % 32);
            }
        }
    }
    states
}
