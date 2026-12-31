// SPDX-FileCopyrightText: Copyright (c) 2026 ChipFlow
// SPDX-License-Identifier: Apache-2.0
//! Cosim checkpoint and restore (Decision 0024).
//!
//! A checkpoint is a directory holding a JSON `manifest.json` and one raw
//! `.bin` file per state blob. The manifest carries the format version, the
//! backend name, the edge the checkpoint was taken at, hashes of the compiled
//! script and of the simulation-relevant config, the CPU-side model states, and
//! the CDC jitter PRNG positions. The design state and SRAM contents are keyed by
//! AIG pin and SRAM cell (see [`DesignLayout`]), so they don't depend on how the
//! run partitioned the design. The GPU peripheral state and backing stores are
//! the backend's own blobs, written in its native layout.
//!
//! Restore rejects a checkpoint whose format version, backend, design hash or
//! config hash differs from the run that loads it. The format is not a stable
//! contract across Jacquard versions.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};

use rand_chacha::ChaCha8Rng;
use serde::{Deserialize, Serialize};

use super::CosimBackend;
use crate::aig::{DriverType, RAMBlock, AIG, DFF};
use crate::flatten::FlattenedScriptV1;
use crate::sim::models::PeripheralModel;
use crate::testbench::{ClockConfig, TestbenchConfig};

/// Version of the on-disk layout. Bump on any change to the manifest schema
/// or to the meaning of a blob.
pub(crate) const FORMAT_VERSION: u32 = 1;

/// File name of the manifest inside a checkpoint directory.
pub(crate) const MANIFEST_FILE: &str = "manifest.json";

/// Everything that can go wrong saving or loading a checkpoint.
#[derive(Debug)]
pub enum CheckpointError {
    /// Reading or writing a file failed.
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    /// The manifest could not be parsed or serialised.
    Manifest { path: PathBuf, message: String },
    /// The checkpoint was written by a different format version.
    FormatVersion { found: u32, expected: u32 },
    /// The checkpoint was taken on a different backend.
    Backend { found: String, expected: String },
    /// The design's state-carrying pins or SRAM cells differ.
    DesignMismatch { found: String, expected: String },
    /// The simulation-relevant config differs.
    ConfigMismatch { found: String, expected: String },
    /// A blob the backend needs is not in the checkpoint.
    MissingBlob(String),
    /// A blob has the wrong size for this run's buffers.
    BlobSize {
        name: String,
        found: usize,
        expected: usize,
    },
    /// A blob's contents don't match the checksum in the manifest.
    BlobChecksum(String),
    /// The run uses something checkpointing can't capture.
    Unsupported(String),
}

impl fmt::Display for CheckpointError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CheckpointError::Io { path, source } => {
                write!(f, "checkpoint: I/O error on {}: {source}", path.display())
            }
            CheckpointError::Manifest { path, message } => {
                write!(f, "checkpoint: bad manifest {}: {message}", path.display())
            }
            CheckpointError::FormatVersion { found, expected } => write!(
                f,
                "checkpoint: format version {found} is not supported (this build reads \
                 version {expected}); re-create the checkpoint with this Jacquard"
            ),
            CheckpointError::Backend { found, expected } => write!(
                f,
                "checkpoint: taken on the `{found}` backend, but this run uses `{expected}`; \
                 checkpoints restore only on the backend that wrote them"
            ),
            CheckpointError::DesignMismatch { found, expected } => write!(
                f,
                "checkpoint: design differs (checkpoint {found}, this run {expected}); \
                 restore with the same netlist, top module, --xprop setting and --trace-signals list"
            ),
            CheckpointError::ConfigMismatch { found, expected } => write!(
                f,
                "checkpoint: simulation config differs (checkpoint config hash {found}, this \
                 run {expected}); clocks, reset, UARTs, QSPI memories and CPU models must \
                 match the run that wrote the checkpoint"
            ),
            CheckpointError::MissingBlob(name) => {
                write!(f, "checkpoint: missing state blob `{name}`")
            }
            CheckpointError::BlobSize {
                name,
                found,
                expected,
            } => write!(
                f,
                "checkpoint: state blob `{name}` is {found} bytes, this run expects {expected}"
            ),
            CheckpointError::BlobChecksum(name) => write!(
                f,
                "checkpoint: state blob `{name}` does not match its checksum (corrupt file?)"
            ),
            CheckpointError::Unsupported(what) => write!(f, "checkpoint: {what}"),
        }
    }
}

impl std::error::Error for CheckpointError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            CheckpointError::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

fn io_err(path: &Path) -> impl FnOnce(std::io::Error) -> CheckpointError + '_ {
    move |source| CheckpointError::Io {
        path: path.to_path_buf(),
        source,
    }
}

// ── Stable hashing ──────────────────────────────────────────────────────────

/// FNV-1a 64-bit. Stable across runs and platforms (unlike `DefaultHasher`),
/// which is what a hash stored on disk needs. Not cryptographic: it guards
/// against restoring into the wrong design, not against tampering.
#[derive(Clone)]
pub(crate) struct StableHasher(u64);

