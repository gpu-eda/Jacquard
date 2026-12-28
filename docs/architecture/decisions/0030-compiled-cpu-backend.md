# Decision 0030 — A CPU backend compiled from the AIG

**Status:** Accepted

**Current architecture:** [Simulation engine](../simulation-engine.md).

**Relates to:** [Decision 0015](0015-boomerang-execution-model.md) (the GPU execution model, which
this doesn't change), [Decision 0016](0016-selective-x-propagation.md) (X rules),
[Decision 0027](0027-internal-clocks-from-design-state.md) (divided clocks become enables), and the
[compiled CPU backend plan](../../plans/compiled-cpu-backend.md).

## Context

Verilator on one thread beats Jacquard's GPU kernel on the C64 by nine times on the same netlist. The
C64 is limited by latency, and no planned kernel work closes that gap.

The [compiled backend spike](spikes/compiled-backend.md) generated C++ from Jacquard's AIG. On one
M4 Pro core it ran the C64 at 0.67 µs per edge. Verilator took 2.48 and Metal cosim 23. X checks
brought it to 2.7, with results identical to `--xprop`. The gain comes from skipping idle logic, so
it shrinks as a design gets busier.

## Decision

- Jacquard gets a CPU backend that runs code compiled from the AIG, not from the flattened script.
- It evaluates logic in chunks and runs a chunk only when one of its inputs has changed.
- Flops that share an enable form a clock domain. The enable decides when they update and doesn't
  wake their logic.
- X is a compile-time variant with the same rules as the GPU kernel.
- Arrival times are computed once per run. Each cycle only checks the flops that capture.
- Cranelift generates the machine code inside Jacquard, so users don't need a compiler. In the spike it
  built Gemmini in 0.9 seconds, against 30 for C++, and its code ran 10 to 20% slower.
- The chunk generator is kept separate from Cranelift, so that an LLVM route can be added for long runs.
- The GPU kernel stays, for large and busy designs. The user chooses the backend, and Jacquard
  doesn't guess.

## Consequences

- Small designs no longer need a GPU, and cosim can call peripheral models directly on every edge.
- Jacquard gains Cranelift as a dependency. It's written in Rust, like Jacquard.
- Models build so quickly that the first version doesn't need a cache.
- There are two execution engines to keep equivalent. Every feature needs a test that compares them.
- A busy design can run slower than in Verilator. The spike saw that on Rocket at under 1% of flops
  inverted at random per cycle.
- `cpu_reference.rs` stays as the reference for the script format.

## Alternatives rejected

- **Compile the flattened script.** Its 8192-bit shuffles suit a GPU and hide which logic is idle.
- **Use Verilator.** It has no X-propagation of this kind and no timing checks, and was slower on
  the same gates in every recorded workload.
- **Emit C, C++ or Zig.** Each needs a compiler on the user's machine and spends nearly all its time in
  LLVM. Gemmini took 24, 30 and 82 seconds.
- **Emit LLVM IR.** It runs about as fast as C++ and takes half as long to build, but Jacquard would have
  to ship LLVM or require it. It's the best option if a run is long enough to repay 15 seconds.
- **Keep working only on the GPU kernel.** The C64's whole edge now costs less on one core than one
  dependent dispatch on the M4 Pro.
