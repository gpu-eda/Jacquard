# Simulation engine

*Reference — the current design as it stands in the code. The why lives in the
decision records linked from each section; the not-yet-built work is under
[Implementation status](#implementation-status). Present tense means "true
today"; if a claim here is stale, the code moved and this doc didn't.*

The simulation engine compiles a gate-level netlist into a packed GPU script and
evaluates it as a branch-free Boolean processor. A design is converted once, at
the start of a run, into an and-inverter graph; the graph is partitioned to fit a
fixed GPU block geometry, and each partition becomes a stream of `u32`
instructions the kernel executes with no per-gate dispatch. This is the path
behind `jacquard sim` (static-input replay) and the substrate the
[cosim runtime](cosim-runtime.md) drives reactively. The two keep
[state differently](cosim-runtime.md#state-two-copies-not-a-history).

## The pipeline

Compilation is a fixed sequence of lowering stages, each narrowing the design
toward the GPU's fixed shape:

```d2
vars: { d2-config: { pad: 16 } }
direction: down
netlist: "Verilog netlist\n(.gv / .v)"
db: "NetlistDB\ncells, pins, nets (CSR)"
aig: "AIG\nuniform AND-invert graph"
staged: "StagedAIG\ndeep cones split at --level-split"
parts: "Partitions\none per GPU block, resource-bounded"
script: "FlattenedScriptV1\npacked u32 instruction stream"
kernel: "GPU kernel\none block per partition"
netlist -> db -> aig -> staged -> parts -> script -> kernel
```

- **NetlistDB** parses structural (gate-level) Verilog (`sverilogparse`) into a
  flattened database of cells, pins, and nets with CSR connectivity. Behavioural
  RTL is synthesised to this form first; see the [RTL on-ramp](rtl-onramp.md).
- **AIG** rewrites all combinational logic to one uniform AND-with-invert node
  type, so the kernel needs no opcode decode ([Decision 0014](decisions/0014-aig-as-simulation-ir.md)).
- **StagedAIG** splits combinational cones too deep for one boomerang tree into
  sequential major stages.
- **Partitions** distribute the AIG's endpoint groups across GPU blocks under
  fixed resource limits, via hypergraph partitioning.
- **FlattenedScriptV1** packs each partition into the `u32` instruction stream the
  kernel reads directly ([Decision 0015](decisions/0015-boomerang-execution-model.md)).

Partitioning and script generation run automatically at simulation start; the
user only sets `NUM_BLOCKS` (2× the GPU's SM/CU count; 1 for Metal).

## The AIG

All combinational logic is one **and-inverter graph**. Every node in a
combinational cone is a `DriverType`:

```rust
pub enum DriverType {
    AndGate(usize, usize),     // two operands, each carrying an inversion bit
    InputPort(usize),          // primary input
    InputClockFlag(usize, u8), // clock edge (posedge / negedge) detector
    DFF(usize),                // D flip-flop output
    SRAM(usize),               // memory block output
    Tie0,                      // constant zero
}
```

Only `AndGate` has combinational fan-in. Each operand is encoded `aigpin << 1 |
invert`, so one node type covers the whole `{AND, NAND, OR, NOR}` family and
inverters/buffers fold into the inversion bit rather than becoming nodes. This
uniformity is the load-bearing property: because every combinational node is the
same `(a XOR xa) AND (b XOR xb)` operation, the boomerang tree evaluates them all
with a single instruction pattern. Rationale, and why AIG over BDDs / LUTs / MIG /
direct netlist execution: [Decision 0014](decisions/0014-aig-as-simulation-ir.md).

Construction (`src/aig.rs`, `AIG::from_netlistdb`) is technology-independent and
descriptor-driven. Every cell type is looked up in a cell-model-IR descriptor that
carries its pre-decomposed AIG, and that AIG is spliced straight in
([Decision 0019](decisions/0019-cell-model-ir.md)). The built-in PDKs (AIGPDK,
SKY130, GF180MCU, IHP SG13G2) ship generated descriptors, and cells outside them
supply the same kind of declarative metadata
([Decision 0010](decisions/0010-declarative-cell-metadata.md)); both take the one
descriptor path. How a PDK is onboarded: [PDK enablement](pdk-enablement.md). A
legacy per-PDK behavioural-model decomposition (`decompose_with_pdk`) survives only
as a fallback for cell types no descriptor covers. A structural cache deduplicates
identical sub-expressions, and AIG pins come out in topological order, which the
downstream level computation and scheduling rely on.

The AIG's outputs are grouped into **endpoint groups** — the units of work a
partition must realise: a primary output, a DFF (data + clock-enable), a RAM block
(address/data/enables), a `$stop`/`$finish` control node, a `$display` node, or an
inter-stage boundary pin from staging. Each group bundles the signals that must be
evaluated together; the partitioner uses the group's input set for connectivity and
the partition executor uses it for resource accounting.

## Staging deep circuits

When a design's combinational depth exceeds one 8192-wide boomerang tree,
`src/staging.rs` splits the AIG into **major stages** at user-specified level
thresholds (`--level-split 30`, or `--level-split 20,40` for two cuts). Each stage
carries its own primary inputs (the pins produced by earlier stages, or the design's
real inputs for the first), the live boundary pins it must forward, and the endpoint
groups whose depth falls within it. Major stages run sequentially — the kernel loops
over them, writing boundary values to the state buffer and re-reading them in the
next stage. Staging trades extra sequential dispatches for fitting the fixed
boomerang; without it, designs with cones deeper than ~50 levels fail partitioning
outright. Mapping details: [Decision 0015](decisions/0015-boomerang-execution-model.md).

## Partitioning

Endpoint groups are distributed across GPU blocks by **RepCut** (`src/repcut.rs`),
which builds a weighted hypergraph and cuts it with **mt-kahypar**. A hypergraph,
not a graph, because one shared AIG node reached by many endpoint groups is a single
hyperedge across all of them — cutting it costs one global-memory read shared by
every block that needs the signal, which pairwise edges cannot express. The cut
minimises Sum-of-External-Degrees, which is exactly that cross-block read count.

mt-kahypar deliberately over-partitions (≈2× the block count); `process_partitions()`
in `src/pe.rs` then greedily **merges partitions back**, scoring merge candidates by
AIG-node-bitset overlap, trying merges speculatively in parallel, and rejecting any
merge that would add boomerang stages beyond a degradation bound. The result is 2–4×
fewer partitions than the raw solution, each validated to fit the boomerang's
resource limits ([Constraints](#constraints)).

Partitioning is deterministic: the same gate-level netlist and settings give the same
partitions on every run. mt-kahypar runs with its `Deterministic` preset, and a
successful merge trial cancels only lower-ranked ones, so the best-ranked merge wins
whatever order the trials finish in. Benchmarks rely on this, because the partition
count and boomerang depth set the cost of each edge.

## The boomerang execution model

One GPU block (CUDA/HIP) or threadgroup (Metal) evaluates one partition by reducing
its endpoint groups' fan-in cones through a hierarchical binary tree — the
**boomerang**. The tree has `BOOMERANG_NUM_STAGES = 13` levels (`2^13 = 8192` leaf
positions); each thread owns 32 bits, so a block is `8192 / 32 = 256` threads
(`NUM_THREADS_V1`). The 13 levels map to three GPU mechanisms:

| Levels | Width | Mechanism |
|---|---|---|
| hier[0] | 8192 → 4096 | 256 threads, shared-memory reduction |
| hier[1–3] | 4096 → 512 | shared-memory reduction, barrier between levels |
| hier[4–7] | 512 → 32 | warp / SIMD shuffle (`__shfl_down_sync` / `simd_shuffle_down`), no barrier |
| hier[8–12] | 32 → 1 | bit operations within one `u32` on thread 0 |

Every position computes `(a XOR xora) AND (b XOR xorb) OR orb` — the AIG's
AND-with-invert, with `orb` all-ones turning a position into a pass-through. One
instruction pattern, zero branch divergence, maximal SIMT utilisation across all
backends. When a partition needs more than one 8192-wide tree, a **shuffle
permutation** (16-bit index pairs in the script) re-routes signals from shared
memory back into thread registers between stages. Full derivation:
[Decision 0015](decisions/0015-boomerang-execution-model.md).

## The flattened script

`src/flatten.rs` packs each partition into `FlattenedScriptV1`, a `u32` stream read
sequentially by the kernel, with four sections: a **metadata** block (256 u32 of
per-partition control fields at fixed indices, plus the write-out hook table that
maps each thread to the boomerang stage+position where it captures its output); a
**global-read permutation** that gathers each thread's input bits from the state
buffer; the **boomerang sections** (per stage, the shuffle permutation plus the
`xora`/`xorb`/`orb` AND-gate flags and an unused padding slot); and the **global write-out** that commits
results, SRAM ports, and output duplicates back to the state buffer. The metadata
index layout is the load-bearing contract between `flatten.rs` and every kernel.

The global-read permutation carries one subtle cross-backend detail. A read's word
index has bit 31 set when the value is an inter-stage intermediate rather than
previous-cycle state. Every decoder must strip that flag from the *index* before
indexing: `flatten.rs`, the CPU reference, the shared CUDA/HIP `kernel_v1_impl.cuh`,
and `kernel_v1.metal`. Cancelling the flag by offsetting the base pointer instead
forms an out-of-bounds address. That bug placed staged reads 2^32 words past the
buffer on ROCm, the one backend that computes the full address rather than
truncating it to 32 bits ([#203](https://github.com/gpu-eda/Jacquard/issues/203)).

## Backends and the reference model

The same `FlattenedScriptV1` runs on four backends behind one seam. The GPU kernels
each evaluate one partition per block: `csrc/kernel_v1.cu` and `csrc/kernel_v1.hip.cpp`
share `kernel_v1_impl.cuh`, and `csrc/kernel_v1.metal` is the Metal port. `sim` takes
a grid-wide barrier between stages, which needs cooperative launch; the
[cosim runtime](cosim-runtime.md) sidesteps that so its CUDA/HIP backends run without
it. A CPU reference kernel (`--check-with-cpu`) evaluates the same script bit-for-bit
and is the cross-backend equivalence oracle. Every backend is expected to produce
identical results on the same design, and that equivalence is checked in CI.

## Kernel variants

The simulation kernel has one compile-time switch, `XPROP`, which carries X-masks
([Decision 0029](decisions/0029-specialised-kernels-for-timing-and-x.md)). A run without
X-propagation gets a kernel without that work:

- **CUDA and HIP** build both versions from a template parameter. The launchers choose one with
  `SELECT_KERNEL`.
- **Metal** uses a function constant. `src/sim/metal_kernel.rs` builds the one pipeline a run needs,
  for both `sim` and `cosim`.

Timing needs no switch. The host computes arrival times
([Decision 0031](decisions/0031-arrival-times-computed-once.md)), and the kernel only compares
changed flops with two bit masks per state word when a run asks for violations.

`scripts/ci/kernel_variant_check.sh` checks on each GPU that the two versions agree on values, that a
timing report changes nothing, and that the violations and arrival times are the expected ones.

## The compiled CPU backend

`--backend cpu`, for `sim` and `cosim`, doesn't use the script. `src/compiled/` turns the AIG straight into
machine code ([Decision 0030](decisions/0030-compiled-cpu-backend.md)), so it needs no staging or
partitioning. Its `FlattenedScriptV1` comes from `io_only`. It holds the places of inputs and
outputs in the state buffer, and of what timing reports read, which the VCD code shares with the GPU backends.

- **Chunks.** `plan.rs` orders the gates depth first from the flops and cuts them into chunks of 200.
  A chunk runs only if one of its inputs changed. RAMs and output words are woken the same way.
- **Merging.** `merge.rs` counts how often each chunk runs, and how often its neighbour runs in the same
  step. Once merging would have saved enough work, it joins busy neighbours into chunks of up to 6,000
  gates, and `codegen.rs` compiles the design again. This happens at most once in a run. Quiet chunks stay
  small, so that they can still be skipped.
- **Clock domains.** An enable shared by 64 or more flops only decides when they update. It wakes no
  logic, so an idle clock edge is cheap.
- **Code.** `codegen.rs` compiles each chunk with Cranelift, in parallel. `plan.rs` knows nothing about
  Cranelift, so another code generator could be added.
- **X.** A signal fills a 64-bit word. With `--xprop` the word has three lanes, described in `lanes.rs`: whether the
  signal can be 1, its value, and whether it's surely 1. An AND gate is still one AND instruction. An inversion also
  reverses the bytes, which swaps the outer lanes. The state doesn't grow, and a change of value or of X wakes the
  same logic. Pins that can never be X skip the swap.

- **Timing.** The slacks come from the same [path timing](timing-correctness.md#from-sdf-to-a-running-gate) as the GPU's. The state buffer gets a place for each
  flop that fails and for each value that decides whether a report holds, and for nothing else. After each step the
  model compares the words that were woken with their old values. A failing flop that changed is reported, in state
  order. The reports' code is shared with the GPU backends. `cosim` reports no violations on any backend.

- **Threads.** `sim --threads N` can divide the design between two steps, when busy chunks are due to merge
  ([Decision 0034](decisions/0034-cpu-threads-own-state.md)). `divide.rs` gives each flop, RAM and output to one part, by the
  counts of what ran, and moves the state to a model for each part. A part has a copy of the logic that it needs, and publishes
  its flops that others read. In `threads.rs` each thread runs a batch of steps and records its outputs. The calling thread
  joins the records in step order, and handles assertions, `$display` and timing reports as with one thread. It divides
  only if a step has 1 µs of work for each thread and the run is long enough to repay the time to divide. After five slow
  batches in a row, the design goes back to one model.

`cosim` runs on one thread, and so does `sim` by default. Tests compare the backend with a plain AIG
interpreter on random designs, with and without X, and divided at several points of a run. CI compares one to four threads, and its VCDs and timing reports with each GPU backend's. [Cosim runtime](cosim-runtime.md#backends) covers its
part in cosim. A flop whose data
input is constant 1 reads 1 after its first enabled edge, and X before it with `--xprop`. The GPU script holds it
at a known 0.

## Outputs that depend directly on an input

`sim` takes one step for each clock edge. Each step works out the outputs from the flops
before its edge, and the output VCD shows them at the edge before, which set those flops.
An input may have changed in between, so an output that logic alone connects to an input
can't come from the step. `src/sim/direct_outputs.rs` works those out after the run, on the
CPU, from the flops in the stored states and the recorded inputs, at each time that one of
those inputs changes. The steps stay one for each edge, because timing reports number them
and compare each with the one before. `cosim` doesn't do this.

## Selective X-propagation

By default the engine is two-state: uninitialised DFF and SRAM outputs resolve to 0,
which hides init bugs and causes false mismatches against four-state RTL simulators.
`--xprop` turns on **selective** four-state simulation. Static analysis identifies
X-source signals (uninitialised DFFs, SRAM reads), and forward-cone analysis marks
each partition X-capable or X-free. Only X-capable partitions run the X-aware code
and pay its ~2× storage and ALU cost, held in X-mask words appended to the
state buffer; the rest keep the fast two-state path. In a typical SoC after reset,
under ~5% of partitions are X-capable. Output VCD then carries `x` values, and
`--check-with-cpu` has an X-aware reference. Design choices and the seven-phase
implementation are in [Decision 0016](decisions/0016-selective-x-propagation.md) and
[`docs/selective-x-propagation.md`](../selective-x-propagation.md). The reactive
extension belongs to the [cosim runtime](cosim-runtime.md): it adds undriven input
pads as a third X-source and maintains the X-mask per edge.

## Assertions and display

`assert()` and `$display`/`$write` survive synthesis as `GEM_ASSERT` / `GEM_DISPLAY`
cells (via the `gem_formal.v` techmap over Yosys `$check`/`$print` cells). The AIG
records their bit positions in the script; after each step of `sim` or `cosim` the CPU
reads those positions and acts on them (`src/sim/state_events.rs`). In `cosim` a failed
assertion also fails the run. An assertion fires a configurable action (log, pause, or
terminate, bounded by `max_failures`). A display reconstructs its message from format
strings held in JSON metadata and argument bits read from the state buffer.

## Constraints

- **Synchronous, edge-triggered logic only.** Sequential state is D flip-flops
  capturing on clock edges. What is *not* modelled is a raw level-sensitive latch
  left in the logic, and asynchronous *sequential* (self-timed) feedback. Three
  common latch-derived structures are supported: asynchronous set/reset on
  flip-flops (it lowers to an AIG overlay), clock gating via the `CKLNQD` integrated
  clock-gating cell, and latch-based register files mapped to `$__RAMGEM_SYNC_` SRAM
  cells by memory synthesis. See the latch note in
  [Decision 0014](decisions/0014-aig-as-simulation-ir.md).
- **8191 unique inputs and 8191 unique outputs per partition** — the 8192 boomerang
  leaf/write-out slots minus Tie0. Wide buses or highly-connected cones force finer
  partitioning, which raises inter-block reads.
- **4095 intermediate pins alive per stage**, and **64 SRAM output groups per
  partition** (each SRAM consumes 4 of the 256 write-out slots). SRAM-heavy designs
  may need finer partitioning than gate count alone implies.
- **Fixed boomerang geometry.** The 8192-leaf, 256-thread, 13-stage tree is one
  hardcoded design, uniform across CUDA, HIP, and Metal rather than tuned per GPU
  architecture. It assumes 32-bit lanes and a 32-wide SIMD reduction at the shuffle
  tier (levels 4–7). There is no occupancy-tuning knob; retargeting the geometry to a
  different architecture would mean redesigning the hierarchy depth and the script
  bit-packing.

When a single endpoint cannot be mapped, `--level-split` forces stage splits.

## Implementation status

Built and in use: the full NetlistDB → AIG → StagedAIG → Partitions →
FlattenedScriptV1 → kernel pipeline; all four backends (CUDA, HIP, Metal, CPU
reference) with cross-backend equivalence in CI; RepCut hypergraph partitioning with
greedy merge-back; selective X-propagation (all seven phases, including the CPU
reference and Criterion overhead benchmarks); and assertion/display support.

Decided but not yet built:

- **Dynamic X narrowing** — periodically re-scanning the X-mask and hot-swapping a
  partition from the X-aware kernel back to the fast path once its cone is X-free.
  Distinct from the shipped static X analysis. [Decision 0016](decisions/0016-selective-x-propagation.md).
- **Per-address SRAM X** — reads currently return X until the *first* write to the
  memory; finer per-address tracking is deferred. [Decision 0016](decisions/0016-selective-x-propagation.md).

## Decisions behind this

- [Decision 0014](decisions/0014-aig-as-simulation-ir.md) — AIG as the simulation IR:
  the uniform AND-invert node, the inversion-bit encoding, the decomposition path,
  and the EndpointGroup abstraction.
- [Decision 0015](decisions/0015-boomerang-execution-model.md) — the boomerang
  execution model: the 13-level reduction tree, the GPU resource limits, RepCut
  hypergraph partitioning, and the `FlattenedScriptV1` format.
- [Decision 0016](decisions/0016-selective-x-propagation.md) — selective
  X-propagation: partition-level four-state simulation behind `--xprop`.
- [Decision 0029](decisions/0029-specialised-kernels-for-timing-and-x.md) — kernels specialised for
  timing and X-propagation.
- [Decision 0030](decisions/0030-compiled-cpu-backend.md) — the CPU backend compiled from the AIG.
- [Decision 0031](decisions/0031-arrival-times-computed-once.md) — arrival times are computed on
  the host, which left X-propagation as the only switch.
