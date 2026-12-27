/* SPDX-License-Identifier: BSD-2-Clause */
// Host build of the QSPI memory model behind the Rust `CppSpiFlash`.
//
// The state machine itself is csrc/peripherals/qspi_memory.h, the same source
// the Metal and CUDA/HIP kernels run (Decision 0023). This file only owns the
// backing store and the host-side diagnostics (edge counters, verbose log).

#include "spiflash_model.h"
#include "peripherals/qspi_memory.h"

#include <algorithm>
#include <cstdio>
#include <cstring>
#include <vector>

struct SpiFlashModel {
    FlashState s;
    FlashModelParams p;
    std::vector<uint8_t> data;

    // Debug counters
    uint32_t posedge_count = 0;
    uint32_t negedge_count = 0;
    uint32_t step_count = 0;
    bool verbose = false;

    explicit SpiFlashModel(size_t size) : data(size, 0xFF) {
        jq_qspi_init(&s);
        // The host model starts out of reset: spiflash_step has no reset input,
        // and spiflash_edge_step takes the reset line on every call.
        s.in_reset = 0;
        std::memset(&p, 0, sizeof(p));
        p.flash_data_size = (uint32_t)size;
        p.enter_qpi_cmd = JQ_QSPI_NONE;
        p.quad_write_cmd = JQ_QSPI_NONE;
    }

    // Diagnostics around one spiflash_step: edge counters, and with verbose
    // on, deselects, completed bytes and unknown commands.
    void observe(uint32_t clk, uint32_t csn, const FlashState& before) {
        if (clk && !before.prev_clk) posedge_count++;
        if (!clk && before.prev_clk) negedge_count++;
        if (!verbose) return;
        if (csn && !before.model_prev_csn) {
            fprintf(stderr,
                    "flash: CSN HIGH (deselect), cmd=0x%02x, bytes=%d, addr=0x%06x, posedges=%u\n",
                    before.command, before.byte_count, before.addr, posedge_count);
        }
        if (s.byte_count != before.byte_count + 1) return;
        if (before.byte_count == 0 && !jq_qspi_command_known(s.command, &p)) {
            fprintf(stderr, "flash: unknown command %02x\n", s.command);
        }
        if (s.byte_count <= 20 || s.byte_count % 100 == 0) {
            fprintf(stderr, "  -> byte complete #%d: cmd=0x%02x, addr=0x%06x, out_buf=0x%02x\n",
                    s.byte_count, s.command, s.addr, s.out_buffer);
        }
    }

    uint8_t step(uint32_t clk, uint32_t csn, uint8_t d_o) {
        step_count++;
        const FlashState before = s;
        jq_qspi_eval_commit(&s, clk, csn, d_o, &p, data.data());
        observe(clk, csn, before);
        return s.d_i;
    }
};

