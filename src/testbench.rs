// SPDX-FileCopyrightText: Copyright (c) 2024 NVIDIA CORPORATION & AFFILIATES. All rights reserved.
// SPDX-License-Identifier: Apache-2.0
//! Shared testbench infrastructure for timing and GPU simulation.
//!
//! Contains testbench configuration, SPI flash model (FFI), UART decoder,
//! and watchlist types used by `gpu_sim`.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::File;
use std::os::raw::c_int;
use std::path::Path;

// ── FFI bindings to the host build of the QSPI memory model ──────────────────
//
// `csrc/spiflash_model.cc` wraps `csrc/peripherals/qspi_memory.h`, the state
// machine the GPU kernels run (Decision 0023).

pub mod spiflash_ffi {
    use std::os::raw::c_int;

    #[repr(C)]
    pub struct SpiFlashModel {
        _private: [u8; 0],
    }

    extern "C" {
        pub fn spiflash_new(size_bytes: usize) -> *mut SpiFlashModel;
        pub fn spiflash_free(flash: *mut SpiFlashModel);
        pub fn spiflash_load(
            flash: *mut SpiFlashModel,
            data: *const u8,
            len: usize,
            offset: usize,
        ) -> c_int;
        pub fn spiflash_step(flash: *mut SpiFlashModel, clk: c_int, csn: c_int, d_o: u8) -> u8;
        pub fn spiflash_edge_step(
            flash: *mut SpiFlashModel,
            clk: c_int,
            csn: c_int,
            d_o: u8,
            in_reset: c_int,
        ) -> u8;
        pub(crate) fn spiflash_get_state(
            flash: *const SpiFlashModel,
            out: *mut crate::sim::cosim::FlashState,
        );
        pub fn spiflash_set_ram_mode(
            flash: *mut SpiFlashModel,
            writable: c_int,
            enter_qpi_cmd: c_int,
            quad_write_cmd: c_int,
            qpi_read_dummy: u32,
        );
        pub fn spiflash_peek(flash: *mut SpiFlashModel, addr: usize) -> u8;
        pub fn spiflash_get_command(flash: *mut SpiFlashModel) -> u8;
        pub fn spiflash_get_byte_count(flash: *mut SpiFlashModel) -> u32;
        pub fn spiflash_get_step_count(flash: *mut SpiFlashModel) -> u32;
        pub fn spiflash_get_posedge_count(flash: *mut SpiFlashModel) -> u32;
        pub fn spiflash_get_negedge_count(flash: *mut SpiFlashModel) -> u32;
        pub fn spiflash_set_verbose(flash: *mut SpiFlashModel, verbose: c_int);
        pub(crate) fn spiflash_set_state(
            flash: *mut SpiFlashModel,
            state: *const crate::sim::cosim::FlashState,
        );
        pub fn spiflash_data_len(flash: *const SpiFlashModel) -> usize;
        pub fn spiflash_data(flash: *mut SpiFlashModel) -> *mut u8;
    }
}

// ── Safe wrapper around the C++ SPI flash model ──────────────────────────────

/// Safe wrapper around the C++ SPI flash model.
pub struct CppSpiFlash {
    ptr: *mut spiflash_ffi::SpiFlashModel,
}

impl CppSpiFlash {
    pub fn new(size_bytes: usize) -> Self {
        let ptr = unsafe { spiflash_ffi::spiflash_new(size_bytes) };
        assert!(!ptr.is_null(), "Failed to create SPI flash model");
        Self { ptr }
    }

    pub fn load_firmware(&mut self, path: &Path, offset: usize) -> std::io::Result<usize> {
        use std::io::Read;
        let mut file = File::open(path)?;
        let mut data = Vec::new();
        file.read_to_end(&mut data)?;
        self.load_bytes(&data, offset)
    }

    /// Copy `data` into the backing store at `offset`, truncated at the end of
    /// the store. Returns the number of bytes copied.
    pub fn load_bytes(&mut self, data: &[u8], offset: usize) -> std::io::Result<usize> {
        let result =
            unsafe { spiflash_ffi::spiflash_load(self.ptr, data.as_ptr(), data.len(), offset) };
        if result < 0 {
            Err(std::io::Error::other("Failed to load firmware into flash"))
        } else {
            Ok(result as usize)
        }
    }

    /// One evaluate-and-commit against the pins, with no setup delay. Returns
    /// the MISO nibble (`d[1]` in 1-lane mode, `d[3:0]` in 4-lane mode).
    pub fn step(&mut self, clk: bool, csn: bool, d_o: u8) -> u8 {
        unsafe {
            spiflash_ffi::spiflash_step(
                self.ptr,
                if clk { 1 } else { 0 },
                if csn { 1 } else { 0 },
                d_o,
            )
        }
    }

    /// One cosim edge, exactly as the GPU `gpu_model_step` steps it: the
    /// setup-delay dual step on the design's post-edge outputs, and in reset
    /// only pin tracking with MISO held high. Returns the MISO nibble to drive
    /// on the next edge. Don't mix with [`Self::step`] on one model.
    pub fn edge_step(&mut self, clk: bool, csn: bool, d_o: u8, in_reset: bool) -> u8 {
        unsafe {
            spiflash_ffi::spiflash_edge_step(
                self.ptr,
                c_int::from(clk),
                c_int::from(csn),
                d_o,
                c_int::from(in_reset),
            )
        }
    }

    /// Copy of the model's state, in the layout the GPU kernels share.
    pub(crate) fn state(&self) -> crate::sim::cosim::FlashState {
        let mut out = std::mem::MaybeUninit::<crate::sim::cosim::FlashState>::uninit();
        // SAFETY: `spiflash_get_state` writes a whole `FlashState` (layout
        // asserted on both sides of the FFI) through a non-null pointer.
        unsafe {
            spiflash_ffi::spiflash_get_state(self.ptr, out.as_mut_ptr());
            out.assume_init()
        }
    }

    #[allow(dead_code)]
    pub fn get_command(&self) -> u8 {
        unsafe { spiflash_ffi::spiflash_get_command(self.ptr) }
    }

    #[allow(dead_code)]
    pub fn get_byte_count(&self) -> u32 {
        unsafe { spiflash_ffi::spiflash_get_byte_count(self.ptr) }
    }

    #[allow(dead_code)]
    pub fn get_step_count(&self) -> u32 {
        unsafe { spiflash_ffi::spiflash_get_step_count(self.ptr) }
    }

    #[allow(dead_code)]
    pub fn get_posedge_count(&self) -> u32 {
        unsafe { spiflash_ffi::spiflash_get_posedge_count(self.ptr) }
    }

    #[allow(dead_code)]
    pub fn get_negedge_count(&self) -> u32 {
        unsafe { spiflash_ffi::spiflash_get_negedge_count(self.ptr) }
    }

