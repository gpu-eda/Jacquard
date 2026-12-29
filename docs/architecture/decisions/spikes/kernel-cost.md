# Spike: where the simulation kernel's time goes

**Status:** Executed 2026-12-28 on an Apple M4 Pro (20 GPU cores, macOS 27.3) and an NVIDIA
RTX 5060 Ti (CUDA 12.8).
**Answer:** three things cost time, and which one matters depends on the design.

- **Timing and X work that is switched off.** Compiling it out saves 12–36% on the M4 Pro and
  up to 30% on the 5060 Ti. The result matches GEM's original kernel in speed and output.
- **Reading the script.** Each boomerang stage reads 20 KB, however little logic it holds.
  Without those reads the M4 Pro's time halves on Rocket and NVDLA, and falls by three
  quarters on Gemmini. For Gemmini the limit is memory bandwidth.
- **Fixed work per partition**, which is most of what remains on the C64.

The Metal port is not a cause. The M4 Pro is slower than the 5060 Ti by less than its
arithmetic is.

## Questions

[Size crossover](size-crossover.md) found Jacquard's kernel slower than GEM's with timing and X
off, and Gemmini apparently limited by memory bandwidth. This spike asks:

1. Which part of the timing and X work costs time, and does compiling it out recover all of it?
2. Is Gemmini limited by bandwidth?
3. Is the M4 Pro slower because of the Metal port or because of the chip?
4. What limits the designs that bandwidth doesn't?

## Method

Each design was mapped once, and the script and 2,000 cycles of input states were saved to a
file. A small harness on each GPU runs that file, so both do identical work. Timings are GPU
time in µs per evaluation of the whole design, with 500 per command buffer on Metal and one
launch on CUDA. They are medians of five to seven runs, or two for Gemmini on the M4 Pro. The
kernels took turns, and the spread was mostly under 5%.

`make_variants.py` edits the two kernels so that timing and X are compile-time switches: template
parameters for CUDA, function constants for Metal. It also adds probes that leave work out.
Every variant without a probe produced the same states as today's kernel. All runs had timing
and X off, so the variants' output with them on is untested.

| | C64 | Rocket | NVDLA | Gemmini |
|---|---|---|---|---|
| Script | 1.7 MB | 7.7 MB | 10.4 MB | 39.4 MB |
| Partitions | 13 | 32 | 47 | 114 |
| Boomerang stages | 51 | 306 | 405 | 1,675 |

The C64 figures cover its two major stages and none of cosim's small kernels, so they don't
compare with cosim's µs per edge.

## Timing and X work

| | C64 | Rocket | NVDLA | Gemmini |
|---|---|---|---|---|
| **M4 Pro** | | | | |
| Today | 26.2 | 31.0 | 35.3 | 198 |
| Without X | 18.7 | 24.3 | 32.5 | 177 |
| Without timing | 23.5 | 26.0 | 32.3 | 187 |
| Without either | 16.8 | 21.5 | 30.5 | 173 |
| Saved | 36% | 31% | 14% | 12% |
| **RTX 5060 Ti** | | | | |
| Today | 14.0 | 16.7 | 17.3 | 95.2 |
| Without X | 10.6 | 12.0 | 13.5 | 94.3 |
| Without timing | 13.4 | 15.6 | 16.5 | 94.8 |
| Without either | 10.4 | 11.7 | 12.1 | 94.7 |
| GEM's original kernel | 10.4 | 11.7 | 12.1 | 94.7 |

X costs more than timing on every design but NVDLA on the M4 Pro, where they are equal. With X
off, the kernel still tests a flag at each step and writes the X arrays.

On Metal, function constants did as well as deleting the code by hand.
[Size crossover](size-crossover.md) shows smaller savings on NVDLA and Gemmini, because it timed
one dispatch per command buffer.

## What the rest is spent on

Each row leaves out one more thing. The last is an empty kernel.

| | C64 | Rocket | NVDLA | Gemmini |
|---|---|---|---|---|
| **M4 Pro** | | | | |
| Without timing and X | 16.8 | 21.5 | 30.5 | 168 |
| and no bit shuffle or gates | 11.2 | 20.0 | 26.7 | 166 |
| and no per-stage script reads | 11.5 | 10.1 | 12.8 | 39.9 |
| and no global reads | 9.5 | 8.5 | 10.1 | 35.2 |
| Empty kernel | 2.2 | 1.1 | 1.1 | 1.1 |
| **RTX 5060 Ti** | | | | |
| Without timing and X | 10.4 | 11.7 | 12.1 | 94.7 |
| and no bit shuffle or gates | 8.5 | 8.9 | 10.9 | 93.3 |
| and no per-stage script reads | 7.1 | 5.6 | 6.9 | 13.1 |
| and no global reads | 5.9 | 4.6 | 5.4 | 10.3 |
| Empty kernel | 1.1 | 0.6 | 0.6 | 0.6 |

