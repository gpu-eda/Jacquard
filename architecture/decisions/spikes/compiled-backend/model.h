// Word type and gate macros for the generated model. -DW=<copies: 1, 128, 512>
// (1 is one copy in a 64-bit word), -DXP=1 for X (2: only in
// chunks that have an X input), -DEVENT=1 to skip idle chunks.
#include <cstdint>
#include <cstring>
#if W == 1
typedef uint64_t V;
static inline bool any(V v) { return v != 0; }
#else
typedef uint64_t V __attribute__((vector_size(W / 8)));
static inline bool any(V v) { uint64_t r = 0; for (int i = 0; i < W / 64; i++) r |= v[i]; return r != 0; }
#endif
#if XP
struct B { V v, x; };
static inline B POS(B a) { return a; }
static inline B NOT(B a) { return {~a.v, a.x}; }
static inline B gate(B a, B b) { return {a.v & b.v, (a.x | b.x) & (a.v | a.x) & (b.v | b.x)}; }
static inline V diff(B a, B b) { return (a.v ^ b.v) | (a.x ^ b.x); }
static inline B flop(B d, B e, B o) { return {(d.v & e.v) | (o.v & ~e.v), (((o.x & ~e.v) | (d.x & e.v)) & ~e.x) | e.x}; }
static inline V val(B a) { return a.v; }
static inline V POS(V a) { return a; }
static inline V NOT(V a) { return ~a; }
#else
typedef V B;
static inline B POS(B a) { return a; }
static inline B NOT(B a) { return ~a; }
static inline B gate(B a, B b) { return a & b; }
static inline V diff(B a, B b) { return a ^ b; }
static inline B flop(B d, B e, B o) { return (d & e) | (o & ~e); }
static inline V val(B a) { return a; }
#endif
extern B S[], N[];
extern uint8_t wake[];
typedef void (*Chunk)();
template <int I> void chunk();
template <int I> void plain();
template <int I> bool has_x();
#define XINS(c, l)
#define CHUNK(c) template <> void chunk<c>()
#define LOAD(n, i) const B n = S[i]
#define GATE(n, a, b) const B n = gate(a, b)
#define NEXT(i, d) N[i] = d
#define FLOP(i, d, e, o) N[i] = flop(d, e, o)
#if EVENT
#define BEGIN { V acc = {};
#define STORE(n, i) acc |= diff(S[i], n); S[i] = n
#define END(w) if (any(acc)) { w } }
#define WAKE(c) wake[c] = 1;
#else
#define BEGIN {
#define STORE(n, i) S[i] = n
#define END(w) }
#endif
