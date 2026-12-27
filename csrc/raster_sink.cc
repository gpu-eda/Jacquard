// SPDX-License-Identifier: Apache-2.0
// Host build of the raster sink, for the CPU cosim backend.

#include "peripherals/raster_sink.h"

extern "C" void jq_raster_step_all_host(
    const uint32_t* states,
    struct RasterSinkState* raster_state,
    const struct RasterSinkParamsAll* params,
    uint8_t* pixels
) {
    jq_raster_step_all(states, raster_state, params, pixels);
}