    pub fn set_verbose(&mut self, verbose: bool) {
        unsafe { spiflash_ffi::spiflash_set_verbose(self.ptr, if verbose { 1 } else { 0 }) }
    }

    /// Apply a memory's QPI and RAM-mode config (see `spiflash_set_ram_mode`
    /// in `csrc/spiflash_model.h`). A writable store is zero-filled, so call
    /// `load_firmware` afterwards to preload.
    pub fn configure(&mut self, cfg: &QspiMemoryConfig) {
        unsafe {
            spiflash_ffi::spiflash_set_ram_mode(
                self.ptr,
                if cfg.writable { 1 } else { 0 },
                cfg.enter_qpi_cmd.map(|c| c as i32).unwrap_or(-1),
                cfg.quad_write_cmd.map(|c| c as i32).unwrap_or(-1),
                cfg.qpi_read_dummy(),
            )
        }
    }

    /// Overwrite the model's state (checkpoint restore).
    pub(crate) fn set_state(&mut self, state: &crate::sim::cosim::FlashState) {
        // SAFETY: both pointers are valid, and the layout is asserted on both
        // sides of the FFI.
        unsafe { spiflash_ffi::spiflash_set_state(self.ptr, state) }
    }

    /// The backing store (firmware or RAM contents).
    pub fn data(&self) -> &[u8] {
        unsafe {
            let len = spiflash_ffi::spiflash_data_len(self.ptr);
            if len == 0 {
                return &[];
            }
            std::slice::from_raw_parts(spiflash_ffi::spiflash_data(self.ptr), len)
        }
    }

    /// Mutable view of the backing store (checkpoint restore).
    pub fn data_mut(&mut self) -> &mut [u8] {
        unsafe {
            let len = spiflash_ffi::spiflash_data_len(self.ptr);
            if len == 0 {
                return &mut [];
            }
            std::slice::from_raw_parts_mut(spiflash_ffi::spiflash_data(self.ptr), len)
        }
    }

    /// Read back a byte from the backing store (test introspection).
    #[allow(dead_code)]
    pub fn peek(&self, addr: usize) -> u8 {
        unsafe { spiflash_ffi::spiflash_peek(self.ptr, addr) }
    }
}

impl Drop for CppSpiFlash {
    fn drop(&mut self) {
        unsafe { spiflash_ffi::spiflash_free(self.ptr) };
    }
}

// Make CppSpiFlash safe to send between threads (the C++ model has no global state)
unsafe impl Send for CppSpiFlash {}

// ── Peripheral Monitor Types (GPU↔CPU callback interface) ────────────────────

/// Describes a GPIO output to watch for edges on the GPU side.
/// Used to build the MonitorConfig array passed to the `state_prep_monitored` kernel.
pub struct PeripheralMonitor {
    pub name: String,
    /// State bit positions to watch for edges.
    pub watch_positions: Vec<u32>,
    /// Edge type per position: 0 = any, 1 = rising, 2 = falling.
    pub edge_type: u32,
}

/// GPU-side monitor descriptor (must match Metal `MonitorConfig` struct).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MonitorConfig {
    pub position: u32,  // bit position in state buffer to monitor
    pub edge_type: u32, // 0 = any edge, 1 = rising, 2 = falling
}

/// GPU↔CPU peripheral callback control block (must match Metal `PeripheralControl` struct).
/// Lives in shared memory; GPU writes callback request, CPU reads and responds.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct PeripheralControl {
    // GPU → CPU
    pub needs_callback: u32,
    pub monitor_id: u32,
    pub tick_number: u32,
    pub _pad: u32,
    // GPU → CPU: output snapshot
    pub flash_clk: u32,
    pub flash_csn: u32,
    pub flash_d_out: u32,
    // CPU → GPU: response
    pub flash_d_in: u32,
    // Tracked previous output values for edge detection (max 16 monitors)
    pub prev_values: [u32; 16],
    // Autonomous mode fields
    pub autonomous_break_tick: u32, // tick offset where monitor first fired (0 = none, 1-indexed)
    pub autonomous_ticks_completed: u32, // counter incremented per autonomous tick
}

// ── Clock domain configuration ───────────────────────────────────────────────

/// Configuration for a single clock domain.
///
/// When multiple clocks are specified, the simulator schedules edges
/// independently for each domain based on their period and phase offset.
#[derive(Debug, Clone, Deserialize)]
pub struct ClockConfig {
    /// GPIO index driving this clock. `None` for a derived clock (see `net`),
    /// which is generated on-die rather than driven from a top-level pin.
    #[serde(default)]
    pub gpio: Option<usize>,
    /// Clock period in picoseconds (e.g. 40000 for 25MHz). Optional for a
    /// derived clock, where it is computed as `parent.period_ps × divide_by`.
    #[serde(default)]
    pub period_ps: Option<u64>,
    /// Phase offset in picoseconds from time zero (default: 0).
    #[serde(default)]
    pub phase_offset_ps: u64,
    /// Human-readable name for this clock domain (optional).
    pub name: Option<String>,
    /// Maximum edge jitter in picoseconds (uniform distribution
    /// [-jitter_ps, +jitter_ps]). Default 0 = no jitter. See ADR 0012.
    #[serde(default)]
    pub jitter_ps: u64,

    // ── Derived (on-die divided) clock (gpu-eda/Jacquard#185) ────────────────
    /// Internal net name of an on-die divided clock (e.g. a ÷2 toggle-DFF
    /// divider's `Q`). It's optional for a clock that a flop drives, which the netlist
    /// shows (Decision 0037). When set, this is a *derived* clock, like STA's
    /// `create_generated_clock`. If a flop drives the net, directly or through
    /// clock buffers, the clock's edges come from that flop, and `phase_offset_ps`
    /// and `jitter_ps` can't be set (Decision 0027). Otherwise the scheduler drives
    /// it as a commensurable division of `derived_from`, and warns that its phase
    /// may not match the design's.
    #[serde(default)]
    pub net: Option<String>,
    /// Name of the parent clock this derived clock divides (must match another
    /// entry's `name`). Required iff `net` is set.
    #[serde(default)]
    pub derived_from: Option<String>,
    /// Integer division ratio from the parent (e.g. 2 for ÷2). Required iff
    /// `net` is set.
    #[serde(default)]
    pub divide_by: Option<u32>,
    /// What the timing file's SDC says about this clock, if this entry differs from it on
    /// purpose (Decision 0037). The run stops if the SDC no longer says it.
    #[serde(default)]
    pub overrides_sdc: Option<OverridesSdc>,
}

/// The part of an SDC that a clock of the config overrides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverridesSdc {
    /// `"missing"`: the SDC doesn't define the clock.
    Missing,
    /// `{ "period_ps": N }`: the SDC gives it this period.
    #[serde(untagged)]
    Period { period_ps: u64 },
}

