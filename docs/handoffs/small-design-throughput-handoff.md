# Handoff — small-design cosim throughput

**Plan:** [small-design cosim throughput](../plans/small-design-cosim-throughput.md) (PR #262).
**Goal:** run the C64 tapeout (`~/Code/Retro/c64-tapeout`) through `jacquard cosim`
as close to real time as possible on the M4 Pro. Rob approved executing the
whole plan; check with him only at real decision points.

## Open PRs

| PR | What | Merge rule |
|---|---|---|
| #262 | the plan, the baseline, the grid-barrier spike, the Phase 4 profile, Decision 0026 (Metal keeps dependent dispatches) | Rob (plan, decision) |
| #263 | Decision 0023, single-source peripherals | Rob (decision) |
| #264 | Decision 0024, traces from checkpoints (stacked on #263) | Rob (decision) |
| #265 | Phase 3 step 1: QSPI model in `csrc/peripherals/qspi_memory.h` | after #263; code review clean; CI green |
| #266 | Phase 5: checkpoint/restore | after #264; CI green on every backend |

#263 and #264 fail the docs check only because they link to the plan. Merge #262
first, then rebase them. #267 (Phase 1) and #268
(deterministic partitioning, Decision 0025) merged on 2026-12-27.

## Next up

1. Phase 6 raster sink in the shared-header style, once #265 lands. The
   bring-up ROM (c64-tapeout branch `feat/bringup-rom`, commit `0c67373`, not
   pushed) gives colour by about edge 8.8k, plus an expected-frame JSON and a
   checker script.
2. Phase 4. First merge the small kernels into one dispatch (Decision 0026). The
   prototype took the C64 from 33.5 to 32.0 µs/edge. Then look at the small kernels'
   own work (about 5 µs) and the stage kernels' fixed cost (about 8 µs). Keep timing
   and X work in the kernel: Rob wants both, so the variant without them waits until
   after this. The prototypes are on the local branch `spike/kernel-variants` (not
   pushed), with the scripts that generate, check and time them.
3. Phase 7, alongside Phase 4. Prototype dropping the falling-edge evaluations,
   with the flash pins' cone evaluated from the new flop values. Then split the
   `clk_pad` domain, which needs 1,132 of 26,423 gates.
4. Phase 3 steps 2–3 (UART, bus trace) and the Phase 5 replay half.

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
- c64-tapeout design gap: VIC screen and character fetches don't reach memory
  (its `rom-flash-integration.md` task 2). Tell Rob if that's not already known.
- Agent worktrees under `.claude/worktrees/` can be removed once their PRs merge.
