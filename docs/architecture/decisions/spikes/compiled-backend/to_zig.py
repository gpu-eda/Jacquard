"""Write a generated model's chunks as Zig. usage: to_zig.py <dir with model_*.inc> <out dir>"""
import re
import sys
from pathlib import Path

HEAD = "extern var S: [1 << 24]u64;\nextern var N: [1 << 24]u64;\nextern var wake: [1 << 24]u8;\n"


def operand(m):
    return ("~" if m[1] == "NOT" else "") + m[2]


def convert(src):
    out, block = [HEAD], 0
    for line in src.splitlines():
        line = line.strip()
        op = line.split("(")[0]
        v = [operand(m) for m in re.finditer(r"(POS|NOT)\((n\d+)\)", line)]
        k = re.findall(r"\d+", line)
        if op == "CHUNK":
            out.append(f"export fn chunk_{k[0]}() void {{")
        elif line == "}":
            out.append("}")
        elif op == "LOAD":
            out.append(f"const n{k[0]} = S[{k[1]}];")
        elif op == "GATE":
            out.append(f"const n{k[0]} = {v[0]} & {v[1]};")
        elif op == "BEGIN":
            block += 1
            out.append(f"var acc{block}: u64 = 0;")
        elif op == "STORE":
            out.append(f"acc{block} |= S[{k[1]}] ^ n{k[0]}; S[{k[1]}] = n{k[0]};")
        elif op.startswith("END"):
            out.append(f"if (acc{block} != 0) {{ " + " ".join(f"wake[{w}] = 1;" for w in k) + " }")
        elif op == "NEXT":
            out.append(f"N[{k[0]}] = {v[0]};")
        elif op == "FLOP":
            out.append(f"N[{k[0]}] = ({v[0]} & {v[1]}) | ({v[2]} & ~({v[1]}));")
    return "\n".join(out) + "\n"


dst = Path(sys.argv[2])
dst.mkdir(parents=True, exist_ok=True)
for f in Path(sys.argv[1]).glob("model_*.inc"):
    (dst / f"{f.stem}.zig").write_text(convert(f.read_text()))
