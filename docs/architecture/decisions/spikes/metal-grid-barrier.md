# Spike — dispatch boundaries vs. a persistent kernel on Metal

**Status:** Executed 2026-12-27 on an Apple M4 Pro (20 GPU cores, macOS 27.3.1).
**Answer:** a software grid barrier inside a persistent kernel costs nearly as much
as a dependent dispatch, so a multi-threadgroup persistent cosim kernel would save at
most about 0.25 µs per boundary. Issuing fewer dispatches saves more. A barrier inside
one threadgroup costs about 32 ns.

The benchmark source is in `metal-grid-barrier/` next to this doc. Its
`README.md` says how to run it.

## Question

Metal cosim runs each scheduler edge as a chain of dependent compute dispatches
(`state_prep`, flash din, one `simulate_v1_stage` per major stage, the flash step,
and `io_step` when a UART or bus trace is configured), all in one command buffer
per 1024-edge batch (`encode_and_commit_gpu_batch` in `src/sim/cosim/metal.rs`).
If the boundaries between them are expensive, a persistent kernel is attractive:
one dispatch that loops over edges and stages, with a barrier at each boundary.

The spike measures what each piece really costs on the M4 Pro:

1. A dependent dispatch, in each way Metal can express one.
2. A software grid barrier in a persistent kernel, and the largest threadgroup
   count at which it still works.
3. A `threadgroup_barrier` inside one threadgroup.

## Method

A standalone Rust program using the `metal` 0.29 crate, the same version
Jacquard uses. Kernels compile at runtime as MSL 3.2. Every timing is GPU time
from the command buffer's `GPUStartTime`/`GPUEndTime`, so host encode and submit
cost is excluded unless a column says otherwise. Each configuration runs seven
times; tables give the median. All threadgroups have 256
threads, as Jacquard's do.

**Part 1.** One command buffer holds 7000 dispatches of a kernel in which thread
0 of each threadgroup does a non-atomic `counters[tg] += 1`. If two dispatches
overlap, an increment is lost, so the final count proves whether the encoding
ordered them. The encodings are: one encoder per dispatch, plain, with
untracked buffers, and with 8 bound buffers; one serial encoder with and without `memoryBarrierWithScope:MTLBarrierScopeBuffers` between
dispatches; one concurrent encoder (`MTLDispatchTypeConcurrent`) with and
without the barrier.

**Part 2.** One dispatch of N threadgroups loops K = 10,000 times. Each
iteration publishes a payload, crosses a grid barrier, then checks the payload of
other threadgroups. A read must be `it` or `it + 1`; anything else counts as a
bad read. The barrier is a monotonic counter, driven by thread 0 of each threadgroup
and bracketed by `threadgroup_barrier(mem_flags::mem_device)`:
`atomic_fetch_add(&count, 1)`, then spin until `count >= it * N`. It's never reset, so
it needs one atomic word.

MSL atomics accept only `memory_order_relaxed`, so the barrier has no
acquire/release semantics. The variants add the two MSL 3.2 tools for ordering
non-atomic memory: `atomic_thread_fence(mem_device, memory_order_seq_cst,
thread_scope_device)` and the `coherent(device)` buffer qualifier. In the payload,
thread 0 writes one word per threadgroup, so all threadgroups share cache lines. It's
published with plain stores or relaxed atomics.

The benchmark also has a refactored kernel, `grid_loop`, with a sense-reversing barrier
and a 256-word payload. This doc doesn't report it, because other work was using the
GPU during its run.

Metal doesn't promise that all threadgroups of a dispatch are resident at once.
To keep a non-resident threadgroup from hanging the GPU, each spin gives up after
2^20 polls, or sooner if another threadgroup has already given up, and records a
timeout.

