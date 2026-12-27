# Small-design cosim throughput on Metal — exploratory roadmap

**Status:** Exploratory. Nothing here is scheduled. These are hypotheses, ranked,
each with the measurement that would confirm or kill it.

**Driving case:** the C64 tapeout (`~/Code/Retro/c64-tapeout`), a 58.7k-AIG-node
post-PnR GF180 netlist run through `jacquard cosim` on an M4 Pro (20 GPU cores).
The goal is to run it as close to real time as the architecture allows.

## Where the C64 run stands

Numbers marked *measured* come from the C64 cosim session of 2026-07-16 (the
c64-tapeout handoff `c64-cosim-video-tap/2026-07-16_23-55`). Numbers marked
*estimate* are not measured yet.

- **Per-edge wall:** 56 µs per scheduler edge, about 17.9k edges/s (*measured*).
- **Edges per C64 cycle:** `clk_pad` is 64 MHz and an on-die ÷2 divider makes the
  32 MHz `clk32`, so one C64 system cycle is 4 scheduler edges.
- **Real time:** 128M edges/s. Today's rate is about 4.5k C64 cycles/s, roughly
  1/7100 of real time. A cold KERNAL boot (about 1.5M CPU cycles) takes about
  3 hours of wall time (*measured*).
- **GPU time split:** `simulate_v1_stage` 65.7%, `gpu_io_step` 12.7%, the QSPI
  memory models about 15% (*measured*). The per-edge full-state VCD/tap snapshot
  was about 44% of wall (*measured*).
- **Fixed overhead floor:** a 159-cell QSPI fixture runs at 21.7 µs/edge
  (*measured*). That cost is almost all dispatch structure, not logic, so at
  least a third of the C64's 56 µs is overhead (*estimate*).

What the code does per edge. `encode_and_commit_gpu_batch`
(`src/sim/cosim/metal.rs`) opens a separate compute encoder for `state_prep`,
`gpu_apply_flash_din`, each major stage of `simulate_v1_stage`,
`gpu_flash_model_step` and `gpu_io_step`, plus a blit of the whole state buffer
when a VCD ring is attached. That's about 7 serially dependent GPU jobs per edge
and about 7000 per `BATCH_SIZE = 1024` batch. `gpu_io_step` is encoded on every
edge whether or not any UART or bus trace is configured.

Two facts about the C64 netlist (post-CTS, `35-openroad-resizertimingpostcts`)
shape the edge-level ideas: it has 6.2k flops, all positive-edge
(`dffq`/`dffrnq`), and no negative-edge flops or latches.

`cosim` defaults to `--num-blocks 64` (`src/bin/jacquard.rs`). The docs tell users
to pass `1` for Metal, which applies to `sim`'s positional argument, not cosim. The
C64 Makefile doesn't set it, so the C64 ran 64 threadgroups on 20 cores. No one
has swept it.

## Tier 0 — configuration and small fixes

Expected about 2× (*estimate*).

- **Drop the per-edge full-state snapshot for throughput runs.** The video tap
  only needs six signals on the `enablepixel` strobe. Per-tap GPU-side projection
  is already designed in [Decision 0022](../architecture/decisions/0022-flow-controlled-io.md);
  trace-volume reduction is the subject of a separate thread (CXXRTL-style
  techniques).
- **Skip `gpu_io_step` when no UART or bus trace is configured.** Worth 12.7% of
  GPU time on the C64.
- **Sweep `--num-blocks` (20, 40, 64, 128) and `--level-split`.** Each extra major
  stage adds a serial GPU job per edge, so fewer, wider stages may win even at
  the cost of partition quality.
- **One compute encoder per batch.** A compute encoder with the default serial
  dispatch type already orders its dispatches, so the per-edge encoder churn may
  be removable without changing any kernel. Measure GPU gaps between dispatches
  before and after with command-buffer timestamps (`--cosim-perf-json`).
- **Encode batch k+1 while batch k runs** when no CPU-side model is registered.
  The C64 has none: both QSPI memories run on the GPU. CPU encode is about 10% of
  wall and runs serially with the GPU today.

## Tier 1 — evaluate fewer edges

Expected 4× (*estimate*, fairly confident).

