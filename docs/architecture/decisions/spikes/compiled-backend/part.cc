#include "model.h"
#define STR2(x) #x
#define STR(x) STR2(x)
#include STR(PART)
#if XP == 2
// The same chunks again without X, for when none of their inputs has one.
#undef XINS
#undef CHUNK
#undef LOAD
#undef GATE
#undef NEXT
#undef FLOP
#undef STORE
#define XIN(i) x |= S[i].x;
#define XINS(c, l) template <> bool has_x<c>() { V x = {}; l return any(x); }
#define CHUNK(c) template <> void plain<c>()
#define LOAD(n, i) const V n = S[i].v
#define GATE(n, a, b) const V n = a & b
#define NEXT(i, d) N[i] = {d, V{}}
#define FLOP(i, d, e, o) N[i] = {((d) & (e)) | ((o) & ~(e)), V{}}
#if EVENT
#define STORE(n, i) acc |= (S[i].v ^ n) | S[i].x; S[i] = {n, V{}}
#else
#define STORE(n, i) S[i] = {n, V{}}
#endif
#include STR(PART)
#endif
