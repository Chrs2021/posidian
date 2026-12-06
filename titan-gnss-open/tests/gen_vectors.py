#!/usr/bin/env python3
"""
gen_vectors.py: the test vectors of the Rust port, from the Python daemon
and its modules (tools/gnss/), for src/tests.rs.

    userspace/titan-gnss-open/tests/gen_vectors.py BRDC.rnx

Everything here is synthetic or public: an excerpt of IGS's broadcast
orbit file (BRDC.rnx: any day's merged file; the excerpt is the records
within two hours of T), and a receiver at a made-up place in the open
Atlantic, with measurements made from the Python solver's own model. No
capture, no position of the phone. Writes tests/data/brdc-excerpt.rnx and
tests/vectors.json.
"""
import collections
import importlib.machinery
import importlib.util
import json
import math
import os
import random
import shutil
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", "..", ".."))
TOOLS = os.path.join(ROOT, "tools", "gnss")
LAT, LON, H = 35.0, -40.0, 50.0       # the open Atlantic
SPAN = 2 * 3600


def load(name, path):
    spec = importlib.util.spec_from_loader(name, importlib.machinery.SourceFileLoader(name, path))
    m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m)
    return m


def excerpt(src, dst, T):
    """src's header and the records with a reference time within SPAN of T"""
    tmp = tempfile.mkdtemp()
    lib = os.path.join(tmp, "lib")
    os.mkdir(lib)
    ge = load("gpseph_x", os.path.join(TOOLS, "gpseph.py"))
    lines = open(src).read().splitlines()
    i = next(k for k, l in enumerate(lines) if "END OF HEADER" in l) + 1
    out = lines[:i]
    while i < len(lines):
        l = lines[i]
        n = 8 if l[:1] in ("G", "C") else 4 if l[:1] == "R" else 1
        if l[:1] in ("G", "C", "R"):
            rec = lines[i:i + n]
            one = os.path.join(tmp, "one.rnx")
            open(one, "w").write("\n".join(lines[:next(k for k, x in enumerate(lines) if "END OF HEADER" in x) + 1] + rec) + "\n")
            got = ge.load_gnss(one)
            if any(abs(e["t_toe"] - T) < SPAN for l2 in got.values() for e in l2):
                out += rec
        i += n
    open(dst, "w").write("\n".join(out) + "\n")
    shutil.rmtree(tmp)


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    brdc_src = sys.argv[1]
    os.makedirs(os.path.join(HERE, "data"), exist_ok=True)
    brdc = os.path.join(HERE, "data", "brdc-excerpt.rnx")
    ge0 = load("gpseph0", os.path.join(TOOLS, "gpseph.py"))
    allt = sorted(e["t_toe"] for l in ge0.load_gnss(brdc_src).values() for e in l)
    T = float(int((allt[0] + allt[-1]) / 2 / 900) * 900)
    if not os.path.exists(brdc):
        excerpt(brdc_src, brdc, T)
    else:
        T = float(open(brdc + ".T").read())
    open(brdc + ".T", "w").write("%.0f\n" % T)

    # the daemon and its modules side by side, as on the phone
    lib = tempfile.mkdtemp()
    for f in ("gpseph.py", "snapfix.py", "own02.py", "navsub.py", "session.py", "meas-match.py", "stpgps-decode.py"):
        shutil.copy(os.path.join(TOOLS, f), lib)
    shutil.copy(os.path.join(ROOT, "userspace", "titan-gnss-open", "titan-gnss-open"), os.path.join(lib, "daemon.py"))
    os.environ["TITAN_GNSS_OPEN_STATE"] = tempfile.mkdtemp()
    d = load("daemon", os.path.join(lib, "daemon.py"))
    ge, sf, own02, navsub, sess, mm = d.ge, d.sf, d.own02, d.navsub, d.session_gen, d.mm
    V = {"T": T, "lat": LAT, "lon": LON, "h": H}
    rx = ge.ecef(LAT, LON, H)
    V["rx"] = list(rx)
    V["latlon"] = list(sf.ecef_latlon(rx))

    # ---- orbits ----
    gnss = ge.load_gnss(brdc)
    orb = []
    for key in sorted(gnss):
        for dt in (0.0, 123.4, -1800.0):
            t = T + dt
            e = ge.nearest(gnss[key], t)
            p = ge.position_any(e, t)
            dop, el = ge.look_any(e, t, rx, LAT, LON)
            orb.append({"sys": key[0], "num": key[1], "t": t, "toe": e["t_toe"], "pos": list(p), "doppler": dop,
                        "el": el, "clock": sf.sat_clock(e, t)})
    V["orbits"] = orb
    V["n_keys"] = {s: sum(1 for k in gnss if k[0] == s) for s in "GCR"}

    # ---- the session script ----
    bs = iter([-200.0, -199.5, -198.5, -150.4, 0.5, 1.5, 300.0] + [-201.0] * 100)
    cyc = []
    for i, (Tm, lines) in enumerate(sess.cycles(clock="modem", clock_b=lambda: next(bs))):
        cyc.append([Tm, lines])
        if i > 12:
            break
    V["cycles_modem"] = cyc
    cyc = []
    for i, (Tm, lines) in enumerate(sess.cycles(clock="preloader", clock_b=lambda: 27390.0)):
        cyc.append([Tm, lines])
        if i > 6:
            break
    V["cycles_preloader"] = cyc

    # ---- 02/03 regeneration, as the daemon feeds it ----
    gnss = ge.load_gnss(brdc)
    cache = {}
    pieces = []
    buf, k = [], 0
    for Tm, lines in sess.cycles(clock="modem", clock_b=lambda: -200.0):
        if Tm >= (k + 1) * 1000:
            hold = ({5, 12, 20}, -340) if k % 2 else None
            per = {(0x01, 7): (25.0, 12)} if k == 3 else {}
            out, done, up = own02.regenerate(buf, ge, None, dict(gnss), rx, LAT, LON, T, offset=-350,
                                             gps_offset=-351 + k, per_sat=per, gps_window=101,
                                             gps_hold=hold, clock_ppm=0.0, cache=cache,
                                             tracked={(0x01, 9): True, (0x10, 10): False} if k == 4 else None)
            pieces.append({"in": buf, "out": out, "done": done, "up": up, "k": k,
                           "hold": [sorted(hold[0]), hold[1]] if hold else None,
                           "per": [[c, s, sh, w] for (c, s), (sh, w) in per.items()],
                           "tracked": k == 4})
            buf, k = [], k + 1
            if k >= 8:
                break
        buf += lines
    V["regen"] = pieces
    V["visible"] = [[el, con, sat, key[0], key[1]] for el, con, sat, key in own02.visible(ge, gnss, rx, LAT, LON, T)]

    # ---- records ----
    rnd = random.Random(7)
    recs = []
    for i in range(60):
        p = bytearray(rnd.getrandbits(8) for _ in range(36))
        p[2] = (0x08, 0x80, 0x01, 0x08)[i % 4]
        r = mm.record(bytes(p))
        recs.append({"hex": bytes(p).hex(), "sat": list(r["sat"]), "cn0": r["cn0"], "codephase": r["codephase"],
                     "chips": r["chips"], "doppler": r["doppler"]})
    V["records"] = recs

    # ---- GPS subframes, encoded from an ephemeris and decoded back ----
    rotl = lambda b: ((b << 3) | (b >> 5)) & 0xFF
    def frame(prn, sfid, data24):
        """a 2B payload as the probe logs it, from ten 24-bit data words"""
        b = bytearray(46)
        b[2], b[4] = prn, sfid
        for i, w in enumerate(data24):
            w &= 0xFFFFFF
            b[6 + 4 * i], b[7 + 4 * i], b[8 + 4 * i], b[9 + 4 * i] = (w >> 16) & 0xFF, (w >> 24) & 0xFF, w & 0xFF, (w >> 8) & 0xFF
        return bytes(rotl(x) for x in b).hex()

    def u(v, n):
        return int(v) & ((1 << n) - 1)

    def q(x, scale, n):
        return u(round(x / scale), n)

    PI = navsub.PI
    e = ge.nearest(gnss[("G", min(k[1] for k in gnss if k[0] == "G"))], T)
    prn = min(k[1] for k in gnss if k[0] == "G")
    iodc = int(e["iodc"]) & 0x3FF
    iode = iodc & 0xFF
    week = int(e["week"]) % 1024
    toe = int(e["toe"])
    sf1 = [0x8B0000, 1 << 2] + [0] * 8
    sf1[2] = week << 14 | 2 << 8 | 0 << 2 | (iodc >> 8)
    sf1[6] = q(e["tgd"], 2 ** -31, 8)
    sf1[7] = (iodc & 0xFF) << 16 | (toe // 16)
    sf1[8] = q(e["af2"], 2 ** -55, 8) << 16 | q(e["af1"], 2 ** -43, 16)
    sf1[9] = q(e["af0"], 2 ** -31, 22) << 2
    m0, ecc, sqa = q(e["m0"], 2 ** -31 * PI, 32), q(e["e"], 2 ** -33, 32), q(e["sqrta"], 2 ** -19, 32)
    sf2 = [0x8B0000, 2 << 2] + [0] * 8
    sf2[2] = iode << 16 | q(e["crs"], 2 ** -5, 16)
    sf2[3] = q(e["dn"], 2 ** -43 * PI, 16) << 8 | m0 >> 24
    sf2[4] = m0 & 0xFFFFFF
    sf2[5] = q(e["cuc"], 2 ** -29, 16) << 8 | ecc >> 24
    sf2[6] = ecc & 0xFFFFFF
    sf2[7] = q(e["cus"], 2 ** -29, 16) << 8 | sqa >> 24
    sf2[8] = sqa & 0xFFFFFF
    sf2[9] = (toe // 16) << 8 | 0 << 7
    om0, i0, w_ = q(e["omega0"], 2 ** -31 * PI, 32), q(e["i0"], 2 ** -31 * PI, 32), q(e["w"], 2 ** -31 * PI, 32)
    sf3 = [0x8B0000, 3 << 2] + [0] * 8
    sf3[2] = q(e["cic"], 2 ** -29, 16) << 8 | om0 >> 24
    sf3[3] = om0 & 0xFFFFFF
    sf3[4] = q(e["cis"], 2 ** -29, 16) << 8 | i0 >> 24
    sf3[5] = i0 & 0xFFFFFF
    sf3[6] = q(e["crc"], 2 ** -5, 16) << 8 | w_ >> 24
    sf3[7] = w_ & 0xFFFFFF
    sf3[8] = q(e["omegadot"], 2 ** -43 * PI, 24)
    sf3[9] = iode << 16 | q(e["idot"], 2 ** -43 * PI, 14) << 2
    sf4 = [0x8B0000, 4 << 2, 56 << 16 | 0x12 << 8 | 0xF3, 0x05FE11, 0x907F02] + [0] * 5
    nav = ["%d 2b 1 %s" % (1000 * i, frame(prn, s, w)) for i, (s, w) in enumerate(((1, sf1), (2, sf2), (3, sf3), (4, sf4)))]
    got = navsub.from_lines(nav, T)
    eph = got[prn][0]
    V["nav"] = {"lines": nav, "prn": prn, "eph": {k: v for k, v in eph.items()}, "rinex": navsub.rinex(prn, eph),
                "iono": list(navsub.iono(navsub.decode(bytes.fromhex(nav[3].split()[3]))[3]))}

    # ---- fixes from synthetic measurements ----
    def scenario(name, keys, seed_off, n=120, dt_true=0.3, vel=(0, 0, 0), iono=None, min_batch=4, quick=False,
                 height=(0.0, 300.0), clock=0.0, max_dt=None, motion=True, noise=20.0):
        sf.IONO = iono
        r = random.Random(sum(map(ord, name)))
        t_start = T - 30
        batches = collections.OrderedDict()
        e_, n_, u_ = sf.enu_basis(rx)
        for i in range(n):
            ms = 500 * i
            t = t_start + ms / 1000
            here = [rx[j] + (vel[0] * e_[j] + vel[1] * n_[j]) * (ms / 1000 - n * 0.25) for j in range(3)]
            bias = r.uniform(0, sf.MS)
            meas = []
            for key in keys:
                eph_ = ge.nearest(gnss[key], t + dt_true)
                rr, _, _, clk = sf.predict(eph_, t + dt_true, here)
                y = (rr - clk * sf.C + bias + r.gauss(0, noise)) % sf.MS
                meas.append((key, (-y) % sf.MS))
            batches[ms] = (ms, meas)
        ms = 500 * (n - 1)
        seed = list(ge.ecef(LAT + seed_off, LON, 0.0))
        g = sf.fix_from(batches, ms, t_start, gnss, seed, window=60.0, height=height, quick=quick, clock=clock,
                        motion=motion, min_batch=min_batch, max_dt=max_dt)
        out = {"name": name, "t_start": t_start, "ms": ms, "seed": seed, "iono": list(iono) if iono else None,
               "min_batch": min_batch, "quick": quick, "clock": clock, "max_dt": max_dt, "motion": motion,
               "batches": [[b_ms, [[k[0], k[1], m] for k, m in l]] for b_ms, l in batches.values()]}
        if g:
            fx, used, rms, in_fix, kind, dt, v = g
            out["fix"] = {"rx": list(fx), "used": used, "rms": rms, "sats": sorted("%s%d" % k for k in in_fix),
                          "kind": kind, "dt": dt, "vel": list(v) if v else None}
        else:
            out["fix"] = None
        # the pieces too
        sets = [(t_start + b / 1000, l) for b, l in batches.values()][-80:]
        rxj, used, rms, dtj = sf.solve_joint_t(sets, gnss, seed, height=height)
        out["joint_t"] = {"rx": list(rxj), "used": used, "rms": rms, "dt": dtj}
        sf.IONO = None
        return out

    vis = own02.visible(ge, gnss, rx, LAT, LON, T, mask=10.0)
    gps = [key for _, con, _, key in vis if key[0] == "G"]
    bds = [key for _, con, _, key in vis if key[0] == "C"]
    glo = [key for _, con, _, key in vis if key[0] == "R"]
    klob = (1.1176e-08, 7.4506e-09, -5.9605e-08, -5.9605e-08, 8.8064e+04, 3.2768e+04, -1.9661e+05, -6.5536e+04)
    V["fixes"] = [
        scenario("gps6", gps[:6], 0.2),
        scenario("gps6-iono", gps[:6], -0.15, iono=klob),
        scenario("moving", gps[:7], 0.1, vel=(12.0, -5.0), noise=5.0),
        scenario("quick4", gps[:4], 0.05, quick=True, clock=0.3, n=60),
        scenario("mixed", gps[:4] + bds[:2], 0.1, min_batch=2),
        scenario("mixed-glo", gps[:3] + glo[:3], 0.1, min_batch=2),
        scenario("maxdt", gps[:6], 0.2, max_dt=0.1),
    ]

    # ---- NMEA ----
    view = d.sky(gnss, T, rx, LAT, LON)
    used = set(k for k in list(view)[:7])
    heard = {k: (20 + i, 1000.0) for i, k in enumerate(list(view)[:9])}
    dop = d.dops(view, used)

    class Sock:
        def sendto(self, b, a):
            self.b = b.decode()
    s = Sock()
    import datetime
    utc = datetime.datetime(2026, 3, 4, 5, 6, 7, 891234, tzinfo=datetime.timezone.utc)
    d.send_fix(s, LAT + 0.12345678, LON - 0.98765432, 51.26, len(used), utc, dop[1], d.sky_nmea(view, heard, used, dop, 1003.0),
               speed=3.21, course=271.4)
    V["nmea"] = {"view": [[k[0], k[1], el, az] for k, (el, az) in view.items()],
                 "used": [[k[0], k[1]] for k in sorted(used)],
                 "heard": [[k[0], k[1], c, t] for k, (c, t) in heard.items()],
                 "dop": list(dop), "sky_none": d.sky_nmea(view, heard, (), None, 1003.0),
                 "fix": s.b, "lat": LAT + 0.12345678, "lon": LON - 0.98765432}

    # ---- orbit file check ----
    raw = open(brdc, "rb").read()
    V["valid"] = {"gps": len({l[:3] for l in raw.partition(b"END OF HEADER")[2].split(b"\n")
                              if l[:1] == b"G" and l[1:3].isdigit()})}
    open(os.path.join(HERE, "vectors.json"), "w").write(json.dumps(V, indent=0))
    shutil.rmtree(lib)
    print("vectors: %d orbits, %d regen pieces, %d fix scenarios (%s)" % (
        len(orb), len(pieces), len(V["fixes"]), " ".join("%s:%s" % (f["name"], f["fix"]["kind"] if f["fix"] else "-")
                                                         for f in V["fixes"])))


if __name__ == "__main__":
    main()
