//! Embedded synthesis on-ramp — behavioral RTL → gate-level aigpdk netlist.
//!
//! Runs YoWASP's Yosys (a single self-contained `yosys.wasm`, abc compiled
//! in-tree and called in-process) directly from Rust via `wasmtime` — no Python
//! interpreter and no external toolchain. See
//! [ADR 0021](../docs/architecture/decisions/0021-behavioral-rtl-support.md) and the proving spike
//! at `docs/architecture/decisions/spikes/rust-wasmtime-yosys/`.
//!
//! This is a *pre-processor* invoked transparently by `jacquard sim`/`cosim`
//! when handed behavioral RTL (ADR 0021 §1): it produces the same structural
//! aigpdk netlist a user would synthesize by hand (`docs/synthesis-flow.md`),
//! which then feeds the emulator pipeline unchanged. The synthesized netlist is
//! cached by content hash so repeat runs skip synthesis. YoWASP Yosys is the
//! functional on-ramp; bring-your-own DC remains the performance path
//! (synthesis quality sets GPU speed).

use crate::rtl_files::{is_file_list, RtlFiles};
use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};
use wasmtime::{Engine, Linker, Module, Store};
use wasmtime_wasi::p1::{self, WasiP1Ctx};
use wasmtime_wasi::p2::pipe::MemoryOutputPipe;
use wasmtime_wasi::{DirPerms, FilePerms, I32Exit, WasiCtxBuilder};

/// The aigpdk files that the script reads, embedded so that `build` is self-contained
/// (small; unlike the ~39 MB wasm these are a few KB each). Each is written to the
/// work directory and is part of the cache key.
const SUPPORT_FILES: [(&str, &str); 4] = [
    (
        "aigpdk_nomem.lib",
        include_str!("../aigpdk/aigpdk_nomem.lib"),
    ),
    (
        "memlib_yosys.txt",
        include_str!("../aigpdk/memlib_yosys.txt"),
    ),
    ("gem_formal.v", include_str!("../aigpdk/gem_formal.v")),
    ("gem_cells.v", include_str!("../aigpdk/gem_cells.v")),
];

/// A memory that isn't mapped to a RAM becomes flops, which takes minutes at this many
/// words and grows with the size.
const MAX_FLOP_MEMORY_WORDS: u32 = 4096;

/// Writing more than this to stderr would stop Yosys.
const MAX_STDERR_BYTES: usize = 64 << 20;

/// Options controlling an embedded-Yosys synthesis run (ADR 0021).
pub struct SynthOptions {
    /// Explicit top module (else Yosys auto-detects via `hierarchy`).
    pub top_module: Option<String>,
    /// Explicit path to `yosys.wasm`; else `JACQUARD_YOSYS_WASM` / the pinned fetch.
    pub yosys_wasm: Option<PathBuf>,
    /// Keep assertions as `GEM_ASSERT` cells (default). When false, strip them
    /// for a pure logic netlist.
    pub keep_assertions: bool,
    /// When set (`--emit-synth`), also copy the synthesized netlist here for
    /// inspection / fixture authoring.
    pub emit_synth: Option<PathBuf>,
}

impl Default for SynthOptions {
    fn default() -> Self {
        Self {
            top_module: None,
            yosys_wasm: None,
            keep_assertions: true,
            emit_synth: None,
        }
    }
}

