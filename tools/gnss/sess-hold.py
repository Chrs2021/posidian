#!/usr/bin/env python3
"""sess-hold.py SECONDS [LABEL]: hold one generated GPS session (modem clock, B -200,
term -350, as the A/B tools) for SECONDS, so that something else can be read
while the receiver runs (connreg.py), then print the records' C/N0 and the
locked satellites' medians. Run as root on the phone. Prints no position."""
import collections, datetime, importlib.util, os, statistics, subprocess, sys, time
LIB = "/usr/local/lib/titan-gnss-open"
def load(n, f):
    s = importlib.util.spec_from_file_location(n, os.path.join(LIB, f)); m = importlib.util.module_from_spec(s); s.loader.exec_module(m); return m
ge = load("gpseph", "gpseph.py"); own02 = load("own02", "own02.py"); sess = load("session", "session.py"); mm = load("mm", "meas-match.py")
ST = "/var/lib/titan-gnss-open"
secs = int(sys.argv[1]); label = sys.argv[2] if len(sys.argv) > 2 else "hold"
lat, lon = map(float, open(os.path.join(ST, "position")).read().split()[:2]); rx = ge.ecef(lat, lon, 0.0)
gnss = ge.load_gnss(os.path.join(ST, "brdc.rnx")); eph = {k[1]: l for k, l in gnss.items() if k[0] == "G"}
lines = []
for T, l in sess.cycles(clock="modem"):
    lines += l
    if T > (secs + 5) * 1000: break
start = time.time() + 2
t0 = ge.gps_seconds(datetime.datetime.fromtimestamp(start, datetime.timezone.utc))
out, _, _ = own02.regenerate(lines, ge, eph, gnss, rx, lat, lon, t0, offset=-350, gps_offset=-350, gps_window=101)
if not any(l.split()[1:2] == ["02"] for l in out):
    sys.exit("no 02 search frames: the orbit file (%s/brdc.rnx) is too old; let the daemon fetch one" % ST)
open("/tmp/%s.script" % label, "w").write("\n".join(out) + "\n")
while time.time() < start: time.sleep(0.02)
print("session started %s" % datetime.datetime.fromtimestamp(start, datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.%f"), flush=True)
subprocess.run(["/usr/local/bin/titan-gps-probe", "/tmp/%s.script" % label, "--seconds", str(secs), "--log", "/tmp/%s.log" % label],
               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
LOCK = (b"\x02\x51", b"\x02\x61")
allv = []; locked = collections.defaultdict(list)
for l in open("/tmp/%s.log" % label):
    f = l.split()
    if len(f) != 4 or f[1] != "29": continue
    pl = bytes.fromhex(f[3]); r = mm.record(pl)
    if not r or r["cn0"] <= 0 or int(f[0]) < 10000: continue
    allv.append(r["cn0"])
    if pl[6:8] in LOCK: locked["%s%d" % r["sat"]].append(r["cn0"])
allv.sort()
print("records %d median %s p90 %s; locked: %s" % (len(allv), "%.1f" % statistics.median(allv) if allv else "-",
      "%d" % allv[int(0.9 * (len(allv) - 1))] if allv else "-",
      " ".join("%s:%.0f" % (s, statistics.median(v)) for s, v in sorted(locked.items()) if len(v) >= 5) or "-"))
