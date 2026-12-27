// SPDX-License-Identifier: Apache-2.0
//
// Portability layer for single-source GPU peripherals (Decision 0023).
//
// A peripheral header under csrc/peripherals/ is included by three compilers:
// the Metal shader compiler (kernel_v1.metal), nvcc/hipcc (kernel_v1_impl.cuh),
// and the host C++ compiler (spiflash_model.cc and friends). This file maps the
// few things that differ between them onto macros:
//
//   JQ_DEVICE    pointer into a GPU buffer (Metal `device`, empty elsewhere)
//   JQ_CONSTANT  pointer into a read-only params buffer (Metal `constant`)
//   JQ_THREAD    pointer to a function-local value (Metal `thread`)
//   JQ_FN        qualifiers for a header function
//   JQ_OFFSETOF  offsetof usable in a static_assert on every compiler
//
// Peripheral headers keep to a restricted subset: no recursion, function
// pointers, exceptions, heap or standard library beyond the fixed-width
// integer types, and shared structs built only from fixed-width integers.

#ifndef JQ_PERIPHERALS_PORTABLE_H
#define JQ_PERIPHERALS_PORTABLE_H

#if defined(__METAL_VERSION__)

#include <metal_stdlib>

#define JQ_DEVICE device
#define JQ_CONSTANT constant
#define JQ_THREAD thread
#define JQ_FN inline
#define JQ_OFFSETOF(type, field) __builtin_offsetof(type, field)

#elif defined(__CUDACC__) || defined(__HIPCC__) || defined(__HIP__)

#include <stddef.h>
#include <stdint.h>

#define JQ_DEVICE
#define JQ_CONSTANT
#define JQ_THREAD
#define JQ_FN __device__ __forceinline__
#define JQ_OFFSETOF(type, field) offsetof(type, field)

#else

#include <stddef.h>
#include <stdint.h>

#define JQ_DEVICE
#define JQ_CONSTANT
#define JQ_THREAD
#define JQ_FN static inline
#define JQ_OFFSETOF(type, field) offsetof(type, field)

#endif

// Read bit `pos` of a state slot.
JQ_FN uint32_t jq_read_bit(JQ_DEVICE const uint32_t* slot, uint32_t pos) {
    return (slot[pos >> 5] >> (pos & 31u)) & 1u;
}

#endif // JQ_PERIPHERALS_PORTABLE_H