/// Synthesize a behavioral RTL `design`, one file or a file list, to a gate-level aigpdk netlist,
/// returning the path to the (cached) `.gv`.
///
/// The result is cached under `$XDG_CACHE_HOME/jacquard` keyed by the content
/// hash of the design's files, the generated synthesis script, and the
/// `yosys.wasm` module — so a repeat `sim`/`cosim` run of the same RTL skips
/// synthesis entirely (mirroring the compiled-module cache next to it).
pub fn synthesize(design: &Path, opts: &SynthOptions) -> Result<PathBuf> {
    let (wasm_path, share_dir) = locate_yosys_wasm(opts.yosys_wasm.as_deref())?;

    let rtl = RtlFiles::read(design)?;
    let wasm_bytes =
        std::fs::read(&wasm_path).with_context(|| format!("reading {}", wasm_path.display()))?;

    // Pick the SystemVerilog frontend once per wasm module (probe + cache).
    let use_slang = read_slang_available(&wasm_path, &share_dir);

    if !use_slang && is_file_list(design) {
        bail!("a file list needs a Yosys with yosys-slang, which the pinned one has");
    }
    let script = synth_script(
        &rtl.sources,
        opts.top_module.as_deref(),
        opts.keep_assertions,
        use_slang,
    );

    let cache_key = synth_cache_key(
        &rtl,
        &script,
        &wasm_bytes,
        &SUPPORT_FILES.map(|(_, contents)| contents),
    );
    let cache_dir = cache_dir();
    let cached = cache_dir.join(&cache_key);

    // Escape hatch for bisecting a synthesis problem, where a hit is exactly
    // what you don't want. Still refreshes the entry afterwards.
    let bypass = std::env::var_os("JACQUARD_NO_SYNTH_CACHE").is_some_and(|v| !v.is_empty());

    let cached_json = crate::display::text_path(&cached);
    if cached.is_file() && cached_json.is_file() && !bypass {
        clilog::info!("synth: cache hit {}", cached.display());
    } else {
        clilog::info!("synth: using yosys.wasm at {}", wasm_path.display());
        // Everything Yosys reads/writes lives in one temp dir, preopened as cwd.
        // This avoids WASI path-escaping and keeps a single preopen for inputs.
        let work =
            tempdir::TempDir::new("jacquard-synth").context("creating temp work directory")?;
        let wp = work.path();
        for (name, contents) in SUPPORT_FILES {
            std::fs::write(wp.join(name), contents)?;
        }
        for (name, contents) in &rtl.files {
            let copy = wp.join(name);
            // One name can also be there in another case, if the system ignores that.
            if copy.exists() && std::fs::read(&copy)? != *contents {
                bail!(
                    "{name} has the name of another file that Yosys needs, maybe in upper or \
                     lower case. Please rename it"
                );
            }
            std::fs::create_dir_all(copy.parent().expect("it's in the work dir"))?;
            std::fs::write(copy, contents)?;
        }
        std::fs::write(wp.join("rtl_files.f"), slang_args(&rtl.args))?;
        std::fs::write(wp.join("synth.ys"), &script)?;

        // `-l`: Yosys tees its log to the file as well as stdout, so a crash can
        // be reported with the pass that died (see `describe_wasm_trap`). Stdout
        // is still inherited, so the user's view is unchanged.
        run_yosys_wasm(
            &wasm_path,
            &share_dir,
            wp,
            &["yosys", "-l", "synth.log", "-s", "synth.ys"],
        )
        .context("running YoWASP Yosys synthesis")?;

        let produced = wp.join("gatelevel.gv");
        if !produced.exists() {
            bail!(
                "Yosys ran but produced no gatelevel.gv — synthesis likely failed \
                 (re-run is verbose). Script:\n{script}"
            );
        }
        std::fs::create_dir_all(&cache_dir).ok();
        // Another run may be reading or writing the same entry, so put each file there in one step.
        for (produced, cached) in [
            (&wp.join("gatelevel.json"), &cached_json),
            (&produced, &cached),
        ] {
            let partial = cached.with_extension(format!("{}.tmp", std::process::id()));
            std::fs::copy(produced, &partial)
                .and_then(|_| std::fs::rename(&partial, cached))
                .with_context(|| format!("caching synthesized netlist to {}", cached.display()))?;
        }
    }

    if let Some(emit) = &opts.emit_synth {
        if let Some(parent) = emit.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).ok();
            }
        }
        std::fs::copy(&cached, emit)
            .with_context(|| format!("writing --emit-synth {}", emit.display()))?;
        clilog::info!("synth: wrote intermediate netlist to {}", emit.display());
        if std::fs::read_to_string(&cached_json)?.contains("GEM_DISPLAY") {
            let emit = crate::display::text_path(emit);
            std::fs::copy(&cached_json, &emit)
                .with_context(|| format!("writing {}", emit.display()))?;
            clilog::info!(
                "synth: wrote the text of its $display to {}",
                emit.display()
            );
        }
    }

    Ok(cached)
}

/// Content hash of *everything* that determines the synthesized netlist.
///
/// Every input the run reads has to be in here, or a change to it yields a
/// stale hit — the netlist gets reused despite having been produced under
/// different conditions. The non-obvious members are the three embedded support
/// files: they're `include_str!`, so editing `aigpdk/aigpdk_nomem.lib` changes
/// the binary but *not* `CARGO_PKG_VERSION`, which only moves at release. Before
/// they were hashed, editing the standard-cell library the script maps against
/// (`read_liberty -lib aigpdk_nomem.lib`) silently reused a netlist built with
/// the old one.
///
/// `script` covers the top module, assertion handling, and the chosen SV
/// frontend, since all three are baked into the text. `CARGO_PKG_VERSION` stays
/// as a coarse backstop for engine changes the inputs above don't capture.
///
/// `support` is taken as an argument rather than read from the consts directly
/// so the tests can vary it: hashing a `const` can't be exercised by a test that
/// can't change it, and a test that cannot fail is worse than none.
///
/// If the synthesis run gains an input file, add it to `SUPPORT_FILES`.
fn synth_cache_key(rtl: &RtlFiles, script: &str, wasm_bytes: &[u8], support: &[&str]) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    rtl.hash(&mut h);
    script.hash(&mut h);
    wasm_bytes.hash(&mut h);
    for s in support {
        s.hash(&mut h);
    }
    env!("CARGO_PKG_VERSION").hash(&mut h);
    format!("synth-{:016x}.gv", h.finish())
}

