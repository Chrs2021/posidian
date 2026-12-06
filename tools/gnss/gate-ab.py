#!/usr/bin/env python3
"""gate-ab.py [PHASES]: do infra clocks that 4.14 gates and 6.12 leaves running (clk_ignore_unused)
cost GPS signal? Only gates no 6.12 driver holds (enable count 0; see
out/mainline/captures/hw-1114/infra-gates.txt), in two groups: "A" plainly idle peripherals,
"AB" those plus the SD/eMMC self clocks, gce_26m, cpum, uart1. Gating them is what the clock
framework already believes (it would ungate on a driver's request). "base" ungates exactly the
bits this run gated; so does the end. (from apll-ab.py)
Original: do the audio PLLs cost GPS signal? (from dsi-ab.py) 6.12 leaves APLL1
(180.6336 MHz) and APLL2 (196.608 MHz from 3145.728 MHz: 8 x 196.608 = 3145.728 / 2 =
1572.864 MHz, 2.56 MHz under L1) running from the bootloader (clk_ignore_unused; nothing
uses them); 4.14 has them off. Phases "on" (as found) and "off" (CON0 bit 0 cleared at
apmixedsys 0x2a0 and 0x2b4); "on" restored at the end.
Original: does the display link rate cost GPS signal? (from ddr-ab.py) Phases
"ours" (6.12's 449.4 Mbps, CON0 0x8a440e7e: its clock's 7th harmonic 2.6 MHz under L1) and
"vendor" (460.0 Mbps, CON0 0x8d89d89d, as the 4.14 kernel drives the panel), set live in the
display PHY PLL (0x11E50000) as the vendor's mipi_clk_change does; "ours" restored at the end.
Original: does the DRAM rate cost GPS signal? On the vendor 4.14
kernel, one generated session (modem clock, B -200, term -350); in 90 s phases
the vcore/DRAM operating point is forced through
/sys/power/vcorefs/vcore_debug ("force N"; "force -1" releases it): on this
phone opp0 is DRAM 3600 Mbps, opp1 and opp2 3200, opp3 1600 ("free" releases). Prints each phase's record C/N0 (all records and
locked ones) and releases the forced point at the end. Run as root on the
phone. Prints no position."""
import collections, datetime, importlib.util, os, statistics, subprocess, sys, time
LIB = "/usr/local/lib/titan-gnss-open"
def load(n, f):
    s = importlib.util.spec_from_file_location(n, os.path.join(LIB, f)); m = importlib.util.module_from_spec(s); s.loader.exec_module(m); return m
ge = load("gpseph", "gpseph.py"); own02 = load("own02", "own02.py"); sess = load("session", "session.py"); mm = load("mm", "meas-match.py")
FORCE = "/sys/power/vcorefs/vcore_debug"
import mmap, struct
_fd = os.open("/dev/mem", os.O_RDWR | os.O_SYNC)
_m = mmap.mmap(_fd, 0x1000, mmap.MAP_SHARED, mmap.PROT_READ | mmap.PROT_WRITE, offset=0x10001000)
_rd = lambda o: struct.unpack("<I", _m[o:o + 4])[0]
def _wr(o, v): _m[o:o + 4] = struct.pack("<I", v)
REGS = {0: (0x80, 0x84, 0x90), 1: (0x88, 0x8c, 0x94), 2: (0xa4, 0xa8, 0xac), 3: (0xc0, 0xc4, 0xc8)}
A = [(0, 8), (0, 15), (0, 16), (0, 17), (0, 18), (0, 19), (0, 21), (0, 24), (0, 25), (1, 1), (2, 0),
     (2, 6), (2, 7), (2, 9), (2, 10), (2, 18), (2, 22), (2, 24), (2, 25), (2, 26), (3, 22), (3, 23)]
B = [(3, 0), (3, 1), (3, 2), (3, 7), (3, 8), (0, 27), (1, 11), (0, 23)]
# only gates running now (status bit 0)
RUNNING = {gb for gb in A + B if not (_rd(REGS[gb[0]][2]) >> gb[1]) & 1}
GATED = set()
def force(ph):
    want = set(A) if ph == "A" else set(A + B) if ph == "AB" else set()
    want &= RUNNING
    for g, b in sorted(GATED - want): _wr(REGS[g][1], 1 << b)
    for g, b in sorted(want - GATED): _wr(REGS[g][0], 1 << b)
    GATED.clear(); GATED.update(want)
def status():
    return "gated %d of %d candidates; sta 90 %08x 94 %08x ac %08x c8 %08x" % ((len(GATED), len(RUNNING)) + tuple(_rd(REGS[g][2]) for g in range(4)))
def status_old():
    out = []
    try:
        for l in open(FORCE):
            if l.startswith(("hw_opp", "sw_opp", "[ddr", "[vcore] uv")):
                out.append(" ".join(l.split()))
    except OSError:
        pass
    return " | ".join(out)
ST = "/var/lib/titan-gnss-open"
lat, lon = map(float, open(os.path.join(ST, "position")).read().split()[:2]); rx = ge.ecef(lat, lon, 0.0)
gnss = ge.load_gnss(os.path.join(ST, "brdc.rnx")); eph = {k[1]: l for k, l in gnss.items() if k[0] == "G"}
PHASES = sys.argv[1].split(",") if len(sys.argv) > 1 else ["base", "A", "base", "AB", "base", "AB", "base"]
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
open("/tmp/ddr.script", "w").write("\n".join(out) + "\n")
while time.time() < start: time.sleep(0.02)
p = subprocess.Popen(["/usr/local/bin/titan-gps-probe", "/tmp/ddr.script", "--seconds", str(secs), "--log", "/tmp/ddr.log"],
                     stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
t_start = time.time()
try:
    for i, ph in enumerate(PHASES):
        while time.time() < t_start + i * PH: time.sleep(0.2)
        force(ph); time.sleep(1)
        print("%5.0f s  %-5s %s" % (time.time() - t_start, ph, status()), flush=True)
    p.wait()
finally:
    force("base")
    print("restored: " + status(), flush=True)
LOCK = (b"\x02\x51", b"\x02\x61")
allv = collections.defaultdict(list); locked = collections.defaultdict(lambda: collections.defaultdict(list))
for l in open("/tmp/ddr.log"):
    f = l.split()
    if len(f) != 4 or f[1] != "29": continue
    ms = int(f[0]); pl = bytes.fromhex(f[3]); r = mm.record(pl)
    if not r or r["cn0"] <= 0: continue
    k = ms // (PH * 1000)
    if k >= len(PHASES) or ms - k * PH * 1000 < 10000: continue
    allv[k].append(r["cn0"])
    if pl[6:8] in LOCK: locked["%s%d" % r["sat"]][k].append(r["cn0"])
print("phase  records median  p90  locked satellites (median C/N0)")
for k, ph in enumerate(PHASES):
    v = sorted(allv[k])
    ls = " ".join("%s:%.0f" % (s, statistics.median(d[k])) for s, d in sorted(locked.items()) if len(d.get(k, [])) >= 5)
    print("%-6s %7d %6s %4s  %s" % (ph, len(v), "%.1f" % statistics.median(v) if v else "-",
                                   "%d" % v[int(0.9 * (len(v) - 1))] if v else "-", ls or "-"))
