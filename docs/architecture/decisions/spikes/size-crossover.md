# Spike — GPU against Verilator, by design size and by copies per dispatch

**Status:** Executed 2026-12-28 on an Apple M4 Pro (10 performance cores, 20 GPU cores,
macOS 27.3).
**Answer:** on the M4 Pro, 8-thread Verilator beats Jacquard's GPU time by 2.4× on Rocket
(347k gates) and 1.3× on NVDLA (669k gates). GPU time barely grows with size, so the GPU
probably wins somewhat above NVDLA's size. For small designs, running many copies in one
dispatch doesn't close the gap: 128 copies of the C64 on the GPU match about one Verilator
thread.

Verilator was given the same gate-level netlists as Jacquard. It checks neither timing nor
X-propagation. Jacquard ran with both switched off, but its kernel does most of that work
regardless, so the cost of that is measured separately.

## Questions

1. The [GEM paper](https://d1qx31qr3h6wln.cloudfront.net/publications/GEM.pdf) reports an
   average of 5.98× over 8-thread Verilator, yet Verilator beats Jacquard on the C64. Is
   design size the reason?
2. Can the GPU earn its place on a small design by simulating many copies per dispatch?

## Design size

NVDLA and Rocket come from `benchmarks/dataset`. Gate counts are the paper's. All times are µs
per clock cycle. `jacquard sim` evaluates these designs once per cycle, on the rising edge.
Verilator evaluates both edges, and its figures cover both.

| Design | Gates | Jacquard, GPU time | without timing and X work | Verilator, 1 thread | Verilator, 8 threads |
|---|---|---|---|---|---|
| Rocket (`median`) | 347k | 33.1–33.5 | 23.3 | 74–75 | 14 |
| NVDLA (`pdp_16x6x16`) | 669k | 36.6–36.8 | 33.0 | 133–151 | 27–28 |

Jacquard's figures are medians over runs of 10,000 cycles or more, with 64 blocks. NVDLA maps
to 47 partitions and Rocket to 32, in one major stage each. Verilator's are the range of three
or more runs.

**Timing and X work.** The kernel tracks arrivals and writes the X arrays even when both are
off. The "without" column removes that work, which makes the kernel closest to GEM's original. It
saves 30% on Rocket and 10% on NVDLA. The kernels were rotated cycle by cycle in one run, and
Rocket's output was identical to the unmodified kernel's.

**Where the GPU would win.** From Rocket to NVDLA, GPU time rises about 10% and 8-thread
Verilator's doubles. Extending both lines puts the crossover near 1M gates (*estimate* from two
designs). Gemmini has 1.8M gates and wasn't run.

**The paper's CPU baseline was much slower.** These are its Table II speeds as time per
clock cycle, next to this spike's:

| | Paper | M4 Pro |
|---|---|---|
| NVDLA `pdp`, GPU | 15.3 µs (A100) | 36.6 µs, or 33.0 without timing and X work |
| NVDLA `pdp`, Verilator, 1 thread | 643 µs | 133–151 µs |
| Rocket, GPU | 19.1 µs (A100) | 33.1 µs, or 23.3 without timing and X work |
| Rocket, Verilator, 1 thread | 209–221 µs | 74–75 µs |
| Rocket, Verilator, 8 threads | 105–133 µs | 14 µs |

Jacquard's boomerang core is GEM's. It adds the Metal port, timing and X-propagation. Without
the timing and X work, the M4 Pro is 1.2× slower than the paper's A100 on Rocket and 2.2×
slower on NVDLA. This spike can't say how much of that is the port and how much the hardware.
Running the CUDA backend on an NVIDIA GPU would.

The paper used a Xeon Gold 6136. Going from 1 to 8 threads gained it about 2× on Rocket, and
gains 5.3× here. Three things make this a loose comparison. The paper doesn't say whether
Verilator ran RTL or gates, its NVDLA runs used Verilator 3.912, and `median` isn't one of its
Rocket tests.

`jacquard sim` on Metal also waits for the GPU after every dispatch. Its wall time was
135–146 µs per cycle, about four times the GPU time. Cosim batches 1,024 edges and
doesn't have this cost.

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
  Rocket matches after the first clock, over 19,109 edges. NVDLA matches over all 21,247
  except `w_wlast` before the first write, where it carries no meaning.
- **Jacquard.** Every output bit goes through the same sequence of values as the recording:
  236 bits over Rocket's first 10,000 cycles, and 202 over the whole NVDLA run. The NVDLA
  check was on a run that rotated the three kernels.
- **Workload.** Verilator's time per cycle on NVDLA is the same in the idle and busy
  stretches, to within 2%.
- **Copies.** With the same stimulus, eight copies ended with identical state, SRAM and
  memory contents, from READY and from a cold boot. Scrambling one copy's state changed that
  copy and no other.

## To reproduce

The harness is in `size-crossover/`. The changes to Jacquard are on the local branch
`spike/size-crossover` (not pushed): `JACQUARD_COPIES`, `JACQUARD_COPIES_SWEEP`, and GPU
timing and `JQ_METALLIBS` in `jacquard sim`. The kernels without timing and X work come from
`scripts/spike_kernel_variants.py` on the local branch `spike/kernel-variants`. The harness
prints time per evaluation, and two evaluations make a cycle.

```sh
cd docs/architecture/decisions/spikes/size-crossover
python3 prep_aigpdk.py <repo>/benchmarks/dataset/nvdlaAIG.gv <dir>   # <dir> must exist
bash build.sh <dir> 8                                               # needs about 6 GB
INPUTS_FIRST=1 <dir>/obj_8/sim <nvdla vcd> TOP dla_core_clk,dla_csb_clk 99999 8 check
python3 cmp_vcd.py <jacquard output vcd> <nvdla vcd> TOP           # checks Jacquard
# Rocket: no INPUTS_FIRST, scope TOP.TestDriver.testHarness.chiptop0,
# clocks clock_uncore,serial_tl_0_clock_in,jtag_TCK, 40000 timestamps
```
