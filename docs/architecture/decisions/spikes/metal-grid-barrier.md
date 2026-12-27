# Spike — dispatch boundaries vs. a persistent kernel on Metal

**Status:** Executed 2026-12-27 on an Apple M4 Pro (20 GPU cores, macOS 26.3).
**Answer:** on this GPU a software grid barrier inside a persistent kernel costs
about the same as a dependent dispatch, so a multi-threadgroup persistent cosim
kernel would save 0.1–0.25 µs per boundary. A *single-threadgroup* persistent
kernel is the version worth building: its barrier costs about 31 ns.

The benchmark source is in `metal-grid-barrier/` next to this doc. Its
`README.md` says how to run it.

## Question

Metal cosim runs each scheduler edge as about seven serially dependent compute
encoders (`state_prep`, flash din, one `simulate_v1_stage` per major stage, flash
step, `io_step`, an optional blit), all in one command buffer per 1024-edge batch
(`encode_and_commit_gpu_batch` in `src/sim/cosim/metal.rs`). A 159-cell design
costs about 21.7 µs per edge. Dividing by seven gives about 3 µs per encoder
boundary, which made a persistent kernel look attractive: one dispatch that loops
over edges and stages, with a barrier where the encoder boundary used to be.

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
times; tables give the median and the min–max spread. All threadgroups have 256
threads, as Jacquard's do.

**Part 1.** One command buffer holds 7000 dispatches of a kernel in which thread
0 of each threadgroup does a non-atomic `counters[tg] += 1`. If two dispatches
overlap, an increment is lost, so the final count proves whether the encoding
ordered them. The encodings are: one encoder per dispatch, as Jacquard does
today, plain and with untracked buffers and with 8 bound buffers; one serial encoder
with and without `memoryBarrierWithScope:MTLBarrierScopeBuffers` between
dispatches; one concurrent encoder (`MTLDispatchTypeConcurrent`) with and
without the barrier.

**Part 2.** One dispatch of N threadgroups loops K = 10,000 times. Each
iteration publishes a payload, crosses a grid barrier, then checks the payload of
other threadgroups. A read must be `it` or `it + 1`; anything else counts as a
bad read. Two barrier algorithms run, both driven by thread 0 of each
threadgroup and bracketed by `threadgroup_barrier(mem_flags::mem_device)`:

- **Monotonic counter.** `atomic_fetch_add(&count, 1)`, then spin until
  `count >= it * N`. It's never reset, so it needs one atomic word.
- **Sense-reversing.** Read the generation, `fetch_add` the count. The last
  arriver stores `count = 0` and increments the generation. The others spin until
  the generation changes.

MSL atomics accept only `memory_order_relaxed`, so neither barrier has
acquire/release semantics. The variants add the two MSL 3.2 tools for ordering
non-atomic memory: `atomic_thread_fence(mem_device, memory_order_seq_cst,
thread_scope_device)`, executed by every thread before arriving and after
leaving, and the `coherent(device)` buffer qualifier. The payload is either
*block* (each threadgroup owns 256 words and every thread writes one) or
*packed* (thread 0 writes one word per threadgroup, so all threadgroups share
cache lines). It's published with plain stores, relaxed atomics, or
`coherent(device)` stores.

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

GPU µs per dispatch, median of 7 (spread under ±5% except where shown):

| Encoding | N=1 | N=20 | N=40 | N=64 | Ordered? |
| --- | --- | --- | --- | --- | --- |
| encoder per dispatch (Jacquard today) | 1.05 (0.92–2.52) | 0.94 | 0.97 | 1.25 | yes |
| encoder per dispatch, untracked buffers | 0.86 | 0.94 | 0.99 | 1.24 | yes |
| encoder per dispatch, 8 buffers bound | 0.81 | 0.94 | 0.97 | 1.25 | yes |
| one serial encoder | 0.82 | 0.94 | 0.98 | 1.24 | yes |
| one serial encoder + buffer barrier | 0.81 | 0.94 | 0.97 | 1.25 | yes |
| one concurrent encoder + buffer barrier | 1.19 | 1.27 | 1.27 | 1.54 | yes |
| one concurrent encoder, no barrier | 0.14 | 0.32 | 0.52 | 0.78 | **no** (counts lost) |

Host wall time per dispatch, encode through completion, was 1.0–1.5 µs, so
encoding 7000 encoders on the CPU keeps up with the GPU.

