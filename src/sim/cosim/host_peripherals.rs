// SPDX-License-Identifier: Apache-2.0
//! The peripherals that both CPU cosim backends step on the host.
//!
//! The GPU backends run the same models as kernels. Every method takes the design
//! state as `[input | output]`, with `state_size` words in each half.

use super::{
    build_bus_trace, checkpoint, clear_bit, set_bit, BusTraceLane, BusTracePositions, FlashDebug,
    FlashState, GpioMapping, RasterBuffers, BUS_TRACE_MAX_ADR_BITS, BUS_TRACE_MAX_DAT_BITS,
};
use crate::aig::AIG;
use crate::flatten::FlattenedScriptV1;
use crate::sim::models::bus_trace::RawBeat;
use crate::testbench::{CppSpiFlash, TestbenchConfig};
use netlistdb::NetlistDB;

/// Per-channel UART-TX decoder config, mirroring Metal `UartPerChannelConfig`
/// (`tx_out_pos`, `cycles_per_bit`) built identically to
/// `MetalBackend::build_io_buffers`. `cycles_per_bit` is already scaled to
/// scheduler edges (`cpb * sched_ticks_per_sys_clk_cycle`).
struct UartConfig {
    tx_out_pos: u32,
    cycles_per_bit: u32,
}

/// Per-channel UART-TX decoder FSM state, mirroring Metal `UartDecoderState`.
/// Persistent across edges/batches (like the GPU `uart_state` buffer). Ported
/// verbatim from `gpu_io_step` (kernel_v1.metal:1189-1249): a 4-state decoder
/// (0=idle, 1=start, 2=data, 3=stop) advancing `current_cycle` by 1 per edge.
struct UartDecoderState {
    state: u32,
    last_tx: u32,
    start_cycle: u64,
    bits_received: u32,
    value: u32,
    /// Counts edges. 32 bits would wrap within an hour on the compiled backend.
    current_cycle: u64,
}

impl UartDecoderState {
    /// Init matching `build_io_buffers`: idle, TX line idle-high, counters zero.
    fn new() -> Self {
        UartDecoderState {
            state: 0,
            last_tx: 1, // TX line idle high
            start_cycle: 0,
            bits_received: 0,
            value: 0,
            current_cycle: 0,
        }
    }
}

/// Read an output bit. A position of `u32::MAX`, for a pin that isn't there, reads 0.
fn read_output(state: &[u32], state_size: usize, pos: u32) -> u32 {
    if pos == u32::MAX {
        0
    } else {
        (state[state_size + (pos >> 5) as usize] >> (pos & 31)) & 1
    }
}

/// One CPU-side QSPI memory instance.
///
/// Each configured memory gets its own `CppSpiFlash` (the host build of
/// `csrc/peripherals/qspi_memory.h`, so the same state machine the GPU runs)
/// with its own backing buffer and resolved pin positions. `step_models` steps
/// every instance independently, so two memories with different firmware read
/// back independent data.
struct Flash {
    /// The model, which also holds the per-edge state (`d_i`, delayed csn and
    /// d_out).
    model: CppSpiFlash,
    /// Pin positions resolved in `new` (mirror `build_flash_buffers`):
    /// clk/csn/d_out are OUTPUT-slot bit positions, d_in are INPUT-slot (MISO).
    clk_out_pos: u32,
    csn_out_pos: u32,
    d_out_pos: [u32; 4],
    d_in_pos: [u32; 4],
}

impl Flash {
    fn state(&self) -> FlashState {
        self.model.state()
    }
}

/// Copy a QSPI memory state into the backend-agnostic diagnostic record.
fn flash_debug_from_state(fs: &FlashState) -> FlashDebug {
    FlashDebug {
        d_i: fs.d_i,
        data_width: fs.data_width,
        prev_csn: fs.prev_csn,
        in_reset: fs.in_reset,
        bit_count: fs.bit_count,
        byte_count: fs.byte_count,
        addr: fs.addr,
        curr_byte: fs.curr_byte,
        command: fs.command,
        out_buffer: fs.out_buffer,
        prev_clk: fs.prev_clk,
        prev_d_out: fs.prev_d_out,
        last_error_cmd: fs.last_error_cmd,
        model_prev_csn: fs.model_prev_csn,
    }
}

