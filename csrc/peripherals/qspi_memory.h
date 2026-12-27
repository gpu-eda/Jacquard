// SPDX-License-Identifier: Apache-2.0
//
// QSPI memory model: SPI/QSPI NOR flash and APS6404L-class QSPI PSRAM.
//
// The one source of the QSPI memory state machine (Decision 0023, issue #243).
// It is included by:
//   - csrc/kernel_v1.metal        (Metal: gpu_apply_flash_din, gpu_flash_model_step)
//   - csrc/kernel_v1_impl.cuh     (CUDA and HIP: the same two kernels)
//   - csrc/spiflash_model.cc      (host build behind the Rust `CppSpiFlash`)
//
// The structs are shared with the Rust `#[repr(C)]` mirrors in
// src/sim/cosim/mod.rs. Both sides assert `sizeof` and every field offset, so a
// layout change that isn't made on both sides fails to compile.
//
// Command set (first byte of a transaction, CS# low):
//   0x03  read: 24-bit address, then data, all 1-lane
//   0xEB  quad read: 1-lane command, then 4-lane address + mode + dummy + data.
//         In QPI mode the command is 4-lane too and the dummy phase is
//         `qpi_read_dummy` clocks.
//   0x9F  read ID: CA 7C A7 FF, repeating
//   enter_qpi_cmd (configurable, e.g. 0x35): latch QPI mode, so later command
//         bytes are sampled 4-lane. The latch survives CS#.
//   quad_write_cmd (configurable, e.g. 0x38, writable stores only): 24-bit
//         address, then data stored into the backing memory, all 4-lane.
//   0xAB 0xFF 0x35 0x31 0x50 0x05 0x01 0x06: accepted and ignored.
// Any other command is recorded in `last_error_cmd`.
//
// MISO is driven on the SPI clock's falling edge: bit 1 (d[1]) in 1-lane mode,
// the high nibble of the output byte in 4-lane mode. It holds its value until
// the next falling edge with CS# low.

#ifndef JQ_PERIPHERALS_QSPI_MEMORY_H
#define JQ_PERIPHERALS_QSPI_MEMORY_H

#include "jq_portable.h"
#include "output_cone.h"

// Max QSPI memory instances in one cosim (mirror MAX_QSPI_MEMS in
// src/sim/cosim/mod.rs).
#define MAX_QSPI_MEMS 4

// "No command configured" and "pin not connected" sentinel.
#define JQ_QSPI_NONE 0xFFFFFFFFu

// ── State (persistent across edges) ─────────────────────────────────────────

struct FlashState {
    int32_t bit_count;       // bits received in current byte
    int32_t byte_count;      // bytes in current transaction
    uint32_t data_width;     // 1 (SPI) or 4 (QSPI)
    uint32_t addr;           // 24-bit read/write address
    uint8_t curr_byte;       // byte accumulator
    uint8_t command;         // current command (0x03, 0xEB, etc.)
    uint8_t out_buffer;      // MISO shift register
    uint8_t _pad1;
    uint32_t prev_clk;       // last clk seen by jq_qspi_eval_commit
    uint32_t prev_csn;       // delayed csn: output csn from the previous edge
    uint8_t d_i;             // current MISO output nibble (4 bits)
    uint8_t _pad2[3];
    uint8_t prev_d_out;      // previous MOSI, for the setup delay
    uint8_t _pad3[3];
    uint32_t in_reset;       // 1 = reset active, forces d_i = 0x0F
    uint32_t last_error_cmd; // nonzero if an unknown command was seen
    uint32_t model_prev_csn; // last csn seen by jq_qspi_eval_commit
    uint32_t qpi;            // QPI mode latch: 1 = command bytes are 4-lane
};

// ── Params (constant after setup) ───────────────────────────────────────────

// Per-instance params for gpu_apply_flash_din.
struct FlashDinParams {
    uint32_t d_in_pos[4];         // input-state bit positions for d0..d3
    uint32_t has_flash;           // 0 = skip
    uint32_t xmask_state_offset;  // X-mask word offset (0 = xprop off)
};

