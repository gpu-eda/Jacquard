# Timing correctness

*Reference — the current design as it stands in the code. The why lives in the
decision records linked from each section; the not-yet-built work is under
[Implementation status](#implementation-status). Present tense means "true
today"; if a claim here is stale, the code moved and this doc didn't.*

Jacquard's timing story has two halves. Getting a number is the [simulation
engine](simulation-engine.md)'s job: it reports a violation when a flop with a
failing path captures a new value that could have come down that path
([Decision 0033](decisions/0033-value-check-for-timing-reports.md), `src/path_timing/value_check.rs`). Trusting that number is this doc's job — where the delays come from, how they're validated, and what
they mean. Static timing analysis (STA) is a solved problem; Jacquard doesn't
re-solve it. It treats an existing STA tool as ground truth and builds a
narrow, auditable pipe from that tool's output into a run. The accuracy
tolerances and validation requirements this pipe must meet are the
[Timing Correctness Requirements](../timing-correctness.md) contract.

## OpenSTA as the oracle and the only STA path

**OpenSTA** is both jobs at once: the tool Jacquard's own numbers are checked
against, and the only static timing analyzer Jacquard talks to at all. An
earlier plan paired OpenSTA with an in-process reference engine (OpenTimer),
so a divergence between Jacquard and OpenSTA could be triangulated against a
third source; a spike found OpenTimer's input pipeline unfit for
OpenROAD-flow output, and that plan is superseded. Where Jacquard's results
disagree with OpenSTA's past a declared tolerance, Jacquard is wrong until
proven otherwise — the divergence gets fixed, justified in writing, or filed
as a bug. [Decision 0001](decisions/0001-opensta-as-oracle.md).

OpenSTA is GPL-3.0; Jacquard is permissively licensed, so nothing links it.
Every call to OpenSTA crosses a subprocess boundary, driven by
**`opensta-to-ir`**, a standalone preprocessing tool that also owns the
Liberty/Verilog/SDF/SPEF/SDC parsing on OpenSTA's side. `opensta-to-ir` may
be invoked ahead of time to produce a `.jtir` file, or subprocessed live by
`--sdf <path>` in `sim`, `cosim` and `dump-paths` — both are permitted in the shipped runtime, as
long as OpenSTA itself is discovered on `PATH` rather than bundled into a
Jacquard release artefact. [Decision 0006](decisions/0006-sdf-preprocessing-model.md).

OpenSTA is vendored as a git submodule at `vendor/opensta/`, pinned to a
specific revision for CI reproducibility, but never built as part of
Jacquard — subprocess calls use whatever OpenSTA binary the environment
provides. The submodule's real payload is its test corpus. A small, curated
**primary regression corpus** (`tests/timing_ir/corpus/`) runs on every CI
job; a much larger **stress corpus**, referenced by manifest into the
submodule rather than duplicated, runs nightly to catch parser crashes and
malformed IR on dialects Jacquard doesn't otherwise see. As shipped, the
primary corpus holds one entry (`aigpdk_dff_chain`); SKY130/NVDLA/MCU-SoC
entries are pending on a CI SKY130-Liberty install strategy, and the stress
corpus's manifest is still empty. [Decision 0005](decisions/0005-opensta-vendoring-and-corpus.md).

## The timing IR

Everything OpenSTA computes for a design reaches Jacquard through one
channel: the **timing IR**, a schema-versioned FlatBuffers format with a JSON
sidecar for CI diffs and human inspection. `opensta-to-ir` is the producer;
`StaticTiming::from_ir` in `src/path_timing.rs` is the consumer. It uses the cell
arcs, wire delays, clock arrivals and setup/hold times. The IR is
multi-corner natively — values are min/typ/max across a declared PVT corner
set, selectable at sim time via `--corner` — and every arc carries
provenance (`asserted` from the input file, `computed` by OpenSTA, or
`defaulted`). Unrecognised vendor annotations pass through as typed
`VendorExtension` blobs rather than being silently dropped. The IR's scope is
deliberately narrow: per-design timing annotation only, never a netlist
representation, a timing graph, or cell characterization.
[Decision 0002](decisions/0002-timing-ir.md).

Per-cell-*type* characterization — setup/hold, clock-to-Q, the numbers that
don't vary by instance — is a different axis. It comes from the
library's generated **cell-model IR** descriptor, which also carries each
cell's logic and sequential classification, with the simulation corner picked
explicitly via `--corner` rather than read from the netlist or SDF. The bundled
PDKs ship descriptors built in; `--cell-descriptor` supplies one for another
library. `--liberty` overrides the descriptor's timing with a `.lib` file read
at run time. Cells that the file lacks keep the descriptor's, with a warning
(`liberty_parser::resolve_timing_library`).
[Decision 0019](decisions/0019-cell-model-ir.md),
[Decision 0040](decisions/0040-a-given-liberty-file-comes-first.md).

