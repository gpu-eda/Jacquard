# Compiled code from the AIG, on the CPU

**Date:** 2026-12-28. **Status:** done. It supports
[Decision 0030](../0030-compiled-cpu-backend.md) and the
[compiled CPU backend plan](../../../plans/compiled-cpu-backend.md).

## Questions

1. Can code compiled from Jacquard's own AIG match Verilator on one CPU core, and what do X and
   timing add?
2. Is a GPU better than a CPU at fault simulation, where thousands of nearly identical copies run
   side by side?
3. What do the answers say about the GPU kernel?

## Method

`gen.py` turns a dumped AIG into straight-line C++, cut into chunks of 200 gates. The code is in
[`compiled-backend/`](compiled-backend/). The dumps come from the local branch
`spike/size-crossover`. Three choices matter:

- **Idle chunks are skipped.** A chunk runs only if a value it reads has changed. RAMs are woken
  the same way.
- **An enable shared by 64 or more flops is a clock domain.** It decides when those flops take
  their new values and wakes no gates. Jacquard models the C64's divided clock as such an enable,
  on 5,871 of its 6,222 flops.
- **Every operation is bitwise**, so a word of 128 or 512 bits holds that many copies of the design.

All CPU times are for one thread unless stated. Verilator is 5.054, on the same netlists and the
same input windows.

## Speed without X or timing

µs per clock cycle on the M4 Pro. The C64 row is per scheduler edge.

| Design | Compiled AIG | Verilator, gates | Jacquard's kernel on the GPU | Chunks run |
|---|---|---|---|---|
| C64, booting its ROM | 0.67–0.69 | 2.48 | 23 | 5.5% |
| Rocket | 1.6–1.7 | 77 | 31 | 1% |
| NVDLA | 8.5 | 152 | 35 | 2% |
| Gemmini | 8.2 | 838–898 | 198 | under 1% |

On the Ryzen 5 7600 the C64 takes 0.84. Verilator on the C64's RTL is still eight times faster, at
0.083.

What each step was worth on the C64 and Rocket:

| Version | C64 | Rocket |
|---|---|---|
| Every chunk, every cycle | 6.3–7.6 | 107 |
| Skip idle chunks and RAMs | 4.1–5.1 | 3.0 |
| Shared enables as clock domains | 0.67–0.69 | 1.6–1.7 |

## What to compile with

The chunks are only loads, ANDs, inversions and stores, so most of a C++ compiler's work is wasted.
This compares routes from the same chunks, two-state, with eight parallel jobs on the M4 Pro.
`languages.sh` runs it.

| Route | C64 build, s | Rocket | Gemmini | C64 run, µs | Rocket | Gemmini |
|---|---|---|---|---|---|---|
| C++, clang `-O2` | 0.88 | 5.4 | 30 | 0.67 | 1.6–1.7 | 8.2 |
| C, clang `-O2` | 0.66 | 4.3 | 24 | 0.67 | 1.6 | 8.2 |
| C, clang `-O1` | 0.61 | 3.8 | 18 | 0.72 | 1.8 | 8.9 |
| Zig 0.17.1, `ReleaseFast` | 1.9 | 14 | 82 | 0.68 | 1.7 | 8.3 |
| LLVM IR, `opt -O1` then `llc` | 0.66 | 3.4 | 15 | 0.72 | 1.8 | 8.6 |
| LLVM IR, `llc -O0` | 0.09 | 0.41 | 2.0 | 0.88 | 2.3 | 10.5 |
| Cranelift, no optimisation | 0.03 | 0.18 | 0.87 | 0.78 | 1.9 | 9.8 |

- **Cranelift builds 25 to 35 times faster than C++**, and its code runs 10 to 20% slower. It builds
  Gemmini's 1.8 million gates in under a second. Its own optimiser gave slower code.
- **LLVM IR saves half of C++'s build time at best** for nearly the same speed. The time goes into
  LLVM, not the language in front of it. With optimisation off it's slower than Cranelift at both.
- **Zig uses LLVM too** for optimised builds, and took longest here. Its own debug backend was as quick
  as `llc -O0`, but its object files didn't link.
- With 10,000 flops of Rocket inverted per cycle, the code takes 292 µs from C++, 323 from LLVM IR and
  379 from Cranelift.

Every Rocket and Gemmini build here matches the GPU kernel on every flop. The C64's first frame from
Cranelift has the right CRC. X and wide words weren't
built with Cranelift. Blood, a new language, wasn't tried: it's in early pre-alpha.

## The benchmarks are nearly idle

Those ratios hold for these workloads only. About 6 flop bits change per cycle on Rocket and 13 on
Gemmini, which has 135,840 flops. NVDLA is quiet for its first
8,000 cycles and busy for the last 2,600, where a cycle takes about 29 µs. Verilator and the GPU
kernel do most of their work regardless.

Inverting random flops on every cycle forces activity up:

| Flops inverted per cycle | Rocket, µs | Chunks run | Gemmini, µs | Chunks run |
|---|---|---|---|---|
| 0 | 4.8 | 2% | 12 | under 1% |
| 10 | 18 | 6% | 109 | 8% |
| 100 | 61 | 30% | 301 | 14% |
| 300 | 116 | 57% | 818 | 33% |
| 1,000 | 176 | 90% | 2,011 | 57% |
| 10,000 | 292 | 100% | 4,262 | 98% |

