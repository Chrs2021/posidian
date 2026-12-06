#!/usr/bin/env python3
"""
snapfix.py: a GPS position from titan-gps-probe's log, with no libmnl: the
chip's whole-chip code phases (docs/gnss.md, 29 records), broadcast
ephemeris, the probe's start time and a rough position.

    tools/gnss/snapfix.py PROBE.log BRDC.rnx START_UTC LAT LON HEIGHT [--truth LAT LON HEIGHT]

START_UTC (ISO) is when the probe started (own02.py's script says it);
LAT LON HEIGHT is the a-priori position, good to some tens of km (the chip
gives code phase only modulo 1 ms, 300 km of range). With --truth it prints
how far each fix is from that position, not where it is.

Method: a snapshot ("coarse-time") fix. The records of one batch (bytes
20-26 alike) are measured together. Each gives the satellite's transmit
time modulo 1 ms, in whole chips plus a per-batch offset common to all.
From the a-priori position and time, each satellite's whole milliseconds
are resolved against a reference satellite, and a least-squares solution
finds position, receiver clock bias and the error of the time stamp
(which moves the satellites). Batches with five satellites or more each
give a fix, and their median is printed; last, all batches are solved
together (one position, a clock bias and time error per batch), dropping
batches that don't fit, which is the fix to use.
"""
import collections
import datetime
import importlib.util
import math
import os
import sys

C = 299792458.0
MS = C * 1e-3                       # one millisecond of range, m
CHIP = MS / 1023
F_REL = -4.442807633e-10            # relativistic clock term, s/m^0.5


def _load(name, file):
    here = os.path.dirname(os.path.abspath(__file__))
    spec = importlib.util.spec_from_file_location(name, os.path.join(here, file))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


ge = _load("gpseph", "gpseph.py")
mm = _load("meas_match", "meas-match.py")


def sat_clock(e, t):
    """satellite clock offset (s) at GPS seconds t, relativity included
    (GPS, BeiDou: polynomial, relativity and group delay TGD/TGD1; GLONASS:
    the broadcast -tau_n and gamma_n, relativity already in them)"""
    tk = t - e["t_toe"]
    if e.get("sys") == "R":
        return e["mtaun"] + e["gamma"] * tk
    a = e["sqrta"] ** 2
    n = math.sqrt(ge.MU / a ** 3) + e["dn"]
    m = e["m0"] + n * tk
    ek = m
    for _ in range(10):
        ek = m + e["e"] * math.sin(ek)
    return (e["af0"] + e["af1"] * tk + e["af2"] * tk * tk
            + F_REL * e["e"] * e["sqrta"] * math.sin(ek) - e["tgd"])


# atmosphere: IONO = Klobuchar alpha0-3, beta0-3 (GPS subframe 4 page 18,
# navsub.iono), None = no ionosphere; TROPO = troposphere on/off
IONO = None
TROPO = True
F_L1 = 1575.42e6


def carrier(e):
    if e.get("sys") == "R":
        return 1602e6 + e["k"] * 562500
    if e.get("sys") == "C":
        return 1561.098e6
    return F_L1


def klobuchar(a, b, lat, lon, el, az, t):
    """L1 ionospheric delay (s), IS-GPS-200 20.3.3.5.2.5; angles in radians,
    t GPS seconds"""
    sc = math.pi
    phu, lmu, E, A = lat / sc, lon / sc, el / sc, az
    psi = 0.0137 / (E + 0.11) - 0.022
    phi = phu + psi * math.cos(A)
    phi = max(-0.416, min(0.416, phi))
    lam = lmu + psi * math.sin(A) / math.cos(phi * sc)
    phm = phi + 0.064 * math.cos((lam - 1.617) * sc)
    tl = (4.32e4 * lam + t) % 86400
    F = 1.0 + 16.0 * (0.53 - E) ** 3
    amp = max(0.0, sum(a[i] * phm ** i for i in range(4)))
    per = max(72000.0, sum(b[i] * phm ** i for i in range(4)))
    x = 2 * math.pi * (tl - 50400) / per
    return F * (5e-9 + (amp * (1 - x * x / 2 + x ** 4 / 24) if abs(x) < 1.57 else 0.0))


def atmosphere(e, rx, d, r, t):
    """ionospheric + tropospheric delay (m) on the path rx -> satellite (d, r)"""
    lat, lon = ecef_latlon(rx)
    h = math.sqrt(sum(x * x for x in rx)) - math.sqrt(sum(x * x for x in ge.ecef(lat, lon, 0)))
    la, lo = math.radians(lat), math.radians(lon)
    en = (-math.sin(lo) * d[0] + math.cos(lo) * d[1],
          -math.sin(la) * math.cos(lo) * d[0] - math.sin(la) * math.sin(lo) * d[1] + math.cos(la) * d[2],
          math.cos(la) * math.cos(lo) * d[0] + math.cos(la) * math.sin(lo) * d[1] + math.sin(la) * d[2])
    el = math.asin(max(-1.0, min(1.0, en[2] / r)))
    if el <= 0.05:
        return 0.0
    out = 0.0
    if IONO:
        out += klobuchar(IONO[:4], IONO[4:], la, lo, el, math.atan2(en[0], en[1]), t) * C \
            * (F_L1 / carrier(e)) ** 2
    if TROPO:
        hk = max(-0.5, min(9.0, h / 1000))
        p = 1013.25 * (1 - 2.2557e-5 * hk * 1000) ** 5.2568       # hPa, standard atmosphere
        zhd = 0.0022768 * p / (1 - 0.00266 * math.cos(2 * la) - 0.00028 * hk)
        out += (zhd + 0.1) * 1.001 / math.sqrt(0.002001 + math.sin(el) ** 2)
    return out