struct FlashDinParamsAll {
    uint32_t n_flashes;
    uint32_t _pad[3];
    struct FlashDinParams flashes[MAX_QSPI_MEMS];
};

// Per-instance params for gpu_flash_model_step. The host model uses only the
// QPI/RAM-mode fields and `flash_data_size`.
struct FlashModelParams {
    uint32_t state_size;       // words per state slot
    uint32_t clk_out_pos;      // output-state bit position: flash_clk
    uint32_t csn_out_pos;      // output-state bit position: flash_csn
    uint32_t d_out_pos[4];     // output-state bit positions: d0..d3
    uint32_t flash_data_size;  // this instance's backing-store size in bytes
    uint32_t data_offset;      // byte offset of this instance's store
    // QSPI PSRAM (RAM-mode) config. Zero or JQ_QSPI_NONE for plain flash.
    uint32_t writable;         // 1 = writable store + quad write enabled
    uint32_t enter_qpi_cmd;    // command latching QPI mode
    uint32_t quad_write_cmd;   // command quad-writing the store
    uint32_t qpi_read_dummy;   // dummy SCK cycles for a QPI 0xEB read (e.g. 6)
};

struct FlashModelParamsAll {
    uint32_t n_flashes;
    uint32_t _pad[3];
    struct FlashModelParams flashes[MAX_QSPI_MEMS];
};

// ── Layout (mirrored by const assertions in src/sim/cosim/mod.rs) ───────────

static_assert(sizeof(struct FlashState) == 52, "FlashState size");
static_assert(JQ_OFFSETOF(struct FlashState, bit_count) == 0, "FlashState.bit_count");
static_assert(JQ_OFFSETOF(struct FlashState, byte_count) == 4, "FlashState.byte_count");
static_assert(JQ_OFFSETOF(struct FlashState, data_width) == 8, "FlashState.data_width");
static_assert(JQ_OFFSETOF(struct FlashState, addr) == 12, "FlashState.addr");
static_assert(JQ_OFFSETOF(struct FlashState, curr_byte) == 16, "FlashState.curr_byte");
static_assert(JQ_OFFSETOF(struct FlashState, command) == 17, "FlashState.command");
static_assert(JQ_OFFSETOF(struct FlashState, out_buffer) == 18, "FlashState.out_buffer");
static_assert(JQ_OFFSETOF(struct FlashState, prev_clk) == 20, "FlashState.prev_clk");
static_assert(JQ_OFFSETOF(struct FlashState, prev_csn) == 24, "FlashState.prev_csn");
static_assert(JQ_OFFSETOF(struct FlashState, d_i) == 28, "FlashState.d_i");
static_assert(JQ_OFFSETOF(struct FlashState, prev_d_out) == 32, "FlashState.prev_d_out");
static_assert(JQ_OFFSETOF(struct FlashState, in_reset) == 36, "FlashState.in_reset");
static_assert(JQ_OFFSETOF(struct FlashState, last_error_cmd) == 40, "FlashState.last_error_cmd");
static_assert(JQ_OFFSETOF(struct FlashState, model_prev_csn) == 44, "FlashState.model_prev_csn");
static_assert(JQ_OFFSETOF(struct FlashState, qpi) == 48, "FlashState.qpi");

static_assert(sizeof(struct FlashDinParams) == 24, "FlashDinParams size");
static_assert(JQ_OFFSETOF(struct FlashDinParams, d_in_pos) == 0, "FlashDinParams.d_in_pos");
static_assert(JQ_OFFSETOF(struct FlashDinParams, has_flash) == 16, "FlashDinParams.has_flash");
static_assert(JQ_OFFSETOF(struct FlashDinParams, xmask_state_offset) == 20,
              "FlashDinParams.xmask_state_offset");
static_assert(sizeof(struct FlashDinParamsAll) == 16 + MAX_QSPI_MEMS * 24,
              "FlashDinParamsAll size");
static_assert(JQ_OFFSETOF(struct FlashDinParamsAll, flashes) == 16, "FlashDinParamsAll.flashes");