impl ClockConfig {
    /// The period of a clock that isn't derived. `clocking::settle` makes sure that it has one.
    pub fn period_ps(&self) -> u64 {
        self.period_ps
            .expect("`clocking::settle` finds each clock's period")
    }

    /// True if this is a derived (on-die divided) clock declared by net name.
    pub fn is_derived(&self) -> bool {
        self.net.is_some()
    }
}

// ── Testbench configuration (loaded from JSON) ──────────────────────────────

/// Testbench configuration loaded from JSON.
#[derive(Debug, Clone, Deserialize)]
pub struct TestbenchConfig {
    pub netlist_path: Option<String>,
    pub liberty_path: Option<String>,
    pub clock_gpio: usize,
    pub reset_gpio: usize,
    pub reset_active_high: bool,
    pub reset_cycles: usize,
    pub num_cycles: usize,
    /// Clock period in picoseconds (e.g. 40000 for 25MHz). Used for UART baud rate calculation.
    pub clock_period_ps: Option<u64>,
    /// From `--override-sdc-period`, for a config without a `clocks` list.
    #[serde(skip)]
    pub overrides_sdc: Option<OverridesSdc>,
    /// Legacy singular QSPI flash peripheral. Superseded by [`Self::qspi_memory`]
    /// (ADR 0013 plural-peripheral convention). Kept so existing
    /// `sim_config.json` files with a single `"flash": { … }` object still parse;
    /// folded into `effective_qspi_memory()` as a 1-element vec.
    #[serde(default)]
    pub flash: Option<QspiMemoryConfig>,
    /// Plural QSPI memory peripherals (flash / PSRAM). Each entry owns its own
    /// pins and backing store. See ADR 0013 and `effective_qspi_memory()`.
    #[serde(default)]
    pub qspi_memory: Vec<QspiMemoryConfig>,
    pub uart: Option<UartConfig>,
    #[serde(default)]
    pub uarts: Vec<UartConfig>,
    #[serde(default)]
    pub gpios: Vec<GpioConfig>,
    /// JTAG replay peripheral. When present together with a CLI
    /// `--jtag-replay <PATH>`, cosim drives the configured pins
    /// from the recorded remote_bitbang byte stream.
    #[serde(default)]
    pub jtag: Option<JtagConfig>,
    pub sram_init: Option<SramInitConfig>,
    /// Register value-injection (`$deposit` at tick 0). See [`RegInitEntry`]
    /// and issue #108. The register sibling of `sram_init`: clears power-up X
    /// on chosen registers (e.g. unreset CDC launch flops) so X-aware cosim of
    /// debug-loaded firmware can proceed (#102). Empty when absent.
    #[serde(default)]
    pub reg_init: Vec<RegInitEntry>,
    pub output_events: Option<String>,
    pub events_reference: Option<String>,
    /// Path to an `input.json` file containing a list of stimulus
    /// commands (chipflow schema: `wait` / `action` / `stop`). Drives
    /// inputs in response to firmware output events; without it, only
    /// constant inputs are applied. See `sim::input_stim` for details.
    pub input_commands: Option<String>,
    /// Timing simulation configuration for post-layout SDF back-annotation.
    pub timing: Option<TimingSimConfig>,
    /// Maps GPIO indices to actual port names in the netlist.
    /// Required for designs that don't use gpio_in[N]/gpio_out[N] naming
    /// (e.g. ChipFlow designs with io$signal$i / io$signal$o naming).
    pub port_mapping: Option<PortMapping>,
    /// Constant input values: GPIO index → value (0 or 1).
    /// These are driven every tick on both clock edges.
    #[serde(default)]
    pub constant_inputs: HashMap<String, u8>,
    /// Constant port values: port name → value (0 or 1).
    /// For non-GPIO input ports (e.g. resetb_h, por_l) that need
    /// to be driven to a fixed value every tick.
    #[serde(default)]
    pub constant_ports: HashMap<String, u8>,
    /// Multi-clock domain configuration.
    /// When set, overrides `clock_gpio` / `clock_period_ps` for scheduling.
    /// Each entry defines an independent clock domain with its own period and phase.
    #[serde(default)]
    pub clocks: Option<Vec<ClockConfig>>,
    /// Config-driven AHB/APB bus transaction tracing. Each entry names a
    /// bus interface in the design; cosim observes its pins on the GPU and
    /// decodes transactions on the CPU. See `src/sim/models/bus_trace.rs`
    /// and ADR 0013.
    #[serde(default)]
    pub bus_traces: Vec<BusTraceConfig>,
    /// Live signal-streaming taps (observe-only). Each samples a bundle of
    /// design output nets per triggered edge and streams packed bytes out a
    /// UNIX socket. See `src/sim/cosim/signal_stream.rs`.
    #[serde(default)]
    pub signal_streams: Vec<SignalStreamConfig>,
    /// Video outputs to assemble into frames on the GPU. See
    /// `docs/raster-sinks.md`.
    #[serde(default)]
    pub raster_sinks: Vec<RasterSinkConfig>,
}

impl TestbenchConfig {
    /// The period of the design's main clock, which times the reset, the UARTs and, without a
    /// `clocks` list, the clock itself.
    ///
    /// Panics if nothing gives it, which `clocking::settle` rules out.
    pub fn system_clock_period_ps(&self) -> u64 {
        self.given_clock_period_ps()
            .expect("`clocking::settle` finds the main clock's period")
    }

    /// As [`Self::system_clock_period_ps`], or `None` if the config doesn't say.
    fn given_clock_period_ps(&self) -> Option<u64> {
        let first_clock = || self.clocks.as_ref()?[self.first_input_clock()?].period_ps;
        self.top_level_clock_period_ps().or_else(first_clock)
    }

    fn top_level_clock_period_ps(&self) -> Option<u64> {
        self.clock_period_ps
            .or_else(|| self.timing.as_ref().map(|t| t.clock_period_ps))
    }

    /// The first clock of the `clocks` list that comes from outside.
    fn first_input_clock(&self) -> Option<usize> {
        self.clocks.as_ref()?.iter().position(|c| !c.is_derived())
    }

    /// Use `period_ps` as the main clock's period, instead of the SDC's `overrides_ps` if
    /// that's given. A `clocks` list has its own periods, so one of them has to be the same,
    /// or the first clock mustn't have one. If it's another clock's, the main one keeps its own,
    /// or still has none.
    pub fn set_clock_period(
        &mut self,
        period_ps: u64,
        overrides_ps: Option<u64>,
    ) -> Result<(), String> {
        let overrides_sdc = overrides_ps.map(|period_ps| OverridesSdc::Period { period_ps });
        let first_input = self.first_input_clock();
        if let Some(clocks) = &mut self.clocks {
            let same = clocks.iter().position(|c| c.period_ps == Some(period_ps));
            let index = same
                .or(first_input.filter(|&i| clocks[i].period_ps.is_none()))
                .ok_or_else(|| format!("no clock in `clocks` has a period of {period_ps} ps"))?;
            let clock = &mut clocks[index];
            clock.period_ps = Some(period_ps);
            clock.overrides_sdc = overrides_sdc.or(clock.overrides_sdc);
            if first_input != Some(index) {
                return Ok(());
            }
        }
        self.overrides_sdc = overrides_sdc;
        self.clock_period_ps = Some(period_ps);
        Ok(())
    }

