# Spike — GPU against Verilator, by design size and by copies per dispatch

**Status:** Executed 2026-12-28 on an Apple M4 Pro (10 performance cores, 20 GPU cores,
macOS 27.3).
**Answer:** on the M4 Pro, 8-thread Verilator beat Jacquard's GPU time on every netlist
tried, up to NVDLA's 669k gates. Running many copies of the C64 in one dispatch doesn't
close the gap: 128 copies on the GPU match about one Verilator thread.

Verilator was given the same gate-level netlists as Jacquard. It checks neither timing nor
X-propagation, and Jacquard ran with both off.

## Questions

1. The [GEM paper](https://d1qx31qr3h6wln.cloudfront.net/publications/GEM.pdf) reports an
   average of 5.98× over 8-thread Verilator, yet Verilator beats Jacquard on the C64. Is
   design size the reason?
2. Can the GPU earn its place on a small design by simulating many copies per dispatch?

## Design size

NVDLA and Rocket come from `benchmarks/dataset`. Gate counts are the paper's. An evaluation
is one clock edge.

| Design | Gates | Jacquard, GPU time | Verilator, 1 thread | Verilator, 8 threads |
|---|---|---|---|---|
| Rocket (`median`) | 347k | 33.5 µs | 36.8–37.7 µs | 6.9–7.1 µs |
| NVDLA (`pdp_16x6x16`) | 669k | 36.8 µs | 66.5–75.4 µs | 13.7–13.9 µs |

Jacquard's figure is the median of 10,000 evaluations from one run, with 64 blocks. NVDLA
maps to 47 partitions and Rocket to 32, in one major stage each. Verilator's is the range of
three or more runs.

**Skipping idle edges wouldn't change the order.** Verilator's figures average cheap falling
edges with costly rising ones, and `jacquard sim` evaluates both in full. If Jacquard skipped
every falling edge at no cost, a full clock cycle would take 33.5 µs on Rocket and 36.8 µs on
NVDLA. Verilator on 8 threads takes about 14 and 27 µs.

**The paper's CPU baseline was much slower.** These are its Table II speeds as time per
clock cycle, next to this spike's:

| | Paper | M4 Pro |
|---|---|---|
| NVDLA `pdp`, GPU | 15.3 µs (A100) | 36.8 µs per evaluation |
| NVDLA `pdp`, Verilator, 1 thread | 643 µs | 133–151 µs |
| Rocket, GPU | 19.1 µs (A100) | 33.5 µs per evaluation |
| Rocket, Verilator, 1 thread | 209–221 µs | 74–75 µs |
| Rocket, Verilator, 8 threads | 105–133 µs | 14 µs |

The paper used a Xeon Gold 6136. Going from 1 to 8 threads gained it about 2× on Rocket, and
gains 5.3× here. Three things make this a loose comparison. The paper doesn't say whether
Verilator ran RTL or gates, its NVDLA runs used Verilator 3.912, and `median` isn't one of its
Rocket tests.

Size does matter: GPU time rises only 10% from Rocket to NVDLA, while Verilator's roughly
doubles. A larger design could still favour the GPU. Gemmini has 1.8M gates and wasn't run.

`jacquard sim` on Metal also waits for the GPU after every dispatch. Its wall time was
138–146 µs per evaluation, about four times the GPU time. Cosim batches 1,024 edges and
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
- **Jacquard.** Rocket's 236 output bits go through the same sequence of values as the
  recording over 10,000 edges. NVDLA's output wasn't checked, because its first 10,000 edges
  are idle.
- **Workload.** Verilator's time per edge on NVDLA is the same in the idle and busy
  stretches, to within 2%.
- **Copies.** With the same stimulus, eight copies ended with identical state, SRAM and
  memory contents, from READY and from a cold boot. Scrambling one copy's state changed that
  copy and no other.

## To reproduce

The harness is in `size-crossover/`. The changes to Jacquard are on the local branch
`spike/size-crossover` (not pushed): `JACQUARD_COPIES`, `JACQUARD_COPIES_SWEEP` and GPU
timing in `jacquard sim`.

```sh
cd docs/architecture/decisions/spikes/size-crossover
python3 prep_aigpdk.py <repo>/benchmarks/dataset/nvdlaAIG.gv <dir>   # <dir> must exist
bash build.sh <dir> 8                                               # needs about 6 GB
INPUTS_FIRST=1 <dir>/obj_8/sim <nvdla vcd> TOP dla_core_clk,dla_csb_clk 99999 8 check
# Rocket: no INPUTS_FIRST, scope TOP.TestDriver.testHarness.chiptop0,
# clocks clock_uncore,serial_tl_0_clock_in,jtag_TCK, 40000 timestamps
```
