# SPDX-License-Identifier: Apache-2.0
"""The designs that CI times, and what differs between them."""

from dataclasses import dataclass, replace

# Checks of the outputs leave out this many cycles at the start, for reset, and at the
# end, because a run stops a little before its last edge.
UNCHECKED_CYCLES = 100


@dataclass(frozen=True)
class Design:
    title: str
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


# The core waits for its program throughout.
ROCKET = Design(
    title="Rocket, idle",
    netlist="rocketAIG.gv",
    stimulus="rocket.vcd",
    scope=("TOP", "TestDriver", "testHarness", "chiptop0"),
    clocks=("clock_uncore", "serial_tl_0_clock_in", "jtag_TCK"),
    # The idle core takes the GPU 50 to 70 times as long for each.
    edges={"cpu": 50_000, "gpu": 20_000},
    period_ps=2_000,
    blocks=64,
)

DESIGNS = {
    "rocket": ROCKET,
    # The same netlist, running code. dhrystone/record.sh made the recording.
    "rocket-dhrystone": replace(
        ROCKET,
        title="Rocket, running Dhrystone",
        stimulus="rocket-dhrystone.vcd",
        scope=("rocket",),
    ),
    "fft": Design(
        title="FFT",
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
