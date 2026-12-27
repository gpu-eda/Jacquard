// SPDX-FileCopyrightText: Copyright (c) 2026
// SPDX-License-Identifier: Apache-2.0

//! Raster sinks: video frames that a GPU model assembles from a design's pixel
//! outputs, delivered over a UNIX socket and as a log of checksums.
//!
//! `csrc/peripherals/raster_sink.h` assembles the frames on every backend. This
//! module resolves the config to state positions, and hands each finished frame
//! to the outputs between batches. `docs/raster-sinks.md` documents the socket's
//! wire format and the log.

use std::io::{ErrorKind, Write};
use std::path::PathBuf;

use netlistdb::NetlistDB;

use super::checkpoint::{BlobMap, CheckpointError};
use super::stream_socket::ClientSocket;
use super::{pod_slice_bytes, CosimBackend, BATCH_SIZE};
use crate::aig::AIG;
use crate::flatten::FlattenedScriptV1;
use crate::sim::trace_signals;
use crate::testbench::RasterSinkConfig;

// Mirrors of the constants in `csrc/peripherals/raster_sink.h`.
pub(super) const MAX_RASTER_SINKS: usize = 4;
const MAX_RASTER_DATA_BITS: usize = 8;
const RASTER_SLOTS: usize = 8;
const RASTER_CONST_POS: u32 = u32::MAX;

/// Fewest pixels a frame may be configured to need. A strobe rises at most every
/// other edge, so a batch then ends few enough frames for the ring to hold.
const MIN_MIN_PIXELS: u32 = 128;
const _: () = {
    let ended_per_batch = BATCH_SIZE / 2 / MIN_MIN_PIXELS as usize + 1;
    // One more slot is being filled.
    assert!(ended_per_batch < RASTER_SLOTS);
};

/// Largest `max_width * max_height`: each sink holds `RASTER_SLOTS` of them.
const MAX_FRAME_BYTES: u64 = 16 << 20;