`--corner` picks the corner of both. A cell that the timing file lacks takes the library's corner of the same name, or the
library's default with a warning. `sim`, `cosim` and `dump-paths` share one set of timing options (`TimingOptions` in
`src/sim/setup.rs`), and `settle_timing` in the same file turns them into delays and clocks.
[Decision 0038](decisions/0038-one-meaning-for-each-timing-option.md).

## From SDF to a running gate

The hand-rolled `src/sdf_parser.rs` is gone. Every path that once consumed
SDF directly now consumes timing IR instead, which is what makes OpenSTA a
**required runtime dependency** for any timing-aware flow, not just a CI
concern: `jacquard`'s `--sdf <path>` and the standalone `opensta-to-ir` tool
both subprocess OpenSTA to produce the IR that `src/path_timing.rs` then loads.

OpenSTA's own `read_verilog` accepts only structural Verilog — cell
instantiations and bare-net assigns, no RTL operators or bit-selects. Some
flows wrap a clean post-P&R netlist in a thin RTL shim (an active-low OEB
patch, for instance), which OpenSTA's reader rejects outright.
`opensta-to-ir` filters each `--verilog` input at invocation time, extracting
just the `module <top> … endmodule` block before handing it to OpenSTA, so
wrapper modules are simply never seen. What `opensta-to-ir` cannot check is
whether the Verilog handed to it is the *right stage* for a given SDF — a
pre-P&R synthesis netlist looks structurally identical to the post-P&R body
but is missing the hundreds of thousands of P&R-inserted cells the SDF
actually references, and OpenSTA quietly drops SDF entries whose endpoints
aren't in the loaded design. Picking the right netlist stays the caller's
job. [Decision 0009](decisions/0009-opensta-verilog-reader-inputs.md).

Once the IR is loaded, `src/path_timing.rs` computes the earliest and latest
arrival at every pin, for rising and falling changes separately, and the slack of
every flop. It works on the netlist rather
than the AIG, because the AIG merges buffers and inverters into the gates they
drive. That would lose which branch a hold buffer is on. The kernel gets only two
bit masks per state word: the flops that fail setup, and those that fail hold. It
reports one when its value changes.
[Decision 0031](decisions/0031-arrival-times-computed-once.md),
[Decision 0032](decisions/0032-rise-and-fall-times.md).

The IR records the inputs it was converted from. `opensta-to-ir --refresh` uses that
to convert an out-of-date file again. `sim` and `cosim` only warn, because a refresh
needs OpenSTA.

[`../timing-simulation.md`](../timing-simulation.md) has the formulas, what the model
leaves out, and a comparison with OpenSTA on two designs.

## Structured output

Getting a timing number out of a run used to mean grepping stderr for a
state-word index. Symbolic violation messages now name the hierarchical
signal directly (`top/cpu/regs[7][bit 22]`); `--timing-report <path.json>`
emits a schema-versioned, end-of-run document with per-DFF worst arrival and
slack, a per-cycle violation list, and top-N worst-slack rankings even where
no violation occurred; `--timing-summary` is the fast human-readable
counterpart for scripts and quick inspection. All three ship for every `sim`
backend, and the last two need a source of delays. [Decision 0008](decisions/0008-structured-timing-output.md).

## Constraints

- **OpenSTA is the only STA path.** There is no in-process reference engine;
  a run that needs timing data needs an OpenSTA-produced (or pre-converted)
  IR. [Decision 0001](decisions/0001-opensta-as-oracle.md).
- **The Verilog fed to `opensta-to-ir` must be the post-P&R structural
  body**, matching what the SDF was generated against. `opensta-to-ir`
  strips RTL wrapper modules automatically; it cannot detect a
  wrong-design-stage substitution, since a synthesis netlist and a P&R
  netlist can share a module name while differing by orders of magnitude in
  cell count. [Decision 0009](decisions/0009-opensta-verilog-reader-inputs.md).
- **The timing model is conservative, with one exception.** Slack is the same as
  OpenSTA's or lower, and CI checks this on the MCU SoC. The exception is `sim`
  with paths between different clock edges, such as rising to falling: they get a
  whole clock period, so setup violations on them are missed. `cosim` gives them the
  right time. See [`../timing-simulation.md`](../timing-simulation.md).
- **Only paths between related clocks are checked.** Clocks are related if one is derived from the
  other, or both from a third. [Decision 0036](decisions/0036-slack-per-clock-pair.md).
