# Decision 0025 — Deterministic partitioning

**Status:** Accepted

**Current architecture:** [Simulation engine](../simulation-engine.md#partitioning).

**Relates to:** [Decision 0015](0015-boomerang-execution-model.md) (this record
replaces its choice of mt-kahypar preset and its cancel-on-success rule for merge
trials; the rest of 0015 stands).

## Context

The same netlist and settings partitioned differently from run to run
([#127](https://github.com/gpu-eda/Jacquard/issues/127)). Twelve runs of the C64
tapeout netlist gave between 7 and 15 partitions in its first major stage, at a
boomerang depth of 4 on five runs and 5 on seven. Depth sets the cost of each edge,
so single benchmark runs could not be compared.

There were two independent causes:

- mt-kahypar ran with `Preset::LargeK`, whose result varied with thread timing even
  when seeded.
- `process_partitions()` ran merge trials in parallel, and the first to succeed
  cancelled the rest, including better-ranked ones. With the preset fixed and this
  rule left in place, six C64 runs still gave six different results.

## Decision

- mt-kahypar runs with `Preset::Deterministic`. It takes no seed: the preset ignores
  the one the Rust binding sets.
- A successful merge trial cancels only lower-ranked trials, so the best-ranked
  merge that works is always the one taken.

## Consequences

- The same gate-level netlist and settings give the same partitions on every run,
  whatever the thread count.
- Partition quality held on the large designs. The deepest partition had the same
  number of boomerang stages before and after, and there were slightly fewer
  partitions. On the C64 the result is 12 partitions at depth 4, the shallower of
  the two depths it used to vary between.
- Partitioning takes longer. Peak memory stayed within 4% of `LargeK` on all three
  large designs.

  | Design | Partitions | Depth | Partition step | Merge step |
  |---|---|---|---|---|
  | Rocket | 35 → 32 | 12 | 9 s → 14 s | 24 s → 23 s |
  | NVDLA | 50 → 47 | 9 | 7 s → 11 s | 90 s → 100 s |
  | Gemmini | 121 → 114 | 22 | 31 s → 83 s | 241 s → 225 s |

  One run each. Rocket and NVDLA ran on an M4 Pro, Gemmini on an M2. The `LargeK`
  partition counts vary by a few from run to run.
- Simulation did not slow down where it was measured. NVDLA took 30.6 s against
  31.8 s with `LargeK` on an M2, with byte-identical output.
- Simulation speed was not measured on Rocket or Gemmini, or on CUDA or HIP.
- `generate_partitions()` assigns endpoints directly once it asks for one per
  partition. It used to rely on mt-kahypar answering differently on each retry.

## Alternatives rejected

- **`LargeK` with a seed and one thread.** Three C64 runs were identical, but
  Gemmini gave 114 partitions on an M4 Pro and 111 on an M2, where `Deterministic`
  gave 114 on both. Depth was no better on any design. Its partition step was the
  slowest of the three options: 41 s on Rocket, 18 s on NVDLA and 108 s on Gemmini.
- **Recording the partition shape beside each timing.** It explains a difference
  between two runs but does not remove it.
