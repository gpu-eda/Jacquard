// Drives the compiled C64 with Jacquard's memory models and raster sink, on
// cosim's own edge schedule. usage: c64 <edges> <rom image> <SPIKE lines from cosim> [first timed edge] [fault seed]
#include "sim.h"
#include "spiflash_model.h"
#include "peripherals/raster_sink.h"
#include <map>
#include <unordered_map>
int main(int argc, char** argv) {
  const long edges = atol(argv[1]), warm = argc > 4 ? atol(argv[4]) : 0;
  std::vector<uint8_t> rom(20480); FILE* f = fopen(argv[2], "rb"); if (!f || fread(rom.data(), 1, rom.size(), f) != rom.size()) return printf("bad rom\n"), 1;
  std::unordered_map<uint32_t, uint32_t> ins, outs;  // state position -> S index (outs: << 1 | invert)
  for (int i = 0; i < NIN; i++) ins[in_pos[i]] = in_s[i];
  for (size_t i = 0; i < sizeof out_s / 4; i++) outs[out_pos[i]] = out_s[i];
  for (uint32_t i = 0; i < NFLOP; i++) if (flop_pos[i] != 0xFFFFFFFF) outs[flop_pos[i]] = i << 1;
  std::vector<std::vector<std::pair<uint32_t, bool>>> ops; std::map<int, uint32_t> pin_in, pin_out; uint32_t rst_s = 0, ras[7];
  FILE* g = fopen(argv[3], "r"); char line[256]; int a; unsigned p, v, d[4];
  while (fgets(line, sizeof line, g)) {
    if (sscanf(line, "SPIKE op %d %u %u", &a, &p, &v) == 3) { if ((int)ops.size() <= a) ops.resize(a + 1); if (ins.count(p)) ops[a].push_back({ins[p], v != 0}); }
    else if (sscanf(line, "SPIKE reset %u", &p) == 1) rst_s = ins.at(p);
    else if (sscanf(line, "SPIKE in %d %u", &a, &p) == 2) { if (ins.count(p)) pin_in[a] = ins[p]; }
    else if (sscanf(line, "SPIKE out %d %u", &a, &p) == 2) pin_out[a] = outs.at(p);
    else if (sscanf(line, "SPIKE raster %u %u %u 4 [%u, %u, %u, %u]", ras, ras + 1, ras + 2, d, d + 1, d + 2, d + 3) == 7) for (int i = 0; i < 4; i++) ras[3 + i] = d[i];
  }
  for (auto& r : ras) r = outs.at(r);
  auto get = [&](uint32_t s) { return (uint32_t)bit(in(s), 0); };
  auto set = [&](uint32_t s, bool b) { if (bit(val(S[s]), 0) != (int)b) { S[s] = known(b); wake_users(s); } };
  SpiFlashModel* psram = spiflash_new(65536); spiflash_set_ram_mode(psram, 1, 0x35, 0x38, 6);
  SpiFlashModel* flash = spiflash_new(65536); spiflash_set_ram_mode(flash, 1, 0x38, 0x38, 6); spiflash_load(flash, rom.data(), rom.size(), 0);
  static RasterSinkState rs; rs.prev_strobe = rs.prev_hsync = rs.prev_vsync = 1;
  static RasterSinkParamsAll rp; rp.n_sinks = 1; auto& r = rp.sinks[0];
  r.state_size = 1; r.strobe_pos = 0; r.hsync_pos = 1; r.vsync_pos = 2; r.n_data = 4; r.max_width = 520; r.max_height = 320; r.min_pixels = 100000;
  for (int i = 0; i < 4; i++) r.data_pos[i] = 3 + i;
  std::vector<uint8_t> px(8 * 520 * 320); uint32_t st[2] = {0}, done = 0; uint8_t din = 0xf;
  reset_model(); const bool fault = argc > 5; if (fault) inject(atoi(argv[5]));
  auto t0 = std::chrono::steady_clock::now(); long toggles = 0;
  for (long e = 0; e < edges; e++) {
    if (e == warm) t0 = std::chrono::steady_clock::now(), ran = ram_visits = 0;
    const bool rst = e < 40;
    for (auto [s, b] : ops[e % ops.size()]) if (s != rst_s && !(s == pin_in[35] || s == pin_in[36] || s == pin_in[37] || s == pin_in[38])) set(s, b);
    set(rst_s, !rst); for (int i = 0; i < 4; i++) set(pin_in[35 + i], din >> i & 1);
    step();
    const int sck = get(pin_out[34]), c0 = get(pin_out[33]), c1 = get(pin_out[39]); uint8_t q = 0;
    for (int i = 0; i < 4; i++) q |= get(pin_out[35 + i]) << i;
    const uint8_t x = spiflash_edge_step(psram, sck, c0, q, rst), y = spiflash_edge_step(flash, sck, c1, q, rst);
    din = !c0 ? x : !c1 ? y : 0xf;
    st[1] = 0; for (int i = 0; i < 7; i++) st[1] |= get(ras[i]) << i;
    jq_raster_step_all(st, &rs, &rp, px.data());
    if (rs.frames != done) {
      auto& h = rs.headers[done % 8]; uint32_t crc = ~0u; const uint8_t* q = px.data() + (done % 8) * 520 * 320;
      for (uint32_t y = 0; y < h.height; y++) for (uint32_t x = 0; x < h.width; x++) { crc ^= q[y * 520 + x]; for (int k = 0; k < 8; k++) crc = crc >> 1 ^ (0xEDB88320u & -(crc & 1)); }
      printf("frame %u end_edge %llu %ux%u crc32 %08x\n", done, (unsigned long long)h.end_edge, h.width, h.height, ~crc); done++;
    }
  }
  const double us = std::chrono::duration<double, std::micro>(std::chrono::steady_clock::now() - t0).count() / (edges - warm);
#if XP
  long xs = 0; for (int i = 0; i < NFLOP; i++) xs += bit(S[i].x, 0); printf("%ld flops still X; ", xs);
#endif
  if (fault) printf("%d of %d faults changed another flop; %.5f us/edge per copy; ", detected(), COPIES - 1, us / COPIES);
  printf("XP=%d EVENT=%d: %.4f us/edge over %ld edges; chunks run %.1f%%, RAM visits/edge %.2f\n", XP, EVENT, us, edges - warm, EVENT ? 100.0 * ran / int(NCHUNK) / (edges - warm) : 100.0, (double)ram_visits / (edges - warm));
}
