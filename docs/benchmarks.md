# Benchmarks

CI times Jacquard on two designs, and compares it with [Verilator](https://www.veripool.org/verilator/) on the
same netlist and the same inputs. One design is nearly idle and the other is busy. Lower is better.

## Rocket: nearly idle

Rocket is a RISC-V core of 347,000 gates. In this recording, about 6 of its flops change per cycle.

<div id="rocket-results">

The results load from the project's site. If they don't appear, see the
[data file](https://gpu-eda.github.io/Jacquard/bench-data/rocket.json).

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

- **The CPU backend does best on idle logic.** It skips logic whose inputs haven't changed, so Rocket flatters it.
  Verilator and the GPU do most of their work regardless. FFT leaves little to skip, and there the CPU backend is
  slower than Verilator:
  [the measurements](architecture/decisions/spikes/compiled-backend.md#the-benchmarks-are-nearly-idle) show
  where that starts.
- **The GPU isn't always faster.** In our [size comparison](architecture/decisions/spikes/size-crossover.md),
  Verilator on 8 threads beat the GPU of an M4 Pro on every design, up to 1.8 million gates. An RTX 5060 Ti was
  about twice as fast as the M4 Pro.
- **The GPU's time is elapsed time.** It includes the CPU and GPU waiting for each other on every cycle, which
  the size comparison leaves out.
- **Verilator runs the gate-level netlist here**, as Jacquard does. It's much faster on RTL, as FFT's last row
  shows, so use it there if you don't need gates.
- **Loading isn't included.** Before a GPU run, Jacquard partitions the design, which takes about a minute for
  Rocket. Verilator takes over a minute to build a model of it.
- **Rocket runs for 50,000 cycles**, or 20,000 on the GPU, and FFT for 10,000, on one of GitHub's Macs. Those machines vary, so
  small changes from one day to the next mean little.

## How CI uses it

Every pull request that changes code runs the benchmarks twice over on one machine: with its own build and with
the last one from `main`. The outputs have to match Rocket's recording and FFT's RTL. If a backend is more than 20% slower, the
pull request gets a warning, but it doesn't fail. After a merge, Verilator runs too, and the results are added
to this page.

## Run it yourself

This needs Python 3.11, [uv](https://docs.astral.sh/uv/), Verilator and a release build of Jacquard.

```sh
python3 benchmarks/ci/prepare.py fft /tmp/fft
bash benchmarks/ci/build_verilator.sh fft /tmp/fft 1 4 rtl
python3 benchmarks/ci/run.py fft /tmp/fft --jacquard target/release/jacquard --verilator 1 4 rtl
```

For Rocket, replace `fft` with `rocket` and leave out `rtl`. It downloads about 350 MB.

Add `--backends cpu` to leave out the GPU, or `--baseline <binary>` to compare two builds.
