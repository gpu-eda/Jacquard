// SPDX-License-Identifier: Apache-2.0
//
// Raster sink: assembles video frames from a design's pixel outputs.
//
// The one source of the raster sink's state machine (Decision 0023), included by
// model_step.h and so by the Metal, CUDA/HIP and host builds.
//
// The sink samples on the rising edge of a pixel strobe. A rising vsync ends the
// frame, a rising hsync ends the line, and the sampled pixel then goes to
// (x, y). Pixels before the first vsync are ignored, because where they belong
// isn't known. Pixels outside max_width x max_height are counted, not stored.
//
// Frames go into a ring of RASTER_SLOTS buffers that the CPU reads between
// batches. A frame with fewer than `min_pixels` is sync noise: it's counted and
// its slot is reused. That bounds how many slots a batch can fill, since a strobe
// can rise at most every other edge; src/sim/cosim/raster_sink.rs checks it.
//
// The structs are shared with the Rust `#[repr(C)]` mirrors in
// src/sim/cosim/raster_sink.rs, and both sides assert the layout.

#ifndef JQ_PERIPHERALS_RASTER_SINK_H
#define JQ_PERIPHERALS_RASTER_SINK_H

#include "jq_portable.h"

#define MAX_RASTER_SINKS 4
#define MAX_RASTER_DATA_BITS 8
#define RASTER_SLOTS 8
#define RASTER_CONST_POS 0xFFFFFFFFu  // a data bit whose value is in data_const

struct RasterFrameHeader {
    uint64_t end_edge;  // edge whose sample ended the frame
    uint32_t width;     // longest line, at most max_width
    uint32_t height;    // lines, at most max_height
    uint32_t pixels;    // pixels stored
    uint32_t dropped;   // pixels outside max_width x max_height
};

struct RasterSinkState {
    uint64_t edge;       // edges seen
    uint32_t prev_strobe;  // these start at 1, so that a level isn't an edge
    uint32_t prev_hsync;
    uint32_t prev_vsync;
    uint32_t synced;     // 1 once a vsync has been seen
    uint32_t x;
    uint32_t y;
    uint32_t width;
    uint32_t pixels;
    uint32_t dropped;
    uint32_t frames;     // frames finished; frame n is in slot n % RASTER_SLOTS
    uint32_t unstable;   // frames discarded for having too few pixels
    uint32_t _pad;
    struct RasterFrameHeader headers[RASTER_SLOTS];
};

struct RasterSinkParams {
    uint32_t state_size;    // words per state slot
    uint32_t strobe_pos;    // output-state bit positions
    uint32_t hsync_pos;
    uint32_t vsync_pos;
    uint32_t hsync_invert;  // 1 = active low
    uint32_t vsync_invert;
    uint32_t n_data;        // bits per pixel
    uint32_t max_width;
    uint32_t max_height;
    uint32_t min_pixels;
    uint32_t pixel_offset;  // byte offset of this sink's slots
    uint32_t data_const;    // the constant data bits, in place
    uint32_t data_pos[MAX_RASTER_DATA_BITS];  // least significant bit first
};

struct RasterSinkParamsAll {
    uint32_t n_sinks;
    uint32_t _pad[3];
    struct RasterSinkParams sinks[MAX_RASTER_SINKS];
};

static_assert(sizeof(struct RasterFrameHeader) == 24, "RasterFrameHeader size");
static_assert(JQ_OFFSETOF(struct RasterFrameHeader, width) == 8, "RasterFrameHeader.width");
static_assert(JQ_OFFSETOF(struct RasterFrameHeader, dropped) == 20, "RasterFrameHeader.dropped");
static_assert(sizeof(struct RasterSinkState) == 56 + RASTER_SLOTS * 24, "RasterSinkState size");
static_assert(JQ_OFFSETOF(struct RasterSinkState, prev_strobe) == 8, "RasterSinkState.prev_strobe");
static_assert(JQ_OFFSETOF(struct RasterSinkState, frames) == 44, "RasterSinkState.frames");
static_assert(JQ_OFFSETOF(struct RasterSinkState, headers) == 56, "RasterSinkState.headers");
static_assert(sizeof(struct RasterSinkParams) == 80, "RasterSinkParams size");
static_assert(JQ_OFFSETOF(struct RasterSinkParams, pixel_offset) == 40,
              "RasterSinkParams.pixel_offset");
