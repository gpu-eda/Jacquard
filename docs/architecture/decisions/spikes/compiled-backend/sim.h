// The generated model's runtime: state, RAMs and one evaluation.
#pragma once
#include "model.h"
#include "tables.h"
#include <algorithm>
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <utility>
#include <vector>
alignas(64) B S[NS], N[NFLOP + 1];
uint8_t wake[NCHUNK + NRAM + 1];
static const int COPIES = W;
static inline V splat(bool b) { V v = {}; return b ? ~v : v; }
static inline B known(bool b) {
#if XP
  return {splat(b), V{}};
#else
  return splat(b);
#endif
}
static inline void wake_users(uint32_t s) {
#if EVENT
  for (uint32_t k = wake_start[s]; k < wake_start[s + 1]; k++) wake[wake_item[k]] = 1;
#endif
}
static inline int bit(const V& v, int c) {
#if W == 1
  return v & 1;
#else
  return v[c / 64] >> (c % 64) & 1;
#endif
}
static std::vector<uint32_t> ram, ramx;
static long ram_visits, ran, xruns;
static int list[NCHUNK];
static uint8_t pending[NRANGE + 1];
static std::vector<uint32_t> waiting[NDOM + 1];
static B en[NDOM + 1];
static inline V known_x(B b) {
#if XP
  return b.x;
#else
  return V{};
#endif
}
static inline V may_commit(B b) { return val(b) | known_x(b); }
static inline V in(uint32_t iv) { V v = val(S[iv >> 1]); return iv & 1 ? ~v : v; }
static void rams() {
  for (int r = 0; r < NRAM; r++) {
    const uint32_t *io = ram_io + r * 123, *ra = io, *ren = io + 13, *rd = io + 14, *wa = io + 46, *wen = io + 59, *wd = io + 91;
#if EVENT
    if (!wake[NCHUNK + r]) continue;  // same ports and contents as last time: same data
    wake[NCHUNK + r] = 0;
#endif
    V re = in(*ren), we = {}; for (int b = 0; b < 32; b++) we |= in(wen[b]);
    V act = re | we;
#if XP
    act |= S[*ren >> 1].x;
#endif
    if (!any(act)) continue;
    V nd[32]; for (int b = 0; b < 32; b++) nd[b] = rd[b] == 0xFFFFFFFF ? V{} : val(S[rd[b]]);
#if XP
    V nx[32]; for (int b = 0; b < 32; b++) nx[b] = rd[b] == 0xFFFFFFFF ? V{} : S[rd[b]].x;
#endif
    V raV[13], waV[13], wenV[32], wdV[32];
    for (int b = 0; b < 13; b++) raV[b] = in(ra[b]), waV[b] = in(wa[b]);
    for (int b = 0; b < 32; b++) wenV[b] = in(wen[b]), wdV[b] = in(wd[b]);
    for (int c = 0; c < COPIES; c++) {
      if (!bit(act, c)) continue;
      ram_visits++;
      uint32_t A = 0, WA = 0, E = 0, D = 0, DX = 0;
      for (int b = 0; b < 13; b++) A |= bit(raV[b], c) << b, WA |= bit(waV[b], c) << b;
      for (int b = 0; b < 32; b++) E |= (uint32_t)bit(wenV[b], c) << b, D |= (uint32_t)bit(wdV[b], c) << b;
#if XP
      for (int b = 0; b < 32; b++) DX |= (uint32_t)bit(S[wd[b] >> 1].x, c) << b;
      uint32_t *mx = &ramx[((size_t)r * COPIES + c) * 8192], qx = mx[A];
#endif
      uint32_t* m = &ram[((size_t)r * COPIES + c) * 8192];
      uint32_t q = m[A];
      if (E) { uint32_t was = m[WA]; m[WA] = (was & ~E) | (D & E); if (m[WA] != was) wake[NCHUNK + r] = 1;
#if XP
        was = mx[WA]; mx[WA] = (was & ~E) | (DX & E); if (mx[WA] != was) wake[NCHUNK + r] = 1;
#endif
      }
      if (bit(re, c)) for (int b = 0; b < 32; b++) {
#if W == 1
        nd[b] = q >> b & 1 ? ~0ull : 0;
#else
        uint64_t k = 1ull << (c % 64); nd[b][c / 64] = q >> b & 1 ? nd[b][c / 64] | k : nd[b][c / 64] & ~k;
#endif
      }
#if XP
      if (bit(re, c)) for (int b = 0; b < 32; b++) {
#if W == 1
        nx[b] = qx >> b & 1 ? ~0ull : 0;
#else
        uint64_t k = 1ull << (c % 64); nx[b][c / 64] = qx >> b & 1 ? nx[b][c / 64] | k : nx[b][c / 64] & ~k;
#endif
      }
#endif
    }
    for (int b = 0; b < 32; b++) if (rd[b] != 0xFFFFFFFF) {
      B n = S[rd[b]];
#if XP
      n.v = nd[b]; n.x = nx[b] | S[*ren >> 1].x;
#else
      n = nd[b];
#endif
      if (EVENT && any(diff(n, S[rd[b]]))) wake_users(rd[b]);
      S[rd[b]] = n;
    }
  }
}
#if XP == 2
template <int I> static void pick() { has_x<I>() ? (xruns++, chunk<I>()) : plain<I>(); }
#else
template <int I> static void pick() { chunk<I>(); }
#endif
template <int... I> static void fill(Chunk* t, std::integer_sequence<int, I...>) { ((t[I] = pick<I>), ...); }
static Chunk table[NCHUNK];
static const bool filled = (fill(table, std::make_integer_sequence<int, NCHUNK>{}), true);
// Stuck-at faults: copy k has one flop stuck at k & 1. Copy 0 is the good one.
static std::vector<std::pair<int, int>> faults;
static inline void stick(B& b, int k) {
#if W > 1
  uint64_t m = 1ull << (k % 64), &w = reinterpret_cast<uint64_t*>(&b)[k / 64]; w = k & 1 ? w | m : w & ~m;
#endif
}
static void inject(int seed) { for (int k = 1; k < COPIES; k++) faults.push_back({(int)((seed * 1000L + k) * 7919L % NFLOP), k}); for (auto [i, k] : faults) stick(S[i], k), stick(N[i], k), wake_users(i); }
static int detected() { int d = 0; for (int k = 1; k < COPIES; k++) { bool x = false; for (int i = 0; i < NFLOP && !x; i++) x = std::pair(i, k) != faults[k - 1] && bit(val(S[i]), k) != bit(val(S[i]), 0); d += x; } return d; }
// One evaluation: gates, then RAMs, then the flops take their new values.
static void step() {
#if EVENT
      int nrun = 0;
      for (int k = 0; k < NCHUNK; k++) if (wake[k]) { wake[k] = 0; table[k](); list[nrun++] = k; }
      ran += nrun;
#else
      for (int k = 0; k < NCHUNK; k++) table[k]();
#endif
      for (auto [i, k] : faults) stick(N[i], k);
      for (int d = 0; d < NDOM; d++) { const B e = S[dom_en[d] >> 1]; en[d] = dom_en[d] & 1 ? NOT(e) : POS(e); }
      rams();
#if EVENT
      for (int l = 0; l < nrun; l++) for (uint32_t r = chunk_range[list[l]]; r < chunk_range[list[l] + 1]; r++) if (!pending[r]) pending[r] = 1, waiting[range_dom[r]].push_back(r);
      for (int d = 0; d <= NDOM; d++) {
        if (waiting[d].empty()) continue;
        if (d < NDOM && !any(may_commit(en[d]))) continue;
        for (uint32_t r : waiting[d]) { pending[r] = 0; for (uint32_t j = range_start[r]; j < range_start[r + 1]; j++) {
          const B n = d < NDOM ? flop(N[j], en[d], S[j]) : N[j]; if (any(diff(S[j], n))) { S[j] = n; wake_users(j); } } }
        if (d == NDOM || !any(~val(en[d]) | known_x(en[d]))) waiting[d].clear(); else for (uint32_t r : waiting[d]) pending[r] = 1;
      }
#else
      for (uint32_t r = 0; r < NRANGE; r++) { const uint32_t d = range_dom[r]; for (uint32_t j = range_start[r]; j < range_start[r + 1]; j++) S[j] = d < NDOM ? flop(N[j], en[d], S[j]) : N[j]; }
#endif
}
static void reset_model() {
  for (auto& v : S) v = known(false);
  for (auto& v : N) v = known(false);
  ram.assign((size_t)NRAM * COPIES * 8192, 0);
#if XP
  for (int i = 0; i < NFLOP; i++) S[i].x = N[i].x = splat(true);
  for (int r = 0; r < NRAM; r++) for (int b = 0; b < 32; b++) if (uint32_t d = ram_io[r * 123 + 14 + b]; d != 0xFFFFFFFF) S[d].x = splat(true);
  ramx.assign((size_t)NRAM * COPIES * 8192, 0xFFFFFFFF);
#endif
  memset(wake, 1, sizeof wake); memset(pending, 0, sizeof pending);
  for (auto& w : waiting) w.clear();
  ram_visits = ran = xruns = 0;
}