    /// Fill in the period of clock `index` of [`Self::effective_clocks`].
    pub fn fill_clock_period(&mut self, index: usize, period_ps: u64) {
        match &mut self.clocks {
            Some(clocks) => clocks[index].period_ps = Some(period_ps),
            None => self.clock_period_ps = Some(period_ps),
        }
    }

    /// Return the effective clock configurations.
    ///
    /// If `clocks` is set, returns it. Its first clock from outside takes the top-level
    /// period if it has none of its own. Otherwise synthesizes a
    /// single-clock entry from the legacy `clock_gpio` + `clock_period_ps` fields.
    /// This ensures full backward compatibility with existing single-clock configs.
    pub fn effective_clocks(&self) -> Vec<ClockConfig> {
        if let Some(ref clocks) = self.clocks {
            let mut clocks = clocks.clone();
            if let Some(first) = self.first_input_clock() {
                let period_ps = &mut clocks[first].period_ps;
                *period_ps = period_ps.or(self.top_level_clock_period_ps());
            }
            clocks
        } else {
            vec![ClockConfig {
                gpio: Some(self.clock_gpio),
                period_ps: self.given_clock_period_ps(),
                phase_offset_ps: 0,
                name: Some("sys_clk".to_string()),
                jitter_ps: 0,
                net: None,
                derived_from: None,
                divide_by: None,
                overrides_sdc: self.overrides_sdc,
            }]
        }
    }

    /// Return the effective UART configurations (ADR 0013).
    ///
    /// Merges legacy singular `uart` (prepended) with the plural `uarts`
    /// list, mirroring the `effective_clocks()` pattern.
    pub fn effective_uarts(&self) -> Vec<UartConfig> {
        let mut out = self.uarts.clone();
        if let Some(ref u) = self.uart {
            out.insert(0, u.clone());
        }
        out
    }

    /// Return the effective QSPI memory configurations (ADR 0013).
    ///
    /// Merges the legacy singular `flash` (prepended, so it is instance 0) with
    /// the plural `qspi_memory` list, mirroring `effective_uarts()`. This is the
    /// single surface every backend consumes: every backend steps each entry
    /// independently, up to `MAX_QSPI_MEMS` (4) instances. Instances may share
    /// one SCK/SIO bus with distinct CS (see ADR 0013's 2026-07-09 amendment).
    pub fn effective_qspi_memory(&self) -> Vec<QspiMemoryConfig> {
        let mut out = self.qspi_memory.clone();
        if let Some(ref f) = self.flash {
            out.insert(0, f.clone());
        }
        out
    }

    /// Return the configured bus traces (ADR 0013).
    ///
    /// There is no legacy singular form — `bus_traces` is new — so this
    /// just borrows the plural list. Named for symmetry with
    /// `effective_uarts()` / `effective_clocks()` so call sites stay
    /// uniform across peripherals.
    pub fn effective_bus_traces(&self) -> &[BusTraceConfig] {
        &self.bus_traces
    }

    /// The nets of the clocks that the design divides from others. The AIG has to know them
    /// (see `AIG::derived_clocks`).
    pub fn derived_clock_nets(&self) -> Vec<String> {
        let clocks = self.effective_clocks().into_iter();
        clocks.filter_map(|clock| clock.net).collect()
    }

    /// Every net that a bus trace, signal stream or raster sink reads. They have
    /// to be registered as observable before partitioning, so that they get
    /// output-state slots.
    pub fn observed_nets(&self) -> Vec<String> {
        let mut nets: Vec<String> = (self.bus_traces.iter())
            .flat_map(crate::sim::models::bus_trace::observed_net_names)
            .collect();
        for tap in &self.signal_streams {
            nets.extend(tap.signals.iter().cloned());
            if let StreamTrigger::Strobe(net) = &tap.trigger {
                nets.push(net.clone());
            }
        }
        for sink in &self.raster_sinks {
            nets.extend(sink.nets().cloned());
        }
        nets
    }

    /// Return the configured signal-streaming taps. No legacy singular form;
    /// named for symmetry with the other `effective_*` accessors.
    pub fn effective_signal_streams(&self) -> &[SignalStreamConfig] {
        &self.signal_streams
    }
}

/// Configuration for post-layout timing simulation.
///
/// The delays come from the command line: `--timing-ir`, or `--sdf` with
/// `--liberty` and `--sdc`.
#[derive(Debug, Clone, Deserialize)]
pub struct TimingSimConfig {
    /// Clock period in picoseconds for timing checks.
    pub clock_period_ps: u64,
    /// Maximum number of timing violations before stopping simulation.
    pub max_violations_before_stop: Option<usize>,
}

/// Maps GPIO indices to netlist port names for designs with non-standard naming.
///
/// Keys are GPIO index strings ("0", "1", etc.), values are port names
/// as they appear in the netlist (matching `dbg_fmt_pin()` output).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct PortMapping {
    /// GPIO index → input port name (external signals entering the design)
    #[serde(default)]
    pub inputs: HashMap<String, String>,
    /// GPIO index → output port name (signals driven by the design)
    #[serde(default)]
    pub outputs: HashMap<String, String>,
}

/// Configuration for a single QSPI memory peripheral (flash or PSRAM).
///
/// Formerly `FlashConfig` / the singular `flash` key. Renamed to reflect that
/// the peripheral is a QSPI *memory* (read-only flash today; writable PSRAM is
/// PR #159) and made plural via [`TestbenchConfig::qspi_memory`] (ADR 0013's
/// plural-peripheral convention). Each instance owns its own pins and backing
/// store, so a design can wire two independent memories.
///
/// Back-compat: the legacy `"flash": { … }` object still deserialises into this
/// struct (via [`TestbenchConfig::flash`]) and is folded into
/// `effective_qspi_memory()` as a 1-element vec. All the RAM-mode fields default
/// to the original read-only SPI-flash behaviour, so a legacy config behaves
/// byte-identically.
#[derive(Debug, Clone, Deserialize)]
pub struct QspiMemoryConfig {
    /// Optional human-readable name for logs/diagnostics.
    #[serde(default)]
    pub name: Option<String>,
    pub clk_gpio: usize,
    pub csn_gpio: usize,
    pub d0_gpio: usize,
    /// Firmware/preload image. Optional: a writable PSRAM may start from a
    /// zeroed store, so a config without firmware is valid.
    #[serde(default)]
    pub firmware: Option<String>,
    /// Byte offset in the backing store at which `firmware` is loaded.
    #[serde(default)]
    pub firmware_offset: usize,
    /// Backing-store size in bytes. Defaults to the historical 16 MiB flash
    /// buffer when unset (see [`QspiMemoryConfig::backing_size_bytes`]).
    #[serde(default)]
    pub size_bytes: Option<usize>,