# Satellite positions and clocks come from a table per ephemeris, one entry
# every KNOT s, interpolated (cubic, through four entries): a solve asks for
# each satellite five times per measurement and iteration, and with 15
# satellites over a 60 s window the orbit arithmetic alone (GLONASS: a
# numerical integration from its reference time) took the daemon minutes a
# fix (2026-11-14). The interpolation is good to well under a millimetre
# (the orbit's fourth derivative is ~1e-8 m/s^4).
KNOT = 4.0
_orbit = {}             # id(ephemeris) -> (ephemeris, {knot number: (x, y, z, clock s)})


def _knot(e, tab, k):
    v = tab.get(k)
    if v is None:
        t = k * KNOT
        pos = ge.position_any if e.get("sys") in ("R", "C") else ge.position
        v = tab[k] = tuple(pos(e, t)) + (sat_clock(e, t),)
    return v


def sat_state(e, t):
    """(x, y, z, clock s) of ephemeris e's satellite at GPS seconds t (ECEF of that moment)"""
    ent = _orbit.get(id(e))
    if ent is None or ent[0] is not e:
        if len(_orbit) > 400:           # ephemerides no longer used
            _orbit.clear()
        ent = _orbit[id(e)] = (e, {})
    tab = ent[1]
    if len(tab) > 2000:
        tab.clear()
    k = math.floor(t / KNOT)
    x = t / KNOT - k
    p0, p1, p2, p3 = _knot(e, tab, k - 1), _knot(e, tab, k), _knot(e, tab, k + 1), _knot(e, tab, k + 2)
    w0 = -x * (x - 1) * (x - 2) / 6
    w1 = (x + 1) * (x - 1) * (x - 2) / 2
    w2 = -(x + 1) * x * (x - 2) / 2
    w3 = (x + 1) * x * (x - 1) / 6
    return tuple(w0 * p0[i] + w1 * p1[i] + w2 * p2[i] + w3 * p3[i] for i in range(4))


def predict(e, t_rx, rx):
    """(geometric range m, unit vector rx->sat, range rate m/s, sat clock s)
    for a signal received at GPS seconds t_rx at rx (ECEF)"""
    tau = 0.075
    for _ in range(3):
        s = sat_state(e, t_rx - tau)
        th = ge.OMEGA_E * tau
        s = (s[0] * math.cos(th) + s[1] * math.sin(th), -s[0] * math.sin(th) + s[1] * math.cos(th), s[2], s[3])
        d = [s[k] - rx[k] for k in range(3)]
        r = math.sqrt(sum(x * x for x in d))
        tau = r / C
    s2 = sat_state(e, t_rx + 0.5 - tau)
    s1 = sat_state(e, t_rx - 0.5 - tau)
    v = [s2[k] - s1[k] for k in range(3)]
    u = [x / r for x in d]
    # the atmosphere delays the signal: the range it looks like
    rr = r + (atmosphere(e, rx, d, r, t_rx) if IONO or TROPO else 0.0)
    return rr, u, sum(v[k] * u[k] for k in range(3)), sat_state(e, t_rx - tau)[3]


def predict_direct(e, t_rx, rx):
    """predict() with the orbit evaluated at every call (the check of the table)"""
    pos = ge.position_any if e.get("sys") in ("R", "C") else ge.position
    tau = 0.075
    for _ in range(3):
        s = pos(e, t_rx - tau)
        th = ge.OMEGA_E * tau
        s = (s[0] * math.cos(th) + s[1] * math.sin(th), -s[0] * math.sin(th) + s[1] * math.cos(th), s[2])
        d = [s[k] - rx[k] for k in range(3)]
        r = math.sqrt(sum(x * x for x in d))
        tau = r / C
    s2 = pos(e, t_rx + 0.5 - tau)
    s1 = pos(e, t_rx - 0.5 - tau)
    v = [s2[k] - s1[k] for k in range(3)]
    u = [x / r for x in d]
    # the atmosphere delays the signal: the range it looks like
    rr = r + (atmosphere(e, rx, d, r, t_rx) if IONO or TROPO else 0.0)
    return rr, u, sum(v[k] * u[k] for k in range(3)), sat_clock(e, t_rx - tau)


def solve(meas, eph, t0, rx0, iters=8):
    """meas: [(prn, transmit time mod 1 ms in m)]; returns (rx, bias m, dt s, residuals)"""
    rx, b, dt = list(rx0), 0.0, 0.0
    res = None
    for _ in range(iters):
        rows, pred = [], []
        for prn, m in meas:
            e = ge.nearest(eph[prn], t0 + dt)
            r, u, rate, clk = predict(e, t0 + dt, rx)
            pred.append((r - clk * C, u, rate))
        # measured: range = (t_rx - t_tx) * c, known modulo 1 ms: m is the
        # transmit time modulo 1 ms, so range = -m (mod MS) + common
        y = [(-m) % MS for _, m in meas]
        ref = 0
        wrap = lambda x: (x + MS / 2) % MS - MS / 2
        base = wrap(y[ref] - pred[ref][0])
        full = [pred[i][0] + wrap(y[i] - pred[i][0] - base) + base for i in range(len(meas))]
        H, z = [], []
        for i, (p, u, rate) in enumerate(pred):
            H.append([-u[0], -u[1], -u[2], 1.0, rate])
            z.append(full[i] - (p + b))
        dx = lstsq(H, z)
        rx = [rx[k] + dx[k] for k in range(3)]
        b += dx[3]
        dt += dx[4]
        res = z
        if math.sqrt(sum(x * x for x in dx[:3])) < 0.1:
            break
    return rx, b, dt, res


