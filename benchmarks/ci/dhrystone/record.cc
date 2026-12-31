// SPDX-License-Identifier: Apache-2.0
// Runs a program on the Verilated Rocket netlist, and records its ports as a VCD.
// Usage: record <program.bin> <cycles> <address to poll, in hex> <out.vcd>
//
// It stands in for Chipyard's test harness. The memory on the AXI port holds the program
// from the start, so nothing is loaded over the serial link. Rocket's boot ROM waits for a
// software interrupt, and one serial message raises it. After that, a read of 8 bytes every
// POLL_CYCLES brings a result out to the ports. A fault that leaves that result alone won't show. Without the reads,
// a program that fits in the caches leaves the ports quiet. The replies are printed.
#include "Vgltop.h"
#include "verilated.h"
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <deque>
#include <fstream>
#include <iterator>
#include <string>
#include <vector>

struct Port { std::string name; int width; void* p; std::string id; uint64_t was = 0; };
static uint64_t get(const Port& p) {
  return p.width <= 8 ? *(CData*)p.p : p.width <= 16 ? *(SData*)p.p : p.width <= 32 ? *(IData*)p.p : *(QData*)p.p;
}

constexpr uint64_t BASE = 0x80000000, SIZE = 1 << 24;
constexpr int PERIOD = 2000, SERIAL_DIVIDE = 5, SERIAL_RISE = 2, SERIAL_FALL = 4, JTAG_CYCLES = 400;
constexpr int RESET_CYCLES = 388, WAKE_CYCLE = 600;
// As in the GEM-dataset recording.
constexpr int READ_LATENCY = 24, POLL_CYCLES = 2500;

