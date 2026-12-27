/* SPDX-License-Identifier: BSD-2-Clause */
#ifndef SPIFLASH_MODEL_H
#define SPIFLASH_MODEL_H

#include <stdint.h>
#include <stddef.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct SpiFlashModel SpiFlashModel;

// Model state, defined in peripherals/qspi_memory.h (shared with the GPU kernels).
struct FlashState;

// Create a new flash model with given size in bytes
SpiFlashModel* spiflash_new(size_t size_bytes);

// Free the flash model
void spiflash_free(SpiFlashModel* flash);

// Load firmware into flash at given offset
// Returns number of bytes loaded, or -1 on error
int spiflash_load(SpiFlashModel* flash, const uint8_t* data, size_t len, size_t offset);

// Step the simulation
// clk: SPI clock state
// csn: chip select (active low)
// d_o: 4-bit data from controller to flash (MOSI on bit 0 in single mode)
// Returns: 4-bit data from flash to controller (MISO on bit 1 in single mode)
uint8_t spiflash_step(SpiFlashModel* flash, int clk, int csn, uint8_t d_o);

// Step one simulation edge exactly as the GPU gpu_flash_model_step does:
// clk/csn/d_o are the design's outputs after the edge; the model applies the
// setup-delay dual step (delayed CS# and data) and, while in_reset != 0, only
// tracks the pins and holds MISO high. Returns the MISO nibble to drive on the
// next edge. Mixing this with spiflash_step on one model is not meaningful.
uint8_t spiflash_edge_step(SpiFlashModel* flash, int clk, int csn, uint8_t d_o, int in_reset);

// Copy out the model state (layout: struct FlashState in peripherals/qspi_memory.h).
void spiflash_get_state(const SpiFlashModel* flash, struct FlashState* out);

// Enable/disable verbose debug output
void spiflash_set_verbose(SpiFlashModel* flash, int verbose);

// Configure QPI and QSPI PSRAM (RAM) mode, matching the APS6404L-class cocotb
// reference qspi_psram_model.py:
//   * enter_qpi_cmd (e.g. 0x35): latch QPI mode so all subsequent command
//     bytes are sampled 4-lane. Honoured whether or not the store is
//     writable, since read-only QPI NOR flash enters QPI too. Pass -1 to
//     disable.
//   * quad_write_cmd (e.g. 0x38): after a 24-bit address, sample data 4-lane
//     and store into the backing memory. Only honoured when writable != 0.
//     Pass -1 to disable.
//   * qpi_read_dummy: dummy SCK cycles inserted after the address of a 0xEB
//     quad read while in QPI mode (e.g. 6). Ignored when qpi is not latched.
// Calling this with writable != 0 also zero-fills the backing store (RAM power
// on), matching the cocotb model's `bytearray(size)` init; call spiflash_load
// afterwards to preload. When writable == 0 the model is byte-identical to the
// original SPI-flash behaviour.
void spiflash_set_ram_mode(SpiFlashModel* flash, int writable,
                           int enter_qpi_cmd, int quad_write_cmd,
                           unsigned qpi_read_dummy);

// Read back a byte from the backing store (for test introspection).
uint8_t spiflash_peek(SpiFlashModel* flash, size_t addr);

// Get the current command being processed
uint8_t spiflash_get_command(SpiFlashModel* flash);

// Get the byte count in current transaction
uint32_t spiflash_get_byte_count(SpiFlashModel* flash);

// Debug: get step count
uint32_t spiflash_get_step_count(SpiFlashModel* flash);

// Debug: get posedge count
uint32_t spiflash_get_posedge_count(SpiFlashModel* flash);

// Debug: get negedge count
uint32_t spiflash_get_negedge_count(SpiFlashModel* flash);

// ── Checkpoint support (Decision 0024) ──────────────────────────────────────
// The model's dynamic state, excluding the backing store and the RAM-mode
// configuration (which comes from the config on restore). `sn` is not saved:
// eval() overwrites it from `s` before reading it.
typedef struct SpiFlashSnapshot {
    int32_t bit_count;
    int32_t byte_count;
    uint32_t data_width;
    uint32_t addr;
    uint32_t qpi;
    uint8_t curr_byte;
    uint8_t command;
    uint8_t out_buffer;
    uint8_t p_clk_o;
    uint8_t p_csn_o;
    uint8_t p_d_o;
    uint8_t p_d_i;
    uint8_t prev_clk_o;
    uint8_t prev_csn_o;
    uint8_t _pad[3];
    uint32_t posedge_count;
    uint32_t negedge_count;
    uint32_t step_count;
} SpiFlashSnapshot;

// Copy the model's dynamic state into `out`.
void spiflash_save(const SpiFlashModel* flash, SpiFlashSnapshot* out);

// Overwrite the model's dynamic state from `in`.
void spiflash_restore(SpiFlashModel* flash, const SpiFlashSnapshot* in);

// Backing-store length in bytes, and a pointer to it (valid until the model
// is freed). Used to save and restore the store's contents.
size_t spiflash_data_len(const SpiFlashModel* flash);
uint8_t* spiflash_data(SpiFlashModel* flash);

#ifdef __cplusplus
}
#endif

#endif // SPIFLASH_MODEL_H
