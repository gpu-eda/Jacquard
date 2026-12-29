#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.10"
# ///
"""Write the CVC testbench that logs every change at the failing flops' D pins.

Usage: make_cvc_monitor.py <tb_cvc.v> <stimulus_gen.v> <slacks.tsv> <cycles> <out dir>

It reuses tests/mcu_soc/cvc/tb_cvc.v, with a stimulus cut to <cycles> clock cycles.
"""

import sys
from pathlib import Path

tb, stimulus, slacks, cycles, out = sys.argv[1:]
out_dir = Path(out)
# Jacquard changes an input together with the clock edge that captures it. CVC would race the
# input buffers against the clock tree, so each input change moves to the clock edge before.
CLOCK = "gpio_in[38]"
steps: list[list[str]] = [[]]
for line in Path(stimulus).read_text().split("  $finish;")[0].splitlines():
    if line.strip().startswith("#"):
        steps.append([])
    steps[-1].append(line)
steps = steps[: 2 * int(cycles) + 1]
cut = steps[0]
for step, following in zip(steps[1:], [*steps[2:], []]):
    clock = [line for line in step if "#" in line or CLOCK in line]
    cut += clock + [line for line in following if "#" not in line and CLOCK not in line]
(out_dir / "stimulus_gen.v").write_text("\n".join([*cut, "  $finish;", "end", ""]))

rows = [line.split("\t") for line in Path(slacks).read_text().splitlines()[1:]]
flops = [
    name for name, _, split, _ in rows if split.lstrip("-").isdigit() and int(split) < 0
]
monitor = ["integer log;", 'initial log = $fopen("dpins.log");']
monitor += [
    f'always @(uut.top_inst.{name}.D) $fdisplay(log, "%0d {name} %b", $time, uut.top_inst.{name}.D);'
    for name in flops
]
text = Path(tb).read_text()
start, end = text.index("  // ---- VCD output"), text.index("  // ---- Initial values")
text = text[:start] + "\n".join(monitor) + "\n\n" + text[end:]
(out_dir / "tb_cvc.v").write_text(text)
print(f"{len(flops)} D pins, {cycles} cycles")