static_assert(sizeof(struct FlashModelParams) == 52, "FlashModelParams size");
static_assert(JQ_OFFSETOF(struct FlashModelParams, state_size) == 0, "FlashModelParams.state_size");
static_assert(JQ_OFFSETOF(struct FlashModelParams, clk_out_pos) == 4, "FlashModelParams.clk_out_pos");
static_assert(JQ_OFFSETOF(struct FlashModelParams, csn_out_pos) == 8, "FlashModelParams.csn_out_pos");
static_assert(JQ_OFFSETOF(struct FlashModelParams, d_out_pos) == 12, "FlashModelParams.d_out_pos");
static_assert(JQ_OFFSETOF(struct FlashModelParams, flash_data_size) == 28,
              "FlashModelParams.flash_data_size");
static_assert(JQ_OFFSETOF(struct FlashModelParams, data_offset) == 32, "FlashModelParams.data_offset");
static_assert(JQ_OFFSETOF(struct FlashModelParams, writable) == 36, "FlashModelParams.writable");
static_assert(JQ_OFFSETOF(struct FlashModelParams, enter_qpi_cmd) == 40,
              "FlashModelParams.enter_qpi_cmd");
static_assert(JQ_OFFSETOF(struct FlashModelParams, quad_write_cmd) == 44,
              "FlashModelParams.quad_write_cmd");
static_assert(JQ_OFFSETOF(struct FlashModelParams, qpi_read_dummy) == 48,
              "FlashModelParams.qpi_read_dummy");
static_assert(sizeof(struct FlashModelParamsAll) == 16 + MAX_QSPI_MEMS * 52,
              "FlashModelParamsAll size");
static_assert(JQ_OFFSETOF(struct FlashModelParamsAll, flashes) == 16, "FlashModelParamsAll.flashes");

// ── State machine ───────────────────────────────────────────────────────────

// Reset value of one instance's state: deselected, 1-lane, MISO idle high,
// held in reset until the host releases it.
JQ_FN void jq_qspi_init(JQ_THREAD struct FlashState* s) {
    s->bit_count = 0;
    s->byte_count = 0;
    s->data_width = 1u;
    s->addr = 0u;
    s->curr_byte = 0u;
    s->command = 0u;
    s->out_buffer = 0u;
    s->_pad1 = 0u;
    s->prev_clk = 0u;
    s->prev_csn = 1u;
    s->d_i = 0x0Fu;
    s->prev_d_out = 0u;
    for (uint32_t i = 0; i < 3u; i++) {
        s->_pad2[i] = 0u;
        s->_pad3[i] = 0u;
    }
    s->in_reset = 1u;
    s->last_error_cmd = 0u;
    s->model_prev_csn = 1u;
    s->qpi = 0u;
}

// True when `cmd` matches a configured command (JQ_QSPI_NONE never matches).
JQ_FN bool jq_qspi_cmd_is(uint32_t cmd, uint32_t configured) {
    return configured != JQ_QSPI_NONE && cmd == configured;
}

JQ_FN bool jq_qspi_is_quad_write(uint32_t cmd, JQ_CONSTANT const struct FlashModelParams* p) {
    return p->writable != 0u && jq_qspi_cmd_is(cmd, p->quad_write_cmd);
}

// True when the memory decodes `cmd`; anything else lands in last_error_cmd.
JQ_FN bool jq_qspi_command_known(uint32_t cmd, JQ_CONSTANT const struct FlashModelParams* p) {
    return jq_qspi_cmd_is(cmd, p->enter_qpi_cmd) || jq_qspi_is_quad_write(cmd, p)
        || cmd == 0xABu || cmd == 0x03u || cmd == 0x9Fu || cmd == 0xFFu || cmd == 0x35u
        || cmd == 0x31u || cmd == 0x50u || cmd == 0x05u || cmd == 0x01u || cmd == 0x06u
        || cmd == 0xEBu;
}

// Backing-store byte at a 24-bit address; 0xFF past the end of the store.
JQ_FN uint8_t jq_qspi_load(JQ_DEVICE const uint8_t* data, uint32_t size, uint32_t addr) {
    uint32_t idx = addr & 0x00FFFFFFu;
    return idx < size ? data[idx] : (uint8_t)0xFFu;
}

