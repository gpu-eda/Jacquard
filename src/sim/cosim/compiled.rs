// SPDX-License-Identifier: Apache-2.0
//! Cosim on the compiled CPU backend (Decision 0030).
//!
//! The flops and RAMs live in [`Model`], so the state here holds only the design's
//! inputs and the nets that something outside it reads. It needs no edge skipping:
//! an edge that changes nothing wakes no logic.

use super::host_peripherals::HostPeripherals;
use super::{
    checkpoint, preload_sram, run_cosim_generic, BitOp, BusTraceLane, CosimBackend, CosimOpts,
    CosimResult, EdgeSkipPlan, EdgeSkipping, FlashDebug, GpioMapping, RasterBuffers,
    RasterSinkState, MAX_RASTER_SINKS,
};
use crate::aig::AIG;
use crate::compiled::Model;
use crate::flatten::FlattenedScriptV1;
use crate::sim::models::bus_trace::RawBeat;
use crate::sim::setup::LoadedDesign;
use crate::testbench::TestbenchConfig;
use netlistdb::NetlistDB;
use std::cell::UnsafeCell;

/// Run cosim on `design`, which must come from
/// [`load_design_io_only`](crate::sim::setup::load_design_io_only).
pub fn run_cosim_compiled(
    design: &mut LoadedDesign,
    config: &TestbenchConfig,
    mut opts: CosimOpts,
) -> CosimResult {
    opts.edge_skipping = EdgeSkipping::Off;
    run_cosim_generic::<CompiledBackend>(design, config, &opts)
}

/// What a batch changes.
struct Run {
    model: Model,
    /// `[input | output]`, `state_size` words each.
    state: Vec<u32>,
    peripherals: HostPeripherals,
    /// Each edge's state in the last batch, if something reads it.
    snapshots: Option<Vec<Vec<u32>>>,
}

struct CompiledBackend {
    /// `run_edges` takes `&self`, because GPU memory is shared. Batches run one at
    /// a time, and nothing else holds a borrow while one runs.
    run: UnsafeCell<Run>,
    schedule: Vec<Vec<BitOp>>,
    gcd_ps: u64,
    state_size: usize,
    input_words: usize,
}

impl CompiledBackend {
    fn run(&self) -> &Run {
        // SAFETY: see the field.
        unsafe { &*self.run.get() }
    }
}

impl CosimBackend for CompiledBackend {
    fn new(
        aig: &AIG,
        netlistdb: &NetlistDB,
        script: &FlattenedScriptV1,
        config: &TestbenchConfig,
        gpio_map: &GpioMapping,
        uart_configs: &[(String, usize, usize, u32)],
        sched_ticks_per_sys_clk_cycle: u64,
        state_size: usize,
        _num_blocks: usize,
        _num_major_stages: usize,
    ) -> (Self, Vec<BusTraceLane>) {
        assert!(
            !script.xprop_enabled && script.path_timing.is_none(),
            "the compiled backend has no X-propagation or timing"
        );
        let mut model = Model::new(aig, script);
        assert_eq!(model.memory().len(), script.sram_storage_size as usize);
        preload_sram(config, script, model.memory_mut(), None);
        let (peripherals, bus_lanes) = HostPeripherals::new(
            aig,
            netlistdb,
            script,
            config,
            gpio_map,
            uart_configs,
            sched_ticks_per_sys_clk_cycle,
        );
        let backend = CompiledBackend {
            run: UnsafeCell::new(Run {
                model,
                state: vec![0; 2 * state_size],
                peripherals,
                snapshots: None,
            }),
            schedule: Vec::new(),
            gcd_ps: 0,
            state_size,
            input_words: script.input_layout.len().div_ceil(32),
        };
        (backend, bus_lanes)
    }

    fn init_schedule(
        &mut self,
        per_edge_ops: Vec<Vec<BitOp>>,
        _state_size: u32,
        _xmask_state_offset: u32,
        gcd_ps: u64,
    ) {
        self.schedule = per_edge_ops;
        self.gcd_ps = gcd_ps;
    }

    fn set_edge_skip_plan(&mut self, _plan: EdgeSkipPlan) {
        unreachable!("run_cosim_compiled turns edge skipping off")
    }

