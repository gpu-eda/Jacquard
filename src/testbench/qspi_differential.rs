// SPDX-License-Identifier: Apache-2.0
//! Differential test of the shared QSPI memory model (Decision 0023).
//!
//! `csrc/peripherals/qspi_memory.h` is the one source of the QSPI memory state
//! machine on every backend, so cross-backend equivalence can no longer catch a
//! bug in it. This test drives the header's host build (`CppSpiFlash`) and
//! [`RefMemory`], a protocol-level reference written from the command
//! semantics, with the same randomized pin streams, and requires identical MISO
//! on every step and identical memory contents at the end.
//!
//! The reference is deliberately organised differently from the header: it
//! keeps the bytes of the current transaction and derives lane widths and the
//! response byte from the command and the byte's position, instead of an
//! incremental byte FSM.

use super::{CppSpiFlash, QspiMemoryConfig};
use rand::{Rng, SeedableRng};
use rand_chacha::ChaCha8Rng;

const READ_ID: [u8; 4] = [0xCA, 0x7C, 0xA7, 0xFF];
const MEM_SIZE: usize = 4096;

/// The memory's configuration, as the reference sees it.
#[derive(Clone, Copy, Debug)]
struct RefConfig {
    writable: bool,
    enter_qpi: Option<u8>,
    quad_write: Option<u8>,
    /// Dummy clocks of a QPI-mode quad read. The model counts them in whole
    /// bytes, so an odd count rounds down.
    qpi_read_dummy: u32,
}

impl RefConfig {
    fn is_quad_write(&self, cmd: u8) -> bool {
        self.writable && self.quad_write == Some(cmd)
    }

    fn knows(&self, cmd: u8) -> bool {
        const ACCEPTED: [u8; 11] = [
            0x03, 0xEB, 0x9F, 0xAB, 0xFF, 0x35, 0x31, 0x50, 0x05, 0x01, 0x06,
        ];
        ACCEPTED.contains(&cmd) || self.enter_qpi == Some(cmd) || self.is_quad_write(cmd)
    }

    fn to_qspi_config(self) -> QspiMemoryConfig {
        QspiMemoryConfig {
            name: None,
            clk_gpio: 0,
            csn_gpio: 0,
            d0_gpio: 0,
            firmware: None,
            firmware_offset: 0,
            size_bytes: Some(MEM_SIZE),
            writable: self.writable,
            enter_qpi_cmd: self.enter_qpi,
            quad_write_cmd: self.quad_write,
            read_dummy_cycles: Some(self.qpi_read_dummy),
        }
    }
}

/// Protocol-level reference for a SPI/QSPI NOR flash or APS6404L-class PSRAM.
struct RefMemory {
    cfg: RefConfig,
    mem: Vec<u8>,
    qpi: bool,
    last_error_cmd: u32,
    // Pins as of the previous step.
    clk: bool,
    csn: bool,
    // The current transaction.
    qpi_at_start: bool,
    bytes: Vec<u8>,
    partial: u8,
    partial_bits: u32,
    // Output side: the byte being shifted out, and the MISO lines.
    shift: u8,
    miso: u8,
}

impl RefMemory {
    fn new(cfg: RefConfig, mem: Vec<u8>) -> Self {
        Self {
            cfg,
            mem,
            qpi: false,
            last_error_cmd: 0,
            clk: false,
            csn: true,
            qpi_at_start: false,
            bytes: Vec::new(),
            partial: 0,
            partial_bits: 0,
            shift: 0,
            miso: 0x0F,
        }
    }

    /// Lanes used by byte `k` of the current transaction.
    fn lanes(&self, k: usize) -> u32 {
        if self.qpi_at_start {
            return 4;
        }
        if k == 0 {
            return 1;
        }
        let cmd = self.bytes[0];
        if cmd == 0xEB || self.cfg.is_quad_write(cmd) {
            4
        } else {
            1
        }
    }

    /// The 24-bit address in bytes 1..=3.
    fn address(&self) -> u32 {
        (u32::from(self.bytes[1]) << 16)
            | (u32::from(self.bytes[2]) << 8)
            | u32::from(self.bytes[3])
    }

