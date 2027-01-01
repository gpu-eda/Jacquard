// SPDX-FileCopyrightText: Copyright (c) 2024 NVIDIA CORPORATION & AFFILIATES. All rights reserved.
// SPDX-License-Identifier: Apache-2.0

//! Jacquard — GPU-accelerated RTL logic simulator.
//!
//! Jacquard compiles gate-level netlists into GPU-executable Boolean processor
//! programs and simulates them on CUDA or Metal GPUs, achieving 5–40× speedup
//! over CPU-based RTL simulators.
//!
//! # Pipeline
//!
//! ```text
//! Verilog netlist
//!   → NetlistDB        (netlistdb crate — flat gate-level database)
//!   → AIG              (aig — and-inverter graph with DFFs, SRAMs, clock gates)
//!   → StagedAIG        (staging — pipeline stages for deep circuits)
//!   → Partitions       (repcut + pe — hypergraph partitioning → GPU block mapping)
//!   → FlattenedScript   (flatten — packed GPU instruction stream)
//!   → GPU kernel        (CUDA or Metal — Boolean processor execution)
//! ```
//!
//! # Key modules
//!
//! - [`aigpdk`] — AIGPDK standard cell library interface (AND gates, DFFs, clock gates, SRAMs)
//! - [`sky130`] / [`sky130_pdk`] — SKY130 cell library support with Liberty timing
//! - [`gf180mcu`] / [`gf180mcu_pdk`] — GF180MCU cell library support (7t/9t variants; in progress)
//! - [`pdk`] — PDK-shared types and library detection. The behavioural-model
//!   parsing and AIG-decomposition primitives live in the standalone
//!   `cell_decomp` crate (`crates/cell-decomp`).
//! - [`aig`] — And-inverter graph construction from [`netlistdb::NetlistDB`]
//! - [`liberty_parser`] — Liberty (.lib) file parser for cell timing data
//! - [`staging`] — Splits the AIG into pipeline stages via `--level-split` thresholds
//! - [`repcut`] — Hypergraph partitioning using mt-kahypar
//! - [`pe`] — Partition executor: maps partitions to GPU block resources (Boomerang stages)
//! - [`flatten`] — Generates the final packed GPU execution script ([`flatten::FlattenedScriptV1`])
//! - [`path_timing`] — Arrival times and setup/hold checks, computed before the run
//! - [`event_buffer`] — Events the GPU reports: timing violations, assertions, `$display`
//! - [`testbench`] — Testbench configuration and VCD-driven simulation setup
//! - [`display`] — Display/assertion support infrastructure

#[cfg(feature = "metal")]
#[macro_use]
extern crate objc;

pub mod aigpdk;

pub mod sky130;

pub mod sky130_pdk;

pub mod gf180mcu;

pub mod gf180mcu_pdk;

pub mod pdk;

pub mod cell_library;

pub mod bundled_descriptors;

pub mod aig;

pub mod liberty_parser;

pub mod staging;

pub mod repcut;

pub mod pe;

pub mod flatten;

pub mod event_buffer;

/// Static path delays and per-flop setup and hold checks.
pub mod path_timing;

pub mod timing_report;

pub mod display;

pub mod testbench;

pub mod sim;

pub mod compiled;

pub mod rtl_files;

// ADR 0021: behavioral-RTL on-ramp (`jacquard build`) via embedded YoWASP Yosys.
#[cfg(feature = "synth")]
pub mod synth;