impl StableHasher {
    pub(crate) fn new() -> Self {
        StableHasher(0xcbf2_9ce4_8422_2325)
    }
    pub(crate) fn bytes(&mut self, b: &[u8]) {
        for &byte in b {
            self.0 ^= byte as u64;
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    pub(crate) fn u32(&mut self, v: u32) {
        self.bytes(&v.to_le_bytes());
    }
    pub(crate) fn u64(&mut self, v: u64) {
        self.bytes(&v.to_le_bytes());
    }
    pub(crate) fn usize(&mut self, v: usize) {
        self.u64(v as u64);
    }
    /// Length-prefixed, so `("ab", "c")` and `("a", "bc")` hash differently.
    pub(crate) fn str(&mut self, s: &str) {
        self.u64(s.len() as u64);
        self.bytes(s.as_bytes());
    }
    pub(crate) fn finish_hex(&self) -> String {
        format!("{:016x}", self.0)
    }
}

// ── Layout-independent design state ─────────────────────────────────────────

/// Words of SRAM backing storage per SRAM cell.
const SRAM_WORDS_PER_CELL: usize = 1 << crate::aigpdk::AIGPDK_SRAM_ADDR_WIDTH;

/// Key tag for an `input_map` entry (primary input, DFF Q, SRAM read data).
const KEY_INPUT: u64 = 0;
/// Key tag for an `output_map` entry (primary output, DFF D, SRAM read data).
const KEY_OUTPUT: u64 = 1 << 63;

/// Maps the design's persistent state between the state buffer and a
/// checkpoint by AIG pin rather than by buffer position.
///
/// The same netlist lands its flops and SRAMs at different state positions and
/// storage offsets when the block count, the level split or the partitioner
/// changes. A checkpoint keyed by position would restore only into a run that
/// partitioned identically. Keying by the AIG
/// pins in the script's `input_map` and `output_map` and by SRAM cell id makes a
/// checkpoint independent of the partitioning, so it also survives a change of
/// `--num-blocks` or `--level-split`.
///
/// The keyed positions cover every bit that carries state across an edge: the
/// DFF Qs (which share their D's position), the SRAM read-data latches, the
/// primary inputs, and the primary outputs the VCD writers read. Unkeyed
/// positions hold stage-to-stage intermediates, which every edge rewrites
/// before reading, and padding.
pub(crate) struct DesignLayout {
    /// Sorted `(key, position)` pairs; the key is a tag bit plus the AIG pin.
    entries: Vec<(u64, u32)>,
    /// `(cell id, storage offset)` sorted by cell id.
    sram_cells: Vec<(u64, u32)>,
    xprop: bool,
    /// X-mask word offset within a slot (`reg_io_state_size`).
    rio: usize,
    /// Words per state slot.
    state_size: usize,
    sram_len: usize,
}

impl DesignLayout {
    pub(crate) fn new(script: &FlattenedScriptV1) -> Self {
        let mut entries: Vec<(u64, u32)> = script
            .input_map
            .iter()
            .map(|(&pin, &pos)| (KEY_INPUT | pin as u64, pos))
            .chain(
                script
                    .output_map
                    .iter()
                    .map(|(&pin, &pos)| (KEY_OUTPUT | pin as u64, pos)),
            )
            .collect();
        entries.sort_unstable();
        let mut sram_cells: Vec<(u64, u32)> = script
            .sram_cell_storage_offsets
            .iter()
            .map(|(&cell, &off)| (cell as u64, off))
            .collect();
        sram_cells.sort_unstable();
        let sram_len = script.sram_storage_size as usize;
        for &(cell, off) in &sram_cells {
            assert!(
                off as usize + SRAM_WORDS_PER_CELL <= sram_len,
                "SRAM cell {cell} storage at {off} overruns sram_storage_size {sram_len}"
            );
        }
        let rio = script.reg_io_state_size as usize;
        let state_size = script.effective_state_size() as usize;
        for &(key, pos) in &entries {
            assert!(
                (pos as usize >> 5) < rio,
                "state key {key:#x} at bit {pos} is outside the reg/io section ({rio} words)"
            );
        }
        DesignLayout {
            entries,
            sram_cells,
            xprop: script.xprop_enabled,
            rio,
            state_size,
            sram_len,
        }
    }

    /// Hash the keyed state: which pins and SRAM cells carry state, and
    /// whether X-masks are on. It says nothing about the logic between them;
    /// see [`design_hash`].
    fn hash_into(&self, h: &mut StableHasher) {
        h.u32(self.xprop as u32);
        h.u64(self.entries.len() as u64);
        for &(key, _) in &self.entries {
            h.u64(key);
        }
        h.u64(self.sram_cells.len() as u64);
        for &(cell, _) in &self.sram_cells {
            h.u64(cell);
        }
    }

    /// Save the design state and SRAM contents. `state` is the full
    /// `[input | output]` buffer; `sram_xmask` is read only under xprop.
    pub(crate) fn capture(
        &self,
        state: &[u32],
        sram: &[u32],
        sram_xmask: &[u32],
        blobs: &mut BlobMap,
    ) {
        assert_eq!(state.len(), 2 * self.state_size, "state buffer size");
        assert_eq!(sram.len(), self.sram_len, "SRAM size");
        assert!(
            !self.xprop || sram_xmask.len() >= self.sram_len,
            "sram_xmask size"
        );
        let bit = |slot: usize, word_off: usize, pos: u32| -> u8 {
            let w = slot * self.state_size + word_off + (pos >> 5) as usize;
            ((state[w] >> (pos & 31)) & 1) as u8
        };
        // One byte per key: bit 0 input value, 1 output value, 2 input X,
        // 3 output X.
        let mut bits = Vec::with_capacity(self.entries.len());
        let mut keys = Vec::with_capacity(self.entries.len() * 8);
        for &(key, pos) in &self.entries {
            let mut b = bit(0, 0, pos) | bit(1, 0, pos) << 1;
            if self.xprop {
                b |= bit(0, self.rio, pos) << 2 | bit(1, self.rio, pos) << 3;
            }
            bits.push(b);
            keys.extend_from_slice(&key.to_le_bytes());
        }
        blobs.insert("design_keys", keys);
        blobs.insert("design_state", bits);

        let mut cells = Vec::with_capacity(self.sram_cells.len() * 8);
        let mut data = Vec::with_capacity(self.sram_cells.len() * SRAM_WORDS_PER_CELL);
        let mut xmask = Vec::new();
        for &(cell, off) in &self.sram_cells {
            cells.extend_from_slice(&cell.to_le_bytes());
            let r = off as usize..off as usize + SRAM_WORDS_PER_CELL;
            data.extend_from_slice(&sram[r.clone()]);
            if self.xprop {
                xmask.extend_from_slice(&sram_xmask[r]);
            }
        }
        blobs.insert("sram_cells", cells);
        blobs.insert_u32s("sram", &data);
        if self.xprop {
            blobs.insert_u32s("sram_xmask", &xmask);
        }
    }

    /// Restore the design state into `state`, a freshly initialised
    /// `[input | output]` buffer. Unkeyed positions keep their initial values.
    pub(crate) fn apply_state(
        &self,
        blobs: &BlobMap,
        state: &mut [u32],
    ) -> Result<(), CheckpointError> {
        assert_eq!(state.len(), 2 * self.state_size, "state buffer size");
        let keys = blobs.get("design_keys")?;
        let ours: Vec<u8> = self
            .entries
            .iter()
            .flat_map(|&(key, _)| key.to_le_bytes())
            .collect();
        if keys != ours.as_slice() {
            return Err(CheckpointError::DesignMismatch {
                found: format!("{} state keys", keys.len() / 8),
                expected: format!("{} state keys", self.entries.len()),
            });
        }
        let bits = blobs.get("design_state")?;
        if bits.len() != self.entries.len() {
            return Err(CheckpointError::BlobSize {
                name: "design_state".to_string(),
                found: bits.len(),
                expected: self.entries.len(),
            });
        }
        let mut set = |slot: usize, word_off: usize, pos: u32, v: u8| {
            let w = slot * self.state_size + word_off + (pos >> 5) as usize;
            let m = 1u32 << (pos & 31);
            if v != 0 {
                state[w] |= m;
            } else {
                state[w] &= !m;
            }
        };
        for (&(_, pos), &b) in self.entries.iter().zip(bits) {
            set(0, 0, pos, b & 1);
            set(1, 0, pos, b >> 1 & 1);
            if self.xprop {
                set(0, self.rio, pos, b >> 2 & 1);
                set(1, self.rio, pos, b >> 3 & 1);
            }
        }
        Ok(())
    }

    /// Restore SRAM contents into backend storage.
    pub(crate) fn apply_sram(
        &self,
        blobs: &BlobMap,
        sram: &mut [u32],
    ) -> Result<(), CheckpointError> {
        self.apply_sram_plane(blobs, "sram", sram)
    }

    /// Restore SRAM X-masks into backend storage. A no-op without xprop, when
    /// the backend's X-mask is a one-word dummy. Backends size the X-mask
    /// `max(1, sram_storage_size)`, so only its first `sram_len` words count.
    pub(crate) fn apply_sram_xmask(
        &self,
        blobs: &BlobMap,
        sram_xmask: &mut [u32],
    ) -> Result<(), CheckpointError> {
        if !self.xprop {
            return Ok(());
        }
        assert!(sram_xmask.len() >= self.sram_len, "sram_xmask size");
        self.apply_sram_plane(blobs, "sram_xmask", &mut sram_xmask[..self.sram_len])
    }

    fn apply_sram_plane(
        &self,
        blobs: &BlobMap,
        name: &str,
        dst: &mut [u32],
    ) -> Result<(), CheckpointError> {
        assert_eq!(dst.len(), self.sram_len, "{name} size");
        let cells = blobs.get("sram_cells")?;
        let ours: Vec<u8> = self
            .sram_cells
            .iter()
            .flat_map(|&(cell, _)| cell.to_le_bytes())
            .collect();
        if cells != ours.as_slice() {
            return Err(CheckpointError::DesignMismatch {
                found: format!("{} SRAM cells", cells.len() / 8),
                expected: format!("{} SRAM cells", self.sram_cells.len()),
            });
        }
        let data = blobs.get_u32s(name, self.sram_cells.len() * SRAM_WORDS_PER_CELL)?;
        for (chunk, &(_, off)) in data.chunks_exact(SRAM_WORDS_PER_CELL).zip(&self.sram_cells) {
            dst[off as usize..off as usize + SRAM_WORDS_PER_CELL].copy_from_slice(chunk);
        }
        Ok(())
    }
}

// ── Blob map ────────────────────────────────────────────────────────────────

/// Named raw state blobs. A backend fills one on save and reads from one on
/// restore; the names are the backend's own (`state`, `sram`, `flash_data`…).
#[derive(Default)]
pub(crate) struct BlobMap(BTreeMap<String, Vec<u8>>);

impl BlobMap {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Add a blob. Names must be unique and file-name safe.
    pub(crate) fn insert(&mut self, name: &str, bytes: Vec<u8>) {
        assert!(
            !name.is_empty()
                && name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'.'),
            "checkpoint blob name `{name}` must be [A-Za-z0-9_.]+"
        );
        let prev = self.0.insert(name.to_string(), bytes);
        assert!(prev.is_none(), "duplicate checkpoint blob `{name}`");
    }

    /// Add a `u32` slice as little-endian bytes.
    pub(crate) fn insert_u32s(&mut self, name: &str, words: &[u32]) {
        let mut bytes = Vec::with_capacity(words.len() * 4);
        for w in words {
            bytes.extend_from_slice(&w.to_le_bytes());
        }
        self.insert(name, bytes);
    }

    pub(crate) fn get(&self, name: &str) -> Result<&[u8], CheckpointError> {
        self.0
            .get(name)
            .map(|v| v.as_slice())
            .ok_or_else(|| CheckpointError::MissingBlob(name.to_string()))
    }

    /// Copy blob `name` into `dst`, which must be exactly the blob's size.
    pub(crate) fn restore_into(&self, name: &str, dst: &mut [u8]) -> Result<(), CheckpointError> {
        let src = self.get(name)?;
        if src.len() != dst.len() {
            return Err(CheckpointError::BlobSize {
                name: name.to_string(),
                found: src.len(),
                expected: dst.len(),
            });
        }
        dst.copy_from_slice(src);
        Ok(())
    }

    /// Copy a little-endian `u32` blob into `dst`.
    pub(crate) fn restore_u32s(&self, name: &str, dst: &mut [u32]) -> Result<(), CheckpointError> {
        let src = self.get(name)?;
        if src.len() != dst.len() * 4 {
            return Err(CheckpointError::BlobSize {
                name: name.to_string(),
                found: src.len(),
                expected: dst.len() * 4,
            });
        }
        for (d, chunk) in dst.iter_mut().zip(src.chunks_exact(4)) {
            *d = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        }
        Ok(())
    }

    /// Read a little-endian `u32` blob of exactly `n` words.
    pub(crate) fn get_u32s(&self, name: &str, n: usize) -> Result<Vec<u32>, CheckpointError> {
        let mut out = vec![0u32; n];
        self.restore_u32s(name, &mut out)?;
        Ok(out)
    }

    pub(crate) fn total_bytes(&self) -> usize {
        self.0.values().map(|v| v.len()).sum()
    }
}

// ── PRNG state ──────────────────────────────────────────────────────────────

/// Position of one ChaCha8 stream: the seed, the stream id and the word
/// position fully determine every later draw. `word_pos` is a `u128`, kept as
/// a decimal string because JSON numbers don't round-trip 128 bits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RngState {
    pub seed: String,
    pub stream: u64,
    pub word_pos: String,
}