    fn read(&self, addr: u32) -> u8 {
        let idx = (addr & 0x00FF_FFFF) as usize;
        self.mem.get(idx).copied().unwrap_or(0xFF)
    }

    /// Byte index of the first data byte of a quad read. SPI mode: 1-lane
    /// command, 3 address bytes, a mode byte and 4 dummy clocks (bytes 4-5).
    /// QPI mode: command, 3 address bytes, then the dummy clocks.
    fn quad_read_data_start(&self) -> usize {
        if self.qpi_at_start {
            3 + (self.cfg.qpi_read_dummy / 2) as usize
        } else {
            6
        }
    }

    /// The byte the memory shifts out after byte `k` completes.
    fn response(&self, k: usize) -> u8 {
        let cmd = self.bytes[0];
        if cmd == 0x9F {
            return READ_ID[k % 4];
        }
        if k == 0 {
            return 0;
        }
        match cmd {
            0x03 if k >= 3 => self.read(self.address().wrapping_add((k - 3) as u32)),
            0xEB if k >= self.quad_read_data_start() => {
                let first = self.quad_read_data_start();
                self.read(self.address().wrapping_add((k - first) as u32))
            }
            _ => 0,
        }
    }

    fn byte_complete(&mut self) {
        let k = self.bytes.len() - 1;
        let cmd = self.bytes[0];
        if k == 0 {
            if !self.cfg.knows(cmd) {
                self.last_error_cmd = u32::from(cmd);
            }
            if self.cfg.enter_qpi == Some(cmd) {
                self.qpi = true;
            }
        } else if self.cfg.is_quad_write(cmd) && k >= 4 {
            let idx = (self.address().wrapping_add((k - 4) as u32) & 0x00FF_FFFF) as usize;
            if idx < self.mem.len() {
                self.mem[idx] = self.bytes[k];
            }
        }
        self.shift = self.response(k);
    }

    /// Apply the pins for one step and return MISO.
    fn step(&mut self, clk: bool, csn: bool, d: u8) -> u8 {
        let rising_clk = clk && !self.clk;
        let falling_clk = !clk && self.clk;
        if csn && !self.csn {
            // Deselect: the transaction ends, a partial byte is dropped.
            self.bytes.clear();
            self.partial = 0;
            self.partial_bits = 0;
            self.qpi_at_start = self.qpi;
        } else if rising_clk && !csn {
            let lanes = self.lanes(self.bytes.len());
            let mask = if lanes == 4 { 0xF } else { 0x1 };
            self.partial = (self.partial << lanes) | (d & mask);
            self.partial_bits += lanes;
            self.shift <<= lanes;
            if self.partial_bits == 8 {
                self.bytes.push(self.partial);
                self.partial = 0;
                self.partial_bits = 0;
                self.byte_complete();
            }
        } else if falling_clk && !csn {
            self.miso = if self.lanes(self.bytes.len()) == 4 {
                self.shift >> 4
            } else {
                (self.shift >> 7) << 1
            };
        }
        self.clk = clk;
        self.csn = csn;
        self.miso
    }
}

/// Pin stream generator: well-formed transactions, cut at random points, with
/// noise on lanes the memory should ignore.
struct Stimulus {
    rng: ChaCha8Rng,
    steps: Vec<(bool, bool, u8)>,
}

impl Stimulus {
    fn push(&mut self, clk: bool, csn: bool, d: u8) {
        self.steps.push((clk, csn, d));
        // Sometimes hold the pins for an extra step: a non-edge must do nothing.
        if self.rng.gen_ratio(1, 8) {
            self.steps.push((clk, csn, d));
        }
    }

