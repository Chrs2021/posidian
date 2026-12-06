#!/usr/bin/env python3
"""clock-sweep.py SECONDS PPM [PPM ...] [--window HZ] [--db HZ] [--clock A,B] [--profile NAME] [--clock-ppm PPM]: for each PPM, a fresh
generated session (the daemon's own code) with every 02 search centre moved
by PPM x the satellite's carrier, run by titan-gps-probe; prints how many
tracked (A0) 29 records came back and, for those, the records' Doppler less
the ephemeris Doppler. Positions are read, never printed. Location off and
titan-gps-driver started first."""
import collections, datetime, importlib.util, os, statistics, struct, subprocess, sys, time

LIB = "/usr/local/lib/titan-gnss-open"
def load(name, file):
    s = importlib.util.spec_from_file_location(name, os.path.join(LIB, file))
    m = importlib.util.module_from_spec(s); s.loader.exec_module(m); return m
ge = load("gpseph", "gpseph.py")
own02 = load("own02", "own02.py")
sess = load("session", "session.py")
mm = load("mm", "meas-match.py")
STATE = "/var/lib/titan-gnss-open"
lat, lon = map(float, open(os.path.join(STATE, "position")).read().split()[:2])
rx = ge.ecef(lat, lon, 0.0)
gnss = ge.load_gnss(os.path.join(STATE, "brdc.rnx"))
eph = {k[1]: l for k, l in gnss.items() if k[0] == "G"}

args = sys.argv[1:]
window = None
db = 0.0
clock = None
scan, shift = {}, 0.0      # --scan R:-3000:3000 : each satellite of that system its own extra 02 offset
while "--scan" in args:
    i = args.index("--scan"); c, lo, hi = args[i + 1].split(":"); scan[c] = (float(lo), float(hi)); del args[i:i + 2]
if "--shift" in args:
    i = args.index("--shift"); shift = float(args[i + 1]); del args[i:i + 2]
profile, cppm = "preloader", None
if "--profile" in args:
    i = args.index("--profile"); profile = args[i + 1]; del args[i:i + 2]
if "--clock-ppm" in args:
    i = args.index("--clock-ppm"); cppm = float(args[i + 1]); del args[i:i + 2]
if "--clock" in args:
    i = args.index("--clock"); clock = tuple(map(float, args[i + 1].split(","))); del args[i:i + 2]
if "--db" in args:
    i = args.index("--db"); db = float(args[i + 1]); del args[i:i + 2]
if "--window" in args:
    i = args.index("--window"); window = int(args[i + 1]); del args[i:i + 2]
secs = int(args[0])
FREQ = {0x01: lambda n: 1575.42e6, 0x20: lambda n: 1561.098e6,
        0x10: lambda n: 1602e6 + (n - 8) * 0.5625e6}
CON = {"G": 0x01, "R": 0x10, "C": 0x20}

