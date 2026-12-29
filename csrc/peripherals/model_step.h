// SPDX-License-Identifier: Apache-2.0
//
// One dispatch that steps every GPU model which can follow skipped edges: the
// QSPI memories and the raster sinks. Used by the `gpu_model_step` kernel on
// Metal, CUDA and HIP. The CPU backend runs the same steps from Rust.

#ifndef JQ_PERIPHERALS_MODEL_STEP_H
#define JQ_PERIPHERALS_MODEL_STEP_H

#include "output_cone.h"
#include "qspi_memory.h"
#include "raster_sink.h"

// Step the models for one evaluated edge and the `n_skipped` edges after it,
// which change no flop (Decision 0028). The pins move once, when the logic
// behind them sees the flop values that the evaluated edge wrote. `has_raster` is
// false if no raster sink is configured: a compile-time false removes its code.
JQ_FN void jq_model_step(
    JQ_DEVICE uint32_t* states,
    JQ_DEVICE struct FlashState* flash_state,
    JQ_CONSTANT const struct FlashModelParamsAll* flash_params,
    JQ_DEVICE uint8_t* flash_data,
    JQ_CONSTANT const uint32_t* cone,
    uint32_t n_skipped,
    JQ_DEVICE struct RasterSinkState* raster_state,
    JQ_CONSTANT const struct RasterSinkParamsAll* raster_params,
    JQ_DEVICE uint8_t* raster_pixels,
    bool has_raster
) {
    for (uint32_t i = 0; i <= n_skipped; i++) {
        if (i == 1u) jq_output_cone_eval(states, cone);
        jq_qspi_model_step_all(states, flash_state, flash_params, flash_data);
        if (has_raster) jq_raster_step_all(states, raster_state, raster_params, raster_pixels);
    }
}

#endif // JQ_PERIPHERALS_MODEL_STEP_H
