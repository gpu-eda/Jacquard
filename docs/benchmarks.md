# Benchmarks

Every week, CI times Jacquard's `main` branch on two designs and on every architecture, and compares it with
[Verilator](https://www.veripool.org/verilator/) on the same netlist and the same inputs. Lower is better.

## Rocket: running Dhrystone

Rocket is a RISC-V core of 347,000 gates. Here it runs [Dhrystone](https://github.com/riscv-software-src/riscv-tests) from its caches. The
program is in memory from the start, so the core reaches it after about 1,400 cycles, and has it all in its caches after
about 5,000. From then on about 220 of its 39,842 flops change per cycle.

<div id="rocket-dhrystone-results">

The results load from the project's site. If they don't appear, see the
[data file](https://gpu-eda.github.io/Jacquard/bench-data/rocket-dhrystone.json).

</div>

## FFT: busy

This is a 64-point FFT of 61,000 gates from [LogikBench](https://github.com/zeroasiccorp/logikbench). It takes a
random sample on every cycle, so most of it works all the time.

<div id="fft-results">

The results load from the project's site. If they don't appear, see the
[data file](https://gpu-eda.github.io/Jacquard/bench-data/fft.json).

</div>
<script src="benchmarks.js"></script>

## What the numbers mean

- **The CPU backend does best on idle logic.** It skips logic whose inputs haven't changed. While Rocket waits for a
  program, the same netlist takes it under 2 µs per cycle on an M2, against about 70 running Dhrystone. Verilator and the
  GPU do most of their work regardless. FFT leaves little to skip.
  [The measurements](architecture/decisions/spikes/compiled-backend.md#the-benchmarks-are-nearly-idle) show more.
- **The GPU isn't always faster.** In our [size comparison](architecture/decisions/spikes/size-crossover.md),
  Verilator on 8 threads beat the GPU of an M4 Pro on every design, up to 1.8 million gates. An RTX 5060 Ti was
  about twice as fast as the M4 Pro.
- **The GPU's time is elapsed time.** It includes the CPU and GPU waiting for each other on every cycle, which
  the size comparison leaves out.
- **Verilator runs the gate-level netlist here**, as Jacquard does. It's much faster on RTL, as FFT's last row
  shows, so use it there if you don't need gates.
- **Loading isn't included.** Before a GPU run, Jacquard partitions the design, which takes about a minute for
  Rocket. Verilator takes over a minute to build a model of it.
- **Rocket runs for 50,000 cycles**, or 20,000 on a GPU, and FFT for 10,000. Each number is the fastest of several
  runs. The Linux machine is one of GitHub's, and can have a different processor each week.
  In our trials that made Verilator's one-thread time for Rocket four times as long, so only compare its numbers within one run.
- **The AMD GPU is a small one,** built into a desktop processor. A graphics card would be much faster.

## How CI uses it

The weekly run adds its results to this page. If a design got slower, it opens an
[issue](https://github.com/gpu-eda/Jacquard/issues?q=label%3Aregression) for that architecture. It can also be started by hand, as the workflow "Weekly benchmarks".

Every pull request that changes code also runs the benchmarks on one of GitHub's Macs, with its own build and with
the last one from `main`. If a backend is more than 20% slower, the pull request gets a warning, but it doesn't fail.

In both, the outputs have to match Rocket's recording and FFT's RTL. The recording reads a
counter from Rocket's memory every 2,500 cycles, so a mistake that changes the count or the program's speed shows.

## Run it yourself

This needs Python 3.11, [uv](https://docs.astral.sh/uv/), Verilator and a release build of Jacquard.

```sh
python3 benchmarks/ci/prepare.py fft /tmp/fft
bash benchmarks/ci/build_verilator.sh fft /tmp/fft 1 4 rtl
python3 benchmarks/ci/run.py fft /tmp/fft --jacquard target/release/jacquard --verilator 1 4 rtl
```

For Rocket, which downloads about 130 MB:

```sh
python3 benchmarks/ci/prepare.py rocket-dhrystone /tmp/rocket
bash benchmarks/ci/build_verilator.sh rocket-dhrystone /tmp/rocket 1 4
python3 benchmarks/ci/run.py rocket-dhrystone /tmp/rocket --jacquard target/release/jacquard --verilator 1 4
```

`benchmarks/ci/dhrystone/record.sh` made the Dhrystone recording, by running the program on the netlist in Verilator.

Add `--backends cpu` to leave out the GPU, or `--baseline <binary>` to compare two builds.
