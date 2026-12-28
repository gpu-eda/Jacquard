# Handoff — small-design cosim throughput

**Plan:** [small-design cosim throughput](../plans/small-design-cosim-throughput.md) (PR #262).
**Goal:** run the C64 tapeout (`~/Code/Retro/c64-tapeout`) through `jacquard cosim`
as close to real time as possible on the M4 Pro. Rob approved executing the
whole plan; check with Rob only at real decision points.

## Open PRs

| PR | What | Merge rule |
|---|---|---|
| none | | |

#262 to #272 and #275 to #277 have merged, so Phase 6 (the GPU raster sink) is done. #273 tracks finding divided clocks without
declaring them in `clocks[]`, and #274 the false mismatches from `--check-with-cpu`.

## Next session should pick up

**Settle the order of the remaining work with Rob.** Verilator turned out much faster
than Jacquard on the C64, which questions the GPU tuning in Phase 4. Rob has seen the
numbers and the proposal below, and hasn't decided.

| C64 on the M4 Pro | µs/edge |
|---|---|
| Jacquard on Metal, post-CTS netlist | 23.0–23.1 |
| Verilator 5.054, same netlist, 1 thread | 2.4–2.5 |
| Verilator, same netlist, 2 / 4 threads | 1.1 / 1.0–1.2 |
| Verilator, RTL, 1 thread | 0.083 |
| Verilator, RTL, 2 / 4 threads | 0.13 / 0.17 |

Real time is 0.0078 µs/edge. All runs used the bring-up ROM and Jacquard's own memory
and raster models. The RTL's three frames, and the first frame of the 1, 2 and 4-thread
netlist builds, have the same CRCs as Jacquard's. Jacquard ran without timing or X
checks, which Verilator doesn't offer. A GPU run was keeping one CPU core busy during
the Verilator timings.

**Proposal:** use Verilator on the RTL for speed and Jacquard for netlist checks with
timing and X. Put these two ahead of Phase 4:

1. **A compiled CPU backend.** Generate code from the AIG, not the flattened script,
   whose 8192-bit shuffles suit a GPU. The netlist result shows what compiled code can do
   at this size. It needs a plan and a Proposed decision before code.
2. **Many C64s per GPU dispatch** (MC.5, cross-test sharing). Measure µs/edge against
   the number of copies. The GPU has to run about 10 copies at no extra cost to match one
   Verilator thread on the netlist.

If Rob agrees, change the plan first: it still calls word-level RTL simulation
unmeasured. `docs/why-jacquard.md` could then cite the numbers.

**To reproduce:** the local branch `spike/verilator-c64` (not pushed) has the sources in
`docs/architecture/decisions/spikes/verilator-c64/`.

```sh
C64=~/Code/Retro/c64-tapeout build.sh gl 2 <output dir>   # or: rtl 1, boot 1
<output dir>/obj_gl2/sim 5000000 $C64/cocotb/fixtures/c64_bringup_rom.bin 2
# Expect: frame 0 ... 504x313 crc32 5e0dc4a0
```

## Rob's question: why did the GEM paper do better?

Rob suggested re-running the experiments from the
[GEM paper](https://d1qx31qr3h6wln.cloudfront.net/publications/GEM.pdf) to see why it
beat Verilator when the C64 doesn't. Not started, and the paper still needs a proper read.

- A research agent reported that the paper averages 5.98× over 8-thread Verilator, and
  that its lead over a commercial event-driven tool nearly vanishes on the partly idle
  OpenPiton8 (0.95× in one test). Check both against the paper.
- Likely reason, untested: design size. The C64 has 26,423 gates in 13 partitions, so
  its time goes on latency and it can't fill the GPU. The paper's designs are far larger.
- `benchmarks/dataset` (a submodule, not initialised here) has pre-synthesized NVDLA,
  Rocket and Gemmini with stimulus. Run those first, on Jacquard and on Verilator with 1
  and 8 threads. Note the paper's GPU, CPU, and whether its Verilator ran RTL or gates:
  on the C64 that choice alone is worth about 29×.
- The result also shows at what size the GPU starts to win, which bears on the CPU
  backend proposal above.

## Boot to READY

Done. The post-CTS netlist booted the real ROMs on the M4 Pro's GPU to
`38911 BASIC BYTES FREE` and `READY.`, read from screen memory in the PSRAM model. The
prompt was there in the checkpoint at edge 280M and not in the one at 270M. That took
2 hours 2 minutes. Verilator on the RTL reached the same screen in 24 seconds, by edge
277M.

`~/jacquard-c64-ready/` on Rob's laptop holds what's needed to continue from the prompt:
the checkpoint at edge 280M, the `jacquard` binary that wrote it, its config, the frame
log, and `screen.py`, which prints the text screen from a checkpoint. A restore from it
gave the same next frame as the original run (CRC `db826653`, ending at edge 281,690,418).

```sh
cd ~/Code/Retro/c64-tapeout; K=~/jacquard-c64-ready
$K/jacquard cosim --config $K/c64_raster.json \
  librelane/runs/RUN_2026-07-16_05-38-58/35-openroad-resizertimingpostcts/chip_top.pnl.v \
  --top-module chip_top --cell-library tools/jacquard_cell_lib/sram_shim.v --level-split 30 \
  --restore $K/checkpoint --max-clock-edges 281800000
# Expect: /tmp/claude/c64_frames.jsonl has one frame, crc32 db826653. About a minute.
```

## Other open work

1. Phase 4: merge the small kernels into one dispatch (Decision 0026). The prototype
   took the C64 from 33.5 to 32.0 µs/edge, before edge skipping. It is on the local branch
   `spike/kernel-variants` (not pushed). Keep timing and X work in the kernel: Rob wants
   both, so the variant without them comes last.
2. Phase 7: split the `clk_pad` logic, 1,132 of 26,423 gates.
3. Phase 3 steps 2–3 (UART, bus trace) and the Phase 5 replay half, which must allow a
   different set of traced nets from the run that saved the checkpoint.
4. Decision 0022 still says readback is the main cost. Correct that before Rob decides
   on it.

## Gotchas

- Measuring the C64: the July 16 post-CTS netlist
  (`librelane/runs/RUN_2026-07-16_05-38-58/35-openroad-resizertimingpostcts/chip_top.pnl.v`)
  needs `--level-split 30`. The July 31 run uses `sram512x8` macros the cell
  shim doesn't cover.
- Concurrent GPU jobs on the machine skew timings by up to 30×.
- Timings from before #268 came from partitionings that varied run to run, so
  don't compare them directly with new ones.
- For before-and-after timings use `macos-runner-1` (M2, `~/jacquard-bench/bench.sh`).
  It is also a live CI runner, so check for `Runner.Worker`.
- c64-tapeout design gap, which Rob knows about: VIC screen and character fetches don't
  reach memory (its `rom-flash-integration.md` task 2). READY appears in screen memory,
  but its text won't be readable on the simulated video.
- The bring-up ROM is on the c64-tapeout branch `feat/bringup-rom` (`0c67373`, not pushed).
- #277's single model-step kernel costs the M2 about 0.5 µs/edge over two kernels. That
  was accepted for the simpler code.
- Agent worktrees under `.claude/worktrees/` can be removed once their PRs merge. Keep
  `profile`, `skipneg` and `verilator`: they hold local-only spikes.
