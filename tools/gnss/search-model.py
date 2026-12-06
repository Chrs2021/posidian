#!/usr/bin/env python3
"""search-model.py TRACE [SV ...]: libmnl's acquisition search, read out of
an strace capture of mnld or titan-mnld (stpgps-decode.py's format).

For GPS: the common term of the 02 search centres (centre less the geometric
Doppler, median over satellites) and the clock frame's B, every few seconds;
then, per satellite, every change in its 02 frame (centre less geometry,
bytes 12-13, window, mode, tail) beside the chip's 29 records for it (status
bytes 6-7, layout, C/N0, record Doppler less geometry). Needs the orbit file
and the rough position from /var/lib/titan-gnss-open (run it on the phone);
prints no position. The capture describes a session: keep it local."""
import collections, datetime, importlib.util, os, statistics, struct, sys

LIB = os.environ.get("TITAN_GNSS_LIB", "/usr/local/lib/titan-gnss-open")
STATE = "/var/lib/titan-gnss-open"


def load(name, file):
    s = importlib.util.spec_from_file_location(name, os.path.join(LIB, file))
    m = importlib.util.module_from_spec(s)
    s.loader.exec_module(m)
    return m


d = load("dec", "stpgps-decode.py")
ge = load("ge", "gpseph.py")
mm = load("mm", "meas-match.py")
lat, lon = map(float, open(os.path.join(STATE, "position")).read().split()[:2])
rx = ge.ecef(lat, lon, 0.0)
gnss = ge.load_gnss(os.path.join(STATE, "brdc.rnx"))
path = sys.argv[1]
want = {int(x) for x in sys.argv[2:]}
msgs = list(d.messages(path))
t0 = float(msgs[0][0])
geo_memo = {}


def geo(sv, t):
    k = (sv, round(t, 1))
    if k not in geo_memo:
        tg = ge.gps_seconds(datetime.datetime.fromtimestamp(t, datetime.timezone.utc))
        geo_memo[k] = ge.look_any(ge.nearest(gnss[("G", sv)], tg), tg, rx, lat, lon)
    return geo_memo[k]


events = collections.defaultdict(list)     # sv -> [(s, kind, text)]
common = collections.defaultdict(list)     # 2 s step -> [centre - geometry]
clock = {}
for t, op, data in msgs:
    if op != "write":
        continue
    s = float(t) - t0
    for n, b in d.frames(data):
        if not b:
            continue
        p = b[2:-2]
        if b[0] == 0x10 and len(p) >= 9:
            clock[int(s // 2)] = struct.unpack_from("<i", p, 5)[0] / 65536
        if b[0] != 0x02 or len(p) != 20 or p[1] != 0x01 or ("G", p[0]) not in gnss:
            continue
        g, el = geo(p[0], float(t))
        c = struct.unpack_from("<i", p, 8)[0] / 65536 - g
        common[int(s // 2)].append(c)
        b1213, win, mode, tail = struct.unpack_from("<HHHH", p, 12)
        events[p[0]].append((s, "02", (round(c), b1213, win, mode, tail, p[2:4].hex()), el))
for t, p in mm.chip_records(d, path):
    r = mm.record(p)
    if not r or r["sat"][0] != "G" or ("G", r["sat"][1]) not in gnss:
        continue
    g, el = geo(r["sat"][1], t)
    events[r["sat"][1]].append((t - t0, "29", (p[6:8].hex(), "%02x" % p[5], r["cn0"], round(r["doppler"] - g)), el))

print("common term of the GPS search centres (centre - geometry), and B:")
for k in sorted(common):
    if k < 8 or k % 5 == 0:
        l = common[k]
        print("  %4d s  median %+7.1f  spread %5.1f  n %3d   B %+7.1f" % (
            2 * k, statistics.median(l), max(l) - min(l), len(l), clock.get(k, float("nan"))))
for sv in sorted(events):
    if want and sv not in want:
        continue
    ev = sorted(events[sv], key=lambda e: e[0])
    print("== G%d (elevation %.0f at start)" % (sv, ev[0][3]))
    last = None
    for s, kind, v, el in ev:
        if kind == "02":
            key = v[1:]
            if key == last:
                continue
            last = key
            print("  %6.2f 02  centre%+5d  b12 %4d  window %4d  mode %04x  tail %04x  b2 %s" % ((s,) + v))
        else:
            if v[0] == "0000" and v[2] < 0:
                continue
            print("  %6.2f 29  status %s  layout %s  cn0 %2d  rec-geo %+5d" % ((s,) + v))