    /// One transaction of `bytes`, sent with the given lanes per byte.
    fn transaction(&mut self, bytes: &[u8], lanes: &[u32]) {
        let mut clocks: Vec<u8> = Vec::new();
        for (&b, &w) in bytes.iter().zip(lanes) {
            for i in (0..8 / w).rev() {
                let bits = (b >> (i * w)) & if w == 4 { 0xF } else { 0x1 };
                let noise = if w == 4 {
                    0
                } else {
                    self.rng.gen::<u8>() & 0xE
                };
                clocks.push(bits | noise);
            }
        }
        // Cut mid-transaction (often mid-byte) or run on with junk clocks.
        let len = match self.rng.gen_range(0..4) {
            0 => self.rng.gen_range(0..=clocks.len()),
            1 => clocks.len() + self.rng.gen_range(1..12),
            _ => clocks.len(),
        };
        let idle_d = self.rng.gen::<u8>() & 0xF;
        self.push(false, false, idle_d);
        for i in 0..len {
            let d = clocks
                .get(i)
                .copied()
                .unwrap_or_else(|| self.rng.gen::<u8>() & 0xF);
            self.push(false, false, d);
            self.push(true, false, d);
        }
        // Deselect with the clock low, or (sometimes) still high.
        let clk_high_at_end = len > 0 && self.rng.gen_ratio(1, 4);
        if !clk_high_at_end {
            self.push(false, false, idle_d);
        }
        self.push(clk_high_at_end, true, idle_d);
        // Idle, with an occasional stray clock while deselected.
        for _ in 0..self.rng.gen_range(0..3) {
            let c = self.rng.gen_bool(0.5);
            let d = self.rng.gen::<u8>() & 0xF;
            self.push(c, true, d);
        }
        self.push(false, true, 0);
    }
}

/// Bytes and per-byte lanes for a random command, as a controller would send
/// it given whether the memory is in QPI mode.
fn random_command(rng: &mut ChaCha8Rng, cfg: &RefConfig, qpi: bool) -> (Vec<u8>, Vec<u32>) {
    const COMMANDS: [u8; 10] = [0x03, 0xEB, 0x9F, 0x35, 0x38, 0x05, 0xAB, 0x06, 0x03, 0xEB];
    let cmd = if rng.gen_ratio(1, 10) {
        rng.gen()
    } else {
        COMMANDS[rng.gen_range(0..COMMANDS.len())]
    };
    // Mostly in range, sometimes past the end of the store, anywhere in the
    // 24-bit space, or just below the top so a burst wraps to 0.
    let addr: u32 = match rng.gen_range(0..10) {
        0 => rng.gen_range(MEM_SIZE as u32..2 * MEM_SIZE as u32),
        1 => rng.gen(),
        2 => 0x00FF_FFFF - rng.gen_range(0..8),
        _ => rng.gen_range(0..MEM_SIZE as u32),
    };
    let quad = cmd == 0xEB || (cfg.writable && cfg.quad_write == Some(cmd));
    let tail_lanes = if qpi || quad { 4 } else { 1 };
    let mut bytes = vec![cmd, (addr >> 16) as u8, (addr >> 8) as u8, addr as u8];
    let payload = rng.gen_range(0..24);
    bytes.extend((0..payload).map(|_| rng.gen::<u8>()));
    let mut lanes = vec![if qpi { 4 } else { 1 }];
    lanes.resize(bytes.len(), tail_lanes);
    (bytes, lanes)
}

fn random_config(rng: &mut ChaCha8Rng) -> RefConfig {
    const DUMMIES: [u32; 6] = [0, 2, 4, 6, 7, 8];
    RefConfig {
        writable: rng.gen_bool(0.7),
        enter_qpi: rng.gen_bool(0.7).then_some(0x35),
        quad_write: rng.gen_bool(0.8).then_some(0x38),
        qpi_read_dummy: DUMMIES[rng.gen_range(0..DUMMIES.len())],
    }
}

fn new_model(cfg: RefConfig, contents: &[u8]) -> CppSpiFlash {
    let mut model = CppSpiFlash::new(MEM_SIZE);
    // Zero-fills a writable store; the preload below then overlays it.
    model.configure(&cfg.to_qspi_config());
    model.load_bytes(contents, 0).expect("preload");
    model
}

