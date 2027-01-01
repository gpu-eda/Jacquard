// SPDX-License-Identifier: Apache-2.0
// Replays a VCD's input ports into a Verilated netlist, then times it.
// Usage: sim <vcd> <scope, e.g. TOP.a.b> <clock,clock...> <timestamps> <threads> [check|rows]
// "check" compares the outputs with those in the VCD. "rows" prints them after each rising clock
// edge, as the bits of every output port in order.
#include "Vgltop.h"
#include "verilated.h"
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <fstream>
#include <map>
#include <sstream>
#include <string>
#include <unistd.h>
#include <vector>
struct Port { std::string name; int width; bool out; void* p; bool clk = false; uint64_t want = 0; bool known = false; };
static uint64_t get(const Port& p) {
  return p.width <= 8 ? *(CData*)p.p : p.width <= 16 ? *(SData*)p.p : p.width <= 32 ? *(IData*)p.p : *(QData*)p.p;
}
static void put(const Port& p, uint64_t v) {
  if (p.width <= 8) *(CData*)p.p = v; else if (p.width <= 16) *(SData*)p.p = v;
  else if (p.width <= 32) *(IData*)p.p = v; else *(QData*)p.p = v;
}
struct Change { int port; uint64_t v; bool x; };
struct Step { std::vector<Change> clk, data, out; };
int main(int argc, char** argv) {
  VerilatedContext ctx; ctx.commandArgs(argc, argv); ctx.threads(atoi(argv[5]));
  Vgltop top(&ctx);
  std::vector<Port> ports = {
#define P(n, w, o) {#n, w, o != 0, &top.n},
#include "ports.inc"
#undef P
  };
  const std::string mode = argc > 6 ? argv[6] : ""; const bool check = mode == "check", rows = mode == "rows"; const size_t limit = strtoull(argv[4], 0, 0);
  { std::stringstream c(argv[3]); std::string t; while (std::getline(c, t, ',')) { bool ok = false; for (auto& p : ports) if (p.name == t) p.clk = ok = true; if (!ok) { printf("no clock %s\n", t.c_str()); return 1; } } }
  std::ifstream f(argv[1]); std::string line; std::vector<std::string> scope; std::map<std::string, std::vector<int>> ids; std::vector<bool> found(ports.size());
  auto path = [&] { std::string s; for (auto& x : scope) s += (s.empty() ? "" : ".") + x; return s; };
  while (std::getline(f, line)) {
    std::stringstream ss(line); std::string k, a, b, c, d; ss >> k;
    if (k == "$scope") { ss >> a >> b; scope.push_back(b); }
    else if (k == "$upscope") scope.pop_back();
    else if (k == "$enddefinitions") break;
    else if (k == "$var" && path() == argv[2]) { ss >> a >> b >> c >> d; for (size_t i = 0; i < ports.size(); i++) if (ports[i].name == d) { ids[c].push_back(i); found[i] = true; } }
  }
  for (size_t i = 0; i < ports.size(); i++) if (!found[i]) printf("not in VCD: %s\n", ports[i].name.c_str());
  std::vector<Step> steps; Step cur; size_t stamps = 0;
  auto flush = [&] { if (!cur.clk.empty() || !cur.data.empty() || !cur.out.empty()) steps.push_back(cur); cur = Step(); };
  while (stamps <= limit && std::getline(f, line)) {
    if (line.empty()) continue;
    if (line[0] == '#') { flush(); stamps++; continue; }
    std::string id; uint64_t v = 0; bool x = false;
    if (line[0] == 'b') { size_t sp = line.find(' '); id = line.substr(sp + 1); for (size_t i = 1; i < sp; i++) { v = v << 1 | (line[i] == '1'); x |= line[i] != '0' && line[i] != '1'; } }
    else if (strchr("01xz", line[0])) { id = line.substr(1); v = line[0] == '1'; x = line[0] == 'x' || line[0] == 'z'; }
    else continue;
    auto it = ids.find(id); if (it == ids.end()) continue;
    for (int i : it->second) (ports[i].out ? cur.out : ports[i].clk ? cur.clk : cur.data).push_back({i, v, x});
  }
  flush();
  // By default a clock edge sees the data from before its timestamp, as flops do.
  // INPUTS_FIRST=1 is for a testbench that sets inputs, then raises the clock.
  const bool inputs_first = getenv("INPUTS_FIRST") != nullptr;
  uint64_t evals = 0, compared = 0, bad = 0; std::map<std::string, int> badports; std::map<std::string, size_t> last;
  top.eval();
  auto t0 = std::chrono::steady_clock::now();
  // BUSY_FROM=n also times the steps from n on, for a stimulus that starts idle.
  const char* bf = getenv("BUSY_FROM"); const size_t busy_from = bf ? strtoull(bf, 0, 0) : 0;
  auto tb = t0; uint64_t evals_b = 0;
  for (auto& s : steps) {
    if (busy_from && size_t(&s - &steps[0]) == busy_from) { tb = std::chrono::steady_clock::now(); evals_b = evals; }
    if (inputs_first) for (auto& c : s.data) put(ports[c.port], c.v);
    if (!s.clk.empty()) {
      for (auto& c : s.clk) put(ports[c.port], c.v);
      top.eval(); evals++;
      if (rows && s.clk[0].v) {
        std::string row = "row ";
        for (auto& p : ports) if (p.out) for (int i = p.width; i-- > 0;) row += '0' + (get(p) >> i & 1);
        puts(row.c_str());
      }
    }
    for (auto& c : s.data) put(ports[c.port], c.v);
    if (check) {
      // Settle on this timestamp's inputs, then compare with its outputs.
      top.eval();
      for (auto& c : s.out) { ports[c.port].want = c.v; ports[c.port].known = !c.x; }
      for (auto& p : ports) if (p.out && p.known) { compared++; if (get(p) != p.want) { bad++; badports[p.name]++; last[p.name] = &s - &steps[0]; } }
    }
  }
  const auto t_end = std::chrono::steady_clock::now();
  const double sec = std::chrono::duration<double>(t_end - t0).count();
  if (check) { printf("check: %llu of %llu output samples differ\n", (unsigned long long)bad, (unsigned long long)compared); for (auto& b : badports) printf("  %s %d, last at step %zu of %zu\n", b.first.c_str(), b.second, last[b.first], steps.size()); }
  printf("%llu evals %.3f s %.2f us/eval threads %s\n", (unsigned long long)evals, sec, sec / evals * 1e6, argv[5]);
  if (busy_from) printf("  from step %zu: %.2f us/eval\n", busy_from, std::chrono::duration<double>(t_end - tb).count() / (evals - evals_b) * 1e6);
  fflush(stdout); _exit(0);
}
