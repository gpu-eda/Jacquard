// SPDX-License-Identifier: Apache-2.0
//! Builds the variants of the Metal kernels that a run needs.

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
    pipeline(device, library, "simulate_v1_stage", &[(0, xprop)])
}

/// The `gpu_between_edges` pipeline, with only the peripheral code that the run
/// uses. Unused code made it slower than the kernels it replaces (Decision 0026).
pub fn between_edges_pipeline(
    device: &Device,
    library: &Library,
    has_io_step: bool,
    has_raster: bool,
) -> ComputePipelineState {
    // HAS_IO_STEP and HAS_RASTER in csrc/kernel_v1.metal.
    let constants = [(1, has_io_step), (2, has_raster)];
    pipeline(device, library, "gpu_between_edges", &constants)
}

/// The pipeline for the kernel `name`, with its function constants, by index.
pub fn pipeline(
    device: &Device,
    library: &Library,
    name: &str,
    constants: &[(u64, bool)],
) -> ComputePipelineState {
    let values = FunctionConstantValues::new();
    for (index, value) in constants {
        values.set_constant_value_at_index((&raw const *value).cast(), MTLDataType::Bool, *index);
    }
    let function = library
        .get_function(name, Some(values))
        .unwrap_or_else(|e| panic!("Failed to get kernel {name}: {e}"));
    device
        .new_compute_pipeline_state_with_function(&function)
        .unwrap_or_else(|e| panic!("Failed to create the {name} pipeline: {e}"))
}
