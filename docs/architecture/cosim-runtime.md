# Cosim runtime

*Reference — the current design as it stands in the code. The why lives in the
decision records linked from each section; the not-yet-built work is under
[Implementation status](#implementation-status). Present tense means "true
today"; if a claim here is stale, the code moved and this doc didn't.*

Cosim runs a GPU-simulated design alongside reactive peripheral models that
drive and observe the design's pins every clock edge. Unlike `sim`, which
replays a fixed input VCD, cosim lets an input depend on a design output
cycle by cycle: a SPI flash serves firmware in response to the addresses the
design issues, a UART decodes the bytes it transmits, a JTAG client single-steps
it. Rationale for the execution model: [Decision 0017](decisions/0017-cosim-execution-model.md).

```d2
# Colours and font are not set here on purpose: theme/d2-diagrams.css recolours
# every shape from the active mdBook theme's CSS variables, so the diagram tracks
# light / navy / coal / ayu instead of baking one palette. pad trims D2's default
# 100px canvas border.
vars: { d2-config: { pad: 16 } }
direction: down

# The three top-level regions carry a sentinel fill (#4f8bff / #3cbe78 / #aa78f0)
# purely as a CSS hook: theme/d2-diagrams.css remaps each to a translucent,
# theme-adaptive tint. See that file's "Region accents" section.
cpu: CPU (between batches) {
  style.fill: "#4f8bff"
  orch: Orchestration driver {
    sched: MultiClockScheduler
    policy: "Batch policy\n(force_single_edge)"
  }
  models: "Peripheral models (Tier 1)\nobserve → advance FSM → drive"
  drain: Ring drain
}

gpu: "GPU — one batch, per edge" {
  style.fill: "#3cbe78"
  prep: state_prep
  inject: "inject\n(flash MISO)"
  sim: simulate xN
  sample: "sample + advance\n(bidirectional)"
  observe: "observe\n(UART, bus trace)"
  prep -> inject -> sim -> sample -> observe
}

rings: "GPU→CPU ring buffers" {
  style.fill: "#aa78f0"
}

cpu.orch.policy -> gpu: dispatch batch
cpu.models -> gpu.prep: pin drives (BitOps)
gpu.observe -> rings: write
gpu.sample -> rings: write
rings -> cpu.drain: drain after batch
cpu.drain -> cpu.models: outputs
```

## The per-edge pipeline

The unit of time is a **scheduler edge**, not a clock cycle (see [Time: edges,
not cycles](#time-edges-not-cycles)). Each edge runs this sequence on the GPU:

```
state_prep            apply clock, GPIO, JTAG pin drives via BitOps
  → inject            bidirectional peripherals write design inputs (flash MISO)
    → simulate ×N     combinational logic evaluation, N pipeline stages
  → sample + advance  bidirectional peripherals read outputs, step their FSM
  → observe           output-only peripherals decode into ring buffers (UART, bus trace)
```

CPU-side peripheral models run *between* batches of edges, not within them, so
they see the design's output state only at batch boundaries.

## State: two copies, not a history

`sim` and `cosim` run the same kernels, but keep state differently, because of where their inputs come from.

| | `sim` | `cosim` |
|---|---|---|
| Inputs | A VCD, known before the run | Models that respond to the design's outputs |
| State kept | One copy for each clock edge of the run | Two copies: before and after the current edge |
| Length of a run | Limited by the VCD and by memory | Open-ended |

`sim` sets aside the whole history first and fills in the inputs. Each edge reads one copy and writes the next, so afterwards the
host can look at any edge. In `cosim` an edge's inputs don't exist until the edge before it has run, and runs can be long: with
1 KB of state, 10 million edges would need 10 GB. So each edge overwrites the last one's copies.

Anything in `cosim` that needs the state at every edge has to ask for it. The output VCD, signal streams and timing reports do: the
backend then records both copies after each edge, for one batch at a time ([ring buffers](#gpucpu-ring-buffers)).

### Timing violations

`violation_watch.rs` finds setup and hold violations on the host, from those copies, in the same way for every backend
([Decision 0035](decisions/0035-cosim-violations-on-the-host.md)). The kernels get no timing data. The value check looks back two
rising edges of a flop's clock, so the watch keeps a history of its own. That has only the words that reports read, and goes back
only as far as some clock needs, at most 65,536 edges or 256 MB. An edge is checked once the next one has run, because only then
are the inputs that follow it known. So a report doesn't depend on how the run is divided into batches.

## Batch dispatch

Consecutive scheduler edges are grouped into **batches** of up to
`BATCH_SIZE = 1024` and dispatched as one GPU command buffer. Between batches the
CPU steps its peripheral models, drains the ring buffers, and patches the next
batch's pin drives. A batch runs with no CPU interaction inside it, which is why
cosim is GPU-bound rather than round-trip-bound.

The batch collapses to a single edge whenever any peripheral model reports
`is_active()`. A JTAG replay mid-transmission, or a connected interactive debug
client, holds the design at one edge per dispatch for as long as it needs
per-edge coupling. This is the `force_single_edge` path; it is correct but slow,
and it is the exception, not the norm. The why, and the measured batch-utilisation
that justifies the fixed size, are in [Decision 0017](decisions/0017-cosim-execution-model.md).

On Metal, one kernel does everything between two edges of a batch, because each dependent
dispatch costs about 1 µs. `gpu_between_edges` steps the memories, raster sinks, UARTs and bus
trace for the edge that has just run, then writes the next edge's inputs. It is compiled for each run
without the peripherals that the run doesn't have. The first edge of a batch gets its inputs from
separate kernels, and the last one leaves the state for the CPU
([Decision 0026](decisions/0026-metal-cosim-dependent-dispatches.md)). CUDA and HIP launch the small
kernels separately.

## Skipped edges

In a design whose flops all use the rising edge, half of the scheduler edges change no
flop. Cosim finds those edges at startup and doesn't evaluate the design for them. The
memory models and raster sinks still need the pins that settle on such an edge. The model
step of the edge before evaluates the logic behind those pins from the new flop
values, then steps each model once more. On the C64 that logic is 57 AND gates out of 26,423.

`src/sim/cosim/edge_skip.rs` holds the rules and builds the logic as a flat list of gates.
`csrc/peripherals/output_cone.h` evaluates it on every backend. The first edge and the last
two edges of a batch are always evaluated, so the state between batches, checkpoints
included, is the same as without skipping. Skipped edges count as edges everywhere.

Cosim evaluates every edge when a VCD, signal stream, UART or bus trace reads them all, or
when the design breaks one of the rules. The startup log gives the reason, and
`--no-edge-skipping` turns skipping off. The rules are in
[Decision 0028](decisions/0028-skip-edges-that-change-no-flop.md).

## Backends

One orchestration driver runs above a `CosimBackend` trait; each backend owns the
design state and runs N consecutive edges per call.

- **CpuBackend** — the per-edge reference model. It is the cross-backend
  equivalence oracle and the reason cosim regressions run on free Linux CI.
  Throughput is not its job.
- **CompiledBackend** — `--backend cpu`, on the [compiled CPU backend](simulation-engine.md#the-compiled-cpu-backend).
  Flops and RAMs live in the compiled model, so its state buffer holds only the inputs and the nets
  that something outside the design reads. It needs no edge skipping, because an edge that changes
  nothing wakes no logic. A model-driven clock costs it nothing extra, where a GPU makes a round trip
  on every edge. It refuses checkpoints and `reg_init`.
- **MetalBackend** — runs a batch in one command buffer with GPU peripherals
  inside it. Unified memory makes the pin drives zero-copy: the CPU's write to
  an edge's ops *is* the upload.
- **CudaBackend / HipBackend** — run the same simulate kernel over managed
  memory, sidestepping the cooperative-launch grid sync that only `sim` needs.
  They ship with their GPU peripherals so reactive designs batch from the start;
  ops upload only for edges the CPU actually changed.

Every backend produces a byte-identical output VCD on the same reactive design.
That equivalence is the correctness contract for the whole runtime, checked in
CI against CpuBackend goldens. `scripts/ci/cosim_backend_check.sh` compares `--backend cpu` with the
binary's default backend. The two CPU backends share `src/sim/cosim/host_peripherals.rs`.

## Peripherals

A peripheral is one shape on either substrate: **observe** some design-output
bits, **advance an FSM** over persistent state, then **drive** some design-input
bits and/or **emit** decoded records. Where it runs follows a rule: a model that
drives inputs each edge (must react to output) can run on the CPU; a model that
only observes outputs, or exchanges data bidirectionally, runs on the GPU for
zero-copy access to the state buffer. Rationale and the full contract:
[Decision 0013](decisions/0013-plural-peripheral-configs.md).

GPU peripherals come in two patterns:

- **Observe-only** — one post-simulate kernel per edge, reading output state into
  a ring buffer. UART TX decode and bus trace.
- **Bidirectional** — a pre-simulate kernel injecting into input state plus a
  post-simulate kernel sampling and advancing the FSM. SPI flash and QSPI PSRAM.

Three tiers back each peripheral. Tier 1 is the CPU `PeripheralModel`. Tier 2 is
a GPU kernel for the core set: flash, UART and bus trace. Tier 3, single-source
peripheral compilation for user-defined peripherals, is
[not yet built](#implementation-status).

The QSPI memory model has one source. Its state machine, state struct and params
structs live in `csrc/peripherals/qspi_memory.h`, a portable C++ header that
`kernel_v1.metal`, the shared CUDA/HIP `kernel_v1_impl.cuh` and the host
`csrc/spiflash_model.cc` all include. `csrc/peripherals/jq_portable.h` maps Metal
address spaces and function qualifiers onto macros (`JQ_DEVICE`, `JQ_CONSTANT`,
`JQ_THREAD`, `JQ_FN`). The kernels `gpu_apply_flash_din` and
`gpu_model_step` only bind buffers and call `jq_qspi_apply_din_all` and
`jq_model_step`, which steps every memory with `jq_qspi_model_step_all`. The CPU backends step each memory through
`CppSpiFlash::edge_step`, which runs the same `jq_qspi_edge_step`. The header
`static_assert`s the size and every field offset of each shared struct, and the
`#[repr(C)]` mirrors in `src/sim/cosim/mod.rs` assert the same numbers. The
approach is [Decision 0023](decisions/0023-single-source-peripherals.md).

[Raster sinks](../raster-sinks.md) follow the same pattern. `csrc/peripherals/raster_sink.h`
assembles frames from a design's pixel outputs into a ring of eight buffers per sink, and
`src/sim/cosim/raster_sink.rs` hands finished frames to a socket and a log between batches.
`csrc/peripherals/model_step.h` steps the memories and the sinks together.

With one source, cross-backend equivalence can't catch a bug in the QSPI model.
`src/testbench/qspi_differential.rs` checks it instead: it drives the host build
and a protocol-level reference written separately in Rust with the same
randomized pin streams, and requires identical MISO on every step and identical
memory contents. It runs under `cargo test --lib`.

UART decode and bus trace are still written once per substrate: a CPU model in
Rust, one kernel in `kernel_v1.metal`, and one in `kernel_v1_impl.cuh` for CUDA
and HIP.

Config is plural where instances can repeat, following one back-compat pattern
(a legacy singular key folds into instance 0 of a new `Vec`):

| Peripheral | Plural | State |
|---|---|---|
| Clocks, GPIO, UART | yes | built |
| QSPI memory (flash + writable PSRAM) | yes | built; independent backing stores, CS-gated shared bus |
| Bus trace | yes | built for APB3; AHB-Lite/AHB5 not yet |
| JTAG | no (TAP daisy-chain suffices) | replay + interactive server |

## GPU→CPU ring buffers

GPU peripherals write into fixed-size ring buffers in device memory; the CPU
drains each after a batch completes, from a local `read_head` up to the
GPU-written `write_head`. No synchronisation beyond command-buffer completion is
needed. This is the only channel out of the batch today, and it is the GPU→CPU
half of the [flow-controlled I/O work](#implementation-status). When VCD output
is on, a separate per-edge snapshot ring lets a batch stay larger than one edge
without a CPU read after every edge.

## Checkpoints

A checkpoint saves the whole simulation state between two batches, and a later
run restores it and carries on as if it had never stopped. The user guide is
[Cosim Checkpoints](../checkpoints.md). The design is
[Decision 0024](decisions/0024-traces-from-checkpoints.md).

Checkpoints are taken at batch boundaries only. When one is due, the batch is
clipped to end on that edge, so nothing is captured mid-batch. The capture runs
after the ring drains, so no decoded UART byte or bus beat is in flight.

The state comes from four places:

- **The design state and SRAM** are saved by the orchestration through
  `checkpoint::DesignLayout`, keyed by the AIG pins in the script's `input_map`
  and `output_map` and by SRAM cell id rather than by position. The
  block count, the level split and the partitioner all move flops around, and keying
  by pin makes a checkpoint restore into any partitioning of the same design.
  `checkpoint::design_hash` covers those pins and the logic that drives them, so a
  design with one gate changed is rejected.
- **The backend** writes its peripheral state as named blobs through
  `CosimBackend::save_checkpoint`: each GPU peripheral's state struct and
  backing store, the ring buffers with their write heads, and the host-side ring
  read cursors. A backend names and lays out its own blobs, so a checkpoint
  restores only on the backend that wrote it. CpuBackend saves the
  `FlashState` of each host model, the same struct the GPU kernels use.
- **Raster sinks** save their state and frame ring through `RasterSinks::save`, along with
  their config. A run whose sinks differ still restores, and its sinks start afresh.
- **The CPU models** save JSON through `PeripheralModel::save_state`. The default
  returns `None`, and a run that registers a model without support refuses to
  checkpoint or restore.
- **The orchestration** saves the edge number, the schedule offset and each CDC
  jitter stream's ChaCha8 seed, stream and word position. Every jittered domain
  draws once per edge whether or not an output VCD is open, so a stream's
  position depends only on the edge count.

The rest of the loop-carried state is rebuilt on restore rather than saved:

- **The pin-drive patches** in the per-edge ops. The reset value and the flash
  reset line are recomputed from the edge number every batch. The model-driven
  inputs are re-seeded from the restored models before the first batch.
- **The VCD writers' previous values.** A resumed VCD dumps every restored value
  at the time of the last edge before the checkpoint and seeds its change
  detection from them.

What can't be captured is refused at startup: the `input.json` dispatcher, models
without `save_state`, and clocks driven by a CPU model, whose edge flags are
patched in place. Restore checks the format version, the backend, a hash of the
design's state-carrying pins and SRAM cells, and a hash of the config that
shapes the schedule and the peripherals, and rejects a mismatch with a
`CheckpointError`.

## Time: edges, not cycles

The `MultiClockScheduler` computes a deterministic interleaving of edges across
clock domains. The scheduler tick is the GCD of all half-periods and phase
offsets; the schedule repeats at the LCM of all full periods. A **scheduler
edge** is one tick; a **clock cycle** is two half-periods of one domain. UART
baud dividers, reset duration, and the `--max-clock-edges` flag all count edges,
not cycles — conflating the two is a real bug class, not a pedantic distinction.
The schedule length is capped at one million ticks, which rejects
non-commensurable clock ratios rather than building an unbounded schedule.

The scheduler drives clocks that come from outside the design.

A clock that the config leaves out never ticks, and cosim warns about it.

### Divided clocks

A clock that a flop makes, directly or through buffers and inverters, needs no entry in the config. The netlist shows it. It rises when
that flop updates from 0 to 1, and falls when it updates from 1 to 0, so its flops are gated by those edges on the parent's tick ([Decision 0027](decisions/0027-internal-clocks-from-design-state.md),
[Decision 0037](decisions/0037-clocks-from-the-design-and-sdc.md)). The log lists each one with its flop and period.

The period only matters for timing reports. A flop that only inverts itself divides by 2. For any other, reports use 2 parent
periods, the least it can be, unless the timing file's SDC or the config gives the ratio:

```json
{ "net": "core.clkdiv", "derived_from": "clk", "divide_by": 4, "name": "clkdiv" }
```

A clock that other logic makes, such as a mux or a ÷3 from two flops, has to have such an entry, or the design doesn't load. The
scheduler then drives it, and cosim warns that its phase may not match the design's.

### Clocks and the SDC

Every clock from outside needs a period, from the config, `--clock-period` or the SDC. There is no default. With a timing file,
`clocking::settle` (`src/sim/clocking.rs`) fills in the periods that the config lacks and compares the rest, right after the netlist loads. A
difference stops the run unless the user [overrides it](../timing-violations.md#clocks-that-differ-from-the-sdc). An SDC can define a clock
on any pin of its path, such as a pad's output, so the AIG keeps the source that each of those pins leads to (`AIG::clock_path_sources`).

## Constraints

- Synchronous logic only, inherited from the simulation engine.
- A CPU-side model cannot observe intra-batch state; anything needing per-edge
  visibility must set `is_active()` and pay the single-edge dispatch.
- The scheduler rejects clock sets that don't repeat within one million ticks.
- Timing reports stop edges from being skipped.

## Implementation status

Built and in use: batch dispatch, the multi-clock scheduler, all four backends
with cross-backend equivalence, the CPU and GPU peripheral tiers (1 and 2), plural
configs, the interactive JTAG server, checkpoint and restore, skipped edges, and raster sinks. These are the sections above without a
"not yet."

Decided but not yet built:

- **Flow-controlled external I/O across the batch boundary** — bounded pipes, an
  adaptive commit window replacing the fixed `BATCH_SIZE`, per-tap projection, a
  socket reactor, and a CPU→GPU input pipe. Proposed in
  [Decision 0022](decisions/0022-flow-controlled-io.md); nothing built.
- **Tier 3 single-source peripherals** — one peripheral definition compiled to
  CPU and every GPU backend. [Decision 0017](decisions/0017-cosim-execution-model.md).
- **Bus trace beyond APB3** — AHB-Lite/AHB5 decode and annotated-VCD output;
  migrating the hardcoded Wishbone trace onto the config-driven monitor.
  [Decision 0013](decisions/0013-plural-peripheral-configs.md).
- **Timing reports for several clocks.** [Decision 0036](decisions/0036-slack-per-clock-pair.md).
- **Waveforms by replay from checkpoints** — periodic checkpoints plus a log of
  CPU-model overrides, and a VCD for a window produced by restoring the nearest
  checkpoint and re-running it. Checkpoint and restore are built; replay isn't.
  [Decision 0024](decisions/0024-traces-from-checkpoints.md).
- **Min-heap scheduler** to remove the one-million-tick cap.
  [Multi-clock and stimulus architecture](../plans/multi-clock-and-stimulus-architecture.md).

Scheduling for the larger items lives in
[cosim backend portability](../plans/archive/cosim-backend-portability.md) and the
[multi-clock plan](../plans/multi-clock-and-stimulus-architecture.md).

## Decisions behind this

- [Decision 0013](decisions/0013-plural-peripheral-configs.md) — peripheral model
  architecture: the CPU/GPU split, the two GPU patterns, ring buffers, plural
  configs.
- [Decision 0017](decisions/0017-cosim-execution-model.md) — execution model: batch
  dispatch, the multi-clock scheduler, edges versus cycles, the backend seam.
- [Decision 0012](decisions/0012-cdc-jitter-injection.md) — CDC jitter injection, which
  uses the scheduler's edge timestamps as its injection point.
- [Decision 0022](decisions/0022-flow-controlled-io.md) — flow-controlled I/O (proposed;
  the future of the batch boundary).
- [Decision 0026](decisions/0026-metal-cosim-dependent-dispatches.md) — Metal keeps
  dependent dispatches rather than a persistent kernel, and merges the small ones.
- [Decision 0028](decisions/0028-skip-edges-that-change-no-flop.md) — when cosim may skip
  an edge.
