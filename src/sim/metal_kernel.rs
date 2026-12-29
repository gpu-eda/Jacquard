// SPDX-License-Identifier: Apache-2.0
//! Builds the variant of the Metal simulation kernel that a run needs.

use crate::flatten::FlattenedScriptV1;
use metal::{ComputePipelineState, Device, FunctionConstantValues, Library, MTLDataType};

/// The `simulate_v1_stage` pipeline for `script`, with the X-propagation work
/// compiled in only if the run uses it (Decision 0029).
///
/// CUDA and HIP make the same choice in their launchers, with `SELECT_KERNEL`.
pub fn simulate_stage_pipeline(
    device: &Device,
    library: &Library,
    script: &FlattenedScriptV1,
) -> ComputePipelineState {
    let xprop = script.xprop_enabled;
    clilog::debug!("Simulation kernel: xprop={xprop}");

    // XPROP in csrc/kernel_v1.metal has index 0.
    let constants = FunctionConstantValues::new();
    constants.set_constant_value_at_index((&raw const xprop).cast(), MTLDataType::Bool, 0);
    let function = library
        .get_function("simulate_v1_stage", Some(constants))
        .expect("Failed to get kernel function");
    device
        .new_compute_pipeline_state_with_function(&function)
        .expect("Failed to create pipeline state")
}
