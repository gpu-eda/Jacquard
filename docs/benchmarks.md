# Benchmarks

CI times Jacquard on Rocket, a RISC-V core of 347,000 gates, and compares it with
[Verilator](https://www.veripool.org/verilator/) on the same netlist and the same recorded inputs.
Lower is better.

<div id="rocket-results">

The results load from the project's site. If they don't appear, see the
[data file](https://gpu-eda.github.io/Jacquard/bench-data/rocket.json).

</div>
<script src="benchmarks.js"></script>

## What the numbers mean

- **Rocket is nearly idle in this recording**, with about 6 flops changing per cycle. The CPU backend skips
  logic whose inputs haven't changed, so this design flatters it. Verilator and the GPU do most of their work
  regardless. On a busy design the CPU backend can be slower than Verilator:
  [the measurements](architecture/decisions/spikes/compiled-backend.md#the-benchmarks-are-nearly-idle) show
  where that starts.
- **The GPU isn't always faster.** In our [size comparison](architecture/decisions/spikes/size-crossover.md),
  Verilator on 8 threads beat the GPU of an M4 Pro on every design, up to 1.8 million gates. An RTX 5060 Ti was
  about twice as fast as the M4 Pro.
- **The GPU's time is elapsed time.** It includes the CPU and GPU waiting for each other on every cycle, which
  the size comparison leaves out.
- **Verilator runs the gate-level netlist here**, as Jacquard does. It's much faster on RTL, so use it there if
  you don't need gates.
- **Loading isn't included.** Before a GPU run, Jacquard partitions the design, which takes about a minute for
  Rocket. Verilator takes over a minute to build a model of it.
- **It's the first 50,000 cycles**, or 20,000 on the GPU, on one of GitHub's Macs. Those machines vary, so
  small changes from one day to the next mean little.

## How CI uses it

Every pull request that changes code runs the benchmark twice over on one machine: with its own build and with
the last one from `main`. The outputs have to match the recording. If a backend is more than 20% slower, the
pull request gets a warning, but it doesn't fail. After a merge, Verilator runs too, and the results are added
to this page.

## Run it yourself

This needs Python 3.11, Verilator and a release build of Jacquard. It downloads about 350 MB.

```sh
python3 benchmarks/rocket/prepare.py /tmp/rocket
bash benchmarks/rocket/build_verilator.sh /tmp/rocket 1 4
python3 benchmarks/rocket/run.py /tmp/rocket --jacquard target/release/jacquard --verilator 1 4
```

Add `--backends cpu` to leave out the GPU, or `--baseline <binary>` to compare two builds.