def solve_joint(sets, eph, rx0, iters=10, drop=150.0):
    """sets: [(t0, meas)] batches; one position for all, a clock bias and a
    time error per batch. Each batch's two unknowns are eliminated from the
    normal equations (a Schur complement), leaving 3x3 for the position.
    Batches whose residual rms passes `drop` metres are left out and the
    rest solved again. Returns (rx, batches used, rms)."""
    rx = list(rx0)
    k = len(sets)
    b, dt = [0.0] * k, [0.0] * k
    use = list(range(k))
    wrap = lambda x: (x + MS / 2) % MS - MS / 2
    per = {}
    for rnd in range(3):
        for _ in range(iters):
            A = [[0.0] * 3 for _ in range(3)]
            v = [0.0] * 3
            local = {}
            for bi in use:
                t0, meas = sets[bi]
                rows, zs = [], []
                y = [(-m) % MS for _, m in meas]
                pred = []
                for prn, m in meas:
                    e = ge.nearest(eph[prn], t0 + dt[bi])
                    r, u, rate, clk = predict(e, t0 + dt[bi], rx)
                    pred.append((r - clk * C, u, rate))
                base = wrap(y[0] - pred[0][0])
                for i, (p, u, rate) in enumerate(pred):
                    full = p + wrap(y[i] - p - base) + base
                    zs.append(full - (p + b[bi]))
                    rows.append(([-u[0], -u[1], -u[2]], [1.0, rate]))
                per[bi] = zs
                # this batch's normal equations, split global (g) / local (l)
                Agg = [[sum(g[i] * g[j] for g, _ in rows) for j in range(3)] for i in range(3)]
                Agl = [[sum(g[i] * l[j] for g, l in rows) for j in range(2)] for i in range(3)]
                All = [[sum(l[i] * l[j] for _, l in rows) for j in range(2)] for i in range(2)]
                vg = [sum(g[i] * z for (g, _), z in zip(rows, zs)) for i in range(3)]
                vl = [sum(l[i] * z for (_, l), z in zip(rows, zs)) for i in range(2)]
                det = All[0][0] * All[1][1] - All[0][1] * All[1][0]
                if abs(det) < 1e-9:
                    continue
                inv = [[All[1][1] / det, -All[0][1] / det], [-All[1][0] / det, All[0][0] / det]]
                M = [[sum(Agl[i][m] * inv[m][j] for m in range(2)) for j in range(2)] for i in range(3)]
                for i in range(3):
                    for j in range(3):
                        A[i][j] += Agg[i][j] - sum(M[i][m] * Agl[j][m] for m in range(2))
                    v[i] += vg[i] - sum(M[i][m] * vl[m] for m in range(2))
                local[bi] = (inv, Agl, vl)
            dg = gauss(A, v)
            rx = [rx[i] + dg[i] for i in range(3)]
            for bi, (inv, Agl, vl) in local.items():
                r_ = [vl[j] - sum(Agl[i][j] * dg[i] for i in range(3)) for j in range(2)]
                b[bi] += inv[0][0] * r_[0] + inv[0][1] * r_[1]
                dt[bi] += inv[1][0] * r_[0] + inv[1][1] * r_[1]
            if math.sqrt(sum(x * x for x in dg)) < 0.05:
                break
        rms = {bi: math.sqrt(sum(z * z for z in per[bi]) / len(per[bi])) for bi in use}
        keep = [bi for bi in use if rms[bi] < drop]
        if len(keep) == len(use) or len(keep) < 3:
            break
        use = keep
    all_z = [z for bi in use for z in per[bi]]
    return rx, len(use), math.sqrt(sum(z * z for z in all_z) / len(all_z))


# Measurement weights (1/variance, GPS 1): a GLONASS chip is twice as long
# (511 kHz), so its code phase is twice as coarse: on the 2026-10-30 window
# recording four GLONASS satellites alone fixed at 105-136 m median where four
# GPS ones did at 46 m. With weight 0.25 (half the amplitude), the recording
# cut to three GPS and three GLONASS satellites fixed at 89 m median instead
# of 192 m; all satellites, 11 m either way.
WEIGHT = {"G": 1.0, "C": 1.0, "R": 0.25}


def weight(key):
    """a measurement's weight in the joint solves, by its satellite key"""
    return WEIGHT.get(key[0], 1.0) if isinstance(key, tuple) else 1.0


