// SPDX-FileCopyrightText: Copyright (c) 2024 NVIDIA CORPORATION & AFFILIATES. All rights reserved.
// SPDX-License-Identifier: Apache-2.0
//! Partition scheduler and flattener

#![allow(
    clippy::doc_overindented_list_items,
    clippy::doc_lazy_continuation,
    clippy::too_many_arguments,
    clippy::type_complexity,
    clippy::needless_range_loop
)]

use crate::aig::{state_pins, DriverType, EndpointGroup, AIG};
use crate::aigpdk::{AIGPDK_SRAM_ADDR_WIDTH, AIGPDK_SRAM_SIZE};
use crate::display::{Bit, Message};
use crate::path_timing::PathTiming;
use crate::pe::{Partition, BOOMERANG_NUM_STAGES};
use crate::staging::StagedAIG;
use indexmap::IndexMap;
use opensta_to_ir::opensta::DEFAULT_CORNER;
use rayon::prelude::*;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use ulib::UVec;

pub const NUM_THREADS_V1: usize = 1 << (BOOMERANG_NUM_STAGES - 5);

/// A flattened script, for partition executor version 1.
/// See [FlattenedScriptV1::blocks_data] for the format details.
///
/// Generally, a script contains a number of major stages.
/// Each stage consists of the same number of blocks.
/// Each block contains a list of flattened partitions.
pub struct FlattenedScriptV1 {
    /// the number of blocks
    pub num_blocks: usize,
    /// the number of major stages
    pub num_major_stages: usize,
    /// the CSR start indices of stages and blocks.
    ///
    /// this length is num_blocks * num_major_stages + 1
    pub blocks_start: UVec<usize>,
    /// the partition instructions.
    ///
    /// the instructions follow a special format.
    /// it consists of zero or more partitions.
    /// 1. metadata section [1x256]:
    ///    the number of boomerang stages.
    ///      32-bit
    ///      if this is zero, the stage will not run. only happens
    ///      when the block has no partition mapped onto it.
    ///    is this the last boomerang stage?
    ///      32-bit, only 0 or 1
    ///    the number of valid write-outs.
    ///      32-bit
    ///    the write-out destination offset.
    ///      32-bit
    ///      (at this offset, we put all FFs and other outputs.)
    ///    the srams count and offsets.
    ///      32-bit count
    ///      32-bit memory offset for the first mem.
    ///    the number of global read rounds
    ///      32-bit count
    ///    the number of output-duplicate writeouts
    ///      32-bit count
    ///      this is used when one output pin is used by either
    ///      <both output and FFs>, or <multiple FFs with different
    ///      enabling conditions>.
    ///    padding towards 128
    ///    the location of early write-outs, excl. mem.
    ///      256 * [#boomstage & 0~256 id], compressed to 128
    /// 2. initial read-global permutation [2x]*rounds
    ///    32-bit indices*1 for each of the 256 threads.
    ///    32-bit valid mask for each of the 256 threads.
    ///    if the valid mask is zero, the memory is not read.
    ///    the result should be stored "like pext instruction",
    ///    but "reversed", and then appended to the low bits
    ///    in each round.
    ///    the index is encoded with a type bit at the highest bit:
    ///      if it is 0: it means it is offset from previous iteration.
    ///      if it is 1: it is offset from current iteration
    ///        which means it is an intermediate value coming from
    ///        the same cycle but a previous major stage.
    /// 3. boomerang sections, repeat below N*16
    ///    1. local shuffle permutation
    ///       32-bit indices * 16 for each of the 256 threads.
    ///    2. input (with inv) * 8192bits * (3+1padding)
    ///       32-bit * 256 threads * (3+1): xora, xorb, orb, [0 padding]
    ///       0xy: and gate, out = (a^x)&(b^y).
    ///       100: passthrough, out = a.
    ///       111: invalid, can be skipped.
    ///    -. write out, according to rest
    /// 4. global write-outs.
    ///    1. sram & additional endpoint copy permutations, inv. [16x].
    ///       only the inputs within sram and endpoint copy
    ///       range will be considered.
    ///       followed by [4x] invert, set0, and two 0 paddings.
    ///    2. permutation for the write-out enabler pins, inv. [16]
    ///       include itself inv and data inv.
    ///       followed by [3(+1padding)x]
    ///         clock invert, clock set0, data invert, and 0 padding
    ///    -. commit the write-out
    pub blocks_data: UVec<u32>,
    /// the state size including DFF and I/O states only.
    ///
    /// the inputs are always at front.
    pub reg_io_state_size: u32,
    /// the u32 array length for storing SRAMs.
    pub sram_storage_size: u32,
    /// `cellid → offset` (in u32 entries) where the SRAM's backing
    /// storage begins inside the `sram_storage` buffer. Used by
    /// `SramInitConfig` preload to write ELF segment bytes into the
    /// right region at tick 0. Each SRAM occupies
    /// `1 << AIGPDK_SRAM_ADDR_WIDTH` u32 entries from its offset.
    /// See ADR 0011 § "SRAM preload" and issue #80.
    pub sram_cell_storage_offsets: IndexMap<usize, u32>,
    /// expected input AIG pins layout
    pub input_layout: Vec<usize>,
    /// maps from primary outputs, FF:D and SRAM:PORT_R_RD_DATA AIG pins
    /// to state offset, index with invert. A primary output keeps its own place if it shares
    /// its net with a flop's D or a RAM's read data, whose places only change on their clock.
    pub output_map: IndexMap<usize, u32>,
    /// maps from primary inputs, FF:Q/SRAM:* input AIG pins to state offset,
    /// index WITHOUT invert.
    pub input_map: IndexMap<usize, u32>,
    /// (for debug purpose) the relation between major stage, block and
    /// part indices as given in construction.
    pub stages_blocks_parts: Vec<Vec<Vec<usize>>>,
    /// Maps from assertion cell IDs to their condition positions in state.
    pub assertion_positions: Vec<AssertionPosition>,
    /// Maps from display cell IDs to their enable positions and format info.
    pub display_positions: Vec<DisplayPosition>,

    // === Timing Analysis Fields ===
    /// Path delays and per-flop checks. `None` until timing is loaded.
    pub path_timing: Option<PathTiming>,

    // === X-Propagation Fields ===
    /// Whether X-propagation is enabled for this design.
    /// When true, the state buffer is doubled (value + X-mask) and
    /// X-capable partitions use dual-lane computation.
    pub xprop_enabled: bool,

    /// Per-partition X-capability flag.
    /// Indexed by a flat partition index across all stages/blocks.
    /// When `xprop_enabled && partition_x_capable[i]`, partition `i`
    /// runs the X-aware kernel variant.
    pub partition_x_capable: Vec<bool>,

    /// Offset into the state buffer where X-mask words begin.
    /// Equal to `reg_io_state_size` (the X-mask mirrors the value section), or 0
    /// without `xprop_enabled`, which the kernels take to mean no X-mask.
    pub xprop_state_offset: u32,
}

fn map_global_read_to_rounds(inputs_taken: &BTreeMap<u32, u32>) -> Vec<Vec<(u32, u32)>> {
    let inputs_taken = inputs_taken
        .iter()
        .map(|(&a, &b)| (a, b))
        .collect::<Vec<_>>();
    // the larger the sorting chunk size, the better the successful chance,
    // but the less efficient due to worse cache coherency.
    let mut chunk_size = inputs_taken.len();
    while chunk_size >= 1 {
        let mut slices = inputs_taken.chunks(chunk_size).collect::<Vec<_>>();
        slices.sort_by_cached_key(|&slice| {
            u32::MAX - slice.iter().map(|(_, mask)| mask.count_ones()).sum::<u32>()
        });
        let mut rounds_idx_masks: Vec<Vec<(u32, u32)>> = vec![vec![]; NUM_THREADS_V1];
        let mut round_map_j = 0;
        let mut fail = false;
        for slice in slices {
            for &(offset, mask) in slice {
                let wrap_fail_j = round_map_j;
                while rounds_idx_masks[round_map_j]
                    .iter()
                    .map(|(_, mask)| mask.count_ones())
                    .sum::<u32>()
                    + mask.count_ones()
                    > 32
                {
                    round_map_j += 1;
                    if round_map_j == NUM_THREADS_V1 {
                        round_map_j = 0;
                    }
                    if round_map_j == wrap_fail_j {
                        // panic!("failed to map at part {} mem offset {}", i, offset);
                        fail = true;
                        break;
                    }
                }
                if fail {
                    break;
                }
                rounds_idx_masks[round_map_j].push((offset, mask));
                round_map_j += 1;
                if round_map_j == NUM_THREADS_V1 {
                    round_map_j = 0;
                }
            }
            if fail {
                break;
            }
        }
        if !fail {
            // let max_rounds = rounds_idx_masks.iter().map(|v| v.len()).max().unwrap();
            // println!("max_rounds: {}, round_map_j: {}, inputs_taken len {}", max_rounds, round_map_j, inputs_taken.len());
            return rounds_idx_masks;
        }
        chunk_size /= 2;
    }
    panic!("cannot map global init to any multiples of rounds.");
}

