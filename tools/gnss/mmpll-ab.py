#!/usr/bin/env python3
"""mmpll-ab.py [PHASES]: does MMPLL cost GPS signal? One generated session
(modem clock, B -200, term -350) on the phone; in 90 s phases the multimedia
bus clock (topckgen CLK_CFG_0 mm_sel, bits 8-10) is either as 6.12 sets it
(1: MMPLL/7, 450 MHz, MMPLL running) or as the vendor kernel runs it (3:
UNIVPLL/2/2, 312 MHz) with MMPLL's enable bit cleared. Prints each phase's
record C/N0 (all records and locked ones) and restores what it found, also
on errors. Run as root on the phone. Prints no position."""
import collections, datetime, importlib.util, mmap, os, statistics, struct, subprocess, sys, time
LIB = "/usr/local/lib/titan-gnss-open"
def load(n, f):
    s = importlib.util.spec_from_file_location(n, os.path.join(LIB, f)); m = importlib.util.module_from_spec(s); s.loader.exec_module(m); return m
ge = load("gpseph", "gpseph.py"); own02 = load("own02", "own02.py"); sess = load("session", "session.py"); mm = load("mm", "meas-match.py")
TOP, APMIX = 0x10000000, 0x1000C000
CFG0, CFG0_SET, CFG0_CLR, CFG_UPD = 0x40, 0x44, 0x48, 0x004
MMPLL_CON0 = 0x270
fd = os.open("/dev/mem", os.O_RDWR | os.O_SYNC)
top = mmap.mmap(fd, 0x1000, mmap.MAP_SHARED, mmap.PROT_READ | mmap.PROT_WRITE, offset=TOP)
apm = mmap.mmap(fd, 0x1000, mmap.MAP_SHARED, mmap.PROT_READ | mmap.PROT_WRITE, offset=APMIX)
rd = lambda m, o: struct.unpack("<I", m[o:o + 4])[0]
def wr(m, o, v): m[o:o + 4] = struct.pack("<I", v)
def state():
    return (rd(top, CFG0) >> 8) & 7, rd(apm, MMPLL_CON0) & 1
def set_mux(sel):
    wr(top, CFG0_CLR, 7 << 8); wr(top, CFG0_SET, sel << 8); wr(top, CFG_UPD, 1 << 1)
def vendor():
    set_mux(3); time.sleep(0.01)
    wr(apm, MMPLL_CON0, rd(apm, MMPLL_CON0) & ~1)
def restore(mux0, en0):
    if en0: wr(apm, MMPLL_CON0, rd(apm, MMPLL_CON0) | 1); time.sleep(0.01)
    set_mux(mux0)
mux0, en0 = state()
print("found mm_sel %d, MMPLL %s" % (mux0, "on" if en0 else "off"), flush=True)
if (mux0, en0) != (1, 1):
    sys.exit("not the state this test expects (mm_sel 1, MMPLL on): nothing done")
ST = "/var/lib/titan-gnss-open"
lat, lon = map(float, open(os.path.join(ST, "position")).read().split()[:2]); rx = ge.ecef(lat, lon, 0.0)
gnss = ge.load_gnss(os.path.join(ST, "brdc.rnx")); eph = {k[1]: l for k, l in gnss.items() if k[0] == "G"}
PHASES = sys.argv[1].split(",") if len(sys.argv) > 1 else ["base", "vendor", "base", "vendor", "base", "vendor", "base"]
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
open("/tmp/mm.script", "w").write("\n".join(out) + "\n")
while time.time() < start: time.sleep(0.02)
p = subprocess.Popen(["/usr/local/bin/titan-gps-probe", "/tmp/mm.script", "--seconds", str(secs), "--log", "/tmp/mm.log"],
                     stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
t_start = time.time()
try:
    for i, ph in enumerate(PHASES):
        while time.time() < t_start + i * PH: time.sleep(0.2)
        if ph == "vendor": vendor()
        else: restore(mux0, en0)
        s = state()
        print("%5.0f s  %-6s  mm_sel %d MMPLL %s" % (time.time() - t_start, ph, s[0], "on" if s[1] else "off"), flush=True)
    p.wait()
finally:
    restore(mux0, en0)
    print("restored: mm_sel %d MMPLL %s" % (state()[0], "on" if state()[1] else "off"), flush=True)
LOCK = (b"\x02\x51", b"\x02\x61")
allv = collections.defaultdict(list); locked = collections.defaultdict(lambda: collections.defaultdict(list))
for l in open("/tmp/mm.log"):
    f = l.split()
    if len(f) != 4 or f[1] != "29": continue
    ms = int(f[0]); pl = bytes.fromhex(f[3]); r = mm.record(pl)
    if not r or r["cn0"] <= 0: continue
    k = ms // (PH * 1000)
    if k >= len(PHASES) or ms - k * PH * 1000 < 10000: continue
    allv[k].append(r["cn0"])
    if pl[6:8] in LOCK: locked["%s%d" % r["sat"]][k].append(r["cn0"])
print("phase   records median  p90  locked satellites (median C/N0)")
for k, ph in enumerate(PHASES):
    v = sorted(allv[k])
    ls = " ".join("%s:%.0f" % (s, statistics.median(d[k])) for s, d in sorted(locked.items()) if len(d.get(k, [])) >= 5)
    print("%-7s %7d %6s %4s  %s" % (ph, len(v), "%.1f" % statistics.median(v) if v else "-",
                                   "%d" % v[int(0.9 * (len(v) - 1))] if v else "-", ls or "-"))