def solve_joint_t(sets, eph, rx0, iters=10, drop=150.0, height=None, clock=None):
    """As solve_joint, but with one time error for all batches: their times
    relative to each other come from the probe's log and are good to a few
    ms; only the start time is uncertain. Each batch keeps just its clock
    bias, so batches of four satellites count and every batch has more
    redundancy. height = (metres above the ellipsoid, sigma m) adds that
    as a measurement: with the same four satellites in every batch the
    position and the time error can't be told apart without it (a live run
    gave fixes kilometres off). clock = (time error s, sigma s) holds the
    time error the same way, for a phone whose clock is set from the network
    (or whose error an earlier fix found): with it and the height, four
    satellites give a rough fix. Returns (rx,
    batches used, rms, time error s)."""
    rx = list(rx0)
    dt = 0.0
    k = len(sets)
    b = [0.0] * k
    use = list(range(k))
    wrap = lambda x: (x + MS / 2) % MS - MS / 2
    per = {}
    for rnd in range(3):
        for _ in range(iters):
            A = [[0.0] * 4 for _ in range(4)]
            v = [0.0] * 4
            local = {}
            for bi in use:
                t0, meas = sets[bi]
                y = [(-m) % MS for _, m in meas]
                pred = []
                for prn, m in meas:
                    e = ge.nearest(eph[prn], t0 + dt)
                    r, u, rate, clk = predict(e, t0 + dt, rx)
                    pred.append((r - clk * C, u, rate))
                base = wrap(y[0] - pred[0][0])
                rows, zs = [], []
                for i, (p, u, rate) in enumerate(pred):
                    full = p + wrap(y[i] - p - base) + base
                    zs.append(full - (p + b[bi]))
                    rows.append([-u[0], -u[1], -u[2], rate])
                per[bi] = zs
                # the batch's bias (local, coefficient 1) eliminated: subtract
                # each row's and residual's weighted mean
                q = [weight(prn) for prn, _ in meas]
                n = sum(q)
                mg = [sum(w * g[i] for w, g in zip(q, rows)) / n for i in range(4)]
                mz = sum(w * z for w, z in zip(q, zs)) / n
                for w, g, z in zip(q, rows, zs):
                    gc = [g[i] - mg[i] for i in range(4)]
                    for i in range(4):
                        v[i] += w * gc[i] * (z - mz)
                        for j in range(4):
                            A[i][j] += w * gc[i] * gc[j]
                local[bi] = (mg, mz)
            if height:
                # h(rx) ~ h0, weighted against ~85 m code noise
                up = [x / math.sqrt(sum(y * y for y in rx)) for x in rx]
                la, lo = ecef_latlon(rx)
                h_now = math.sqrt(sum(x * x for x in rx)) - math.sqrt(
                    sum(x * x for x in ge.ecef(la, lo, 0)))
                w = 85.0 / height[1]
                g = [up[0] * w, up[1] * w, up[2] * w, 0.0]
                z = (height[0] - h_now) * w
                for i in range(4):
                    v[i] += g[i] * z
                    for j in range(4):
                        A[i][j] += g[i] * g[j]
            if clock:
                w = 85.0 / clock[1]
                v[3] += w * (clock[0] - dt) * w
                A[3][3] += w * w
            dg = gauss(A, v)
            rx = [rx[i] + dg[i] for i in range(3)]
            dt += dg[3]
            for bi, (mg, mz) in local.items():
                b[bi] += mz - sum(mg[i] * dg[i] for i in range(4))
            if math.sqrt(sum(x * x for x in dg[:3])) < 0.05:
                break
        rms = {bi: math.sqrt(sum(z * z for z in per[bi]) / len(per[bi])) for bi in use}
        keep = [bi for bi in use if rms[bi] < drop]
        if len(keep) == len(use) or len(keep) < 3:
            break
        use = keep
    all_z = [z for bi in use for z in per[bi]]
    return rx, len(use), math.sqrt(sum(z * z for z in all_z) / len(all_z)), dt


def enu_basis(rx):
    """unit east, north, up vectors (ECEF) at rx"""
    lat, lon = ecef_latlon(rx)
    la, lo = math.radians(lat), math.radians(lon)
    return ((-math.sin(lo), math.cos(lo), 0.0),
            (-math.sin(la) * math.cos(lo), -math.sin(la) * math.sin(lo), math.cos(la)),
            (math.cos(la) * math.cos(lo), math.cos(la) * math.sin(lo), math.sin(la)))


