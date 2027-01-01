# Decision 0034 — CPU threads each own part of the state

**Status:** Accepted

**Current architecture:** [Simulation engine](../simulation-engine.md).

**Evidence:** [the threads spike](spikes/cpu-threads.md), with all measurements and how Verilator, RepCut and P²SIM work.

**Relates to:** [Decision 0030](0030-compiled-cpu-backend.md) (the CPU backend, which runs on one thread),
[Decision 0016](0016-selective-x-propagation.md) (X), [Decision 0031](0031-arrival-times-computed-once.md) and
[Decision 0033](0033-value-check-for-timing-reports.md) (timing), and the
[compiled CPU backend plan](../../plans/compiled-cpu-backend.md).

## Context

On `fft`, a design that is busy on every cycle, the CPU backend matches Verilator on one thread. Verilator gets about
twice as fast on four threads, and the backend can use only one. X and timing come next in the plan, and they could be
built in a way that makes threads hard to add. So the layout is decided now, and built after them.

The spike ran one design on several threads. These are µs per step on an idle M2 with four performance cores:

| | 1 thread | 2 | 3 | 4 | Verilator, 4 threads | Logic copied for 4 |
|---|---|---|---|---|---|---|
| `fft`, busy | 32.4 | 17.5 | 9.2 | 5.5 | 14.3 | 0% |
| `sha256`, busy | 4.9 | 3.0 | 2.6 | 2.3 | not run | 13% |
| Rocket, mostly idle | 1.7 | 1.6 | 1.4 | 1.5 | not run | 1% |

A step is one edge of the schedule, for which `Model::step` runs once.

## Decision

### Who owns what

- Each flop, RAM and output belongs to one thread. The thread has its own `Model`, with a copy of all the logic that its
  flops, RAMs and outputs depend on. Two threads may evaluate the same gate.
- A model shares no memory with another model, apart from the published state below.
- A RAM is never divided, because a read has to see the contents from before a write on the same edge.
- `src/repcut.rs` divides the design, as it does for the GPU. Each gate is weighted by how often it ran. The run loop
  already counts that for merging chunks.

### One step

1. Wait until every other thread has published the previous step.
2. Read the published state that this part uses. Where a bit changed, set it in the model and wake the logic behind it.
3. Apply the inputs, evaluate, and commit this part's flops and RAMs.
4. Wait until every other thread has finished step 2.
5. Publish the bits that changed.

Threads don't wait in the middle of an evaluation. The second wait is short, because the others read before they
evaluate. In the spike it took at most 0.07 µs on the M2.

Published bits are packed 64 to a word. Each cache line has one writer, and each thread also publishes the last step in
which anything changed, so that a quiet thread costs its readers one load. A counter for each thread says how far it is.
Waiting threads spin, because waking a sleeping thread takes longer than a whole step.

### When to use threads

- One thread is the default. `--threads N` allows up to `N`. Regressions often run many simulations at once, and there
  threads make each one slower.
- Jacquard uses fewer than `N` when a step is too short. The first rule is about 1 µs of work for each thread, which fits
  the three designs in the table. It has to be measured again once X and timing exist.
- It never uses more threads than there are performance cores. Six threads on the M2 were slower than four on every
  design.
- If threads turn out slower than one thread was, the run goes back to one and says so in the log.

### Dividing a running design

A run starts on one thread, because the counts come from the run itself. The design is divided at the point where busy
chunks are merged today, so the code is generated again only once. Between two steps, Jacquard:

1. divides the design and compiles one model for each thread
2. copies the value of every flop and RAM output, and the contents of every RAM, to the model that owns it, and the values
   to each model that reads them
3. wakes everything, so that the next step computes the rest. Merging chunks already relies on this.

The spike divided designs only before the first step, so this move hasn't been tried. It's the first thing to build.

### What the caller sees

- **The same results for any number of threads.** That covers outputs, X, reports and their order.
- **`sim`** runs many steps without returning to the calling thread. Each model writes its outputs to a buffer of its own,
  and the caller joins them. It then handles `$display`, assertions and `$finish` in step order. The threads may have
  run past a `$finish`, and those steps are thrown away.
- **`cosim`** needs every edge's outputs before it can set the next inputs. The thread that runs the peripheral models
  therefore takes part in both waits. This isn't measured, and may leave little gain. `sim` comes first.

### Rules for X and timing

These apply from the start, while there's still one thread:

- **Find X-capable logic on the whole design,** before dividing it. A part can't tell whether a flop that it only reads can
  be X.
- **Keep a value and its X bit together.** Both are published in the same step, and a change of either wakes the logic
  that reads them. X-free flops publish only a value.
- **Check setup and hold where a flop commits,** in the model that owns it. The arrival times and the lists of failing
  flops are computed once for the whole design, and only read during the run.
- **Record a violation with its step and flop.** Each model keeps its own list. The caller sorts them by step, then flop,
  before it applies the report's size limit. Otherwise the limit would keep different entries on each run.
- **Run the value check from the owner's state.** It reads the flops behind the failing path before and after the edge.
  The model holds them all, because it evaluates that logic.

**Note, 2027-01-01:** the caller checks setup and hold for all flops, not their owners. The check also needs the enables of the flops behind a path, and
the ticks of divided clocks, which the owner may not hold. So that work doesn't speed up with threads. If it becomes a problem, divide it then.

## Consequences

- Busy designs can beat four-thread Verilator. Quiet ones, such as the C64 at 0.7 µs per edge, are expected to gain
  nothing, and stay on one thread.
- Some logic runs more than once, and the share grows with the number of threads. `sha256` goes from 13% on four threads
  to 32% on eight.
- The slowest thread sets the speed. An even division on average isn't even in each step: with activity counted, Rocket's
  threads still waited for about half of the time.
- A thread that loses its core stops all the others. With another job on eight cores of an M4 Pro, `fft` on four threads took
  29 µs, no better than on one.
- Dividing takes 0.2 s for `fft` and 2 to 3 s for Rocket on the M2. Like merging, it should wait until the run is long enough
  to repay it.
- Memory grows with the number of threads, because each model has its own state and code.
- Another thing to test: every check of the backend has to run with several threads as well as one.

## Alternatives rejected

- **Verilator's schedule of tasks.** `fft` on four threads needs 77 waits in a step, against two for each thread here. It
  also fixes the schedule for a design in which every task runs on every edge.
- **One thread for each clock domain.** The plan suggested this. `fft` has a single clock, so it couldn't be divided.
- **Share the state and divide only the chunks.** No logic would be copied, but chunks wake later chunks within a step, so
  threads would have to wait for each other in the middle of it.
- **Threads before X and timing.** X changes what is published, and both add work to each step. The point where threads
  start to pay would have to be found again.
- **Use threads by default.** It would surprise anyone who runs several simulations at once.

## Open questions

These don't change the layout, and Phase 5 of the plan answers them:

- how long a step must be for threads to pay with X and timing on
- whether `cosim` gains
- how much Linux and x86 differ, where cores share caches in other ways.
