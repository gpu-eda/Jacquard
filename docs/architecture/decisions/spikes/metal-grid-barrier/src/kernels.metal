#include <metal_stdlib>
using namespace metal;

// ---------------------------------------------------------------------------
// Part 1: trivial dependent dispatch. Thread 0 of each threadgroup does a
// non-atomic read-modify-write of its own counter, so a lost ordering between
// two dispatches shows up as a final count below the dispatch count.
// ---------------------------------------------------------------------------
kernel void inc(device uint *counters [[buffer(0)]],
                uint tg [[threadgroup_position_in_grid]],
                uint lid [[thread_position_in_threadgroup]]) {
    if (lid == 0) {
        counters[tg] = counters[tg] + 1;
    }
}

// ---------------------------------------------------------------------------
// Part 2: persistent kernel with a software grid barrier.
//
// Metal Shading Language atomics accept only memory_order_relaxed. MSL 3.2
// adds atomic_thread_fence(flags, memory_order_seq_cst, thread_scope_device)
// and the coherent(device) buffer qualifier; slot modes 2-4 exercise those.
// ---------------------------------------------------------------------------
struct GridParams {
    uint iters;      // K
    uint spin_limit; // max polls per barrier wait before giving up
    uint mode;       // 0 = monotonic counter, 1 = sense-reversing count+gen
    uint slot_mode;  // how the per-iteration payload is published; see SLOT_*
    uint layout;     // see LAYOUT_*
};

#define SLOT_PLAIN 0          // plain device stores/loads
#define SLOT_ATOMIC 1         // relaxed atomic store/load per word
#define SLOT_COHERENT_FENCE 2 // coherent(device) stores/loads + seq_cst device fence
#define SLOT_COHERENT 3       // coherent(device) stores/loads, no extra fence
#define SLOT_PLAIN_FENCE 4    // plain stores/loads + seq_cst device fence

#define TG_THREADS 256

#define LAYOUT_BLOCK 0  // 256 words per TG, every thread writes one
#define LAYOUT_PACKED 1 // 1 word per TG, adjacent TGs share cache lines
#define LAYOUT_NONE 2   // no payload: barrier cost only

// bar[0] = arrival count, bar[1] = generation (mode 1); bar[0] only (mode 0)
// status[0] = timeout flag (set by any TG that gave up)
// status[1] = first iteration at which a timeout happened
// fails[tg] = number of payload reads in that TG that saw a wrong value

static inline void device_fence(constant GridParams &p) {
    if (p.slot_mode == SLOT_COHERENT_FENCE || p.slot_mode == SLOT_PLAIN_FENCE) {
        atomic_thread_fence(mem_flags::mem_device, memory_order_seq_cst,
                            thread_scope_device);
    }
}

static inline bool spin_bail(thread uint &spins, constant GridParams &p,
                             device atomic_uint *status) {
    // Give up after spin_limit polls, or early once another TG has given up,
    // so a non-resident TG can never hang the GPU.
    return ++spins > p.spin_limit ||
           ((spins & 1023u) == 0 &&
            atomic_load_explicit(&status[0], memory_order_relaxed) != 0);
}

static inline bool grid_barrier(device atomic_uint *bar,
                                device atomic_uint *status,
                                constant GridParams &p,
                                uint ntg, uint lid, uint it,
                                threadgroup uint *tg_flag) {
    // Every thread orders its own payload stores before the arrival.
    device_fence(p);
    threadgroup_barrier(mem_flags::mem_device);
    if (lid == 0) {
        bool ok = true;
        uint spins = 0;
        if (p.mode == 0) {
            // Monotonic counter: never reset, round `it` completes at it*ntg.
            atomic_fetch_add_explicit(&bar[0], 1u, memory_order_relaxed);
            uint target = it * ntg;
            while (atomic_load_explicit(&bar[0], memory_order_relaxed) < target) {
                if (spin_bail(spins, p, status)) { ok = false; break; }
            }
        } else {
            // Sense-reversing: last arriver resets count and bumps generation.
            uint gen = atomic_load_explicit(&bar[1], memory_order_relaxed);
            uint arrived = atomic_fetch_add_explicit(&bar[0], 1u, memory_order_relaxed);
            if (arrived == ntg - 1) {
                atomic_store_explicit(&bar[0], 0u, memory_order_relaxed);
                atomic_fetch_add_explicit(&bar[1], 1u, memory_order_relaxed);
            } else {
                while (atomic_load_explicit(&bar[1], memory_order_relaxed) == gen) {
                    if (spin_bail(spins, p, status)) { ok = false; break; }
                }
            }
        }
        if (!ok) {
            atomic_store_explicit(&status[0], 1u, memory_order_relaxed);
            atomic_fetch_min_explicit(&status[1], it, memory_order_relaxed);
        }
        *tg_flag = atomic_load_explicit(&status[0], memory_order_relaxed);
    }
    threadgroup_barrier(mem_flags::mem_device | mem_flags::mem_threadgroup);
    device_fence(p);
    return *tg_flag == 0;
}