    fn run_edges(&self, batch: usize, schedule_offset: usize) -> u64 {
        // SAFETY: see the field.
        let Run {
            model,
            state,
            peripherals,
            snapshots,
        } = unsafe { &mut *self.run.get() };
        if let Some(snapshots) = snapshots {
            snapshots.clear();
        }
        for edge in schedule_offset..schedule_offset + batch {
            // Every input that isn't driven on this edge is low, as on the GPU.
            state[..self.input_words].fill(0);
            for op in &self.schedule[edge % self.schedule.len()] {
                let word = &mut state[(op.position >> 5) as usize];
                let bit = 1 << (op.position & 31);
                *word = if op.value != 0 {
                    *word | bit
                } else {
                    *word & !bit
                };
            }
            peripherals.apply_flash_din(state, 0);
            let (inputs, outputs) = state.split_at_mut(self.state_size);
            model.step(inputs);
            model.write_outputs(outputs);
            peripherals.step_models(state, self.state_size);
            peripherals.step_io(state, self.state_size);
            if let Some(snapshots) = snapshots {
                snapshots.push(state.clone());
            }
        }
        0
    }

    fn wait(&self, _token: u64) {}

    fn backend_name(&self) -> &'static str {
        "compiled"
    }

    fn set_raster_sinks(&mut self, buffers: RasterBuffers) {
        self.run.get_mut().peripherals.raster = buffers;
    }
    fn raster_state(&self) -> [RasterSinkState; MAX_RASTER_SINKS] {
        self.run().peripherals.raster.state
    }
    fn raster_pixels(&self) -> &[u8] {
        &self.run().peripherals.raster.pixels
    }
    fn traces_wishbone(&self) -> bool {
        false
    }

    fn edge_ops_mut(&mut self, edge_idx: usize) -> &mut [BitOp] {
        &mut self.schedule[edge_idx]
    }
    fn edge_ops(&self, edge_idx: usize) -> &[BitOp] {
        &self.schedule[edge_idx]
    }
    fn edges_per_period(&self) -> usize {
        self.schedule.len()
    }
    fn gcd_ps(&self) -> u64 {
        self.gcd_ps
    }

    fn state(&self) -> &[u32] {
        &self.run().state
    }
    fn state_mut(&mut self) -> &mut [u32] {
        &mut self.run.get_mut().state
    }
    fn sram(&self) -> &[u32] {
        self.run().model.memory()
    }
    fn sram_mut(&mut self) -> &mut [u32] {
        self.run.get_mut().model.memory_mut()
    }
    fn sram_xmask(&self) -> &[u32] {
        &[]
    }
    fn sram_xmask_mut(&mut self) -> &mut [u32] {
        &mut []
    }

    fn enable_vcd_ring(&mut self) {
        self.run.get_mut().snapshots = Some(Vec::new());
    }
    fn vcd_snapshot(&self, edge_in_batch: usize) -> &[u32] {
        let snapshots = self.run().snapshots.as_ref();
        &snapshots.expect("vcd_snapshot called without enable_vcd_ring")[edge_in_batch]
    }

    fn flash_set_in_reset(&mut self, in_reset: bool) {
        self.run.get_mut().peripherals.in_reset = in_reset;
    }
    fn flash_d_i(&self) -> u8 {
        self.run().peripherals.flash_d_i()
    }
    fn flash_debug_snapshot(&self) -> FlashDebug {
        self.run().peripherals.flash_debug_snapshot()
    }
    fn drain_uart_tx(&mut self) -> Vec<(usize, u8)> {
        std::mem::take(&mut self.run.get_mut().peripherals.uart_decoded)
    }
    fn drain_bus_beats(&mut self) -> Vec<RawBeat> {
        std::mem::take(&mut self.run.get_mut().peripherals.bus_beats)
    }

    fn save_checkpoint(&self, _blobs: &mut checkpoint::BlobMap) {
        unreachable!("the CLI refuses checkpoints on this backend")
    }
    fn restore_checkpoint(
        &mut self,
        _blobs: &checkpoint::BlobMap,
    ) -> Result<(), checkpoint::CheckpointError> {
        Err(checkpoint::CheckpointError::Unsupported(
            "the compiled CPU backend can't restore a checkpoint".to_string(),
        ))
    }
}
