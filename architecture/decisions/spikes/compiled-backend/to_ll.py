"""Write a generated model's chunks as LLVM IR in SSA form. usage: to_ll.py <dir with model_*.inc> <out dir>"""
import re
import sys
from pathlib import Path

HEAD = """@S = external global [0 x i64]
@N = external global [0 x i64]
@wake = external global [0 x i8]
"""


def convert(src):
    out, tmp = [HEAD], 0

    def new():
        nonlocal tmp
        tmp += 1
        return f"%t{tmp}"

    def operand(iv, name):
        if iv == "POS":
            return f"%{name}"
        r = new()
        out.append(f"{r} = xor i64 %{name}, -1")
        return r

    def slot(arr, i):
        return f"ptr getelementptr inbounds (i8, ptr @{arr}, i64 {int(i) * 8})"

    acc, label = None, 0
    for line in src.splitlines():
        line = line.strip()
        op = line.split("(")[0]
        ops = re.findall(r"(POS|NOT)\((n\d+)\)", line)
        if op == "CHUNK":
            out.append(f"define void @chunk_{re.search(r'[0-9]+', line)[0]}() {{")
        elif line == "}":
            out.append("ret void\n}")
        elif op == "LOAD":
            n, i = re.findall(r"n?\d+", line)
            out.append(f"%{n} = load i64, {slot('S', i)}")
        elif op == "GATE":
            a, b = operand(*ops[0]), operand(*ops[1])
            out.append(f"%{re.search(r'n[0-9]+', line)[0]} = and i64 {a}, {b}")
        elif op == "STORE":
            n, i = re.findall(r"n?\d+", line)
            old, d = new(), new()
            out.append(f"{old} = load i64, {slot('S', i)}\n{d} = xor i64 {old}, %{n}\nstore i64 %{n}, {slot('S', i)}")
            if acc:
                r = new()
                out.append(f"{r} = or i64 {acc}, {d}")
                d = r
            acc = d
        elif op.startswith("END"):
            wakes = re.findall(r"WAKE\((\d+)\)", line)
            if wakes:
                c, label = new(), label + 1
                out.append(f"{c} = icmp ne i64 {acc}, 0\nbr i1 {c}, label %h{label}, label %e{label}\nh{label}:")
                out += [f"store i8 1, ptr getelementptr inbounds (i8, ptr @wake, i64 {w})" for w in wakes]
                out.append(f"br label %e{label}\ne{label}:")
            acc = None
        elif op in ("NEXT", "FLOP"):
            i = re.search(r"\d+", line)[0]
            v = [operand(*o) for o in ops]
            if op == "FLOP":
                a, inv, b, r = new(), new(), new(), new()
                out.append(f"{a} = and i64 {v[0]}, {v[1]}\n{inv} = xor i64 {v[1]}, -1\n{b} = and i64 {v[2]}, {inv}\n{r} = or i64 {a}, {b}")
                v = [r]
            out.append(f"store i64 {v[0]}, {slot('N', i)}")
    return "\n".join(out) + "\n"


dst = Path(sys.argv[2])
dst.mkdir(parents=True, exist_ok=True)
for f in Path(sys.argv[1]).glob("model_*.inc"):
    (dst / f"{f.stem}.ll").write_text(convert(f.read_text()))