/// Inject one QSPI instance's MISO nibble into its `d_in` bit positions —
/// but only when the instance is **selected** (`csn` low). A deselected
/// instance (csn high) presents high-Z and must not drive: otherwise, on a
/// shared SIO bus where instances share `d_in_pos`, a deselected memory
/// clobbers the selected driver's data (the raw per-instance loop is
/// last-writer-wins). `xmask_off == 0` means xprop is disabled.
///
/// This is the CS gate mirrored by `gpu_apply_flash_din` (Metal / CUDA / HIP),
/// which skips a flash whose `FlashState.prev_csn` is high. Kept as a free fn
/// so the shared-bus arbitration is unit-testable without a GPU or a netlist.
///
/// `csn` is the **delayed** (`prev_csn`) chip-select, not the live output-slot
/// value: `d_i` was produced by the setup-delay dual-step using that same
/// `prev_csn`, so gating injection on it keeps the driven value and the
/// selection decision in phase. Gating on live `csn` would skew them by one
/// edge — the very skew the delay model exists to avoid.
fn apply_flash_din_gated(
    state: &mut [u32],
    xmask_off: usize,
    d_i: u8,
    csn: u32,
    d_in_pos: &[u32; 4],
) {
    if csn != 0 {
        return; // deselected → high-Z, don't drive the (possibly shared) line
    }
    for i in 0..4usize {
        let pos = d_in_pos[i];
        if pos == 0xFFFFFFFF {
            continue;
        }
        set_bit(state, pos, (d_i >> i) & 1);
        // Driven ⇒ known: clear the X-mask so a shared MISO bit isn't X-seeded.
        if xmask_off != 0 {
            clear_bit(&mut state[xmask_off..], pos);
        }
    }
}

/// The configured memories, raster sinks, UARTs and bus traces, with their state.
pub(super) struct HostPeripherals {
    /// One per `config.effective_qspi_memory()`.
    flashes: Vec<Flash>,
    /// Holds the memories in reset.
    pub(super) in_reset: bool,
    pub(super) raster: RasterBuffers,
    uart_configs: Vec<UartConfig>,
    uart_states: Vec<UartDecoderState>,
    /// Completed `(channel, byte)` pairs, until the orchestration drains them.
    pub(super) uart_decoded: Vec<(usize, u8)>,
    bus_positions: Vec<BusTracePositions>,
    /// Bit `b` is bus `b`'s gate on the previous edge.
    bus_prev_gate: u32,
    /// Edges so far, stamped into each beat.
    bus_current_tick: u64,
    /// Captured beats, until the orchestration drains them.
    pub(super) bus_beats: Vec<RawBeat>,
}

