#!/usr/bin/env python3
"""osc-ab.py [PHASES]: does infracfg 0x10001f00 bit 11 (AP2CONN_OSC_EN; our WMT code reads it
as the BT CVSD interrupt mask and warns while it is clear) cost GPS signal? 4.14 has it set
(0x01c01a24), 6.12 clear (0x01c01224). Phases "clear" (as found) and "set"; restored.
(from apll-ab.py) Original: do the audio PLLs cost GPS signal? (from dsi-ab.py) 6.12 leaves APLL1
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
REG, BIT = 0xf00, 1 << 11
FOUND = _rd(REG) & BIT
if FOUND:
    sys.exit("bit 11 already set (0x%08x): nothing done" % _rd(REG))
def force(ph):
    _wr(REG, (_rd(REG) | BIT) if ph == "set" else (_rd(REG) & ~BIT))
def status():
    return "infracfg f00 0x%08x" % _rd(REG)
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
PHASES = sys.argv[1].split(",") if len(sys.argv) > 1 else ["clear", "set", "clear", "set", "clear", "set", "clear"]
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
    force("clear")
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