static inline void slot_store(constant GridParams &p, uint idx, uint v,
                              device atomic_uint *aslots, device uint *pslots,
                              coherent(device) device uint *cslots) {
    switch (p.slot_mode) {
    case SLOT_ATOMIC: atomic_store_explicit(&aslots[idx], v, memory_order_relaxed); break;
    case SLOT_COHERENT_FENCE:
    case SLOT_COHERENT: cslots[idx] = v; break;
    default: pslots[idx] = v; break;
    }
}

static inline uint slot_load(constant GridParams &p, uint idx,
                             device atomic_uint *aslots, device uint *pslots,
                             coherent(device) device uint *cslots) {
    switch (p.slot_mode) {
    case SLOT_ATOMIC: return atomic_load_explicit(&aslots[idx], memory_order_relaxed);
    case SLOT_COHERENT_FENCE:
    case SLOT_COHERENT: return cslots[idx];
    default: return pslots[idx];
    }
}

// LAYOUT_BLOCK: each TG owns a block of TG_THREADS payload words. Every
// iteration, every thread writes the iteration number to its word, crosses the
// grid barrier, then reads (a) the same word in the next TG's block and (b) for
// lid < ntg, word 0 of TG lid's block.
// LAYOUT_PACKED: thread 0 of each TG writes word `tg`; after the barrier,
// threads lid < ntg read word `lid`. All TGs' words share cache lines.
// Each read must be `it` or `it + 1`: no TG can get two rounds ahead without
// passing a barrier this TG hasn't reached.
kernel void grid_loop(device atomic_uint *bar [[buffer(0)]],
                      device atomic_uint *status [[buffer(1)]],
                      device atomic_uint *aslots [[buffer(2)]],
                      device uint *fails [[buffer(3)]],
                      constant GridParams &p [[buffer(4)]],
                      device uint *pslots [[buffer(5)]],
                      device uint *done_iters [[buffer(6)]],
                      coherent(device) device uint *cslots [[buffer(7)]],
                      uint tg [[threadgroup_position_in_grid]],
                      uint ntg [[threadgroups_per_grid]],
                      uint lid [[thread_position_in_threadgroup]]) {
    threadgroup uint tg_flag;
    threadgroup atomic_uint tg_fail;
    if (lid == 0) { atomic_store_explicit(&tg_fail, 0u, memory_order_relaxed); }
    threadgroup_barrier(mem_flags::mem_threadgroup);
    uint next = (tg + 1) % ntg;
    uint it = 1;
    for (; it <= p.iters; ++it) {
        if (p.layout == LAYOUT_BLOCK) {
            slot_store(p, tg * TG_THREADS + lid, it, aslots, pslots, cslots);
        } else if (p.layout == LAYOUT_PACKED && lid == 0) {
            slot_store(p, tg, it, aslots, pslots, cslots);
        }
        if (!grid_barrier(bar, status, p, ntg, lid, it, &tg_flag)) { break; }
        uint bad = 0;
        if (p.layout == LAYOUT_BLOCK) {
            uint v = slot_load(p, next * TG_THREADS + lid, aslots, pslots, cslots);
            bad += (v < it || v > it + 1);
        }
        if (p.layout != LAYOUT_NONE) {
            uint stride = p.layout == LAYOUT_BLOCK ? TG_THREADS : 1;
            for (uint j = lid; j < ntg; j += TG_THREADS) {
                uint w = slot_load(p, j * stride, aslots, pslots, cslots);
                bad += (w < it || w > it + 1);
            }
        }
        if (bad) {
            atomic_fetch_add_explicit(&tg_fail, bad, memory_order_relaxed);
        }
    }
    threadgroup_barrier(mem_flags::mem_threadgroup);
    if (lid == 0) {
        fails[tg] = atomic_load_explicit(&tg_fail, memory_order_relaxed);
        done_iters[tg] = it - 1;
    }
}

// ---------------------------------------------------------------------------
// Part 3: one threadgroup looping on threadgroup_barrier only. Each iteration
// reads a neighbour's threadgroup slot and writes its own, so the barrier
// carries a real dependency.
// ---------------------------------------------------------------------------
kernel void tg_loop(device uint *out [[buffer(0)]],
                    constant uint &iters [[buffer(1)]],
                    uint lid [[thread_position_in_threadgroup]],
                    uint nthreads [[threads_per_threadgroup]]) {
    threadgroup uint buf[1024];
    buf[lid] = lid;
    threadgroup_barrier(mem_flags::mem_threadgroup);
    uint acc = 0;
    for (uint i = 0; i < iters; ++i) {
        uint v = buf[(lid + 1) % nthreads];
        threadgroup_barrier(mem_flags::mem_threadgroup);
        buf[lid] = v + 1;
        acc += v;
        threadgroup_barrier(mem_flags::mem_threadgroup);
    }
    out[lid] = acc + buf[lid];
}