impl HostPeripherals {
    pub(super) fn new(
        aig: &AIG,
        netlistdb: &NetlistDB,
        script: &FlattenedScriptV1,
        config: &TestbenchConfig,
        gpio_map: &GpioMapping,
        uart_configs: &[(String, usize, usize, u32)],
        sched_ticks_per_sys_clk_cycle: u64,
    ) -> (Self, Vec<BusTraceLane>) {
        // Per-channel UART-TX decoder config + FSM state.
        // Built EXACTLY as MetalBackend::build_io_buffers builds UartParams:
        //   tx_out_pos   = gpio_map.output_bits[tx_gpio] (or 0 if absent)
        //   cycles_per_bit = cpb * sched_ticks_per_sys_clk_cycle (edges, not
        //                    clock cycles — the decoder counts scheduler edges)
        // The uart_configs tuple is (name, tx_gpio, _, cpb).
        let uart_configs: Vec<UartConfig> = uart_configs
            .iter()
            .map(|(_, tx_gpio, _, cpb)| UartConfig {
                tx_out_pos: gpio_map.output_bits.get(tx_gpio).copied().unwrap_or(0),
                cycles_per_bit: cpb * sched_ticks_per_sys_clk_cycle as u32,
            })
            .collect();
        let uart_states: Vec<UartDecoderState> = (0..uart_configs.len())
            .map(|_| UartDecoderState::new())
            .collect();

        // Per-bus APB3 pin positions + CPU decoder lanes,
        // built EXACTLY as MetalBackend's build_bus_trace_params (which packs
        // the same positions into the GPU struct) via the shared builder.
        let (bus_positions, bus_lanes) =
            build_bus_trace(aig, netlistdb, script, config.effective_bus_traces());

        // QSPI memories: one CppSpiFlash per configured memory, with each one's
        // GPIO positions resolved exactly as MetalBackend::build_flash_buffers
        // does. The model state starts as the GPU FlashState does (MISO idle
        // high, deselected).
        let flashes: Vec<Flash> = config
            .effective_qspi_memory()
            .iter()
            .enumerate()
            .map(|(idx, flash_cfg)| {
                let mut fl = CppSpiFlash::new(flash_cfg.backing_size_bytes());
                // Zero-fills a writable store, before any firmware overlay below.
                fl.configure(flash_cfg);
                if let Some(ref fw) = flash_cfg.firmware {
                    let firmware_path = std::path::Path::new(fw);
                    match fl.load_firmware(firmware_path, flash_cfg.firmware_offset) {
                        Ok(size) => clilog::info!(
                            "CPU qspi_memory[{}]: loaded {} bytes firmware at offset 0x{:X}",
                            idx,
                            size,
                            flash_cfg.firmware_offset
                        ),
                        Err(e) => {
                            panic!("CPU qspi_memory[{idx}]: failed to load firmware: {e}")
                        }
                    }
                }
                let clk_out_pos = gpio_map
                    .output_bits
                    .get(&flash_cfg.clk_gpio)
                    .copied()
                    .unwrap_or(0);
                let csn_out_pos = gpio_map
                    .output_bits
                    .get(&flash_cfg.csn_gpio)
                    .copied()
                    .unwrap_or(0);
                let mut d_out_pos = [0xFFFFFFFFu32; 4];
                let mut d_in_pos = [0xFFFFFFFFu32; 4];
                for i in 0..4 {
                    d_out_pos[i] = gpio_map
                        .output_bits
                        .get(&(flash_cfg.d0_gpio + i))
                        .copied()
                        .unwrap_or(0xFFFFFFFF);
                    d_in_pos[i] = gpio_map
                        .input_bits
                        .get(&(flash_cfg.d0_gpio + i))
                        .copied()
                        .unwrap_or(0xFFFFFFFF);
                }
                Flash {
                    model: fl,
                    clk_out_pos,
                    csn_out_pos,
                    d_out_pos,
                    d_in_pos,
                }
            })
            .collect();

        let peripherals = HostPeripherals {
            flashes,
            in_reset: false,
            raster: Default::default(),
            uart_configs,
            uart_states,
            uart_decoded: Vec::new(),
            bus_positions,
            bus_prev_gate: 0,
            bus_current_tick: 0,
            bus_beats: Vec::new(),
        };
        (peripherals, bus_lanes)
    }

    /// Drive each selected memory's data into the input state, before the edge.
    pub(super) fn apply_flash_din(&self, state: &mut [u32], xmask_off: usize) {
        for inst in &self.flashes {
            let fs = inst.state();
            apply_flash_din_gated(state, xmask_off, fs.d_i, fs.prev_csn, &inst.d_in_pos);
        }
    }

    /// Step the memories and the raster sinks by one edge, from the outputs.
    pub(super) fn step_models(&mut self, state: &[u32], state_size: usize) {
        for inst in &mut self.flashes {
            let read_out = |pos| read_output(state, state_size, pos);
            let clk = read_out(inst.clk_out_pos);
            let csn = read_out(inst.csn_out_pos);
            let mut d_out = 0u8;
            for i in 0..4usize {
                d_out |= (read_out(inst.d_out_pos[i]) as u8) << i;
            }
            inst.model
                .edge_step(clk != 0, csn != 0, d_out, self.in_reset);
        }
        self.raster.step_host(state);
    }

