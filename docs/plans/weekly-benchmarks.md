# Weekly benchmarks on every architecture

**Status:** Approved, with [Decision 0039](../architecture/decisions/0039-published-benchmarks-come-from-a-weekly-run.md).

**Goal:** speeds for every architecture on the [benchmarks page](../benchmarks.md), refreshed weekly from `main`, with larger designs from
[LogikBench](https://github.com/zeroasiccorp/logikbench).

## What's measured today

From the workflows, and `main`'s run [53044018720](https://github.com/gpu-eda/Jacquard/actions/runs/53044018720) of 2026-12-31:

| Benchmark | Metal | CPU, arm64 | CUDA | HIP | CPU, x86-64 |
|---|---|---|---|---|---|
| Rocket idle, µs per cycle | 93.7 | 1.88 | – | – | – |
| Rocket running Dhrystone | 110 | 70.4 | – | – | – |
| FFT | 96.5 | 45.5 | – | – | – |
| MCU SoC in `cosim`, µs per edge, one run in a functional test | 78.0 | – | 28.6 (RTX 5060 Ti) | 139.8 | – |

The idle Rocket run goes away: it mostly measures how well a backend skips work. Only the first three rows are published or checked for slowdowns.

## Phase 1 — the existing designs on every architecture

A weekly workflow on `main`, which can also be started by hand. It builds with the workflow that CI uses, because CI keeps its
own builds for only a day, and runs Rocket running Dhrystone, and FFT.

| Runner | Measures | Time (estimate) |
|---|---|---|
| Blackwell | CUDA | 6–8 min |
| AMD | HIP | 6–10 min |
| `ubuntu-24.04` | x86-64 CPU backend, Verilator with 1 and 4 threads | 15–20 min |
| `macos-runner-1` | Metal, arm64 CPU backend, Verilator with 1 and 4 threads | 20 min |

The estimates take 75 seconds for each GPU run of Rocket, as on the Mac. About 2 seconds of that is simulation.

1. The Blackwell and AMD jobs join the `nvidia1-gpu` group, run at a quiet time, and stop after 15 minutes each.
2. Key the published history by commit and machine. `benchmarks/ci/publish.py` keeps one entry per commit, so a second machine would replace the first.
3. Each result is a JSON file with the commit, date, machine, driver, tool versions, gate count, every run's time, and whether the outputs
   matched. It's uploaded as an artifact, and added to `bench-data/` on `gh-pages`, where the page already reads from, because artifacts expire.
4. Use one Verilator version on every runner.
5. Move the published history from the job on each change to this one, and drop Verilator from that job.
6. Remove idle Rocket from both jobs and from the page. That also takes its GPU runs out of the job on each change, which is near its time limit.

**Built:** `.github/workflows/weekly-benchmarks.yml`, with these differences:

- History is kept by workflow run and runner, not by commit and machine. Phase 2 counts weeks, and `main` may not change in one.
- A backend with wrong outputs, or that fails, gets an entry without a time. Every timed run of Jacquard has its outputs
  checked, and each Verilator model is checked once before it's timed.
- The x86-64 CPU and Verilator runs are on `nvidia1`, in the Blackwell runner's container, and take turns with the GPU jobs. GitHub's Linux machines have a
  different processor from run to run. GitHub still builds the Verilator models, because that keeps every core busy for minutes.
- Verilator comes from Homebrew on both machines, which has no pinned version. The run records the version, and warns if they differ.

Measured in a trial of the workflow, with every output correct:

| Runner | Time | Rocket running Dhrystone, µs per cycle | FFT, µs per cycle |
|---|---:|---:|---:|
| RTX 5060 Ti, CUDA | 2.5 min | 11.7 | 11.2 |
| Ryzen 5 7600's integrated GPU, HIP | 2.5 min | 287 | 73 |
| M2, Metal | 8 min, with the next row | 129 | 42 |
| M2, CPU backend | | 66 | 43 |
| GitHub's x86-64 machine, CPU backend | 22 min | 82 | 75 |

Two trials got different x86-64 processors. Verilator with one thread took 346 µs per cycle for Rocket on a Xeon 6975P-C, and 89 on an EPYC 9V74. The CPU
backend took 103 and 82.

**Exit:** the page shows every architecture for both designs, from one weekly run, and each output matches.

## Phase 2 — an issue for each architecture that slows down

1. Keep one issue per architecture, open while any design is slower there than its reference speed by more than the machine's noise. Measure the noise in the
   first weeks of Phase 1. The issue has the new label `regression`, and is assigned to `robtaylor`, so that GitHub sends a notification when it changes.
2. Its description is a table, rewritten each week: the design, the speed before, the speed now, the change, the weeks it has been slow, and the
   range of commits where it started. Add a comment only when a design joins or leaves the list, or the priority changes.
3. The priority follows the design that has been slow the longest: `priority:low` in the first week, `priority:medium` in the second, then `priority:high`. The
   first two labels are new.
4. A design leaves the list when its speed is back within the noise of the reference. The issue closes when the list is empty.
5. To accept a slowdown, a maintainer comments `expected <design>: <reason>`. The next run takes that design's new speed as the reference. It ignores the
   comment if it has no reason, or if its author can't write to the repository, and says so.
6. A run with no valid result changes nothing.
7. Compare only runs on the same processor. GitHub's x86-64 machines have several, so each needs its own reference speed.

**Built:** `benchmarks/ci/slowdowns.py`, which the weekly workflow runs after publishing. It keeps what it knows in `bench-data/slowdowns.json` on `gh-pages`,
so that losing old results from a history can't hide a slowdown. Its choices:

- An accepted speed is the one that the issue showed when the comment was made, not the next run's. Nobody has seen the next one yet. A comment counts
  once, at the next weekly run, and only from someone who can write to the repository.
- The reference is the slower of two runs in a row, so that a lucky run doesn't set the bar. It never gets slower by itself. A design's first run on a machine
  therefore can't show a slowdown.
- A slowdown leaves the issue if that machine hasn't run the design for eight weeks, because GitHub may not give us that processor again.
- The noise limits are guesses until there are enough runs: 5% for CUDA and HIP, and 10% for the CPU backend and the M2.

**Exit:** tests with made-up histories cover a slowdown that recovers, one that lasts three weeks, one that's accepted while another design stays slow, and a slow
creep over several weeks.

## Phase 3 — larger designs from LogikBench

LogikBench has 250 designs. We already pin it, for the FFT. Most don't suit us as they are:

- **Size.** Of the 212 with published cell counts, 30 have 10,000 cells or more, and 7 have 50,000 or more.
- **Stimulus.** 149 come with a testbench. Those we read are short checks. Rocket, CVA6 and NVDLA have none.
- **Memories.** Some need RAMs from another library, `lambdalib`, which would be a new dependency.
- **Licences.** The collection is MIT, but some designs have their own terms, and two sets have none.

So we add designs one at a time, starting with **`tpu`**, a systolic matrix multiplier. It has one clock and no RAM, comes under MIT, and its size follows a
parameter. That shows how each architecture scales on the same logic:

| `N` | Gates (estimate, scaled from the README's 10 million at 128) |
|---:|---:|
| 16 | 156,000 |
| 32 | 625,000 |
| 64 | 2.5 million |

1. Synthesize it with the pinned Yosys in `benchmarks/ci/prepare.py`, as for the FFT. The built-in synthesis takes one file, and `tpu` has three.
2. Generate the stimulus: load the weights, then stream random rows for 10,000 cycles.
3. Work out the expected products in Python, and check every simulator against them.
4. Start with `N` of 16 and 32. Add 64 if it maps, and if the job stays within its time.
5. Consider `qr` and `bitcoin` next, which also have a size parameter.

**Exit:** the page has a chart of speed against size for each architecture and Verilator, with matching outputs.

## Not included

- **Caching partitions.** It would save most of the GPU jobs' time, and help users too, but it's a feature with its own plan.
- **The hosted T4.** It costs money, and the RTX 5060 Ti covers CUDA.
- **The Criterion job,** which compares nothing. That's [#218](https://github.com/gpu-eda/Jacquard/issues/218).