// Same loop with the scratch array in device memory and mem_device barriers:
// what a single-threadgroup persistent Jacquard kernel would do with state
// that lives in a device buffer. `scratch` needs nthreads words.
kernel void tg_loop_dev(device uint *out [[buffer(0)]],
                        constant uint &iters [[buffer(1)]],
                        device uint *scratch [[buffer(2)]],
                        uint lid [[thread_position_in_threadgroup]],
                        uint nthreads [[threads_per_threadgroup]]) {
    scratch[lid] = lid;
    threadgroup_barrier(mem_flags::mem_device);
    uint acc = 0;
    for (uint i = 0; i < iters; ++i) {
        uint v = scratch[(lid + 1) % nthreads];
        threadgroup_barrier(mem_flags::mem_device);
        scratch[lid] = v + 1;
        acc += v;
        threadgroup_barrier(mem_flags::mem_device);
    }
    out[lid] = acc + scratch[lid];
}

// Same loop with the barriers removed: isolates barrier cost from loop cost.
// The result is racy and only used for timing.
kernel void tg_loop_nobarrier(device uint *out [[buffer(0)]],
                              constant uint &iters [[buffer(1)]],
                              uint lid [[thread_position_in_threadgroup]],
                              uint nthreads [[threads_per_threadgroup]]) {
    threadgroup uint buf[1024];
    buf[lid] = lid;
    threadgroup_barrier(mem_flags::mem_threadgroup);
    uint acc = 0;
    for (uint i = 0; i < iters; ++i) {
        uint v = buf[(lid + 1) % nthreads];
        buf[lid] = v + 1;
        acc += v;
    }
    out[lid] = acc + buf[lid];
}

// ---------------------------------------------------------------------------
// Part 2b: the first version of the persistent kernel, kept verbatim because
// its plain-store variant reproduces stale cross-threadgroup reads that the
// refactored grid_loop does not. Params: GridParams with slot_mode as a
// boolean "use atomics" flag; layout is ignored (packed, lid 0 writes).
// ---------------------------------------------------------------------------
static inline bool grid_barrier_v0(device atomic_uint *bar,
                                   device atomic_uint *status,
                                   constant GridParams &p,
                                   uint ntg, uint lid, uint it,
                                   threadgroup uint *tg_flag) {
    threadgroup_barrier(mem_flags::mem_device);
    if (lid == 0) {
        bool ok = true;
        atomic_fetch_add_explicit(&bar[0], 1u, memory_order_relaxed);
        uint target = it * ntg;
        uint spins = 0;
        while (atomic_load_explicit(&bar[0], memory_order_relaxed) < target) {
            if (++spins > p.spin_limit ||
                ((spins & 1023u) == 0 &&
                 atomic_load_explicit(&status[0], memory_order_relaxed))) {
                ok = false; break;
            }
        }
        if (!ok) {
            atomic_store_explicit(&status[0], 1u, memory_order_relaxed);
            atomic_fetch_min_explicit(&status[1], it, memory_order_relaxed);
        }
        *tg_flag = atomic_load_explicit(&status[0], memory_order_relaxed);
    }
    threadgroup_barrier(mem_flags::mem_device | mem_flags::mem_threadgroup);
    return *tg_flag == 0;
}

kernel void grid_loop_v0(device atomic_uint *bar [[buffer(0)]],
                         device atomic_uint *status [[buffer(1)]],
                         device atomic_uint *aslots [[buffer(2)]],
                         device uint *fails [[buffer(3)]],
                         constant GridParams &p [[buffer(4)]],
                         device uint *pslots [[buffer(5)]],
                         device uint *done_iters [[buffer(6)]],
                         uint tg [[threadgroup_position_in_grid]],
                         uint ntg [[threadgroups_per_grid]],
                         uint lid [[thread_position_in_threadgroup]]) {
    threadgroup uint tg_flag;
    threadgroup uint tg_fail;
    if (lid == 0) { tg_fail = 0; }
    uint it = 1;
    for (; it <= p.iters; ++it) {
        if (lid == 0) {
            if (p.slot_mode) {
                atomic_store_explicit(&aslots[tg], it, memory_order_relaxed);
            } else {
                pslots[tg] = it;
            }
        }
        if (!grid_barrier_v0(bar, status, p, ntg, lid, it, &tg_flag)) { break; }
        uint local_fail = 0;
        for (uint j = lid; j < ntg; j += 256) {
            uint v = p.slot_mode
                ? atomic_load_explicit(&aslots[j], memory_order_relaxed)
                : pslots[j];
            if (v < it || v > it + 1) { local_fail = 1; }
        }
        if (local_fail) {
            atomic_fetch_add_explicit((threadgroup atomic_uint *)&tg_fail, 1u,
                                      memory_order_relaxed);
        }
    }
    threadgroup_barrier(mem_flags::mem_threadgroup);
    if (lid == 0) {
        fails[tg] = tg_fail;
        done_iters[tg] = it - 1;
    }
}