    /// Step the UART decoders and bus traces by one edge, from the outputs.
    pub(super) fn step_io(&mut self, state: &[u32], state_size: usize) {
        // ── UART-TX decoder (ported from gpu_io_step). Runs AFTER `simulate` — same point the Metal
        // `encode_io_step` runs, with the output slot fresh — on EVERY
        // edge from tick 0 (including reset edges), `current_cycle` += 1
        // per edge, matching the GPU. READ_OUT_BIT reads the OUTPUT slot:
        // states[state_size + (pos>>5)] >> (pos&31) & 1; pos==u32::MAX → 0.
        for (ui, cfg) in self.uart_configs.iter().enumerate() {
            let cycles_per_bit = u64::from(cfg.cycles_per_bit);
            let tx = read_output(state, state_size, cfg.tx_out_pos);

            let us = &mut self.uart_states[ui];
            let cycle = us.current_cycle;
            let mut st = us.state;
            let last_tx = us.last_tx;
            let mut start_cycle = us.start_cycle;
            let mut bits_received = us.bits_received;
            let mut value = us.value;

            if st == 0 {
                if last_tx == 1 && tx == 0 {
                    st = 1;
                    start_cycle = cycle;
                }
            } else if st == 1 {
                if cycle >= start_cycle + cycles_per_bit / 2 {
                    if tx == 0 {
                        st = 2;
                        start_cycle += cycles_per_bit;
                        bits_received = 0;
                        value = 0;
                    } else {
                        st = 0;
                    }
                }
            } else if st == 2 {
                let bit_center =
                    start_cycle + u64::from(bits_received) * cycles_per_bit + cycles_per_bit / 2;
                if cycle >= bit_center {
                    value |= tx << bits_received;
                    if bits_received >= 7 {
                        st = 3;
                        start_cycle += 8 * cycles_per_bit;
                    } else {
                        bits_received += 1;
                    }
                }
            } else if st == 3 {
                if cycle >= start_cycle + cycles_per_bit / 2 {
                    if tx == 1 {
                        self.uart_decoded.push((ui, (value & 0xFF) as u8));
                    }
                    st = 0;
                }
            }

            us.state = st;
            us.last_tx = tx;
            us.start_cycle = start_cycle;
            us.bits_received = bits_received;
            us.value = value;
            us.current_cycle = cycle + 1;
        }

        // ── Bus transaction trace (APB3, ported from gpu_io_step). Runs AFTER `simulate`, same point as
        // the GPU block, reading the OUTPUT slot. Per bus: gate = sel & en &
        // rdy (rdy=1 when pready absent); on a rising edge of the gate emit
        // one RawBeat stamped with `current_tick`. `prev_gate` /
        // `current_tick` persist; `current_tick` += 1 once per edge from 0,
        // regardless of whether any bus fired. READ_OUT_BIT reads the OUTPUT
        // slot; pos==u32::MAX → 0 (sentinel short-circuit).
        if !self.bus_positions.is_empty() {
            let btick = self.bus_current_tick;
            let prev = self.bus_prev_gate;
            let mut new_gate = 0u32;
            let read_out = |pos| read_output(state, state_size, pos);
            for (b, bp) in self.bus_positions.iter().enumerate() {
                let gate = if bp.protocol_apb3 {
                    let sel = read_out(bp.sel_pos);
                    let en = read_out(bp.enable_pos);
                    let rdy = if bp.ready_pos == 0xFFFFFFFF {
                        1
                    } else {
                        read_out(bp.ready_pos)
                    };
                    sel & en & rdy
                } else {
                    0
                };
                new_gate |= gate << b;

                let rising = gate != 0 && ((prev >> b) & 1) == 0;
                if rising {
                    let write = read_out(bp.write_pos);
                    let err = read_out(bp.resp_pos);
                    let mut addr = 0u32;
                    for i in 0..bp.addr_bits.min(BUS_TRACE_MAX_ADR_BITS) {
                        addr |= read_out(bp.addr_pos[i]) << i;
                    }
                    let mut wdata = 0u32;
                    let mut rdata = 0u32;
                    for i in 0..bp.data_bits.min(BUS_TRACE_MAX_DAT_BITS) {
                        wdata |= read_out(bp.wdata_pos[i]) << i;
                        rdata |= read_out(bp.rdata_pos[i]) << i;
                    }
                    // Pack the same flags the GPU writes, then unpack into a
                    // RawBeat identically to MetalBackend::drain_bus_beats.
                    let flags = (write & 1) | ((err & 1) << 1) | ((b as u32) << 8);
                    self.bus_beats.push(crate::sim::models::bus_trace::RawBeat {
                        tick: btick,
                        bus_id: (flags >> 8) & 0xFF,
                        write: (flags & 1) != 0,
                        err: (flags >> 1) & 1 != 0,
                        addr: addr as u64,
                        wdata: wdata as u64,
                        rdata: rdata as u64,
                    });
                }
            }
            self.bus_prev_gate = new_gate;
            self.bus_current_tick = btick + 1;
        }
    }

