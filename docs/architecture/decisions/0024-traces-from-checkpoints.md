# Decision 0024 — Cosim traces from checkpoints and replay

**Status:** Accepted (partial)

**Current architecture:** [Cosim runtime](../cosim-runtime.md).

**Relates to:** [Decision 0022](0022-flow-controlled-io.md) (flow-controlled I/O;
this record narrows its per-tap projection to a fallback), [Decision 0013](0013-plural-peripheral-configs.md)
(GPU peripherals, which live consumers become), [Decision 0021](0021-behavioral-rtl-support.md)
(the RTL on-ramp, which makes edit-and-rerun a normal way to work), [Decision 0017](0017-cosim-execution-model.md)
(batch dispatch and determinism), the multi-clock plan's MC.5 record-and-replay
([plan](../../plans/multi-clock-and-stimulus-architecture.md)), and the
[small-design cosim throughput plan](../../plans/small-design-cosim-throughput.md)
(Phase 5).

## Implementation status

Accepted 2026-12-27. Checkpoint and restore are built
([#266](https://github.com/gpu-eda/Jacquard/pull/266)). A restore is refused if the run
traces different nets from the one that wrote the checkpoint, which replay has to lift.
The override log, replay of a window and the raster sink are unbuilt.

## Context

Every trace consumer in cosim rode on one mechanism. When an output VCD, a
stimulus VCD or a signal-stream tap was configured, each edge blitted the whole
`[input_state | output_state]` buffer into a ring, and after each batch the CPU
walked the snapshots. On the C64 the video tap cost about 1 µs of a 34.6 µs edge, after
[#267](https://github.com/gpu-eda/Jacquard/pull/267) cut it from 17 µs. So speed on the
C64 was not the main reason for this decision. Three limits remained:

- A waveform existed only for nets chosen before the run. Looking at anything else meant
  running again from the start.
- A run could not be resumed, so reaching the C64's BASIC READY prompt meant repeating
  the whole boot.
- The copy moved the full state on every edge, so its cost grew with the design.

Decision 0022 proposed per-tap projection: the GPU packs only a tap's signals at
the tap's cadence. That shrinks each record but still crosses the boundary once
per triggered edge, about 8M records per second for C64 video at real time.

CXXRTL's record/replay (`backends/cxxrtl/runtime/cxxrtl/cxxrtl_replay.h` in
Yosys) takes a different approach. It records only design state: inputs, flops
and memories, as periodic complete samples plus incremental samples of what
changed. Every other net is rebuilt on demand by setting the recorded state and
re-evaluating the design. Seeking jumps to the nearest complete sample.

Jacquard can record less than CXXRTL. A cosim run is deterministic, and there are
no black boxes, so the only values that aren't a function of earlier state are
the design's inputs. Those come from three sources: the scheduler's clock and
reset drives, which are a function of the edge number; the GPU peripherals, which
are a function of their own state; and the CPU-side models' overrides, which can
depend on things outside the run, such as a JTAG client.

## Decision

Cosim observability splits by when the consumer needs the data.

- **A consumer that must watch the run live becomes a GPU device model.** It
  reads design outputs on the GPU each edge and emits a result at its own
  cadence. The first is a raster sink that assembles video frames on the GPU and
  hands the CPU one finished frame per vsync. Decision 0022's per-tap projection
  remains the fallback for live consumers that can't be summarised on the GPU.
- **Everything else comes from checkpoints and replay.** A checkpoint captures
  the full simulation state at an edge. A run records periodic checkpoints plus a
  log of CPU-model overrides, and nothing else per edge. A trace of a window is
  produced afterwards by restoring the nearest earlier checkpoint and re-running
  to the window's end with only the requested nets traced.

A checkpoint holds:

- the design state buffer and its X-mask, and SRAM contents and X-masks;
- each GPU peripheral's state struct and backing store, such as QSPI memory
  contents;
- the scheduler position (edge number and schedule offset);
- each CPU-side model's state, through a serialisation method on
  `PeripheralModel`;
- every PRNG stream's state, such as the per-domain CDC jitter streams.

A run that registers a model without serialisation support can still checkpoint
for resume, but replay of windows that model affects is refused rather than
silently wrong.

State is stored by AIG pin and SRAM cell, not by position in the state buffer.
The format carries a header with a format version and a hash of the design, and
restore rejects a checkpoint whose design hash doesn't match. The hash covers the
state-carrying pins and SRAM cells and the logic between them: every AND gate's inputs
and inversions, and what drives each flop, SRAM port and output. Hashing the state pins
alone is not enough. An edit that changes a gate without adding or removing one leaves
them all in place, and the old checkpoint would restore into a design that may never
reach that state. A hash of the compiled script would reject valid checkpoints,
because the same design compiles to a different script when the block count, the level
split or the partitioner changes. The format is not a stable
contract across versions until a later decision says so.

## Consequences

- **Throughput runs carry no per-edge trace cost.** For the C64 the override log is
  empty, since its only peripherals run on the GPU, so the record is just the
  checkpoints.
- **Waveforms cost a re-run.** A window is replayed from the nearest checkpoint,
  so checkpoint spacing bounds the replay cost. Live tracing stays available for
  short runs.
- **Resume comes for free.** Restoring a checkpoint taken at the C64's BASIC
  READY prompt replaces hours of boot.
- **A checkpoint belongs to one netlist.** With the RTL on-ramp (Decision 0021), an
  RTL edit that changes the logic invalidates it, and so can a Jacquard upgrade that
  changes the synthesis script or the pinned Yosys. Keeping the `--emit-synth` netlist
  beside a long-lived checkpoint avoids the second case. Carrying state across an edit
  by register name is possible later, but it would be a separate, explicit operation.
- **Replay shows the nets that survive synthesis.** A net that synthesis removed or
  merged is not in the netlist, so no replay can produce it.
- **Replay equivalence becomes a contract.** A replayed window's VCD must be
  byte-identical to the same window traced live, and that is tested, not assumed.
- **MC.5 builds on this.** Record-and-replay for regressions uses the same
  checkpoint and override log.
- **Smaller live-path fixes still apply.** Where a consumer stays live: GPU-side
  change detection with compaction instead of whole-buffer copies, SRAM changes
  as a write log, and alias folding of traced nets by AIG pin and invert bit.

## Alternatives rejected

- **Per-tap projection for everything** (Decision 0022 as written). It still pays a
  crossing per triggered edge, and it can't produce a waveform for a net nobody
  asked for in advance.
- **Recording state deltas every edge, as CXXRTL does.** CXXRTL needs them for
  black boxes and robustness. Jacquard's peripherals are deterministic functions
  of checkpointed state, so deltas would be redundant data.
- **Keeping the full-state snapshot and optimising its copy.** It stays
  proportional to design size on every edge, which is the cost being removed.
