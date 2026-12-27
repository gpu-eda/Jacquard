//! Metal dispatch-boundary and grid-barrier microbenchmark.
//!
//! See ../README.md and ../../metal-grid-barrier.md.
//!
//! All timings come from the command buffer's GPUStartTime / GPUEndTime, so
//! they exclude host encode and submit cost.

use metal::{
    CommandBufferRef, CompileOptions, ComputePipelineState, Device, MTLCommandBufferStatus,
    MTLDispatchType, MTLResourceOptions, MTLSize,
};
use objc::{msg_send, sel, sel_impl};
use std::ffi::c_void;

const KERNELS: &str = include_str!("kernels.metal");
const REPS: usize = 7;

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

/// GPU-side execution time of a completed command buffer, in seconds.
fn gpu_seconds(cb: &CommandBufferRef) -> f64 {
    let start: f64 = unsafe { msg_send![cb, GPUStartTime] };
    let end: f64 = unsafe { msg_send![cb, GPUEndTime] };
    assert!(end >= start && start > 0.0, "bad GPU timestamps {start} {end}");
    end - start
}

fn check_completed(cb: &CommandBufferRef, what: &str) {
    let status = cb.status();
    assert!(
        status == MTLCommandBufferStatus::Completed,
        "{what}: command buffer status {status:?}"
    );
}

struct Stats {
    median: f64,
    min: f64,
    max: f64,
}

fn stats(mut v: Vec<f64>) -> Stats {
    assert!(!v.is_empty());
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    Stats {
        median: v[v.len() / 2],
        min: v[0],
        max: v[v.len() - 1],
    }
}

fn pipeline(device: &Device, lib: &metal::Library, name: &str) -> ComputePipelineState {
    let f = lib.get_function(name, None).expect(name);
    device
        .new_compute_pipeline_state_with_function(&f)
        .unwrap_or_else(|e| panic!("pipeline {name}: {e}"))
}

fn read_u32s(buf: &metal::Buffer, n: usize) -> Vec<u32> {
    let p = buf.contents() as *const u32;
    unsafe { std::slice::from_raw_parts(p, n).to_vec() }
}

fn zero(buf: &metal::Buffer) {
    unsafe { std::ptr::write_bytes(buf.contents() as *mut u8, 0, buf.length() as usize) };
}

// ---------------------------------------------------------------------------
// Part 1: dispatch boundaries
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
enum DispatchMode {
    /// One compute encoder per dispatch (Jacquard cosim today).
    EncoderPerDispatch,
    /// Same, but the counter buffer is hazard-untracked.
    EncoderPerDispatchUntracked,
    /// One encoder per dispatch, binding 8 buffers like Jacquard's stage encoder.
    EncoderPerDispatch8Buffers,
    /// One serial encoder, back-to-back dispatches, no explicit barrier.
    SerialNoBarrier,
    /// One serial encoder, memoryBarrierWithScope:buffers between dispatches.
    SerialBarrier,
    /// One concurrent encoder, memoryBarrierWithScope:buffers between dispatches.
    ConcurrentBarrier,
    /// One concurrent encoder, no barrier: lower bound, dependency not honoured.
    ConcurrentNoBarrier,
}

const MTL_BARRIER_SCOPE_BUFFERS: u64 = 1;