    // ── QPI and QSPI PSRAM (RAM-mode) extensions ─────────────────────────────
    // All default to plain read-only SPI flash: not writable, no QPI.
    /// Treat the peripheral as a writable APS6404L-class QSPI PSRAM.
    #[serde(default)]
    pub writable: bool,
    /// Command byte that latches QPI mode (e.g. `0x35`, or `0x38` on QPI NOR
    /// flash). Honoured whether or not the memory is `writable`.
    #[serde(default)]
    pub enter_qpi_cmd: Option<u8>,
    /// Command byte that quad-writes the backing store (e.g. `0x38`). Only
    /// honoured when `writable`.
    #[serde(default)]
    pub quad_write_cmd: Option<u8>,
    /// Dummy SCK cycles after the address of a QPI read. See
    /// [`QspiMemoryConfig::qpi_read_dummy`] for the default.
    #[serde(default)]
    pub read_dummy_cycles: Option<u32>,
}

/// Historical default backing-store size (16 MiB) for a QSPI memory whose
/// `size_bytes` is unset. Matches the flash buffer the GPU kernels allocate.
pub const DEFAULT_QSPI_SIZE_BYTES: usize = 16 * 1024 * 1024;

impl QspiMemoryConfig {
    /// Dummy SCK cycles for a QPI `0xEB` read: `read_dummy_cycles`, else the
    /// APS6404L value (6). The models only read it once QPI is latched.
    pub fn qpi_read_dummy(&self) -> u32 {
        self.read_dummy_cycles.unwrap_or(6)
    }

    /// Backing-store size in bytes: the configured `size_bytes` or the
    /// historical 16 MiB flash default.
    pub fn backing_size_bytes(&self) -> usize {
        self.size_bytes.unwrap_or(DEFAULT_QSPI_SIZE_BYTES)
    }
}

/// Backwards-compatible alias: the config type used to be `FlashConfig`.
pub type FlashConfig = QspiMemoryConfig;

#[derive(Debug, Clone, Deserialize)]
pub struct UartConfig {
    #[serde(default)]
    pub name: Option<String>,
    pub tx_gpio: usize,
    pub rx_gpio: usize,
    pub baud_rate: u32,
    /// Override for GPU UART decoder cycles_per_bit.
    /// If not set, defaults to 2 * (clock_hz / baud_rate).
    /// The 2x factor is empirically required for Amaranth-generated UART designs
    /// (root cause not yet fully understood).
    pub cycles_per_bit: Option<u32>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GpioConfig {
    pub name: String,
    pub pins: Vec<usize>,
}

/// JTAG replay peripheral configuration.
///
/// Pin mappings only — the byte source is supplied at the CLI via
/// `--jtag-replay <PATH>` (recorded stream) or `--jtag-server <PORT>`
/// (live `remote_bitbang` socket). See `src/sim/models/jtag.rs` and
/// [discussion #77](https://github.com/ChipFlow/Jacquard/discussions/77).
#[derive(Debug, Clone, Deserialize)]
pub struct JtagConfig {
    pub tck_gpio: usize,
    pub tms_gpio: usize,
    pub tdi_gpio: usize,
    /// Optional TRST pin. TAPs that use TMS-only reset
    /// (five-cycle `TMS=1`) leave this unset.
    #[serde(default)]
    pub trst_gpio: Option<usize>,
    /// Polarity of the design's TRST input. Defaults to active-low,
    /// matching the dominant RV32-Debug TAP convention.
    #[serde(default = "default_true")]
    pub trst_active_low: bool,
    /// Optional TDO *output* pin. Unlike the other three, TDO is a
    /// design output the model reads back: the interactive
    /// `--jtag-server` path samples it on each `R` (read-TDO) command
    /// and writes the ASCII bit to the connected `remote_bitbang`
    /// client. The replay path ignores it (`R` is counted, never
    /// answered), so it stays optional.
    #[serde(default)]
    pub tdo_gpio: Option<usize>,
}

fn default_true() -> bool {
    true
}

// ── Bus transaction tracing configuration ───────────────────────────────────

/// Bus protocol selector for [`BusTraceConfig`]. APB3 is implemented;
/// AHB-Lite / AHB5 are planned follow-ups (see
/// `docs/plans/bus-transaction-tracing.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BusProtocol {
    Apb3,
    AhbLite,
    Ahb5,
}

/// Configuration for tracing one bus interface's transactions.
///
/// Pin nets are derived as `{prefix}{pin}` for each protocol pin (e.g.
/// `psel`, `penable`, `paddr`), with multi-bit pins expanded per bit.
/// Designs whose pins don't follow that convention can remap individual
/// logical pins via `signals` (logical pin name → explicit net name).
#[derive(Debug, Clone, Deserialize)]
pub struct BusTraceConfig {
    /// Human-readable bus name, used to label transactions in CSV/VCD output.
    pub name: String,
    /// Bus protocol to decode.
    pub protocol: BusProtocol,
    /// Hierarchical net-name prefix; standard pin names are appended.
    pub prefix: String,
    /// Address width in bits (default 32).
    #[serde(default = "default_bus_addr_bits")]
    pub addr_bits: usize,
    /// Data width in bits (default 32).
    #[serde(default = "default_bus_data_bits")]
    pub data_bits: usize,
    /// Per-pin net-name overrides: logical pin (e.g. `"psel"`) → explicit
    /// net name. Overrides the default `{prefix}{pin}` derivation.
    #[serde(default)]
    pub signals: HashMap<String, String>,
}

/// Default APB/AHB address and data width when a `BusTraceConfig` omits
/// `addr_bits` / `data_bits`.
const DEFAULT_BUS_WIDTH: usize = 32;

fn default_bus_addr_bits() -> usize {
    DEFAULT_BUS_WIDTH
}

fn default_bus_data_bits() -> usize {
    DEFAULT_BUS_WIDTH
}

/// A live signal-streaming tap (observe-only). Samples a bundle of design
/// output nets per triggered edge and streams packed bytes out a
/// UNIX-domain socket to an external renderer (first use: a live C64 video
/// debug view). See `src/sim/cosim/signal_stream.rs` and
/// `docs/architecture/decisions/spikes/video-streaming-tap.md`.
#[derive(Debug, Clone, Deserialize)]
pub struct SignalStreamConfig {
    /// Name, used in logs.
    pub name: String,
    /// UNIX-domain socket path. Cosim listens; a renderer connects.
    pub socket: String,
    /// Ordered output net names to sample. Packed LSB-first: `signals[0]`
    /// → bit 0 of byte 0, etc. Bit order in the stream is this list's order.
    pub signals: Vec<String>,
    /// When to emit a sample. Defaults to every scheduler edge.
    #[serde(default)]
    pub trigger: StreamTrigger,
}

