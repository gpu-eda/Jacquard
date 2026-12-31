# Decision 0039 — Published benchmarks come from a weekly run

**Status:** Accepted

**Relates to:** [Decision 0030](0030-compiled-cpu-backend.md) (compiled CPU backend) and the
[plan](../../plans/weekly-benchmarks.md).

## Context

The speed job runs on each code change, on a hosted Mac. It measures Metal and the arm64 CPU backend, and `main`'s results go to the
[benchmarks page](../../benchmarks.md). Nothing measures the speed of CUDA, HIP or the CPU backend on x86-64. The nearest is a functional test of the MCU
SoC, which leaves one time per GPU in a log.

Adding those machines to the job for each change would hold up pull requests. The CUDA and AMD runners share one host and take turns on it. Hosted
machines are also noisy: one build's runs vary by up to 60% on GitHub's Macs.

## Decision

**The published figures come from a weekly run of `main` on every architecture. The job on each change only looks for slowdowns.**

- **Machines.** Every figure names its machine. The AMD one is "integrated RDNA2", because it says nothing about a discrete card.
- **Correctness first.** A time is published only if the outputs match the expected ones. The AMD runner sometimes loses writes
  ([#287](https://github.com/gpu-eda/Jacquard/issues/287)), so a mismatch there gets one retry, then the entry reads "no valid result".
- **Size.** GPU comparisons use designs of about 100,000 gates or more. Below that, launches and synchronization dominate. Smaller designs can be
  shown, labelled as small.
- **Busy designs only.** An idle design mostly measures how well a backend skips work, so idle Rocket is dropped.
- **Slowdowns** open one issue per architecture, which lists the designs that got slower. They don't block anything, but they don't fade away either:
  - The issue records each design's speed before its slowdown, and later runs are compared with that, not with the week before.
  - Its priority follows the design that has been slow the longest, and goes up each week: `priority:low`, `priority:medium`, then `priority:high`.
  - A design leaves the list when its speed is back, or when a maintainer says that the slowdown is expected and why. The new speed is then the one to
    compare with. The issue closes when the list is empty.

## Consequences

- A published figure can be a week old.
- Accepting a slowdown is a deliberate act, with a reason on record.
- The weekly run holds the CUDA and AMD host for an estimated 15 to 20 minutes, in two parts, so that pull requests can run between them.
- Verilator doesn't run on that host, since CPU load is linked to the lost writes. Its x86-64 figures come from a different machine from the GPU ones.

## Options considered

- **Every architecture on each change.** Finds a slowdown sooner, but the GPU host is already the queue that pull requests wait in.
- **Measure by hand.** That's how the older figures were made. They go out of date, and nobody can tell from which build they came.
