#!/usr/bin/env python3
"""libmnl-drift.py TRACE [JSON]: from a libmnl strace capture, libmnl's 02 Doppler
against the ephemeris Doppler (per constellation, search and track frames),
the chip's tracked 29 records, and gpsd's modes. Prints no position."""
import collections, datetime, importlib.util, os, statistics, struct, sys

LIB = "/usr/local/lib/titan-gnss-open"
def load(name, file):
    s = importlib.util.spec_from_file_location(name, os.path.join(LIB, file))
    m = importlib.util.module_from_spec(s); s.loader.exec_module(m); return m
dec = load("dec", "stpgps-decode.py")
ge = load("ge", "gpseph.py")
STATE = "/var/lib/titan-gnss-open"
lat, lon = map(float, open(os.path.join(STATE, "position")).read().split()[:2])
rx = ge.ecef(lat, lon, 0.0)
gnss = ge.load_gnss(os.path.join(STATE, "brdc.rnx"))

msgs = list(dec.messages(sys.argv[1]))
CON = {0x01: "G", 0x10: "R", 0x20: "C"}
diffs = collections.defaultdict(list)
glo = collections.defaultdict(list)
for t, op, data in msgs:
    if op != "write":
        continue
    for n, body in dec.frames(data):
        if len(body) < 3 or body[0] != 0x02:
            continue
        p = body[2:-2]
        if len(p) != 20 or p[1] not in CON:
            continue
        sy = CON[p[1]]
        dop = struct.unpack("<i", p[8:12])[0] / 65536.0
        mode = struct.unpack("<H", p[16:18])[0]
        tg = ge.gps_seconds(datetime.datetime.fromtimestamp(float(t), datetime.timezone.utc))
        if sy == "R":
            k = p[0] - 8
            cands = [key for key, l in gnss.items() if key[0] == "R" and l[0].get("k") == k]
        else:
            cands = [(sy, p[0])]
        best = None
        for key in cands:
            if key not in gnss:
                continue
            d, el = ge.look_any(ge.nearest(gnss[key], tg), tg, rx, lat, lon)
            if best is None or el > best[1]:
                best = (d, el)
        if best is None:
            continue
        kind = "track" if mode == 0x0301 else "search" if mode == 0x0001 else "%04x" % mode
        diffs[(sy, kind)].append(dop - best[0])
        if sy == "R":
            glo[(p[0] - 8, kind)].append(dop - best[0])
for (sy, kind), l in sorted(diffs.items()):
    print("%s %-6s n=%5d  libmnl02 - geometric: median %9.1f Hz  p10 %9.1f  p90 %9.1f" % (
        sy, kind, len(l), statistics.median(l), sorted(l)[len(l) // 10], sorted(l)[9 * len(l) // 10]))
for (k, kind), l in sorted(glo.items()):
    if kind == "track":
        print("  GLONASS k=%+d track median %9.1f Hz (n=%d)" % (k, statistics.median(l), len(l)))

stream = b"".join(b for _, op, b in msgs if op == "read")
lay = collections.Counter()
for n, body in dec.frames(stream):
    if body and body[0] == 0x29:
        p = bytes(x ^ 0xCA for x in body[2:-2])
        if len(p) == 57:
            lay["%02x" % p[5]] += 1
print("29 records by layout byte:", dict(lay.most_common()))
if len(sys.argv) > 2:
    import json
    modes = collections.Counter(); used = []
    for line in open(sys.argv[2]):
        try:
            j = json.loads(line)
        except ValueError:
            continue
        if j.get("class") == "TPV":
            modes[j.get("mode")] += 1
        if j.get("class") == "SKY":
            used.append(sum(1 for s in j.get("satellites", []) if s.get("used")))
    print("gpsd TPV modes:", dict(modes), " SKY used max:", max(used) if used else None)
