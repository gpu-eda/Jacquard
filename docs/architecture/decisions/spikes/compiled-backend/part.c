// The chunks as plain C: two-state, one copy, skipping idle chunks.
#include <stdint.h>
typedef uint64_t V;
extern V S[], N[]; extern uint8_t wake[];
#define XINS(c, l)
#define CHUNK(c) void chunk_##c(void)
#define LOAD(n, i) const V n = S[i]
#define POS(n) n
#define NOT(n) ~n
#define GATE(n, a, b) const V n = a & b
#define NEXT(i, d) N[i] = d
#define FLOP(i, d, e, o) N[i] = ((d) & (e)) | ((o) & ~(e))
#define BEGIN { V acc = 0;
#define STORE(n, i) acc |= S[i] ^ n; S[i] = n
#define END(w) if (acc) { w } }
#define WAKE(c) wake[c] = 1;
#define STR2(x) #x
#define STR(x) STR2(x)
#include STR(PART)