impl RngState {
    pub(crate) fn capture(rng: &ChaCha8Rng) -> Self {
        let seed: String = rng.get_seed().iter().map(|b| format!("{b:02x}")).collect();
        RngState {
            seed,
            stream: rng.get_stream(),
            word_pos: rng.get_word_pos().to_string(),
        }
    }

    pub(crate) fn rebuild(&self) -> Result<ChaCha8Rng, CheckpointError> {
        use rand::SeedableRng;
        let bad = |what: &str| CheckpointError::Unsupported(format!("bad PRNG state: {what}"));
        if self.seed.len() != 64 {
            return Err(bad("seed must be 64 hex digits"));
        }
        let mut seed = [0u8; 32];
        for (i, b) in seed.iter_mut().enumerate() {
            *b = u8::from_str_radix(&self.seed[2 * i..2 * i + 2], 16)
                .map_err(|_| bad("seed is not hex"))?;
        }
        let word_pos: u128 = self
            .word_pos
            .parse()
            .map_err(|_| bad("word_pos is not a u128"))?;
        let mut rng = ChaCha8Rng::from_seed(seed);
        rng.set_stream(self.stream);
        rng.set_word_pos(word_pos);
        Ok(rng)
    }
}

/// One CPU-side peripheral model's saved state.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ModelState {
    pub name: String,
    pub state: serde_json::Value,
}

