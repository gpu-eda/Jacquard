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

**Build the compiled CPU backend.** Rob accepted
[Decision 0030](../architecture/decisions/0030-compiled-cpu-backend.md) on 2026-12-28. Rob set the direction on
2026-12-28: match Verilator on the CPU, with X and timing, before more GPU work. Start with Phase 1 of
[its plan](../plans/compiled-cpu-backend.md). The
[spike](../architecture/decisions/spikes/compiled-backend.md) has a working generator, and runs the
C64 at 0.67 µs per edge without X and 2.7 with it.

- **Fix the kernel's arrival times first if timing matters to anyone now.** They reset at every
  boomerang stage, so they are too small and setup violations can be missed. The spike has the
  evidence, and [#281](https://github.com/gpu-eda/Jacquard/issues/281) a reproduction.
- **Find a busy workload.** Every benchmark here is nearly idle, and the CPU's lead depends on that.
- **[Decision 0029](../architecture/decisions/0029-specialised-kernels-for-timing-and-x.md)**
  (specialised GPU kernels) was accepted on 2026-12-29. Rob asked for it ahead of the rest of the CPU
  work, so that what it teaches can be reused there.
- **Fault simulation is answered:** the CPU beat both GPUs.

**Why the CPU.** Two earlier measurements went against the GPU; see
[the spike](../architecture/decisions/spikes/size-crossover.md).

- **Design size:** 8-thread Verilator beat Jacquard's GPU time on Rocket (14 against 33 µs per
  clock cycle), NVDLA (27 against 37) and Gemmini, at 1.8M gates (78 against 190).
- **Many C64s per dispatch:** 128 copies cost 2.2 µs/edge each. Ten Verilator processes at
  once cost 0.25.

| C64 on the M4 Pro | µs/edge |
|---|---|
| Jacquard on Metal, post-CTS netlist | 23.0–23.1 |
| Compiled from the AIG (spike), same netlist, 1 thread | 0.63 |
| Verilator 5.054, same netlist, 1 thread | 2.4–2.5 |
| Verilator, same netlist, 2 / 4 threads | 1.1 / 1.0–1.2 |
| Verilator, RTL, 1 thread | 0.083 |
| Verilator, RTL, 2 / 4 threads | 0.13 / 0.17 |

Real time is 0.0078 µs/edge. All runs used the bring-up ROM and Jacquard's own memory
and raster models. The RTL's three frames, and the first frame of the 1, 2 and 4-thread
netlist builds, have the same CRCs as Jacquard's. Jacquard ran without timing or X
checks, which Verilator doesn't offer. A GPU run was keeping one CPU core busy during
the Verilator timings.

`docs/why-jacquard.md` could cite these numbers.

**To reproduce:** the local branch `spike/verilator-c64` (not pushed) has the sources in
`docs/architecture/decisions/spikes/verilator-c64/`.

```sh
C64=~/Code/Retro/c64-tapeout build.sh gl 2 <output dir>   # or: rtl 1, boot 1
<output dir>/obj_gl2/sim 5000000 $C64/cocotb/fixtures/c64_bringup_rom.bin 2
# Expect: frame 0 ... 504x313 crc32 5e0dc4a0
```

## Rob's question: why did the GEM paper do better?

Answered in [the spike](../architecture/decisions/spikes/size-crossover.md).

- **Its CPU baseline was slower.** 8-thread Verilator took 105–133 µs per cycle on Rocket,
  against 14 on the M4 Pro.
- **Its NVDLA baseline used an old Verilator.** It ran the RTL in 3.912. On one CPU, 5.054 is five
  times faster on the same RTL, with every recorded output matching. On the M4 Pro 5.054 takes
  27–28 µs per cycle on one thread, less than Jacquard's 37 on the GPU.
- **Jacquard does more work.** Rob pointed out that the core is GEM's, plus the Metal port,
  timing and X. On an RTX 5060 Ti, GEM's original kernel runs the same scripts in 11.6 µs on
  Rocket and 11.9 on NVDLA. Jacquard's takes 16.7 and 16.8 with timing and X switched off, and
  matches GEM's once they are compiled out.
- **Its A100 has more memory bandwidth.** Gemmini's script is about 39 MB, and reading it once
  per cycle takes 95% of the run on the 5060 Ti.

The Metal port isn't a cause: the M4 Pro is slower than the 5060 Ti by less than its arithmetic is.

The source, data and logs are in `~/jacquard-bench` on `nvidia1` (5.3 GB).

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

1. The rest of Phase 4: merge the small kernels into one dispatch (Decision 0026). The prototype
   took the C64 from 33.5 to 32.0 µs/edge, before edge skipping. It is on the local branch
   `spike/kernel-variants` (not pushed).
2. Phase 7: split the `clk_pad` logic, 1,132 of 26,423 gates.
3. Phase 3 steps 2–3 (UART, bus trace) and the Phase 5 replay half, which must allow a
   different set of traced nets from the run that saved the checkpoint.
4. `jacquard sim` on Metal waits after every dispatch, so NVDLA takes about 140 µs of wall time
   per cycle for 37 µs of GPU time. Batching, as cosim does, should recover most of it.
5. Decision 0022 still says readback is the main cost. Correct that before Rob decides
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
  `profile`, `skipneg`, `verilator` and `crossover`: they hold local-only spikes.
