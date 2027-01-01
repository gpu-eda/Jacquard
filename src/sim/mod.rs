// SPDX-FileCopyrightText: Copyright (c) 2024 NVIDIA CORPORATION & AFFILIATES. All rights reserved.
// SPDX-License-Identifier: Apache-2.0
//! Shared simulation infrastructure for GPU simulation binaries.
//!
//! This module provides common code used by the `jacquard sim` and `jacquard cosim`
//! subcommands:
//!
//! - [`cpu_reference`] — CPU-side block simulator for validation
//! - [`vcd_io`] — VCD input parsing and output writing utilities
//! - [`setup`] — Design loading pipeline (netlist → AIG → script)

#[cfg(any(feature = "hip", test))]
pub mod amd_idle;
pub mod clocking;
pub mod cosim;
pub mod cpu_reference;
pub mod direct_outputs;
pub mod input_stim;
#[cfg(feature = "metal")]
pub mod metal_kernel;
pub mod models;
pub mod run_params;
pub mod setup;
pub mod sram_dump;
pub mod sram_preload;
pub mod state_events;
pub mod timing_ir_loader;
pub mod trace_signals;
pub mod vcd_io;
pub mod violations;
pub mod x_sources;