def solve_joint_tv(sets, eph, rx0, tm, iters=10, drop=150.0, height=None, clock=None,
                   v_sigma=(50.0, 2.0)):
    """As solve_joint_t, for a phone that moves at a steady velocity over the
    window: the position is rx(t) = rx + v (t - tm), tm a time inside the
    window (GPS s). v_sigma = (horizontal, vertical) m/s holds the velocity
    near 0 as a prior: a phone hardly climbs, and few batches can't pin
    three speeds. Returns (rx at tm, v (ECEF m/s), batches used, rms, time
    error s, sigma of the horizontal speed m/s)."""
    rx = list(rx0)
    vel = [0.0, 0.0, 0.0]
    dt = 0.0
    k = len(sets)
    b = [0.0] * k
    use = list(range(k))
    wrap = lambda x: (x + MS / 2) % MS - MS / 2
    per = {}
    N = 7
    sig_v = None
    for rnd in range(3):
        for _ in range(iters):
            A = [[0.0] * N for _ in range(N)]
            v = [0.0] * N
            local = {}
            for bi in use:
                t0, meas = sets[bi]
                tau = t0 - tm
                here = [rx[i] + vel[i] * tau for i in range(3)]
                y = [(-m) % MS for _, m in meas]
                pred = []
                for prn, m in meas:
                    e = ge.nearest(eph[prn], t0 + dt)
                    r, u, rate, clk = predict(e, t0 + dt, here)
                    pred.append((r - clk * C, u, rate))
                base = wrap(y[0] - pred[0][0])
                rows, zs = [], []
                for i, (pp, u, rate) in enumerate(pred):
                    full = pp + wrap(y[i] - pp - base) + base
                    zs.append(full - (pp + b[bi]))
                    rows.append([-u[0], -u[1], -u[2], -u[0] * tau, -u[1] * tau, -u[2] * tau, rate])
                per[bi] = zs
                q = [weight(prn) for prn, _ in meas]
                n = sum(q)
                mg = [sum(w * g[i] for w, g in zip(q, rows)) / n for i in range(N)]
                mz = sum(w * z for w, z in zip(q, zs)) / n
                for w, g, z in zip(q, rows, zs):
                    gc = [g[i] - mg[i] for i in range(N)]
                    for i in range(N):
                        v[i] += w * gc[i] * (z - mz)
                        for j in range(N):
                            A[i][j] += w * gc[i] * gc[j]
                local[bi] = (mg, mz)
            east, north, up = enu_basis(rx)
            if height:
                la, lo = ecef_latlon(rx)
                h_now = math.sqrt(sum(x * x for x in rx)) - math.sqrt(sum(x * x for x in ge.ecef(la, lo, 0)))
                w = 85.0 / height[1]
                g = [up[0] * w, up[1] * w, up[2] * w, 0, 0, 0, 0.0]
                z = (height[0] - h_now) * w
                for i in range(N):
                    v[i] += g[i] * z
                    for j in range(N):
                        A[i][j] += g[i] * g[j]
            for axis, sg in ((east, v_sigma[0]), (north, v_sigma[0]), (up, v_sigma[1])):
                w = 85.0 / sg
                g = [0, 0, 0, axis[0] * w, axis[1] * w, axis[2] * w, 0.0]
                z = -sum(axis[i] * vel[i] for i in range(3)) * w
                for i in range(N):
                    v[i] += g[i] * z
                    for j in range(N):
                        A[i][j] += g[i] * g[j]
            if clock:
                w = 85.0 / clock[1]
                v[6] += w * (clock[0] - dt) * w
                A[6][6] += w * w
            dg = gauss([row[:] for row in A], v[:])
            rx = [rx[i] + dg[i] for i in range(3)]
            vel = [vel[i] + dg[3 + i] for i in range(3)]
            dt += dg[6]
            for bi, (mg, mz) in local.items():
                b[bi] += mz - sum(mg[i] * dg[i] for i in range(N))
            if math.sqrt(sum(x * x for x in dg[:3])) < 0.05 and math.sqrt(sum(x * x for x in dg[3:6])) < 0.01:
                break
        rms = {bi: math.sqrt(sum(z * z for z in per[bi]) / len(per[bi])) for bi in use}
        keep = [bi for bi in use if rms[bi] < drop]
        if len(keep) == len(use) or len(keep) < 3:
            break
        use = keep
    all_z = [z for bi in use for z in per[bi]]
    rms_all = math.sqrt(sum(z * z for z in all_z) / len(all_z))
    # the horizontal speed's sigma: the velocity block of A's inverse, scaled by the fit
    try:
        cols = []
        for j in range(N):
            e_j = [1.0 if i == j else 0.0 for i in range(N)]
            cols.append(gauss([row[:] for row in A], e_j))
        east, north, _ = enu_basis(rx)
        var = 0.0
        for axis in (east, north):
            var += sum(axis[i] * axis[k] * cols[3 + k][3 + i] for i in range(3) for k in range(3))
        sig_v = math.sqrt(max(var, 0.0) / 2) * max(rms_all, 30.0)
    except (ZeroDivisionError, ArithmeticError):
        sig_v = float("inf")
    return rx, vel, len(use), rms_all, dt, sig_v


def sat_bias(sets, eph, rx, dt):
    """{prn: (mean residual m, count)} at a solution: each batch's residuals
    less their mean (its clock bias). A satellite whose mean stays well off
    zero is biased (a reflected signal, indoors), not noisy: whole chips
    alone scatter by ~85 m rms around the truth."""
    wrap = lambda x: (x + MS / 2) % MS - MS / 2
    acc = collections.defaultdict(list)
    for t0, meas in sets:
        y = [(-m) % MS for _, m in meas]
        pred = []
        for prn, m in meas:
            e = ge.nearest(eph[prn], t0 + dt)
            r, u, rate, clk = predict(e, t0 + dt, rx)
            pred.append(r - clk * C)
        base = wrap(y[0] - pred[0])
        z = [wrap(y[i] - pred[i] - base) + base for i in range(len(meas))]
        mz = sum(z) / len(z)
        for (prn, _), zi in zip(meas, z):
            acc[prn].append(zi - mz)
    return {p: (sum(v) / len(v), len(v)) for p, v in acc.items()}


def solve_robust(sets, eph, rx0, limit=120.0, min_sats=4, height=None, clock=None):
    """solve_joint_t, then leave out the satellite with the largest steady
    bias while one passes `limit` metres, as long as enough batches keep
    `min_sats` satellites. Returns (rx, batches, rms, dt, dropped prns)."""
    dropped = []
    rx, used, rms, dt = solve_joint_t(sets, eph, rx0, height=height, clock=clock)
    while True:
        bias = sat_bias(sets, eph, rx, dt)
        worst = max(((abs(b), p) for p, (b, n) in bias.items() if n >= 5), default=None)
        if not worst or worst[0] < limit:
            break
        trial = [(t, [m for m in meas if m[0] != worst[1]]) for t, meas in sets]
        trial = [s for s in trial if len(s[1]) >= min_sats]
        if len(trial) < 3:
            break
        sets = trial
        dropped.append(worst[1])
        rx, used, rms, dt = solve_joint_t(sets, eph, rx, height=height, clock=clock)
    return rx, used, rms, dt, dropped


