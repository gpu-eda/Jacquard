# Cosim Checkpoints

`jacquard cosim` can save the full simulation state at chosen edges and resume a
later run from one of those saves. A design that takes hours to boot to the point
you care about pays for the boot once. Every later run starts from the
checkpoint.

The design is [Decision 0024](architecture/decisions/0024-traces-from-checkpoints.md). How the runtime captures
and restores state is under "Checkpoints" in
[Cosim runtime](architecture/cosim-runtime.md#checkpoints).

## Taking a checkpoint

```sh
jacquard cosim design.v --config sim_config.json \
    --max-clock-edges 100000 \
    --checkpoint-out ready.ckpt --checkpoint-at 100000
```

- **`--checkpoint-out <PATH>`** names the checkpoint directory.
- **`--checkpoint-at <EDGE>`** takes a checkpoint after that many scheduler
  edges. Repeat it, or give a comma-separated list, for several.
- **`--checkpoint-every <N>`** takes one every N edges, at N, 2N, 3N and so on.

Edges are scheduler edges, the unit `--max-clock-edges` counts. A single-clock
design has two per clock cycle. Edge 0 is the initial state, which a fresh run
reproduces, so `--checkpoint-at 0` is rejected.

A run that can take more than one checkpoint writes each to its own directory.
`{edge}` in the path is replaced by the edge number, so
`--checkpoint-out ckpt/{edge}` writes `ckpt/50000`, `ckpt/100000` and so on.
Without `{edge}`, a run with `--checkpoint-every` or several `--checkpoint-at`
edges appends `-<EDGE>` to the path, and a run with one `--checkpoint-at` edge
writes the path as given. An existing checkpoint at the same path is overwritten.

Checkpoints are taken between batches. Cosim ends the batch exactly on the
requested edge, so asking for a checkpoint costs one short batch and the time to
write the files.

## Resuming

```sh
jacquard cosim design.v --config sim_config.json \
    --restore ready.ckpt --max-clock-edges 200000 --output-vcd tail.vcd
```

The resumed run continues edge numbering from the checkpoint.
`--max-clock-edges` is the absolute edge to stop at, not a count of edges to
run, so the example above runs edges 100000 to 199999. A `--max-clock-edges` at
or before the checkpoint's edge is an error.

VCD timestamps continue too. A resumed output or stimulus VCD has the usual
header, then one timestamp block that writes every signal's restored value at the
time of the last edge before the checkpoint, then the run's own changes. From the
checkpoint edge on, the file is byte-identical to the same span of an
uninterrupted run. CI checks this on the CPU backend.

CDC jitter streams continue from the checkpoint, whatever seed the resumed run's
`--run-params` holds. To compare a checkpointed run against an uninterrupted one
with jitter on, give every run the same `--run-params` file.

A resumed run can itself take checkpoints, so a long run can be split into as
many legs as you like.

## What must match

A checkpoint restores only into the run that could have produced it. Restore
checks three things and stops with an error naming the mismatch:

- **The backend.** A checkpoint holds each backend's own peripheral state, so a
  Metal checkpoint restores on Metal and a CPU-backend checkpoint on the CPU
  backend.
- **The design.** The design state is saved by AIG pin and SRAM cell, not by
  state-buffer position, so a different `--level-split` or `--num-blocks` still
  restores. Restore checks the state-carrying pins and SRAM cells and the logic
  between them, so the netlist, top module and `--xprop` setting must be the same.
  Editing the RTL so that its logic changes invalidates the checkpoint. A Jacquard
  upgrade that synthesises the same RTL differently does too. To keep using a
  checkpoint after an upgrade, save the netlist with `--emit-synth` and run that.
- **The simulation config.** A second hash covers the clock schedule, reset,
  constant inputs, UARTs, QSPI memory geometry and the CPU peripheral models.
  Firmware paths, `reg_init` and `sram_init` aren't included, because they only
  seed state that the restore overwrites. Output options aren't included either,
  so a resumed run can add or drop `--output-vcd`, `--stimulus-vcd` and
  `--bus-trace-csv`.

## What a checkpoint holds

A checkpoint directory has a `manifest.json` and one `.bin` file per state
blob. The manifest records the format version, the backend, the edge and schedule
position, both hashes, each CPU model's state as JSON, the CDC jitter streams'
positions, and the name, size and checksum of every blob. The blobs are:

- **`design_keys`, `design_state`**: one byte per state-carrying AIG pin, holding
  its input-slot and output-slot values and X bits.
- **`sram_cells`, `sram`, `sram_xmask`**: each SRAM cell's contents, in cell-id
  order. `sram_xmask` is present under `--xprop`.
- **The backend's peripheral blobs**: QSPI memory state and backing stores,
  including writable PSRAM contents, the UART decoder state, and the ring
  buffers with their cursors.

The full backing store of every QSPI memory is saved, read-only flash included,
so a checkpoint of a design with one 16 MB flash is about 16 MB. The format isn't
a stable contract: a checkpoint is for the Jacquard build that wrote it, and a
format change is rejected on restore with a version error.

## Limits

Checkpointing is refused, at startup rather than mid-run, when the run uses
something it can't capture:

- **`input_commands`** (an `input.json` dispatcher). Its cursor and queued
  actions aren't saved.
- **A CPU model without checkpoint support.** The GPIO and UART RX models
  support it; the JTAG replay and `--jtag-server` models don't.
- **A clock driven by a CPU model**, such as JTAG TCK.

A traced net becomes part of the saved state, so a restore is refused unless the
resumed run uses the same `--trace-signals` list as the run that wrote the
checkpoint. Tracing other nets from an existing checkpoint is what the replay half of
Decision 0024 needs, and it isn't built.

Signal-stream taps keep running after a restore, but an `every` tap restarts its
counter, so its sampling phase can differ from an uninterrupted run. A
[raster sink](raster-sinks.md#checkpoints) continues its unfinished frame.

The events JSON (`output_events`), the UART output summary and the bus-trace CSV
cover only the edges the current run simulated.