The encoder boundary itself is free. A serial encoder already orders its
dispatches, so the explicit barrier adds nothing, and the concurrent encoder
with a barrier is 0.3–0.4 µs *slower*. What costs about 1 µs is the drain and
relaunch between two dependent dispatches. The concurrent, unordered row shows
the launch rate without that dependency.

### Part 2 — a correct grid barrier costs 0.8–1.4 µs for N ≤ 40

Plain stores are not visible to another threadgroup in the same dispatch unless
the kernel contains a device-scope fence. The first version of the kernel,
`grid_loop_v0`, has no fence, and the benchmark keeps it verbatim. Two one-line variants isolate the
cause:

| Kernel (packed payload, plain stores) | N=2 bad reads | N=20 bad reads | N=40 bad reads | µs/barrier at N=20 |
| --- | --- | --- | --- | --- |
| `grid_loop_v0` | 139,993 of 140,000 | 26.6 M of 26.6 M | 106 M of 106 M | 0.66 |
| `grid_loop_v0_coherent` (payload buffer `coherent(device)`) | 139,993 | 26.6 M | 106 M | 0.65 |
| `grid_loop_v0_fence` (adds a seq_cst device fence that **never executes**) | 0 | 0 | 0 | 0.81 |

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
fence and is the cheapest correct barrier measured:

| N threadgroups | 1 | 2 | 8 | 20 | 40 | 64 | 128 | 240 | 248 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| v0, packed, relaxed-atomic payload | 0.53 | 0.61 | 0.69 | 0.71 | 0.70 | 0.86 | 1.30 | 2.20 | timeout |
| v0 + fence, packed, plain stores | 0.61 | 0.73 | 0.80 | 0.81 | 0.83 | 1.04 | 1.64 | 3.19 | timeout |

The refactored `grid_loop` has a fence in every variant, so all of its variants
returned correct payloads. It's 0.3–0.4 µs slower than `grid_loop_v0_fence`,
which we put down to its extra control flow: a payload-mode switch and early
bail-out checks. We didn't profile it. Its µs per barrier:

| Variant | N=1 | N=2 | N=8 | N=20 | N=40 | N=64 | N=96 | N=128 | N=192 | N=240 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| monotonic, no payload | 0.86 | 0.95 | 1.01 | 1.02 | 1.07 | 1.27 | 1.55 | 2.03 | 3.15 | 4.42 |
| sense-reversing, no payload | 0.95 | 1.13 | 1.18 | 1.26 | 1.33 | 1.59 | 1.90 | 2.54 | 3.94 | 5.21 |
| monotonic, packed, plain | 0.94 | 0.99 | 1.07 | 1.10 | 1.20 | 1.38 | 1.74 | 2.21 | 3.42 | 4.65 |
| monotonic, packed, coherent(device) | 0.94 | 0.99 | 1.08 | 1.10 | 1.20 | 1.38 | 1.74 | 2.21 | 3.40 | 4.69 |
| monotonic, block, plain | 1.04 | 1.12 | 1.19 | 1.22 | 1.36 | 1.58 | 1.98 | 10.5 | 26.8 | 36.1 |
| monotonic, block, relaxed atomics | 1.00 | 1.11 | 1.18 | 1.21 | 1.36 | 1.62 | 2.06 | 13.3 | 177 | 37.8 |
| monotonic, block, coherent(device) + fence | 1.02 | 1.12 | 1.19 | 1.22 | 1.37 | 1.59 | 1.99 | 10.5 | 27.1 | 36.3 |
| sense-reversing, block, relaxed atomics | 1.11 | 1.28 | 1.38 | 1.40 | 1.56 | 1.87 | 2.42 | 14.6 | 29.8 | 38.5 |

Spreads were under ±3% for N ≤ 96. Above that, runs within one invocation
varied by up to 1.5×, and invocations varied by more: an earlier invocation
measured a 75 µs median for the packed plain variant at N = 240. Full tables
are in the benchmark's output.

- **Co-residency limit: 240 threadgroups.** Every variant worked at N = 240 and
  timed out at the first barrier, every run, at N = 248 and 256. 240 = 20 cores ×
  12 threadgroups of 256 threads, which matches 3072 resident threads per core.
  These kernels use almost no threadgroup memory. Jacquard's stage kernel uses
  several KB per threadgroup, so its limit will be lower. The watchdog worked: no
  run hung the GPU.
- **The monotonic counter beats sense-reversing** by 0.1–0.3 µs at N ≤ 64. It
  needs one atomic and no reset. Neither one failed. The sense-reversing reset
  (store 0, then bump the generation, both relaxed) never lost an arrival across
  two variants × 17 threadgroup counts × 7 runs × 10,000 barriers. Relaxed
  ordering doesn't guarantee that, though.
