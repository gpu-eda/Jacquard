// Fault simulation on a GPU: every thread runs its own copies of the whole
// design, one per bit of V, so threads need no barriers and no bit shuffling.
// The gates are the generated model's. Included by fault.metal and fault.cu.
#define XINS(c, l)
#define CHUNK(c) FN void chunk_##c(ARGS)
#define LOAD(n, i) const V n = S[(i) * T + t]
#define POS(n) n
#define NOT(n) ~n
#define GATE(n, a, b) const V n = (a) & (b)
#define BEGIN
#define STORE(n, i) S[(i) * T + t] = n
#define END(w)
#define NEXT(i, d) N[(i) * T + t] = d
#define FLOP(i, d, e, o) N[(i) * T + t] = ((d) & (e)) | ((o) & ~(e))
#include "all.inc"
FN void run(ARGS, const DEV unsigned* inputs, unsigned cycles, const DEV unsigned* fault) {
  for (unsigned c = 0; c < cycles; c++) {
    for (unsigned i = 0; i < NIN; i++) S[in_s[i] * T + t] = SPLAT(0u - (inputs[c * ((NIN + 31) / 32) + i / 32] >> (i % 32) & 1u));
#include "calls.inc"
    for (unsigned k = 0; k < LANES * 32; k++) if (const unsigned f = fault[t * LANES * 32 + k]; f != ~0u) {
      V v = N[f * T + t]; LANE(v, k / 32) = k & 1u ? LANE(v, k / 32) | 1u << (k % 32) : LANE(v, k / 32) & ~(1u << (k % 32)); N[f * T + t] = v;
    }
    V en[NDOM + 1]; for (unsigned d = 0; d < NDOM; d++) { const V e = S[(dom_en[d] >> 1) * T + t]; en[d] = dom_en[d] & 1u ? ~e : e; }
    for (unsigned r = 0; r < NRANGE; r++) {
      const unsigned d = range_dom[r]; if (d < NDOM && !ANY(en[d])) continue;
      for (unsigned j = range_start[r]; j < range_start[r + 1]; j++) S[j * T + t] = d < NDOM ? (N[j * T + t] & en[d]) | (S[j * T + t] & ~en[d]) : N[j * T + t];
    }
  }
}