def tag_shift(pl):
    """A 29 record's measurement time within the millisecond, as metres to add
    to its code phase (transmit time mod 1 ms in m). Bytes 20-25, big-endian,
    count 1/128 ms: with the phone's place known, every locked GPS record of a
    burst gives the same receiver clock once (tag mod 128) / 128 ms is added,
    whatever its tag or lock stage (2026-11-14, 15 satellites locked: the
    spread between satellites in a burst fell from 18 km median to under 2 km,
    most of that the session's start time). Without it only records with equal
    tags can share a clock bias, and with many satellites locked the tags
    differ by channel (byte 25 by 8 or more: 64 chips), which gave no fix at
    all, or a wrong one, with the tag's last byte left out of the batch key."""
    return (pl[25] & 0x7f) / 128 * MS


QUICK_WINDOW = 20.0     # s of batches in a quick fix
MOVING_SIGMAS = 4.0     # a velocity is taken when its horizontal speed is this many sigmas
MOVING_MIN = 2.0        # ... and this many m/s
QUICK_CLOCK = 0.05      # s: how well the time error is held in one


def counted(sets):
    """the satellites a fix rule counts: those in two batches or more, less
    one for each constellation past the first, as each has its own clock
    bias (three GPS and two GLONASS satellites constrain what four GPS
    ones do)"""
    seen = collections.Counter(k for _, l in sets for k, _ in l)
    held = [k for k, n in seen.items() if n >= 2]
    return len(held) - max(len({k[0] for k in held if isinstance(k, tuple)}) - 1, 0)


def epochs(sets, gap=0.3):
    """the measurement times with three equations or more past the clock
    biases (each batch of n satellites gives n - 1): one batch of four, or a
    GPS batch of three and a GLONASS one of two together"""
    out, cur, last = 0, 0, None
    for t, l in sorted(sets, key=lambda s: s[0]):
        if last is None or t - last > gap:
            out += cur >= 3
            cur = 0
        cur += len(l) - 1
        last = t
    return out + (cur >= 3)


MAX_DT = 10.0           # s: a full fix's time error past this, on a synced clock, is a false solution


def fix_from(batches, ms, t_start, eph, seed, window=60.0, height=None, quick=False, clock=0.0,
             motion=False, min_batch=4, max_dt=None):
    """The daemon's fix rule over {key: (ms, [(satellite, transmit time mod 1
    ms in m)])} at log time ms: (rx, batches used, rms, satellites in the fix,
    "full" or "quick", time error s, velocity ECEF m/s or None), or None.
    With motion, a full fix is also solved with a steady velocity
    (solve_joint_tv, at the newest batch's time) and that one is taken when
    the horizontal speed is clearly not zero (over MOVING_SIGMAS sigmas and
    MOVING_MIN m/s): a static solve over a moving window lags half the
    window behind and reports no speed. Full: the batches of the last `window` s with
    four satellites or more, five satellites or more each in two batches at
    least (with the same four in every batch, position and time error can't
    be told apart: fixes kilometres off), three batches, and residuals within
    120 m rms after solve_robust. A fix more than 200 km from the seed is a
    wrong ambiguity. Quick (only if asked, when there is no full fix): four
    satellites in three batches of the last QUICK_WINDOW s, with the height
    and the time error held (at `clock`: the last full fix's, 0 before one;
    solve_joint_t): a rough position while a fifth satellite is missing.
    Replayed over three window recordings (2026-10-30) cut to four
    satellites: 46 and 104 m median where it fixes (p90 81 and 188 m); the
    full rule gives nothing there. In a full fix the time error stays free:
    held at 0 +- 0.05 s it made the first fixes better (131 -> 17 m) and the
    later ones worse on two recordings (41 -> 98 m, 79 -> 170 m median).
    min_batch: the satellites a batch needs to be used (each batch has its
    own clock bias, so a batch of n gives n - 1 equations); below 4, a fix
    can combine constellations measured at once (three GPS and two
    GLONASS, say) where none has four of its own. The satellite counts are
    counted() (one less for each constellation past the first) and the
    batch count is epochs() (times with three equations or more), so with
    one constellation and min_batch 4 the rule is the one above. The
    systems' batches can't share one clock bias: on the window recording
    a GLONASS or BeiDou batch's bias less the nearest GPS batch's jumped
    by ~140 km between pairings (their measurement times differ, and the
    time tags in bytes 20-24 count per constellation).
    max_dt: with the phone's clock known good, the largest time error (s) a
    full fix may claim: position and time error trade against each other
    over a short window, and a solution displaced in both fitted to 61 m rms
    124 km away (2026-11-14)."""
    recent = [(t_start + b_ms / 1000, l) for b_ms, l in batches.values()
              if ms - b_ms < window * 1000 and len(l) >= min_batch]
    if counted(recent) >= 5 and epochs(recent) >= 3:
        rx, used, rms, dt, dropped = solve_robust(recent, eph, seed, height=height)
        sats = {k for _, l in recent for k, _ in l} - set(dropped)
        if max_dt is not None and abs(dt) > max_dt:
            return None
        if motion and used >= 3 and rms <= 120:
            tm = max(t for t, _ in recent)
            kept = [(t, [x for x in l if x[0] not in dropped]) for t, l in recent]
            kept = [(t, l) for t, l in kept if len(l) >= min_batch]
            if len(kept) >= 3:
                mx, vel, mused, mrms, mdt, sig = solve_joint_tv(kept, eph, rx, tm, height=height)
                east, north, _ = enu_basis(mx)
                speed = math.hypot(sum(east[i] * vel[i] for i in range(3)), sum(north[i] * vel[i] for i in range(3)))
                if speed > max(MOVING_SIGMAS * sig, MOVING_MIN) and mrms <= 120 and math.dist(mx, seed) <= 200e3 \
                        and (max_dt is None or abs(mdt) <= max_dt):
                    return mx, mused, mrms, sats, "full", mdt, vel
        if used >= 3 and rms <= 120 and math.dist(rx, seed) <= 200e3:
            return rx, used, rms, sats, "full", dt, None
        return None
    if not quick or not height:
        return None
    recent = [(t, l) for t, l in recent if t_start + ms / 1000 - t < QUICK_WINDOW]
    if counted(recent) < 4 or epochs(recent) < 3:
        return None
    rx, used, rms, dt = solve_joint_t(recent, eph, seed, height=height, clock=(clock, QUICK_CLOCK))
    if used < 3 or rms > 120 or math.dist(rx, seed) > 200e3:
        return None
    return rx, used, rms, {k for _, l in recent for k, _ in l}, "quick", dt, None