- **Synchronous, edge-triggered logic only**, inherited from the
  [simulation engine](simulation-engine.md#constraints) — there's no timing
  model for a level-sensitive latch or asynchronous sequential feedback to
  annotate in the first place.
- **No linking of GPL code, ever**, and no bundling of OpenSTA in a Jacquard
  release artefact. Subprocess invocation of a user-installed OpenSTA is the
  only sanctioned integration path. [Decision 0006](decisions/0006-sdf-preprocessing-model.md).

## Implementation status

Built and in use: OpenSTA as the sole out-of-process STA oracle; the
FlatBuffers + JSON timing IR with multi-corner support and provenance
tagging; the `opensta-to-ir` subprocess path (both pre-converted `--timing-ir`
and live `--sdf`); the structural-Verilog wrapper filter; arrival times
and slack per flop on the host; setup/hold violation reports from every `sim`
backend; and the
structured output surface (symbolic violations, `--timing-report`,
`--timing-summary`, worst-slack ranking) for the same backends.
Pillar B (clock-tree skew via a `ClockArrival` IR table, at both ends of a path)
and wire delay per receiver, which is half of Pillar C Tier 1, have also landed.

Decided but not yet built:

- **Native Rust SDF→IR converter** (Phase 3), which would remove the
  OpenSTA subprocess from the shipped runtime entirely. No longer
  release-gating; deferred indefinitely until bandwidth or commercial demand
  reopens it. [Decision 0006](decisions/0006-sdf-preprocessing-model.md).
- **Slack between different clocks in `cosim`** ([#247](https://github.com/gpu-eda/Jacquard/issues/247)).
  [Decision 0036](decisions/0036-slack-per-clock-pair.md).
- **The cell-model IR follow-ups** (Decision 0019). The descriptor path is
  built; the remaining literal and per-PDK code paths are
  [#246](https://github.com/gpu-eda/Jacquard/issues/246).
  [Decision 0019](decisions/0019-cell-model-ir.md).
- **The timing-model fidelity roadmap** (Decision 0007) — Accepted, partly
  built. Pillar B and Pillar C Tier 1 have landed. Still open: Pillar A (dynamic per-gate delay, δ(T), gated on per-cell
  SPICE characterisation and explicitly scheduled after Pillars B and C),
  and Pillar C Tiers 2–3 (inter-partition wire delay, NoC-aware partitioning
  hints). Sequencing is in the decision.
- **Decision 0008's optional outputs** — arrival histograms, an
  OpenSTA-critical-path cross-reference, and DFF path-back-trace. Scheduled
  per user demand once the required items above see use.

## Decisions behind this

- [Decision 0001](decisions/0001-opensta-as-oracle.md) — OpenSTA as the
  timing-correctness oracle and the sole STA path; the in-process
  alternative (OpenTimer) was superseded by a spike.
- [Decision 0002](decisions/0002-timing-ir.md) — the timing IR: FlatBuffers
  + JSON, multi-corner, provenance-tagged, per-design annotation only.
- [Decision 0005](decisions/0005-opensta-vendoring-and-corpus.md) — OpenSTA
  vendored as a pinned submodule; primary vs. stress test corpus split.
- [Decision 0006](decisions/0006-sdf-preprocessing-model.md) — the SDF
  preprocessing model: deleting the hand-rolled parser, `opensta-to-ir` as
  the subprocess bridge, and the (now relaxed) rules on runtime subprocess
  invocation.
- [Decision 0008](decisions/0008-structured-timing-output.md) — structured
  timing output as a first-class deliverable: symbolic violations,
  `--timing-report`, `--timing-summary`, worst-slack ranking.
- [Decision 0009](decisions/0009-opensta-verilog-reader-inputs.md) —
  OpenSTA's structural-only Verilog reader, and where the wrapper-stripping
  and design-stage responsibilities sit.
- [Decision 0019](decisions/0019-cell-model-ir.md) — Accepted (partial): a
  generated cell-model IR unifying per-cell-type logic, classification, and L4
  timing characterization, replacing the runtime Liberty parse.
- [Decision 0031](decisions/0031-arrival-times-computed-once.md) — arrival times
  are computed once on the host, and the kernel reports when a failing flop's
  value changes.
- [Decision 0032](decisions/0032-rise-and-fall-times.md) — rising and falling
  changes have separate arrival times, and an IR file records how it was made.
- [Decision 0007](decisions/0007-timing-model-fidelity-roadmap.md) —
  Accepted (partial): the three-pillar roadmap (dynamic delay, clock-tree skew, wire
  delay at scale) for closing the accuracy gap with an event-driven
  reference simulator.