- **Block payload falls off a cliff past N = 96.** At N ≤ 96 a 256-word payload
  per threadgroup adds 0.2–0.4 µs. At N = 128 the barrier jumps from 2 µs to
  10–14 µs. Above about 5 threadgroups per core, we suspect per-core cache
  write-back of the dirty payload lines. This isn't diagnosed, and it doesn't
  affect the N ≤ 40 range Jacquard would use.

### Part 3 — a threadgroup barrier costs about 31 ns at 256 threads

ns per loop iteration (two barriers per iteration), median of 7, spread under 2%:

| Threads | No barriers (racy) | `threadgroup` scratch | `device` scratch, `mem_device` barriers | ns per barrier (tg / device) |
| --- | --- | --- | --- | --- |
| 32 | 50.6 | 51.4 | 103.1 | 0.4 / 26 |
| 256 | 51.9 | 114.0 | 115.9 | 31 / 32 |
| 1024 | 64.0 | 162.2 | 165.4 | 49 / 51 |

With device-memory scratch the results matched the threadgroup-memory run
exactly. Within one threadgroup, a `mem_device` barrier is enough to order device
memory, and it costs the same as a `mem_threadgroup` barrier at 256 threads. A
32-thread group is one SIMD-group, so its barrier is nearly free.

## Conclusions for a persistent cosim kernel

**The 3 µs per encoder boundary in the cosim this spike started from isn't a
boundary cost.** A dependent dispatch costs 0.94–0.98 µs of GPU time at 20–40
threadgroups, and the encoder adds nothing. Seven of them come to about 7 µs of
the 21.7 µs per edge. We infer that the other ~15 µs is the kernels' own execution.

Later profiles of the C64 tapeout support that. `simulate_v1_stage` takes about
90% of GPU time there, and script bandwidth isn't the limit. The time is latency
within each boomerang stage, plus arrival-time and X-propagation work that runs
even when both features are off. The numbers are in the
[throughput plan](../../../plans/small-design-cosim-throughput.md#results). The
159-cell design itself hasn't been profiled.

**A multi-threadgroup persistent kernel buys almost nothing on M4 Pro.** The
best correct grid barrier at N = 20–40 is 0.70 µs with an all-atomic payload, or
0.81–0.83 µs with plain stores plus a fence. A dependent dispatch costs
0.94–0.97 µs. Replacing seven dispatches would save 1–2 µs per edge. In
exchange it adds a hard co-residency limit, a spin watchdog, and a memory-ordering
rule that Metal doesn't document: plain cross-threadgroup stores are only seen
if the kernel contains a device-scope fence. That doesn't pay.

**A single-threadgroup persistent kernel is worth prototyping for designs that
fit in one partition.** When the script has one block, as the 159-cell design
does, every per-edge kernel can run in one threadgroup of 256 threads. Each
dispatch boundary then becomes a `threadgroup_barrier(mem_device)` at about
31 ns, replacing a 0.8–1.05 µs single-threadgroup dispatch. That would take
roughly 6 µs off a 21.7 µs edge, about 28%, without touching co-residency or
cross-core coherence. It doesn't
reduce the kernels' own execution time.

**For multi-partition designs, cut the number of dependent dispatches.** A
serial encoder already orders its dispatches, so per-edge encoders could be
merged into one encoder without changing behaviour, but that saves no GPU time.
Saving time means fewer dependent steps: fold `state_prep`, flash din, flash
step and `io_step` into the stage kernels, or run them on one threadgroup while
the others wait at a fenced grid barrier.

## Caveats

- One machine, one OS build (Apple M4 Pro, macOS 26.3, Metal toolchain
  32023.883). Other Apple GPU generations may cache differently. The fence
  finding especially should be re-checked on M1–M3 before anything depends on it.
- The stale-read result and its fence fix are observed behaviour, not a
  documented contract. A persistent kernel built on them should keep the
  bad-read check as a debug-mode assertion.
- Relaxed atomics order nothing in the memory model. The correct results with
  an all-atomic payload and no fence are empirical, from 7 runs × 10,000
  iterations per configuration.
- The benchmark kernels use at most 4 KB of threadgroup memory and few registers.
  Jacquard's kernels use more, which lowers the co-residency limit and may change
  launch cost.
- Barrier cost in part 3 is a difference of two loops. Removing the barrier
  also lets iterations overlap, so the per-barrier figure is approximate.
