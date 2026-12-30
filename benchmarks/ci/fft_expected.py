#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Work out what FFT should output, by running its RTL in Icarus Verilog.

Usage: python3 fft_expected.py <dir from prepare.py>
Prints the hash for outputs_sha256 in designs.py. Only needed when the stimulus changes.
"""

import subprocess
import sys
from pathlib import Path

from designs import DESIGNS, UNCHECKED_CYCLES
from run import outputs_hash

# Prints the outputs just before each rising edge after the first.
TESTBENCH = """
module tb;
  reg clk = 0, rst = 1, in_valid = 0; reg [15:0] re = 0, im = 0;
  wire out_valid; wire [15:0] ore, oim;
  fft dut(.clk(clk), .rst(rst), .in_valid(in_valid), .in_real(re), .in_imag(im),
          .out_valid(out_valid), .out_real(ore), .out_imag(oim));
  reg [33:0] inputs [0:CYCLES-1];
  integer n;
  initial begin
    $readmemb("inputs.txt", inputs);
    for (n = 0; n < CYCLES; n = n + 1) begin
      #5 clk = 1; #5 clk = 0; {rst, in_valid, re, im} = inputs[n];
      #4 $display("%b%b%b", out_valid, ore, oim);
      #1;
    end
  end
endmodule
"""


def main() -> None:
    data = Path(sys.argv[1])
    now = {'"': "1", "#": "0", "$": "0" * 16, "%": "0" * 16}
    rows = []
    for line in (
        (data / "fft.vcd").read_text().split("$enddefinitions $end\n")[1].splitlines()
    ):
        # Each falling edge starts a new row, except the one at time 0.
        if line[0] == "#" and line != "#0" and int(line[1:]) % 10_000 == 0:
            rows.append(dict(now))
        elif line[0] == "b":
            bits, code = line[1:].split()
            now[code] = bits
        elif line[0] in "01" and line[1:] != "!":
            now[line[1:]] = line[0]
        if rows:
            rows[-1] = dict(now)
    cycles = DESIGNS["fft"].edges["cpu"]
    assert len(rows) == cycles, len(rows)
    (data / "inputs.txt").write_text("".join("".join(r.values()) + "\n" for r in rows))
    (data / "tb.v").write_text(TESTBENCH.replace("CYCLES", str(cycles)))
    subprocess.run(
        ["iverilog", "-g2012", "-o", "tb.vvp", "tb.v", "fft.v"], cwd=data, check=True
    )
    out = subprocess.run(
        ["vvp", "-n", "tb.vvp"], cwd=data, check=True, capture_output=True, text=True
    ).stdout
    checked = out.split()[UNCHECKED_CYCLES:-UNCHECKED_CYCLES]
    assert not any("x" in row for row in checked), "an output is unknown"
    print(outputs_hash(checked))


if __name__ == "__main__":
    main()
