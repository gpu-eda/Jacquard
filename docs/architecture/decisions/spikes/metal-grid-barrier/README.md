# metal-grid-barrier benchmark

Spike code for [metal-grid-barrier.md](../metal-grid-barrier.md). It's a
standalone cargo project with its own empty `[workspace]`, so it isn't part of
the Jacquard build. It needs macOS 15 or later (the kernels use MSL 3.2) and an
Apple Silicon GPU.

```bash
cd docs/architecture/decisions/spikes/metal-grid-barrier
CARGO_TARGET_DIR=/tmp/claude/mgb-target cargo build --release
/tmp/claude/mgb-target/release/metal-grid-barrier | tee /tmp/claude/mgb-full.log
```

A full run takes about five minutes and prints markdown tables. Every number is
GPU time from the command buffer's `GPUStartTime`/`GPUEndTime`, except the
"host wall" column in part 1.

## What it runs

- **Part 1** encodes 7000 dependent dispatches of a trivial kernel `inc`
  into one command buffer, in six ways: one encoder per dispatch (with tracked
  buffers, untracked buffers, and 8 bound buffers), one serial encoder with and
  without `memoryBarrierWithScope:buffers`, and one concurrent encoder with and
  without the barrier. The "counters ok" column checks that no increment was
  lost, which proves the dispatches were ordered.
- **Part 2** launches one persistent dispatch `grid_loop` of N threadgroups that
  loops K times over a software grid barrier, and checks a cross-threadgroup data
  dependency after every barrier. Barrier spin loops give up after `SPIN_LIMIT`
  polls and set a flag, so a non-resident threadgroup can't hang the GPU.
- **Part 3** runs one threadgroup looping on `threadgroup_barrier`, with its
  scratch array in threadgroup memory and in device memory.

## Knobs (environment variables)

| Variable | Default | Effect |
| --- | --- | --- |
| `PARTS` | `123` | which parts to run |
| `DISPATCHES` | `7000` | dispatches per command buffer in part 1 |
| `GRID_ITERS` | `10000` | K, barriers per persistent dispatch in part 2 |
| `GRID_NS` | built-in list | comma-separated threadgroup counts for part 2 |
| `GRID_VARIANT` | all | run one part-2 variant by index (see the table headings) |
| `GRID_KERNEL` | `grid_loop` | `grid_loop_v0`, `grid_loop_v0_fence` or `grid_loop_v0_coherent`; with these, use variant 7 (atomics) or 8 (plain stores) |
| `SPIN_LIMIT` | `1048576` | polls per barrier wait before a threadgroup gives up |
| `TG_ITERS` | `1000000` | loop count in part 3 |
| `MSL_DEFAULT_VERSION` | unset | if set, compile with the default MSL version instead of 3.2 |

The part 2 tables in the spike doc, including the stale reads, come from:

```bash
for k in grid_loop_v0 grid_loop_v0_fence grid_loop_v0_coherent; do
  for v in 7 8; do
    GRID_KERNEL=$k PARTS=2 GRID_VARIANT=$v GRID_NS=1,2,8,13,20,40,64,128,240,248 \
      /tmp/claude/mgb-target/release/metal-grid-barrier
  done
done
```
