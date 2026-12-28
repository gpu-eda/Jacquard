// Time the Metal kernels on a mapped script. usage: bench <lib dir> <file.map> <reps> [identical]
#import <Metal/Metal.h>
#include <algorithm>
#include <cstdio>
#include <map>
#include <string>
#include <vector>
typedef uint64_t usize; typedef uint32_t u32;
struct SimParams { usize num_blocks, num_major_stages, num_cycles, state_size, current_cycle, current_stage, arrival_state_offset; };
int main(int argc, char **argv) { @autoreleasepool {
  FILE *f = fopen(argv[2], "rb"); if (!f) return 1;
  int reps = atoi(argv[3]);
  usize h[8]; if (fread(h, 8, 8, f) != 8) return 1;
  usize blocks = h[0], stages = h[1], slot = h[2], sram_n = h[3], cycles = h[4];
  id<MTLDevice> dev = MTLCreateSystemDefaultDevice(); id<MTLCommandQueue> q = [dev newCommandQueue];
  auto buf = [&](usize n) { return [dev newBufferWithLength:std::max<usize>(n, 16) options:MTLResourceStorageModeShared]; };
  id<MTLBuffer> start = buf(8 * std::max<usize>(h[5], 200)), data = buf(4 * h[6]), states = buf(4 * h[7]), sram = buf(4 * sram_n), xmask = buf(16), ev = buf(1 << 20);
  std::vector<u32> init(h[7]), want;
  if (fread(start.contents, 8, h[5], f) != h[5] || fread(data.contents, 4, h[6], f) != h[6] || fread(init.data(), 4, h[7], f) != h[7]) return 1;
  std::map<std::string, id<MTLLibrary>> libs; NSError *e = nil;
  auto pipe = [&](const char *lib, const char *fn, int bits) -> id<MTLComputePipelineState> {
    if (!libs[lib]) libs[lib] = [dev newLibraryWithURL:[NSURL fileURLWithPath:[NSString stringWithFormat:@"%s/%s.metallib", argv[1], lib]] error:&e];
    MTLFunctionConstantValues *c = [MTLFunctionConstantValues new];
    for (int i = 0; i < 2; ++i) { bool b = bits >> i & 1; [c setConstantValue:&b type:MTLDataTypeBool atIndex:i]; }
    int probe = bits >> 2; [c setConstantValue:&probe type:MTLDataTypeInt atIndex:2];
    id<MTLFunction> fun = [libs[lib] newFunctionWithName:@(fn) constantValues:c error:&e];
    id<MTLComputePipelineState> p = fun ? [dev newComputePipelineStateWithFunction:fun error:&e] : nil;
    if (!p) { printf("%s/%s: %s\n", lib, fn, e.localizedDescription.UTF8String); exit(1); }
    return p; };
  struct K { const char *name; id<MTLComputePipelineState> p; };
  const char *S = "simulate_v1_stage";
  std::vector<K> ks = {{"today", pipe("base", S, 0)}, {"cut text", pipe("noarrx", S, 0)}, {"T1X1", pipe("var", S, 3)}, {"T1X0", pipe("var", S, 1)},
    {"T0X1", pipe("var", S, 2)}, {"T0X0", pipe("var", S, 0)}, {"T0X0 hot", pipe("var", S, 4)}, {"no shuffle", pipe("var", S, 8)}, {"no tree", pipe("var", S, 16)}, {"-shuf-tree", pipe("var", S, 24)}, {"-loads", pipe("var", S, 56)}, {"-global rd", pipe("var", S, 120)}, {"stream", pipe("var", "probe_stream", 0)},
    {"empty", pipe("var", "probe_empty", 0)}, {"logic", pipe("var", "probe_logic", 0)}, {"shared", pipe("var", "probe_shared", 0)}};
  auto run = [&](const K &k, usize blocks, usize stages, usize cycles, usize batch) {
    memcpy(states.contents, init.data(), 4 * h[7]); memset(sram.contents, 0, 4 * sram_n);
    double sec = 0;
    for (usize c0 = 0; c0 < cycles; c0 += batch) @autoreleasepool {
      id<MTLCommandBuffer> cb = [q commandBuffer]; id<MTLComputeCommandEncoder> en = [cb computeCommandEncoder];
      [en setComputePipelineState:k.p];
      id<MTLBuffer> bs[] = {start, data, sram, states}; for (int i = 0; i < 4; ++i) [en setBuffer:bs[i] offset:0 atIndex:i];
      [en setBuffer:ev offset:0 atIndex:5]; [en setBuffer:nil offset:0 atIndex:6]; [en setBuffer:xmask offset:0 atIndex:7];
      u32 zero = 0; [en setBytes:&zero length:4 atIndex:8];
      for (usize c = c0; c < std::min(cycles, c0 + batch); ++c) for (usize s = 0; s < stages; ++s) {
        SimParams p = {blocks, stages, cycles, slot, c, s, 0}; [en setBytes:&p length:sizeof p atIndex:4];
        [en dispatchThreadgroups:MTLSizeMake(blocks, 1, 1) threadsPerThreadgroup:MTLSizeMake(256, 1, 1)];
      }
      [en endEncoding]; [cb commit]; [cb waitUntilCompleted];
      if (cb.error) { printf("%s\n", cb.error.localizedDescription.UTF8String); exit(1); }
      sec += cb.GPUEndTime - cb.GPUStartTime;
    }
    return sec * 1e6 / cycles; };
  auto med = [](std::vector<double> v) { std::sort(v.begin(), v.end()); return v[v.size() / 2]; };
  if (argc > 5) {  // "save <file>": the states after today's kernel has run
    run(ks[0], blocks, stages, cycles, 500); FILE *o = fopen(argv[5], "wb"); fwrite(states.contents, 4, h[7], o); fclose(o); return 0;
  }
  if (argc > 4) {
    usize *st = (usize *)start.contents, big = 0; for (usize b = 0; b < blocks; ++b) if (st[b + 1] - st[b] > st[big + 1] - st[big]) big = b;
    usize at = st[big]; for (int i = 0; i < 200; ++i) st[i] = at;
    for (usize n : {1, 5, 10, 20, 40, 80}) { std::vector<double> v; run(ks[5], n, 1, cycles, 500);
      for (int r = 0; r < reps; ++r) v.push_back(run(ks[5], n, 1, cycles, 500)); printf("identical %3llu blocks %8.2f us\n", n, med(v)); }
    return 0;
  }
  std::vector<std::vector<double>> t(ks.size() + 1);
  for (int r = 0; r <= reps; ++r) {
    for (size_t i = 0; i < ks.size(); ++i) {
      double us = run(ks[i], blocks, stages, cycles, 500); if (r) t[i].push_back(us);
      if (!r && i < 6) { std::vector<u32> got((u32 *)states.contents, (u32 *)states.contents + h[7]); if (!i) want = got; else if (want != got) printf("%s DIFFERS\n", ks[i].name); }
    }
    double us = run(ks[0], blocks, stages, cycles, 1); if (r) t[ks.size()].push_back(us);
  }
  for (size_t i = 0; i < t.size(); ++i) printf("%-11s %8.2f us/cycle  (%.2f-%.2f)\n", i < ks.size() ? ks[i].name : "today, 1/cb", med(t[i]), *std::min_element(t[i].begin(), t[i].end()), *std::max_element(t[i].begin(), t[i].end()));
} }