    pub(super) fn flash_d_i(&self) -> u8 {
        // Current MISO nibble from the primary (instance 0) memory; 0x0F idle
        // when no memory is configured. Single-instance diagnostic used by
        // `--check-with-cpu` (which requires N<=1).
        self.flashes.first().map(|f| f.state().d_i).unwrap_or(0x0F)
    }

    pub(super) fn flash_debug_snapshot(&self) -> FlashDebug {
        // The primary instance's full state. The host model only latches the
        // reset line when it steps, so report the backend's current one.
        let mut fs = match self.flashes.first() {
            Some(f) => flash_debug_from_state(&f.state()),
            None => FlashDebug {
                d_i: 0x0F,
                data_width: 0,
                prev_csn: 0,
                in_reset: 0,
                bit_count: 0,
                byte_count: 0,
                addr: 0,
                curr_byte: 0,
                command: 0,
                out_buffer: 0,
                prev_clk: 0,
                prev_d_out: 0,
                last_error_cmd: 0,
                model_prev_csn: 0,
            },
        };
        fs.in_reset = self.in_reset as u32;
        fs
    }

    pub(super) fn save_checkpoint(&self, blobs: &mut checkpoint::BlobMap) {
        assert!(
            self.uart_decoded.is_empty() && self.bus_beats.is_empty(),
            "checkpoint with undrained UART bytes or bus beats"
        );
        let uart_words: Vec<u32> = self
            .uart_states
            .iter()
            .flat_map(|u| {
                [
                    u.state,
                    u.last_tx,
                    u.start_cycle as u32,
                    (u.start_cycle >> 32) as u32,
                    u.bits_received,
                    u.value,
                    u.current_cycle as u32,
                    (u.current_cycle >> 32) as u32,
                ]
            })
            .collect();
        blobs.insert_u32s("uart_state", &uart_words);
        let tick = self.bus_current_tick;
        let bus = [self.bus_prev_gate, tick as u32, (tick >> 32) as u32];
        blobs.insert_u32s("bus_trace", &bus);
        for (i, inst) in self.flashes.iter().enumerate() {
            let model = &inst.model;
            blobs.insert(
                &format!("flash{i}.state"),
                model.state().as_bytes().to_vec(),
            );
            blobs.insert(&format!("flash{i}.data"), model.data().to_vec());
        }
    }