/// Whether the embedded Yosys exposes `read_slang` (yosys-slang, a
/// near-complete SV-2017 elaborator). Probed once via `help read_slang` and
/// cached for the process; falls back to `read_verilog -sv` when slang is
/// absent (an older wasm) so the on-ramp degrades gracefully.
fn read_slang_available(wasm_path: &Path, share_dir: &Path) -> bool {
    static CACHE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *CACHE.get_or_init(|| match probe_help(wasm_path, share_dir, "read_slang") {
        Ok(log) => {
            // Yosys prints "No such command or cell type: read_slang" when the
            // command is absent; otherwise it prints the command's help text.
            let present = !log.contains("No such command");
            clilog::info!(
                "synth: SV frontend = {}",
                if present {
                    "read_slang (yosys-slang)"
                } else {
                    "read_verilog -sv (slang absent)"
                }
            );
            present
        }
        Err(e) => {
            clilog::warn!("synth: read_slang probe failed ({e:#}); using read_verilog -sv");
            false
        }
    })
}

/// Run `help <cmd>` and return Yosys's captured log text. Uses `yosys -l
/// <logfile>` (written into the preopened work dir) rather than WASI stdout
/// capture — robust across wasmtime-wasi API surfaces.
fn probe_help(wasm_path: &Path, share_dir: &Path, cmd: &str) -> Result<String> {
    let work = tempdir::TempDir::new("jacquard-probe").context("creating probe work dir")?;
    let wp = work.path();
    std::fs::write(wp.join("probe.ys"), format!("help {cmd}\n"))?;
    run_yosys_wasm(
        wasm_path,
        share_dir,
        wp,
        &["yosys", "-q", "-l", "probe.log", "-s", "probe.ys"],
    )
    .context("probing Yosys command set")?;
    Ok(std::fs::read_to_string(wp.join("probe.log")).unwrap_or_default())
}

