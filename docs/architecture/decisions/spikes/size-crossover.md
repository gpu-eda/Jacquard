# Spike — GPU against Verilator, by design size and by copies per dispatch

**Status:** Executed 2026-12-28 on an Apple M4 Pro (10 performance cores, 20 GPU cores,
macOS 27.3) and an NVIDIA RTX 5060 Ti (CUDA 12.8).
**Answer:** on the M4 Pro, 8-thread Verilator beats Jacquard's GPU time on every design tried,
from 347k gates to 1.8M. The gap is 2.4× on Rocket, 1.3× on NVDLA and 2.4× on Gemmini, so
larger designs don't rescue the GPU. Running many copies of a small design doesn't either: 128
copies of the C64 on the GPU match about one Verilator thread.

Two causes stand out. Jacquard's kernel does timing and X work even when both are off, which
costs about 40% against GEM's original kernel on Rocket and NVDLA. On Gemmini the script
outgrows the GPU's caches, and memory bandwidth sets the speed. [Kernel cost](kernel-cost.md)
confirms both.

Except where noted, Verilator was given the same gate-level netlists as Jacquard. It checks neither timing nor
X-propagation, and Jacquard ran with both switched off.

## Questions

1. The [GEM paper](https://d1qx31qr3h6wln.cloudfront.net/publications/GEM.pdf) reports an
   average of 5.98× over 8-thread Verilator, yet Verilator beats Jacquard on the C64. Is
   design size the reason?
2. Can the GPU earn its place on a small design by simulating many copies per dispatch?

## Design size

The designs come from `benchmarks/dataset`. Gate counts are the paper's. All times are µs per
clock cycle. `jacquard sim` evaluates these designs once per cycle, on the rising edge.
Verilator evaluates both edges, and its figures cover both.

| | Rocket (`median`) | NVDLA (`pdp_16x6x16`) | Gemmini (`tiled_matmul_ws_perf`) |
|---|---|---|---|
| Gates | 347k | 669k | 1.83M |
| **M4 Pro** | | | |
| Jacquard, GPU time | 33.1 | 36.6 | 190 |
| the same, without timing and X work | 23.3 | 33.0 | 177 |
| Verilator, 1 thread | 74–75 | 133–151 | 707–712 |
| Verilator, 8 threads | 14 | 27–28 | 76–80 |
| **RTX 5060 Ti** | | | |
| Jacquard | 16.7 | 16.8 | 88.6 |
| GEM's original kernel | 11.6 | 11.9 | 89.4 |

GPU figures are medians over 10,000 cycles or more on the M4 Pro, and three launches of at
least 10,000 cycles on the 5060 Ti, which agreed within 0.1 µs. Verilator's are the range of
three or more runs. Block counts were 64 for Rocket and NVDLA. Gemmini used 144 on the M4 Pro
and 72 on the 5060 Ti, which refused 144.

**Timing and X work.** Jacquard's boomerang core is GEM's, plus the Metal port, timing and
X-propagation. The kernel tracks arrivals and writes the X arrays even when both are off. On the
5060 Ti, GEM's original CUDA kernel from commit `46f97235` ran the same scripts and gave
identical state on every word of every cycle. Jacquard's kernel took 44% longer on Rocket, 42%
on NVDLA and no longer on Gemmini. On the M4 Pro, removing the same work saved 30%, 10% and 7%.

**Memory bandwidth.** Every cycle streams the script from memory. Dividing its size by the
vendor's peak bandwidth gives a floor for a GPU that caches none of it:

| | Script | Floor, M4 Pro (273 GB/s) | Floor, 5060 Ti (448 GB/s) |
|---|---|---|---|
| Rocket | 7.4–7.7 MB | 28 µs | 17 µs |
| NVDLA | 10.4–10.7 MB | 38 µs | 24 µs |
| Gemmini | 37.9–39.5 MB | 145 µs | 85 µs |

Gemmini runs within 6% of the floor on the 5060 Ti with either kernel, and within 31% on the
M4 Pro. Rocket and NVDLA beat it, so part of their scripts must come from cache. [Kernel
cost](kernel-cost.md) tests this directly: reading Gemmini's script takes 95% of its time on both
GPUs.

**Against the paper.** Its Table II speeds as time per clock cycle:

| | Rocket | NVDLA `pdp` | Gemmini `ws` |
|---|---|---|---|
| GEM, A100 | 19.1 | 15.3 | 39.1 |
| Verilator, 1 thread | 209–221 | 643 | 394–407 |
| Verilator, 8 threads | 105–133 | not run | 95–104 |

The paper's Verilator was 7–9× slower than the M4 Pro's on Rocket with 8 threads, and that
accounts for most of the difference on that design. GEM's original kernel on the 5060 Ti beats
the paper's A100 on Rocket and NVDLA. On Gemmini the A100 is 2.3× faster, and it has about 3.5
times the memory bandwidth.

The comparison is loose. The paper used a Xeon Gold 6136, and Verilator 3.912 for NVDLA.
`median` isn't one of its Rocket tests. Its Verilator almost certainly ran the RTL:
the paper calls its benchmarks RTL and says NVDLA only simulates correctly with Verilator 3.912.
Verilator above ran gates, which is slower.

**NVDLA's RTL.** The same recorded inputs, replayed into NVIDIA's `nv_small` RTL. Every recorded
output sample matched in every 5.054 build:

| µs per clock cycle, 1 thread unless stated | M4 Pro | Ryzen 5 7600 |
|---|---|---|
| Verilator 5.054, gates | 133–151 | not run |
| Verilator 5.054, RTL | 27–28 | 36–37 |
| Verilator 5.054, RTL, 8 threads | 21 | not run |
| Verilator 5.054, RTL, C++ built without optimisation | 137–140 | 362–365 |
| Verilator 3.912, RTL, NVIDIA's testbench, optimised | not run | 182 |
| Verilator 3.912, RTL, NVIDIA's testbench as shipped | not run | 207 |

- **The paper's 643 µs is plausible.** It ran Verilator 3.912 on a Xeon Gold 6136. The
  same version takes 182–207 µs on a much newer desktop CPU. That leaves a factor of about 3 for
  the older Xeon and an unknown setup.
- **Most of the gap to today is the Verilator version.** On one CPU, 5.054 is five times faster
  than 3.912. The paper used 3.912 because later versions didn't simulate NVDLA correctly. Here
  5.054 did, with `--no-timing` and inputs applied before the clock edge.
- **One thread on the RTL beats Jacquard's GPU time on the M4 Pro**, 27–28 µs against 36.6.

If the Xeon gained as much from 5.054, the paper's 42× on this test would be about 7–8×
(*estimate*). Its Rocket and Gemmini runs used Verilator 5.028, so none of this explains Rocket.

`jacquard sim` on Metal also waits for the GPU after every dispatch. That added 100–130 µs of
wall time per cycle on all three designs. Cosim batches 1,024 edges and doesn't have this cost.

## Copies per dispatch

One dispatch simulates N copies of the C64, each with its own state, SRAM and memory
models. The C64 ran from its READY checkpoint, with idle edges skipped as usual. GPU time,
median of nine 1,024-edge batches per row:

| Copies | µs per edge | µs per edge per copy |
|---|---|---|
| 1 | 23.95 | 23.95 |
| 2 | 24.50 | 12.25 |
| 4 | 27.59 | 6.90 |
| 8 | 43.12 | 5.39 |
| 16 | 60.32 | 3.77 |
| 32 | 95.54 | 2.99 |
| 64 | 157.00 | 2.45 |
| 128 | 280.91 | 2.20 |

Four copies cost 15% more than one. Past 64, each added copy costs about 1.9 µs per edge,
so more copies won't go far below that.

Ten single-thread Verilator processes ran the C64 netlist at once, at 2.53–2.55 µs per edge
each. That is 0.25 µs per edge per copy, about 9× better than the GPU at 128 copies.

## Checks

- **Verilator models.** Outputs were compared with those recorded in the benchmark stimulus.
  Rocket matches after the first clock. NVDLA matches except `w_wlast` before the first write,
  where it carries no meaning. Gemmini, checked over 10,000 cycles, matches from edge 2,395 on.
  Before that, the serial output and some AXI write fields differ during start-up.
- **Jacquard.** Every output bit goes through the same sequence of values as the recording, on
  both GPUs: 236 bits for Rocket and 237 for Gemmini over 10,000 cycles, and 202 for the whole
  NVDLA run. The M4 Pro's NVDLA and Gemmini checks were on runs that rotated the three kernels.
- **Workload.** Verilator's time per cycle on NVDLA is the same in the idle and busy
  stretches, to within 2%.
- **Copies.** With the same stimulus, eight copies ended with identical state, SRAM and
  memory contents, from READY and from a cold boot. Scrambling one copy's state changed that
  copy and no other.

## To reproduce

The harness is in `size-crossover/`. The changes to Jacquard are on the local branch
`spike/size-crossover` (not pushed): `JACQUARD_COPIES`, `JACQUARD_COPIES_SWEEP`, and GPU
timing, `JQ_METALLIBS` and `JQ_TIME_KERNELS` in `jacquard sim`. The kernels without timing and X work come from
`scripts/spike_kernel_variants.py` on the local branch `spike/kernel-variants`. The harness
prints time per evaluation, and two evaluations make a cycle.

```sh
cd docs/architecture/decisions/spikes/size-crossover
python3 prep_aigpdk.py <repo>/benchmarks/dataset/nvdlaAIG.gv <dir>   # <dir> must exist
bash build.sh <dir> 8                                               # Gemmini needs about 9 GB
INPUTS_FIRST=1 <dir>/obj_8/sim <nvdla vcd> TOP dla_core_clk,dla_csb_clk 99999 8 check
python3 cmp_vcd.py <jacquard output vcd> <nvdla vcd> TOP           # checks Jacquard
# Rocket: no INPUTS_FIRST, scope TOP.TestDriver.testHarness.chiptop0,
# clocks clock_uncore,serial_tl_0_clock_in,jtag_TCK, 40000 timestamps
# Gemmini: scope tbench_ChipTop.chiptop, clocks clock_clock,jtag_TCK, 20000 timestamps
```