These steps overlap in time, so leaving one out can hide its cost behind another. The Gemmini
column for the M4 Pro is from a separate run.

### Gemmini: bandwidth

| | M4 Pro | RTX 5060 Ti |
|---|---|---|
| Without timing and X | 173 | 94.7 |
| Only reading the script | 164 | 89.9 |
| Same work, stages reread a small part of the script | 89.6 | 30.0 |

Reading the script takes 95% of the time on both GPUs, at 240 and 438 GB/s. The vendors' peaks
are 273 and 448. When the script fits in cache, the same work takes half the time or less.

### Smaller designs: latency

| Identical blocks of Rocket's largest | 1 | 9–10 | 18–20 | 36–40 | 72–80 |
|---|---|---|---|---|---|
| M4 Pro | 19.5 | 19.4 | 23.9 | 31.3 | 44.6 |
| RTX 5060 Ti | 11.3 | 11.4 | 11.5 | 12.1 | 13.7 |

One block alone takes almost as long as the design does. Time is set by the longest chain of
dependent steps in one block, and most of the GPU waits. On Rocket a cached script saves 6% on
the M4 Pro and nothing on the 5060 Ti, though leaving the reads out saves a lot. That
suggests Rocket waits for each read to return and isn't short of bandwidth.

## The Metal port

| | M4 Pro | RTX 5060 Ti | Ratio |
|---|---|---|---|
| Logic operations only | 32.0 | 9.7 | 3.3× |
| Scattered shared-memory reads only | 135 | 31.0 | 4.4× |
| C64, without timing and X | 16.8 | 10.4 | 1.6× |
| Rocket | 21.5 | 11.7 | 1.8× |
| NVDLA | 30.5 | 12.1 | 2.5× |
| Gemmini | 173 | 94.7 | 1.8× |

The kernel's gap is smaller than the chips' gap on every design. `jacquard sim` on Metal adds a
cost of its own: it waits for the GPU after each dispatch.

## How full the script is

| | C64 | Rocket | NVDLA | Gemmini |
|---|---|---|---|---|
| Share of the script in boomerang stages | 60% | 81% | 80% | 87% |
| Shuffle entries that aren't zero | 41% | 60% | 65% | 59% |
| Shuffles after zlib, first 4 MB | 27% | 46% | 46% | 45% |

There is room for a smaller format. zlib shows the redundancy but isn't something a kernel could
decode at speed.

## What it suggests

1. **Compile timing and X out when they're off.** It's measured, keeps both features and helps
   on both GPUs. [Decision 0029](../0029-specialised-kernels-for-timing-and-x.md) proposes it.
2. **Shrink the script.** It should help Gemmini roughly in proportion. How much Rocket and
   NVDLA gain is unknown, because they wait on latency.
3. **Read the script further ahead.** The kernel fetches one stage ahead. Two might hide more
   of the latency. Untested.

None of these closes the gap to Verilator on the M4 Pro alone. Without timing and X work,
Rocket is at 21.5 µs against 14 for 8 threads. NVDLA is at 30.5 against 27–28, and Gemmini at
173 against 76–80.

HIP wasn't measured.

## Reproducing

Use commit `1860898d` or an earlier one as the repo. Later kernels have the switches built in, so
these scripts no longer apply to them.

The harness is in `kernel-cost/`. The script dump (`JQ_DUMP=<file>`) and GEM's original kernel
(`csrc/gem_original.cuh`, from commit `46f97235`) are on the local branch `spike/size-crossover`
(not pushed).

```sh
cd docs/architecture/decisions/spikes/kernel-cost
python3 make_variants.py <repo> <out>          # var.cuh and var.metal
xcrun metal -c -std=metal3.0 -I <repo>/csrc -o var.air <out>/var.metal
xcrun metallib var.air -o <lib dir>/var.metallib   # base.metallib: today's kernel, same way
clang++ -std=c++17 -O2 -fobjc-arc -framework Metal -framework Foundation bench.mm -o bench
./bench <lib dir> design.map 5                 # add "identical" for the block sweep

nvcc -O3 -std=c++17 -arch=native -maxrregcount=128 -I <ulib includes> -I <repo>/csrc -I <out> bench.cu -o bench
./bench design.map 5                           # the block sweep needs a build with -DNDEBUG
uv run --script script_stats.py design.map
```

`bench.mm` also expects `noarrx.metallib`, the kernel with the timing and X code deleted by hand.
`scripts/spike_kernel_variants.py` on the local branch `spike/kernel-variants` makes it.