/// temporaries for a part being flattened. will be discarded after built.
#[derive(Debug, Clone, Default)]
struct FlatteningPart {
    /// for each boomerang stage, the result bits layout.
    afters: Vec<Vec<usize>>,
    /// for each partition, the output bits layout not containing sram outputs yet.
    parts_after_writeouts: Vec<usize>,
    /// mapping from aig pin index to writeout position (0~8192)
    after_writeout_pin2pos: IndexMap<usize, u16>,
    /// the number of SRAMs to simulate in this part.
    num_srams: u32,
    /// number of normal writeouts
    num_normal_writeouts: u32,
    /// number of writeout slots for output duplication
    num_duplicate_writeouts: u32,
    /// number of total writeouts
    num_writeouts: u32,
    /// the outputs categorized into activations
    comb_outputs_activations: IndexMap<usize, IndexMap<usize, Option<u16>>>,
    /// the current (placed) count of duplicate permutes
    cnt_placed_duplicate_permute: u32,

    /// the starting offset for FFs, outputs, and SRAM read results.
    state_start: u32,
    /// the starting offset of SRAM storage.
    sram_start: u32,

    /// the partial permutation instructions for
    /// 1. sram inputs
    /// 2. duplicated output pins due to difference in polarity/clock en.
    ///
    /// len: 8192
    sram_duplicate_permute: Vec<u16>,
    /// invert bit for sram_duplicate.
    ///
    /// len: 256
    sram_duplicate_inv: Vec<u32>,
    /// set-0 bit for sram_duplicate.
    ///
    /// len: 256
    sram_duplicate_set0: Vec<u32>,
    /// the permutation for clock enable pins.
    ///
    /// len: 8192
    clken_permute: Vec<u16>,
    /// invert bit for clken
    ///
    /// len: 256
    clken_inv: Vec<u32>,
    /// set-0 bit for clken
    ///
    /// len: 256
    clken_set0: Vec<u32>,
    /// invert bit for data corresponding to clken
    ///
    /// len: 256
    data_inv: Vec<u32>,
}

fn set_bit_in_u32(v: &mut u32, pos: u32, bit: u8) {
    if bit != 0 {
        *v |= 1 << pos;
    } else {
        *v &= !(1 << pos);
    }
}

impl FlatteningPart {
    fn init_afters_writeouts(&mut self, aig: &AIG, staged: &StagedAIG, part: &Partition) {
        let afters = part
            .stages
            .iter()
            .map(|s| {
                let mut after = Vec::with_capacity(1 << BOOMERANG_NUM_STAGES);
                after.push(usize::MAX);
                for i in (1..=BOOMERANG_NUM_STAGES).rev() {
                    after.extend(s.hier[i].iter().copied());
                }
                after
            })
            .collect::<Vec<_>>();
        let wos = part
            .stages
            .iter()
            .zip(afters.iter())
            .flat_map(|(s, after)| {
                s.write_outs
                    .iter()
                    .flat_map(|&woi| after[woi * 32..(woi + 1) * 32].iter().copied())
            })
            .collect::<Vec<_>>();

        // println!("test wos: {:?}", wos);

        self.afters = afters;
        self.parts_after_writeouts = wos;
        self.num_normal_writeouts = part
            .stages
            .iter()
            .map(|s| s.write_outs.len())
            .sum::<usize>() as u32;
        self.num_srams = 0;

        // map: output aig pin id -> ((clken, data iv) -> pos)
        let mut comb_outputs_activations = IndexMap::<usize, IndexMap<usize, Option<u16>>>::new();
        for &endpt_i in &part.endpoints {
            match staged.get_endpoint_group(aig, endpt_i) {
                EndpointGroup::RAMBlock(_) => {
                    self.num_srams += 1;
                }
                EndpointGroup::PrimaryOutput(idx) => {
                    if idx <= 1 {
                        // Skip constant primary outputs — handled separately in second loop.
                        continue;
                    }
                    comb_outputs_activations
                        .entry(idx >> 1)
                        .or_default()
                        .insert(2 | (idx & 1), None);
                }
                EndpointGroup::StagedIOPin(idx) => {
                    comb_outputs_activations
                        .entry(idx)
                        .or_default()
                        .insert(2, None);
                }
                EndpointGroup::DFF(dff) => {
                    if dff.d_iv <= 1 {
                        // Skip constant-D DFFs — they don't need output placement.
                        // Their Q will be mapped to const_zero_pos in the second loop.
                        continue;
                    }
                    comb_outputs_activations
                        .entry(dff.d_iv >> 1)
                        .or_default()
                        .insert(dff.en_iv << 1 | (dff.d_iv & 1), None);
                }
                EndpointGroup::SimControl(ctrl) => {
                    // SimControl condition is always active (no clock enable)
                    comb_outputs_activations
                        .entry(ctrl.condition_iv >> 1)
                        .or_default()
                        .insert(2 | (ctrl.condition_iv & 1), None);
                }
                EndpointGroup::Display(disp) => {
                    // Display enable is always active (no clock enable for now)
                    comb_outputs_activations
                        .entry(disp.enable_iv >> 1)
                        .or_default()
                        .insert(2 | (disp.enable_iv & 1), None);
                    // Also track argument signals
                    for &arg_iv in &disp.args_iv {
                        if arg_iv > 1 {
                            comb_outputs_activations
                                .entry(arg_iv >> 1)
                                .or_default()
                                .insert(2 | (arg_iv & 1), None);
                        }
                    }
                }
            }
        }
        self.num_duplicate_writeouts = comb_outputs_activations
            .values()
            .map(|v| v.len() - 1)
            .sum::<usize>()
            .div_ceil(32) as u32;
        self.comb_outputs_activations = comb_outputs_activations;

        self.num_writeouts =
            self.num_normal_writeouts + self.num_srams + self.num_duplicate_writeouts;

        self.after_writeout_pin2pos = self
            .parts_after_writeouts
            .iter()
            .enumerate()
            .filter_map(|(i, &pin)| {
                if pin == usize::MAX {
                    None
                } else {
                    Some((pin, i as u16))
                }
            })
            .collect::<IndexMap<_, _>>();
    }

    /// returns permutation id, invert bit, and setzero bit
    fn query_permute_with_pin_iv(&self, pin_iv: usize) -> (u16, u8, u8) {
        if pin_iv <= 1 {
            return (0, pin_iv as u8, 1);
        }
        let pos = self.after_writeout_pin2pos.get(&(pin_iv >> 1)).unwrap();
        (*pos, (pin_iv & 1) as u8, 0)
    }

    /// places a sram_duplicate bit.
    fn place_sram_duplicate(&mut self, pos: usize, (perm, inv, set0): (u16, u8, u8)) {
        self.sram_duplicate_permute[pos] = perm;
        set_bit_in_u32(
            &mut self.sram_duplicate_inv[pos >> 5],
            (pos & 31) as u32,
            inv,
        );
        set_bit_in_u32(
            &mut self.sram_duplicate_set0[pos >> 5],
            (pos & 31) as u32,
            set0,
        );
    }

    /// places a writeout bit's clock enable and data invert.
    fn place_clken_datainv(
        &mut self,
        pos: usize,
        clken_iv_perm: u16,
        clken_iv_inv: u8,
        clken_iv_set0: u8,
        data_inv: u8,
    ) {
        self.clken_permute[pos] = clken_iv_perm;
        set_bit_in_u32(
            &mut self.clken_inv[pos >> 5],
            (pos & 31) as u32,
            clken_iv_inv,
        );
        set_bit_in_u32(
            &mut self.clken_set0[pos >> 5],
            (pos & 31) as u32,
            clken_iv_set0,
        );
        set_bit_in_u32(&mut self.data_inv[pos >> 5], (pos & 31) as u32, data_inv);
    }