/// Arguments for `read_slang -f`, in single quotes, where slang doesn't replace a `$name`.
fn slang_args(args: &[String]) -> String {
    let quoted = |arg: &String| format!("'{}'\n", arg.replace('\'', r#"'"'"'"#));
    args.iter().map(quoted).collect()
}

/// Generate the aigpdk synthesis script (Yosys path of `docs/synthesis-flow.md`,
/// plus memory mapping and assertion lowering). Fronts SystemVerilog with
/// `read_slang` when available (`use_slang`), else `read_verilog -sv`.
fn synth_script(
    inputs: &[String],
    top: Option<&str>,
    keep_assertions: bool,
    use_slang: bool,
) -> String {
    let reads = if use_slang {
        // yosys-slang is a whole-program elaborator: read all files in one call.
        // On more threads by default from 4 files, and WASM has none.
        "read_slang --threads=1 -f rtl_files.f".to_string()
    } else {
        inputs
            .iter()
            .map(|f| format!("read_verilog -sv {f}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let top_arg = top.map(|t| format!(" -top {t}")).unwrap_or_default();
    // `hierarchy` needs a top; auto-detect when the user didn't name one.
    let hierarchy = if top.is_some() {
        format!("hierarchy -check{top_arg}")
    } else {
        "hierarchy -check -auto-top".to_string()
    };
    // Lower $assert/$assume/$cover/$check/$print -> GEM_ASSERT (aigpdk.v), so the
    // emulator sees them; or delete them for a pure netlist.
    let assertion_step = if keep_assertions {
        "techmap -map gem_formal.v"
    } else {
        "chformal -remove\n        delete t:$print"
    };
    format!(
        "\
# Generated by the jacquard sim/cosim synthesis on-ramp (ADR 0021).
# aigpdk logic + memory synthesis.
# Load the aigpdk cells as blackbox modules up front so abc9's BOX_DERIVE can
# build proper sequential (flop) boxes for abc_new's XAIGER path (WS-A). Without
# this, abc_new fails to wire flop clocks (Bad connection .../CLK ~ clk).
read_liberty -lib aigpdk_nomem.lib
read_verilog -lib gem_cells.v
{reads}
{hierarchy}
# Or opt_merge makes one cell of two that print the same.
setattr -set keep 1 t:$print

# Flatten + memory synthesis: recognize + map RAM blocks (memlib_yosys.txt).
flatten
proc
opt_expr; opt_dff; opt_merge; opt_clean
# The latches left would become flops with a set and reset, whose new value is seen a step
# late. So would flops with a reset value that can change. yosys_error explains these two.
select -set latches t:$dlatch t:$adlatch t:$dlatchsr
dump -o refused.il @latches
select -assert-none @latches
select -set async_loads t:$aldff t:$aldffe
dump -o refused.il @async_loads
select -assert-none @async_loads
memory -nomap
memory_libmap -D ASYNC_READ_AS_FLOPS -lib memlib_yosys.txt -logic-cost-rom 100 -logic-cost-ram 100
# The memories left become flops. yosys_error explains this one.
select -assert-none t:$mem_v2 r:SIZE>{MAX_FLOP_MEMORY_WORDS} %i
# memory_libmap names the cells as internal ones. Name them as the module in gem_cells.v,
# so that abc_new finds their ports.
chtype -set \\$__RAMGEM_SYNC_ t:$__RAMGEM_SYNC_

# Logic synthesis to aigpdk cells (begin phase already done above).
synth{top_arg} -run coarse:
{assertion_step}
# Flops start at 0, so invert those that should start at 1.
dfflegalize -cell $_DFF_?_ 0 -cell $_DFFSR_???_ 0
dfflibmap -liberty aigpdk_nomem.lib
opt_clean -purge
# Purge unused blackbox lib cells (e.g. BUF) before abc_new; otherwise abc9
# errors \"Module '...' with (* abc9_box *) has no timing information\".
hierarchy{top_arg} -purge_lib
# Map with abc_new (abc9/aiger2 XAIGER path) so Yosys (* src *) origins ride the
# in-memory AIGER y-channel through mapping (ADR 0021 Phase 2 / WS-A). Classic
# abc -liberty routes through BLIF, which has no object identity and drops all
# provenance. origins_max bounds the number of origins tracked per node.
# A single abc9 pass fully maps to aigpdk cells (dch,-f recovers QoR vs bare &nf);
# the classic two-pass (abc; techmap; abc) dance breaks abc_new's XAIGER path.
scratchpad -set abc9.origins_max 100
abc_new -script +&dch,-f;&nf -liberty aigpdk_nomem.lib
opt_clean -purge

# The text of each $display, for src/display.rs. write_verilog renames cells with private
# names, so give these names that both files have.
rename -enumerate -pattern gem_display_% t:GEM_DISPLAY
select t:GEM_DISPLAY
write_json -selected gatelevel.json
select -clear

# Keep attributes: write_verilog -noattr would strip \\src (the WS-A goal).
write_verilog gatelevel.gv
stat
"
    )
}

// Pinned provenance-carrying `yosys.wasm` (ADR 0021 Phase 2 / A2). Built,
// validated (comb + seq2 `\src` coverage), and released by `gpu-eda/yowasp-yosys`'s
// `provenance-wasm` CI — a fork of YoWASP Yosys carrying forked yosys + abc
// `&origins` + yosys-slang. Its `release` job attaches the wheel to a
// gpu-eda/yowasp-yosys release (in-org, public), which this fetch pins. The
// abc_new origins flow the on-ramp uses REQUIRES this fork — stock `abc_new`
// breaks on flops (`ff.cc: Bad connection .../CLK`) — so this is the default wasm
// source rather than a discovered stock YoWASP wheel. Re-pin all three together
// from the release the CI publishes (its sha256 is in the release body).
const YOSYS_WASM_TAG: &str = "wasm-de797e07";
const YOSYS_WASM_URL: &str = "https://github.com/gpu-eda/yowasp-yosys/releases/download/\
wasm-de797e07/yowasp_yosys-0.63.0.0.post1136-py3-none-any.whl";
const YOSYS_WASM_SHA256: &str = "15726fed2b85eb8c55a50bbacb68c5812d270cbcf46bea310d23351d320ef007";

/// Resolve `yosys.wasm` and its `share/` dir: explicit arg → `JACQUARD_YOSYS_WASM`
/// env → the pinned provenance wasm (fetched + cached on first use, A2). The old
/// "discover any installed `yowasp_yosys`" fallback is gone: the abc_new origins
/// flow requires the fork wasm, and a stock discovered wheel would silently break
/// on sequential logic. Point `--yosys-wasm`/`JACQUARD_YOSYS_WASM` at your own
/// fork build to work offline.
fn locate_yosys_wasm(explicit: Option<&Path>) -> Result<(PathBuf, PathBuf)> {
    if let Some(p) = explicit {
        return with_share(p.to_path_buf());
    }
    if let Ok(env) = std::env::var("JACQUARD_YOSYS_WASM") {
        if !env.is_empty() {
            return with_share(PathBuf::from(env));
        }
    }
    fetch_pinned_wasm()
}

/// Fetch, verify (sha256), and unpack the pinned provenance `yosys.wasm` into the
/// cache, returning `(wasm, share)`. Downloads only on first use; later runs reuse
/// the unpacked dir. The asset is the YoWASP wheel (a zip) laying out
/// `yowasp_yosys/yosys.wasm` + `yowasp_yosys/share/`.
fn fetch_pinned_wasm() -> Result<(PathBuf, PathBuf)> {
    let base = cache_dir().join("wasm").join(YOSYS_WASM_TAG);
    let wasm = base.join("yowasp_yosys").join("yosys.wasm");
    // Cache hit: already unpacked and structurally valid (wasm + sibling share).
    if let Ok(pair) = with_share(wasm.clone()) {
        return Ok(pair);
    }

    clilog::info!(
        "synth: fetching pinned provenance yosys.wasm ({YOSYS_WASM_TAG}) — first run only"
    );
    let bytes = http_get(YOSYS_WASM_URL)
        .with_context(|| format!("downloading pinned yosys.wasm from {YOSYS_WASM_URL}"))?;
    verify_sha256(&bytes, YOSYS_WASM_SHA256)?;

    // Unpack into a sibling temp dir, then atomically rename into place so a
    // concurrent/interrupted run never sees a half-written cache.
    let parent = base.parent().expect("cache/wasm has a parent");
    std::fs::create_dir_all(parent)?;
    let tmp = parent.join(format!(".{YOSYS_WASM_TAG}.tmp"));
    let _ = std::fs::remove_dir_all(&tmp);
    unzip(&bytes, &tmp).context("unpacking YoWASP wheel")?;
    with_share(tmp.join("yowasp_yosys").join("yosys.wasm"))
        .context("fetched wheel is missing yowasp_yosys/{yosys.wasm,share} — pin may be wrong")?;
    let _ = std::fs::remove_dir_all(&base);
    std::fs::rename(&tmp, &base)
        .with_context(|| format!("installing yosys.wasm to {}", base.display()))?;
    clilog::info!("synth: cached provenance yosys.wasm at {}", wasm.display());
    with_share(wasm)
}

/// Blocking HTTP GET returning the full body (the wheel is ~12 MB). GitHub release
/// download URLs redirect to a signed objects host; `ureq` follows them.
fn http_get(url: &str) -> Result<Vec<u8>> {
    use std::io::Read;
    let resp = ureq::get(url)
        .call()
        .map_err(|e| anyhow::anyhow!("HTTP GET failed: {e}"))?;
    let mut buf = Vec::new();
    resp.into_reader()
        .read_to_end(&mut buf)
        .context("reading HTTP response body")?;
    Ok(buf)
}

/// Verify `bytes` hash to `expected` (lower-hex sha256); error otherwise.
fn verify_sha256(bytes: &[u8], expected: &str) -> Result<()> {
    use sha2::{Digest, Sha256};
    let got = format!("{:x}", Sha256::digest(bytes));
    if got != expected {
        bail!("yosys.wasm sha256 mismatch: expected {expected}, got {got}");
    }
    Ok(())
}

/// Extract a zip archive (the YoWASP wheel) held in memory into `dest`.
fn unzip(bytes: &[u8], dest: &Path) -> Result<()> {
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes))?;
    for i in 0..zip.len() {
        let mut f = zip.by_index(i)?;
        let Some(rel) = f.enclosed_name() else {
            continue; // skip entries with unsafe (`..`) paths
        };
        let out = dest.join(rel);
        if f.is_dir() {
            std::fs::create_dir_all(&out)?;
        } else {
            if let Some(p) = out.parent() {
                std::fs::create_dir_all(p)?;
            }
            let mut w = std::fs::File::create(&out)?;
            std::io::copy(&mut f, &mut w)?;
        }
    }
    Ok(())
}

/// Given a `yosys.wasm` path, locate its sibling `share/` dir (the layout in the
/// YoWASP wheel: `<pkg>/yosys.wasm` + `<pkg>/share`).
fn with_share(wasm: PathBuf) -> Result<(PathBuf, PathBuf)> {
    if !wasm.is_file() {
        bail!("yosys.wasm not found at {}", wasm.display());
    }
    let share = wasm
        .parent()
        .map(|d| d.join("share"))
        .filter(|s| s.is_dir())
        .with_context(|| {
            format!(
                "no `share/` dir beside {} (expected the YoWASP wheel layout)",
                wasm.display()
            )
        })?;
    Ok((wasm, share))
}

/// Compile `yosys.wasm` to native, caching the result on disk keyed by content
/// hash — mirrors `yowasp_runtime`'s serialize/deserialize cache so only the
/// first `build` pays the (large) cranelift compile.
fn load_module(engine: &Engine, wasm_path: &Path) -> Result<Module> {
    let bytes =
        std::fs::read(wasm_path).with_context(|| format!("reading {}", wasm_path.display()))?;

    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    // Distinguish incompatible serialized formats across wasmtime versions.
    env!("CARGO_PKG_VERSION").hash(&mut hasher);
    let key = format!("yosys-{:016x}.cwasm", hasher.finish());

    let cache_dir = cache_dir();
    let cache_file = cache_dir.join(&key);

    if cache_file.is_file() {
        // SAFETY: file is one we wrote with a matching engine/version key; any
        // mismatch is caught and we fall back to a fresh compile.
        if let Ok(m) = unsafe { Module::deserialize_file(engine, &cache_file) } {
            return Ok(m);
        }
    }

    clilog::info!("synth: compiling yosys.wasm (first run; cached after)");
    // cranelift/wasmtime log a torrent of DEBUG/TRACE through the `log` facade;
    // clip it to Info for the compile so the netlist output isn't buried, then
    // restore. Yosys's own stdout/stderr is inherited (not via `log`), so this
    // doesn't hide synthesis messages.
    let prior = log::max_level();
    if prior > log::LevelFilter::Info {
        log::set_max_level(log::LevelFilter::Info);
    }
    let module = Module::from_binary(engine, &bytes).context("compiling yosys.wasm");
    log::set_max_level(prior);
    let module = module?;
    if let Ok(serialized) = module.serialize() {
        let _ = std::fs::create_dir_all(&cache_dir);
        let _ = std::fs::write(&cache_file, serialized);
    }
    Ok(module)
}

/// Persistent cache dir: `$XDG_CACHE_HOME/jacquard` or `$HOME/.cache/jacquard`,
/// falling back to the system temp dir.
fn cache_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_CACHE_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg).join("jacquard");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.is_empty() {
            return PathBuf::from(home).join(".cache").join("jacquard");
        }
    }
    std::env::temp_dir().join("jacquard")
}