// Two one-change variants of grid_loop_v0, to find which change in grid_loop
// makes plain-store reads come back fresh:
// grid_loop_v0_fence adds an atomic_thread_fence that never runs unless
// slot_mode == 2; grid_loop_v0_coherent declares pslots coherent(device).
kernel void grid_loop_v0_fence(device atomic_uint *bar [[buffer(0)]],
                         device atomic_uint *status [[buffer(1)]],
                         device atomic_uint *aslots [[buffer(2)]],
                         device uint *fails [[buffer(3)]],
                         constant GridParams &p [[buffer(4)]],
                         device uint *pslots [[buffer(5)]],
                         device uint *done_iters [[buffer(6)]],
                         uint tg [[threadgroup_position_in_grid]],
                         uint ntg [[threadgroups_per_grid]],
                         uint lid [[thread_position_in_threadgroup]]) {
    threadgroup uint tg_flag;
    threadgroup uint tg_fail;
    if (lid == 0) { tg_fail = 0; }
    uint it = 1;
    for (; it <= p.iters; ++it) {
        if (lid == 0) {
            if (p.slot_mode) {
                atomic_store_explicit(&aslots[tg], it, memory_order_relaxed);
            } else {
                pslots[tg] = it;
            }
        }
        if (p.slot_mode == 2) {
            atomic_thread_fence(mem_flags::mem_device, memory_order_seq_cst,
                                thread_scope_device);
        }
        if (!grid_barrier_v0(bar, status, p, ntg, lid, it, &tg_flag)) { break; }
        uint local_fail = 0;
        for (uint j = lid; j < ntg; j += 256) {
            uint v = p.slot_mode
                ? atomic_load_explicit(&aslots[j], memory_order_relaxed)
                : pslots[j];
            if (v < it || v > it + 1) { local_fail = 1; }
        }
        if (local_fail) {
            atomic_fetch_add_explicit((threadgroup atomic_uint *)&tg_fail, 1u,
                                      memory_order_relaxed);
        }
    }
    threadgroup_barrier(mem_flags::mem_threadgroup);
    if (lid == 0) {
        fails[tg] = tg_fail;
        done_iters[tg] = it - 1;
    }
}

kernel void grid_loop_v0_coherent(device atomic_uint *bar [[buffer(0)]],
                         device atomic_uint *status [[buffer(1)]],
                         device atomic_uint *aslots [[buffer(2)]],
                         device uint *fails [[buffer(3)]],
                         constant GridParams &p [[buffer(4)]],
                         coherent(device) device uint *pslots [[buffer(5)]],
                         device uint *done_iters [[buffer(6)]],
                         uint tg [[threadgroup_position_in_grid]],
                         uint ntg [[threadgroups_per_grid]],
                         uint lid [[thread_position_in_threadgroup]]) {
    threadgroup uint tg_flag;
    threadgroup uint tg_fail;
    if (lid == 0) { tg_fail = 0; }
    uint it = 1;
    for (; it <= p.iters; ++it) {
        if (lid == 0) {
            if (p.slot_mode) {
                atomic_store_explicit(&aslots[tg], it, memory_order_relaxed);
            } else {
                pslots[tg] = it;
            }
        }
        if (!grid_barrier_v0(bar, status, p, ntg, lid, it, &tg_flag)) { break; }
        uint local_fail = 0;
        for (uint j = lid; j < ntg; j += 256) {
            uint v = p.slot_mode
                ? atomic_load_explicit(&aslots[j], memory_order_relaxed)
                : pslots[j];
            if (v < it || v > it + 1) { local_fail = 1; }
        }
        if (local_fail) {
            atomic_fetch_add_explicit((threadgroup atomic_uint *)&tg_fail, 1u,
                                      memory_order_relaxed);
        }
    }
    threadgroup_barrier(mem_flags::mem_threadgroup);
    if (lid == 0) {
        fails[tg] = tg_fail;
        done_iters[tg] = it - 1;
    }
}