// A byte has just completed: decode the command, accumulate the address, and
// load or store data. `s->byte_count` is the index of the completed byte.
JQ_FN void jq_qspi_process_byte(
    JQ_THREAD struct FlashState* s,
    JQ_CONSTANT const struct FlashModelParams* p,
    JQ_DEVICE uint8_t* data
) {
    const uint32_t size = p->flash_data_size;
    s->out_buffer = 0u;
    if (s->byte_count == 0) {
        s->addr = 0u;
        // In QPI mode even the command byte is 4-lane; else 1-lane.
        s->data_width = (s->qpi != 0u) ? 4u : 1u;
        s->command = s->curr_byte;
        const uint32_t cmd = s->command;
        if (jq_qspi_cmd_is(cmd, p->enter_qpi_cmd)) {
            // Enter-QPI is itself 1-lane; later commands sample 4-lane.
            s->qpi = 1u;
        } else if (jq_qspi_is_quad_write(cmd, p) || cmd == 0xEBu) {
            // Quad write and quad read: address and data phases are 4-lane.
            s->data_width = 4u;
        }
        if (!jq_qspi_command_known(cmd, p)) {
            s->last_error_cmd = cmd;
        }
    } else if (s->command == 0x03u) {
        // Read: 24-bit address in bytes 1..3, data loaded from byte 3 on.
        if (s->byte_count <= 3) {
            s->addr |= ((uint32_t)s->curr_byte << ((3 - s->byte_count) * 8));
        }
        if (s->byte_count >= 3) {
            s->out_buffer = jq_qspi_load(data, size, s->addr);
            s->addr = (s->addr + 1u) & 0x00FFFFFFu;
        }
    } else if (s->command == 0xEBu) {
        // Quad read.
        if (s->byte_count <= 3) {
            s->addr |= ((uint32_t)s->curr_byte << ((3 - s->byte_count) * 8));
        }
        // In QPI mode the transaction is uniform 4-lane: cmd on clocks 0-1,
        // address on 2-7, then qpi_read_dummy dummy clocks, then data.
        // out_buffer is loaded on the clock before the first data clock, so
        // the threshold is 3 + qpi_read_dummy/2 (6 for the APS6404L's 6 dummy
        // clocks). SPI-mode 0xEB keeps its 2 mode + 4 dummy clocks (byte 6).
        const uint32_t data_start = (s->qpi != 0u) ? (3u + (p->qpi_read_dummy >> 1)) : 6u;
        if ((uint32_t)s->byte_count >= data_start) {
            s->out_buffer = jq_qspi_load(data, size, s->addr);
            s->addr = (s->addr + 1u) & 0x00FFFFFFu;
        }
    } else if (jq_qspi_is_quad_write(s->command, p)) {
        // Quad write: 24-bit address in bytes 1..3, then data bytes stored.
        if (s->byte_count <= 3) {
            s->addr |= ((uint32_t)s->curr_byte << ((3 - s->byte_count) * 8));
        }
        if (s->byte_count >= 4) {
            const uint32_t idx = s->addr & 0x00FFFFFFu;
            if (idx < size) {
                data[idx] = s->curr_byte;
            }
            s->addr = (s->addr + 1u) & 0x00FFFFFFu;
        }
    }
    if (s->command == 0x9Fu) {
        // Read ID, from the command byte on.
        const uint8_t flash_id[4] = {0xCAu, 0x7Cu, 0xA7u, 0xFFu};
        s->out_buffer = flash_id[s->byte_count % 4];
    }
}

