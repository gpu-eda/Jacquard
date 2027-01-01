# Timing Simulation in GEM

> **See also:** [`timing-correctness.md`](timing-correctness.md) — forward-looking validation contract and timing IR requirements (in progress). The document below describes current behaviour.

This document explains the boomerang evaluation that Jacquard inherits from GEM, and how Jacquard adds timing to it.

## Current status (what ships today)

Phase 1 closed 2026-05-02; see [`plans/archive/post-phase-0-roadmap.md`](plans/archive/post-phase-0-roadmap.md).

| Capability | Status |
|---|---|
| Liberty parsing | ✅ |
| SDF back-annotation via `opensta-to-ir` | ✅ |
| Clock arrival at each flop, for launch and capture | ✅ |
| Setup/hold violation detection | ✅ every backend, in `sim` and `cosim` |
| **Symbolic violation messages** (`top/cpu/regs[7][bit 22] [word=42]`) | ✅ every backend, in `sim` and `cosim` |
| **`--timing-report <path.json>`** structured end-of-run report | ✅ every backend, in `sim` and `cosim` |
| **`--timing-summary`** human-readable text summary | ✅ every backend, in `sim` and `cosim` |
| OpenSTA detection + version check | ✅ |
| Multi-corner timing IR (`--corner <name>`) | ✅ |
| An SDF's min, typ and max values | ✅ setup uses the latest, hold the earliest |
| Per-receiver wire delay | ✅ |
| Separate rise and fall delays | ✅ |

**What "HIP" means above.** HIP is two quite different things, and for most of
this project's life the table only ever meant the first:

- **HIP-over-CUDA** — `hip-runtime-nvidia`, built with the CUDA toolkit and
  executed on an NVIDIA GPU (`HIP Tests (NVIDIA backend)`, `tesla4-runner`).
  Source-compatible with CUDA and, in practice, CUDA semantics throughout.
- **HIP on real ROCm** — an actual AMD GPU (`HIP Tests (ROCm backend)`). This
  had never been built, let alone run, until 2026-07-15, and `sim` did not run
  there at all until the non-cooperative fallback landed: the device has no
  cooperative launch, so the grid-wide barrier `sim` relies on is unavailable
  and the host drives one launch per (cycle, stage) instead. See
  [`architecture/decisions/spikes/amd-laptop-backend.md`](architecture/decisions/spikes/amd-laptop-backend.md).