/// A video output whose frames cosim assembles (observe-only). Every net is
/// sampled on the rising edge of `strobe`. See `docs/raster-sinks.md`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RasterSinkConfig {
    /// Name, used in logs and in the frame log.
    pub name: String,
    /// Net that rises once per pixel.
    pub strobe: String,
    /// Net that goes active once per line.
    pub hsync: String,
    /// Net that goes active once per frame.
    pub vsync: String,
    #[serde(default)]
    pub hsync_active_low: bool,
    #[serde(default)]
    pub vsync_active_low: bool,
    /// The pixel's bits, least significant first. At most 8.
    pub data: Vec<String>,
    /// Most pixels per line and lines per frame, blanking included. Anything
    /// beyond is counted and dropped.
    pub max_width: u32,
    pub max_height: u32,
    /// Frames with fewer pixels are discarded as sync noise. Defaults to half of
    /// `max_width * max_height`.
    #[serde(default)]
    pub min_pixels: Option<u32>,
    /// UNIX socket to send frames on. Cosim listens; a viewer connects.
    #[serde(default)]
    pub socket: Option<String>,
    /// File to write one JSON line per frame to, with its checksum.
    #[serde(default)]
    pub frame_log: Option<String>,
}

impl RasterSinkConfig {
    /// Every net the sink samples.
    pub fn nets(&self) -> impl Iterator<Item = &String> {
        [&self.strobe, &self.hsync, &self.vsync]
            .into_iter()
            .chain(&self.data)
    }
}

/// When a [`SignalStreamConfig`] emits a sample. Serialized externally
/// tagged: `{ "strobe": "enablePixel" }` or `{ "every": 4 }`.
///
/// `strobe` gates on the rising edge of a design net (a pixel/clock enable),
/// which is correct regardless of clock topology. `every` counts scheduler
/// edges and is simplest for a single-master-clock design. A domain-relative
/// `clock` + `divider` mode is planned (see the spike) but not yet
/// implemented.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StreamTrigger {
    /// Emit on the rising edge of the named design net.
    Strobe(String),
    /// Emit every Nth scheduler edge.
    Every(u32),
}

impl Default for StreamTrigger {
    fn default() -> Self {
        StreamTrigger::Every(1)
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct SramInitConfig {
    pub elf_path: String,
}

/// One register value-injection entry for cosim (`reg_init` in the testbench
/// JSON). Deposits a definite value into a register at tick 0 with `$deposit`
/// semantics — the seed clears the power-up X-mask, then the design's own
/// logic drives the register normally. The register sibling of `sram_init`
/// (issue #108) and the fix path for X-poisoned unreset CDC launch registers
/// (#102).
///
/// NOT `force`: the value is applied once at t0, not re-driven every edge, so
/// a CDC crossing register carries real protocol data after t0 rather than
/// being pinned to the seed (which would write zeros across the handshake).
#[derive(Debug, Clone, Deserialize)]
pub struct RegInitEntry {
    /// Hierarchical register (DFF Q) name. For a scalar register, the bare
    /// name; for a multi-bit register, the bus base — each bit `name[b]` for
    /// `b` in `0..width` is resolved independently (synthesis need not keep a
    /// register's bits at contiguous state positions).
    pub name: String,
    /// Value deposited LSB-first across the register's bits. Defaults to 0,
    /// which alone suffices to clear power-up X (the protocol then drives real
    /// values). Bits at index ≥ 64 are treated as 0.
    #[serde(default)]
    pub value: u64,
    /// Register bit width. Omit (or 1) for a scalar resolved by the bare name;
    /// `> 1` resolves `name[0]`..`name[width-1]`.
    pub width: Option<u32>,
}

// ── UART TX decoder ─────────────────────────────────────────────────────────

/// UART TX decoder state machine.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum UartState {
    Idle,
    StartBit {
        start_cycle: usize,
    },
    DataBits {
        start_cycle: usize,
        bits_received: u8,
        value: u8,
    },
    StopBit {
        start_cycle: usize,
        value: u8,
    },
}

/// Decoded UART event.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UartEvent {
    pub timestamp: usize,
    pub peripheral: String,
    pub event: String,
    pub payload: u8,
}

/// UART TX monitor that decodes serial output into bytes.
pub struct UartMonitor {
    pub state: UartState,
    pub last_tx: u8,
    pub cycles_per_bit: usize,
    pub events: Vec<UartEvent>,
}

impl UartMonitor {
    /// Create a new UART monitor.
    /// `clock_hz` is the system clock frequency, `baud_rate` is the UART baud rate.
    pub fn new(clock_hz: u64, baud_rate: u32) -> Self {
        Self {
            state: UartState::Idle,
            last_tx: 1,
            cycles_per_bit: (clock_hz / baud_rate as u64) as usize,
            events: Vec::new(),
        }
    }

    /// Step the UART monitor with the current TX pin value and cycle number.
    /// Returns Some(byte) if a complete byte was received.
    pub fn step(&mut self, tx: u8, cycle: usize) -> Option<u8> {
        let mut received = None;
        self.state = match self.state {
            UartState::Idle => {
                if self.last_tx == 1 && tx == 0 {
                    UartState::StartBit { start_cycle: cycle }
                } else {
                    UartState::Idle
                }
            }
            UartState::StartBit { start_cycle } => {
                if cycle >= start_cycle + self.cycles_per_bit / 2 {
                    if tx == 0 {
                        UartState::DataBits {
                            start_cycle: start_cycle + self.cycles_per_bit,
                            bits_received: 0,
                            value: 0,
                        }
                    } else {
                        UartState::Idle
                    }
                } else {
                    UartState::StartBit { start_cycle }
                }
            }
            UartState::DataBits {
                start_cycle,
                bits_received,
                value,
            } => {
                let bit_center = start_cycle
                    + (bits_received as usize) * self.cycles_per_bit
                    + self.cycles_per_bit / 2;
                if cycle >= bit_center {
                    let new_value = value | (tx << bits_received);
                    if bits_received >= 7 {
                        UartState::StopBit {
                            start_cycle: start_cycle + 8 * self.cycles_per_bit,
                            value: new_value,
                        }
                    } else {
                        UartState::DataBits {
                            start_cycle,
                            bits_received: bits_received + 1,
                            value: new_value,
                        }
                    }
                } else {
                    UartState::DataBits {
                        start_cycle,
                        bits_received,
                        value,
                    }
                }
            }
            UartState::StopBit { start_cycle, value } => {
                if cycle >= start_cycle + self.cycles_per_bit / 2 {
                    if tx == 1 {
                        self.events.push(UartEvent {
                            timestamp: cycle,
                            peripheral: "uart_0".to_string(),
                            event: "tx".to_string(),
                            payload: value,
                        });
                        let ch = if (32..127).contains(&value) {
                            value as char
                        } else {
                            '.'
                        };
                        clilog::info!("UART TX @ cycle {}: 0x{:02X} '{}'", cycle, value, ch);
                        received = Some(value);
                    }
                    UartState::Idle
                } else {
                    UartState::StopBit { start_cycle, value }
                }
            }
        };
        self.last_tx = tx;
        received
    }
}