for ppm in map(float, args[1:]):
    start = time.time() + 2
    t0 = ge.gps_seconds(datetime.datetime.fromtimestamp(start, datetime.timezone.utc))
    lines, done, _ = own02.regenerate(sess.generate(secs + 5, clock=profile), ge, eph, gnss, rx, lat, lon, t0,
                                      clock_ppm=sess.CLOCKS[profile][3] if cppm is None else cppm)
    extra = {}              # (constellation byte, 02 satellite byte) -> extra Hz
    for c, (lo, hi) in scan.items():
        ids = sorted({bytes.fromhex(l.split()[2])[0] for l in lines if len(l.split()) == 3 and l.split()[1] == "02"
                      and len(l.split()[2]) == 40 and bytes.fromhex(l.split()[2])[1] == CON[c]})
        for i, sat in enumerate(ids):
            extra[(CON[c], sat)] = lo + (hi - lo) * i / max(len(ids) - 1, 1) + shift
    out = []
    for line in lines:
        f = line.split()
        if len(f) == 3 and f[1] == "10" and clock:
            p = bytearray(bytes.fromhex(f[2]))
            for g in range(3):
                struct.pack_into("<Ii", p, 1 + 8 * g, int(clock[0]) + 800 * g, round((clock[1] + 413 * g) * 65536))
            line = "%s 10 %s" % (f[0], p.hex())
        if len(f) == 3 and f[1] == "10" and db:
            p = bytearray(bytes.fromhex(f[2]))
            for g in range(3):
                o = 1 + 8 * g + 4
                b = struct.unpack_from("<i", p, o)[0] + round(db * 65536)
                struct.pack_into("<i", p, o, b)
            line = "%s 10 %s" % (f[0], p.hex())
        if len(f) == 3 and f[1] == "02":
            p = bytearray(bytes.fromhex(f[2]))
            if len(p) == 20 and p[1] in FREQ:
                d = struct.unpack("<i", p[8:12])[0] + round((ppm * 1e-6 * FREQ[p[1]](p[0]) + extra.get((p[1], p[0]), 0.0)) * 65536)
                p[8:12] = struct.pack("<i", max(-2**31, min(2**31 - 1, d)))
                if window is not None:
                    p[14:16] = struct.pack("<H", window)
                line = "%s 02 %s" % (f[0], p.hex())
        out.append(line)
    open("/tmp/sweep.script", "w").write("\n".join(out) + "\n")
    while time.time() < start:
        time.sleep(0.02)
    r = subprocess.run(["/usr/local/bin/titan-gps-probe", "/tmp/sweep.script", "--seconds", str(secs),
                        "--log", "/tmp/sweep.log"], capture_output=True, text=True)
    lay = collections.Counter(); res = collections.defaultdict(list); sats = set(); cn = []; per = {}; resid = collections.defaultdict(list)
    for line in open("/tmp/sweep.log"):
        f = line.split()
        if len(f) != 4 or f[1] != "29":
            continue
        pl = bytes.fromhex(f[3]); lay["%02x" % pl[5]] += 1
        if pl[5] != 0xA0:
            continue
        rec = mm.record(pl)
        if not rec:
            continue
        sats.add(rec["sat"]); cn.append(rec["cn0"])
        if rec["cn0"] >= 10:
            per.setdefault(rec["sat"], []).append(rec)
        sy, n = rec["sat"]
        tg = t0 + int(f[0]) / 1000
        keys = [(sy, n)] if sy != "R" else [k for k, l in gnss.items() if k[0] == "R" and l[0].get("k") == n - 8]
        best = None
        for k in keys:
            if k in gnss:
                dd, el = ge.look_any(ge.nearest(gnss[k], tg), tg, rx, lat, lon)
                if best is None or el > best[1]:
                    best = (dd, el)
        if best:
            res[sy].append(rec["doppler"] - best[0])
            if rec["cn0"] >= 10:
                resid[rec["sat"]].append(rec["doppler"] - best[0])
    print("profile %s/%s clock %s dB %+.0f ppm %+6.2f  assignments %d  A0 %d  sats %d  cn0 max %s  layouts %s" % (
        profile, cppm, clock, db, ppm, done, lay["a0"], len(sats), max(cn) if cn else "-", dict(lay.most_common(4))), flush=True)
    for sy, l in sorted(res.items()):
        print("   %s record Doppler - ephemeris: median %+.1f Hz (n=%d)" % (sy, statistics.median(l), len(l)), flush=True)
    for (sy, n), l in sorted(per.items()):
        if sy in scan:
            ex = [v for (c, sat), v in extra.items() if c == CON[sy] and (sat % 32 if sy == "C" else sat) == n]
            print("   scan %s id %2d: extra %s Hz, %d records, cn0 max %d, record - ephemeris %+.0f Hz" % (
                sy, n, "/".join("%+.0f" % v for v in ex), len(l), max(x["cn0"] for x in l),
                statistics.median(resid[(sy, n)]) if resid[(sy, n)] else float("nan")), flush=True)
    if scan:
        print("   scanned: " + "; ".join("%s %s" % (c, " ".join("%+.0f" % v for (cc, sat), v in sorted(extra.items()) if cc == CON[c])) for c in scan), flush=True)
    if r.returncode:
        print("   probe:", r.stderr.strip().splitlines()[-1:], flush=True)
    time.sleep(12)          # the receiver needs a moment between sessions