Both are now covered by CI and both pass, so the ✅s above are accurate for
each. The distinction still matters when reading a green tick: it is what hid
[#203](https://github.com/gpu-eda/Jacquard/issues/203) — an out-of-bounds read
that nvcc silently truncated back into range, so CUDA and HIP-over-CUDA were
accidentally *correct* while ROCm faulted. Arrival and slack are
computed in host-side Rust and don't depend on the backend.

See [`timing-violations.md`](timing-violations.md) for the full violation-output
interface and [`why-jacquard.md`](why-jacquard.md) for positioning.

## Background: The Simulation Challenge

GEM simulates And-Inverter Graphs (AIGs) where every node is either:
- A **primary input** (value comes from VCD stimulus)
- An **AND gate** with two inputs (possibly inverted)

Traditional simulation evaluates gates in topological order, which is inherently serial. GPUs excel at massive parallelism - thousands of threads doing the same operation on different data. GEM bridges this gap with the **boomerang** architecture.

## Boomerang Evaluation

### Core Concept

The boomerang structure is a **hierarchical reduction tree** that maps an AIG onto GPU threads. It's called "boomerang" because data flows down the tree during reduction, then results are written back out at various levels - like a boomerang going out and returning.

### Hierarchy Structure

GEM uses `BOOMERANG_NUM_STAGES = 13`, meaning the tree has 2^13 = 8192 leaf positions:

```
Level 0 (inputs):   8192 positions
Level 1:            4096 positions  (8192 / 2)
Level 2:            2048 positions
Level 3:            1024 positions
Level 4:             512 positions
Level 5:             256 positions
Level 6:             128 positions
Level 7:              64 positions
Level 8:              32 positions
Level 9:              16 positions
Level 10:              8 positions
Level 11:              4 positions
Level 12:              2 positions
Level 13 (output):     1 position
```

Each level halves the number of positions by computing AND gates that combine pairs.

### Thread Organization

A GPU block has **256 threads** (`threadIdx.x` = 0..255). Each thread holds a **32-bit word** where each bit represents an independent Boolean signal:

```
Thread 0:   [bit0, bit1, bit2, ... bit31]  = 32 Boolean signals
Thread 1:   [bit0, bit1, bit2, ... bit31]  = 32 Boolean signals
...
Thread 255: [bit0, bit1, bit2, ... bit31]  = 32 Boolean signals
            ─────────────────────────────
            Total: 256 × 32 = 8192 signals per level
```

**Thread position** refers to `threadIdx.x` - which of the 256 threads we're addressing. Each thread position processes 32 signals in parallel using SIMD operations.

### Memory Layout

```cpp
__shared__ u32 shared_metadata[256];   // Partition configuration
__shared__ u32 shared_writeouts[256];  // Output staging area
__shared__ u32 shared_state[256];      // Working state (8192 bits)
```

The `shared_state` array holds the current level's values during reduction.

## The Reduction Process

### Phase 1: Level 0 → Level 1 (hier[0])

Only threads 128-255 are active. Each computes 32 AND gates in parallel:

```cpp
if(threadIdx.x >= 128) {
    u32 hier_input_a = shared_state[threadIdx.x - 128];  // From threads 0-127
    u32 hier_input_b = hier_input;                        // This thread's data

    // 32 AND gates computed simultaneously (one per bit)
    u32 ret = (hier_input_a ^ hier_flag_xora) &
              ((hier_input_b ^ hier_flag_xorb) | hier_flag_orb);

    shared_state[threadIdx.x] = ret;
}
```

The `xora`, `xorb`, and `orb` flags encode:
- `xora/xorb`: Input inversions (for AND-inverter graph)
- `orb`: Passthrough mode (when output equals input A, skip the AND)

Visual representation:
```
Before:  [T0][T1]...[T127] [T128][T129]...[T255]
              │                  │
              └───────┬──────────┘
                      │
                   AND gates (128 threads × 32 bits = 4096 gates)
                      │
                      ▼
After:   [----unused----] [T128][T129]...[T255]
                          (128 × 32 = 4096 results)
```

### Phase 2: Levels 1-3 (Shared Memory)

```cpp
for(int hi = 1; hi <= 3; ++hi) {
    int hier_width = 1 << (7 - hi);  // 64, 32, 16
    if(threadIdx.x >= hier_width && threadIdx.x < hier_width * 2) {
        u32 hier_input_a = shared_state[threadIdx.x + hier_width];
        u32 hier_input_b = shared_state[threadIdx.x + hier_width * 2];
        u32 ret = (hier_input_a ^ xora) & ((hier_input_b ^ xorb) | orb);
        shared_state[threadIdx.x] = ret;
    }
    __syncthreads();  // Barrier between levels
}
```

Each level activates fewer threads:
- Level 1: threads 64-127 (64 threads → 2048 gates)
- Level 2: threads 32-63 (32 threads → 1024 gates)
- Level 3: threads 16-31 (16 threads → 512 gates)

### Phase 3: Levels 4-7 (Warp Shuffle)

Within a single warp (32 threads), data exchange uses fast shuffle instructions instead of shared memory:

```cpp
if(threadIdx.x < 32) {
    for(int hi = 4; hi <= 7; ++hi) {
        int hier_width = 1 << (7 - hi);  // 8, 4, 2, 1
        u32 hier_input_a = __shfl_down_sync(0xffffffff, tmp_cur_hi, hier_width);
        u32 hier_input_b = __shfl_down_sync(0xffffffff, tmp_cur_hi, hier_width * 2);
        if(threadIdx.x >= hier_width && threadIdx.x < hier_width * 2) {
            tmp_cur_hi = (hier_input_a ^ xora) & ((hier_input_b ^ xorb) | orb);
        }
    }
}
```

No synchronization needed - warp shuffle is implicitly synchronized.

### Phase 4: Levels 8-12 (Bit Operations)

The final levels operate on bits within a single u32, computed by thread 0 only:

```cpp
if(threadIdx.x == 0) {
    // Level 8: 32 → 16 (operates on upper/lower halves)
    u32 r8 = ((v1 << 16) ^ xora) & ((v1 ^ xorb) | orb) & 0xffff0000;

    // Level 9: 16 → 8
    u32 r9 = ((r8 >> 8) ^ xora) & (((r8 >> 16) ^ xorb) | orb) & 0xff00;

    // Level 10: 8 → 4
    u32 r10 = ((r9 >> 4) ^ xora) & (((r9 >> 8) ^ xorb) | orb) & 0xf0;

    // Level 11: 4 → 2
    u32 r11 = ((r10 >> 2) ^ xora) & (((r10 >> 4) ^ xorb) | orb) & 0b1100;

    // Level 12: 2 → 1
    u32 r12 = ((r11 >> 1) ^ xora) & (((r11 >> 2) ^ xorb) | orb) & 0b10;

    tmp_cur_hi = r8 | r9 | r10 | r11 | r12;
}
```

### Write-Outs

Results are captured at various levels (not just the final output) and written to global memory:

```cpp
if((writeout_hook_i >> 8) == bs_i) {
    shared_writeouts[threadIdx.x] = shared_state[writeout_hook_i & 255];
}
```

This is the "return" part of the boomerang - results flow back from intermediate levels.

## How timing works

Delays don't depend on simulated values in Jacquard's model, so neither do arrival times.
`src/path_timing.rs` therefore computes them once, on the host, when timing is loaded
([Decision 0031](architecture/decisions/0031-arrival-times-computed-once.md)). The GPU never adds
up delays. It only has to say when a flop with a failing path captures a new value.

### Arrival times

For every pin in the netlist, Jacquard finds the earliest and the latest time after the clock edge
that a change can reach it:

- **Launch.** A path starts at a flop or RAM output, at that cell's own clock arrival plus its
  clock-to-Q or read delay.
- **Gates and wires.** Each gate adds the delay from the input pin in question, and each wire adds
  the delay to the pin in question. Buffers and inverters count on the branch they're on.
- **Rise and fall.** Rising and falling changes have separate times. The library says which input edge
  causes which output edge: through an inverter, a rising output starts from the falling input.
  [Decision 0032](architecture/decisions/0032-rise-and-fall-times.md).
- **Capture.** A path ends at a flop's data input, and is measured against that flop's own clock
  arrival.

For each flop, with times in picoseconds:

```
setup slack = clock period + capture clock (earliest) - latest arrival - setup time
hold slack  = earliest arrival - capture clock (latest) - hold time
```

Rising and falling data each have their own arrival, setup time and hold time. The flop's slack is the
worse of the two, rounded down to a picosecond.

`--clock-period <ps>` sets the period. Without it, `sim` uses the period that all clocks of the SDC share, and stops if
there isn't one. `cosim` gets its periods from the config or the SDC. Both
[stop if the period differs from the SDC's](timing-violations.md#clocks-that-differ-from-the-sdc).

### Violations

The flops whose slack is negative are known before the run starts, and Jacquard logs how many there
are. They go to the kernel as two bit masks per state word. When a flop in a mask captures a value
that differs from the one it held, the kernel reports the word and the bits. The host adds the flop's
name, arrival, constraint and slack from its table.

So path delays are static, as in any static timing analysis. The stimulus decides which failing paths
get used, and when. A flop that captures the value it already holds isn't reported, because the
failure would make no difference.

### `--timed` output

With `--timed`, in `sim` and `cosim`, each output, and each net traced with `--trace-signals`, changes at its latest arrival after the
clock edge. An output driven by a flop changes at that flop's clock-to-Q. Outputs that only depend on
inputs change on the edge.

## What the model leaves out

- **Some gates have one delay where the library has two.** Either edge on a mux select or an XOR input
  can raise the output, each with its own delay. The timing IR keeps one range for both, so the check
  uses the worse. An IR file from before 0.3.0 doesn't say which input edge causes which output edge.
  Every gate is then treated this way, which reports many paths as slower than they are.
- **Glitches aren't modelled.** If a late signal glitches and settles back to the value the flop
  already held, nothing is reported.
- **In `sim`, every path gets one clock period,** because a VCD doesn't say which clocks a design has. A path from
  a rising-edge flop to a falling-edge one really has half a period. So `sim` misses setup violations on it, and can
  report hold violations that aren't there. `cosim` knows the clocks from its config, and gives each path the time
  between its own two clock edges ([Decision 0036](architecture/decisions/0036-slack-per-clock-pair.md)).
- **Paths between unrelated clocks aren't checked,** such as from a JTAG clock to the system clock. The log says how
  many flops have one.
- **Paths from inputs aren't checked,** because nothing says when an input changes. OpenSTA does the
  same without input delays.
- **Reset recovery and removal aren't checked.**
- **Common clock path pessimism isn't removed.**

An event-driven simulator with SDF delays covers some of these. The
[multi-clock plan](plans/multi-clock-and-stimulus-architecture.md#open-questions-what-gate-level-simulation-with-sdf-finds)
lists what Jacquard might do about each one.

## How close it is to OpenSTA

This compares each flop's slack with OpenSTA's, from the same delays. Negative differences are on the
safe side.

| Design | Flops | Setup, median | Setup, worst | Hold, median | Hold, worst |
|---|---|---|---|---|---|
| MCU SoC, SKY130, 25 ns | 3,740 | 0 ps | -1 ps | 0 ps | 0 ps |
| JTAG debug module, GF180, 40 ns | 342 | -0.5 ps | -124 ps | -0.5 ps | -24 ps |

None of these flops has more slack in Jacquard than in OpenSTA, and both tools fail the same ones: 75
for setup in the SoC, and 80 for hold in the JTAG design. The JTAG design's one falling-edge flop is
left out, because of the half-period limit above. Its larger differences come from muxes and XORs with
one delay for two edges.

CI repeats the SoC comparison with `scripts/ci/opensta_slack_check.sh`. To compare your own design, use
the three parts of that script: `examples/flop_slack.rs`, `scripts/opensta_slack.tcl` and
`scripts/compare_slack.py`.

`scripts/compare_timing.py` compares a 16-inverter chain with CVC, an event-driven simulator, in CI.
With the SDF's maximum delays, both give 1,542 ps.
To run CVC locally, use `bash tests/timing_test/cvc/run_cvc.sh`. It needs Docker.

## References

- `src/path_timing.rs` — arrival times, checks and violation masks
- `src/event_buffer.rs` — turning the kernel's reports into named violations
- `src/liberty_parser.rs` — timing from a library
- [`timing-violations.md`](timing-violations.md) — reading and tracing violation reports