fn part1(device: &Device, queue: &metal::CommandQueue, inc: &ComputePipelineState) {
    let dispatches = env_usize("DISPATCHES", 7000);
    println!("\n## Part 1: dependent dispatches ({dispatches} per command buffer, {REPS} reps)\n");
    println!("| mode | N TGs | GPU median us/dispatch | GPU min | GPU max | host wall median us/dispatch | counters ok |");
    println!("|---|---|---|---|---|---|---|");
    let extra: Vec<metal::Buffer> = (0..7)
        .map(|_| device.new_buffer(4096, MTLResourceOptions::StorageModeShared))
        .collect();
    let modes = [
        DispatchMode::EncoderPerDispatch,
        DispatchMode::EncoderPerDispatchUntracked,
        DispatchMode::EncoderPerDispatch8Buffers,
        DispatchMode::SerialNoBarrier,
        DispatchMode::SerialBarrier,
        DispatchMode::ConcurrentBarrier,
        DispatchMode::ConcurrentNoBarrier,
    ];
    for &n in &[1usize, 13, 20, 40, 64] {
        for &mode in &modes {
            let opts = match mode {
                DispatchMode::EncoderPerDispatchUntracked => {
                    MTLResourceOptions::StorageModeShared
                        | MTLResourceOptions::HazardTrackingModeUntracked
                }
                _ => MTLResourceOptions::StorageModeShared,
            };
            let buf = device.new_buffer((n * 4) as u64, opts);
            let mut times = Vec::new();
            let mut walls = Vec::new();
            let mut all_ok = true;
            let mut worst = u32::MAX;
            for _ in 0..REPS {
                zero(&buf);
                let t0 = std::time::Instant::now();
                let cb = queue.new_command_buffer();
                let tg = MTLSize::new(n as u64, 1, 1);
                let tpg = MTLSize::new(256, 1, 1);
                match mode {
                    DispatchMode::EncoderPerDispatch
                    | DispatchMode::EncoderPerDispatchUntracked
                    | DispatchMode::EncoderPerDispatch8Buffers => {
                        let bind_extra = matches!(mode, DispatchMode::EncoderPerDispatch8Buffers);
                        for _ in 0..dispatches {
                            let enc = cb.new_compute_command_encoder();
                            enc.set_compute_pipeline_state(inc);
                            enc.set_buffer(0, Some(&buf), 0);
                            if bind_extra {
                                for (i, b) in extra.iter().enumerate() {
                                    enc.set_buffer(1 + i as u64, Some(b), 0);
                                }
                            }
                            enc.dispatch_thread_groups(tg, tpg);
                            enc.end_encoding();
                        }
                    }
                    _ => {
                        let ty = match mode {
                            DispatchMode::ConcurrentBarrier | DispatchMode::ConcurrentNoBarrier => {
                                MTLDispatchType::Concurrent
                            }
                            _ => MTLDispatchType::Serial,
                        };
                        let barrier = matches!(
                            mode,
                            DispatchMode::SerialBarrier | DispatchMode::ConcurrentBarrier
                        );
                        let enc = cb.compute_command_encoder_with_dispatch_type(ty);
                        enc.set_compute_pipeline_state(inc);
                        enc.set_buffer(0, Some(&buf), 0);
                        for i in 0..dispatches {
                            if barrier && i > 0 {
                                let _: () = unsafe {
                                    msg_send![enc, memoryBarrierWithScope: MTL_BARRIER_SCOPE_BUFFERS]
                                };
                            }
                            enc.dispatch_thread_groups(tg, tpg);
                        }
                        enc.end_encoding();
                    }
                }
                cb.commit();
                cb.wait_until_completed();
                check_completed(cb, "part1");
                walls.push(t0.elapsed().as_secs_f64() * 1e6 / dispatches as f64);
                times.push(gpu_seconds(cb) * 1e6 / dispatches as f64);
                let c = read_u32s(&buf, n);
                let lo = *c.iter().min().unwrap();
                worst = worst.min(lo);
                if c.iter().any(|&x| x as usize != dispatches) {
                    all_ok = false;
                }
            }
            let s = stats(times);
            let ok = if all_ok {
                "yes".to_string()
            } else {
                format!("no (min {worst})")
            };
            let w = stats(walls);
            println!(
                "| {mode:?} | {n} | {:.3} | {:.3} | {:.3} | {:.3} | {ok} |",
                s.median, s.min, s.max, w.median
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Part 2: persistent kernel with a software grid barrier
// ---------------------------------------------------------------------------

#[repr(C)]
struct GridParams {
    iters: u32,
    spin_limit: u32,
    mode: u32,
    slot_mode: u32,
    layout: u32,
}

struct GridRun {
    us_per_iter: f64,
    timeout: bool,
    first_timeout_iter: u32,
    fails: u64,
    min_done: u32,
}

#[allow(clippy::too_many_arguments)]
fn grid_run(
    device: &Device,
    queue: &metal::CommandQueue,
    pso: &ComputePipelineState,
    n: usize,
    iters: u32,
    spin_limit: u32,
    mode: u32,
    slot_mode: u32,
    layout: u32,
) -> GridRun {
    let opts = MTLResourceOptions::StorageModeShared;
    let bar = device.new_buffer(16, opts);
    let status = device.new_buffer(8, opts);
    // One block of 256 payload words per TG, bound at three indices so the
    // kernel can view it as atomic, plain, or coherent(device).
    let slots = device.new_buffer((n * 256 * 4) as u64, opts);
    let fails = device.new_buffer((n * 4) as u64, opts);
    let done = device.new_buffer((n * 4) as u64, opts);
    for b in [&bar, &status, &slots, &fails, &done] {
        zero(b);
    }
    unsafe { *(status.contents() as *mut u32).add(1) = u32::MAX };
    let params = GridParams {
        iters,
        spin_limit,
        mode,
        slot_mode,
        layout,
    };
    let cb = queue.new_command_buffer();
    let enc = cb.new_compute_command_encoder();
    enc.set_compute_pipeline_state(pso);
    enc.set_buffer(0, Some(&bar), 0);
    enc.set_buffer(1, Some(&status), 0);
    enc.set_buffer(2, Some(&slots), 0);
    enc.set_buffer(3, Some(&fails), 0);
    enc.set_bytes(
        4,
        std::mem::size_of::<GridParams>() as u64,
        &params as *const GridParams as *const c_void,
    );
    enc.set_buffer(5, Some(&slots), 0);
    enc.set_buffer(7, Some(&slots), 0);
    enc.set_buffer(6, Some(&done), 0);
    enc.dispatch_thread_groups(MTLSize::new(n as u64, 1, 1), MTLSize::new(256, 1, 1));
    enc.end_encoding();
    cb.commit();
    cb.wait_until_completed();
    check_completed(cb, "grid_loop");
    let st = read_u32s(&status, 2);
    GridRun {
        us_per_iter: gpu_seconds(cb) * 1e6 / iters as f64,
        timeout: st[0] != 0,
        first_timeout_iter: st[1],
        fails: read_u32s(&fails, n).iter().map(|&x| x as u64).sum(),
        min_done: *read_u32s(&done, n).iter().min().unwrap(),
    }
}

fn part2(device: &Device, queue: &metal::CommandQueue, pso: &ComputePipelineState) {
    let iters = env_usize("GRID_ITERS", 10_000) as u32;
    let spin_limit = env_usize("SPIN_LIMIT", 1 << 20) as u32;
    let ns: Vec<usize> = match std::env::var("GRID_NS") {
        Ok(v) => v.split(',').map(|x| x.trim().parse().expect("GRID_NS")).collect(),
        Err(_) => vec![
            1, 2, 4, 8, 16, 20, 24, 32, 40, 48, 64, 96, 128, 160, 192, 224, 240, 248, 256, 272,
        ],
    };
    let only: Option<usize> = std::env::var("GRID_VARIANT").ok().map(|v| v.parse().unwrap());
    println!(
        "\n## Part 2: persistent grid barrier (K={iters}, spin_limit={spin_limit}, {REPS} reps, 256 threads/TG)\n"
    );
    // (barrier mode, slot mode, layout, label); slot modes and layouts match
    // SLOT_* and LAYOUT_* in kernels.metal.
    let variants = [
        (0u32, 0u32, 2u32, "0: monotonic counter, no payload"),
        (1, 0, 2, "1: sense-reversing, no payload"),
        (0, 1, 0, "2: monotonic counter, block payload, relaxed atomics"),
        (0, 0, 0, "3: monotonic counter, block payload, plain stores"),
        (0, 4, 0, "4: monotonic counter, block payload, plain stores + seq_cst device fence"),
        (0, 3, 0, "5: monotonic counter, block payload, coherent(device)"),
        (0, 2, 0, "6: monotonic counter, block payload, coherent(device) + seq_cst device fence"),
        (0, 1, 1, "7: monotonic counter, packed payload, relaxed atomics"),
        (0, 0, 1, "8: monotonic counter, packed payload, plain stores"),
        (0, 4, 1, "9: monotonic counter, packed payload, plain stores + seq_cst device fence"),
        (0, 3, 1, "10: monotonic counter, packed payload, coherent(device)"),
        (0, 2, 1, "11: monotonic counter, packed payload, coherent(device) + seq_cst device fence"),
        (1, 1, 0, "12: sense-reversing, block payload, relaxed atomics"),
    ];
    for (vi, &(mode, slot_mode, layout, label)) in variants.iter().enumerate() {
        if only.is_some_and(|o| o != vi) {
            continue;
        }
        println!("\n### {label}\n");
        println!("| N TGs | median us/barrier | min | max | timeouts/reps | bad payload reads (sum over reps) |");
        println!("|---|---|---|---|---|---|");
        let mut consecutive_bad = 0;
        for &n in &ns {
            let mut times = Vec::new();
            let mut timeouts = 0;
            let mut fails = 0u64;
            let mut first_to = u32::MAX;
            let mut min_done = u32::MAX;
            for _ in 0..REPS {
                let r = grid_run(device, queue, pso, n, iters, spin_limit, mode, slot_mode, layout);
                if r.timeout {
                    timeouts += 1;
                    first_to = first_to.min(r.first_timeout_iter);
                } else {
                    assert_eq!(r.min_done, iters, "no timeout but loop ended early");
                    times.push(r.us_per_iter);
                }
                min_done = min_done.min(r.min_done);
                fails += r.fails;
            }
            let t = if times.is_empty() {
                "-".to_string()
            } else {
                let s = stats(times);
                format!("{:.3} | {:.3} | {:.3}", s.median, s.min, s.max)
            };
            let t = if t == "-" { "- | - | -".to_string() } else { t };
            let to = if timeouts > 0 {
                format!("{timeouts}/{REPS} (first at iter {first_to}, min iters done {min_done})")
            } else {
                format!("0/{REPS}")
            };
            println!("| {n} | {t} | {to} | {fails} |");
            if timeouts == REPS {
                consecutive_bad += 1;
                if consecutive_bad >= 2 {
                    break;
                }
            } else {
                consecutive_bad = 0;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Part 3: single threadgroup, threadgroup_barrier only
// ---------------------------------------------------------------------------

fn part3(device: &Device, queue: &metal::CommandQueue, lib: &metal::Library) {
    let iters = env_usize("TG_ITERS", 1_000_000) as u32;
    println!(
        "\n## Part 3: one threadgroup, threadgroup_barrier loop (K={iters}, 2 barriers/iter, {REPS} reps)\n"
    );
    println!("| threads | kernel | median ns/iter | min | max | ns/barrier vs no-barrier loop | output matches tg_loop |");
    println!("|---|---|---|---|---|---|---|");
    let kernels = ["tg_loop_nobarrier", "tg_loop", "tg_loop_dev"];
    let psos: Vec<_> = kernels.iter().map(|k| pipeline(device, lib, k)).collect();
    for &threads in &[32u64, 256, 1024] {
        let mut base = 0.0f64;
        let mut reference: Option<Vec<u32>> = None;
        for (pso, &name) in psos.iter().zip(&kernels) {
            assert!(
                pso.max_total_threads_per_threadgroup() >= threads,
                "{name} cannot run {threads} threads"
            );
            let out = device.new_buffer(threads * 4, MTLResourceOptions::StorageModeShared);
            let scratch = device.new_buffer(threads * 4, MTLResourceOptions::StorageModeShared);
            let mut times = Vec::new();
            for _ in 0..REPS {
                let cb = queue.new_command_buffer();
                let enc = cb.new_compute_command_encoder();
                enc.set_compute_pipeline_state(pso);
                enc.set_buffer(0, Some(&out), 0);
                enc.set_bytes(1, 4, &iters as *const u32 as *const c_void);
                enc.set_buffer(2, Some(&scratch), 0);
                enc.dispatch_thread_groups(MTLSize::new(1, 1, 1), MTLSize::new(threads, 1, 1));
                enc.end_encoding();
                cb.commit();
                cb.wait_until_completed();
                check_completed(cb, name);
                times.push(gpu_seconds(cb) * 1e9 / iters as f64);
            }
            let s = stats(times);
            let result = read_u32s(&out, threads as usize);
            let (per_barrier, matches) = match name {
                "tg_loop_nobarrier" => {
                    base = s.median;
                    ("(baseline)".to_string(), "racy, not checked".to_string())
                }
                _ => {
                    let m = match &reference {
                        None => {
                            reference = Some(result);
                            "(reference)".to_string()
                        }
                        Some(r) => (if *r == result { "yes" } else { "NO" }).to_string(),
                    };
                    (format!("{:.2}", (s.median - base) / 2.0), m)
                }
            };
            println!(
                "| {threads} | {name} | {:.2} | {:.2} | {:.2} | {per_barrier} | {matches} |",
                s.median, s.min, s.max
            );
        }
    }
}

fn main() {
    let device = Device::system_default().expect("no Metal device");
    println!("# metal-grid-barrier on {}", device.name());
    let opts = CompileOptions::new();
    // MSL 3.2 (macOS 15) for coherent(device) and atomic_thread_fence. The
    // metal crate's enum stops at 3.1, so set the raw value.
    const MTL_LANGUAGE_VERSION_3_2: u64 = (3 << 16) | 2;
    if std::env::var_os("MSL_DEFAULT_VERSION").is_none() {
        let _: () =
            unsafe { msg_send![opts.as_ref(), setLanguageVersion: MTL_LANGUAGE_VERSION_3_2] };
    }
    let version: u64 = unsafe { msg_send![opts.as_ref(), languageVersion] };
    println!("MSL language version 0x{version:x}");
    let lib = device
        .new_library_with_source(KERNELS, &opts)
        .unwrap_or_else(|e| panic!("compile kernels: {e}"));
    let queue = device.new_command_queue();
    let inc = pipeline(&device, &lib, "inc");
    let grid_kernel = std::env::var("GRID_KERNEL").unwrap_or_else(|_| "grid_loop".into());
    println!("grid kernel: {grid_kernel}");
    let grid = pipeline(&device, &lib, &grid_kernel);
    println!(
        "grid_loop: max threads/TG {}, SIMD width {}",
        grid.max_total_threads_per_threadgroup(),
        grid.thread_execution_width()
    );
    let parts = std::env::var("PARTS").unwrap_or_else(|_| "123".into());
    if parts.contains('1') {
        part1(&device, &queue, &inc);
    }
    if parts.contains('2') {
        part2(&device, &queue, &grid);
    }
    if parts.contains('3') {
        part3(&device, &queue, &lib);
    }
}