// ── Watchlist types ─────────────────────────────────────────────────────────

/// Watchlist signal entry (from JSON).
#[derive(Debug, Clone, Deserialize)]
pub struct WatchlistSignal {
    /// Display name for the signal.
    pub name: String,
    /// Net name pattern to match in the netlist.
    pub net: String,
    /// Signal type (reg, comb, mem).
    #[serde(rename = "type", default)]
    pub signal_type: String,
    /// Width for bundle signals (e.g., 32 for a 32-bit bus).
    #[serde(default)]
    pub width: Option<usize>,
    /// Format for output: "bin", "hex", or "dec".
    #[serde(default)]
    pub format: Option<String>,
}

/// Watchlist configuration loaded from JSON.
#[derive(Debug, Clone, Deserialize)]
pub struct Watchlist {
    pub signals: Vec<WatchlistSignal>,
}

/// Resolved watchlist entry - either single bit or bundle.
#[derive(Debug, Clone)]
pub enum WatchlistEntry {
    /// Single-bit signal.
    Bit { name: String, pin: usize },
    /// Multi-bit bundle (pins ordered LSB to MSB).
    Bundle {
        name: String,
        pins: Vec<usize>,
        format: String,
    },
}

impl WatchlistEntry {
    pub fn name(&self) -> &str {
        match self {
            WatchlistEntry::Bit { name, .. } => name,
            WatchlistEntry::Bundle { name, .. } => name,
        }
    }

    pub fn format_value(&self, circ_state: &[u8]) -> String {
        match self {
            WatchlistEntry::Bit { pin, .. } => circ_state[*pin].to_string(),
            WatchlistEntry::Bundle { pins, format, .. } => {
                let mut value: u64 = 0;
                for (i, &pin) in pins.iter().enumerate() {
                    if pin < circ_state.len() && circ_state[pin] != 0 {
                        value |= 1u64 << i;
                    }
                }
                match format.as_str() {
                    "bin" => format!("{:0width$b}", value, width = pins.len()),
                    "dec" => format!("{}", value),
                    _ => format!("0x{:0width$X}", value, width = pins.len().div_ceil(4)),
                }
            }
        }
    }
}

#[cfg(test)]
mod qspi_differential;

#[cfg(test)]
mod tests {
    use super::*;