int main(int argc, char** argv) {
  if (argc != 5) { fprintf(stderr, "usage: record <program.bin> <cycles> <poll address> <out.vcd>\n"); return 1; }
  std::vector<uint8_t> mem(SIZE);
  std::ifstream bin(argv[1], std::ios::binary);
  std::vector<char> image((std::istreambuf_iterator<char>(bin)), {});
  if (image.empty() || image.size() > SIZE) { fprintf(stderr, "bad program %s\n", argv[1]); return 1; }
  std::copy(image.begin(), image.end(), mem.begin());
  const long cycles = atol(argv[2]);
  const uint64_t poll_address = strtoull(argv[3], 0, 16);
  // Captured from rocket.median.vcd in GEM-dataset: a write of 1 to the CLINT's msip, and the
  // harness's read of `tohost`, with its address replaced.
  const std::vector<uint32_t> wake = {4, 0x8000002, 4, 0, 4, 0x200c00, 4, 9, 4, 0, 4, 0x78};
  const std::vector<uint32_t> poll = {4, uint32_t(poll_address << 2 | 3), 4, uint32_t(poll_address >> 30), 4, 0x800c00};

  VerilatedContext ctx; Vgltop top(&ctx);
  std::vector<Port> ports = {
#define P(n, w, o) {#n, w, &top.n, ""},
#include "ports.inc"
#undef P
  };
  FILE* vcd = fopen(argv[4], "w");
  fprintf(vcd, "$timescale 1ps $end\n$scope module rocket $end\n");
  for (size_t i = 0; i < ports.size(); i++) {
    ports[i].id = std::string(1, char('!' + i));
    const std::string range = ports[i].width > 1 ? " [" + std::to_string(ports[i].width - 1) + ":0]" : "";
    fprintf(vcd, "$var wire %d %s %s%s $end\n", ports[i].width, ports[i].id.c_str(), ports[i].name.c_str(), range.c_str());
  }
  fprintf(vcd, "$upscope $end\n$enddefinitions $end\n");
  bool first = true;
  auto dump = [&](long time) {
    bool stamped = false;
    for (auto& p : ports) {
      const uint64_t v = get(p);
      if (!first && v == p.was) continue;
      if (!stamped) { fprintf(vcd, "#%ld\n", time); stamped = true; }
      p.was = v;
      if (p.width == 1) { fprintf(vcd, "%d%s\n", int(v), p.id.c_str()); continue; }
      std::string bits;
      for (int k = p.width; k-- > 0;) bits += char('0' + (v >> k & 1));
      bits.erase(0, std::min(bits.find('1'), bits.size() - 1));
      fprintf(vcd, "b%s %s\n", bits.c_str(), p.id.c_str());
    }
    first = false;
  };

  struct Burst { uint64_t addr; int left; int id; long ready; };
  std::deque<Burst> reads, writes; std::deque<int> replies;
  std::deque<uint32_t> send;
  auto at = [&](uint64_t addr) { return mem.data() + (((addr - BASE) & ~7ull) % SIZE); };

  top.reset_io = 1; top.uart_0_rxd = 1; top.custom_boot = 0;
  top.axi4_mem_0_bits_ar_ready = top.axi4_mem_0_bits_aw_ready = top.axi4_mem_0_bits_w_ready = 1;
  top.serial_tl_0_out_ready = 1;
  top.eval(); dump(0);
  for (long c = 0; c < cycles; c++) {
    // What each side offers before the edge decides which transfers happen on it.
    const bool ar = top.axi4_mem_0_bits_ar_valid, aw = top.axi4_mem_0_bits_aw_valid;
    const bool w = top.axi4_mem_0_bits_w_valid;
    const bool r = top.axi4_mem_0_bits_r_valid && top.axi4_mem_0_bits_r_ready;
    const bool b = top.axi4_mem_0_bits_b_valid && top.axi4_mem_0_bits_b_ready;
    const Burst new_read{top.axi4_mem_0_bits_ar_bits_addr, top.axi4_mem_0_bits_ar_bits_len + 1, top.axi4_mem_0_bits_ar_bits_id, c + READ_LATENCY};
    const Burst new_write{top.axi4_mem_0_bits_aw_bits_addr, top.axi4_mem_0_bits_aw_bits_len + 1, top.axi4_mem_0_bits_aw_bits_id, 0};
    const uint64_t wdata = top.axi4_mem_0_bits_w_bits_data; const int strb = top.axi4_mem_0_bits_w_bits_strb;
    const bool sent = top.serial_tl_0_in_valid && top.serial_tl_0_in_ready, reply = top.serial_tl_0_out_valid;
    const uint32_t phit = top.serial_tl_0_out_bits_phit;
    const bool reset = top.reset_io;

    const bool serial_rise = c % SERIAL_DIVIDE == SERIAL_RISE;
    top.clock_uncore = 1;
    if (serial_rise) { top.serial_tl_0_clock_in = 1; if (c < JTAG_CYCLES) top.jtag_TCK = !top.jtag_TCK; }
    top.eval();
    if (!reset) {
      if (ar) reads.push_back(new_read);
      if (aw) writes.push_back(new_write);
      if (w) {
        if (writes.empty()) { fprintf(stderr, "write data came before its address at cycle %ld\n", c); return 1; }
        Burst& burst = writes.front();
        for (int k = 0; k < 8; k++) if (strb >> k & 1) at(burst.addr)[k] = wdata >> (8 * k);
        burst.addr += 8;
        if (--burst.left == 0) { replies.push_back(burst.id); writes.pop_front(); }
      }
      if (r) { reads.front().addr += 8; if (--reads.front().left == 0) reads.pop_front(); }
      if (b) replies.pop_front();
    }
    const bool rv = !reads.empty() && c >= reads.front().ready;
    top.axi4_mem_0_bits_r_valid = rv;
    if (rv) {
      uint64_t v = 0; for (int k = 0; k < 8; k++) v |= uint64_t(at(reads.front().addr)[k]) << (8 * k);
      top.axi4_mem_0_bits_r_bits_data = v; top.axi4_mem_0_bits_r_bits_id = reads.front().id;
      top.axi4_mem_0_bits_r_bits_last = reads.front().left == 1;
    }
    top.axi4_mem_0_bits_b_valid = !replies.empty();
    if (!replies.empty()) top.axi4_mem_0_bits_b_bits_id = replies.front();
    if (serial_rise) {
      if (sent) send.pop_front();
      if (reply) printf(" %x", phit);
      const long now = c - SERIAL_RISE;
      if (now == WAKE_CYCLE) { printf("wake:"); send.insert(send.end(), wake.begin(), wake.end()); }
      if (now && now % POLL_CYCLES == 0) { printf("\ncycle %ld:", now); send.insert(send.end(), poll.begin(), poll.end()); }
      top.serial_tl_0_in_valid = !send.empty();
      if (!send.empty()) top.serial_tl_0_in_bits_phit = send.front();
    }
    if (c == RESET_CYCLES) top.reset_io = 0;
    top.eval(); dump(c * PERIOD + PERIOD / 2);
    top.clock_uncore = 0;
    if (c % SERIAL_DIVIDE == SERIAL_FALL) top.serial_tl_0_clock_in = 0;
    top.eval(); dump((c + 1) * PERIOD);
  }
  fclose(vcd);
  printf("\n");
  return 0;
}
