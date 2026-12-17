# Development

For working on Jacquard itself. If you only want to *run* it, start at
[Installation](installation.md) and [Getting Started](getting-started.md).

## Build

You need the [Rust toolchain](https://rustup.rs/) (2021 edition) and the GPU SDK
for the backend you're building. Nothing else.

```sh
git submodule update --init --recursive
```

> **The submodule init is load-bearing, not boilerplate — and its failure is
> silent.** `build.rs` bakes the standard-cell pin tables into the binary by
> reading the vendored PDK cell libraries (`vendor/sky130_fd_sc_hd`,
> `vendor/gf180mcu_fd_sc_mcu7t5v0`, `vendor/gf180mcu_fd_sc_mcu9t5v0`). If one of
> those submodules is absent, `build.rs` skips it and the build **succeeds** —
> but the resulting binary carries an incomplete pin table and **panics at
> runtime** on any netlist using an omitted cell (`Unknown SKY130 cell (no
> pin-table entry for type '…')`), which looks like a Jacquard bug rather than a
> missing checkout. So the `--recursive` above is required, and any script that
> inits submodules *selectively* — a CI matrix that only needs
> `vendor/eda-infra-rs`, or a historical-build / bisect harness — must also init
> the PDK cell submodules, or it will silently produce a crippled binary.

The GPU backend is a feature, and you pick exactly one:

```sh
cargo build -r --features metal --bin jacquard   # macOS, Apple Silicon
cargo build -r --features cuda  --bin jacquard   # NVIDIA, CUDA toolkit
cargo build -r --features hip   --bin jacquard   # AMD, ROCm
```

Two features are worth knowing about:

- **`synth`** adds the embedded YoWASP Yosys engine, which is what lets
  `sim`/`cosim` take behavioral RTL instead of a gate-level netlist (see
  [Accepted RTL Surface](accepted-rtl.md)). It costs real compile time —
  wasmtime and cranelift — so it is opt-in for local builds, and on for release
  binaries. Combine it with a backend: `--features metal,synth`.
- **No GPU feature at all** still builds `dump-paths`, so timing analysis and
  netlist validation work on a machine with no GPU SDK installed.

## Test

```sh
cargo test                       # library + integration tests, no GPU needed
cargo bench --bench event_buffer # criterion micro-benchmarks, no GPU needed
cargo bench --bench xprop
```

For the GPU path, two flags matter more than the test suite:

```sh
jacquard sim ... --check-with-cpu        # run a CPU baseline and compare
jacquard sim ... --max-clock-edges 1000  # bound a long run while bisecting
                                         # (edges, not cycles: 2 per cycle)
```

`--check-with-cpu` is the one to reach for when a kernel change produces
plausible-looking waveforms: it is the difference between "it ran" and "it is
right".

Benchmark designs (NVDLA, Rocket, Gemmini) live in `benchmarks/dataset/`, a
submodule. NVDLA is the smallest and the usual first thing to try.

## Before you push

Run `scripts/check.sh`. It runs every check below and reports all the failures in
one pass. The CI lint job calls the same script one check at a time, so a clean
local run means a clean lint job.

- **versions**: the first-party Rust crates all carry one version.
- **runner-images**: no workflow uses the moving `ubuntu-latest` label. Why
  is under "Runner image" at the top of `.github/workflows/ci.yml`.
- **ruff**: Python lint. Rules come from `[tool.ruff]` in the root
  `pyproject.toml`; a workspace member with its own table, such as
  `scripts/netlist_graph`, uses that instead.
- **actionlint**: workflow lint, including shellcheck on every `run:` block.
- **rustfmt**: formatting of `src/`, `crates/` and `benches/`. It deliberately
  skips the `vendor/eda-infra-rs` submodule, so a new top-level Rust source
  directory needs adding to the script.
- **doc-links**: links in the book point at pages that actually render.
- **clippy**: `cargo clippy --lib`. Errors fail it; warnings don't.
- **gpu-build**: type-checks the CLI with this machine's GPU feature. CI's Build
  jobs cover this, not the lint job.

`scripts/check.sh --quick` skips clippy and gpu-build, which are the slow ones,
and `scripts/check.sh ruff rustfmt` runs just the checks you name. Run the full
set before pushing anything that touches Rust.

To run the quick checks on every push, enable the repo's hooks once per clone:

```sh
git config core.hooksPath .githooks
```

`.githooks/pre-push` then runs `scripts/check.sh --quick` and blocks the push if
it fails. `git push --no-verify` skips it for one push.

The gpu-build check exists because `cargo test --lib` and `cargo clippy --lib`
don't compile `src/bin/jacquard.rs`. That file only builds with a GPU feature, so
a lib change can pass every local test and still break the CLI. Adding a field to
a struct that the CLI builds with a full struct literal is the usual way it
happens.

Ruff, actionlint and shellcheck are pinned in the `lint` dependency group, which
`dev` includes. When a lint rule fights a library's convention, as it does for
`from amaranth import *` in `designs/`, add an ignore rather than contorting the
code.

Checks only catch so much. A good PR also has:

- **Tests for the change**, at the level the change lives: a unit test for a lib
  function, a `--check-with-cpu` run for a kernel change.
- **A self-review of the diff** for duplicated logic, dead code, and leftover
  debugging before asking anyone else to read it.
- **Docs that still match the code.** A changed flag or behavior means a changed
  doc page, `--help` string, or `CHANGELOG.md` entry in the same PR.

## Where things live

| Path | What's in it |
|---|---|
| `src/aig.rs` | the and-inverter graph, and the conversion from NetlistDB into it |
| `src/staging.rs` | splits the AIG into pipeline stages (`--level-split`) |
| `src/repcut.rs` | hypergraph partitioning onto GPU blocks, via mt-kahypar |
| `src/pe.rs` | maps a partition onto one block's resources; the limits below live here |
| `src/flatten.rs` | emits `FlattenedScriptV1`, the packed instruction stream the kernel runs |
| `src/aigpdk.rs` | the AIGPDK standard-cell interface (AND, DFF, clock gate, SRAM) |
| `src/synth.rs` | the embedded Yosys on-ramp (Decision 0021), behind `synth` |
| `csrc/kernel_v1.metal` | the Metal kernel |
| `csrc/kernel_v1.cu`, `kernel_v1.hip.cpp` | CUDA and HIP, sharing `kernel_v1_impl.cuh` |
| `crates/` | `timing-ir`, `opensta-to-ir`, `cell-model-ir`, `liberty-parse`, `liberty-to-cellir`, `cell-decomp` |
| `vendor/eda-infra-rs` | netlistdb, sverilogparse, vcd-ng, ulib, ucc, clilog |
| `docs/scripts/` | documentation tooling, kept under `docs/` so editing it isn't a code change |

The pipeline reads left to right:

```
NetlistDB → AIG → StagedAIG → Partitions → FlattenedScript → GPU kernel
```

[Simulation engine](architecture/simulation-engine.md) walks each stage. For
*why* it is shaped this way, [Decision 0014](architecture/decisions/0014-aig-as-simulation-ir.md)
explains the AIG choice and [Decision 0015](architecture/decisions/0015-boomerang-execution-model.md)
the boomerang execution model.

## The constraint that shapes everything

A GPU block is a fixed budget, and `src/pe.rs` has to fit each partition inside
it:

- at most **8191 unique inputs** and **8191 unique outputs** per partition
  (for SRAMs and DFFs, outputs count every enable and bus pin, and holes mean
  the effective capacity can be as low as 4095);
- at most **4095 intermediate pins alive** at any stage;
- at most **64 SRAM output groups** — that is 8192 / (32 × 4).

When a design doesn't fit you get `single endpoint cannot map`. The answer is
usually `--level-split`, which forces more stages so each one is smaller:

```sh
jacquard sim ... --level-split 30
jacquard sim ... --level-split 20,40
```

This is the first thing most people hit on a large design, and it is a mapping
limit rather than a bug.

## Optional tooling

Each of these is needed by one workflow and nothing else. Editing Rust, C++ or
kernel sources needs none of them: the timing-IR bindings are checked in, and
OpenSTA is only for the timing-correctness corpus.

| Tool | Used for | macOS (Homebrew) | Linux (Debian/Ubuntu) |
|---|---|---|---|
| `flatc` | regenerating timing-IR bindings when editing `crates/timing-ir/schemas/timing_ir.fbs` | `brew install flatbuffers` | `apt install flatbuffers-compiler` |
| `mdbook` | building the docs locally | `brew install mdbook` | `cargo install mdbook` |
| OpenSTA | building vendored `vendor/opensta/` for `opensta-to-ir` and the timing-correctness CI corpus | `brew bundle --file vendor/opensta/Brewfile`, then `scripts/build-opensta.sh` | see `vendor/opensta/Dockerfile.ubuntu22.04`, then `scripts/build-opensta.sh` |

Python tooling (PDK fetchers, harness utilities) belongs in the workspace's `uv`
dev group rather than an ad-hoc pip install: add it under `[dependency-groups]`
in the root `pyproject.toml`, `uv sync --group dev`, and run it with `uv run`.

## Debugging

Jacquard's own tools, each with a page:

- [Signal Tracing](signal-tracing.md) — surface internal nets in the output VCD.
  `netlist-graph` finds the names to trace: `uv run netlist-graph drivers <netlist> <signal>`.
- [Debugging X Values](x-debugging.md) — find *why* a signal went `x`, statically,
  instead of trace-guess-rerun.
- [Bus Transaction Tracing](bus-tracing.md) — decode on-chip bus transfers rather
  than reading raw wires.
- [Timing Violations](timing-violations.md) — GPU-side setup/hold checks.
- [Cosim Perf Report](cosim-perf-report.md) and [GPU Frame Capture](gpu-capture.md)
  — where the time actually goes in a cosim run.

## Docs

The docs are an mdBook, sourced from `docs/`:

```sh
mdbook serve   # http://localhost:3000
```

`SUMMARY.md` is the table of contents, and a page missing from it isn't rendered
at all — which is why `docs/scripts/check_doc_links.py` validates links against
the *rendered* page set rather than against files on disk. Run it before pushing
docs; CI does too.

The published site keeps main's docs at the root and a frozen copy of each
release under `/vX.Y.Z/`, with a picker to move between them. Release notes link
to the pinned copy, so a link in an old release keeps meaning what it meant. See
[Release Process](release-process.md).

## Conventions

- **[Decisions](architecture/decisions/README.md)** record choices worth
  understanding later. A record is immutable and past-tense: when a decision
  changes, a new record supersedes the old rather than rewriting it. A record's
  status is a claim about the code, so check it against the code. Current state
  lives in the [architecture reference](architecture/README.md), not the record.
- **[Plans](plans/README.md)** hold work in progress; deferred work gets a plan
  and an issue rather than being lost.
- **[Handoffs](handoff-discipline.md)** are working memory, not history. One per
  active thread, folded into the decisions or plans and deleted when resolved.
- **[Prose style](prose-style.md)** is the house style for the docs' writing.
- **[Release Process](release-process.md)** covers cutting a release, the RC-first
  flow, and what's automated.
- **Landing changes.** `main` is protected: PRs land through the merge queue,
  rebase-only, so history stays linear. A CI compile job that dies with a bare
  "compilation terminated" is a runner running out of memory on mt-kahypar's
  `-O3` C++, not a real error. Rerun it with `gh run rerun --failed`.

The through-line: a sentence that says how the tool behaves is a verifiable
claim. That applies to docs, `--help` text, and a decision's status alike; check it
against the code before writing it.

## Plan first, then code

Some changes start with a plan PR, and the code follows in a separate PR. That
applies to a change that:

- introduces new functionality or changes the architecture;
- adds a dependency;
- changes a public API or a stable contract, such as the `--timing-report` JSON
  schema or the timing IR;
- touches more than one subsystem.

Bug fixes, and refactors contained in one module, go straight to a code PR.

The plan PR adds a plan under [`docs/plans/`](plans/README.md). When the plan makes
a choice worth explaining later, it also adds a
[decision record](architecture/decisions/README.md) with status **Proposed**.

Some plans can't be judged without trying something first: kernel performance,
partition limits, whether a dependency builds where we need it. Run a spike, and
put its results in the plan PR as a spike doc under
`docs/architecture/decisions/spikes/`. Share the spike's code too when you can,
either in a directory next to the spike doc, as `spikes/rust-wasmtime-yosys/`
does, or as a link to a branch. Spike code is reference material for reviewers.
It doesn't go into `src/`.

We recommend getting the plan approved before you write the code, to save wasted
effort. A plan that changes direction in review costs an edit. A code PR that
changes direction costs the work.

The code PR links its plan. Implementation always departs from a plan somewhere,
so record where it did in the plan itself, in the same PR, and update the plan's
status. That doesn't need another plan review unless the approach itself
changed.
