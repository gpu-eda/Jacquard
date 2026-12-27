# Raster sink fixture

`dut.v` is a 24x12 video source with 4 bits per pixel, an active-low hsync and a new
picture every frame. One more output is tied to 1, and the larger sink samples it as a data bit. `sim_config.json` puts two raster sinks on it: one with room to
spare, and one smaller than the picture, which has to drop pixels.

`check.py` computes each frame from the pixel formula in `dut.v` and compares its
checksum with the sinks' frame logs, so the reference doesn't come from Jacquard. To
regenerate the netlist after changing `dut.v`, from this directory:

```bash
yosys -q -s synth.ys
```