extern "C" {

SpiFlashModel* spiflash_new(size_t size_bytes) {
    if (size_bytes > 0xFFFFFFFFull) return nullptr;
    return new SpiFlashModel(size_bytes);
}

void spiflash_free(SpiFlashModel* flash) {
    delete flash;
}

int spiflash_load(SpiFlashModel* flash, const uint8_t* data, size_t len, size_t offset) {
    if (!flash || !data) return -1;
    if (offset >= flash->data.size()) return -1;

    size_t to_copy = len;
    if (offset + len > flash->data.size()) {
        to_copy = flash->data.size() - offset;
    }

    std::memcpy(flash->data.data() + offset, data, to_copy);
    return static_cast<int>(to_copy);
}

uint8_t spiflash_step(SpiFlashModel* flash, int clk, int csn, uint8_t d_o) {
    if (!flash) return 0;
    return flash->step(clk != 0, csn != 0, d_o);
}

uint8_t spiflash_edge_step(SpiFlashModel* flash, int clk, int csn, uint8_t d_o, int in_reset) {
    if (!flash) return 0;
    flash->step_count++;
    flash->s.in_reset = (in_reset != 0) ? 1u : 0u;
    jq_qspi_edge_step(&flash->s, clk != 0, csn != 0, d_o, &flash->p, flash->data.data());
    return flash->s.d_i;
}

void spiflash_get_state(const SpiFlashModel* flash, FlashState* out) {
    if (!flash || !out) return;
    *out = flash->s;
}

void spiflash_set_verbose(SpiFlashModel* flash, int verbose) {
    if (flash) flash->verbose = (verbose != 0);
}

void spiflash_set_ram_mode(SpiFlashModel* flash, int writable,
                           int enter_qpi_cmd, int quad_write_cmd,
                           unsigned qpi_read_dummy) {
    if (!flash) return;
    flash->p.writable = (writable != 0) ? 1u : 0u;
    flash->p.enter_qpi_cmd = (enter_qpi_cmd >= 0) ? (uint32_t)enter_qpi_cmd : JQ_QSPI_NONE;
    flash->p.quad_write_cmd = (quad_write_cmd >= 0) ? (uint32_t)quad_write_cmd : JQ_QSPI_NONE;
    flash->p.qpi_read_dummy = qpi_read_dummy;
    if (flash->p.writable) {
        // RAM power-on: zero-fill the store (cocotb `bytearray(size)`), matching
        // the GPU RAM-mode zero init. spiflash_load may overlay a preload after.
        std::fill(flash->data.begin(), flash->data.end(), (uint8_t)0x00);
    }
}

uint8_t spiflash_peek(SpiFlashModel* flash, size_t addr) {
    if (!flash || addr >= flash->data.size()) return 0;
    return flash->data[addr];
}

uint8_t spiflash_get_command(SpiFlashModel* flash) {
    if (!flash) return 0;
    return flash->s.command;
}

uint32_t spiflash_get_byte_count(SpiFlashModel* flash) {
    if (!flash) return 0;
    return flash->s.byte_count;
}

uint32_t spiflash_get_step_count(SpiFlashModel* flash) {
    if (!flash) return 0;
    return flash->step_count;
}

uint32_t spiflash_get_posedge_count(SpiFlashModel* flash) {
    if (!flash) return 0;
    return flash->posedge_count;
}

uint32_t spiflash_get_negedge_count(SpiFlashModel* flash) {
    if (!flash) return 0;
    return flash->negedge_count;
}

static_assert(sizeof(SpiFlashSnapshot) == 44,
              "SpiFlashSnapshot layout must match testbench.rs");

void spiflash_save(const SpiFlashModel* flash, SpiFlashSnapshot* out) {
    if (!flash || !out) return;
    std::memset(out, 0, sizeof(*out));
    out->bit_count = flash->s.bit_count;
    out->byte_count = flash->s.byte_count;
    out->data_width = flash->s.data_width;
    out->addr = flash->s.addr;
    out->qpi = flash->s.qpi;
    out->curr_byte = flash->s.curr_byte;
    out->command = flash->s.command;
    out->out_buffer = flash->s.out_buffer;
    out->p_clk_o = flash->p_clk_o ? 1 : 0;
    out->p_csn_o = flash->p_csn_o ? 1 : 0;
    out->p_d_o = flash->p_d_o;
    out->p_d_i = flash->p_d_i;
    out->prev_clk_o = flash->prev_clk_o ? 1 : 0;
    out->prev_csn_o = flash->prev_csn_o ? 1 : 0;
    out->posedge_count = flash->posedge_count;
    out->negedge_count = flash->negedge_count;
    out->step_count = flash->step_count;
}

void spiflash_restore(SpiFlashModel* flash, const SpiFlashSnapshot* in) {
    if (!flash || !in) return;
    flash->s.bit_count = in->bit_count;
    flash->s.byte_count = in->byte_count;
    flash->s.data_width = in->data_width;
    flash->s.addr = in->addr;
    flash->s.qpi = in->qpi;
    flash->s.curr_byte = in->curr_byte;
    flash->s.command = in->command;
    flash->s.out_buffer = in->out_buffer;
    flash->sn = flash->s;
    flash->p_clk_o = in->p_clk_o != 0;
    flash->p_csn_o = in->p_csn_o != 0;
    flash->p_d_o = in->p_d_o;
    flash->p_d_i = in->p_d_i;
    flash->prev_clk_o = in->prev_clk_o != 0;
    flash->prev_csn_o = in->prev_csn_o != 0;
    flash->posedge_count = in->posedge_count;
    flash->negedge_count = in->negedge_count;
    flash->step_count = in->step_count;
}

size_t spiflash_data_len(const SpiFlashModel* flash) {
    if (!flash) return 0;
    return flash->data.size();
}

uint8_t* spiflash_data(SpiFlashModel* flash) {
    if (!flash) return nullptr;
    return flash->data.data();
}

}
