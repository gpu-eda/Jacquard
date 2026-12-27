# Decision 0023 — Single-source GPU peripherals in a portable C++ header

**Status:** Accepted (partial)

**Current architecture:** [Cosim runtime](../cosim-runtime.md).

**Relates to:** [Decision 0017](0017-cosim-execution-model.md) (the three-tier
peripheral model; this record chooses how its Tier 3 is reached), [Decision 0013](0013-plural-peripheral-configs.md)
(the peripheral contract), issue [#243](https://github.com/gpu-eda/Jacquard/issues/243)
(the QSPI flash model written three times), and the
[small-design cosim throughput plan](../../plans/small-design-cosim-throughput.md)
(Phase 3), and [Decision 0026](0026-metal-cosim-dependent-dispatches.md) (the merged
small-kernel dispatch, which calls peripherals as functions).

## Implementation status

Accepted 2026-12-27. The QSPI memory model has one source,
`csrc/peripherals/qspi_memory.h`
([#265](https://github.com/gpu-eda/Jacquard/pull/265)). UART decode and bus trace
are still written once per substrate.

## Context

Each GPU peripheral was written by hand once per substrate. The QSPI flash model
had three copies: `flash_process_byte` and its callers in `csrc/kernel_v1.metal`,
the same functions in `csrc/kernel_v1_impl.cuh` for CUDA and HIP, and the host
C++ `SpiFlashModel` in `csrc/spiflash_model.cc` behind `CppSpiFlash`. Bug #222
(QPI entry gated on `writable`) was present identically in all three, so the
cross-backend equivalence check, which compares the copies against each other,
couldn't see it. UART decode and bus trace had the same per-substrate shape. The
`#[repr(C)]` state structs in `src/sim/cosim/mod.rs` were kept in step with the
kernels by hand, with size `static_assert`s on the CUDA side and "must match"
comments elsewhere.

Decision 0017 put the fix at Tier 3: a peripheral written once, in a
restricted-Rust subset or a small peripheral-FSM IR, compiled to the CPU and every
GPU backend. It was scheduled as later, demand-driven work.

Two things changed the priority. First, the copies kept costing real bugs (#222,
then the plural-memory work in #159 needing the same edits three times). Second,
Decision 0026 merges Metal cosim's small kernels into one dispatch per edge, which
calls the peripherals as functions one after another. A peripheral then has
to be a device function that the hand-written MSL and CUDA/HIP kernels can call,
not a kernel of its own. That requirement rules out any tool whose output is only
standalone kernels.

## Options surveyed (December 2026)

- **A portable C++ header with a macro layer.** MSL is a C++14 dialect, CUDA and
  HIP already share `kernel_v1_impl.cuh`, and the flash model's host copy is
  already C++. One header can be included by all three compilers. It meets every
  requirement today and is inlinable by construction.
- **Slang.** Emits readable CUDA, MSL and C++ source and is well maintained, but
  has no HIP target, its Metal target was marked experimental, and whether a
  non-entry-point function is emitted with a stable name and raw-pointer
  parameters was unconfirmed.
- **CubeCL.** The strongest Rust-native multi-target option, covering CUDA, HIP,
  Metal and CPU, but it is a runtime that compiles and launches whole kernels and
  owns dispatch. Extracting one device function from it is unsupported.
- **rust-gpu, Rust-CUDA, cuda-oxide.** rust-gpu targets SPIR-V and reaches Metal
  only through a whole-module translation; the other two target NVIDIA only. None
  covers all four substrates or emits inlinable functions.
- **naga/WGSL, Mojo, AdaptiveCpp.** Each misses targets or emits compiled
  binaries rather than source.

## Decision

Each GPU peripheral's state machine lives in one portable C++ header under
`csrc/peripherals/`. The Metal kernel, the shared CUDA/HIP `kernel_v1_impl.cuh`,
and a host C++ translation unit all include it, and Rust reaches the host build
over FFI as `CppSpiFlash` does today.

The header follows these rules:

- **Address spaces through macros.** `JQ_DEVICE` expands to `device` on Metal and
  to nothing elsewhere, and `JQ_CONSTANT` likewise. Functions take explicit
  pointers to the state buffer, the peripheral's state struct, and its params.
- **A restricted subset.** No recursion, function pointers, exceptions, heap, or
  standard library beyond fixed-width integer types. Shared structs use only
  fixed-width integers, so their layout is the same on every compiler.
- **Layout checked on both sides.** The header carries `static_assert`s on
  `sizeof` and field offsets for every shared struct, and the Rust mirrors carry
  matching `const` assertions. This replaces the hand-synced comments.
- **Kernels stay thin.** A per-backend kernel or call site only binds buffers and
  thread indices and calls the header's step function. The merged Metal kernel of
  Decision 0026 calls the same functions.

Decision 0017's Tier 3 is reached by generating this header later, from a
restricted-Rust definition, if hand-written C++ becomes the bottleneck. The
header is that generator's output format, so nothing built now is discarded.

## Consequences

- **One edit per fix.** The flash, UART and bus-trace state machines each exist
  once, and #243 closes.
- **The CPU reference is no longer independent.** Decision 0017 named the CPU
  `PeripheralModel` as the semantic ground truth. With one source, all substrates
  share any bug, which #222 showed was already true in practice. Ground truth
  moves to a separate check: a differential test that drives the shared model and
  an independently written protocol-level reference with the same randomized
  command and pin streams, plus protocol-level golden tests.
- **Rust-only peripherals become C++.** A peripheral whose CPU model is Rust today,
  such as the UART decoder, gets its state machine rewritten in the header, with
  the Rust `PeripheralModel` becoming a thin FFI wrapper.
- **Metal compilation gains an include path.** The `.metal` build must accept
  `#include` of the shared header.
- **Not adopted for the simulation kernel.** This covers peripherals only. The
  boomerang kernels keep their per-backend sources, as Decision 0017 recorded.

## Alternatives rejected

- **Slang**, for the missing HIP target and the unconfirmed inlining. A half-day
  spike could reopen it if a third-party peripheral language becomes wanted.
- **CubeCL**, because it would own dispatch, which conflicts with the
  hand-written kernels and with the merged Metal kernel.
- **A Rust front end first.** It delays the fix behind a compiler project, and
  the header it would emit is the same artefact this decision builds now.
- **Keeping the copies and adding only a differential test** (#243 option 3). It
  catches drift but not shared bugs, and it leaves the merged Metal kernel
  without shared peripherals to call.