// ── Manifest and on-disk layout ─────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BlobEntry {
    name: String,
    file: String,
    len: u64,
    fnv1a64: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Manifest {
    format_version: u32,
    jacquard_version: String,
    backend: String,
    design_hash: String,
    config_hash: String,
    /// Scheduler edges already simulated; the resumed run's first edge.
    edge: u64,
    schedule_offset: u64,
    edges_per_period: u64,
    /// One entry per clock domain; `None` for domains without jitter.
    rngs: Vec<Option<RngState>>,
    models: Vec<ModelState>,
    blobs: Vec<BlobEntry>,
}

/// A checkpoint in memory: the header fields plus the backend's blobs.
pub(crate) struct Checkpoint {
    pub backend: String,
    pub design_hash: String,
    pub config_hash: String,
    pub edge: u64,
    pub schedule_offset: u64,
    pub edges_per_period: u64,
    pub rngs: Vec<Option<RngState>>,
    pub models: Vec<ModelState>,
    pub blobs: BlobMap,
}

fn blob_hash(bytes: &[u8]) -> String {
    let mut h = StableHasher::new();
    h.bytes(bytes);
    h.finish_hex()
}

impl Checkpoint {
    /// Write the checkpoint into directory `dir`, creating it if needed. The
    /// manifest is written last, so a directory without one is incomplete.
    /// Returns the total bytes written.
    pub(crate) fn write(&self, dir: &Path) -> Result<u64, CheckpointError> {
        std::fs::create_dir_all(dir).map_err(io_err(dir))?;
        let mut entries = Vec::with_capacity(self.blobs.0.len());
        let mut total = 0u64;
        for (name, bytes) in &self.blobs.0 {
            let file = format!("{name}.bin");
            let path = dir.join(&file);
            std::fs::write(&path, bytes).map_err(io_err(&path))?;
            total += bytes.len() as u64;
            entries.push(BlobEntry {
                name: name.clone(),
                file,
                len: bytes.len() as u64,
                fnv1a64: blob_hash(bytes),
            });
        }
        let manifest = Manifest {
            format_version: FORMAT_VERSION,
            jacquard_version: env!("CARGO_PKG_VERSION").to_string(),
            backend: self.backend.clone(),
            design_hash: self.design_hash.clone(),
            config_hash: self.config_hash.clone(),
            edge: self.edge,
            schedule_offset: self.schedule_offset,
            edges_per_period: self.edges_per_period,
            rngs: self.rngs.clone(),
            models: self.models.clone(),
            blobs: entries,
        };
        let path = dir.join(MANIFEST_FILE);
        let json =
            serde_json::to_string_pretty(&manifest).map_err(|e| CheckpointError::Manifest {
                path: path.clone(),
                message: e.to_string(),
            })?;
        std::fs::write(&path, json).map_err(io_err(&path))?;
        Ok(total)
    }

