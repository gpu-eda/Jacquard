# Handoff — small-design cosim throughput

**Plan:** [small-design cosim throughput](../plans/small-design-cosim-throughput.md) (PR #262).
**Goal:** run the C64 tapeout (`~/Code/Retro/c64-tapeout`) through `jacquard cosim`
as close to real time as possible on the M4 Pro. Rob approved executing the
whole plan; check with him only at real decision points.

## Open PRs

| PR | What | Merge rule |
|---|---|---|
| #262 | the plan, the baseline, the grid-barrier spike, the Phase 4 profile | Rob (plan) |
| #263 | Decision 0023, single-source peripherals | Rob (decision) |
| #264 | Decision 0024, traces from checkpoints (stacked on #263) | Rob (decision). Add a sentence: restore checks a pin-keyed layout hash, not a script hash, because partitioning isn't deterministic |
| #265 | Phase 3 step 1: QSPI model in `csrc/peripherals/qspi_memory.h` | after #263; code review clean; needs CUDA/HIP CI green |
| #266 | Phase 5: checkpoint/restore | after #264; CUDA/HIP never compiled locally, needs CI green |
| #267 | Phase 1: io_step skip, one encoder per batch, compute snapshot copy | code review clean; merge when CI green (code-only) |

## Next up

1. After the macOS 27 + Xcode 27 upgrade: check `xcrun gpudebug` / `gpucapture`
   exist, and re-measure the baseline and Phase 1 on a quiet machine (no other
   GPU jobs; 3 runs per config, medians). Update the plan's Results.
2. Phase 6 raster sink in the shared-header style, once #265 lands. The
   bring-up ROM (c64-tapeout branch `feat/bringup-rom`, commit `0c67373`, not
   pushed) gives colour by about edge 8.8k, plus an expected-frame JSON and a
   checker script.
3. Phase 4: per-stage latency (barriers ~42%, shuffle gather ~47%), kernel
   folding, and defaulting `--num-blocks` to at least the partition count.
4. Phase 3 steps 2–3 (UART, bus trace), Phase 7 (edge elision), the Phase 5
   replay half.

## Gotchas

- Measuring the C64: the July 16 post-CTS netlist
  (`librelane/runs/RUN_2026-07-16_05-38-58/35-openroad-resizertimingpostcts/chip_top.pnl.v`)
  needs `--level-split 30`. The July 31 run uses `sram512x8` macros the cell
  shim doesn't cover.
- Concurrent GPU jobs on the machine skew timings by up to 30×.
- Partitioning isn't deterministic (issue #127: mt-kahypar `LargeK`, unseeded), so
  partition counts and depths change between runs. Fix it before the quiet-machine
  re-measure, or record the partition shape alongside every timing.
- c64-tapeout design gap: VIC screen and character fetches don't reach memory
  (its `rom-flash-integration.md` task 2). Tell Rob if that's not already known.
- Agent worktrees under `.claude/worktrees/` can be removed once their PRs merge.
