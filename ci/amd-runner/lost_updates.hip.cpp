// SPDX-License-Identifier: Apache-2.0
// Do successive launches on this GPU see each other's writes?
//
// Each launch adds 1 to p[0] and logs the value that it read. Launches on one
// stream run in order, so launch i must read i. README.md, "Lost updates", has the
// results and says how to run this.
//
//   hipcc -O2 --offload-arch=gfx1030 -x hip lost_updates.hip.cpp -o lost_updates
//   ./lost_updates [runs] [µs to wait after each launch]
//
// It exits 1 if any run lost an update or read one late.

#include <hip/hip_runtime.h>
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <vector>

typedef unsigned u32;

#define CHECK(call)                                               \
  do {                                                            \
    hipError_t err = call;                                        \
    if (err != hipSuccess) {                                      \
      printf("%s: %s\n", #call, hipGetErrorString(err));          \
      exit(2);                                                    \
    }                                                             \
  } while (0)

static void wait_us(int us) {
  auto end = std::chrono::steady_clock::now() + std::chrono::microseconds(us);
  while (std::chrono::steady_clock::now() < end) {}
}

__global__ void bump(u32 *p, u32 *log, u32 i) {
  u32 v = p[0];
  log[i] = v;
  p[0] = v + 1;
}

int main(int argc, char **argv) {
  const int runs = argc > 1 ? atoi(argv[1]) : 100;
  const int gap_us = argc > 2 ? atoi(argv[2]) : 0;
  const int batches = 1000, launches = 8, total = batches * launches;
  u32 *p, *log;
  CHECK(hipMalloc((void **)&p, 64));
  CHECK(hipMalloc((void **)&log, sizeof(u32) * total));
  std::vector<u32> read(total), copied(batches);
  int lost = 0, late = 0, bad_runs = 0;
  for (int run = 0; run < runs; run++) {
    CHECK(hipMemset(p, 0, 64));
    CHECK(hipMemset(log, 0xff, sizeof(u32) * total));
    for (int b = 0; b < batches; b++) {
      for (int k = 0; k < launches; k++) {
        hipLaunchKernelGGL(bump, dim3(1), dim3(1), 0, 0, p, log, (u32)(b * launches + k));
        CHECK(hipGetLastError());
        wait_us(gap_us);
      }
      CHECK(hipDeviceSynchronize());
      CHECK(hipMemcpy(&copied[b], p, sizeof(u32), hipMemcpyDeviceToHost));
    }
    CHECK(hipMemcpy(read.data(), log, sizeof(u32) * total, hipMemcpyDeviceToHost));
    int run_lost = 0, run_late = 0;
    // Compare with the launch before, so that one lost update counts once.
    for (int i = 1; i < total; i++) run_lost += read[i] != read[i - 1] + 1;
    for (int b = 0; b < batches; b++)
      run_late += copied[b] != read[b * launches + launches - 1] + 1;
    lost += run_lost;
    late += run_late;
    bad_runs += run_lost + run_late > 0;
  }
  printf("%d launches missed the write before them, %d host copies were late, in %d of %d runs\n",
         lost, late, bad_runs, runs);
  return bad_runs > 0;
}