/// Run Yosys (`argv`) inside `work_dir` from the WASM module — a Rust port
/// of `yowasp_runtime.run_wasm`'s WASI setup (preopen cwd, `/share`, `/tmp`).
/// `argv[0]` is the program name; the rest are Yosys arguments.
fn run_yosys_wasm(
    wasm_path: &Path,
    share_dir: &Path,
    work_dir: &Path,
    argv: &[&str],
) -> Result<()> {
    let engine = Engine::default();
    let module = load_module(&engine, wasm_path)?;

    let mut linker: Linker<WasiP1Ctx> = Linker::new(&engine);
    p1::add_to_linker_sync(&mut linker, |t| t)?;

    let mut builder = WasiCtxBuilder::new();
    // yosys-slang's errors are only on stderr, and not in Yosys's log.
    let stderr = MemoryOutputPipe::new(MAX_STDERR_BYTES);
    builder
        .inherit_stdin()
        .inherit_stdout()
        .stderr(stderr.clone());
    builder.args(argv);
    // cwd -> work dir (relative reads/writes land here)
    builder.preopened_dir(work_dir, ".", DirPerms::all(), FilePerms::all())?;
    // Yosys's built-in datadir is compiled to /share in the wasi build.
    builder.preopened_dir(share_dir, "/share", DirPerms::all(), FilePerms::all())?;
    // Yosys (and in-process abc) want a writable /tmp. Their file names there are the same
    // in every run, so runs at the same time can't share one.
    let tmp = work_dir.join("tmp");
    std::fs::create_dir_all(&tmp)?;
    builder.preopened_dir(&tmp, "/tmp", DirPerms::all(), FilePerms::all())?;

    let wasi = builder.build_p1();
    let mut store = Store::new(&engine, wasi);
    let instance = linker.instantiate(&mut store, &module)?;
    let start = instance.get_typed_func::<(), ()>(&mut store, "_start")?;

    let result = start.call(&mut store, ());
    let stderr = stderr.contents();
    eprint!("{}", String::from_utf8_lossy(&stderr));
    std::fs::write(work_dir.join("stderr.log"), &stderr)?;
    match result {
        Ok(()) => Ok(()),
        Err(e) => match e.downcast_ref::<I32Exit>() {
            Some(exit) if exit.0 == 0 => Ok(()),
            Some(exit) => bail!(yosys_error(exit.0, work_dir)),
            // A trap is the engine dying — abort(), a failed assert, or memory
            // unsafety — not an ordinary error. Yosys reports those itself and
            // exits non-zero, which lands in the arm above. See gpu-eda/Jacquard#211.
            None => bail!(describe_wasm_trap(&e, work_dir)),
        },
    }
}