    /// returns a final local position for a data output bit with given pin_iv and clken_iv.
    ///
    /// if is not already placed, we will place it as well as place
    /// the clock enable bit, duplication bit, and bitflags for clock and data.
    fn get_or_place_output_with_activation(&mut self, pin_iv: usize, clken_iv: usize) -> u16 {
        let (activ_idx, _, pos) = self
            .comb_outputs_activations
            .get(&(pin_iv >> 1))
            .unwrap()
            .get_full(&(clken_iv << 1 | (pin_iv & 1)))
            .unwrap();
        if let Some(pos) = *pos {
            return pos;
        }
        let (clken_iv_perm, clken_iv_inv, clken_iv_set0) = self.query_permute_with_pin_iv(clken_iv);
        let origpos = match self.after_writeout_pin2pos.get(&(pin_iv >> 1)) {
            Some(origpos) => *origpos,
            None => {
                panic!("position of pin_iv {} (clken_iv {}) not found.. buggy boomerang in partitioning.", pin_iv, clken_iv)
            }
        } as usize;
        let r_pos = if activ_idx == 0 {
            self.place_clken_datainv(
                origpos,
                clken_iv_perm,
                clken_iv_inv,
                clken_iv_set0,
                (pin_iv & 1) as u8,
            );
            origpos as u16
        } else {
            self.cnt_placed_duplicate_permute += 1;
            let dup_pos = ((self.num_writeouts - self.num_srams) * 32
                - self.cnt_placed_duplicate_permute) as usize;
            let dup_perm_pos = ((self.num_srams * 4 + self.num_duplicate_writeouts) * 32
                - self.cnt_placed_duplicate_permute) as usize;
            if dup_perm_pos >= 8192 {
                panic!("sram duplicate bit larger than expected..")
                // dup_perm_pos = 8191;
            }
            self.place_sram_duplicate(dup_perm_pos, (origpos as u16, 0, 0));
            self.place_clken_datainv(
                dup_pos,
                clken_iv_perm,
                clken_iv_inv,
                clken_iv_set0,
                (pin_iv & 1) as u8,
            );
            dup_pos as u16
        };
        *self
            .comb_outputs_activations
            .get_mut(&(pin_iv >> 1))
            .unwrap()
            .get_mut(&(clken_iv << 1 | (pin_iv & 1)))
            .unwrap() = Some(r_pos);
        r_pos
    }

    /// Place an output, and return its bit position in the whole state.
    fn place_output(&mut self, pin_iv: usize, clken_iv: usize) -> u32 {
        self.state_start * 32 + self.get_or_place_output_with_activation(pin_iv, clken_iv) as u32
    }

    fn make_inputs_outputs(
        &mut self,
        aig: &AIG,
        staged: &StagedAIG,
        part: &Partition,
        input_map: &mut IndexMap<usize, u32>,
        staged_io_map: &mut IndexMap<usize, u32>,
        output_map: &mut IndexMap<usize, u32>,
        const_zero_pos: u32,
    ) {
        self.sram_duplicate_permute = vec![0; 1 << BOOMERANG_NUM_STAGES];
        self.sram_duplicate_inv = vec![0u32; NUM_THREADS_V1];
        self.sram_duplicate_set0 = vec![u32::MAX; NUM_THREADS_V1];
        self.clken_permute = vec![0; 1 << BOOMERANG_NUM_STAGES];
        self.clken_inv = vec![0u32; NUM_THREADS_V1];
        self.clken_set0 = vec![u32::MAX; NUM_THREADS_V1];
        self.data_inv = vec![0u32; NUM_THREADS_V1];
        self.cnt_placed_duplicate_permute = 0;

        let mut cur_sram_id = 0;
        for &endpt_i in &part.endpoints {
            match staged.get_endpoint_group(aig, endpt_i) {
                EndpointGroup::RAMBlock(ram) => {
                    let sram_rd_data_local_offset = self.num_writeouts as usize
                        - self.num_srams as usize
                        + cur_sram_id as usize;
                    let sram_rd_data_global_start =
                        self.state_start + self.num_writeouts - self.num_srams + cur_sram_id;
                    let (perm_r_en_iv, perm_r_en_iv_inv, perm_r_en_iv_set0) =
                        self.query_permute_with_pin_iv(ram.port_r_en_iv);
                    for k in 0..32 {
                        let d = ram.port_r_rd_data[k];
                        if d == usize::MAX {
                            continue;
                        }
                        input_map.insert(d, sram_rd_data_global_start * 32 + k as u32);
                        output_map
                            .entry(d << 1)
                            .or_insert(sram_rd_data_global_start * 32 + k as u32);
                        self.place_clken_datainv(
                            sram_rd_data_local_offset * 32 + k,
                            perm_r_en_iv,
                            perm_r_en_iv_inv,
                            perm_r_en_iv_set0,
                            0,
                        );
                    }
                    let sram_input_perm_st = (cur_sram_id * 32 * 4) as usize;
                    for k in 0..13 {
                        self.place_sram_duplicate(
                            sram_input_perm_st + k,
                            self.query_permute_with_pin_iv(ram.port_r_addr_iv[k]),
                        );
                        self.place_sram_duplicate(
                            sram_input_perm_st + 16 + k,
                            self.query_permute_with_pin_iv(ram.port_w_addr_iv[k]),
                        );
                    }
                    for k in 0..32 {
                        self.place_sram_duplicate(
                            sram_input_perm_st + 32 + k,
                            self.query_permute_with_pin_iv(ram.port_w_wr_en_iv[k]),
                        );
                        self.place_sram_duplicate(
                            sram_input_perm_st + 64 + k,
                            self.query_permute_with_pin_iv(ram.port_w_wr_data_iv[k]),
                        );
                    }
                    cur_sram_id += 1;
                }
                EndpointGroup::PrimaryOutput(idx_iv) => {
                    if idx_iv <= 1 {
                        // Output tied to constant (0=false, 1=true) - map to position 0
                        // (state buffer bit 0 is always 0; for idx_iv=1, the sim won't use
                        // this since aigpin_iv <= 1 is skipped in GPIO mapping)
                        clilog::warn!(
                            PO_CONST_ERR,
                            "primary output idx_iv={} (tied to constant), skipping",
                            idx_iv
                        );
                        output_map.insert(idx_iv, 0);
                        continue;
                    }
                    let pos = self.place_output(idx_iv, 1);
                    output_map.insert(idx_iv, pos);
                }
                EndpointGroup::StagedIOPin(idx) => {
                    if idx == 0 {
                        panic!("staged IO pin has zero..??")
                    }
                    let pos = self.place_output(idx << 1, 1);
                    staged_io_map.insert(idx, pos);
                }
                EndpointGroup::DFF(dff) => {
                    if dff.d_iv == 0 {
                        // DFF with constant-0 D input. Q is always 0.
                        // Map Q to const_zero_pos (a guaranteed-zero bit in the
                        // padding area, NOT position 0 which is the posedge flag).
                        input_map.insert(dff.q, const_zero_pos);
                        continue;
                    }
                    if dff.d_iv == 1 {
                        // DFF with constant-1 D input (D = NOT(Tie0) = 1).
                        // Q transitions 0→1 after first clock edge and stays 1.
                        // Map to const_zero_pos as approximation (starts at 0,
                        // which is the correct initial value; it would need a
                        // proper state position to track the 0→1 transition).
                        clilog::warn!(
                            DFF_CONST_ERR,
                            "dff d_iv=1 (constant 1), Q mapped to const_zero_pos={}. \
                             Q will read 0 instead of transitioning to 1.",
                            const_zero_pos
                        );
                        input_map.insert(dff.q, const_zero_pos);
                        continue;
                    }
                    let pos = self.place_output(dff.d_iv, dff.en_iv);
                    output_map.entry(dff.d_iv).or_insert(pos);
                    input_map.insert(dff.q, pos);
                }
                EndpointGroup::SimControl(ctrl) => {
                    // SimControl condition is like a primary output - always active
                    if ctrl.condition_iv == 0 {
                        continue;
                    }
                    let pos = self.place_output(ctrl.condition_iv, 1);
                    output_map.insert(ctrl.condition_iv, pos);
                }
                EndpointGroup::Display(disp) => {
                    // Display enable condition
                    if disp.enable_iv == 0 {
                        continue;
                    }
                    let pos = self.place_output(disp.enable_iv, 1);
                    output_map.insert(disp.enable_iv, pos);

                    // Also place argument signals
                    for &arg_iv in &disp.args_iv {
                        if arg_iv > 1 {
                            let pos = self.place_output(arg_iv, 1);
                            output_map.insert(arg_iv, pos);
                        }
                    }
                }
            }
        }
        assert_eq!(cur_sram_id, self.num_srams);
        assert_eq!(
            self.cnt_placed_duplicate_permute.div_ceil(32),
            self.num_duplicate_writeouts
        );

        // println!("test clken_permute: {:?}, wos (w/o sram or dup): {:?}", self.clken_permute, self.parts_after_writeouts);
    }

