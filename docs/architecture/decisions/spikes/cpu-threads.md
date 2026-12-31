# Spike: can one design run on several CPU threads?

**Status:** Executed 2026-12-31 with the CPU backend, after it learned to merge busy chunks.
**Answer:** yes, for busy designs. On an idle M2 with four performance cores:

| µs per step | 1 thread | 2 | 3 | 4 | 6 | Verilator, 1 and 4 threads |
|---|---|---|---|---|---|---|
| `fft`, 55,000 gates | 32.4 | 17.5 | 9.2 | **5.5** | 9.1 | 33.6 and 14.3 |
| `sha256`, 19,000 gates | 4.9 | 3.0 | 2.6 | **2.3** | 4.3 | not run |
| Rocket, 345,000 gates, mostly idle | 1.7 | 1.6 | 1.4 | 1.5 | 1.6 | not run |

- **Little logic has to be copied:** none for `fft` on four threads, 13% for `sha256` and 1% for Rocket.
- **Below about 2 µs per step, threads gain little.** The threads still meet once per step, and the busiest one
  decides how long the step takes.
- **X and timing fit this layout,** if they follow the rules [below](#what-x-and-timing-need).

These are averages over the second half of each run, after the chunks merge, and the median of three runs. Every output
matched the one-thread backend's, on every design and number of threads.

## How others do it

**Verilator 5.054** cuts the gates into tasks and fixes each one's thread and order when it builds the model. For `fft` on
four threads it made 70 tasks and 77 places where a thread waits for another during a step. Every task runs on every
clock edge.

**[RepCut](https://scottbeamer.net/pubs/wang-asplos23.pdf)** gives each thread some of the registers and outputs, with a
copy of all the logic they need. Threads never wait in the middle of a step. They compute, meet, publish the new state and
meet again. It scales up to 6.3 times better than Verilator on large multicore chips. On one Rocket core the two scale
about the same.

**[P²SIM](https://yibolin.com/publications/papers/SIM_DAC2026_Zhou.pdf)** adds skipping idle logic, as our backend does. It
profiles 2% of the run, then divides the design again by measured activity. Without that, over half of its 12 threads sat
idle for more than 45% of the time. On one Rocket core its best result is 1.7 times that of the single-threaded simulator
it is built on.

The M4 Pro gave the same picture in a quiet spell: `fft` went from 25.1 to 4.7 µs on four threads, and `sha256` from 4.1
to 2.0.

## Method

`threads.rs` gives each thread its own `Model`, built from a cut-down AIG that holds its flops, RAMs and outputs and the
logic behind them. The GPU path's RepCut partitioner, in `src/repcut.rs`, divides them. The changes to other files
are in `hooks.patch`, which applies to the commit that added `src/compiled/merge.rs`.

In each step a thread:

1. waits until every other thread has published the last step
2. reads the published flops and RAM outputs that it needs, and wakes the logic they changed
3. evaluates its part, and updates its own state
4. waits until every other thread has done its reading, which is nearly always the case by then
5. publishes which of its bits changed.

So a thread normally blocks once per step. Published bits are packed 64 to a word, and each cache line has one writer.
Outputs go to a buffer for each thread, joined after the run.

`barrier.rs` measures only the meeting. On the M4 Pro it takes about 40 ns for two threads, 90 to 170 for three or four, and
350 for eight, on a machine that was in use.

## Findings

**`fft` is close to the best case.** Its four parts share no gates, and exchange 156 bits. It gains more than four
times from four threads. The likely reason, not checked with counters, is that a quarter of the code fits in a core's
instruction cache. RepCut reports the same effect.

**Balance decides the gain on quiet designs.** With the parts weighted by their number of gates, one Rocket thread had
nearly all the work and the other waited for 1.3 of 1.7 µs. Weighted by measured activity, the results on the M2 were:

| Rocket, share of the run profiled | 2 threads | 4 threads |
|---|---|---|
| none | 1.59 µs | 1.50 µs |
| 20% | 1.64 µs | 0.97 µs |
| all | 1.54 µs | 1.50 µs |

The work is then even on average, but not in each step, so threads still wait for about half of the time. The 0.97 µs
didn't repeat with a longer profile, so it isn't a gain to count on.

**Slow cores hurt.** Six threads on the M2 use two efficiency cores, and every design got slower than on four.
`fft` took 1.7 times as long and `sha256` 1.8.

**A busy machine removes the gain.** With another job using eight of the M4 Pro's cores, `fft` on four threads took 29 µs
per step, and four-thread Verilator took 25 to 29. A thread that loses its core stops all the others.

**Dividing the design takes time:** 0.2 s for `fft`, 0.5 s for `sha256` and 2 to 3 s for Rocket on the M2.

## What X and timing need

- **X doubles what is exchanged.** Each published bit needs its X bit in the same step, and a change of either wakes the
  logic. Which logic can be X has to be worked out on the whole design, before it is divided.
- **Setup and hold checks stay inside a thread.** A flop is reported when it captures a new value and its path fails. Only
  the thread that owns the flop needs to know. Arrival times are computed once for the whole design.
- **The value check should stay inside a thread too.** It needs the flops behind the reported one before and after the
  edge. The thread has them, because it evaluates that logic. This comes from reading the code, not from a test.
- **Reports need an order.** Threads find violations at the same time, so each must record the step and the flop. Sorting
  by both gives the same report for any number of threads.

So a `Model` must work on part of a design, with no state shared between models. The one we have does. Checks belong
where a flop commits, in the model that owns it.

## Not measured

- **Dividing a design during a run.** The prototype divides it before the first step. To use the activity of the run
  itself, the flops and RAMs have to move to new models between two steps.
- **The C64.** A step takes 0.7 µs, less than half of Rocket's on this M2, so no gain is expected. It runs only in `cosim`,
  which the prototype doesn't cover.
- **`cosim` in general.** The peripheral models read outputs and set inputs on every edge, so all threads must also meet
  the one that runs them.
- **Linux and x86.**
