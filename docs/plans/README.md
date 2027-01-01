# Implementation Plans

Phased implementation plans with entry and exit criteria. Plans live
here when the work spans multiple commits and needs an explicit
scheduling artefact. Once shipped, the plan moves to `archive/` as a
historical record (Status flipped to *Implemented*) rather than being
deleted, so the phasing is recoverable later.

A plan for a change that needs one goes in its own PR, ahead of the code. See
"Plan first, then code" in [`../development.md`](../development.md) for which
changes need one.

For short-lived working memory between sessions, see
[`../handoff-discipline.md`](../handoff-discipline.md) — that lives
in `docs/handoffs/` and is deliberately kept separate from the
persistent plans here.

## Status legend

- **Active** — currently being worked on or scheduled.
- **Implemented** — shipped; kept as historical record.
- **Deferred** — captured for future work; not currently scheduled.
- **Exploratory** — architectural thinking captured ahead of demand.

## Index

| Plan | Status |
|---|---|
| [Bus transaction tracing](bus-transaction-tracing.md) | Phase 1 (APB3) shipped; the rest is [#244](https://github.com/gpu-eda/Jacquard/issues/244) |
| [CDC jitter completion](cdc-jitter-completion.md) | Active — tracks Decision 0012's deferred scope ([#92](https://github.com/gpu-eda/Jacquard/issues/92)) |
| [WS3 follow-up: re-add cosim `--sdf` via `opensta-to-ir`](ws3-cosim-sdf-followup.md) | Implemented, by [one set of timing options](timing-options.md). Caching the converted file is [#257](https://github.com/gpu-eda/Jacquard/issues/257) |
| [Multi-clock and stimulus architecture](multi-clock-and-stimulus-architecture.md) | Exploratory — demand-driven; MC.1 and MC.2 are [#250](https://github.com/gpu-eda/Jacquard/issues/250) |
| [Small-design cosim throughput](small-design-cosim-throughput.md) | Active — C64 tapeout is the benchmark |
| [Compiled CPU backend](compiled-cpu-backend.md) | Active — Phase 1 |
| [Timing reports in cosim](cosim-timing-reports.md) | Built; both phases measured |
| [Clocks from the design and its SDC](clocks-from-sdc.md) | Active — Phase 2 |
| [One set of timing options](timing-options.md) | Active — Phase 4 next |
| [RTL in several files](several-rtl-files.md) | Proposed |
| [Weekly benchmarks on every architecture](weekly-benchmarks.md) | Approved |
| [Rise and fall timing, then a value check](rise-fall-timing.md) | Active — Phase 1 built, Phase 2 next |
| [Python engine as a bundled binary wheel](python-engine-binary-wheel.md) | Deferred — packaging decision is [#161](https://github.com/gpu-eda/Jacquard/issues/161) |

## Archive

Shipped plans move to `archive/` so this directory lists only live
work. They stay in the repo because decision records cite them as the record of
how each decision was carried out.

| Plan | Status |
|---|---|
| [Phase 0: Timing IR and OpenSTA oracle](archive/phase-0-ir-and-oracle.md) | Implemented |
| [WS2: `opensta-to-ir`](archive/ws2-opensta-to-ir.md) | Implemented |
| [WS3: delete SDF parser + interim runtime hook](archive/ws3-delete-sdf-parser.md) | Implemented (see Decision 0006 Amendment) |
| [Declarative cell metadata](archive/declarative-cell-metadata.md) | Implemented |
| [Selective X-propagation in cosim](archive/cosim-xprop.md) | Implemented |
| [Cell-model IR](archive/cell-model-ir.md) | Largely delivered; realises Decision 0019 |
| [RTL-source provenance](archive/rtl-source-provenance.md) | Shipped in v0.3.0; realises Decision 0021 Phase 2 |
| [Cosim Phase 1: CpuBackend + Linux cosim CI](archive/cosim-phase1-cpu-backend.md) | Shipped in PR #118 with Phase 0 |
| [Cosim Phase 2: CUDA/HIP parity](archive/cosim-phase2-cuda-hip.md) | Shipped in PR #120; performance follow-up is #122 |
| [Cosim Phase 2 Stage B: `gpu_io_step` port](archive/cosim-phase2-stageB-io-port.md) | Shipped in PR #120 |
| [Cosim Phase 2 Stage C: flash kernels](archive/cosim-phase2-stageC-flash.md) | Shipped in PR #120 |
| [CI build/test split via reusable workflows](archive/ci-build-test-split.md) | Shipped in PR #172; four follow-ups open |
| [GF180MCU PDK enablement](archive/gf180mcu-enablement.md) | Implemented; GF180 Liberty in CI is #249 |
| [Multi-peripheral cosim](archive/multi-peripheral-cosim.md) | Implemented; shared layout in #243, I²C/SPI in #253 |
| [Distribution & easy install](archive/distribution.md) | Phases 0–3 and 5 implemented; Linux binaries are #245 |
| [Cosim backend portability](archive/cosim-backend-portability.md) | Phases 0–2 implemented (#118, #120) |
| [Interactive JTAG debug server](archive/jtag-debug-server.md) | J1–J4 implemented (#124) |
| [netlist-graph `xroots`](archive/netlist-graph-xroots.md) | Implemented (#109); follow-ups in #252 |
| [RTL on-ramp folded into `sim`/`cosim`](archive/rtl-onramp-sim-integration.md) | Implemented (#167); follow-ups in #251 |
| [Post-Phase-0 Roadmap](archive/post-phase-0-roadmap.md) | Implemented; remaining timing work is in Decisions 0007 and 0008 |

## Reading order for new contributors

If you want to understand how the timing stack got to where it is:

1. [`phase-0-ir-and-oracle.md`](archive/phase-0-ir-and-oracle.md) — the
   umbrella plan, with the five work streams (WS1–WS5).
2. [`ws2-opensta-to-ir.md`](archive/ws2-opensta-to-ir.md) and
   [`ws3-delete-sdf-parser.md`](archive/ws3-delete-sdf-parser.md) — the
   per-work-stream detail for the IR producer and the SDF parser
   removal.
3. [`post-phase-0-roadmap.md`](archive/post-phase-0-roadmap.md) — how the
   work after Phase 0 was sequenced. What remains is in Decisions 0007 and
   0008.

## Adding a new plan

1. Filename: short kebab-case (`<topic>.md` or
   `<ws-or-phase>-<topic>.md`).
2. Start with `# Plan — <title>` and a `**Status:**` line.
3. Where the plan executes a specific decision or work stream, name them
   in a `**Predecessors:**` / `**decisions:**` block near the top so the
   dependency graph is explicit.
4. Add the row to the table above.
5. When the plan ships, flip its status, move its row to the Archive
   table, and move the file with the doc-move tool, all in one commit:

   ```sh
   python3 docs/scripts/move_doc.py docs/plans/<plan-name>.md docs/plans/archive/
   ```

   The tool `git mv`s the plan into `archive/` and repoints every link and
   `docs/plans/` path in the repo, including source comments. Move its
   `SUMMARY.md` entry under "Completed plans" by hand, then run
   `python3 docs/scripts/check_doc_links.py`, which fails if you forget.
