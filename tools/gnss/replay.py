#!/usr/bin/env python3
"""
replay.py: the daemon's fix rule (snapfix.fix_from) over a recorded probe
log, to see when the first fix comes and how far off the fixes are.

    tools/gnss/replay.py PROBE.log BRDC.rnx START_UTC TRUTH_FILE [--seed-km N]
                         [--window S] [--no-quick] [--only N] [--only-per G3,R2,C2]
                         [--move VE,VN] [--motion]
                         [--burst] [--min-cn0 N] [--locked] [--batch-bytes N] [--min-batch N] [--tag]

--tag moves every record to one instant within the millisecond by its time
tag (snapfix.tag_shift) and puts all of a burst's GPS records in one batch
(GLONASS and BeiDou: batches of equal tags, bytes 20-25), as the daemon does.

--burst groups records by the chip's 500 ms report burst instead of by their
batch bytes 20-26 (which differ by channel once satellites are in different
lock stages); --locked keeps only records in full lock (status 0251/0261);
--min-cn0 (default 15) the C/N0 a record needs; --batch-bytes N keys
batches on the first N of bytes 20-26 (default all 7; 5 leaves out byte
25's per-channel flag bits). TRUTH_FILE holds "lat lon
height" (kept local); the search starts N km north
of it (default 5), as the daemon starts from an old position. Prints times
and distances only, never a position.
"""
import collections
import datetime
import importlib.util
import math
import os
import statistics
import sys

HERE = os.path.dirname(os.path.abspath(__file__))


def load(name, file):
    s = importlib.util.spec_from_file_location(name, os.path.join(HERE, file))
    m = importlib.util.module_from_spec(s)
    s.loader.exec_module(m)
    return m


MOV = []