These runs cover the first 1,000 cycles, which include start-up. Random flops are a harsh test,
because real activity is clustered.

- **Against Verilator:** the compiled code loses on Rocket somewhere between 100 and 300 flops per
  cycle, under 1% of its flops. On Gemmini it loses soon after 300.
- **Against the GPU:** it loses on Rocket between 10 and 100, and on Gemmini in the same range.

With every chunk running, the generated code is slower than Verilator's: 107 against 77 µs on
Rocket. It has had no work on instruction selection, cache layout or threads.

## X-propagation

Each signal gets a second bit, with the kernel's own rules for gates, flops and RAMs.

| | Without X | With X |
|---|---|---|
| C64 | 0.67 | 2.7 |
| Rocket | 1.7 | 4.7 |
| NVDLA | 8.5 | 29 |

X costs 2.7 to 4 times as much. Compiling each chunk twice and using the plain version when no input
is X changed little: 26 µs on NVDLA, and slower on the other two. 91% of Rocket's flop values are
X in the first 2,000 cycles, because the netlist never resets them. The C64's figure is for a
design that stays mostly X, and Jacquard's own `--xprop` run gets no video from it either.

## Timing

**The kernel's arrival times don't depend on data.** Arrivals start at zero, and each stage adds
delays and takes maxima chosen by the script. On a timed Rocket run, none of the 3,816 arrival words
changed in 500 cycles. Arrivals can therefore be computed once per run, and the only work per cycle
is checking the flops that capture. On a CPU that should cost little. This hasn't been built or
timed.

**The kernel's arrival times are too small.** Every boomerang stage starts by setting its arrivals to
zero, in both `kernel_v1_impl.cuh` and `kernel_v1.metal`. An arrival therefore covers only the last
stage's gates. On Rocket the largest was 8 ps, against 62 ps for the longest path through the same
gate delays, and 1,249 of 1,250 flop words were below their longest path. Setup violations can be
missed, although `timing-violations.md` says that never happens. This hasn't been shown on a run
that reports violations: with `aigpdk.lib`, Rocket loads no flop constraints.

## Fault simulation

Each copy of the C64 has one flop stuck at 0 or 1. The GPU version uses the same generated gates.
Each GPU thread runs its own copies, so it needs no barriers and no bit shuffling.

| C64, µs per edge per copy | One core | Whole processor |
|---|---|---|
| M4 Pro CPU, 128 copies per word | 0.0082 | 0.00085 |
| Ryzen 5 7600, 512 copies per word | 0.0052 | 0.00084 |
| M4 Pro GPU, 262,144 copies | | 0.0097 |
| RTX 5060 Ti, 262,144 copies | | 0.0054 |

**The CPU wins by 11 times on the M4 Pro and 6.5 times against the 5060 Ti.** 127 faulty copies and
a good one cost 57% more than one copy, because most faults disturb little and idle chunks stay
idle. The GPU evaluates every gate. "Whole processor" is ten processes on the M4 Pro and twelve on
the Ryzen.

The comparison favours the GPU in one way: its figure assumes that falling edges cost nothing. With
every chunk running, one M4 Pro core needs 0.083 µs, so ten would roughly match its GPU. A GPU
could win at fault simulation only on a design that is busy nearly everywhere.

## What this means for the GPU kernel

A GPU keeps an advantage only on designs that are both large and busy. Its cost doesn't rise with
activity, and Gemmini at 100 inverted flops per cycle already costs the CPU more than the GPU's
198 µs. In order of expected value:

1. **Skip blocks whose inputs didn't change.** An input changed in 20% of block runs on Rocket, 13% on
   NVDLA and 21% on Gemmini. Gemmini gains most, because reading the script takes 95% of its time.
   Rocket gains less, because one block takes about as long as ten.
2. **Compute arrivals once.** Timing then costs only the check.
3. **Give flops with a shared enable their own blocks.** It gave the CPU version a factor of six on
   the C64.
4. **Read less script per stage**, as the [kernel cost spike](kernel-cost.md) proposes.
5. **Use wider gates.** Mapping to 6-input tables would cut Rocket's 60 levels, and with them the
   barriers. This is untested.

None of these puts a small design ahead of the CPU. The C64 takes 0.67 µs per edge on one core, less
than the 1 µs that a single dependent dispatch costs on the M4 Pro.

## Checks

- **Two-state:** every flop matches the GPU kernel on every cycle, for 20,000 cycles of Rocket,
  all 10,624 of NVDLA's recording and 9,000 of Gemmini.
- **C64:** its first three frames have the CRC of Jacquard's, `e533f45d`. The first frame was
  rechecked after the clock-domain change, on both CPUs. With the bring-up ROM the first frame
  matches too, `5e0dc4a0`, at 0.63 µs per edge.
- **X:** every known flop value and every X flag matches `--xprop` for 2,000 cycles of Rocket and
  NVDLA.
- **Fault simulation:** fault-free copies match the reference on both GPUs. Faulty copies weren't
  compared between the CPU and the GPU.

## Not covered

- Threads within one design.
- Timing checks in the compiled code.
- HIP, and any workload that is busy by nature. The activity sweep is synthetic.
- X, 128-bit words and x86 with Cranelift.
