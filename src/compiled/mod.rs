// SPDX-License-Identifier: Apache-2.0
//! CPU backend compiled from the AIG (Decision 0030).
//!
//! - [`plan`] cuts the AIG into chunks of gates and works out what wakes each one.
//!   It knows nothing about machine code.
//! - [`codegen`] turns a plan's chunks into functions with Cranelift.
//! - [`merge`] counts which chunks run, and merges the busy ones.
//! - [`divide`] gives parts of a running design to several models.
//! - [`threads`] runs `sim` with a thread for each part.
//! - [`lanes`] says how a signal and its X fit in one word.
//! - [`model`] holds the state and evaluates one clock edge at a time.
//!
//! A chunk runs only when one of its inputs changed. Flops that share an enable
//! form a clock domain: the enable decides when they commit, and wakes no gates.

pub mod codegen;
mod cores;
mod divide;
pub mod lanes;
pub mod merge;
pub mod model;
pub mod plan;
pub mod threads;

pub use model::Model;

#[cfg(test)]
mod tests;
