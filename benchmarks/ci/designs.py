# SPDX-License-Identifier: Apache-2.0
"""The designs that CI times, and what differs between them. Run it to list their names."""

from dataclasses import dataclass

# Checks of the outputs leave out this many cycles at the start, for reset, and at the
# end, because a run stops a little before its last edge.
UNCHECKED_CYCLES = 100


@dataclass(frozen=True)
class Design:
    title: str
    gates: int
    netlist: str
    stimulus: str
    # Where the ports are in the stimulus VCD.
    scope: tuple[str, ...]
    clocks: tuple[str, ...]
    # Rising edges to simulate on each backend.
    edges: dict[str, int]
    period_ps: int
    # The number of partitions that Jacquard aims for.
    blocks: int
    # The original RTL, if Verilator should run that too.
    rtl: str | None = None
    # The hash of the outputs from fft_expected.py, if the stimulus doesn't record them.
    outputs_sha256: str | None = None


DESIGNS = {
    # dhrystone/record.sh made the recording.
    "rocket-dhrystone": Design(
        title="Rocket, running Dhrystone",
        gates=347_000,
        netlist="rocketAIG.gv",
        stimulus="rocket-dhrystone.vcd",
        scope=("rocket",),
        clocks=("clock_uncore", "serial_tl_0_clock_in", "jtag_TCK"),
        edges={"cpu": 50_000, "gpu": 20_000},
        period_ps=2_000,
        blocks=64,
    ),
    "fft": Design(
        title="FFT",
        gates=61_000,
        netlist="fft.gv",
        stimulus="fft.vcd",
        scope=("fft",),
        clocks=("clk",),
        edges={"cpu": 10_000, "gpu": 10_000},
        period_ps=10_000,
        blocks=16,
        rtl="fft.v",
        outputs_sha256="40962075cedc23adfe49141fd699b206675dc70b7b7bbedcc4f062f98b23fec6",
    ),
}

if __name__ == "__main__":
    print(*DESIGNS)