// One evaluate-and-commit of the memory against its pins: rising CS# ends the
// transaction, a rising clock with CS# low samples MOSI, a falling clock with
// CS# low drives MISO into `d_i`. Edges are detected against `prev_clk` and
// `model_prev_csn`. This is the CXXRTL `agent.step()` granularity of the
// original host model.
JQ_FN void jq_qspi_eval_commit(
    JQ_THREAD struct FlashState* s,
    uint32_t clk,
    uint32_t csn,
    uint8_t d_out,
    JQ_CONSTANT const struct FlashModelParams* p,
    JQ_DEVICE uint8_t* data
) {
    const bool posedge_clk = (clk != 0u) && (s->prev_clk == 0u);
    const bool negedge_clk = (clk == 0u) && (s->prev_clk != 0u);
    const bool posedge_csn = (csn != 0u) && (s->model_prev_csn == 0u);

    if (posedge_csn) {
        s->bit_count = 0;
        s->byte_count = 0;
        // The qpi latch persists across CS#: the next command byte is 4-lane.
        s->data_width = (s->qpi != 0u) ? 4u : 1u;
    } else if (posedge_clk && csn == 0u) {
        if (s->data_width == 4u) {
            s->curr_byte = (uint8_t)((s->curr_byte << 4u) | (d_out & 0xFu));
        } else {
            s->curr_byte = (uint8_t)((s->curr_byte << 1u) | (d_out & 0x1u));
        }
        s->out_buffer = (uint8_t)(s->out_buffer << s->data_width);
        s->bit_count += (int32_t)s->data_width;
        if ((uint32_t)s->bit_count >= 8u) {
            jq_qspi_process_byte(s, p, data);
            ++s->byte_count;
            s->bit_count = 0;
        }
    } else if (negedge_clk && csn == 0u) {
        if (s->data_width == 4u) {
            s->d_i = (uint8_t)((s->out_buffer >> 4u) & 0xFu);
        } else {
            // MISO on d[1] in 1-lane mode.
            s->d_i = (uint8_t)(((s->out_buffer >> 7u) & 0x1u) << 1u);
        }
    }
    s->prev_clk = clk;
    s->model_prev_csn = csn;
}

// One simulation edge, as the cosim sees it: clk, csn and d_out are the
// design's outputs after the edge. The SPI clock, CS# and data flops all move
// on the same system clock edge, so the memory sees the new clock with the
// previous edge's CS# and data (setup delay): evaluate with the delayed CS#
// and delayed data, then with the delayed CS# and current data. In reset the
// model holds MISO high and only tracks the pins.
JQ_FN void jq_qspi_edge_step(
    JQ_THREAD struct FlashState* s,
    uint32_t clk,
    uint32_t csn,
    uint8_t d_out,
    JQ_CONSTANT const struct FlashModelParams* p,
    JQ_DEVICE uint8_t* data
) {
    if (s->in_reset != 0u) {
        s->d_i = 0x0Fu;
        s->prev_clk = clk;
        s->prev_csn = csn;
        s->model_prev_csn = csn;
        s->prev_d_out = d_out;
        return;
    }
    const uint32_t delayed_csn = s->prev_csn;
    jq_qspi_eval_commit(s, clk, delayed_csn, s->prev_d_out, p, data);
    jq_qspi_eval_commit(s, clk, delayed_csn, d_out, p, data);
    s->prev_csn = csn;  // current csn becomes the next edge's delayed csn
    s->prev_d_out = d_out;
}

// ── Buffer-level entry points (the GPU kernels call these) ──────────────────

JQ_FN uint32_t jq_qspi_read_bit(JQ_DEVICE const uint32_t* slot, uint32_t pos) {
    return (slot[pos >> 5] >> (pos & 31u)) & 1u;
}

// Copy a stepped state back to its buffer slot. `in_reset` is owned by the
// host, which writes it between batches, so it is not written back.
JQ_FN void jq_qspi_store(JQ_DEVICE struct FlashState* dst, JQ_THREAD const struct FlashState* src) {
    dst->bit_count = src->bit_count;
    dst->byte_count = src->byte_count;
    dst->data_width = src->data_width;
    dst->addr = src->addr;
    dst->curr_byte = src->curr_byte;
    dst->command = src->command;
    dst->out_buffer = src->out_buffer;
    dst->prev_clk = src->prev_clk;
    dst->prev_csn = src->prev_csn;
    dst->d_i = src->d_i;
    dst->prev_d_out = src->prev_d_out;
    dst->last_error_cmd = src->last_error_cmd;
    dst->model_prev_csn = src->model_prev_csn;
    dst->qpi = src->qpi;
}

