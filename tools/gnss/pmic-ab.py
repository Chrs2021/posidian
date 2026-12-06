"""regtest.py: one generated session (modem clock, B -200, term -350), PMIC
settings switched in 90 s phases; per phase each locked satellite's median
C/N0. Restores the registers it found. Prints no position."""
import collections, datetime, importlib.util, os, re, statistics, subprocess, sys, time
LIB = "/usr/local/lib/titan-gnss-open"
def load(n, f):
    s = importlib.util.spec_from_file_location(n, os.path.join(LIB, f)); m = importlib.util.module_from_spec(s); s.loader.exec_module(m); return m
ge = load("gpseph", "gpseph.py"); own02 = load("own02", "own02.py"); sess = load("session", "session.py"); mm = load("mm", "meas-match.py")
ST = "/var/lib/titan-gnss-open"
lat, lon = map(float, open(os.path.join(ST, "position")).read().split()[:2]); rx = ge.ecef(lat, lon, 0.0)
gnss = ge.load_gnss(os.path.join(ST, "brdc.rnx")); eph = {k[1]: l for k, l in gnss.items() if k[0] == "G"}
CW11, VXO = 0x7a2, 0x1e24
def poke(reg, val=None):
    a = ["insmod", "/root/pmicpoke.ko", "reg=0x%x" % reg] + (["val=0x%x" % val, "write=1"] if val is not None else [])
    subprocess.run(a, capture_output=True)
    for l in reversed(subprocess.run(["dmesg"], capture_output=True, text=True).stdout.splitlines()):
        m = re.search(r"pmicpoke.*0x%04x.*?(0x[0-9a-f]+)\s*$" % reg, l)
        if m: return int(m.group(1), 16)
orig = {CW11: poke(CW11), VXO: poke(VXO)}
print("found CW11 0x%04x VXO22_ANA_CON0 0x%04x" % (orig[CW11], orig[VXO]), flush=True)
SET = {"base": {}, "ext7off": {CW11: orig[CW11] & ~0x2000}, "vocal4": {VXO: (orig[VXO] & ~0xf) | 4},
       "both": {CW11: orig[CW11] & ~0x2000, VXO: (orig[VXO] & ~0xf) | 4}, "cpu1014": {}}
PHASES = sys.argv[1].split(",") if len(sys.argv) > 1 else ["base", "ext7off", "base", "vocal4", "base", "both", "base"]
POL = ["/sys/devices/system/cpu/cpufreq/policy0", "/sys/devices/system/cpu/cpufreq/policy4"]
CPU0 = {p: (open(p + "/scaling_min_freq").read().strip(), open(p + "/scaling_max_freq").read().strip()) for p in POL}
def cpu(pin):
    for p in POL:
        lo, hi = ("1014000", "1014000") if pin else CPU0[p]
        for f, v in (("scaling_min_freq", "0"), ("scaling_max_freq", hi), ("scaling_min_freq", lo)):
            try: open(p + "/" + f, "w").write(v)
            except OSError: pass
PH = 90
secs = PH * len(PHASES) + 5
lines = []
for T, l in sess.cycles(clock="modem"):
    lines += l
    if T > (secs + 5) * 1000: break
start = time.time() + 2
t0 = ge.gps_seconds(datetime.datetime.fromtimestamp(start, datetime.timezone.utc))
out, _, _ = own02.regenerate(lines, ge, eph, gnss, rx, lat, lon, t0, offset=-350, gps_offset=-350, gps_window=101)
if not any(l.split()[1:2] == ["02"] for l in out):
    sys.exit("no 02 search frames: the orbit file (%s/brdc.rnx) is too old; let the daemon fetch one" % ST)
open("/tmp/rt.script", "w").write("\n".join(out) + "\n")
while time.time() < start: time.sleep(0.02)
p = subprocess.Popen(["/usr/local/bin/titan-gps-probe", "/tmp/rt.script", "--seconds", str(secs), "--log", "/tmp/rt.log"],
                     stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
t_start = time.time()
marks = []
try:
    for i, ph in enumerate(PHASES):
        while time.time() < t_start + i * PH: time.sleep(0.2)
        want = dict(orig); want.update(SET[ph])
        for r, v in want.items(): poke(r, v)
        cpu(ph == "cpu1014")
        marks.append(((time.time() - t_start) * 1000, ph))
        print("%6.0f s  %s  CW11 0x%04x VXO 0x%04x" % (time.time() - t_start, ph, poke(CW11), poke(VXO)), flush=True)
    p.wait()
finally:
    for r, v in orig.items(): poke(r, v)
    cpu(False)
    print("restored CW11 0x%04x VXO22_ANA_CON0 0x%04x" % (poke(CW11), poke(VXO)), flush=True)
LOCK = (b"\x02\x51", b"\x02\x61")
cn = collections.defaultdict(lambda: collections.defaultdict(list))
for l in open("/tmp/rt.log"):
    f = l.split()
    if len(f) != 4 or f[1] != "29": continue
    ms = int(f[0]); r = mm.record(bytes.fromhex(f[3]))
    if not r or bytes.fromhex(f[3])[6:8] not in LOCK: continue
    k = max((i for i, (m, _) in enumerate(marks) if ms >= m + 10000), default=None)   # skip 10 s after each switch
    if k is None or ms > marks[k][0] + PH * 1000: continue
    cn["%s%d" % r["sat"]][k].append(r["cn0"])
print("median C/N0 by phase (10 s after each switch skipped):")
print("      " + " ".join("%7s" % ph for _, ph in marks))
for s, d in sorted(cn.items()):
    print("%-5s " % s + " ".join("%7s" % ("%.1f" % statistics.median(d[i]) if len(d.get(i, [])) >= 5 else "-") for i in range(len(marks))))
