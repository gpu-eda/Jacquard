# Raster sinks: video from a design

A raster sink turns a design's pixel outputs into video frames while `jacquard cosim` runs.
It sends the frames over a UNIX socket, writes a checksum for each one to a log, or both.
The frames are assembled on the GPU, so a run with a raster sink keeps
[skipping edges](architecture/cosim-runtime.md#skipped-edges) and doesn't copy the design's
state to the CPU on every edge.

Raster sinks only observe. They never drive the design.

## Configuring a sink

Add `raster_sinks` to `sim_config.json`. A run can have up to four.

```json
"raster_sinks": [
    {
        "name": "video",
        "strobe": "video.pixel_enable",
        "hsync": "hsync",
        "vsync": "vsync",
        "data": ["colour[0]", "colour[1]", "colour[2]", "colour[3]"],
        "max_width": 520,
        "max_height": 320,
        "socket": "/tmp/video.sock",
        "frame_log": "build/frames.jsonl"
    }
]
```

| Field | Required | Meaning |
|-------|----------|---------|
| `name` | yes | Label in messages and in the frame log. |
| `strobe` | yes | Net that rises once per pixel. The sink samples the other nets on that edge. |
| `hsync`, `vsync` | yes | Nets that go active at the start of each line and each frame. |
| `hsync_active_low`, `vsync_active_low` | no | Set to `true` for sync signals that are active at 0. |
| `data` | yes | The pixel's bits, least significant first. 1 to 8 nets. |
| `max_width`, `max_height` | yes | Most pixels per line and lines per frame, with blanking included. |
| `min_pixels` | no | Frames with fewer pixels are discarded. The default is half of `max_width * max_height`, and the minimum is 128. |
| `socket` | no | UNIX socket to listen on. |
| `frame_log` | no | File for one JSON line per frame. |

Net names resolve as they do for [`--trace-signals`](signal-tracing.md). A net that doesn't
resolve stops the run. A data net that's tied to a constant keeps its place in the pixel.

## What a frame contains

A frame runs from one rising `vsync` to the next, and a line from one rising `hsync` to the
next. The frame therefore includes blanking, and its first column is the first pixel of
`hsync`. Its width is that of its longest line, and shorter lines are filled with 0. If
`vsync` rises partway through a line, that line is split between two frames, which makes each
frame one row taller.

- Pixels before the first `vsync` are ignored, because their place in the frame isn't known.
  A run that starts while `vsync` is active waits for the next one.
- Pixels outside `max_width` × `max_height` are left out and counted in `dropped`.
- Frames with fewer than `min_pixels` are left out and counted at the end of the run. Sync
  signals are often noise until the design has programmed its video chip.
- With `--xprop`, an unknown bit has its two-state value.

## Watching live

`scripts/raster_view.py` shows the frames in a window. It needs only Python's standard
library, with tkinter for the window. Start it before or after cosim.

```bash
python3 scripts/raster_view.py /tmp/video.sock
python3 scripts/raster_view.py /tmp/video.sock --headless       # print a line per frame
python3 scripts/raster_view.py /tmp/video.sock --ppm-dir out/   # save each frame
```

Colours are shades of grey unless you pass `--palette c64`, which uses a pixel's low 4 bits.

Cosim never waits for the viewer during a run. If a frame finishes while the viewer is still
reading the last one, it's left out of the socket, and the frame numbers show the gap. The
frame log has every frame.

## Socket format

Cosim listens on `socket` and serves one client at a time. Each frame is a 40-byte header and
then its pixels. All numbers are little-endian.

| Offset | Type | Meaning |
|--------|------|---------|
| 0 | 4 bytes | `JQRF` |
| 4 | u32 | Frame number, from 0 |
| 8 | u64 | Scheduler edge that ended the frame |
| 16 | u32 | Width |
| 20 | u32 | Height |
| 24 | u32 | Bits per pixel |
| 28 | u32 | Pixels dropped |
| 32 | u32 | CRC-32 of the pixels |
| 36 | u32 | Bytes of pixels that follow, `width * height` |

A pixel is one byte, and rows follow each other without padding.

## Testing against known frames

The frame log has one line per frame:

```json
{"crc32":"f06497b2","dropped":0,"end_edge":1806,"frame":0,"height":12,"sink":"video","width":24}
```

`crc32` is the common CRC-32, as in Python's `zlib.crc32`, over the same bytes as the
socket's pixels. It's the same on every backend, so a test can check frames without storing
images. `tests/raster_sink/` is a worked example.

## Checkpoints

A [checkpoint](checkpoints.md) includes the unfinished frame, and a restored run continues it.
The run must sample the same nets, as it must for traced nets. If only a sink's sizes,
polarities or name differ, the sinks wait for the next `vsync` and count frames from 0. The
frame log starts afresh on each run.
