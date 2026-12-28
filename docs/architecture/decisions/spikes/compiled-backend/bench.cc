// Run a generated model on a dumped script's input states.
// usage: bench <design.map> <reference states | -> <reps> [fault]
#include "sim.h"
int main(int argc, char** argv) {
  FILE* f = fopen(argv[1], "rb"); uint64_t h[8]; if (!f || fread(h, 8, 8, f) != 8 || h[2] != SLOT) return printf("bad map\n"), 1;
  fseek(f, 64 + 8 * h[5] + 4 * h[6], SEEK_SET); std::vector<uint32_t> st(h[7]), ref; if (fread(st.data(), 4, h[7], f) != h[7]) return 1;
  int cycles = h[4]; bool check = argv[2][0] != '-';
  if (check) { FILE* g = fopen(argv[2], "rb"); ref.resize(h[7]); if (!g || fread(ref.data(), 4, h[7], g) != h[7]) return printf("bad ref\n"), 1; }
  auto bitof = [&](std::vector<uint32_t>& a, int c, uint32_t p) { return a[(size_t)c * SLOT + (p >> 5)] >> (p & 31) & 1; };
  std::vector<std::pair<uint32_t, bool>> ch; std::vector<size_t> at{0};
  for (int c = 0; c < cycles; c++) { for (int i = 0; i < NIN; i++) if (bool v = bitof(st, c, in_pos[i]); !c || v != bitof(st, c - 1, in_pos[i])) ch.push_back({in_s[i], v}); at.push_back(ch.size()); }
  std::vector<uint32_t> xref; long badx = 0, gxs = 0;
  if (const char* e = getenv("XREF")) { FILE* g = fopen(e, "rb"); xref.resize((size_t)(cycles + 1) * 2 * SLOT); if (!g || fread(xref.data(), 4, xref.size(), g) != xref.size()) return printf("bad XREF\n"), 1; }
  const int kick = getenv("KICK") ? atoi(getenv("KICK")) : 0; uint64_t rng = 1;  // flip this many random flops each cycle
  bool fault = argc > 4; std::vector<double> t; long bad = 0;
  for (int rep = 0; rep <= atoi(argv[3]); rep++) {
    reset_model(); faults.clear(); if (fault) inject(atoi(argv[4]));
    auto t0 = std::chrono::steady_clock::now();
    for (int c = 0; c < cycles; c++) {
      for (size_t k = at[c]; k < at[c + 1]; k++) { S[ch[k].first] = known(ch[k].second); wake_users(ch[k].first); }
      for (int k = 0; k < kick; k++) { int i = (int)(((uint64_t)(rng = rng * 6364136223846793005ull + 1442695040888963407ull) >> 32) * NFLOP >> 32); S[i] = NOT(S[i]); wake_users(i); }
      step();
#if XP
      if (!xref.empty() && !rep) for (int i = 0; i < NFLOP; i++) if (flop_pos[i] != 0xFFFFFFFF) {
        const uint32_t p = flop_pos[i], *q = &xref[(size_t)(c + 1) * 2 * SLOT + (p >> 5)];
        const int gv = *q >> (p & 31) & 1, gx = q[SLOT] >> (p & 31) & 1;
        gxs += gx; badx += gx != bit(S[i].x, 0); bad += !gx && gv != bit(S[i].v, 0);
      }
#endif
      if (check && !rep) for (int i = 0; i < NFLOP; i++) if (flop_pos[i] != 0xFFFFFFFF && bit(val(S[i]), 0) != (int)bitof(ref, c + 1, flop_pos[i])) { if (!bad++) printf("first difference: cycle %d flop %d\n", c, i); }
    }
    double us = std::chrono::duration<double, std::micro>(std::chrono::steady_clock::now() - t0).count() / cycles; if (rep) t.push_back(us);
  }
  if (check) printf("%ld flop values differ from the GPU's of %ld; ", bad, (long)cycles * NFLOP);
  if (fault) printf("%d of %d faults changed another flop; ", detected(), COPIES - 1);
  if (!xref.empty()) printf("against --xprop: %ld known values and %ld X flags differ, %ld of %ld flags are X; ", bad, badx, gxs, (long)cycles * NFLOP);
  std::sort(t.begin(), t.end());
  printf("W=%d XP=%d EVENT=%d: %.3f us/cycle, %.4f per copy; chunks run %.0f%%, RAM visits/cycle %.1f\n", W, XP, EVENT, t[t.size() / 2], t[t.size() / 2] / COPIES, EVENT ? 100.0 * ran / int(NCHUNK) / cycles : 100.0, (double)ram_visits / cycles);
  if (XP == 2) printf("  %.1f%% of chunk runs had an X input\n", 100.0 * xruns / ran);
}