fn assert_same_memory(model: &CppSpiFlash, reference: &RefMemory, seed: u64) {
    for (addr, &want) in reference.mem.iter().enumerate() {
        assert_eq!(
            model.peek(addr),
            want,
            "seed {seed}: memory differs at 0x{addr:04X}"
        );
    }
}

#[test]
fn shared_model_matches_protocol_reference() {
    for seed in 0..300u64 {
        let mut rng = ChaCha8Rng::seed_from_u64(seed);
        let cfg = random_config(&mut rng);
        let contents: Vec<u8> = (0..MEM_SIZE).map(|_| rng.gen()).collect();
        let mut model = new_model(cfg, &contents);
        let mut reference = RefMemory::new(cfg, contents);

        let mut stim = Stimulus {
            rng: ChaCha8Rng::seed_from_u64(seed ^ 0x5EED),
            steps: Vec::new(),
        };
        for _ in 0..40 {
            // The controller tracks the mode from the commands it sent.
            let (bytes, lanes) = random_command(&mut rng, &cfg, reference.qpi);
            stim.transaction(&bytes, &lanes);
            for (i, &(clk, csn, d)) in stim.steps.iter().enumerate() {
                let want = reference.step(clk, csn, d);
                let got = model.step(clk, csn, d);
                assert_eq!(
                    got, want,
                    "seed {seed}: MISO differs at step {i} of transaction {bytes:02X?} \
                     (clk={clk} csn={csn} d={d:X}, cfg={cfg:?})"
                );
            }
            stim.steps.clear();
            let state = model.state();
            assert_eq!(
                state.qpi != 0,
                reference.qpi,
                "seed {seed}: QPI latch differs"
            );
            assert_eq!(
                state.last_error_cmd, reference.last_error_cmd,
                "seed {seed}: last_error_cmd differs after {bytes:02X?}"
            );
        }
        assert_same_memory(&model, &reference, seed);
    }
}

/// The cosim edge step: each edge the memory sees the new clock with the
/// previous edge's CS# and data, then the current data (setup delay), and in
/// reset it only follows the pins with MISO held high.
#[test]
fn edge_step_matches_delayed_reference() {
    for seed in 0..100u64 {
        let mut rng = ChaCha8Rng::seed_from_u64(seed);
        let cfg = random_config(&mut rng);
        let contents: Vec<u8> = (0..MEM_SIZE).map(|_| rng.gen()).collect();
        let mut model = new_model(cfg, &contents);
        let mut reference = RefMemory::new(cfg, contents);

        let mut stim = Stimulus {
            rng: ChaCha8Rng::seed_from_u64(seed ^ 0xED6E),
            steps: Vec::new(),
        };
        for _ in 0..20 {
            let (bytes, lanes) = random_command(&mut rng, &cfg, reference.qpi);
            stim.transaction(&bytes, &lanes);
        }
        // Reset covers the start of the run and two later windows, which can
        // land mid-transaction.
        let reset_end = rng.gen_range(0..40);
        let late_resets: Vec<std::ops::Range<usize>> = (0..2)
            .map(|_| {
                let start = rng.gen_range(0..stim.steps.len());
                start..start + rng.gen_range(1..60)
            })
            .collect();

        let (mut prev_csn, mut prev_d) = (true, 0u8);
        for (i, &(clk, csn, d)) in stim.steps.iter().enumerate() {
            let in_reset = i < reset_end || late_resets.iter().any(|r| r.contains(&i));
            let want = if in_reset {
                reference.clk = clk;
                reference.csn = csn;
                reference.miso = 0x0F;
                0x0F
            } else {
                reference.step(clk, prev_csn, prev_d);
                reference.step(clk, prev_csn, d)
            };
            prev_csn = csn;
            prev_d = d;
            let got = model.edge_step(clk, csn, d, in_reset);
            assert_eq!(
                got, want,
                "seed {seed}: MISO differs at edge {i} (in_reset={in_reset})"
            );
            assert_eq!(
                model.state().prev_csn,
                u32::from(csn),
                "seed {seed}: delayed CS# not tracked at edge {i}"
            );
        }
        assert_same_memory(&model, &reference, seed);
    }
}