    /// Read a checkpoint directory, checking the format version and every
    /// blob's length and checksum.
    pub(crate) fn read(dir: &Path) -> Result<Self, CheckpointError> {
        let path = dir.join(MANIFEST_FILE);
        let text = std::fs::read_to_string(&path).map_err(io_err(&path))?;
        // Check the version before the full schema, so an old or new layout
        // reports a version error rather than a parse error.
        let raw: serde_json::Value =
            serde_json::from_str(&text).map_err(|e| CheckpointError::Manifest {
                path: path.clone(),
                message: e.to_string(),
            })?;
        let found = raw
            .get("format_version")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| CheckpointError::Manifest {
                path: path.clone(),
                message: "no `format_version`".to_string(),
            })?;
        if found != FORMAT_VERSION as u64 {
            return Err(CheckpointError::FormatVersion {
                found: found as u32,
                expected: FORMAT_VERSION,
            });
        }
        let manifest: Manifest =
            serde_json::from_value(raw).map_err(|e| CheckpointError::Manifest {
                path: path.clone(),
                message: e.to_string(),
            })?;
        let mut blobs = BlobMap::new();
        for entry in &manifest.blobs {
            // The file name is ours (`<name>.bin`); reject anything else so a
            // hand-edited manifest can't point outside the directory.
            if entry.file != format!("{}.bin", entry.name) {
                return Err(CheckpointError::Manifest {
                    path: path.clone(),
                    message: format!("blob `{}` has unexpected file `{}`", entry.name, entry.file),
                });
            }
            let bpath = dir.join(&entry.file);
            let bytes = std::fs::read(&bpath).map_err(io_err(&bpath))?;
            if bytes.len() as u64 != entry.len {
                return Err(CheckpointError::BlobSize {
                    name: entry.name.clone(),
                    found: bytes.len(),
                    expected: entry.len as usize,
                });
            }
            if blob_hash(&bytes) != entry.fnv1a64 {
                return Err(CheckpointError::BlobChecksum(entry.name.clone()));
            }
            blobs.insert(&entry.name, bytes);
        }
        Ok(Checkpoint {
            backend: manifest.backend,
            design_hash: manifest.design_hash,
            config_hash: manifest.config_hash,
            edge: manifest.edge,
            schedule_offset: manifest.schedule_offset,
            edges_per_period: manifest.edges_per_period,
            rngs: manifest.rngs,
            models: manifest.models,
            blobs,
        })
    }

    /// Check that this checkpoint belongs to the run about to load it.
    pub(crate) fn validate(
        &self,
        backend: &str,
        design_hash: &str,
        config_hash: &str,
        edges_per_period: usize,
    ) -> Result<(), CheckpointError> {
        if self.backend != backend {
            return Err(CheckpointError::Backend {
                found: self.backend.clone(),
                expected: backend.to_string(),
            });
        }
        if self.design_hash != design_hash {
            return Err(CheckpointError::DesignMismatch {
                found: format!("design hash {}", self.design_hash),
                expected: format!("design hash {design_hash}"),
            });
        }
        if self.config_hash != config_hash {
            return Err(CheckpointError::ConfigMismatch {
                found: self.config_hash.clone(),
                expected: config_hash.to_string(),
            });
        }
        // Implied by the config hash (the schedule is hashed); kept as a
        // direct check because a wrong offset would silently mis-clock.
        if self.edges_per_period != edges_per_period as u64
            || self.schedule_offset >= self.edges_per_period
        {
            return Err(CheckpointError::Unsupported(format!(
                "schedule position {} of {} doesn't fit this run's {}-edge schedule",
                self.schedule_offset, self.edges_per_period, edges_per_period
            )));
        }
        Ok(())
    }
}

// ── When and where to checkpoint ────────────────────────────────────────────

/// The checkpoint edges a run takes and the path each is written to.
pub(crate) struct CheckpointPlan {
    path: PathBuf,
    at: BTreeSet<usize>,
    every: Option<usize>,
    /// True when the run can take more than one checkpoint, so each needs
    /// its own path.
    multiple: bool,
}

impl CheckpointPlan {
    /// `at` edges and `every` must be positive; edge 0 is the initial state,
    /// which a fresh run reproduces without a checkpoint.
    pub(crate) fn new(
        path: PathBuf,
        at: &[usize],
        every: Option<usize>,
    ) -> Result<Self, CheckpointError> {
        if at.contains(&0) {
            return Err(CheckpointError::Unsupported(
                "--checkpoint-at 0 is the initial state; use an edge > 0".to_string(),
            ));
        }
        if every == Some(0) {
            return Err(CheckpointError::Unsupported(
                "--checkpoint-every must be > 0".to_string(),
            ));
        }
        if at.is_empty() && every.is_none() {
            return Err(CheckpointError::Unsupported(
                "--checkpoint-out needs --checkpoint-at or --checkpoint-every".to_string(),
            ));
        }
        let at: BTreeSet<usize> = at.iter().copied().collect();
        let multiple = every.is_some() || at.len() > 1;
        Ok(CheckpointPlan {
            path,
            at,
            every,
            multiple,
        })
    }

