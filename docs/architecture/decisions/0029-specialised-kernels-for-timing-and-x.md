# Decision 0029 — Kernels are specialised for timing and X-propagation

**Status:** Accepted

**Current architecture:** [Simulation engine](../simulation-engine.md).

**Relates to:** [Decision 0016](0016-selective-x-propagation.md) (its per-partition X flag stays
for runs with X on), [Decision 0026](0026-metal-cosim-dependent-dispatches.md) (measured a
prototype without this work), and Phase 4 of the
[small-design cosim throughput plan](../../plans/small-design-cosim-throughput.md).

## Context

The simulation kernel tracked arrival times and handled X-masks on every run. With timing off it
still computed every arrival. With X off it still tested a flag at each step and wrote the X
arrays.

The [kernel cost spike](spikes/kernel-cost.md) compiled both out:

| Saved with timing and X off | C64 | Rocket | NVDLA | Gemmini |
|---|---|---|---|---|
| M4 Pro | 36% | 31% | 14% | 12% |
| RTX 5060 Ti | 26% | 30% | 30% | 1% |

On the 5060 Ti the result was as fast as GEM's original kernel, which never had either feature.
Turning off only one also helped. The states were identical in every case.

## Decision

- The simulation kernel takes two compile-time switches, `TIMING` and `XPROP`. There is still
  one kernel source for CUDA and HIP and one for Metal.
- CUDA and HIP make them template parameters and build all four combinations. Metal makes them
  function constants and builds the pipeline it needs at startup.
- The host picks the variant from what the run asked for:
  - `TIMING` is on when arrivals are recorded or setup and hold constraints are loaded.
  - `XPROP` is on when the script was built with X-propagation.
- With `XPROP` on, the per-partition flag still decides which partitions carry X.
- There is no flag for users. A run that needs a feature always gets a kernel that has it.

## Consequences

- Runs with both on cost what they do today. Runs with either off get faster.
- The script format, the state layout and the FFI don't change, apart from the variant choice.
- Four combinations need testing in place of one. Each must match today's kernel on every
  backend. The spike checked this only with both features off.
- CUDA and HIP builds compile the kernel four times. The cost in build time and binary size
  hasn't been measured.
- HIP shares CUDA's source, but its gain hasn't been measured.

## Alternatives rejected

- **Leave it until the other Phase 4 work is done.** That was the plan. This is the largest gain measured so far that needs no new
  algorithm.
- **Keep one kernel and make the checks cheaper.** The X flag is already read only once per
  partition. With X off, testing it and writing the X arrays still costs 3.9 of Rocket's 16.7 µs
  on the 5060 Ti.
- **Separate source files for the fast kernel.** The copies would drift apart.
