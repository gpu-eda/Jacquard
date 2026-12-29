#!/usr/bin/env python3
"""Peak voltage at a chip-select pad for a short pulse on its input, from the PDK's transistor netlist.

python3 pad.py PDK_DIR     (PDK_DIR is .../gf180mcuD; needs ngspice)
"""

import re
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

pdk = Path(sys.argv[1])
tech = pdk / "libs.tech/ngspice"
sub = re.search(
    r"^\.SUBCKT gf180mcu_fd_io__bi_24t .*?^\.ENDS[^\n]*",
    (pdk / "libs.ref/gf180mcu_fd_io/spice/gf180mcu_fd_io.spice").read_text(),
    re.M | re.S,
)[0]
sub, n = re.subn(r"^X\d+ DVDD DVSS cap_nmos_06v0 .*\n", "", sub, flags=re.M)
assert (
    n == 2
)  # supply decoupling, which ideal supplies don't need and ngspice can't parse
Path("pad.spice").write_text(sub + "\n")
Path(".spiceinit").write_text("set ngbehavior=hsa\nset ng_nomodcheck\n")
# corner: model sections, supply, temperature, input edge (ns), pulse widths from the replay plus a long one
CORNERS = {
    "tt": ("typical", "typical", 5.0, 25, 0.15, (0.5, 0.65, 0.72, 0.88, 5)),
    "ff": ("ff", "ff", 5.5, -40, 0.1, (0.32, 0.45, 0.56, 5)),
    "ss": ("ss", "ss", 4.5, 125, 0.25, (0.88, 1.3, 1.63, 5)),
}


def run(job):
    cn, load, w, up = job
    mos, r, v, temp, tr, _ = CORNERS[cn]
    lo, hi = (0, v) if up else (v, 0)
    deck = f"""pad pulse
.include {tech}/design.ngspice
.lib {tech}/sm141064.ngspice {mos}
.lib {tech}/sm141064.ngspice res_{r}
.lib {tech}/sm141064.ngspice diode_{r}
.lib {tech}/sm141064.ngspice moscap_{r}
.include pad.spice
.temp {temp}
Vd vdd 0 {v}
Vio dvdd 0 {v}
Va a 0 PULSE({lo} {hi} 10n {tr}n {tr}n {w - tr}n 1)
Xp a 0 dvdd 0 0 vdd pad 0 0 0 vdd 0 y gf180mcu_fd_io__bi_24t
Cl pad 0 {load}p
.options method=gear
.tran 0.02n 30n
.control
run
meas tran hi MAX v(pad) from=9.9n to=30n
meas tran lo MIN v(pad) from=9.9n to=30n
meas tran st FIND v(pad) at=9.9n
quit
.endc
.end
"""
    f = Path(f"{cn}_{load}_{w}_{int(up)}.sp")
    f.write_text(deck)
    o = subprocess.run(
        ["ngspice", "-b", str(f)], capture_output=True, text=True, timeout=100
    )
    m = {k: float(x) for k, x in re.findall(r"^(hi|lo|st)\s*=\s*(\S+)", o.stdout, re.M)}
    if len(m) != 3 or "aborted" in o.stdout + o.stderr:
        return job, None, (o.stdout + o.stderr)[-800:]
    return job, (m["hi"] if up else m["lo"], m["st"], v), ""


jobs = [
    (c, load, w, up)
    for c in CORNERS
    for load in (0.0729, 5, 15)
    for w in CORNERS[c][5]
    for up in (True, False)
]
if len(sys.argv) > 2:
    jobs = jobs[:1]
with ThreadPoolExecutor(6) as ex:
    res = list(ex.map(run, jobs))
bad = [r for r in res if r[1] is None]
for b in bad:
    print(
        "FAILED", b[0], [line for line in b[2].splitlines() if "Timestep" in line][-1:]
    )
res = [r for r in res if r[1]]
print(
    "corner load_pF width_ns  high pulse on a low pad: peak V   low pulse on a high pad: lowest V  (supply)"
)
d = {r[0]: r[1] for r in res}
for c in CORNERS:
    for load in (0.0729, 5, 15):
        for w in CORNERS[c][5]:
            if (c, load, w, True) in d and (c, load, w, False) in d:
                a, b = d[c, load, w, True], d[c, load, w, False]
                assert abs(a[1]) < 0.05 and abs(b[1] - b[2]) < 0.05, (a, b)
                print(f"{c:4} {load:6} {w:5}   {a[0]:6.2f}   {b[0]:6.2f}   ({a[2]})")
