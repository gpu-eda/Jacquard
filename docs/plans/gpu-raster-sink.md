# GPU raster sink — assemble video frames on the GPU

**Status:** Exploratory. Needs approval before code, because it adds a peripheral
and a new config surface.

**Driving case:** the C64 tapeout's VIC-II video output, watched live during
`jacquard cosim`. Context: [Small-design cosim throughput](small-design-cosim-throughput.md#gpu-side-device-models-and-trace-data).

## The problem

The signal-stream tap (`src/sim/cosim/signal_stream.rs`, config
`signal_streams`) rides on the per-edge full-state snapshot ring. When any tap is
configured, cosim blits the whole `[input_state | output_state]` buffer every
edge, and the CPU walks every snapshot after each batch to sample six bits on
the pixel strobe. In the July C64 run the snapshot path was about 44% of wall
time. The renderer then has to rebuild frames from a byte stream, and the first
grabber was fooled by early-boot sync noise into emitting 59 one-pixel frames.

[Decision 0022](../architecture/decisions/0022-flow-controlled-io.md)'s per-tap
projection would shrink each record to a few bytes, but it still sends one record
per pixel: about 8M records per second at C64 real time.

## The proposal

A raster sink is an observe-only GPU peripheral in the
[Decision 0013](../architecture/decisions/0013-plural-peripheral-configs.md)
sense. It reads design-output bits every edge and keeps its own state on the
GPU. The CPU sees nothing until a frame is complete.

Per edge, on the GPU:

- On a rising edge of the pixel strobe, write the pixel's data bits at `(x, y)`
  in the back framebuffer, then advance `x`.
- On the active edge of hsync, reset `x` and advance `y`.
- On the active edge of vsync, close the frame: record its width and height,
  compute its checksum, swap the front and back buffers, and increment the frame
  counter.

Per batch, on the CPU: if the frame counter moved, read the front buffer and hand
it to the configured outputs. On Metal the framebuffer is shared memory, so the
read is free; on CUDA/HIP it's one small copy per frame.

The data bits are stored raw, one value per pixel, packed at `bits_per_pixel`.
The palette is the consumer's business. A PAL VIC-II frame is 504×312 pixels
including blanking, about 79 KB at 4 bits.

## Config

Plural from the start, following Decision 0013's pattern:

```json
"raster_sinks": [
  {
    "name": "vic",
    "pixel_strobe": "\\i_chip_core.c64_u.enablepixel",
    "data": ["\\bidir_CORE2PAD[4]", "\\bidir_CORE2PAD[3]",
             "\\bidir_CORE2PAD[2]", "\\bidir_CORE2PAD[1]"],
    "hsync": { "net": "\\bidir_CORE2PAD[5]", "active": "rising" },
    "vsync": { "net": "\\bidir_CORE2PAD[6]", "active": "rising" },
    "max_width": 512,
    "max_height": 320,
    "outputs": {
      "socket": "/tmp/c64-video.sock",
      "png_dir": "frames/",
      "checksums": "frames.jsonl"
    }
  }
]
```

Nets resolve through the same `resolve_to_state_pos` path the signal-stream tap
uses. The net names and the `data` order above are the C64 tap's current ones.
The colour-index bit order is still unconfirmed, because the July run only ever
produced black frames.

## Robustness

Sync is unreliable before the video chip is programmed, so the sink must not
trust it:

- Pixels outside `max_width × max_height` are dropped and counted, never written
  out of bounds.
- A frame whose line count or longest line falls outside a plausible range is
  marked `unstable` in its record rather than emitted as a normal frame. The
  bounds come from config, with defaults derived from `max_width` and
  `max_height`.
- Per-frame records carry `{frame, edge, width, height, checksum, unstable,
  dropped_pixels}`, so a consumer can see what happened without the pixels.

## Checksums as a regression check

The sink computes a checksum of each closed frame on the GPU. A test can then
assert that frame N after reset has checksum X, without storing images. This
gives cosim a golden-frame check that costs a few bytes per frame. The checksum
must be identical on every backend, which rules out anything order-dependent
across threads. A sequential CRC-32 over the frame, computed by the one thread
that closes it, is the simplest choice.

## Where it runs

The sink's per-edge work is a few loads and compares, plus a store on strobe
edges. It must not become its own dispatch, since every extra dispatch is a
serial GPU job per edge (see the throughput plan's Tier 0). It goes in the
existing observe kernel (`gpu_io_step` today) and, later, inside the persistent
kernel as a function between barriers.

## Implementations

There is no single-source peripheral support yet (Decision 0017's Tier 3,
issue [#243](https://github.com/gpu-eda/Jacquard/issues/243)). Written by hand,
the sink is a Metal version, a shared CUDA/HIP version in the `*_impl.cuh`
pattern, and a CPU reference `PeripheralModel`. The cross-backend contract
requires identical frame records and checksums on all of them. If the
single-source question is settled first, the sink is a good first model to write
that way: it is small, observe-only, and has an exact output to compare.

## Phases

1. **CPU reference model and config.** The `raster_sinks` config, net
   resolution, the state machine, and the PNG and checksum outputs, running on
   `CpuBackend`. A small fixture design that emits a known test pattern, with a
   golden checksum file.
2. **Metal kernel.** Folded into the existing observe kernel, with the
   front/back buffer in shared memory and the frame counter read at batch end.
   Equivalence against the CPU checksums.
3. **CUDA/HIP kernel.** The shared `*_impl.cuh` version, equivalence in GPU CI.
4. **C64 end to end.** A bring-up ROM that paints known colours, which settles
   the colour bit order. Then replace the C64's signal-stream video config with a
   raster sink and confirm the tap no longer turns on the snapshot ring.
5. **Socket output.** Send whole frames to the existing renderer, once the
   renderer accepts frames instead of a byte stream.

## Out of scope

- Interlace, and sync recovered from composite video. The sink takes digital
  hsync and vsync.
- Displaying frames from inside `jacquard`. It writes frames; viewers are
  separate programs.
- Replacing the signal-stream tap. It stays for non-raster signals.
