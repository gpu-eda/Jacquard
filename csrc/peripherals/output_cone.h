// SPDX-License-Identifier: Apache-2.0
//
// Evaluates the logic behind the output pins that GPU peripheral models read,
// in place of a whole-design pass, on an edge that changes no flop
// (Decision 0028).
//
// It is included by qspi_memory.h, and so by the Metal, CUDA/HIP and host
// builds. The cone buffer is built by src/sim/cosim/edge_skip.rs:
//
//   word 0      n_leaves
//   word 1      n_ands
//   word 2      n_outs
//   word 3      X-mask word offset within a state slot (0 = xprop off)
//   n_leaves    bit position of each leaf in `states`
//   n_ands * 2  the two inputs of each AND gate, in topological order
//   n_outs * 2  the value to write, and its bit position in `states`
//
// A value is named by `index << 1 | invert`. Index 0 is constant 0, then come
// the leaves, then the AND gates. Bit positions cover both state slots: a flop
// is read from the output slot, where the edge before wrote it.
//
// The AND formula and its X-mask must match the partition executor
// (simulate_v1_stage and its CUDA/HIP and CPU counterparts).

#ifndef JQ_PERIPHERALS_OUTPUT_CONE_H
#define JQ_PERIPHERALS_OUTPUT_CONE_H

#include "jq_portable.h"

// Most values (constant, leaves and AND gates) a cone can have. Mirrors
// MAX_CONE_VALUES in src/sim/cosim/edge_skip.rs.
#define JQ_CONE_MAX_VALUES 1024

JQ_FN void jq_output_cone_eval(
    JQ_DEVICE uint32_t* states,
    JQ_CONSTANT const uint32_t* cone
) {
    const uint32_t n_leaves = cone[0];
    const uint32_t n_ands = cone[1];
    const uint32_t n_outs = cone[2];
    const uint32_t xmask = cone[3];
    JQ_CONSTANT const uint32_t* p = cone + 4;

    uint8_t v[JQ_CONE_MAX_VALUES];  // bit 0: value, bit 1: X
    v[0] = 0u;
    uint32_t n = 1u;
    for (uint32_t i = 0; i < n_leaves; i++, p++) {
        const uint32_t word = p[0] >> 5, bit = p[0] & 31u;
        uint32_t val = (states[word] >> bit) & 1u;
        if (xmask != 0u) val |= ((states[word + xmask] >> bit) & 1u) << 1;
        v[n++] = (uint8_t)val;
    }
    for (uint32_t i = 0; i < n_ands; i++, p += 2) {
        const uint32_t a = v[p[0] >> 1] ^ (p[0] & 1u);
        const uint32_t b = v[p[1] >> 1] ^ (p[1] & 1u);
        const uint32_t ax = a >> 1, bx = b >> 1;
        const uint32_t x = (ax | bx) & (a | ax) & (b | bx) & 1u;
        v[n++] = (uint8_t)((a & b & 1u) | (x << 1));
    }
    for (uint32_t i = 0; i < n_outs; i++, p += 2) {
        const uint32_t val = v[p[0] >> 1] ^ (p[0] & 1u);
        const uint32_t word = p[1] >> 5, bit = p[1] & 31u;
        states[word] = (states[word] & ~(1u << bit)) | ((val & 1u) << bit);
        if (xmask != 0u) {
            states[word + xmask] =
                (states[word + xmask] & ~(1u << bit)) | ((val >> 1) << bit);
        }
    }
}

#endif // JQ_PERIPHERALS_OUTPUT_CONE_H