def gauss(A, v):
    n = len(v)
    A = [row[:] for row in A]
    v = v[:]
    for i in range(n):
        p = max(range(i, n), key=lambda r: abs(A[r][i]))
        A[i], A[p], v[i], v[p] = A[p], A[i], v[p], v[i]
        if not A[i][i]:
            continue
        for r in range(n):
            if r != i and A[r][i]:
                f = A[r][i] / A[i][i]
                A[r] = [A[r][c] - f * A[i][c] for c in range(n)]
                v[r] -= f * v[i]
    return [v[i] / A[i][i] if A[i][i] else 0.0 for i in range(n)]


def lstsq(H, z):
    n = len(H[0])
    A = [[sum(H[k][i] * H[k][j] for k in range(len(H))) for j in range(n)] for i in range(n)]
    v = [sum(H[k][i] * z[k] for k in range(len(H))) for i in range(n)]
    for i in range(n):                              # Gauss-Jordan
        p = max(range(i, n), key=lambda r: abs(A[r][i]))
        A[i], A[p], v[i], v[p] = A[p], A[i], v[p], v[i]
        for r in range(n):
            if r != i and A[i][i]:
                f = A[r][i] / A[i][i]
                A[r] = [A[r][c] - f * A[i][c] for c in range(n)]
                v[r] -= f * v[i]
    return [v[i] / A[i][i] if A[i][i] else 0.0 for i in range(n)]


