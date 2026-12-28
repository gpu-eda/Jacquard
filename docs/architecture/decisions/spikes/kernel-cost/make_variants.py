"""Turn the simulation kernels into specialisable ones for the kernel bench.

usage: make_variants.py <repo with csrc/> <out dir>

Writes var.cuh (templates) and var.metal (function constants). TIMING and XPROP
switch off that work at compile time. HOT is a probe: every boomerang stage
rereads the first two stages' script, so the block does the same work from a
script small enough to stay in cache. PROBE bit 0 is HOT, bit 1 skips the bit
shuffle, bit 2 the reduction tree, bit 3 every stage's script loads but the last
and bit 4 the global reads. Results with a probe on are meaningless.
"""
import re
import sys
from pathlib import Path

repo, out = Path(sys.argv[1]), Path(sys.argv[2])


def sub(s, pat, rep, n, flags=re.M):
    s, k = re.subn(pat, rep, s, flags=flags)
    assert k == n, (pat, k, n)
    return s


def specialise(s, inits):
    """Edits that apply to both languages. `inits` counts the entry's X initialisers."""
    s = sub(s, r"bool is_x_capable = \(shared_metadata\[8\] != 0\);",
            "const bool is_x_capable = XPROP && (shared_metadata[8] != 0);", 1)
    s = sub(s, r"^( +)(shared_(?:state|writeouts)_x\[\w+(?:\.x)?\] = "
               r"(?:0|t_global_rd_state_x|hier_input_x|tmp_cur_hi_x);)", r"\1if (XPROP) \2", 3 + inits)
    s = sub(s, r"^( +)(shared_(?:writeout_)?arrival\[[^\]]+\] = )", r"\1if (TIMING) \2", 7)
    s = sub(s, r"(arr_[ab]_u32 = )(\w+\(.*\));", r"\1TIMING ? \2 : 0;", 2)
    s = sub(s, r"arrival_state_offset != 0\)", "arrival_state_offset != 0 && TIMING)", 1)
    s = sub(s, r"(clken_perm != 0 && timing_constraints != nullptr)", r"TIMING && \1", 1)
    s = sub(s, r"hi <= (3|7);", r"hi <= ((PROBE & 4) ? 0 : \1);", 2)
    s = sub(s, r"^( +)(for ?\(int gr_i = 0; gr_i < )num_global_read_rounds;",
            r"\1if (PROBE & 16) script_pi += 256 * 2 * num_global_read_rounds;\n"
            r"\1\2((PROBE & 16) ? 0 : num_global_read_rounds);", 1)
    # HOT: redirect the boomerang loop's reads.
    a = s.index("bs_i = 0;")
    a = s.rindex("\n", 0, a) + 1
    s = s[:a] + "    const int stage_base = script_pi;\n" + s[a:]
    a = s.index("script_pi += 256 * 4 * 5;", a)
    b = s.index("hier_flag_xora = ", a)
    b = s.index(";", s.index("256 * 4 * 4", b)) + 1
    loop = s[a:b]
    if "GEMV1_SHUF_INPUT_K_4" in loop:
        loop = sub(loop, r"GEMV1_SHUF_INPUT_K_4\(\d, (t4_\d)\);",
                   r"if (PROBE & 2) hier_input ^= \1.c1 ^ \1.c2 ^ \1.c3 ^ \1.c4; else { \g<0> }", 4)
    else:
        loop = sub(loop, r"SHUF_INPUT_K\(\d, \d, (t4_\d\.c\d)\);",
                   r"if (PROBE & 2) hier_input ^= \1; else { \g<0> }", 16)
    loop = sub(loop, r"(t4_\d(?:\.read\(.*\)| = read_vec4\(.*\)));",
               r"if (!(PROBE & 8) || bs_i + 1 >= num_stages) \1;", 5)
    head = "script_pi += 256 * 4 * 5;"
    rest, n = re.subn(r"script_pi", "rd_pi", loop[len(head):])
    assert n == 5, n
    return (s[:a] + head + "\n      const int rd_pi = ((PROBE & 1) && bs_i + 1 < num_stages)"
            " ? stage_base + ((bs_i + 1) & 1) * 256 * 4 * 5 : script_pi;" + rest + s[b:])


t = "template <bool TIMING, bool XPROP, int PROBE>\n"
s = (repo / "csrc/kernel_v1_impl.cuh").read_text()
s = s[: s.index("// cosim kernels (CUDA/HIP port")]
s = s[: s.rindex("\n//") + 1]
s = specialise(s, 2)
s = sub(s, r"^#include.*\n", "", 6)
s = sub(s, r"^__device__ void simulate_block_v1\(", t + "__device__ void simulate_block_v1(", 1)
s = sub(s, r"^      simulate_block_v1\(", "      simulate_block_v1<TIMING, XPROP, PROBE>(", 1)
s = sub(s, r"^__global__ void simulate_v1_noninteractive_simple_scan\(", t + "__global__ void scan(", 1)
(out / "var.cuh").write_text("#pragma once\nnamespace var {\n" + s + "\n}\n")

s = (repo / "csrc/kernel_v1.metal").read_text()
s = specialise(s, 2)
s = sub(s, r"^using namespace metal;", "using namespace metal;\n"
        "constant bool TIMING [[function_constant(0)]];\n"
        "constant bool XPROP [[function_constant(1)]];\n"
        "constant int PROBE [[function_constant(2)]];", 1)
s += (Path(__file__).parent / "probes.metal").read_text()
(out / "var.metal").write_text(s)