- **Skip edges no flop observes.** After the derived-clock support ([#185](https://github.com/gpu-eda/Jacquard/issues/185)) cuts the ÷2 divider, nothing else
  is clocked by `clk_pad`, so two of every four scheduler edges change no state.
  An edge whose domain owns no flops and drives no clock-combinational output can
  be dropped from the schedule. Confirm by checking the `clk_pad` fan-out cone
  after the divider cut.
- **Fold the `clk32` negedge into the posedge pass.** With no negedge flops, the
  negedge matters only for outputs that are a combinational function of the
  clock. The QSPI SCK is one, because the controller gates `clk32` with an enable
  to reach a 32 MHz SCK (*inferred* from the July QSPI fix, not yet traced).
  Evaluating that small clock-dependent cone for both clock values in one pass,
  and stepping the GPU QSPI models twice, gives one evaluation per C64 cycle.

## Tier 2 — one persistent kernel per batch

The largest lever and the least certain.

- **Persistent multi-threadgroup kernel.** Replace the ~7 jobs per edge with one
  dispatch that loops over the batch's edges and syncs with a software grid
  barrier on a device atomic. Metal doesn't guarantee co-residency of all
  threadgroups, but at one threadgroup per core (20 on M4 Pro) with modest
  threadgroup memory they are resident in practice. It needs a watchdog fallback
  to today's path. The tiny peripheral FSMs (`state_prep`, flash din/step,
  `io_step`) run in threadgroup 0 between barriers.
- **Single-threadgroup mode for small designs.** One threadgroup owns every
  partition and loops edges with `threadgroup_barrier` only, which costs tens of
  nanoseconds rather than a device round-trip. It uses one core instead of 20, so
  it wins only when sync dominates compute. A 59k-node design is near the
  crossover, so benchmark both.

**First spike:** microbenchmark an atomic grid barrier across 20 threadgroups on
the M4 Pro. At about 1 µs per barrier, with about 3 barriers per edge, a C64
cycle costs a few µs instead of 224 µs.

## Tier 3 — less logic per evaluation

Expected 1.5–4× on the C64 (*estimate*).

- **Partition-level activity skipping.** A partition whose gathered input words
  match the previous evaluation produces the same outputs, so it can skip its
  boomerang passes. The C64 is temporally sparse: its 32-phase sequencer clocks
  the CPU and CIA logic on only a few of every 32 `clk32` cycles. Weighting the
  RepCut hypergraph so logic behind the same clock enable lands in the same
  partition raises the hit rate. This is the multi-clock plan's
  [island skipping](multi-clock-and-stimulus-architecture.md) applied inside a
  single domain. Do it after Tier 2, because skipping compute doesn't remove
  dispatch overhead.
- **Simulate a sim-optimised netlist.** Buffers already fold into inversion bits,
  so the gain from the pre-PnR or RTL-on-ramp netlist is shallower logic and
  fewer major stages, not fewer nodes. Also find out what the 5.4k `mux2` cells
  are. A large flop array could map to an SRAM block in the simulation netlist.

## Tier 4 — shorter time to the interesting part

- **Checkpoint and restore.** Save the state buffer, SRAMs, QSPI backing stores
  and GPU peripheral state at the BASIC READY prompt, and resume from it. No
  checkpoint support exists in `src/` today. This turns every session after the
  first from hours of boot into seconds, independent of throughput.

## The ceiling

Real time needs one C64 cycle per 31 ns. Even fully fused, each cycle pays at
least one GPU-wide sync per major stage, and that sync is microseconds. The best
plausible gate-level result on Metal is 2–5 µs per C64 cycle, about 0.6–1.5% of
real time (*estimate*). At that rate a PAL frame takes about 2 s and a cold boot
2–4 minutes. The boomerang engine is built for throughput on wide designs; a
59k-node design is latency-bound instead.

Approaching 1× needs a different abstraction level:

- **Word-level RTL simulation on the CPU cores**, such as Verilator on a
  `ghdl --synth` Verilog export of the original RTL. Unmeasured; a cheap spike.
- **Fast-forward hybrid.** Run at RTL speed to the point of interest, then load
  that state into the post-PnR netlist by flop-name mapping and continue
  gate-level in Jacquard. This keeps what post-PnR cosim is for: it was the only
  thing that caught the C64's QSPI first-nibble setup race. The hard part is the
  RTL-to-post-PnR flop-name mapping.

## Suggested order

1. Tier 0 settings sweep and the two small fixes, measured with
   `--cosim-perf-json`.
2. The grid-barrier microbenchmark.
3. Tier 1 edge elision.
4. Tier 2, single-threadgroup and multi-threadgroup variants.
5. Checkpoint/restore, in parallel with any of the above.