**Part 3.** One threadgroup of 32, 256 or 1024 threads loops 10^6 times. Each
iteration reads a neighbour's slot, barriers, writes its own slot and barriers
again. The scratch array lives in threadgroup memory (`tg_loop`) or in device
memory with `mem_device` barriers (`tg_loop_dev`). A copy with no barriers gives
the loop's own cost. Barrier cost is `(with - without) / 2`. The device-memory
result must equal the threadgroup-memory result.

## Results

### Part 1 — a dependent dispatch costs about 1 µs, however it's encoded

GPU µs per dispatch, median of 7. Individual runs were up to 21% above the median:

| Encoding | N=1 | N=13 | N=20 | N=40 | N=64 | Ordered? |
| --- | --- | --- | --- | --- | --- | --- |
| encoder per dispatch | 0.83 | 0.93 | 0.97 | 1.01 | 1.04 | yes |
| encoder per dispatch, untracked buffers | 0.87 | 0.95 | 0.98 | 0.95 | 1.02 | yes |
| encoder per dispatch, 8 buffers bound | 0.83 | 0.91 | 0.92 | 1.02 | 1.03 | yes |
| one serial encoder (Jacquard's encoding) | 0.87 | 0.93 | 0.96 | 0.99 | 1.03 | yes |
| one serial encoder + buffer barrier | 0.91 | 0.94 | 0.97 | 1.00 | 0.97 | yes |
| one concurrent encoder + buffer barrier | 1.12 | 1.19 | 1.23 | 1.25 | 1.22 | yes |
| one concurrent encoder, no barrier | 0.15 | 0.19 | 0.22 | 0.34 | 0.38 | **no** (counts lost) |

Host wall time per dispatch, encode through completion, was 0.95–1.31 µs for the
serial encodings, so encoding on the CPU keeps up with the GPU.

The encoder boundary itself is free. A serial encoder already orders its
dispatches, so the explicit barrier adds nothing, and the concurrent encoder
with a barrier is 0.2–0.3 µs *slower*. What costs about 1 µs is the drain and
relaunch between two dependent dispatches. The concurrent, unordered row shows
the launch rate without that dependency.

### Part 2 — a correct grid barrier costs 0.70–0.88 µs for 8 ≤ N ≤ 40

Plain stores are not visible to another threadgroup in the same dispatch unless
the kernel contains a device-scope fence. `grid_loop_v0` has no fence. Two one-line
variants isolate the cause:

| Kernel (plain stores) | N=2 bad reads | N=13 bad reads | N=20 bad reads | µs/barrier at N=20 |
| --- | --- | --- | --- | --- |
| `grid_loop_v0` | 139,993 of 140,000 | 10.9 M of 10.9 M | 26.3 M of 26.6 M | 0.66 |
| `grid_loop_v0_coherent` (payload buffer `coherent(device)`) | 139,993 | 10.9 M | 26.3 M | 0.66 |
| `grid_loop_v0_fence` (adds a seq_cst device fence that **never executes**) | 0 | 0 | 0 | 0.82 |

Nearly every cross-threadgroup read in `grid_loop_v0` returned the first value
it ever saw, and `coherent(device)` alone didn't change that. The fence in
`grid_loop_v0_fence` sits behind `if (p.slot_mode == 2)`, which is false in this
run. Its presence alone made every read correct and every barrier about 0.15 µs
slower. The AIR from `metal -S -emit-llvm` keeps the plain load inside the loop
in all three kernels, so the front end isn't hoisting it. The likely explanation
is that the backend compiles device loads to bypass or invalidate the per-core
cache when a kernel contains a device-scope fence. That's an inference: we can't
read the backend's output.

With relaxed atomics for the payload, `grid_loop_v0` was correct without any
fence and is the cheapest correct barrier measured. µs per barrier, median of 7:

| N threadgroups | 1 | 2 | 8 | 13 | 20 | 40 | 64 | 128 | 240 | 248 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| relaxed-atomic payload, no fence | 0.51 | 0.59 | 0.70 | 0.70 | 0.70 | 0.70 | 0.86 | 1.31 | 2.28 | timeout |
| plain stores, fence in the kernel | 0.61 | 0.73 | 0.77 | 0.81 | 0.82 | 0.88 | 1.02 | 1.63 | 3.24 | timeout |

**Co-residency limit: 240 threadgroups.** Every run worked at N = 240 and timed out at
the first barrier at N = 248. 240 = 20 cores × 12 threadgroups of 256 threads. These
kernels use almost no threadgroup memory. A kernel that uses more may have a lower
limit, which wasn't tested. The watchdog worked: no run hung the GPU.

### Part 3 — a threadgroup barrier costs about 32 ns at 256 threads

ns per loop iteration (two barriers per iteration), median of 7, spread under 8%:

| Threads | No barriers (racy) | `threadgroup` scratch | `device` scratch, `mem_device` barriers | ns per barrier (tg / device) |
| --- | --- | --- | --- | --- |
| 32 | 50.3 | 51.3 | 104.0 | 0.5 / 27 |
| 256 | 50.7 | 113.7 | 113.8 | 32 / 32 |
| 1024 | 64.2 | 163.1 | 165.3 | 49 / 51 |

With device-memory scratch the results matched the threadgroup-memory run
exactly. Within one threadgroup, a `mem_device` barrier is enough to order device
memory, and it costs the same as a `mem_threadgroup` barrier at 256 threads. A
32-thread group is one SIMD-group, so its barrier is nearly free.

## Conclusions for a persistent cosim kernel

The C64 figures here are measured on the same machine and OS. They are in the
[throughput plan](../../../plans/small-design-cosim-throughput.md#dispatch-cost-on-the-c64-2026-12-27).

**Fold the small kernels first.** The C64 tapeout has 5 dependent dispatches per
edge: two stage dispatches of 64 threadgroups and three small kernels of one. At the
part 1 costs that is about 4.7 µs per edge. Cosim timed with the three small
dispatches skipped was 7.4 µs per edge faster, out of 33.9. Folding them into the
stage kernels can't save more than that, because their work still has to run. The
three launches alone cost about 2.6 µs, so the estimate is 2.6–7 µs.

**A multi-threadgroup persistent kernel buys little on M4 Pro.** At 13 threadgroups,
one per C64 partition, the cheapest correct barrier is 0.70 µs. Using it for all five
boundaries would save about 1.2 µs per edge. At 64 threadgroups with a fence, the
barrier costs 1.02 µs and saves nothing. Once folding leaves two dispatches, the most
it could save is about 0.7 µs. In exchange it adds a co-residency limit, a spin
watchdog, and a choice between an all-atomic payload and a fence whose effect on plain
stores Metal doesn't document.

**A single-threadgroup persistent kernel is untested.** For a design with one
partition, every per-edge kernel could run in one threadgroup of 256 threads. Each
boundary would then be a 32 ns `threadgroup_barrier(mem_device)` in place of a
0.87 µs dispatch. This spike measured the barrier, not a cosim kernel built that way.

**Merging encoders saves no GPU time.** A serial encoder already orders its
dispatches, and it costs the same per dispatch as one encoder each.

## Caveats

- One machine, one OS build (Apple M4 Pro, macOS 27.3.1, Metal toolchain
  32023.928). Other Apple GPU generations may cache differently. The fence
  finding especially should be re-checked on M1–M3 before anything depends on it.
- The stale-read result and its fence fix are observed behaviour, not a
  documented contract. A persistent kernel built on them should keep the
  bad-read check as a debug-mode assertion.
- Relaxed atomics order nothing in the memory model. The correct results with
  an all-atomic payload and no fence are empirical, from 7 runs × 10,000
  iterations per configuration.
- The benchmark kernels use at most 4 KB of threadgroup memory and few registers.
  Jacquard's kernels use more, which may lower the co-residency limit and change
  launch cost.
- Barrier cost in part 3 is a difference of two loops. Removing the barrier
  also lets iterations overlap, so the per-barrier figure is approximate.
