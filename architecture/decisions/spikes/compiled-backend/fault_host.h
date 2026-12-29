// Host side shared by both GPUs: stimulus, faults, and the check against the CPU.
// argv: <design.map> <reference states> <cycles> <thread counts, comma separated>
#include <chrono>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <sstream>
#include <string>
#include <vector>
#include <algorithm>
namespace host {
#include "tables.h"
}
struct Host {
  std::vector<unsigned> inputs, ref; unsigned cycles; std::string list; std::vector<double> t;
  Host(char** a) : cycles(atoi(a[3])), list(a[4]) {
    FILE* f = fopen(a[1], "rb"); uint64_t h[8]; if (!f || fread(h, 8, 8, f) != 8) exit(1);
    fseek(f, 64 + 8 * h[5] + 4 * h[6], SEEK_SET); std::vector<unsigned> st(h[7]); ref.resize(h[7]); FILE* g = fopen(a[2], "rb");
    if (fread(st.data(), 4, h[7], f) != h[7] || !g || fread(ref.data(), 4, h[7], g) != h[7]) exit(1);
    const int w = (host::NIN + 31) / 32; inputs.assign((size_t)cycles * w, 0);
    for (unsigned c = 0; c < cycles; c++) for (int i = 0; i < host::NIN; i++) inputs[c * w + i / 32] |= (st[(size_t)c * host::SLOT + host::in_pos[i] / 32] >> (host::in_pos[i] % 32) & 1u) << (i % 32);
  }
  std::vector<unsigned> sizes() { std::vector<unsigned> v; std::stringstream s(list); std::string x; while (std::getline(s, x, ',')) v.push_back(atoi(x.c_str())); return v; }
  std::vector<unsigned> faults(unsigned T) { std::vector<unsigned> f((size_t)T * LANES * 32); for (size_t k = 0; k < f.size(); k++) f[k] = k % 32 ? k * 7919 % host::NFLOP : ~0u; return f; }
  static double now() { return std::chrono::duration<double, std::micro>(std::chrono::steady_clock::now().time_since_epoch()).count(); }
  void time(double us) { t.push_back(us); }
  // Bit 0 of every word has no fault: it must match the reference.
  void report(unsigned T, const std::vector<unsigned>& s, const std::vector<unsigned>& f) {
    long bad = 0, hit = 0; const size_t words = (size_t)T * LANES;
    auto at = [&](int i, size_t w) { return s[((size_t)i * T + w / LANES) * LANES + w % LANES]; };
    for (int i = 0; i < host::NFLOP; i++) if (unsigned p = host::flop_pos[i]; p != ~0u) for (size_t w = 0; w < words; w++) bad += (at(i, w) & 1) != (ref[(size_t)cycles * host::SLOT + p / 32] >> (p % 32) & 1);
    std::vector<unsigned> d(words); for (int i = 0; i < host::NFLOP; i++) for (size_t w = 0; w < words; w++) { unsigned x = at(i, w); d[w] |= x ^ (0u - (x & 1)); }
    for (unsigned x : d) hit += __builtin_popcount(x);
    std::sort(t.begin(), t.end()); const double us = t[t.size() / 2] / cycles; t.clear();
    printf("lanes %d, %u threads, %zu copies: %.1f us/cycle, %.5f per copy; %ld fault-free flops wrong, %ld faults visible\n", LANES, T, words * 32, us, us / (words * 32), bad, hit); fflush(stdout);
  }
};
