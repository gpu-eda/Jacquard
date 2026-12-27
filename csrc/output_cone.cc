// SPDX-License-Identifier: Apache-2.0
// Host build of the output-cone evaluator, for the CPU cosim backend.

#include "peripherals/output_cone.h"

extern "C" void jq_output_cone_eval_host(uint32_t* states, const uint32_t* cone) {
    jq_output_cone_eval(states, cone);
}

extern "C" uint32_t jq_output_cone_max_values(void) { return JQ_CONE_MAX_VALUES; }
