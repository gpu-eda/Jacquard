
// ── kernel-cost probes ──────────────────────────────────────────────────────
// Read a block's script in the simulator's pattern and compute nothing.
kernel void probe_stream(
    device const usize* blocks_start [[buffer(0)]], device const u32* blocks_data [[buffer(1)]],
    device u32* out [[buffer(3)]], constant SimParams& p [[buffer(4)]],
    uint tid [[thread_position_in_threadgroup]], uint gid [[threadgroup_position_in_grid]]) {
    const usize at = p.current_stage * p.num_blocks + gid;
    device const uint4* s = (device const uint4*)(blocks_data + blocks_start[at]);
    const u32 rows = (u32)((blocks_start[at + 1] - blocks_start[at]) / 1024);
    uint4 a = 0;
    for (u32 i = 0; i < rows; ++i) a ^= s[i * 256 + tid];
    if (all(a == uint4(0x9e3779b9))) out[tid] = a.x;
}
kernel void probe_empty(device u32* out [[buffer(3)]], constant SimParams& p [[buffer(4)]],
    uint tid [[thread_position_in_threadgroup]]) {
    if (p.num_blocks == 0) out[tid] = tid;
}
// 1024 rounds of the boomerang's gate: x = (x ^ a) & ((y ^ b) | c).
kernel void probe_logic(device u32* out [[buffer(3)]], constant SimParams& p [[buffer(4)]],
    uint tid [[thread_position_in_threadgroup]]) {
    u32 x = tid, y = ~tid, a = (u32)p.state_size, b = a * 3, c = a >> 3;
    for (u32 i = 0; i < 512; ++i) { x = (x ^ a) & ((y ^ b) | c); y = (y ^ x) & ((x ^ c) | i); }
    if ((x ^ y) == 0x9e3779b9) out[tid] = x;
}
// 64 rounds of the 32 scattered shared-memory reads a boomerang stage makes.
kernel void probe_shared(device u32* out [[buffer(3)]], constant SimParams& p [[buffer(4)]],
    uint tid [[thread_position_in_threadgroup]]) {
    threadgroup u32 shared[256];
    shared[tid] = tid * (u32)p.state_size;
    threadgroup_barrier(mem_flags::mem_threadgroup);
    u32 x = 0;
    for (u32 i = 0; i < 64; ++i) {
        u32 h = 0, idx = (tid + i) * 0x9e37u;
        for (u32 k = 0; k < 32; ++k) { idx += 0x3a7u; h |= ((shared[(idx >> 5) & 255] >> (idx & 31)) & 1) << k; }
        x ^= h;
    }
    if (x == 0x9e3779b9) out[tid] = x;
}