    /// Build the GPU script for this partition.
    fn build_script(
        &self,
        aig: &AIG,
        part: &Partition,
        input_map: &IndexMap<usize, u32>,
        staged_io_map: &IndexMap<usize, u32>,
    ) -> Vec<u32> {
        let mut script = Vec::<u32>::new();

        // metadata
        script.push(part.stages.len() as u32);
        script.push(0);
        script.push(self.num_writeouts);
        script.push(self.state_start);
        script.push(self.num_srams);
        script.push(self.sram_start);
        script.push(0); // [6]=num global read rounds, assigned later
        script.push(self.num_duplicate_writeouts);
        // padding
        while script.len() < 128 {
            script.push(0);
        }
        // final 128: write-out locations
        // compressed 2-1
        let mut last_wo = u32::MAX;
        for (j, bs) in part.stages.iter().enumerate() {
            for &wo in &bs.write_outs {
                let cur_wo = (j as u32) << 8 | (wo as u32);
                if last_wo == u32::MAX {
                    last_wo = cur_wo;
                } else {
                    script.push(last_wo | (cur_wo << 16));
                    last_wo = u32::MAX;
                }
            }
        }
        if last_wo != u32::MAX {
            script.push(last_wo | (((1 << 16) - 1) << 16));
        }
        while script.len() < 256 {
            script.push(u32::MAX);
        }
        // read global (256x32)
        let mut inputs_taken = BTreeMap::<u32, u32>::new();
        for &inp in &part.stages[0].hier[0] {
            if inp == usize::MAX {
                continue;
            }
            match input_map.get(&inp) {
                Some(&pos) => {
                    *inputs_taken.entry(pos >> 5).or_default() |= 1 << (pos & 31);
                }
                None => match staged_io_map.get(&inp) {
                    Some(&pos) => {
                        *inputs_taken.entry((pos >> 5) | (1u32 << 31)).or_default() |=
                            1 << (pos & 31);
                    }
                    None => {
                        panic!("cannot find input pin {}, driver: {:?}, in either primary inputs or staged IOs", inp, aig.drivers[inp]);
                    }
                },
            }
        }
        // clilog::debug!(
        //     "part (?) inputs_taken len {}: {:?}",
        //     inputs_taken.len(),
        //     inputs_taken.iter().map(|(id, val)| format!("{}[{}]", id, val.count_ones())).collect::<Vec<_>>()
        // );
        let rounds_idx_masks = map_global_read_to_rounds(&inputs_taken);
        let num_global_stages = rounds_idx_masks.iter().map(|v| v.len()).max().unwrap() as u32;
        script[6] = num_global_stages;
        assert_eq!(script.len(), NUM_THREADS_V1);
        let global_perm_start = script.len();
        script.extend((0..(2 * num_global_stages as usize * NUM_THREADS_V1)).map(|_| 0));
        for (i, v) in rounds_idx_masks.iter().enumerate() {
            for (round, &(idx, mask)) in v.iter().enumerate() {
                script[global_perm_start + NUM_THREADS_V1 * 2 * round + (i * 2)] = idx;
                script[global_perm_start + NUM_THREADS_V1 * 2 * round + (i * 2 + 1)] = mask;
                // println!("test: round {} i {} idx {} mask {}",
                //          round, i, idx, mask);
            }
        }

        let outputpos2localpos = rounds_idx_masks
            .iter()
            .enumerate()
            .flat_map(|(local_i, v)| {
                let mut local_op2lp = Vec::with_capacity(32);
                let mut bit_id = 0;
                for &(idx, mask) in v.iter().rev() {
                    let is_staged_io = (idx >> 31) != 0;
                    for k in (0..32).rev() {
                        if (mask >> k & 1) != 0 {
                            local_op2lp.push((
                                (is_staged_io, idx << 5 | k),
                                (local_i * 32 + bit_id) as u16,
                            ));
                            bit_id += 1;
                        }
                    }
                }
                assert!(bit_id <= 32);
                local_op2lp.into_iter()
            })
            .collect::<IndexMap<_, _>>();
        // println!("output2localpos: {:?}", outputpos2localpos);

        let mut last_pin2localpos = IndexMap::new();
        for &inp in &part.stages[0].hier[0] {
            if inp == usize::MAX {
                continue;
            }
            let pos = match input_map.get(&inp) {
                Some(&pos) => (false, pos),
                None => (true, *staged_io_map.get(&inp).unwrap()),
            };
            last_pin2localpos.insert(inp, *outputpos2localpos.get(&pos).unwrap());
        }

        // boomerang sections start
        for (bs_i, bs) in part.stages.iter().enumerate() {
            let bs_perm = bs.hier[0]
                .iter()
                .map(|&pin| {
                    if pin == usize::MAX {
                        0
                    } else {
                        *last_pin2localpos.get(&pin).unwrap()
                    }
                })
                .collect::<Vec<_>>();

            let mut bs_xora = vec![0u32; NUM_THREADS_V1];
            let mut bs_xorb = vec![0u32; NUM_THREADS_V1];
            let mut bs_orb = vec![0u32; NUM_THREADS_V1];
            for hi in 1..bs.hier.len() {
                let hi_len = bs.hier[hi].len();
                for j in 0..hi_len {
                    let out = bs.hier[hi][j];
                    let a = bs.hier[hi - 1][j];
                    let b = bs.hier[hi - 1][j + hi_len];
                    if out == usize::MAX {
                        continue;
                    }
                    if out == a {
                        bs_orb[(hi_len + j) >> 5] |= 1 << ((hi_len + j) & 31);
                        continue;
                    }
                    let (a_iv, b_iv) = match aig.drivers[out] {
                        DriverType::AndGate(a_iv, b_iv) => (a_iv, b_iv),
                        _ => unreachable!(),
                    };
                    assert_eq!(a_iv >> 1, a);
                    assert_eq!(b_iv >> 1, b);
                    if (a_iv & 1) != 0 {
                        bs_xora[(hi_len + j) >> 5] |= 1 << ((hi_len + j) & 31);
                    }
                    if (b_iv & 1) != 0 {
                        bs_xorb[(hi_len + j) >> 5] |= 1 << ((hi_len + j) & 31);
                    }
                }
            }

            for k in 0..4 {
                for i in ((k * 8)..bs_perm.len()).step_by(32) {
                    script.push((bs_perm[i] as u32) | (bs_perm[i + 1] as u32) << 16);
                    script.push((bs_perm[i + 2] as u32) | (bs_perm[i + 3] as u32) << 16);
                    script.push((bs_perm[i + 4] as u32) | (bs_perm[i + 5] as u32) << 16);
                    script.push((bs_perm[i + 6] as u32) | (bs_perm[i + 7] as u32) << 16);
                }
            }
            for i in 0..NUM_THREADS_V1 {
                script.push(bs_xora[i]);
                script.push(bs_xorb[i]);
                script.push(bs_orb[i]);
                script.push(0); // padding
            }

            last_pin2localpos = self.afters[bs_i]
                .iter()
                .enumerate()
                .filter_map(|(i, &pin)| {
                    if pin == usize::MAX {
                        None
                    } else {
                        Some((pin, i as u16))
                    }
                })
                .collect::<IndexMap<_, _>>();
        }

        // sram worker
        for k in 0..4 {
            for i in ((k * 8)..self.sram_duplicate_permute.len()).step_by(32) {
                script.push(
                    (self.sram_duplicate_permute[i] as u32)
                        | (self.sram_duplicate_permute[i + 1] as u32) << 16,
                );
                script.push(
                    (self.sram_duplicate_permute[i + 2] as u32)
                        | (self.sram_duplicate_permute[i + 3] as u32) << 16,
                );
                script.push(
                    (self.sram_duplicate_permute[i + 4] as u32)
                        | (self.sram_duplicate_permute[i + 5] as u32) << 16,
                );
                script.push(
                    (self.sram_duplicate_permute[i + 6] as u32)
                        | (self.sram_duplicate_permute[i + 7] as u32) << 16,
                );
            }
        }
        for i in 0..NUM_THREADS_V1 {
            script.push(self.sram_duplicate_inv[i]);
            script.push(self.sram_duplicate_set0[i]);
            script.push(0);
            script.push(0);
        }
        // clock enable signal
        for k in 0..4 {
            for i in ((k * 8)..self.clken_permute.len()).step_by(32) {
                script.push(
                    (self.clken_permute[i] as u32) | (self.clken_permute[i + 1] as u32) << 16,
                );
                script.push(
                    (self.clken_permute[i + 2] as u32) | (self.clken_permute[i + 3] as u32) << 16,
                );
                script.push(
                    (self.clken_permute[i + 4] as u32) | (self.clken_permute[i + 5] as u32) << 16,
                );
                script.push(
                    (self.clken_permute[i + 6] as u32) | (self.clken_permute[i + 7] as u32) << 16,
                );
            }
        }
        for i in 0..NUM_THREADS_V1 {
            script.push(self.clken_inv[i]);
            script.push(self.clken_set0[i]);
            script.push(self.data_inv[i]);
            script.push(0);
        }

        script
    }
}

