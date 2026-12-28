#include "fault_host.h"
#define TABLE static __constant__ const
#define DEV
#if LANES == 4
struct V { unsigned a[4]; };
#define OP2(o) __device__ __forceinline__ V operator o(V x, V y) { for (int i = 0; i < 4; i++) x.a[i] = x.a[i] o y.a[i]; return x; }
OP2(&) OP2(|)
__device__ __forceinline__ V operator~(V x) { for (int i = 0; i < 4; i++) x.a[i] = ~x.a[i]; return x; }
#define LANE(v, i) v.a[i]
#define ANY(v) ((v).a[0] | (v).a[1] | (v).a[2] | (v).a[3])
#define SPLAT(x) splat(x)
__device__ __forceinline__ V splat(unsigned x) { return {x, x, x, x}; }
#else
typedef unsigned V;
#define LANE(v, i) v
#define ANY(v) ((v) != 0u)
#define SPLAT(x) (x)
#endif
#define ARGS V *__restrict__ S, V *__restrict__ N, unsigned T, unsigned t
#define FN __device__ __noinline__ static
#include "gpu_tables.h"
#include "fault.h"
__global__ void fault_sim(V* S, V* N, unsigned T, const unsigned* inputs, unsigned cycles, const unsigned* fault) { run(S, N, T, blockIdx.x * blockDim.x + threadIdx.x, inputs, cycles, fault); }
template <class X> X* up(const std::vector<unsigned>& v) { X* p; cudaMalloc(&p, v.size() * 4); cudaMemcpy(p, v.data(), v.size() * 4, cudaMemcpyHostToDevice); return p; }
int main(int argc, char** argv) {
  Host h(argv);
  for (unsigned T : h.sizes()) {
    auto fault = h.faults(T); unsigned *in = up<unsigned>(h.inputs), *fl = up<unsigned>(fault); V *S, *N; size_t ns = (size_t)NS * T * sizeof(V), nn = (size_t)NFLOP * T * sizeof(V);
    if (cudaMalloc(&S, ns) || cudaMalloc(&N, nn)) { printf("T=%u: no memory\n", T); break; }
    for (int rep = 0; rep < 3; rep++) { cudaMemset(S, 0, ns); cudaMemset(N, 0, nn); cudaDeviceSynchronize(); auto t0 = h.now();
      fault_sim<<<T / 256, 256>>>(S, N, T, in, h.cycles, fl); cudaDeviceSynchronize(); h.time(h.now() - t0); }
    if (cudaGetLastError() != cudaSuccess) return printf("kernel failed\n"), 1;
    std::vector<unsigned> out((size_t)NFLOP * T * LANES); cudaMemcpy(out.data(), S, out.size() * 4, cudaMemcpyDeviceToHost); h.report(T, out, fault);
    cudaFree(S); cudaFree(N); cudaFree(in); cudaFree(fl);
  }
}