def batches(path, min_cn0):
    """{batch key: (ms, [(prn, transmit time mod 1 ms in m)])} from the probe log"""
    out = collections.OrderedDict()
    for line in open(path):
        f = line.split()
        if len(f) != 4 or f[1] != "29":
            continue
        p = bytes.fromhex(f[3])
        r = mm.record(p)
        if not r or r["sat"][0] != "G" or p[5] != 0xA0 or r["cn0"] < min_cn0:
            continue
        ms = int(f[0])
        key = (p[20:27], ms // 400)
        ms0, l = out.setdefault(key, (ms, []))
        if r["sat"][1] not in [x[0] for x in l]:
            l.append((r["sat"][1], r["codephase"] * CHIP))
    return out


def identify(sat, gnss, t, rx, lat, lon):
    """the ephemeris key of a record's satellite ("G", 5), ("R", 13)...: a
    GLONASS record names a frequency channel (k + 8) and a BeiDou one its
    PRN modulo 32, so the satellite above the horizon is taken; None if
    there's none"""
    sy, n = sat
    if sy == "G":
        cands = [("G", n)]
    elif sy == "C":
        cands = [("C", n), ("C", n + 32)]
    else:
        cands = [k for k, l in gnss.items() if k[0] == "R" and l[0]["k"] == n - 8]
    best = None
    for k in cands:
        if k not in gnss:
            continue
        _, el = ge.look_any(ge.nearest(gnss[k], t), t, rx, lat, lon)
        if el > 0 and (best is None or el > best[0]):
            best = (el, k)
    return best[1] if best else None


def batches_gnss(path, min_cn0, gnss, t_start, rx, lat, lon, systems="GRC", doppler=False):
    """as batches(), for GPS, GLONASS and BeiDou: {batch key: (ms, [(key,
    transmit time mod 1 ms in m)])}, keys from identify(). Each batch is one
    constellation's, with its own clock bias in the solution, so the offsets
    between the systems' times and receiver paths need no unknowns of
    their own."""
    out = collections.OrderedDict()
    ident = {}
    for line in open(path):
        f = line.split()
        if len(f) != 4 or f[1] != "29":
            continue
        p = bytes.fromhex(f[3])
        r = mm.record(p)
        if not r or r["sat"][0] not in systems or p[5] != 0xA0 or r["cn0"] < min_cn0:
            continue
        ms = int(f[0])
        # which satellite: once a minute is enough
        ik = (r["sat"], ms // 60000)
        if ik not in ident:
            ident[ik] = identify(r["sat"], gnss, t_start + ms / 1000, rx, lat, lon)
        key = ident[ik]
        if key is None:
            continue
        bk = (r["sat"][0], p[20:27], ms // 400)
        ms0, l = out.setdefault(bk, (ms, []))
        if key not in [x[0] for x in l]:
            m = r["codephase"] / r["chips"] * MS
            l.append((key, m, r["doppler"], MS / r["chips"]) if doppler else (key, m))
    return out


def enu(d, lat, lon):
    la, lo = math.radians(lat), math.radians(lon)
    e = -math.sin(lo) * d[0] + math.cos(lo) * d[1]
    n = -math.sin(la) * math.cos(lo) * d[0] - math.sin(la) * math.sin(lo) * d[1] + math.cos(la) * d[2]
    u = math.cos(la) * math.cos(lo) * d[0] + math.cos(la) * math.sin(lo) * d[1] + math.sin(la) * d[2]
    return e, n, u


def main():
    if len(sys.argv) < 7:
        sys.exit(__doc__)
    log, brdc, start = sys.argv[1:4]
    lat, lon, h = map(float, sys.argv[4:7])
    truth = None
    if "--truth" in sys.argv:
        i = sys.argv.index("--truth")
        truth = tuple(map(float, sys.argv[i + 1:i + 4]))
    min_cn0 = 20
    eph = ge.load(brdc)
    t_start = ge.gps_seconds(datetime.datetime.fromisoformat(start).replace(tzinfo=datetime.timezone.utc))
    rx0 = ge.ecef(lat, lon, h)
    fixes = []
    for key, (ms, meas) in batches(log, min_cn0).items():
        meas = [m for m in meas if m[0] in eph]
        if len(meas) < 5:
            continue
        rx, b, dt, res = solve(meas, eph, t_start + ms / 1000, rx0)
        rms = math.sqrt(sum(x * x for x in res) / len(res))
        fixes.append((ms, rx, len(meas), rms, dt))
    if not fixes:
        sys.exit("no batch with five satellites or more")
    for ms, rx, n, rms, dt in fixes:
        line = "%6.1f s  %d sats  residual rms %6.0f m  time error %+.3f s" % (ms / 1000, n, rms, dt)
        if truth:
            e, nn, u = enu([rx[k] - ge.ecef(*truth)[k] for k in range(3)], truth[0], truth[1])
            line += "  off by %5.0f m horizontal, %+6.0f m up" % (math.hypot(e, nn), u)
        print(line)
    good = [f for f in fixes if f[3] < 150]
    if good:
        med = [sorted(f[1][k] for f in good)[len(good) // 2] for k in range(3)]
        line = "median of %d fixes (residual rms < 150 m)" % len(good)
        if truth:
            e, nn, u = enu([med[k] - ge.ecef(*truth)[k] for k in range(3)], truth[0], truth[1])
            line += ": off by %.0f m horizontal, %+.0f m up" % (math.hypot(e, nn), u)
        print(line)
    # all batches at once, starting from the median (or the a-priori position)
    sets = [(t_start + ms / 1000, [m for m in meas if m[0] in eph])
            for ms, meas in batches(log, min_cn0).values()]
    sets = [s for s in sets if len(s[1]) >= 5]
    rx, used, rms = solve_joint(sets, eph, med if good else rx0)
    lat_, lon_ = ecef_latlon(rx)
    line = "joint fix over %d batches (residual rms %.0f m)" % (used, rms)
    if truth:
        e, nn, u = enu([rx[k] - ge.ecef(*truth)[k] for k in range(3)], truth[0], truth[1])
        line += ": off by %.0f m horizontal, %+.0f m up" % (math.hypot(e, nn), u)
    else:
        line += ": %.5f %.5f" % (lat_, lon_)
    print(line)
    # one time error for all batches; four satellites are enough then
    sets4 = [(t_start + ms / 1000, [m for m in meas if m[0] in eph])
             for ms, meas in batches(log, min_cn0).values()]
    sets4 = [s for s in sets4 if len(s[1]) >= 4]
    rx0j = rx
    rx, used, rms, dt = solve_joint_t(sets4, eph, rx0j)
    lat_, lon_ = ecef_latlon(rx)
    line = "joint fix, one time error (%+.3f s), over %d batches (residual rms %.0f m)" % (dt, used, rms)
    if truth:
        e, nn, u = enu([rx[k] - ge.ecef(*truth)[k] for k in range(3)], truth[0], truth[1])
        line += ": off by %.0f m horizontal, %+.0f m up" % (math.hypot(e, nn), u)
    else:
        line += ": %.5f %.5f" % (lat_, lon_)
    print(line)
    bias = sat_bias(sets4, eph, rx, dt)
    print("  steady bias per satellite: " + ", ".join(
        "G%d %+.0f m" % (p, b) for p, (b, n) in sorted(bias.items(), key=lambda kv: -abs(kv[1][0]))))
    rx, used, rms, dt, dropped = solve_robust(sets4, eph, rx0j)
    lat_, lon_ = ecef_latlon(rx)
    line = "robust fix, without %s, over %d batches (residual rms %.0f m)" % (
        " ".join("G%d" % p for p in dropped) or "none", used, rms)
    if truth:
        e, nn, u = enu([rx[k] - ge.ecef(*truth)[k] for k in range(3)], truth[0], truth[1])
        line += ": off by %.0f m horizontal, %+.0f m up" % (math.hypot(e, nn), u)
    else:
        line += ": %.5f %.5f" % (lat_, lon_)
    print(line)


def ecef_latlon(r):
    a, f = 6378137.0, 1 / 298.257223563
    e2 = f * (2 - f)
    lon = math.atan2(r[1], r[0])
    p = math.hypot(r[0], r[1])
    lat = math.atan2(r[2], p * (1 - e2))
    for _ in range(5):
        n = a / math.sqrt(1 - e2 * math.sin(lat) ** 2)
        lat = math.atan2(r[2] + e2 * n * math.sin(lat), p)
    return math.degrees(lat), math.degrees(lon)


if __name__ == "__main__":
    main()