    pub(super) fn restore_checkpoint(
        &mut self,
        blobs: &checkpoint::BlobMap,
    ) -> Result<(), checkpoint::CheckpointError> {
        let join = |low: u32, high: u32| u64::from(low) | u64::from(high) << 32;
        let n_uarts = self.uart_states.len();
        let words = blobs.get_u32s("uart_state", 8 * n_uarts)?;
        for (u, w) in self.uart_states.iter_mut().zip(words.chunks_exact(8)) {
            u.state = w[0];
            u.last_tx = w[1];
            u.start_cycle = join(w[2], w[3]);
            u.bits_received = w[4];
            u.value = w[5];
            u.current_cycle = join(w[6], w[7]);
        }
        let bus = blobs.get_u32s("bus_trace", 3)?;
        self.bus_prev_gate = bus[0];
        self.bus_current_tick = join(bus[1], bus[2]);
        for (i, inst) in self.flashes.iter_mut().enumerate() {
            let model = &mut inst.model;
            let mut state = model.state();
            blobs.restore_into(&format!("flash{i}.state"), state.as_bytes_mut())?;
            model.set_state(&state);
            blobs.restore_into(&format!("flash{i}.data"), model.data_mut())?;
        }
        self.uart_decoded.clear();
        self.bus_beats.clear();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::models::read_bit;

    #[test]
    fn selected_instance_drives_its_lane() {
        let mut state = vec![0u32; 8];
        // Instance selected (csn=0), d_i = 0b0010 → lane 1 high. d0 at pos 33.
        apply_flash_din_gated(&mut state, 0, 0b0010, 0, &[33, 34, 35, 36]);
        assert_eq!(read_bit(&state, 34), 1); // lane 1 driven high
        assert_eq!(read_bit(&state, 33), 0); // lane 0 low
    }

    #[test]
    fn deselected_instance_does_not_drive() {
        let mut state = vec![0u32; 8];
        // Pre-set the shared lane high, then a DESELECTED instance (csn=1)
        // with d_i=0 must NOT pull it low.
        state[1] |= 1 << (34 & 31); // pos 34 = word 1, bit 2
        apply_flash_din_gated(&mut state, 0, 0b0000, 1, &[33, 34, 35, 36]);
        assert_eq!(read_bit(&state, 34), 1); // untouched — high-Z
    }

    #[test]
    fn shared_bus_selected_wins_regardless_of_order() {
        // Two instances share the SAME d_in positions (shared SIO bus).
        // A is SELECTED with data (lane1=1); B is DESELECTED with stale idle
        // (all lanes high). The historical bug was last-writer-wins, so assert
        // both application orders leave the shared line reflecting A, not B.
        let shared = [33u32, 34, 35, 36];

        // Order 1: selected A first, then deselected B.
        let mut s1 = vec![0u32; 8];
        apply_flash_din_gated(&mut s1, 0, 0b0010, 0, &shared); // A selected
        apply_flash_din_gated(&mut s1, 0, 0b1111, 1, &shared); // B deselected
        assert_eq!(read_bit(&s1, 34), 1);
        assert_eq!(read_bit(&s1, 33), 0);
        assert_eq!(read_bit(&s1, 36), 0); // B's idle-high did NOT leak onto lane 3

        // Order 2: deselected B first, then selected A. Same result.
        let mut s2 = vec![0u32; 8];
        apply_flash_din_gated(&mut s2, 0, 0b1111, 1, &shared); // B deselected
        apply_flash_din_gated(&mut s2, 0, 0b0010, 0, &shared); // A selected
        assert_eq!(read_bit(&s2, 34), 1);
        assert_eq!(read_bit(&s2, 33), 0);
        assert_eq!(read_bit(&s2, 36), 0);
    }

    #[test]
    fn xmask_cleared_only_when_driven() {
        // xprop enabled: selected drive clears the x-mask bit; deselected leaves
        // it untouched. xmask_off = 4 words in.
        let mut state = vec![0u32; 8];
        state[4 + 1] |= 1 << (34 & 31); // x-mask bit set for pos 34
        apply_flash_din_gated(&mut state, 4, 0b0010, 0, &[33, 34, 35, 36]);
        assert_eq!((state[4 + 1] >> (34 & 31)) & 1, 0); // cleared (driven known)

        let mut state2 = vec![0u32; 8];
        state2[4 + 1] |= 1 << (34 & 31);
        apply_flash_din_gated(&mut state2, 4, 0b0010, 1, &[33, 34, 35, 36]);
        assert_eq!((state2[4 + 1] >> (34 & 31)) & 1, 1); // deselected → untouched
    }

    /// A byte that straddles edge 2^32 decodes, before and after a checkpoint.
    #[test]
    fn uart_decodes_across_32_bits_of_edges() {
        const CYCLES_PER_BIT: u32 = 8;
        let peripherals = || HostPeripherals {
            flashes: Vec::new(),
            in_reset: false,
            raster: Default::default(),
            uart_configs: vec![UartConfig {
                tx_out_pos: 0,
                cycles_per_bit: CYCLES_PER_BIT,
            }],
            uart_states: vec![UartDecoderState::new()],
            uart_decoded: Vec::new(),
            bus_positions: Vec::new(),
            bus_prev_gate: 0,
            bus_current_tick: 0,
            bus_beats: Vec::new(),
        };
        let mut p = peripherals();
        p.uart_states[0].current_cycle = (1 << 32) - 30;
        // Start bit, 0xA5 with its low bit first, stop bit.
        let frame = (1u32 << 9) | (0xA5 << 1);
        for edge in 0..10 * CYCLES_PER_BIT {
            if edge == 50 {
                let mut blobs = checkpoint::BlobMap::default();
                p.save_checkpoint(&mut blobs);
                p = peripherals();
                p.restore_checkpoint(&blobs).unwrap();
            }
            p.step_io(&[0, (frame >> (edge / CYCLES_PER_BIT)) & 1], 1);
        }
        assert_eq!(p.uart_decoded, [(0, 0xA5)]);
        assert_eq!(p.uart_states[0].current_cycle, (1 << 32) + 50);
    }
}
