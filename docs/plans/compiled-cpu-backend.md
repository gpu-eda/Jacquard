# Compiled CPU backend

**Status:** Active. [Decision 0030](../architecture/decisions/0030-compiled-cpu-backend.md) was
accepted on 2026-12-28.

**Goal:** run gate-level netlists on a CPU at least as fast as Verilator, with the X and timing checks
that Verilator doesn't have. The first target is the C64 tapeout in cosim. The evidence is in the
[compiled backend spike](../architecture/decisions/spikes/compiled-backend.md).

## How it fits the multi-clock plan

The [multi-clock plan](multi-clock-and-stimulus-architecture.md) has two axes:

- **Spatial: islands with thin boundaries.** This backend does the same at a finer grain. A chunk is
  an island that runs only when an input changes, and a shared enable is a clock domain. On the C64
  the second idea took 4.1 µs per edge to 0.67. Islands are also the natural unit for threads.
- **Temporal: stimulus produced apart from its use.** On a GPU this avoids a round trip on every edge.
  A CPU backend has no round trip, so lockstep peripherals are cheap and this plan doesn't need it.
  Record and replay is still useful for debugging.

## Phases

### Phase 1 — `sim`, two-state

Generate machine code from the AIG with Cranelift, and run `jacquard sim` on it. Chunks, waking and clock domains work as in the spike.

**Exit:** outputs identical to the GPU's on the regression designs, Rocket and NVDLA; speed within
20% of the spike's C++, and Gemmini built in under 5 seconds.

**Built** as `jacquard sim --backend cpu`. Output VCDs match Metal's for all of the Rocket and NVDLA
recordings and 9,000 cycles of Gemmini.

| µs per cycle, M4 Pro | Spike, C++ | `--backend cpu` | Time to build the model |
|---|---|---|---|
| Rocket | 1.63 | 1.64–1.75 | 0.21 s |
| NVDLA | 8.5 | 9.3–9.8 | 0.42 s |
| Gemmini | 8.2 | 8.8 | 1.1 s |

It differs from the spike in three ways:

- It uses Cranelift 0.124, the version Jacquard's `synth` feature already brings in.
- It skips partitioning, which took far longer than building the model.
- Comparing the backends found two GPU bugs:
  [assertions and `$display`](https://github.com/gpu-eda/Jacquard/pull/283), and
  [outputs that feed a gated flop](https://github.com/gpu-eda/Jacquard/issues/284).

### Phase 2 — `cosim`

Drive the model with the existing schedule and host-side peripheral models.

**Exit:** the C64's frame CRCs match, at 0.8 µs per edge or less on the M4 Pro. That is three times
faster than Verilator on the same netlist.

**Built** as `jacquard cosim --backend cpu`. The C64 takes 0.7 µs per edge on the M4 Pro and 0.8–0.9 on
an M2, raster sink included. Its VCD matches Metal's over 20,000 edges. From power-up to the READY
prompt, 281.8 million edges, all 111 frames have the CRCs that Metal gave. That run took 4 minutes 16
seconds on the M2, at 0.9 µs per edge with a CI job alongside, against about two hours on the M4 Pro's
GPU.

### Phase 3 — X and timing

- X as a compile-time variant. The spike built X only through C++, so measure it with Cranelift first.
- Arrivals computed once per run, then checked when a flop captures. The GPU kernel's arrivals are too
  small today ([#281](https://github.com/gpu-eda/Jacquard/issues/281)), so fix that first and agree on
  the right values against OpenSTA.

**Exit:** X-masks identical to `--xprop`; violations identical to the corrected kernel; the cost of
each on the C64 recorded here.

### Phase 4 — busy designs

The spike's code is slower than Verilator's when everything is active.

- Recover XOR and multiplexer operations from the AIG.
- Lay out state so that a chunk's values sit together.
- Run islands on several threads.

**Exit:** no slower than one-thread Verilator on Rocket with every chunk running, or a recorded reason
why not.

### Later

- **Fault simulation.** 128 to 512 faulty copies per word already work in the spike. The CPU beat both
  GPUs at it.
- **An optional LLVM route** for runs of many minutes, where 10 to 20% more speed repays the build.

## Risks

- **Activity.** Every measured workload was quiet. Find a busy one before Phase 4, because that
  decides how much Phase 4 matters.
- **Cranelift is unproven here beyond two-state on Apple silicon.** Check X, 128-bit words and x86 early.
- **Two engines.** Each feature needs an equivalence test, or they will drift apart.