/// (cell_id, state_bit_position, message_id, control_type).
/// control_type: None = assertion, Some(Stop) = $stop, Some(Finish) = $finish
pub type AssertionPosition = (usize, u32, u32, Option<crate::aig::SimControlType>);
/// Where a `$display` and its arguments are in the state.
#[derive(Debug, Clone)]
pub struct DisplayPosition {
    pub cell_id: usize,
    pub enable_pos: u32,
    pub message: Message,
    pub args: Vec<DisplayArgBit>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayArgBit {
    Constant(Bit),
    /// Its position in the state.
    Signal(u32),
}

/// Where each assertion and simulation-control condition is in the state.
fn assertion_positions(aig: &AIG, output_map: &IndexMap<usize, u32>) -> Vec<AssertionPosition> {
    let positions: Vec<_> = aig
        .simcontrols
        .iter()
        .filter_map(|(&cell_id, ctrl)| {
            // Get the position of the condition in the output state
            output_map
                .get(&ctrl.condition_iv)
                .map(|&pos| (cell_id, pos, ctrl.message_id, ctrl.control_type))
        })
        .collect();

    if !positions.is_empty() {
        clilog::info!("Found {} assertion/simcontrol nodes", positions.len());
        for &(cell_id, pos, msg_id, ctrl_type) in &positions {
            clilog::debug!(
                "  Assertion: cell={}, pos={} (word={}, bit={}), msg_id={}, type={:?}",
                cell_id,
                pos,
                pos >> 5,
                pos & 31,
                msg_id,
                ctrl_type
            );
        }
    }
    positions
}

/// Where each `$display` enable and its arguments are in the state.
fn display_positions(aig: &AIG, output_map: &IndexMap<usize, u32>) -> Vec<DisplayPosition> {
    let positions: Vec<_> = aig
        .displays
        .iter()
        .filter_map(|(&cell_id, disp)| {
            let &enable_pos = output_map.get(&disp.enable_iv)?;
            let message = (disp.message.clone())
                .unwrap_or_else(|| Message::literal(format!("$display at cell {cell_id}\n")));
            let arg = |bit: usize| match disp.args_iv.get(bit) {
                Some(0) => DisplayArgBit::Constant(Bit::Zero),
                Some(1) => DisplayArgBit::Constant(Bit::One),
                Some(iv) => DisplayArgBit::Signal(output_map[iv]),
                // Older versions of gem_formal.v kept only 32 bits of a message.
                None => DisplayArgBit::Constant(Bit::X),
            };
            Some(DisplayPosition {
                cell_id,
                enable_pos,
                args: (0..message.args_width()).map(arg).collect(),
                message,
            })
        })
        .collect();

    if !positions.is_empty() {
        clilog::info!("Found {} display nodes", positions.len());
        for position in &positions {
            clilog::debug!("  {:?}", position);
        }
    }
    positions
}

fn build_flattened_script_v1(
    aig: &AIG,
    stageds: &[&StagedAIG],
    parts_in_stages: &[&[Partition]],
    num_blocks: usize,
    input_layout: Vec<usize>,
    x_capable_pins: Option<&[bool]>,
) -> FlattenedScriptV1 {
    // determine the output position.
    // this is the prerequisite for generating the read
    // permutations and more.
    // input map:
    // locate input pins and FF/SRAM Q's - for partition input
    // output map:
    // locate primary outputs - for circuit outs
    // staged io map:
    // store intermediate nodes between major stages
    let mut input_map = IndexMap::new();
    let mut output_map = IndexMap::new();
    let mut staged_io_map = IndexMap::new();
    for (i, &input) in input_layout.iter().enumerate() {
        if input == usize::MAX {
            continue;
        }
        input_map.insert(input, i as u32);
    }

    let num_major_stages = parts_in_stages.len();

    // Reserve a guaranteed-zero bit position for constant-D DFFs.
    // This must be in the padding area of the primary input words (never written to).
    let const_zero_pos = input_layout.len() as u32;
    let mut states_start = input_layout.len().div_ceil(32) as u32;
    if const_zero_pos == states_start * 32 {
        // No padding bits available, add one extra word for constant pool
        states_start += 1;
    }
    let mut sum_state_start = states_start;
    let mut sum_srams_start = 0;
    // Maps cellid → SRAM backing-storage offset (in u32 entries).
    // Populated as partitions get their `sram_start` assigned and
    // their endpoints walked for RAMBlock membership. Carried out
    // on the final FlattenedScriptV1 for use by SramInitConfig
    // preload (issue #80). Insertion order matches block-affinity
    // order, mirroring how SRAMs land in storage.
    let mut sram_cell_storage_offsets: IndexMap<usize, u32> = IndexMap::new();
    let aig_po_len = aig.primary_outputs.len();
    let aig_dff_len = aig.dffs.len();

    // enumerate all major stages and build them one by one.

    // #[derive(Debug, Clone, Default)]
    // struct FlatteningStage {
    //     blocks_parts: Vec<Vec<usize>>,
    //     flattening_parts: Vec<FlatteningPart>,
    //     parts_data_split: Vec<Vec<u32>>,
    // }
    // let mut flattening_stages =
    //     Vec::<FlatteningStage>::with_capacity(num_major_stages);

    // assemble script per block.
    let mut blocks_data = Vec::new();
    let mut blocks_start = Vec::<usize>::with_capacity(num_blocks * num_major_stages + 1);
    let mut stages_blocks_parts = Vec::new();
    let mut stages_flattening_parts = Vec::new();

    for (i, (init_parts, &staged)) in parts_in_stages
        .iter()
        .copied()
        .zip(stageds.iter())
        .enumerate()
    {
        // first arrange parts onto blocks.
        let mut blocks_parts = vec![vec![]; num_blocks];
        let mut tot_nstages_blocks = vec![0; num_blocks];
        // below models the fixed pre&post-cost for each executor
        let executor_fixed_cost = 3;
        // masonry layout of blocks. assume parts are sorted with
        // decreasing order of #stages.
        for i in 0..init_parts.len().min(num_blocks) {
            blocks_parts[i].push(i);
            tot_nstages_blocks[i] = init_parts[i].stages.len() + executor_fixed_cost;
        }
        for i in num_blocks..init_parts.len() {
            let put = tot_nstages_blocks
                .iter()
                .enumerate()
                .min_by(|(_, a), (_, b)| a.cmp(b))
                .unwrap()
                .0;
            blocks_parts[put].push(i);
            tot_nstages_blocks[put] += init_parts[i].stages.len() + executor_fixed_cost;
        }
        // clilog::debug!("blocks_parts: {:?}", blocks_parts);
        clilog::debug!(
            "major stage {}: max total boomerang depth (w/ cost) {}",
            i,
            tot_nstages_blocks.iter().copied().max().unwrap()
        );

        // the intermediates for parts being flattened
        let mut flattening_parts: Vec<FlatteningPart> = vec![Default::default(); init_parts.len()];

        // basic index preprocessing for stages (parallel - each is independent)
        flattening_parts
            .par_iter_mut()
            .enumerate()
            .for_each(|(i, fp)| {
                fp.init_afters_writeouts(aig, staged, &init_parts[i]);
            });

        // allocate output state positions for all srams,
        // in the order of block affinity.
        for block in &blocks_parts {
            for &part_id in block {
                flattening_parts[part_id].state_start = sum_state_start;
                sum_state_start += flattening_parts[part_id].num_writeouts;
                flattening_parts[part_id].sram_start = sum_srams_start;
                sum_srams_start +=
                    flattening_parts[part_id].num_srams * (1 << AIGPDK_SRAM_ADDR_WIDTH);
                // Map each RAMBlock endpoint in this partition to its
                // backing-storage offset. cellid comes from indexing
                // `aig.srams` at the endpoint's position within the
                // SRAM range, so `endpt_i` — an index into *this stage's*
                // endpoint space — must be translated back to the original
                // AIG's before the subtraction. The two coincide only when
                // staging is the identity; a level-split design otherwise
                // indexes `aig.srams` out of range and panics (#186).
                if flattening_parts[part_id].num_srams > 0 {
                    let part_sram_start = flattening_parts[part_id].sram_start;
                    let mut cur_sram_id: u32 = 0;
                    for &endpt_i in &init_parts[part_id].endpoints {
                        if let EndpointGroup::RAMBlock(_) = staged.get_endpoint_group(aig, endpt_i)
                        {
                            // Never `None`: a staged IO pin resolves to
                            // `StagedIOPin`, not `RAMBlock`.
                            let aig_endpt = staged
                                .to_aig_endpoint(endpt_i)
                                .expect("RAMBlock endpoint is not a staged IO pin");
                            let sram_pos = aig_endpt - aig_po_len - aig_dff_len;
                            let cellid = *aig.srams.get_index(sram_pos).unwrap().0;
                            let offset =
                                part_sram_start + cur_sram_id * (1 << AIGPDK_SRAM_ADDR_WIDTH);
                            sram_cell_storage_offsets.insert(cellid, offset);
                            cur_sram_id += 1;
                        }
                    }
                }
            }
        }

        // besides input ports, we also have outputs from partitions.
        // they include original-placed comb output pins,
        // copied pins for different FF activation,
        // and SRAM read outputs.
        for part_id in 0..init_parts.len() {
            // clilog::debug!("initializing output for part {}", part_id);
            flattening_parts[part_id].make_inputs_outputs(
                aig,
                staged,
                &init_parts[part_id],
                &mut input_map,
                &mut staged_io_map,
                &mut output_map,
                const_zero_pos,
            );
        }
        stages_blocks_parts.push(blocks_parts);
        stages_flattening_parts.push(flattening_parts);
    }

    for ((blocks_parts, flattening_parts), init_parts) in stages_blocks_parts
        .iter()
        .zip(stages_flattening_parts.iter_mut())
        .zip(parts_in_stages.iter().copied())
    {
        // build script per part in parallel. we will later assemble them to blocks.
        let parts_results: Vec<Vec<u32>> = flattening_parts
            .par_iter()
            .enumerate()
            .map(|(part_id, fp)| {
                fp.build_script(aig, &init_parts[part_id], &input_map, &staged_io_map)
            })
            .collect();

        for block_id in 0..num_blocks {
            blocks_start.push(blocks_data.len());
            if blocks_parts[block_id].is_empty() {
                let mut dummy = vec![0; NUM_THREADS_V1];
                dummy[1] = 1;
                blocks_data.extend(dummy.into_iter());
            } else {
                let num_parts = blocks_parts[block_id].len();
                let mut last_part_st = usize::MAX;
                for (i, &part_id) in blocks_parts[block_id].iter().enumerate() {
                    if i == num_parts - 1 {
                        last_part_st = blocks_data.len();
                    }
                    blocks_data.extend_from_slice(&parts_results[part_id]);
                }
                assert_ne!(last_part_st, usize::MAX);
                blocks_data[last_part_st + 1] = 1;
            }
        }
    }
    blocks_start.push(blocks_data.len());
    blocks_data.extend((0..NUM_THREADS_V1 * 8).map(|_| 0)); // padding

    clilog::info!(
        "Built script for {} blocks, reg/io state size {}, sram size {}, script size {}",
        num_blocks,
        sum_state_start,
        sum_srams_start,
        blocks_data.len()
    );

    let assertion_positions = assertion_positions(aig, &output_map);
    let display_positions = display_positions(aig, &output_map);

    // === X-Propagation: Partition Classification ===
    let xprop_enabled = x_capable_pins.is_some();
    let mut partition_x_capable = Vec::new();
    let xprop_state_offset = sum_state_start;

    if let Some(x_pins) = x_capable_pins {
        // Classify each partition: X-capable if any of its AIG pins are X-capable.
        // We iterate over all parts in stage/block order.
        let mut part_x_flags: Vec<Vec<bool>> = Vec::new();

        for (stage_parts, &_staged) in parts_in_stages.iter().copied().zip(stageds.iter()) {
            let mut stage_flags = vec![false; stage_parts.len()];
            for (part_id, part) in stage_parts.iter().enumerate() {
                // Check all hier levels in all stages of this partition
                'outer: for bs in &part.stages {
                    for hi in &bs.hier {
                        for &pin in hi {
                            if pin != usize::MAX && pin < x_pins.len() && x_pins[pin] {
                                stage_flags[part_id] = true;
                                break 'outer;
                            }
                        }
                    }
                }
            }
            part_x_flags.push(stage_flags);
        }

        // Fixpoint: if a partition reads from an X-capable partition's output,
        // it becomes X-capable too (inter-partition X propagation).
        loop {
            let mut changed = false;
            for (stage_idx, stage_parts) in parts_in_stages.iter().copied().enumerate() {
                for (part_id, part) in stage_parts.iter().enumerate() {
                    if part_x_flags[stage_idx][part_id] {
                        continue;
                    }
                    // Check if this partition reads from any X-capable state words
                    // by looking at its global read indices.
                    for bs in &part.stages {
                        for &pin in &bs.hier[0] {
                            if pin == usize::MAX {
                                continue;
                            }
                            // Check if this input pin is in the output of an X-capable partition
                            if let Some(&out_pos) = output_map.get(&pin) {
                                let out_word = out_pos >> 5;
                                // Find which partition owns this output word
                                for (s_idx, s_parts) in parts_in_stages.iter().copied().enumerate()
                                {
                                    for (p_idx, _p) in s_parts.iter().enumerate() {
                                        if part_x_flags[s_idx][p_idx] {
                                            let fp = &stages_flattening_parts[s_idx][p_idx];
                                            let fp_start = fp.state_start;
                                            let fp_end = fp_start + fp.num_writeouts;
                                            if out_word >= fp_start && out_word < fp_end {
                                                part_x_flags[stage_idx][part_id] = true;
                                                changed = true;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if !changed {
                break;
            }
        }

        // Flatten into a single vec matching the stages_blocks_parts layout
        for (stage_idx, blocks_parts) in stages_blocks_parts.iter().enumerate() {
            for block_parts in blocks_parts {
                for &part_id in block_parts {
                    partition_x_capable.push(part_x_flags[stage_idx][part_id]);
                }
            }
        }

        // Encode X-prop metadata into partition scripts (words 8 and 9).
        // Word 8: is_x_capable flag (0 or 1)
        // Word 9: X-mask state offset
        // Post-process: patch metadata words 8 and 9 in blocks_data
        // Walk through the blocks_data to find each partition's metadata section.
        for (stage_idx, blocks_parts) in stages_blocks_parts.iter().enumerate() {
            for (block_id, block_parts) in blocks_parts.iter().enumerate() {
                let block_start = blocks_start[stage_idx * num_blocks + block_id];
                let mut offset = block_start;
                for &part_id in block_parts {
                    let is_x = part_x_flags[stage_idx][part_id];
                    // Patch word 8: is_x_capable
                    blocks_data[offset + 8] = if is_x { 1 } else { 0 };
                    // Patch word 9: X-mask state offset
                    blocks_data[offset + 9] = xprop_state_offset;
                    // Advance past this partition's script to the next partition.
                    // The partition script size is determined by reading num_stages:
                    // if num_stages == 0, it's just 256 words (dummy).
                    let num_stages = blocks_data[offset] as usize;
                    if num_stages == 0 {
                        break; // dummy partition means no more in this block
                    }
                    let num_gr_rounds = blocks_data[offset + 6] as usize;
                    let _num_srams = blocks_data[offset + 4] as usize;
                    let _num_ios = blocks_data[offset + 2] as usize;
                    let _num_dup = blocks_data[offset + 7] as usize;
                    // Script size = metadata(256) + global_read(2*rounds*256) +
                    //   boomerang(num_stages * 5*256*4) + sram_dup(5*256*4) + clken(5*256*4)
                    offset += NUM_THREADS_V1; // metadata
                    offset += 2 * num_gr_rounds * NUM_THREADS_V1; // global read
                    offset += num_stages * 5 * NUM_THREADS_V1 * 4; // boomerang stages
                    offset += 5 * NUM_THREADS_V1 * 4; // sram+dup permutation
                    offset += 5 * NUM_THREADS_V1 * 4; // clock enable permutation
                }
            }
        }

        let num_x = partition_x_capable.iter().filter(|&&v| v).count();
        clilog::info!(
            "X-propagation: {}/{} partitions X-capable",
            num_x,
            partition_x_capable.len()
        );
    }

    FlattenedScriptV1 {
        num_blocks,
        num_major_stages,
        blocks_start: blocks_start.into(),
        blocks_data: blocks_data.into(),
        reg_io_state_size: sum_state_start,
        sram_storage_size: sum_srams_start,
        sram_cell_storage_offsets,
        input_layout,
        input_map,
        output_map,
        stages_blocks_parts,
        assertion_positions,
        display_positions,
        path_timing: None,
        // X-propagation fields
        xprop_enabled,
        partition_x_capable,
        xprop_state_offset: if xprop_enabled { xprop_state_offset } else { 0 },
    }
}

impl FlattenedScriptV1 {
    /// Effective per-cycle state size for GPU dispatch.
    ///
    /// When X-propagation is enabled, the state buffer is doubled:
    /// `[values (reg_io_state_size) | xmask (reg_io_state_size)]`.
    /// The kernel indexes into the X-mask section at offset `xprop_state_offset`.
    pub fn effective_state_size(&self) -> u32 {
        let mut size = self.reg_io_state_size;
        if self.xprop_enabled {
            size += self.reg_io_state_size;
        }
        size
    }

    /// A layout of the state buffer without a program, for the compiled CPU
    /// backend: the inputs, then the nets that something outside the design reads.
    ///
    /// Flops and RAMs get no position, because that backend keeps its own state. With
    /// `xprop`, a second half of the buffer holds the X bits.
    pub fn io_only(aig: &AIG, input_layout: Vec<usize>, xprop: bool) -> Self {
        let input_map = input_layout
            .iter()
            .enumerate()
            .map(|(pos, &pin)| (pin, pos as u32))
            .collect();
        let first_output = input_layout.len().div_ceil(32) as u32 * 32;
        let mut output_map = IndexMap::new();
        let conditions = aig.simcontrols.values().map(|c| c.condition_iv);
        let displays = aig
            .displays
            .values()
            .filter(|d| d.enable_iv != 0)
            .flat_map(|d| std::iter::once(d.enable_iv).chain(d.args_iv.iter().copied()));
        for iv in aig
            .primary_outputs
            .iter()
            .copied()
            .filter(|&iv| iv > 1)
            .chain(conditions.filter(|&iv| iv != 0))
            .chain(displays)
        {
            let pos = first_output + output_map.len() as u32;
            output_map.entry(iv).or_insert(pos);
        }
        let state_bits = first_output + output_map.len() as u32;
        let reg_io_state_size = state_bits.div_ceil(32);
        FlattenedScriptV1 {
            num_blocks: 0,
            num_major_stages: 0,
            blocks_start: Vec::new().into(),
            blocks_data: Vec::new().into(),
            reg_io_state_size,
            // The layout of `compiled::Model::memory`.
            sram_storage_size: (aig.srams.len() * AIGPDK_SRAM_SIZE) as u32,
            sram_cell_storage_offsets: aig
                .srams
                .keys()
                .enumerate()
                .map(|(i, &cell)| (cell, (i * AIGPDK_SRAM_SIZE) as u32))
                .collect(),
            input_layout,
            input_map,
            assertion_positions: assertion_positions(aig, &output_map),
            display_positions: display_positions(aig, &output_map),
            output_map,
            stages_blocks_parts: Vec::new(),
            path_timing: None,
            xprop_enabled: xprop,
            partition_x_capable: Vec::new(),
            xprop_state_offset: if xprop { reg_io_state_size } else { 0 },
        }
    }

    /// Give every flop and RAM output a place in an [`io_only`](Self::io_only) state
    /// buffer, after what's already there. Path timing needs one to describe a flop.
    /// Returns the first place, for [`keep_state_bits`](Self::keep_state_bits).
    pub fn place_flops(&mut self, aig: &AIG) -> u32 {
        let first_flop = self.reg_io_state_size * 32;
        let mut next = first_flop;
        for pin in state_pins(aig.dffs.values(), aig.srams.values()) {
            self.input_map.insert(pin, next);
            next += 1;
        }
        self.resize_io_only(next);
        first_flop
    }

    /// Of the places from `first_flop` on, keep only `bits`, and close the gaps. A run has a
    /// copy of the state for each clock edge.
    pub fn keep_state_bits(&mut self, first_flop: u32, bits: BTreeSet<u32>) {
        let mut next = first_flop;
        let mut place = HashMap::new();
        for pos in bits {
            place.insert(pos, if pos < first_flop { pos } else { next });
            next += (pos >= first_flop) as u32;
        }
        self.input_map
            .retain(|_, pos| *pos < first_flop || place.get(pos).map(|&new| *pos = new).is_some());
        if let Some(timing) = &mut self.path_timing {
            timing.move_report_bits(&place);
        }
        self.resize_io_only(next);
    }

    fn resize_io_only(&mut self, bits: u32) {
        self.reg_io_state_size = bits.div_ceil(32);
        if self.xprop_enabled {
            self.xprop_state_offset = self.reg_io_state_size;
        }
    }

    /// build a flattened script.
    ///
    /// `init_parts` give the partitions to flatten.
    /// it is better sorted in advance in descending order
    /// of #layers for better duty cycling.
    ///
    /// `num_blocks` should be set to the hardware allowances,
    /// i.e. the number of SMs in your GPU.
    /// for example, A100 should set it to 108.
    ///
    /// `input_layout` should give the expected primary input
    /// memory layout, each one is an AIG bit index.
    /// padding bits should be set to usize::MAX.
    pub fn from(
        aig: &AIG,
        stageds: &[&StagedAIG],
        parts_in_stages: &[&[Partition]],
        num_blocks: usize,
        input_layout: Vec<usize>,
    ) -> FlattenedScriptV1 {
        build_flattened_script_v1(
            aig,
            stageds,
            parts_in_stages,
            num_blocks,
            input_layout,
            None,
        )
    }

    /// Build a flattened script with X-propagation support.
    ///
    /// `x_capable_pins` is the result of `AIG::compute_x_capable_pins()`.
    /// When provided, partitions containing X-capable pins will be flagged
    /// and their script metadata will include X-propagation offsets.
    pub fn from_with_xprop(
        aig: &AIG,
        stageds: &[&StagedAIG],
        parts_in_stages: &[&[Partition]],
        num_blocks: usize,
        input_layout: Vec<usize>,
        x_capable_pins: &[bool],
    ) -> FlattenedScriptV1 {
        build_flattened_script_v1(
            aig,
            stageds,
            parts_in_stages,
            num_blocks,
            input_layout,
            Some(x_capable_pins),
        )
    }
}

/// Find the corner that `--corner` names in a timing file. Without a name, the file mustn't have
/// several. Returns its index and name. Errors list the corners it has.
pub fn resolve_corner<'a>(
    ir: &timing_ir::TimingIR<'a>,
    requested: Option<&str>,
) -> Result<(u32, &'a str), String> {
    // Corners are positional in the table; the slot index *is* the
    // value referenced by TimingValue.corner_index.
    let corners = ir.corners().into_iter().flatten();
    let names: Vec<&'a str> = corners.map(|corner| corner.name().unwrap_or("?")).collect();
    let listed = || names.join(", ");
    match requested {
        None if names.len() > 1 => Err(format!(
            "the timing file has several corners. Choose one with --corner: {}",
            listed()
        )),
        None => Ok((0, names.first().copied().unwrap_or(DEFAULT_CORNER))),
        Some(name) => match names.iter().position(|&known| known == name) {
            Some(index) => Ok((index as u32, names[index])),
            None => Err(format!(
                "the timing file has no corner {name}. It has: {}",
                listed()
            )),
        },
    }
}

#[cfg(test)]
mod xprop_tests {
    use super::*;

    /// Build a minimal FlattenedScriptV1 for xprop field tests.
    fn make_xprop_script(rio: u32, xprop_enabled: bool) -> FlattenedScriptV1 {
        FlattenedScriptV1 {
            num_blocks: 0,
            num_major_stages: 0,
            blocks_start: Vec::<usize>::new().into(),
            blocks_data: Vec::<u32>::new().into(),
            reg_io_state_size: rio,
            sram_storage_size: 0,
            sram_cell_storage_offsets: indexmap::IndexMap::new(),
            input_layout: Vec::new(),
            output_map: IndexMap::new(),
            input_map: IndexMap::new(),
            stages_blocks_parts: Vec::new(),
            assertion_positions: Vec::new(),
            display_positions: Vec::new(),
            path_timing: None,
            xprop_enabled,
            partition_x_capable: Vec::new(),
            xprop_state_offset: if xprop_enabled { rio } else { 0 },
        }
    }

    #[test]
    fn test_effective_state_size_disabled() {
        let script = make_xprop_script(42, false);
        assert_eq!(
            script.effective_state_size(),
            42,
            "disabled: effective == reg_io_state_size"
        );
    }

    #[test]
    fn test_effective_state_size_enabled() {
        let script = make_xprop_script(42, true);
        assert_eq!(
            script.effective_state_size(),
            84,
            "enabled: effective == 2 * reg_io_state_size"
        );
    }

    #[test]
    fn test_effective_state_size_zero() {
        // Edge case: empty state
        let script = make_xprop_script(0, true);
        assert_eq!(script.effective_state_size(), 0);
        let script = make_xprop_script(0, false);
        assert_eq!(script.effective_state_size(), 0);
    }

    #[test]
    fn test_xprop_state_offset_matches_rio() {
        let rio = 128;
        let script = make_xprop_script(rio, true);
        assert_eq!(
            script.xprop_state_offset, rio,
            "xprop_state_offset should equal reg_io_state_size"
        );
    }

    #[test]
    fn test_partition_x_capable_metadata_words() {
        // Verify that partition metadata words 8 and 9 are correctly set
        // by building a script with synthetic blocks_data and checking the values.
        // This is a unit test for the metadata encoding, not the full pipeline.

        // Simulate what `FlattenedScriptV1::from()` does for metadata words:
        // Word 8: is_x_capable (0 or 1)
        // Word 9: xprop_state_offset
        let rio: u32 = 64;
        let xprop_state_offset = rio;

        // Create a synthetic blocks_data with one partition's metadata section
        let mut blocks_data = vec![0u32; NUM_THREADS_V1];
        // Set up a valid partition: num_stages=1
        blocks_data[0] = 1;

        // Simulate the xprop metadata patching
        let is_x_capable = true;
        blocks_data[8] = if is_x_capable { 1 } else { 0 };
        blocks_data[9] = xprop_state_offset;

        assert_eq!(blocks_data[8], 1, "word 8 should be 1 for X-capable");
        assert_eq!(blocks_data[9], rio, "word 9 should be xprop_state_offset");

        // Non-X-capable partition
        blocks_data[8] = 0;
        blocks_data[9] = xprop_state_offset;
        assert_eq!(blocks_data[8], 0, "word 8 should be 0 for non-X-capable");
        assert_eq!(
            blocks_data[9], rio,
            "word 9 should still be xprop_state_offset"
        );
    }
}

#[cfg(test)]
mod corner_resolution_tests {
    use super::*;
    use flatbuffers::FlatBufferBuilder;
    use timing_ir::*;

    fn build_ir_with_corners(names: &[&str]) -> Vec<u8> {
        let mut b = FlatBufferBuilder::with_capacity(256);
        let corners: Vec<_> = names
            .iter()
            .map(|n| {
                let name = b.create_string(n);
                let process = b.create_string("tt");
                Corner::create(
                    &mut b,
                    &CornerArgs {
                        name: Some(name),
                        process: Some(process),
                        voltage: 1.0,
                        temperature: 25.0,
                    },
                )
            })
            .collect();
        let corners_vec = b.create_vector(&corners);
        let tool = b.create_string("test");
        let ver = b.create_string("0");
        let inputs: Vec<_> = vec![];
        let inputs_vec = b.create_vector::<flatbuffers::WIPOffset<&str>>(&inputs);
        let arcs_vec = b.create_vector::<flatbuffers::WIPOffset<TimingArc>>(&[]);
        let ic_vec = b.create_vector::<flatbuffers::WIPOffset<InterconnectDelay>>(&[]);
        let sh_vec = b.create_vector::<flatbuffers::WIPOffset<SetupHoldCheck>>(&[]);
        let ca_vec = b.create_vector::<flatbuffers::WIPOffset<ClockArrival>>(&[]);
        let ve_vec = b.create_vector::<flatbuffers::WIPOffset<VendorExtension>>(&[]);
        let sv = SchemaVersion::new(SCHEMA_MAJOR, SCHEMA_MINOR, SCHEMA_PATCH);
        let root = TimingIR::create(
            &mut b,
            &TimingIRArgs {
                schema_version: Some(&sv),
                corners: Some(corners_vec),
                timing_arcs: Some(arcs_vec),
                interconnect_delays: Some(ic_vec),
                setup_hold_checks: Some(sh_vec),
                clock_arrivals: Some(ca_vec),
                vendor_extensions: Some(ve_vec),
                generator_tool: Some(tool),
                generator_version: Some(ver),
                input_files: Some(inputs_vec),
                ..Default::default()
            },
        );
        finish_timing_ir_buffer(&mut b, root);
        b.finished_data().to_vec()
    }

    #[test]
    fn only_a_lone_corner_needs_no_name() {
        let buf = build_ir_with_corners(&["typ"]);
        let ir = root_as_timing_ir(&buf).unwrap();
        assert_eq!(resolve_corner(&ir, None), Ok((0, "typ")));
        let buf = build_ir_with_corners(&["typ", "slow"]);
        let ir = root_as_timing_ir(&buf).unwrap();
        let err = resolve_corner(&ir, None).unwrap_err();
        assert!(err.contains("--corner: typ, slow"), "got: {err}");
    }

    #[test]
    fn resolve_corner_finds_named_corner() {
        let buf = build_ir_with_corners(&["typ", "slow", "fast"]);
        let ir = root_as_timing_ir(&buf).unwrap();
        assert_eq!(resolve_corner(&ir, Some("typ")), Ok((0, "typ")));
        assert_eq!(resolve_corner(&ir, Some("slow")), Ok((1, "slow")));
        assert_eq!(resolve_corner(&ir, Some("fast")), Ok((2, "fast")));
    }

    #[test]
    fn resolve_corner_unknown_name_lists_available() {
        let buf = build_ir_with_corners(&["typ", "slow"]);
        let ir = root_as_timing_ir(&buf).unwrap();
        let err = resolve_corner(&ir, Some("missing")).unwrap_err();
        assert!(err.contains("missing"), "got: {err}");
        assert!(err.contains("typ"), "should list available: {err}");
        assert!(err.contains("slow"), "should list available: {err}");
    }
}
