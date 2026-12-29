#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include "fault_host.h"
int main(int argc, char** argv) { @autoreleasepool {
  Host h(argv); id<MTLDevice> dev = MTLCreateSystemDefaultDevice(); NSError* e = nil;
  id<MTLLibrary> lib = [dev newLibraryWithURL:[NSURL fileURLWithPath:@(argv[5])] error:&e]; double c0 = h.now();
  id<MTLComputePipelineState> ps = [dev newComputePipelineStateWithFunction:[lib newFunctionWithName:@"fault_sim"] error:&e];
  if (!ps) { NSLog(@"%@", e); return 1; } printf("pipeline built in %.1f s, at most %lu threads per group\n", (h.now() - c0) / 1e6, ps.maxTotalThreadsPerThreadgroup);
  id<MTLCommandQueue> q = [dev newCommandQueue]; const NSUInteger V = 4 * LANES;
  auto buf = [&](const std::vector<unsigned>& v) { return [dev newBufferWithBytes:v.data() length:v.size() * 4 options:MTLResourceStorageModeShared]; };
  for (unsigned T : h.sizes()) {
    auto fault = h.faults(T); id<MTLBuffer> in = buf(h.inputs), fl = buf(fault), S = [dev newBufferWithLength:(NSUInteger)host::NS * T * V options:0], N = [dev newBufferWithLength:(NSUInteger)host::NFLOP * T * V options:0];
    for (int rep = 0; rep < 3; rep++) { memset(S.contents, 0, S.length); memset(N.contents, 0, N.length);
      id<MTLCommandBuffer> cb = [q commandBuffer]; id<MTLComputeCommandEncoder> en = [cb computeCommandEncoder]; [en setComputePipelineState:ps];
      [en setBuffer:S offset:0 atIndex:0]; [en setBuffer:N offset:0 atIndex:1]; [en setBuffer:in offset:0 atIndex:2]; [en setBytes:&h.cycles length:4 atIndex:3]; [en setBuffer:fl offset:0 atIndex:4];
      [en dispatchThreads:MTLSizeMake(T, 1, 1) threadsPerThreadgroup:MTLSizeMake(std::min<NSUInteger>(ps.maxTotalThreadsPerThreadgroup, 256), 1, 1)]; [en endEncoding]; [cb commit]; [cb waitUntilCompleted];
      if (cb.status != MTLCommandBufferStatusCompleted) { NSLog(@"%@", cb.error); return 1; } h.time((cb.GPUEndTime - cb.GPUStartTime) * 1e6); }
    const unsigned* p = (const unsigned*)S.contents; h.report(T, std::vector<unsigned>(p, p + (size_t)host::NFLOP * T * LANES), fault);
  }
} }