/// The error that Yosys stopped with, from its log.
fn yosys_error(code: i32, work_dir: &Path) -> String {
    let log = std::fs::read_to_string(work_dir.join("synth.log")).unwrap_or_default();
    let Some((_, error)) = log.rsplit_once("ERROR: ") else {
        return format!("Yosys exited with code {code}");
    };
    if error.contains("t:$mem_v2") {
        let names = error.split("Selection contains:").nth(1).unwrap_or(error);
        return format!(
            "these memories have more than {MAX_FLOP_MEMORY_WORDS} words and can't be mapped to a RAM: {}\n  \
             They would have to become flops, which is too slow at this size. To become a RAM, a \
             memory needs clocked reads, no reset or initial values, and simple write enables.",
            names.split_whitespace().collect::<Vec<_>>().join(", ")
        );
    }
    let refused_signals = || {
        let cells = std::fs::read_to_string(work_dir.join("refused.il")).unwrap_or_default();
        signal_list(&cells)
    };
    if error.contains("@latches") {
        return format!(
            "latches aren't supported, and this design has some:\n{}  \
             If you didn't mean to make one, give the signal a value on every path through its \
             block. To gate a clock, use an enable in the flop's block instead, or a CKLNQD cell.",
            refused_signals()
        );
    }
    if error.contains("@async_loads") {
        return format!(
            "these flops have an asynchronous reset to a value that isn't constant, which isn't \
             supported:\n{}  \
             Reset them to a constant, or load the value at the clock edge.",
            refused_signals()
        );
    }
    // yosys-slang writes its own as `file:line:column: error: text`.
    let stderr = std::fs::read_to_string(work_dir.join("stderr.log")).unwrap_or_default();
    let errors: Vec<&str> = stderr.lines().filter(|l| l.contains("error: ")).collect();
    if error.starts_with("Compilation failed") && !errors.is_empty() {
        const SHOWN: usize = 10;
        let more = errors.len().saturating_sub(SHOWN);
        let more = if more > 0 {
            format!("\n    and {more} more, above")
        } else {
            String::new()
        };
        return format!(
            "the RTL has errors:\n    {}{more}",
            errors[..errors.len().min(SHOWN)].join("\n    ")
        );
    }
    error.trim_end().to_string()
}