static_assert(JQ_OFFSETOF(struct RasterSinkParams, data_pos) == 48, "RasterSinkParams.data_pos");
static_assert(sizeof(struct RasterSinkParamsAll) == 16 + MAX_RASTER_SINKS * 80,
              "RasterSinkParamsAll size");

// End the current line, if it has any pixels. The rest of its row is cleared,
// because the slot still holds an older frame.
JQ_FN void jq_raster_end_line(
    JQ_DEVICE struct RasterSinkState* s,
    JQ_CONSTANT const struct RasterSinkParams* p,
    JQ_DEVICE uint8_t* frame
) {
    if (s->x == 0u) return;
    if (s->y < p->max_height) {
        JQ_DEVICE uint8_t* row = frame + s->y * p->max_width;
        for (uint32_t x = s->x; x < p->max_width; x++) row[x] = 0u;
        const uint32_t width = s->x < p->max_width ? s->x : p->max_width;
        if (width > s->width) s->width = width;
    }
    s->x = 0u;
    s->y += 1u;
}

// Step one sink by one edge, against the output slot of the design state.
JQ_FN void jq_raster_edge_step(
    JQ_DEVICE const uint32_t* out_slot,
    JQ_DEVICE struct RasterSinkState* s,
    JQ_CONSTANT const struct RasterSinkParams* p,
    JQ_DEVICE uint8_t* pixels
) {
    const uint64_t edge = s->edge;
    s->edge = edge + 1u;
    const uint32_t strobe = jq_read_bit(out_slot, p->strobe_pos);
    const uint32_t rising = strobe & ~s->prev_strobe & 1u;
    s->prev_strobe = strobe;
    if (rising == 0u) return;

    const uint32_t hsync = jq_read_bit(out_slot, p->hsync_pos) ^ p->hsync_invert;
    const uint32_t vsync = jq_read_bit(out_slot, p->vsync_pos) ^ p->vsync_invert;
    const uint32_t new_line = hsync & ~s->prev_hsync & 1u;
    const uint32_t new_frame = vsync & ~s->prev_vsync & 1u;
    s->prev_hsync = hsync;
    s->prev_vsync = vsync;

    const uint32_t slot_bytes = p->max_width * p->max_height;
    JQ_DEVICE uint8_t* ring = pixels + p->pixel_offset;
    JQ_DEVICE uint8_t* frame = ring + (s->frames % RASTER_SLOTS) * slot_bytes;
    if (new_frame != 0u) {
        jq_raster_end_line(s, p, frame);
        if (s->pixels >= p->min_pixels) {
            JQ_DEVICE struct RasterFrameHeader* h = &s->headers[s->frames % RASTER_SLOTS];
            h->end_edge = edge;
            h->width = s->width;
            h->height = s->y < p->max_height ? s->y : p->max_height;
            h->pixels = s->pixels;
            h->dropped = s->dropped;
            s->frames += 1u;
            frame = ring + (s->frames % RASTER_SLOTS) * slot_bytes;
        } else if (s->pixels != 0u) {
            s->unstable += 1u;
        }
        s->y = 0u;
        s->width = 0u;
        s->pixels = 0u;
        s->dropped = 0u;
        s->synced = 1u;
    } else if (new_line != 0u) {
        jq_raster_end_line(s, p, frame);
    }
    if (s->synced == 0u) return;

    if (s->x < p->max_width && s->y < p->max_height) {
        uint32_t value = p->data_const;
        for (uint32_t i = 0; i < p->n_data && i < MAX_RASTER_DATA_BITS; i++) {
            if (p->data_pos[i] == RASTER_CONST_POS) continue;
            value |= jq_read_bit(out_slot, p->data_pos[i]) << i;
        }
        frame[s->y * p->max_width + s->x] = (uint8_t)value;
        s->pixels += 1u;
    } else {
        s->dropped += 1u;
    }
    s->x += 1u;
}

JQ_FN void jq_raster_step_all(
    JQ_DEVICE const uint32_t* states,
    JQ_DEVICE struct RasterSinkState* raster_state,
    JQ_CONSTANT const struct RasterSinkParamsAll* params,
    JQ_DEVICE uint8_t* pixels
) {
    for (uint32_t i = 0; i < params->n_sinks && i < MAX_RASTER_SINKS; i++) {
        JQ_CONSTANT const struct RasterSinkParams* p = &params->sinks[i];
        jq_raster_edge_step(states + p->state_size, &raster_state[i], p, pixels);
    }
}

#endif // JQ_PERIPHERALS_RASTER_SINK_H
