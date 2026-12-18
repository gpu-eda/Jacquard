# qspi_ro_qpi — read-only QPI flash serving preloaded firmware

Regression test for [#222](https://github.com/gpu-eda/Jacquard/issues/222). A
read-only QPI flash must be able to enter QPI mode and serve its firmware.

Writability and QPI capability are independent properties of a real part. QPI NOR
flash (W25Q-class with QE set) is read-only and speaks QPI: `0x38` to enter, then
`0xEB` quad reads. Before the fix, the flash model honoured `enter_qpi_cmd` only
when the instance was also `writable`, so a read-only QPI part read back zeros.

## What it does

Reuses the `tests/qspi_psram` DUT unchanged, with no new Verilog or synthesis.
That DUT enters QPI (`0x35`), quad-writes `0xA5` to address `0x000001`, quad-reads
address `0x000001`, and asserts `rdata == 0xA5`.

Only the config differs. `fw/ro_flash.bin` already holds `0xA5` at address
`0x000001`, and the flash is `writable = false`, so the read can only succeed by
entering QPI and serving the preloaded byte.

`read_dummy_cycles` is left unset, so the run also covers its default. A memory
with `enter_qpi_cmd` gets the APS6404L value of 6 whether or not it's writable.
That default used to follow `writable` too, which gave a read-only part 0.

The DUT expects `0xA5` back, so the test can't tell whether a read-only part
wrongly accepted the write. The quad-write path still requires `writable`, and
this change leaves that gate as it was.

## Running

`scripts/ci/cosim_cpu_check.sh` runs it in the `all` and `qspi` scopes. By hand:

```bash
jacquard cosim --config tests/qspi_ro_qpi/sim_config.json \
    tests/qspi_psram/qspi_psram_dut_synth.gv \
    --top-module qspi_psram_dut --max-clock-edges 200 \
    --output-vcd /tmp/qspi_ro_qpi.vcd
python3 tests/qspi_ro_qpi/check.py /tmp/qspi_ro_qpi.vcd
```

## Pass criterion

`rdata == 0xA5`, `match == 1`, `done == 1` (see `check.py`).

## The failure it guards against

Without the fix, the run reports:

```
[WARN] GPU flash model encountered unknown command: 0x41
GPU Flash model: command=0x41, byte_count=0, addr=0x000000, error_cmd=0x41
FAIL: expected rdata=0xA5, match=1, done=1 (got rdata=0x00, match=0, done=1)
```

`0x41` is the 4-lane `0xEB` sampled as if single-lane. QPI never latched, so
`data_width` stayed 1, the command decode went wrong, `out_buffer` never loaded,
and MISO stayed 0.

## Coverage

| fixture | writable | QPI | firmware |
|---|---|---|---|
| `qspi_psram` | yes | yes | no (writes then reads back) |
| `qspi_shared_bus` | no | no | yes (plain `0x03` reads) |
| **`qspi_ro_qpi`** | **no** | **yes** | **yes** |

## Provenance

Found bringing up the C64 tapeout's post-PnR cosim, which boots from an external
read-only QPI NOR flash sharing a bus with a PSRAM. Modelling that ROM needed
`writable: true` just to get QPI entry.