def main():
    a = sys.argv[1:]
    opt = lambda n, d: (a.pop(a.index(n) + 1), a.remove(n))[0] if n in a else d
    seed_km = float(opt("--seed-km", 5))
    window = float(opt("--window", 60))
    only = int(opt("--only", 0))    # keep the first N satellites: a poor sky
    # per constellation: "G3,R2,C2" keeps the first 3 GPS, 2 GLONASS and 2 BeiDou
    per = {x[0]: int(x[1:]) for x in opt("--only-per", "").split(",") if x}
    min_cn0 = float(opt("--min-cn0", 15))
    burst = "--burst" in a
    locked = "--locked" in a
    tag = "--tag" in a
    batch_bytes = int(opt("--batch-bytes", 7))
    min_batch = int(opt("--min-batch", 4))
    a = [x for x in a if x not in ("--burst", "--locked", "--tag")]
    kept = []
    move = tuple(map(float, opt("--move", "0,0").split(",")))     # east, north m/s: a phone that moves
    motion = "--motion" in a
    if "--moving" in a:
        sg, mn = opt("--moving", "3,1").split(","); load("snapfix", "snapfix.py")
        MOV.extend([float(sg), float(mn)])
    a = [x for x in a if x != "--motion"]
    quick = "--no-quick" not in a
    a = [x for x in a if x != "--no-quick"]
    if len(a) < 4:
        sys.exit(__doc__)
    log, brdc, start, truth_file = a[:4]
    sf = load("snapfix", "snapfix.py")
    if MOV:
        sf.MOVING_SIGMAS, sf.MOVING_MIN = MOV
    ge, mm = sf.ge, sf.mm
    lat, lon, h = map(float, open(truth_file).read().split()[:3])
    truth0 = ge.ecef(lat, lon, h)
    east, north, up = sf.enu_basis(truth0)
    t_first = None

    def truth_at(t):
        if t_first is None or move == (0.0, 0.0):
            return truth0
        d = t - t_first
        return [truth0[i] + (move[0] * east[i] + move[1] * north[i]) * d for i in range(3)]
    slat = lat + seed_km / 111.2
    seed = ge.ecef(slat, lon, 0.0)
    t_start = ge.gps_seconds(datetime.datetime.fromisoformat(start).replace(tzinfo=datetime.timezone.utc))
    gnss = ge.load_gnss(brdc)
    batches, ident = {}, {}
    last_try, first_rec, first5 = -1e9, None, None
    fixes = []                    # (s, horizontal error m, kind, satellites)
    recent_sats = {}
    dt = 0.0                      # the time error the last full fix found
    for line in open(log):
        f = line.split()
        if len(f) != 4 or f[1] != "29":
            continue
        pl = bytes.fromhex(f[3])
        r = mm.record(pl)
        if not r or pl[5] != 0xA0 or r["cn0"] < min_cn0:
            continue
        if locked and pl[6:8] not in (b"\x02\x51", b"\x02\x61"):
            continue
        ms = int(f[0])
        ik = (r["sat"], ms // 60000)
        if ik not in ident:
            ident[ik] = sf.identify(r["sat"], gnss, t_start + ms / 1000, seed, slat, lon)
        key = ident[ik]
        if key is None:
            continue
        if only:
            if key not in kept and len(kept) < only:
                kept.append(key)
            if key not in kept:
                continue
        if per:
            if key not in kept and sum(1 for k in kept if k[0] == key[0]) < per.get(key[0], 0):
                kept.append(key)
            if key not in kept:
                continue
        if first_rec is None:
            first_rec = ms / 1000
        if t_first is None:
            t_first = t_start + ms / 1000
        m = r["codephase"] / r["chips"] * sf.MS
        if tag:                 # to one instant per burst (snapfix.tag_shift)
            m = (m + sf.tag_shift(pl)) % sf.MS
        if move != (0.0, 0.0):
            # the same signal, received at the moved place: its range changes by
            # the geometric difference, and the code phase (transmit time) with it
            t = t_start + ms / 1000
            e = ge.nearest(gnss[key], t)
            r0 = sf.predict(e, t, truth0)[0]
            r1 = sf.predict(e, t, truth_at(t))[0]
            m = (m - (r1 - r0)) % sf.MS
        recent_sats[key] = ms
        if first5 is None and sum(1 for v in recent_sats.values() if ms - v < 2000) >= 5:
            first5 = ms / 1000
        ms0, l = batches.setdefault((r["sat"][0], b"" if burst or (tag and r["sat"][0] == "G") else
                                     pl[20:26] if tag else pl[20:20 + batch_bytes], ms // 400), (ms, []))
        if key not in [x[0] for x in l]:
            l.append((key, m))
        if ms - last_try < 2000:
            continue
        last_try = ms
        for k in [k for k, (b_ms, _) in batches.items() if ms - b_ms > window * 1000]:
            del batches[k]
        got = sf.fix_from(batches, ms, t_start, gnss, seed, window=window, height=(0.0, 300.0), min_batch=min_batch,
                          quick=quick, clock=dt, motion=motion)
        if got is None:
            continue
        fx, used, rms, in_fix, kind, dt_now, vel = got
        if kind == "full":
            dt = dt_now
        seed = fx
        tt = truth_at(t_start + ms / 1000)
        d = [fx[i] - tt[i] for i in range(3)]
        e, n, u = sf.enu(d, lat, lon)
        sp = math.hypot(sum(east[i] * vel[i] for i in range(3)), sum(north[i] * vel[i] for i in range(3))) if vel else 0.0
        fixes.append((ms / 1000, math.hypot(e, n), kind + ("v" if vel else ""), len(in_fix), sp))
    print("first strong record %.0f s, five strong satellites at once %s s" % (
        first_rec if first_rec is not None else -1, "%.0f" % first5 if first5 is not None else "never"))
    if not fixes:
        print("no fix")
        return
    true_speed = math.hypot(*move)
    sps = [x[4] for x in fixes]
    print("speed: true %.1f m/s; reported median %.1f m/s, moving fixes %d of %d" % (
        true_speed, statistics.median(sps), sum(1 for x in fixes if x[2].endswith("v")), len(fixes)))
    for kind in ("quick", "full"):
        l = [x for x in fixes if x[2].rstrip("v") == kind]
        if l:
            errs = sorted(x[1] for x in l)
            print("%-5s fixes %3d: first at %.0f s (%d satellites, %.0f m off); horizontal p50 %.0f m, p90 %.0f m" % (
                kind, len(l), l[0][0], l[0][3], l[0][1], statistics.median(errs), errs[int(0.9 * (len(errs) - 1))]))
    print("first ten: " + "  ".join("%.0fs %s %.0fm" % (t, k[0], e) for t, e, k, _, _ in fixes[:10]))


if __name__ == "__main__":
    main()
