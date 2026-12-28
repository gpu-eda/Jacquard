// Time the CUDA kernels on a mapped script. usage: bench <file.map> <reps> [identical]
#include "kernel_v1_impl.cuh"
#include "gem_original.cuh"
#include "var.cuh"
#include <algorithm>
#include <chrono>
#include <cstdlib>
#include <cstring>
#include <string>
#include <vector>
#define CK(c) do { cudaError_t e = c; if (e != cudaSuccess) { printf("CUDA %d: %s\n", __LINE__, cudaGetErrorString(e)); exit(1); } } while (0)
#define SYNC cooperative_groups::this_grid().sync()
#define PROBE(n) __global__ void n(usize blocks, usize stages, const usize *start, const u32 *data, u32 *out, usize cycles, usize seed)

PROBE(probe_stream) {
  for (usize c = 0; c < cycles; ++c) for (usize s = 0; s < stages; ++s) {
    usize at = s * blocks + blockIdx.x;
    const VectorRead4 *p = (const VectorRead4 *)(data + start[at]);
    u32 rows = (start[at + 1] - start[at]) / 1024, a = 0;
    for (u32 i = 0; i < rows; ++i) { VectorRead4 v; v.read(p + i * 256 + threadIdx.x); a ^= v.c1 ^ v.c2 ^ v.c3 ^ v.c4; }
    if (a == 0x9e3779b9) out[threadIdx.x] = a;
    SYNC;
  }
}
PROBE(probe_empty) { for (usize c = 0; c < cycles; ++c) for (usize s = 0; s < stages; ++s) SYNC; }
PROBE(probe_logic) {
  for (usize n = 0; n < cycles; ++n) {
    u32 x = threadIdx.x + n, y = ~x, a = seed, b = a * 3, c = a >> 3;
    for (u32 i = 0; i < 512; ++i) { x = (x ^ a) & ((y ^ b) | c); y = (y ^ x) & ((x ^ c) | i); }
    if ((x ^ y) == 0x9e3779b9) out[threadIdx.x] = x;
    SYNC;
  }
}
PROBE(probe_shared) {
  __shared__ u32 shared[256];
  for (usize n = 0; n < cycles; ++n) {
    shared[threadIdx.x] = threadIdx.x * (seed + n);
    __syncthreads();
    u32 x = 0;
    for (u32 i = 0; i < 64; ++i) {
      u32 h = 0, idx = (threadIdx.x + i) * 0x9e37u;
      for (u32 k = 0; k < 32; ++k) { idx += 0x3a7u; h |= ((shared[(idx >> 5) & 255] >> (idx & 31)) & 1) << k; }
      x ^= h;
    }
    if (x == 0x9e3779b9) out[threadIdx.x] = x;
    SYNC;
  }
}