    fn config(json: &str) -> TestbenchConfig {
        let rest =
            r#""reset_gpio": 1, "reset_active_high": false, "reset_cycles": 1, "num_cycles": 1"#;
        serde_json::from_str(&format!(r#"{{"clock_gpio": 0, {rest} {json}}}"#)).unwrap()
    }

    #[test]
    fn the_main_clock_period_has_one_rule() {
        let period = |json| config(json).given_clock_period_ps();
        assert_eq!(period(""), None);
        assert_eq!(period(r#", "clock_period_ps": 9"#), Some(9));
        assert_eq!(
            period(r#", "clocks": [{"gpio": 0, "period_ps": 7}]"#),
            Some(7)
        );
        assert_eq!(period(r#", "clocks": [{"gpio": 0}]"#), None);

        let mut one = config("");
        one.set_clock_period(5, None).unwrap();
        assert_eq!(one.effective_clocks()[0].period_ps(), 5);
        let mut list = config(r#", "clocks": [{"gpio": 0, "period_ps": 7}]"#);
        assert!(list.set_clock_period(5, None).is_err());
        assert!(list.set_clock_period(7, None).is_ok());
        let mut open = config(r#", "clocks": [{"gpio": 0}, {"gpio": 2, "period_ps": 7}]"#);
        open.set_clock_period(5, Some(6)).unwrap();
        let clocks = open.effective_clocks();
        assert_eq!(clocks[0].period_ps(), 5);
        let sdc = Some(OverridesSdc::Period { period_ps: 6 });
        assert_eq!(
            (clocks[0].overrides_sdc, clocks[1].overrides_sdc),
            (sdc, None)
        );
    }

    /// `--clock-period` can name a clock that isn't the main one, which times the reset and UARTs.
    #[test]
    fn another_clocks_period_leaves_the_main_one_alone() {
        let periods = |json: &str| {
            let mut config = config(json);
            config.set_clock_period(7, Some(6)).unwrap();
            let clocks = config.effective_clocks();
            let sdc = Some(OverridesSdc::Period { period_ps: 6 });
            assert_eq!(
                (clocks[0].overrides_sdc, clocks[1].overrides_sdc),
                (None, sdc)
            );
            assert_eq!(config.given_clock_period_ps(), clocks[0].period_ps);
            (clocks[0].period_ps, clocks[1].period_ps)
        };
        let second = r#"{"gpio": 2, "period_ps": 7}"#;
        // Nothing gives the first one's, so the SDC has to.
        assert_eq!(
            periods(&format!(r#", "clocks": [{{"gpio": 0}}, {second}]"#)),
            (None, Some(7))
        );
        assert_eq!(
            periods(&format!(
                r#", "clocks": [{{"gpio": 0, "period_ps": 9}}, {second}]"#
            )),
            (Some(9), Some(7))
        );
    }

    #[test]
    fn an_override_names_what_the_sdc_says() {
        let of = |value: &str| {
            let json = format!(r#", "clocks": [{{"gpio": 0, "overrides_sdc": {value}}}]"#);
            config(&json).effective_clocks()[0].overrides_sdc
        };
        assert_eq!(of(r#""missing""#), Some(OverridesSdc::Missing));
        let period = Some(OverridesSdc::Period { period_ps: 9 });
        assert_eq!(of(r#"{"period_ps": 9}"#), period);
    }

    fn uart(name: Option<&str>, tx: usize) -> UartConfig {
        UartConfig {
            name: name.map(String::from),
            tx_gpio: tx,
            rx_gpio: tx + 1,
            baud_rate: 115200,
            cycles_per_bit: None,
        }
    }

    fn minimal_config() -> TestbenchConfig {
        serde_json::from_str(
            r#"{
                "clock_gpio": 0,
                "reset_gpio": 1,
                "reset_active_high": true,
                "reset_cycles": 10,
                "num_cycles": 100
            }"#,
        )
        .unwrap()
    }

    #[test]
    fn effective_uarts_empty_when_neither_set() {
        let cfg = minimal_config();
        assert!(cfg.effective_uarts().is_empty());
    }

    #[test]
    fn effective_uarts_from_legacy_singular() {
        let mut cfg = minimal_config();
        cfg.uart = Some(uart(None, 10));
        let uarts = cfg.effective_uarts();
        assert_eq!(uarts.len(), 1);
        assert_eq!(uarts[0].tx_gpio, 10);
    }

    #[test]
    fn effective_uarts_from_plural() {
        let mut cfg = minimal_config();
        cfg.uarts = vec![uart(Some("a"), 10), uart(Some("b"), 20)];
        let uarts = cfg.effective_uarts();
        assert_eq!(uarts.len(), 2);
        assert_eq!(uarts[0].name.as_deref(), Some("a"));
        assert_eq!(uarts[1].name.as_deref(), Some("b"));
    }

    #[test]
    fn effective_uarts_merges_legacy_prepended() {
        let mut cfg = minimal_config();
        cfg.uart = Some(uart(Some("legacy"), 5));
        cfg.uarts = vec![uart(Some("new"), 15)];
        let uarts = cfg.effective_uarts();
        assert_eq!(uarts.len(), 2);
        assert_eq!(uarts[0].name.as_deref(), Some("legacy"));
        assert_eq!(uarts[1].name.as_deref(), Some("new"));
    }

    // ── QSPI memory plurality + legacy `flash` back-compat (ADR 0013) ─────────

    fn qspi_mem(name: Option<&str>, csn_gpio: usize) -> QspiMemoryConfig {
        let name_field = name
            .map(|n| format!(r#""name": "{n}","#))
            .unwrap_or_default();
        serde_json::from_str(&format!(
            r#"{{ {name_field} "clk_gpio": 0, "csn_gpio": {csn_gpio}, "d0_gpio": 2 }}"#
        ))
        .unwrap()
    }

    #[test]
    fn effective_qspi_memory_empty_when_neither_set() {
        let cfg = minimal_config();
        assert!(cfg.effective_qspi_memory().is_empty());
    }

    #[test]
    fn effective_qspi_memory_from_legacy_flash() {
        let mut cfg = minimal_config();
        cfg.flash = Some(qspi_mem(None, 7));
        let mems = cfg.effective_qspi_memory();
        assert_eq!(mems.len(), 1);
        assert_eq!(mems[0].csn_gpio, 7);
    }

    #[test]
    fn effective_qspi_memory_from_plural() {
        let mut cfg = minimal_config();
        cfg.qspi_memory = vec![qspi_mem(Some("rom"), 3), qspi_mem(Some("psram"), 6)];
        let mems = cfg.effective_qspi_memory();
        assert_eq!(mems.len(), 2);
        assert_eq!(mems[0].name.as_deref(), Some("rom"));
        assert_eq!(mems[1].name.as_deref(), Some("psram"));
        // Independent pins → independent peripherals.
        assert_ne!(mems[0].csn_gpio, mems[1].csn_gpio);
    }

    #[test]
    fn effective_qspi_memory_merges_legacy_flash_prepended() {
        let mut cfg = minimal_config();
        cfg.flash = Some(qspi_mem(Some("legacy"), 3));
        cfg.qspi_memory = vec![qspi_mem(Some("new"), 6)];
        let mems = cfg.effective_qspi_memory();
        assert_eq!(mems.len(), 2);
        assert_eq!(mems[0].name.as_deref(), Some("legacy"));
        assert_eq!(mems[1].name.as_deref(), Some("new"));
    }

    #[test]
    fn legacy_flash_key_deserializes_and_folds() {
        // An existing sim_config.json using the singular `"flash"` key must
        // still parse and behave as one QSPI memory (byte-compat).
        let cfg: TestbenchConfig = serde_json::from_str(
            r#"{
                "clock_gpio": 0, "reset_gpio": 1, "reset_active_high": true,
                "reset_cycles": 10, "num_cycles": 100,
                "flash": { "clk_gpio": 2, "csn_gpio": 3, "d0_gpio": 4 }
            }"#,
        )
        .unwrap();
        let mems = cfg.effective_qspi_memory();
        assert_eq!(mems.len(), 1);
        assert_eq!(mems[0].clk_gpio, 2);
        assert_eq!(mems[0].csn_gpio, 3);
        assert_eq!(mems[0].d0_gpio, 4);
    }

    #[test]
    fn plural_qspi_memory_key_parses_distinct_instances() {
        let cfg: TestbenchConfig = serde_json::from_str(
            r#"{
                "clock_gpio": 0, "reset_gpio": 1, "reset_active_high": true,
                "reset_cycles": 10, "num_cycles": 100,
                "qspi_memory": [
                    { "clk_gpio": 2, "csn_gpio": 3, "d0_gpio": 4 },
                    { "clk_gpio": 5, "csn_gpio": 6, "d0_gpio": 7 }
                ]
            }"#,
        )
        .unwrap();
        let mems = cfg.effective_qspi_memory();
        assert_eq!(mems.len(), 2);
        assert_ne!(mems[0].csn_gpio, mems[1].csn_gpio);
        assert_ne!(mems[0].d0_gpio, mems[1].d0_gpio);
    }

    #[test]
    fn signal_stream_config_parses_strobe_and_defaults() {
        // The external contract the C64 video renderer config depends on:
        // `{ "strobe": "net" }` and a defaulted `{ "every": 1 }`.
        let cfg: TestbenchConfig = serde_json::from_str(
            r#"{
                "clock_gpio": 0, "reset_gpio": 1, "reset_active_high": true,
                "reset_cycles": 10, "num_cycles": 100,
                "signal_streams": [
                    { "name": "video", "socket": "/tmp/v.sock",
                      "trigger": { "strobe": "enablePixel" },
                      "signals": ["colorIndex[3]", "hsync", "vsync"] },
                    { "name": "raw", "socket": "/tmp/r.sock",
                      "signals": ["a", "b"] }
                ]
            }"#,
        )
        .unwrap();
        let streams = cfg.effective_signal_streams();
        assert_eq!(streams.len(), 2);
        assert!(matches!(
            &streams[0].trigger,
            StreamTrigger::Strobe(net) if net == "enablePixel"
        ));
        assert_eq!(streams[0].signals.len(), 3);
        // Omitted trigger defaults to every-edge.
        assert!(matches!(streams[1].trigger, StreamTrigger::Every(1)));
    }

    #[test]
    fn signal_stream_every_trigger_parses() {
        let cfg: TestbenchConfig = serde_json::from_str(
            r#"{
                "clock_gpio": 0, "reset_gpio": 1, "reset_active_high": true,
                "reset_cycles": 10, "num_cycles": 100,
                "signal_streams": [
                    { "name": "v", "socket": "/tmp/v.sock",
                      "trigger": { "every": 4 }, "signals": ["x"] }
                ]
            }"#,
        )
        .unwrap();
        assert!(matches!(
            cfg.effective_signal_streams()[0].trigger,
            StreamTrigger::Every(4)
        ));
    }
}