/// Bytes before the pixels of a frame on the socket.
const SOCKET_HEADER_LEN: usize = 40;
const SOCKET_MAGIC: &[u8; 4] = b"JQRF";

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct RasterFrameHeader {
    end_edge: u64,
    width: u32,
    height: u32,
    pixels: u32,
    dropped: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct RasterSinkState {
    edge: u64,
    prev_strobe: u32,
    prev_hsync: u32,
    prev_vsync: u32,
    synced: u32,
    x: u32,
    y: u32,
    width: u32,
    pixels: u32,
    dropped: u32,
    frames: u32,
    unstable: u32,
    _pad: u32,
    headers: [RasterFrameHeader; RASTER_SLOTS],
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct RasterSinkParams {
    state_size: u32,
    strobe_pos: u32,
    hsync_pos: u32,
    vsync_pos: u32,
    hsync_invert: u32,
    vsync_invert: u32,
    n_data: u32,
    max_width: u32,
    max_height: u32,
    min_pixels: u32,
    pixel_offset: u32,
    data_const: u32,
    data_pos: [u32; MAX_RASTER_DATA_BITS],
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct RasterSinkParamsAll {
    pub(super) n_sinks: u32,
    _pad: [u32; 3],
    sinks: [RasterSinkParams; MAX_RASTER_SINKS],
}

const _: () = {
    use std::mem::{offset_of, size_of};
    assert!(size_of::<RasterFrameHeader>() == 24);
    assert!(offset_of!(RasterFrameHeader, width) == 8);
    assert!(offset_of!(RasterFrameHeader, dropped) == 20);
    assert!(size_of::<RasterSinkState>() == 56 + RASTER_SLOTS * 24);
    assert!(offset_of!(RasterSinkState, prev_strobe) == 8);
    assert!(offset_of!(RasterSinkState, frames) == 44);
    assert!(offset_of!(RasterSinkState, headers) == 56);
    assert!(size_of::<RasterSinkParams>() == 80);
    assert!(offset_of!(RasterSinkParams, pixel_offset) == 40);
    assert!(offset_of!(RasterSinkParams, data_pos) == 48);
    assert!(size_of::<RasterSinkParamsAll>() == 16 + MAX_RASTER_SINKS * 80);
};

impl RasterSinkState {
    /// A sink that waits for a vsync. The levels start as active, so a run that
    /// starts inside a vsync waits for the next one.
    fn waiting() -> Self {
        Self {
            prev_strobe: 1,
            prev_hsync: 1,
            prev_vsync: 1,
            ..Default::default()
        }
    }
}

/// The buffers that the raster sink kernel uses. A backend starts from these and
/// owns them afterwards. The default has no sink, and is valid to dispatch with.
pub(super) struct RasterBuffers {
    pub(super) params: RasterSinkParamsAll,
    pub(super) state: [RasterSinkState; MAX_RASTER_SINKS],
    pub(super) pixels: Vec<u8>,
}

impl Default for RasterBuffers {
    fn default() -> Self {
        Self {
            params: Default::default(),
            state: [RasterSinkState::waiting(); MAX_RASTER_SINKS],
            pixels: vec![0; 4],
        }
    }
}

impl RasterBuffers {
    /// Step every sink by one edge, on the CPU backend.
    pub(super) fn step_host(&mut self, states: &[u32]) {
        extern "C" {
            fn jq_raster_step_all_host(
                states: *const u32,
                raster_state: *mut RasterSinkState,
                params: *const RasterSinkParamsAll,
                pixels: *mut u8,
            );
        }
        // SAFETY: `RasterSinks::new` sized `pixels` for `params`, and resolved
        // the positions to bits of the output slot of `states`.
        unsafe {
            jq_raster_step_all_host(
                states.as_ptr(),
                self.state.as_mut_ptr(),
                &self.params,
                self.pixels.as_mut_ptr(),
            );
        }
    }
}

/// Copy the state of every sink out of a backend's buffer.
pub(super) fn state_from_bytes(bytes: &[u8]) -> [RasterSinkState; MAX_RASTER_SINKS] {
    let mut state = [RasterSinkState::default(); MAX_RASTER_SINKS];
    assert_eq!(bytes.len(), std::mem::size_of_val(&state));
    // SAFETY: same size, and every bit pattern is a valid `RasterSinkState`.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), state.as_mut_ptr() as *mut u8, bytes.len());
    }
    state
}

/// A finished frame, `width * height` pixels of one byte each.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Frame {
    index: u32,
    header: RasterFrameHeader,
    data_bits: u32,
    crc32: u32,
    pixels: Vec<u8>,
}

impl Frame {
    fn log_line(&self, sink: &str) -> String {
        let h = &self.header;
        serde_json::json!({
            "sink": sink,
            "frame": self.index,
            "end_edge": h.end_edge,
            "width": h.width,
            "height": h.height,
            "dropped": h.dropped,
            "crc32": format!("{:08x}", self.crc32),
        })
        .to_string()
    }

    fn socket_message(&self) -> Vec<u8> {
        let h = &self.header;
        let mut m = Vec::with_capacity(SOCKET_HEADER_LEN + self.pixels.len());
        m.extend_from_slice(SOCKET_MAGIC);
        m.extend_from_slice(&self.index.to_le_bytes());
        m.extend_from_slice(&h.end_edge.to_le_bytes());
        for v in [
            h.width,
            h.height,
            self.data_bits,
            h.dropped,
            self.crc32,
            self.pixels.len() as u32,
        ] {
            m.extend_from_slice(&v.to_le_bytes());
        }
        assert_eq!(m.len(), SOCKET_HEADER_LEN);
        m.extend_from_slice(&self.pixels);
        m
    }
}

/// Sends frames to one client at a time without blocking the simulation. A frame
/// is bigger than the socket's buffer, so it goes out over several batches. A
/// frame that finishes meanwhile is left out whole: the client sees a gap in the
/// frame numbers.
struct FrameSocket {
    socket: ClientSocket,
    pending: Vec<u8>,
    sent: usize,
    skipped: u32,
}

impl FrameSocket {
    fn new(path: PathBuf) -> std::io::Result<Self> {
        Ok(Self {
            socket: ClientSocket::bind(path)?,
            pending: Vec::new(),
            sent: 0,
            skipped: 0,
        })
    }

    fn send(&mut self, frame: &Frame) {
        if self.socket.client.is_none() {
            return;
        }
        if self.pending.is_empty() {
            self.pending = frame.socket_message();
            self.pump();
        } else {
            self.skipped += 1;
        }
    }

    /// Write as much of the pending frame as the client will take.
    fn pump(&mut self) {
        while self.sent < self.pending.len() {
            let Some(client) = self.socket.client.as_mut() else {
                break;
            };
            match client.write(&self.pending[self.sent..]) {
                Ok(n) if n > 0 => self.sent += n,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) if e.kind() == ErrorKind::WouldBlock => return,
                _ => {
                    self.socket.client = None;
                    if self.sent == 0 {
                        // It left before this frame. A new client may be waiting.
                        self.socket.accept();
                    }
                }
            }
        }
        self.pending.clear();
        self.sent = 0;
    }

    /// Give the client a moment to take the rest of the last frame.
    fn finish(&mut self) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !self.pending.is_empty() && std::time::Instant::now() < deadline {
            self.pump();
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
}

struct Sink {
    name: String,
    socket: Option<FrameSocket>,
    frame_log: Option<std::io::BufWriter<std::fs::File>>,
    /// Frames handed to the outputs, on the same count as the state's `frames`.
    delivered: u32,
}

/// Every raster sink of a run.
pub(super) struct RasterSinks {
    sinks: Vec<Sink>,
    /// What the backend starts from.
    buffers: RasterBuffers,
    /// What a checkpoint must match for its unfinished frame to be continued.
    fingerprint: String,
}

impl RasterSinks {
    pub(super) fn new(
        configs: &[RasterSinkConfig],
        aig: &AIG,
        netlistdb: &NetlistDB,
        script: &FlattenedScriptV1,
    ) -> Result<Self, String> {
        if configs.len() > MAX_RASTER_SINKS {
            return Err(format!("at most {MAX_RASTER_SINKS} raster sinks"));
        }
        let mut params = RasterSinkParamsAll {
            n_sinks: configs.len() as u32,
            ..Default::default()
        };
        let mut sinks = Vec::new();
        let mut logs = std::collections::BTreeSet::new();
        let mut pixel_bytes = 0u64;
        for (cfg, p) in configs.iter().zip(&mut params.sinks) {
            let err = |what: String| format!("raster sink `{}`: {what}", cfg.name);
            let resolve = |net: &str| {
                if let Some(value) = constant_net(aig, netlistdb, net) {
                    return Err(err(format!("net `{net}` is always {}", value as u32)));
                }
                trace_signals::resolve_to_state_pos(aig, netlistdb, script, net)
                    .ok_or_else(|| err(format!("net `{net}` not found")))
            };
            let frame_bytes = cfg.max_width as u64 * cfg.max_height as u64;
            let min_pixels = cfg.min_pixels.unwrap_or((frame_bytes / 2) as u32);
            if frame_bytes > MAX_FRAME_BYTES {
                return Err(err(format!(
                    "a frame may have {MAX_FRAME_BYTES} pixels at most"
                )));
            }
            if min_pixels < MIN_MIN_PIXELS || min_pixels as u64 > frame_bytes {
                return Err(err(format!(
                    "min_pixels is {min_pixels}, and must be from {MIN_MIN_PIXELS} to \
                     max_width * max_height"
                )));
            }
            if cfg.data.is_empty() || cfg.data.len() > MAX_RASTER_DATA_BITS {
                return Err(err(format!("needs 1 to {MAX_RASTER_DATA_BITS} data nets")));
            }
            *p = RasterSinkParams {
                state_size: script.effective_state_size(),
                strobe_pos: resolve(&cfg.strobe)?,
                hsync_pos: resolve(&cfg.hsync)?,
                vsync_pos: resolve(&cfg.vsync)?,
                hsync_invert: cfg.hsync_active_low as u32,
                vsync_invert: cfg.vsync_active_low as u32,
                n_data: cfg.data.len() as u32,
                max_width: cfg.max_width,
                max_height: cfg.max_height,
                min_pixels,
                pixel_offset: u32::try_from(pixel_bytes).expect("at most 4 * 8 * 16 MB"),
                data_const: 0,
                data_pos: [RASTER_CONST_POS; MAX_RASTER_DATA_BITS],
            };
            for (i, net) in cfg.data.iter().enumerate() {
                match constant_net(aig, netlistdb, net) {
                    Some(value) => p.data_const |= (value as u32) << i,
                    None => p.data_pos[i] = resolve(net)?,
                }
            }
            pixel_bytes += RASTER_SLOTS as u64 * frame_bytes;

            if let Some(path) = cfg.frame_log.as_ref().filter(|p| !logs.insert(*p)) {
                return Err(err(format!("another sink writes to {path}")));
            }
            let socket = (cfg.socket.as_ref())
                .map(|path| FrameSocket::new(path.into()).map_err(|e| err(format!("{path}: {e}"))))
                .transpose()?;
            let frame_log = (cfg.frame_log.as_ref())
                .map(|path| {
                    crate::sim::vcd_io::ensure_parent_dir(path.as_ref())
                        .and_then(|_| std::fs::File::create(path))
                        .map(std::io::BufWriter::new)
                        .map_err(|e| err(format!("{path}: {e}")))
                })
                .transpose()?;
            clilog::info!(
                "Raster sink `{}`: up to {}x{}, {} bits per pixel{}",
                cfg.name,
                cfg.max_width,
                cfg.max_height,
                cfg.data.len(),
                (cfg.socket.as_ref()).map_or(String::new(), |s| format!(", listening on {s}"))
            );
            sinks.push(Sink {
                name: cfg.name.clone(),
                socket,
                frame_log,
                delivered: 0,
            });
        }
        let mut buffers = RasterBuffers {
            params,
            ..Default::default()
        };
        buffers.pixels.resize((pixel_bytes as usize).max(4), 0);
        let geometry = |c: &RasterSinkConfig| {
            (
                (c.name.clone(), c.strobe.clone(), c.data.clone()),
                (c.hsync.clone(), c.hsync_active_low),
                (c.vsync.clone(), c.vsync_active_low),
                (c.max_width, c.max_height, c.min_pixels),
            )
        };
        Ok(Self {
            sinks,
            buffers,
            fingerprint: format!("{:?}", configs.iter().map(geometry).collect::<Vec<_>>()),
        })
    }

    /// The output-state positions that the sinks read.
    pub(super) fn positions(&self) -> impl Iterator<Item = u32> + '_ {
        let sinks = &self.buffers.params.sinks[..self.sinks.len()];
        sinks.iter().flat_map(|p| {
            let data = p.data_pos.into_iter().filter(|&p| p != RASTER_CONST_POS);
            [p.strobe_pos, p.hsync_pos, p.vsync_pos]
                .into_iter()
                .chain(data)
        })
    }

    /// What the backend starts from at `edge`. Call once, after any
    /// [`Self::restore`].
    pub(super) fn take_buffers(&mut self, edge: usize) -> RasterBuffers {
        for s in &mut self.buffers.state[..self.sinks.len()] {
            // 0 if a checkpoint's sinks differ, or it has none.
            assert!(s.edge == 0 || s.edge == edge as u64, "raster sink edge");
            s.edge = edge as u64;
        }
        RasterBuffers {
            params: self.buffers.params,
            state: self.buffers.state,
            pixels: std::mem::take(&mut self.buffers.pixels),
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.sinks.is_empty()
    }

    /// Hand the frames that the last batch finished to the outputs.
    pub(super) fn drain(&mut self, backend: &impl CosimBackend) {
        if self.is_empty() {
            return;
        }
        let state = backend.raster_state();
        for (i, sink) in self.sinks.iter_mut().enumerate() {
            let (s, p) = (&state[i], &self.buffers.params.sinks[i]);
            if let Some(socket) = &mut sink.socket {
                socket.socket.accept();
                socket.pump();
            }
            let finished = s.frames.wrapping_sub(sink.delivered) as usize;
            assert!(finished < RASTER_SLOTS, "the raster ring overflowed");
            for _ in 0..finished {
                let frame = read_frame(s, p, sink.delivered, backend.raster_pixels());
                sink.delivered = sink.delivered.wrapping_add(1);
                if let Some(log) = &mut sink.frame_log {
                    // Flushed per frame, so that a long run can be followed.
                    writeln!(log, "{}", frame.log_line(&sink.name))
                        .and_then(|_| log.flush())
                        .unwrap_or_else(|e| panic!("raster sink `{}`: frame log: {e}", sink.name));
                }
                if let Some(socket) = &mut sink.socket {
                    socket.send(&frame);
                }
            }
        }
    }

    /// Finish the outputs at the end of a run, and report what each sink saw.
    pub(super) fn finish(&mut self, backend: &impl CosimBackend) {
        if self.is_empty() {
            return;
        }
        let state = backend.raster_state();
        for (sink, s) in self.sinks.iter_mut().zip(&state) {
            let mut skipped = 0;
            if let Some(socket) = &mut sink.socket {
                socket.finish();
                skipped = socket.skipped;
            }
            clilog::info!(
                "Raster sink `{}`: {} frames, {} discarded as too small, {} not sent because \
                 the client was still reading{}",
                sink.name,
                s.frames,
                s.unstable,
                skipped,
                if s.synced == 0 {
                    "; vsync never went active"
                } else {
                    ""
                }
            );
        }
    }

    pub(super) fn save(&self, backend: &impl CosimBackend, blobs: &mut BlobMap) {
        if self.is_empty() {
            return;
        }
        blobs.insert("raster_config", self.fingerprint.clone().into_bytes());
        blobs.insert("raster_state", pod_slice_bytes(&backend.raster_state()));
        blobs.insert("raster_pixels", backend.raster_pixels().to_vec());
    }

    /// Continue from a checkpoint's unfinished frames. A checkpoint from a run
    /// with other sinks, or none, still restores: the sinks wait for a vsync.
    pub(super) fn restore(&mut self, blobs: &BlobMap) -> Result<(), CheckpointError> {
        if self.is_empty() {
            return Ok(());
        }
        let config = blobs.get("raster_config");
        if !config.is_ok_and(|b| b == self.fingerprint.as_bytes()) {
            clilog::info!("The checkpoint has other raster sinks or none; sinks wait for a vsync");
            return Ok(());
        }
        let mut state = pod_slice_bytes(&self.buffers.state);
        blobs.restore_into("raster_state", &mut state)?;
        self.buffers.state = state_from_bytes(&state);
        blobs.restore_into("raster_pixels", &mut self.buffers.pixels)?;
        for (sink, s) in self.sinks.iter_mut().zip(&self.buffers.state) {
            sink.delivered = s.frames;
        }
        Ok(())
    }
}

/// The value of a net that is tied to a constant. It has no state position.
fn constant_net(aig: &AIG, netlistdb: &NetlistDB, name: &str) -> Option<bool> {
    let net = trace_signals::resolve_net_id(netlistdb, name)?;
    let pin = netlistdb.net2pin.iter_set(net).next()?;
    match aig.pin2aigpin_iv[pin] {
        iv @ 0..=1 => Some(iv == 1),
        _ => None,
    }
}

/// Copy frame `index` out of a sink's ring.
fn read_frame(s: &RasterSinkState, p: &RasterSinkParams, index: u32, ring: &[u8]) -> Frame {
    let slot = index as usize % RASTER_SLOTS;
    let header = s.headers[slot];
    let stride = p.max_width as usize;
    let start = p.pixel_offset as usize + slot * stride * p.max_height as usize;
    let rows = ring[start..].chunks_exact(stride);
    let pixels: Vec<u8> = rows
        .take(header.height as usize)
        .flat_map(|row| &row[..header.width as usize])
        .copied()
        .collect();
    assert_eq!(pixels.len(), (header.width * header.height) as usize);
    Frame {
        index,
        header,
        data_bits: p.n_data,
        crc32: crc32fast::hash(&pixels),
        pixels,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::os::unix::net::UnixStream;

    const STROBE: u32 = 0;
    const HSYNC: u32 = 1;
    const VSYNC: u32 = 2;
    const DATA: u32 = 3;

    /// One sink of `width * height`, reading the bit positions above from a
    /// one-word output slot.
    fn sink(width: u32, height: u32, min_pixels: u32) -> RasterBuffers {
        let mut buffers = RasterBuffers::default();
        buffers.params.n_sinks = 1;
        buffers.params.sinks[0] = RasterSinkParams {
            state_size: 1,
            strobe_pos: STROBE,
            hsync_pos: HSYNC,
            vsync_pos: VSYNC,
            n_data: 2,
            max_width: width,
            max_height: height,
            min_pixels,
            data_pos: [DATA, DATA + 1, 0, 0, 0, 0, 0, 0],
            ..Default::default()
        };
        buffers.pixels = vec![0xEE; RASTER_SLOTS * (width * height) as usize];
        // One pixel with the syncs inactive.
        for word in [0, 1 << STROBE, 0] {
            buffers.step_host(&[0, word]);
        }
        buffers
    }

    /// Send one frame of `width * height` pixels of `value`.
    fn send(b: &mut RasterBuffers, width: u32, height: u32, value: u32) {
        for y in 0..height {
            for x in 0..width {
                let word = (value << DATA)
                    | (((x == 0) as u32) << HSYNC)
                    | (((x == 0 && y == 0) as u32) << VSYNC);
                b.step_host(&[0, word | 1 << STROBE]);
                b.step_host(&[0, word]);
            }
        }
    }

    fn frame(b: &RasterBuffers, index: u32) -> Frame {
        read_frame(&b.state[0], &b.params.sinks[0], index, &b.pixels)
    }

    #[test]
    fn a_frame_ends_at_the_next_vsync() {
        let mut b = sink(4, 3, 1);
        send(&mut b, 4, 3, 1);
        assert_eq!(b.state[0].frames, 0);
        send(&mut b, 4, 3, 2);
        assert_eq!(b.state[0].frames, 1);
        let f = frame(&b, 0);
        assert_eq!((f.header.width, f.header.height), (4, 3));
        assert_eq!(f.pixels, vec![1; 12]);
        // The strobe that ended it was the second frame's first.
        assert_eq!(f.header.end_edge, 3 + 24);
    }

    #[test]
    fn pixels_before_the_first_vsync_are_ignored() {
        let mut b = sink(4, 3, 1);
        for _ in 0..5 {
            b.step_host(&[0, 1 << STROBE | 1 << DATA]);
            b.step_host(&[0, 0]);
        }
        assert_eq!((b.state[0].synced, b.state[0].pixels), (0, 0));
        send(&mut b, 4, 3, 1);
        send(&mut b, 4, 3, 1);
        assert_eq!(b.state[0].frames, 1);
        assert_eq!(frame(&b, 0).header.pixels, 12);
    }

    #[test]
    fn a_sink_that_starts_inside_a_vsync_waits_for_the_next() {
        let mut b = sink(4, 3, 1);
        b.state[0] = RasterSinkState::waiting();
        for _ in 0..5 {
            b.step_host(&[0, 1 << VSYNC | 1 << STROBE]);
            b.step_host(&[0, 1 << VSYNC]);
        }
        assert_eq!(b.state[0].synced, 0);
        b.step_host(&[0, 1 << STROBE]);
        b.step_host(&[0, 0]);
        send(&mut b, 4, 3, 1);
        assert_eq!((b.state[0].synced, b.state[0].frames), (1, 0));
    }

    #[test]
    fn a_constant_data_bit_keeps_its_place() {
        let mut b = sink(4, 3, 1);
        let p = &mut b.params.sinks[0];
        (p.n_data, p.data_const) = (3, 0b010);
        p.data_pos[..3].copy_from_slice(&[DATA, RASTER_CONST_POS, DATA + 1]);
        send(&mut b, 4, 3, 0b10);
        send(&mut b, 4, 3, 0);
        assert_eq!(frame(&b, 0).pixels, vec![0b110; 12]);
    }

    #[test]
    fn pixels_outside_the_frame_are_counted_not_written() {
        let mut b = sink(4, 3, 1);
        send(&mut b, 6, 5, 3);
        send(&mut b, 6, 5, 3);
        let f = frame(&b, 0);
        assert_eq!((f.header.width, f.header.height), (4, 3));
        assert_eq!((f.header.pixels, f.header.dropped), (12, 30 - 12));
        // Slots after the second one, which is being filled, are untouched.
        assert!(b.pixels[24..].iter().all(|&p| p == 0xEE));
    }

    #[test]
    fn a_short_line_is_padded_with_zeros() {
        let mut b = sink(4, 2, 1);
        let step = |b: &mut RasterBuffers, word| {
            b.step_host(&[0, word | 1 << STROBE | 3 << DATA]);
            b.step_host(&[0, word]);
        };
        // A line of 2 pixels, a line of 4, then the next frame.
        step(&mut b, 1 << VSYNC | 1 << HSYNC);
        step(&mut b, 0);
        step(&mut b, 1 << HSYNC);
        (0..3).for_each(|_| step(&mut b, 0));
        step(&mut b, 1 << VSYNC | 1 << HSYNC);
        assert_eq!(frame(&b, 0).pixels, [3, 3, 0, 0, 3, 3, 3, 3]);
    }

    #[test]
    fn small_frames_are_discarded() {
        let mut b = sink(4, 3, 12);
        send(&mut b, 4, 1, 1);
        send(&mut b, 4, 3, 2);
        send(&mut b, 4, 3, 3);
        assert_eq!((b.state[0].unstable, b.state[0].frames), (1, 1));
        assert_eq!(frame(&b, 0).pixels, vec![2; 12]);
    }

    #[test]
    fn the_ring_wraps() {
        let mut b = sink(4, 3, 1);
        for i in 0..=RASTER_SLOTS as u32 + 1 {
            send(&mut b, 4, 3, i % 4);
        }
        assert_eq!(b.state[0].frames, RASTER_SLOTS as u32 + 1);
        for i in 2..=RASTER_SLOTS as u32 {
            assert_eq!(frame(&b, i).pixels, vec![(i % 4) as u8; 12]);
        }
    }

    fn big_frame(index: u32) -> Frame {
        let pixels = vec![index as u8; 1 << 20];
        Frame {
            index,
            header: RasterFrameHeader {
                width: 1024,
                height: 1024,
                ..Default::default()
            },
            data_bits: 8,
            crc32: crc32fast::hash(&pixels),
            pixels,
        }
    }

    #[test]
    fn a_slow_client_misses_whole_frames() {
        let dir = std::env::temp_dir().join(format!("jq-raster-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("frames.sock");
        let mut socket = FrameSocket::new(path.clone()).unwrap();
        let mut client = UnixStream::connect(&path).unwrap();
        socket.socket.accept();
        socket.send(&big_frame(0));
        // The client hasn't read yet, so this one is left out.
        socket.send(&big_frame(1));
        assert_eq!(socket.skipped, 1);

        let read_message = |socket: &mut FrameSocket, client: &mut UnixStream| {
            let mut message = vec![0; SOCKET_HEADER_LEN + (1 << 20)];
            std::thread::scope(|s| {
                let reader = s.spawn(|| client.read_exact(&mut message).unwrap());
                socket.finish();
                reader.join().unwrap();
            });
            message
        };
        assert_eq!(
            read_message(&mut socket, &mut client),
            big_frame(0).socket_message()
        );
        socket.send(&big_frame(2));
        assert_eq!(
            read_message(&mut socket, &mut client),
            big_frame(2).socket_message()
        );

        // Another run can't take the path while this one listens.
        assert!(FrameSocket::new(path.clone()).is_err());

        // A client that connects after the first one left gets the next frame.
        drop(client);
        client = UnixStream::connect(&path).unwrap();
        socket.send(&big_frame(3));
        assert_eq!(
            read_message(&mut socket, &mut client),
            big_frame(3).socket_message()
        );

        drop(client);
        socket.send(&big_frame(4));
        assert!(socket.socket.client.is_none() && socket.pending.is_empty());
        drop(socket);
        assert!(!path.exists());
        std::fs::remove_dir(&dir).unwrap();
    }
}