int main(int argc, char **argv) {
  FILE *f = fopen(argv[1], "rb"); if (!f) return 1;
  int reps = atoi(argv[2]);
  usize h[8]; if (fread(h, 8, 8, f) != 8) return 1;
  usize blocks = h[0], stages = h[1], slot = h[2], sram_n = h[3], cycles = h[4];
  std::vector<usize> start(h[5]); std::vector<u32> data(h[6]), states(h[7]);
  if (fread(start.data(), 8, h[5], f) != h[5] || fread(data.data(), 4, h[6], f) != h[6] || fread(states.data(), 4, h[7], f) != h[7]) return 1;
  usize *dstart; u32 *ddata, *dstates, *sram, *xmask;
  CK(cudaMalloc(&dstart, 8 * std::max<usize>(h[5], 200))); CK(cudaMalloc(&ddata, 4 * h[6])); CK(cudaMalloc(&dstates, 4 * h[7]));
  CK(cudaMalloc(&sram, 4 * std::max<usize>(sram_n, 1))); CK(cudaMalloc(&xmask, 4));
  CK(cudaMemcpy(dstart, start.data(), 8 * h[5], cudaMemcpyHostToDevice)); CK(cudaMemcpy(ddata, data.data(), 4 * h[6], cudaMemcpyHostToDevice));
  const u32 *nocon = nullptr; EventBuffer *noev = nullptr; i32 noarr = 0;
  struct K { const char *name; int kind; void *fn; };
  auto run = [&](const K &k, usize blocks, usize stages) {
    CK(cudaMemcpy(dstates, states.data(), 4 * h[7], cudaMemcpyHostToDevice)); CK(cudaMemset(sram, 0, 4 * sram_n));
    void *ours[] = {&blocks, &stages, &dstart, &ddata, &sram, &xmask, &cycles, &slot, &dstates, &nocon, &noev, &noarr};
    void *gem[] = {&blocks, &stages, &dstart, &ddata, &sram, &cycles, &slot, &dstates};
    void *probe[] = {&blocks, &stages, &dstart, &ddata, &dstates, &cycles, &slot};
    CK(cudaDeviceSynchronize());
    auto t = std::chrono::steady_clock::now();
    CK(cudaLaunchCooperativeKernel(k.fn, blocks, 256, k.kind == 0 ? ours : k.kind == 1 ? gem : probe, 0, (cudaStream_t)0));
    CK(cudaDeviceSynchronize());
    return std::chrono::duration<double, std::micro>(std::chrono::steady_clock::now() - t).count() / cycles;
  };
  auto med = [](std::vector<double> v) { std::sort(v.begin(), v.end()); return v[v.size() / 2]; };
  std::vector<K> ks = {
    {"today", 0, (void *)simulate_v1_noninteractive_simple_scan}, {"gem", 1, (void *)gem_original::gem_original_scan},
    {"T1X1", 0, (void *)var::scan<true, true, 0>}, {"T1X0", 0, (void *)var::scan<true, false, 0>},
    {"T0X1", 0, (void *)var::scan<false, true, 0>}, {"T0X0", 0, (void *)var::scan<false, false, 0>},
    {"T0X0 hot", 0, (void *)var::scan<false, false, 1>}, {"no shuffle", 0, (void *)var::scan<false, false, 2>}, {"no tree", 0, (void *)var::scan<false, false, 4>}, {"-shuf-tree", 0, (void *)var::scan<false, false, 6>}, {"-loads", 0, (void *)var::scan<false, false, 14>}, {"-global rd", 0, (void *)var::scan<false, false, 30>}, {"stream", 2, (void *)probe_stream}, {"empty", 2, (void *)probe_empty},
    {"logic", 2, (void *)probe_logic}, {"shared", 2, (void *)probe_shared}};
  if (argc > 3) {  // identical copies of the largest block
    usize big = 0; for (usize b = 0; b < blocks; ++b) if (start[b + 1] - start[b] > start[big + 1] - start[big]) big = b;
    std::vector<usize> same(200, start[big]); CK(cudaMemcpy(dstart, same.data(), 1600, cudaMemcpyHostToDevice));
    for (usize n : {1, 9, 18, 36, 72}) {
      std::vector<double> v; run(ks[5], n, 1); for (int r = 0; r < reps; ++r) v.push_back(run(ks[5], n, 1));
      printf("identical %3llu blocks %8.2f us\n", (unsigned long long)n, med(v));
    }
    return 0;
  }
  std::vector<std::vector<double>> t(ks.size()); std::vector<u32> want(h[7]), got(h[7]);
  for (int r = 0; r <= reps; ++r) for (size_t i = 0; i < ks.size(); ++i) {
    double us = run(ks[i], blocks, stages); if (r) t[i].push_back(us);
    if (!r && i < 6) { CK(cudaMemcpy(got.data(), dstates, 4 * h[7], cudaMemcpyDeviceToHost)); if (!i) want = got; else if (want != got) printf("%s DIFFERS\n", ks[i].name); }
  }
  for (size_t i = 0; i < ks.size(); ++i) printf("%-11s %8.2f us/cycle  (%.2f-%.2f)\n", ks[i].name, med(t[i]), *std::min_element(t[i].begin(), t[i].end()), *std::max_element(t[i].begin(), t[i].end()));
}