    /// The first checkpoint edge strictly after `tick`, if any.
    pub(crate) fn next_after(&self, tick: usize) -> Option<usize> {
        let from_at = self.at.range(tick + 1..).next().copied();
        let from_every = self.every.map(|n| (tick / n + 1) * n);
        match (from_at, from_every) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Directory for the checkpoint taken at `edge`. `{edge}` in the path is
    /// replaced by the edge number. Without it, a run that takes one
    /// checkpoint writes the path as given, and a run that can take several
    /// appends `-<edge>`.
    pub(crate) fn path_for(&self, edge: usize) -> PathBuf {
        let s = self.path.to_string_lossy();
        if s.contains("{edge}") {
            PathBuf::from(s.replace("{edge}", &edge.to_string()))
        } else if self.multiple {
            let mut os = self.path.clone().into_os_string();
            os.push(format!("-{edge}"));
            PathBuf::from(os)
        } else {
            self.path.clone()
        }
    }
}

/// Hash of the design, for checkpoint validation: the state it carries and the
/// logic that computes the next state. Two runs with the same hash can exchange
/// checkpoints whatever their partitioning.
///
/// The logic matters as much as the state pins. Editing a gate without adding or
/// removing one leaves every AIG pin number alone, so a hash of the state pins
/// would accept a checkpoint from a design that behaves differently. Primary
/// outputs, `$display` and `$finish` nodes only observe, so they aren't hashed
/// as logic (a pin they add to the state is covered by the layout).
pub(super) fn design_hash(layout: &DesignLayout, aig: &AIG) -> String {
    let mut h = StableHasher::new();
    layout.hash_into(&mut h);
    h.usize(aig.drivers.len());
    for driver in &aig.drivers {
        let (tag, a, b) = match *driver {
            DriverType::AndGate(a, b) => (0, a, b),
            DriverType::InputPort(pin) => (1, pin, 0),
            DriverType::InputClockFlag(pin, edge) => (2, pin, edge as usize),
            DriverType::DFF(cell) => (3, cell, 0),
            DriverType::SRAM(cell) => (4, cell, 0),
            DriverType::Tie0 => (5, 0, 0),
        };
        h.u32(tag);
        h.usize(a);
        h.usize(b);
    }
    // Destructured without `..`, so a new field can't be left out unnoticed.
    h.usize(aig.dffs.len());
    for (&cell, dff) in &aig.dffs {
        // `clock_en_iv` is left out: it is a part of `en_iv`.
        let &DFF {
            d_iv,
            en_iv,
            clock_en_iv: _,
            q,
        } = dff;
        for v in [cell, d_iv, en_iv, q] {
            h.usize(v);
        }
    }
    h.usize(aig.srams.len());
    for (&cell, ram) in &aig.srams {
        let RAMBlock {
            port_r_addr_iv,
            port_r_en_iv,
            port_r_rd_data,
            port_w_addr_iv,
            port_w_wr_en_iv,
            port_w_wr_data_iv,
        } = ram;
        h.usize(cell);
        h.usize(*port_r_en_iv);
        for &v in port_r_addr_iv
            .iter()
            .chain(port_r_rd_data)
            .chain(port_w_addr_iv)
            .chain(port_w_wr_en_iv)
            .chain(port_w_wr_data_iv)
        {
            h.usize(v);
        }
    }
    h.finish_hex()
}

/// Hash of the config that shapes a run's state and per-edge behaviour, for
/// checkpoint validation (Decision 0024). It covers the built schedule (clocks,
/// reset and constant-input positions, model-driven placeholders), the reset
/// length, the clock and UART timing, the QSPI memory geometry and the CPU
/// models. It leaves out what only seeds the initial state (firmware paths,
/// `reg_init`, `sram_init`), since a restore overwrites that state, and what
/// only observes (VCD and trace outputs, bus traces, signal streams, raster
/// sinks).
pub(super) fn config_hash(
    config: &TestbenchConfig,
    per_edge_ops: &[Vec<super::BitOp>],
    gcd_ps: u64,
    reset_edges: usize,
    uart_configs: &[(String, usize, usize, u32)],
    models: &[Box<dyn PeripheralModel>],
) -> String {
    let mut h = StableHasher::new();
    h.u64(gcd_ps);
    h.u64(reset_edges as u64);
    h.u32(config.reset_active_high as u32);
    h.u64(per_edge_ops.len() as u64);
    for ops in per_edge_ops {
        // `build_edge_ops` walks the constant-input HashMaps, so op order can
        // differ between runs; hash the ops sorted.
        let mut sorted: Vec<(u32, u32)> = ops.iter().map(|o| (o.position, o.value)).collect();
        sorted.sort_unstable();
        h.u64(sorted.len() as u64);
        for (pos, val) in sorted {
            h.u32(pos);
            h.u32(val);
        }
    }
    for clk in config.effective_clocks() {
        // What it overrides in the SDC doesn't change the simulation. Leaving it out also
        // keeps the hash of checkpoints from before the field.
        let of_checkpoint = ClockConfig {
            overrides_sdc: None,
            ..clk
        };
        h.str(&format!("{of_checkpoint:?}").replace(", overrides_sdc: None", ""));
    }
    for (name, tx, rx, cpb) in uart_configs {
        h.str(name);
        h.u64(*tx as u64);
        h.u64(*rx as u64);
        h.u32(*cpb);
    }
    for q in config.effective_qspi_memory() {
        h.u64(q.clk_gpio as u64);
        h.u64(q.csn_gpio as u64);
        h.u64(q.d0_gpio as u64);
        h.u64(q.backing_size_bytes() as u64);
        h.u32(q.writable as u32);
        h.u32(q.enter_qpi_cmd.map_or(u32::MAX, u32::from));
        h.u32(q.quad_write_cmd.map_or(u32::MAX, u32::from));
        h.u32(q.qpi_read_dummy());
    }
    for m in models {
        h.str(m.name());
        for &pos in m.driven_positions() {
            h.u32(pos);
        }
    }
    h.finish_hex()
}

// ── Orchestration helpers ───────────────────────────────────────────────────

/// Refuse, before the run starts, anything a checkpoint can't capture.
pub(super) fn check_supported(
    config: &TestbenchConfig,
    models: &[Box<dyn PeripheralModel>],
    model_driven_positions: &[u32],
    gpio_map: &super::GpioMapping,
) -> Result<(), CheckpointError> {
    if config.input_commands.is_some() {
        return Err(CheckpointError::Unsupported(
            "the input.json dispatcher (`input_commands`) has no checkpoint support; \
             its cursor and queued actions would be lost"
                .to_string(),
        ));
    }
    if let Some(m) = models.iter().find(|m| m.save_state().is_none()) {
        return Err(CheckpointError::Unsupported(format!(
            "CPU peripheral model `{}` has no checkpoint support",
            m.name()
        )));
    }
    if let Some((d, _)) = gpio_map.model_driven_clocks(model_driven_positions).next() {
        return Err(CheckpointError::Unsupported(format!(
            "clock domain `{}` is driven by a CPU model; its edge flags are patched \
             in place and can't be checkpointed",
            d.name
        )));
    }
    Ok(())
}

/// Per-domain CDC jitter streams: `(rng, budget_ps)` for jittered domains.
pub(super) type DomainRngs = [Option<(ChaCha8Rng, i64)>];

/// Write a checkpoint of the run at `edge` to `dir`. Called between batches.
#[allow(clippy::too_many_arguments)]
pub(super) fn save<B: CosimBackend>(
    dir: &Path,
    backend: &B,
    layout: &DesignLayout,
    design_hash: &str,
    config_hash: &str,
    edge: usize,
    schedule_offset: usize,
    models: &[Box<dyn PeripheralModel>],
    domain_rngs: &DomainRngs,
    raster_sinks: &super::RasterSinks,
) -> Result<(), CheckpointError> {
    let started = std::time::Instant::now();
    let mut blobs = BlobMap::new();
    layout.capture(
        backend.state(),
        backend.sram(),
        backend.sram_xmask(),
        &mut blobs,
    );
    backend.save_checkpoint(&mut blobs);
    raster_sinks.save(backend, &mut blobs);
    let mut model_states = Vec::with_capacity(models.len());
    for m in models {
        let state = m.save_state().ok_or_else(|| {
            CheckpointError::Unsupported(format!(
                "CPU peripheral model `{}` has no checkpoint support",
                m.name()
            ))
        })?;
        model_states.push(ModelState {
            name: m.name().to_string(),
            state,
        });
    }
    let ck = Checkpoint {
        backend: backend.backend_name().to_string(),
        design_hash: design_hash.to_string(),
        config_hash: config_hash.to_string(),
        edge: edge as u64,
        schedule_offset: schedule_offset as u64,
        edges_per_period: backend.edges_per_period() as u64,
        rngs: domain_rngs
            .iter()
            .map(|r| r.as_ref().map(|(rng, _)| RngState::capture(rng)))
            .collect(),
        models: model_states,
        blobs,
    };
    let bytes = ck.write(dir)?;
    clilog::info!(
        "Checkpoint at edge {} → {} ({:.1} MB, {:.0} ms)",
        edge,
        dir.display(),
        bytes as f64 / (1024.0 * 1024.0),
        started.elapsed().as_secs_f64() * 1e3
    );
    Ok(())
}

/// Where a restored run resumes.
pub(super) struct Restored {
    pub edge: usize,
    pub schedule_offset: usize,
}

/// Load the checkpoint at `dir` into a freshly built backend, the CPU models
/// and the jitter streams. Called after `init_schedule`, before the first
/// batch.
pub(super) fn restore<B: CosimBackend>(
    dir: &Path,
    backend: &mut B,
    layout: &DesignLayout,
    design_hash: &str,
    config_hash: &str,
    models: &mut [Box<dyn PeripheralModel>],
    domain_rngs: &mut DomainRngs,
    raster_sinks: &mut super::RasterSinks,
) -> Result<Restored, CheckpointError> {
    let ck = Checkpoint::read(dir)?;
    ck.validate(
        backend.backend_name(),
        design_hash,
        config_hash,
        backend.edges_per_period(),
    )?;
    backend.restore_checkpoint(&ck.blobs)?;
    raster_sinks.restore(&ck.blobs)?;
    layout.apply_state(&ck.blobs, backend.state_mut())?;
    layout.apply_sram(&ck.blobs, backend.sram_mut())?;
    layout.apply_sram_xmask(&ck.blobs, backend.sram_xmask_mut())?;

    // The config hash covers the models' names and order; check them anyway,
    // since a state restored into the wrong model would drive the wrong pins.
    let names = |v: Vec<&str>| v.join(", ");
    if ck.models.len() != models.len()
        || ck
            .models
            .iter()
            .zip(models.iter())
            .any(|(s, m)| s.name != m.name())
    {
        return Err(CheckpointError::ConfigMismatch {
            found: format!(
                "models [{}]",
                names(ck.models.iter().map(|m| m.name.as_str()).collect())
            ),
            expected: format!(
                "models [{}]",
                names(models.iter().map(|m| m.name()).collect())
            ),
        });
    }
    for (model, saved) in models.iter_mut().zip(&ck.models) {
        model
            .restore_state(&saved.state)
            .map_err(CheckpointError::Unsupported)?;
    }

    if ck.rngs.len() != domain_rngs.len() {
        return Err(CheckpointError::Unsupported(format!(
            "checkpoint has {} clock-domain jitter slots, this run {}",
            ck.rngs.len(),
            domain_rngs.len()
        )));
    }
    for (ours, saved) in domain_rngs.iter_mut().zip(&ck.rngs) {
        match (ours, saved) {
            (Some((rng, _)), Some(state)) => *rng = state.rebuild()?,
            (None, None) => {}
            _ => {
                return Err(CheckpointError::Unsupported(
                    "jitter is enabled on different clock domains than in the checkpoint"
                        .to_string(),
                ))
            }
        }
    }

    clilog::info!(
        "Restored checkpoint {} at edge {} ({:.1} MB of state)",
        dir.display(),
        ck.edge,
        ck.blobs.total_bytes() as f64 / (1024.0 * 1024.0)
    );
    Ok(Restored {
        edge: ck.edge as usize,
        schedule_offset: ck.schedule_offset as usize,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(tag: &str) -> tempdir::TempDir {
        tempdir::TempDir::new(&format!("jacquard-ckpt-{tag}")).unwrap()
    }

    fn sample() -> Checkpoint {
        use rand::{Rng, SeedableRng};
        let mut rng = ChaCha8Rng::seed_from_u64(42);
        for _ in 0..7 {
            let _: i64 = rng.gen_range(-5..=5);
        }
        let mut blobs = BlobMap::new();
        blobs.insert_u32s("state", &[1, 2, 3, 0xdead_beef]);
        blobs.insert("flash_data", vec![0xa5; 16]);
        Checkpoint {
            backend: "cpu".into(),
            design_hash: "00000000000000aa".into(),
            config_hash: "00000000000000bb".into(),
            edge: 100,
            schedule_offset: 0,
            edges_per_period: 2,
            rngs: vec![None, Some(RngState::capture(&rng))],
            models: vec![ModelState {
                name: "uart_0".into(),
                state: serde_json::json!({"tx_active": false}),
            }],
            blobs,
        }
    }

    #[test]
    fn round_trip_preserves_everything() {
        let tmp = tmpdir("rt");
        let dir = tmp.path();
        let ck = sample();
        let written = ck.write(dir).unwrap();
        assert_eq!(written, 16 + 16);
        let back = Checkpoint::read(dir).unwrap();
        assert_eq!(back.edge, 100);
        assert_eq!(back.rngs, ck.rngs);
        assert_eq!(back.models[0].name, "uart_0");
        assert_eq!(
            back.blobs.get_u32s("state", 4).unwrap(),
            vec![1, 2, 3, 0xdead_beef]
        );
        assert_eq!(back.blobs.get("flash_data").unwrap(), &[0xa5; 16][..]);
        back.validate("cpu", "00000000000000aa", "00000000000000bb", 2)
            .unwrap();
    }

    #[test]
    fn design_hash_covers_the_logic() {
        let layout = DesignLayout {
            entries: vec![(KEY_INPUT | 3, 0)],
            sram_cells: vec![(9, 0)],
            xprop: false,
            rio: 1,
            state_size: 1,
            sram_len: SRAM_WORDS_PER_CELL,
        };
        // Tie0, two inputs, a flop and the AND gate that feeds it.
        let build = |edit: &dyn Fn(&mut AIG)| {
            let mut aig = AIG {
                num_aigpins: 4,
                drivers: vec![
                    DriverType::Tie0,
                    DriverType::InputPort(1),
                    DriverType::InputPort(2),
                    DriverType::DFF(7),
                    DriverType::AndGate(1 << 1, 3 << 1),
                ],
                ..Default::default()
            };
            let (d_iv, en_iv, q) = (4 << 1, 2 << 1, 3);
            let clock_en_iv = en_iv;
            aig.dffs.insert(
                7,
                DFF {
                    d_iv,
                    en_iv,
                    clock_en_iv,
                    q,
                },
            );
            aig.srams.insert(9, RAMBlock::default());
            edit(&mut aig);
            design_hash(&layout, &aig)
        };
        let base = build(&|_| {});
        assert_eq!(base, build(&|_| {}));
        // A traced net becomes a primary output, which changes no next state.
        assert_eq!(
            base,
            build(&|a| {
                a.primary_outputs.insert(4 << 1);
            })
        );
        let edits: [(&str, &dyn Fn(&mut AIG)); 5] = [
            ("gate input inverted", &|a| {
                a.drivers[4] = DriverType::AndGate(1 << 1 | 1, 3 << 1)
            }),
            ("gate input moved", &|a| {
                a.drivers[4] = DriverType::AndGate(2 << 1, 3 << 1)
            }),
            ("flop D inverted", &|a| a.dffs[0].d_iv ^= 1),
            ("flop enable inverted", &|a| a.dffs[0].en_iv ^= 1),
            ("SRAM write enable moved", &|a| {
                a.srams[0].port_w_wr_en_iv[5] = 4 << 1
            }),
        ];
        for (what, edit) in edits {
            assert_ne!(base, build(edit), "{what}");
        }
    }

    #[test]
    fn rng_rebuild_continues_the_stream() {
        use rand::{Rng, SeedableRng};
        let mut a = ChaCha8Rng::seed_from_u64(7);
        for _ in 0..13 {
            let _: i64 = a.gen_range(-100..=100);
        }
        let mut b = RngState::capture(&a).rebuild().unwrap();
        for _ in 0..50 {
            assert_eq!(a.gen_range(-100i64..=100), b.gen_range(-100i64..=100));
        }
    }

    #[test]
    fn validate_rejects_mismatches() {
        let ck = sample();
        assert!(matches!(
            ck.validate("metal", "00000000000000aa", "00000000000000bb", 2),
            Err(CheckpointError::Backend { .. })
        ));
        assert!(matches!(
            ck.validate("cpu", "ff", "00000000000000bb", 2),
            Err(CheckpointError::DesignMismatch { .. })
        ));
        assert!(matches!(
            ck.validate("cpu", "00000000000000aa", "ff", 2),
            Err(CheckpointError::ConfigMismatch { .. })
        ));
        assert!(ck
            .validate("cpu", "00000000000000aa", "00000000000000bb", 4)
            .is_err());
    }

    #[test]
    fn read_rejects_corruption_and_old_versions() {
        let tmp = tmpdir("corrupt");
        let dir = tmp.path();
        sample().write(dir).unwrap();
        std::fs::write(dir.join("flash_data.bin"), vec![0u8; 16]).unwrap();
        assert!(matches!(
            Checkpoint::read(dir),
            Err(CheckpointError::BlobChecksum(_))
        ));
        std::fs::write(dir.join("flash_data.bin"), vec![0u8; 3]).unwrap();
        assert!(matches!(
            Checkpoint::read(dir),
            Err(CheckpointError::BlobSize { .. })
        ));

        let tmp = tmpdir("version");
        let dir = tmp.path();
        sample().write(dir).unwrap();
        let mpath = dir.join(MANIFEST_FILE);
        let text = std::fs::read_to_string(&mpath).unwrap();
        let text = text.replace(
            &format!("\"format_version\": {FORMAT_VERSION}"),
            "\"format_version\": 999",
        );
        std::fs::write(&mpath, text).unwrap();
        assert!(matches!(
            Checkpoint::read(dir),
            Err(CheckpointError::FormatVersion { found: 999, .. })
        ));
    }

    #[test]
    fn blob_restore_checks_sizes() {
        let mut m = BlobMap::new();
        m.insert_u32s("state", &[1, 2]);
        let mut three = [0u32; 3];
        assert!(matches!(
            m.restore_u32s("state", &mut three),
            Err(CheckpointError::BlobSize { .. })
        ));
        assert!(matches!(
            m.restore_u32s("nope", &mut three),
            Err(CheckpointError::MissingBlob(_))
        ));
    }

    #[test]
    fn plan_schedules_and_names() {
        let p = CheckpointPlan::new("ck".into(), &[150, 40], Some(100)).unwrap();
        assert_eq!(p.next_after(0), Some(40));
        assert_eq!(p.next_after(40), Some(100));
        assert_eq!(p.next_after(100), Some(150));
        assert_eq!(p.next_after(150), Some(200));
        assert_eq!(p.path_for(100), PathBuf::from("ck-100"));

        let single = CheckpointPlan::new("ck".into(), &[5], None).unwrap();
        assert_eq!(single.next_after(5), None);
        assert_eq!(single.path_for(5), PathBuf::from("ck"));

        let tmpl = CheckpointPlan::new("ck_{edge}.d".into(), &[5], None).unwrap();
        assert_eq!(tmpl.path_for(5), PathBuf::from("ck_5.d"));

        assert!(CheckpointPlan::new("ck".into(), &[0], None).is_err());
        assert!(CheckpointPlan::new("ck".into(), &[], Some(0)).is_err());
        assert!(CheckpointPlan::new("ck".into(), &[], None).is_err());
    }
}
