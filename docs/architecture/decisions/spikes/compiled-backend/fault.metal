#include <metal_stdlib>
using namespace metal;
#define TABLE constant constexpr
#define FN static __attribute__((noinline))
#define DEV device
#if LANES == 4
typedef uint4 V;
#define LANE(v, i) v[i]
#define ANY(v) any((v) != 0u)
#else
typedef uint V;
#define LANE(v, i) v
#define ANY(v) ((v) != 0u)
#endif
#define SPLAT(x) V(x)
#define ARGS device V* S, device V* N, uint T, uint t
#include "gpu_tables.h"
#include "fault.h"
kernel void fault_sim(device V* S [[buffer(0)]], device V* N [[buffer(1)]], const device uint* inputs [[buffer(2)]], constant uint& cycles [[buffer(3)]],
                      const device uint* fault [[buffer(4)]], uint t [[thread_position_in_grid]], uint T [[threads_per_grid]]) { run(S, N, T, t, inputs, cycles, fault); }