// Step every configured memory against the output slot of `states`
// (`states[state_size..2*state_size]`). Each instance owns
// `flash_data[data_offset .. data_offset + flash_data_size]`.
JQ_FN void jq_qspi_model_step_all(
    JQ_DEVICE const uint32_t* states,
    JQ_DEVICE struct FlashState* flash_state,
    JQ_CONSTANT const struct FlashModelParamsAll* params,
    JQ_DEVICE uint8_t* flash_data
) {
    for (uint32_t f = 0; f < params->n_flashes && f < MAX_QSPI_MEMS; f++) {
        JQ_CONSTANT const struct FlashModelParams* fm = &params->flashes[f];
        JQ_DEVICE const uint32_t* out_slot = states + fm->state_size;
        const uint32_t clk = jq_qspi_read_bit(out_slot, fm->clk_out_pos);
        const uint32_t csn = jq_qspi_read_bit(out_slot, fm->csn_out_pos);
        uint8_t d_out = 0u;
        for (uint32_t i = 0; i < 4u; i++) {
            const uint32_t pos = fm->d_out_pos[i];
            if (pos == JQ_QSPI_NONE) continue;
            d_out |= (uint8_t)(jq_qspi_read_bit(out_slot, pos) << i);
        }
        struct FlashState s = flash_state[f];
        jq_qspi_edge_step(&s, clk, csn, d_out, fm, flash_data + fm->data_offset);
        jq_qspi_store(&flash_state[f], &s);
    }
}

// Step every memory for one evaluated edge and the `n_skipped` edges after it,
// which change no flop (Decision 0028). The pins move once, when the logic
// behind them sees the flop values that the evaluated edge wrote.
JQ_FN void jq_qspi_model_step_skipping(
    JQ_DEVICE uint32_t* states,
    JQ_DEVICE struct FlashState* flash_state,
    JQ_CONSTANT const struct FlashModelParamsAll* params,
    JQ_DEVICE uint8_t* flash_data,
    JQ_CONSTANT const uint32_t* cone,
    uint32_t n_skipped
) {
    jq_qspi_model_step_all(states, flash_state, params, flash_data);
    if (n_skipped == 0u) return;
    jq_output_cone_eval(states, cone);
    for (uint32_t i = 0; i < n_skipped; i++) {
        jq_qspi_model_step_all(states, flash_state, params, flash_data);
    }
}

// Drive each selected memory's MISO nibble into the input slot (`states[0..]`),
// clearing the X-mask of the bits it drives. A deselected memory (delayed CS#
// high) is high-Z and drives nothing, so on a shared SIO bus it can't clobber
// the selected one. Mirrors CpuBackend's `apply_flash_din_gated`.
JQ_FN void jq_qspi_apply_din_all(
    JQ_DEVICE uint32_t* states,
    JQ_DEVICE const struct FlashState* flash_state,
    JQ_CONSTANT const struct FlashDinParamsAll* params
) {
    for (uint32_t f = 0; f < params->n_flashes && f < MAX_QSPI_MEMS; f++) {
        JQ_CONSTANT const struct FlashDinParams* fp = &params->flashes[f];
        if (flash_state[f].prev_csn != 0u) continue;
        const uint8_t d_i = flash_state[f].d_i;
        const uint32_t xmask_off = fp->xmask_state_offset;
        for (uint32_t i = 0; i < 4u; i++) {
            const uint32_t pos = fp->d_in_pos[i];
            if (pos == JQ_QSPI_NONE) continue;
            const uint32_t word_idx = pos >> 5;
            const uint32_t bit_mask = 1u << (pos & 31u);
            if ((d_i >> i) & 1u) {
                states[word_idx] |= bit_mask;
            } else {
                states[word_idx] &= ~bit_mask;
            }
            // Driven means known: clear the X-mask (#95).
            if (xmask_off != 0u) {
                states[xmask_off + word_idx] &= ~bit_mask;
            }
        }
    }
}

#endif // JQ_PERIPHERALS_QSPI_MEMORY_H