/// A line for each signal and source line in Yosys's dump of some flops or latches.
fn signal_list(cells: &str) -> String {
    let mut latches = std::collections::BTreeSet::new();
    let mut src = "";
    for line in cells.lines().map(str::trim) {
        if let Some(value) = line.strip_prefix("attribute \\src ") {
            src = value.trim_matches('"');
        } else if let Some(signal) = line.strip_prefix("connect \\Q ") {
            // Without the bit, as there can be a cell for each.
            let name = signal.split(" [").next().unwrap_or(signal);
            latches.insert((src, name.trim_start_matches('\\')));
        } else if line == "end" {
            src = "";
        }
    }
    (latches.iter())
        .map(|(src, name)| format!("    {name}  {src}\n"))
        .collect()
}

/// Turn a wasm trap into something a person can act on.
///
/// `wasmtime`'s Display for a trap appends the whole wasm backtrace: dozens of
/// `<wasm function 32210>` frames that are meaningless without the module's
/// symbols, and which bury the one fact that matters — synthesis crashed, and
/// where. Keep the trap kind, drop the frames, and name the last pass Yosys
/// announced (from the `-l` log) so the report points at a culprit.
fn describe_wasm_trap(e: &anyhow::Error, work_dir: &Path) -> String {
    // Trap's Display already reads "wasm trap: …", so don't prefix it again.
    let kind = e
        .downcast_ref::<wasmtime::Trap>()
        .map(|t| t.to_string())
        .unwrap_or_else(|| "wasm trap".to_string());

    let last_pass = std::fs::read_to_string(work_dir.join("synth.log"))
        .ok()
        .and_then(|log| {
            log.lines()
                .filter(|l| l.contains(". Executing "))
                .next_back()
                .map(|l| l.trim().to_string())
        });

    let mut msg = String::from("the synthesis engine crashed (");
    msg.push_str(&kind);
    msg.push(')');
    match last_pass {
        Some(pass) => {
            msg.push_str("\n  it died in: ");
            msg.push_str(&pass);
        }
        None => msg.push_str("\n  (no Yosys log was captured; see the output above)"),
    }
    msg.push_str(
        "\n  A crash is an engine bug rather than a problem with your RTL, though \
         unusual input can trigger one.\n  Please report it, with the design, at \
         https://github.com/gpu-eda/Jacquard/issues",
    );
    msg
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rtl(text: &str) -> RtlFiles {
        RtlFiles {
            files: [("m.v".to_string(), text.into())].into(),
            args: vec!["m.v".to_string()],
            sources: vec!["m.v".to_string()],
        }
    }

    const SUP: &[&str] = &["a library", "memory rules"];

    #[test]
    fn signals_are_listed_once_each() {
        let cell = |src, q| {
            format!("  attribute \\src \"{src}\"\n  cell $dlatch $4\n    connect \\Q {q}\n  end\n")
        };
        let cells = cell("a.sv:2.2", "\\u0.q [0]")
            + &cell("a.sv:2.2", "\\u0.q [1]")
            + &cell("a.sv:8.2", "\\b");
        assert_eq!(signal_list(&cells), "    u0.q  a.sv:2.2\n    b  a.sv:8.2\n");
    }

    /// Every input that changes the netlist must change the key. A miss here is
    /// a stale cache hit in the field: the user silently gets a netlist built
    /// under conditions that no longer hold.
    #[test]
    fn cache_key_covers_each_direct_input() {
        let base = synth_cache_key(
            &rtl("module m(); endmodule"),
            "read_verilog m.v\n",
            b"\0asm-a",
            SUP,
        );

        assert_ne!(
            base,
            synth_cache_key(
                &rtl("module n(); endmodule"),
                "read_verilog m.v\n",
                b"\0asm-a",
                SUP
            ),
            "a different design must not reuse the netlist"
        );
        assert_ne!(
            base,
            synth_cache_key(
                &rtl("module m(); endmodule"),
                "read_slang m.v\n",
                b"\0asm-a",
                SUP
            ),
            "a different script (top module, assertions, SV frontend) must not reuse it"
        );
        assert_ne!(
            base,
            synth_cache_key(
                &rtl("module m(); endmodule"),
                "read_verilog m.v\n",
                b"\0asm-b",
                SUP
            ),
            "a different yosys.wasm must not reuse it"
        );
    }

    /// The support files arrive by `include_str!`, so editing one changes neither the
    /// design, the script, the wasm, nor `CARGO_PKG_VERSION`, which only moves at release.
    #[test]
    fn cache_key_covers_the_support_files() {
        let k = |support: &[&str]| synth_cache_key(&rtl("d"), "s", b"w", support);
        for i in 0..SUP.len() {
            let mut edited = SUP.to_vec();
            edited[i] = "edited";
            assert_ne!(k(SUP), k(&edited));
        }
        assert_ne!(k(SUP), k(&SUP[1..]));
    }

    /// A file that the script reads but `SUPPORT_FILES` lacks would be missing from the
    /// work directory. One that the script doesn't read is dead weight.
    #[test]
    fn the_script_reads_every_support_file() {
        let script = synth_script(&["m.v".to_string()], None, true, false);
        for (name, _) in SUPPORT_FILES {
            assert!(script.contains(name), "{name}");
        }
    }

    /// Keys are filenames; a stray path separator would escape the cache dir.
    #[test]
    fn cache_key_is_a_plain_filename() {
        let k = synth_cache_key(&rtl("d"), "s", b"w", SUP);
        assert!(k.starts_with("synth-") && k.ends_with(".gv"), "{k}");
        assert!(!k.contains('/') && !k.contains(".."), "{k}");
    }

    /// Guard the pinned-wasm trio against a copy-paste slip on re-pin: the
    /// download URL must reference the tag, and the hash must be a 64-char
    /// lower-hex sha256. The publish workflow greps the same consts, so keeping
    /// them internally consistent keeps the workflow and the runtime in sync.
    #[test]
    fn pinned_wasm_consts_consistent() {
        assert!(
            YOSYS_WASM_URL.contains(YOSYS_WASM_TAG),
            "YOSYS_WASM_URL must reference YOSYS_WASM_TAG (bump both together)"
        );
        assert_eq!(YOSYS_WASM_SHA256.len(), 64, "sha256 is 64 hex chars");
        assert!(
            YOSYS_WASM_SHA256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "sha256 must be lower-hex"
        );
    }
}
