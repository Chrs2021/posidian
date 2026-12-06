#!/usr/bin/env python3
"""
own02.py: put our own channel assignments (GPS, BeiDou, GLONASS) into a
probe script.

    tools/gnss/own02.py SCRIPT BRDC.rnx LAT LON HEIGHT START_UTC [OFFSET_HZ] > own.script

SCRIPT is a replay script (stpgps-script.py) of a libmnl session. Every GPS
02 frame in it is rewritten: its Doppler becomes the one gpseph.py computes
from the broadcast ephemeris BRDC.rnx for the receiver at LAT/LON/HEIGHT, at
the time the probe will send it (START_UTC, ISO, plus the frame's script
time), plus OFFSET_HZ (default -150: libmnl's 02 Doppler sits a common
145-152 Hz below the geometric one; docs/gnss.md). Its other fields are held
at that satellite's first frame in the script (search mode), so nothing of
libmnl's tracking carries over. BeiDou and GLONASS 02 frames are rewritten
the same way from their broadcast ephemeris in the same file, with the
offsets libmnl's own frames show against ours (a base capture, 2026-10-30):
BeiDou -494 Hz on B1I, GLONASS +483 + 13.4 k Hz on its channel k (the
receiver clock's drift, ~24 ppm, scaled to each channel's carrier, it
seems); a GLONASS frame names a frequency channel (k + 8), shared by two
antipodal satellites, so the one above the horizon is used. The setup and
clock frames are replayed as they were. A line `# own02 ...` at the top
says what was done. The output says where the receiver was: keep it
local, like the scripts.
"""
import datetime
import importlib.util
import os
import struct
import sys


def load_gpseph():
    here = os.path.dirname(os.path.abspath(__file__))
    spec = importlib.util.spec_from_file_location("gpseph", os.path.join(here, "gpseph.py"))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


BDS_OFFSET = -494.0             # Hz, libmnl's BeiDou 02 against ours
GLO_OFFSET = (483.0, 13.4)      # Hz: a + b k for GLONASS channel k
# Those two were measured with the crystal 24.4 ppm off (the preloader's trim):
# against GPS's -150 they are that error on each carrier's distance from L1
# (B1I -14.3 MHz: -349 Hz; G1 +26.6 MHz: +648 Hz, + 13.7 Hz a channel). With
# the crystal on frequency (the modem's trim) all three take GPS's offset.
PPM_REF = 24.4


def offsets(offset, clock_ppm):
    """(BeiDou's offset, GLONASS's a, b) for GPS's offset and the clock's error"""
    s = clock_ppm / PPM_REF
    return (offset + (BDS_OFFSET + 150.0) * s, offset + (GLO_OFFSET[0] + 150.0) * s, GLO_OFFSET[1] * s)


def rewrite(lines, ge, eph, rx, lat, lon, t0, offset=-150.0, gnss=None):
    """the script's lines with every GPS 02 frame rewritten (see above) for a
    probe starting at GPS seconds t0, and BeiDou's and GLONASS's too when
    gnss (gpseph.load_gnss) is given; returns (lines, rewritten, skipped)"""
    held = {}           # (constellation, number) -> payload bytes 12-19 of its first frame
    done = skipped = 0
    out = []
    glo = {}            # frequency channel -> slots
    memo = {}           # (system, number, 2 s step) -> (Doppler, elevation): Doppler
                        # moves under 1 Hz/s, and GLONASS orbits are costly
    def look(key, t):
        m = (key, int(t // 2), offset)
        if m not in memo:
            memo[m] = ge.look_any(ge.nearest(gnss[key], t), t, rx, lat, lon)
        return memo[m]
    for (sy, n), l in (gnss or {}).items():
        if sy == "R":
            glo.setdefault(l[0]["k"], []).append(n)
    for line in lines:
        f = line.split()
        if len(f) == 3 and f[1] == "02":
            p = bytearray.fromhex(f[2])
            t = t0 + int(f[0].lstrip("+")) / 1000 if len(p) == 20 else 0
            dop = None
            if len(p) == 20 and p[1] == 0x01:
                if p[0] in eph:
                    dop, _ = ge.look(ge.nearest(eph[p[0]], t), t, rx, lat, lon)
                    dop += offset
            elif len(p) == 20 and p[1] == 0x20 and gnss is not None:
                if ("C", p[0]) in gnss:
                    dop = look(("C", p[0]), t)[0] + BDS_OFFSET
            elif len(p) == 20 and p[1] == 0x10 and gnss is not None:
                k = p[0] - 8
                seen = [look(("R", n), t) for n in glo.get(k, [])]
                if seen:
                    dop = max(seen, key=lambda de: de[1])[0] + GLO_OFFSET[0] + GLO_OFFSET[1] * k
            if dop is not None:
                struct.pack_into("<i", p, 8, round(dop * 65536))
                p[12:20] = held.setdefault((p[1], p[0]), bytes(p[12:20]))
                line = "%s 02 %s" % (f[0], p.hex())
                done += 1
            elif len(p) == 20 and p[1] in (0x01, 0x10, 0x20):
                skipped += 1
        out.append(line.rstrip("\n"))
    return out, done, skipped


CON = {"G": 0x01, "R": 0x10, "C": 0x20}


# How old a GLONASS broadcast orbit may be to aim a search. The broadcast file
# lags real time by over an hour (82 min for its newest GLONASS orbit, 2026-11-14),
# so at one hour no GLONASS satellite was searched at all; integrated forward
# (gpseph's Runge-Kutta) for a few hours it still gives the Doppler to a few Hz.
GLO_AGE = 3 * 3600


def visible(ge, gnss, rx, lat, lon, t, mask=5.0):
    """[(elevation, constellation byte, 02 satellite byte, key)] above the mask
    at GPS seconds t, highest first (GLONASS: one satellite per channel)"""
    out = {}
    for key, l in gnss.items():
        e = ge.nearest(l, t)
        if abs(t - e["t_toe"]) > (GLO_AGE if key[0] == "R" else 4 * 3600):
            continue
        _, el = ge.look_any(e, t, rx, lat, lon)
        if el < mask:
            continue
        sat = e["k"] + 8 if key[0] == "R" else key[1]
        if key[0] == "C" and sat > 63:
            continue
        k = (CON[key[0]], sat)
        if k not in out or el > out[k][0]:
            out[k] = (el, CON[key[0]], sat, key)
    return sorted(out.values(), reverse=True)


# Bytes 12-19 of a 02 frame for a satellite the chip tracks, as libmnl sends
# them once it has one (run6, 2026-10): [b12 ~30][00][u16 window 4 Hz (GLONASS
# 3)][01 03: track][tail], where the tail's bit 1 is set while the chip's
# record is not in full lock (status bytes 6-7 other than 0261). Until then
# (and here, always, before 2026-11-10) the search form: window 512, mode 01 00.
TRACK_02 = {0x01: ("1e00040001034100", "1e00040001034300"),
            0x10: ("2100030001030100", "2100030001030300"),
            0x20: ("2100040001034100", "2100040001034300")}


def regenerate(lines, ge, eph, gnss, rx, lat, lon, t0, offset=-150.0, clock_ppm=PPM_REF, tracked=None, cache=None,
               gps_window=None, gps_offset=None, gps_hold=None, cr_offset=None, cr_window=None,
               per_sat=None):
    """the script with every write group's 02 frames replaced by frames for
    the satellites above the horizon at that moment (from the ephemeris),
    and every 03 satellite list by theirs: the base capture's own list goes
    stale within hours. Each new frame takes the group's time fields (bytes
    2-7) from the group's first frame of that constellation and bytes 12-19
    (search mode, window) from the constellation's first frame in the
    script. tracked = {(constellation byte, 02 satellite byte): in full lock}
    gives those satellites the track form (TRACK_02) instead. cache = a dict
    kept between calls for a session written piece by piece (the Doppler and
    sky tables). gps_window = the GPS search frames' window in Hz instead of
    the template's 512 (with byte 12-13 at window + 7, as libmnl's narrowed
    frames have it); gps_offset = GPS's offset alone, BeiDou's and GLONASS's
    staying as offset gives them; gps_hold = (satellites, offset): those GPS
    satellites (02 satellite bytes) take that offset instead of gps_offset, so
    a search term being dithered doesn't move satellites already locked;
    cr_offset = GLONASS's and BeiDou's centres at geometric + this (the one
    receiver clock term, as libmnl aims all three) instead of their own
    offsets, and cr_window their search window in Hz. per_sat = {(constellation
    byte, 02 satellite byte): (shift Hz, window Hz or None)}: that satellite's
    search centre moved by shift and its window set (the daemon's per-satellite
    steering); search form only. Returns (lines, frames written, satellites at the start)."""
    lines = [l.rstrip("\n") for l in lines]
    tmpl = {}                   # constellation byte -> bytes 12-19 of its first frame
    for line in lines:
        f = line.split()
        if len(f) == 3 and f[1] == "02":
            p = bytes.fromhex(f[2])
            if len(p) == 20:
                tmpl.setdefault(p[1], p[12:20])
    glo = {}
    for (sy, n), l in gnss.items():
        if sy == "R":
            glo.setdefault(l[0]["k"], []).append(n)
    cache = cache if cache is not None else {}
    memo = cache.setdefault("memo", {})
    if len(memo) > 4000:
        memo.clear()
    bds, glo_a, glo_b = offsets(offset, clock_ppm)

    def doppler(con, key, sat, t):
        g_off = offset if gps_offset is None else gps_offset
        if con == 0x01 and gps_hold and sat in gps_hold[0]:
            g_off = gps_hold[1]
        m = (key, int(t // 2), offset, g_off, cr_offset)
        if m not in memo:
            d, _ = ge.look_any(ge.nearest(gnss[key], t), t, rx, lat, lon)
            if con == 0x01:
                d += g_off
            elif cr_offset is not None:
                d += cr_offset
            elif con == 0x20:
                d += bds
            else:
                d += glo_a + glo_b * (sat - 8)
            memo[m] = d
        return memo[m]

    sky = cache.setdefault("sky", {})    # 10 s step -> visible list
    if len(sky) > 50:
        sky.clear()

    def sats(t):
        s = int(t // 10)
        if s not in sky:
            sky[s] = visible(ge, gnss, rx, lat, lon, t)
        return sky[s]

    out, done = [], 0
    i = 0
    while i < len(lines):
        # a write group: a line and the "+" lines after it
        j = i + 1
        while j < len(lines) and lines[j].startswith("+"):
            j += 1
        group = lines[i:j]
        i = j
        stamp = group[0].split()[0] if group[0] and not group[0].startswith("#") else None
        if stamp is None or not any(len(l.split()) == 3 and l.split()[1] in ("02", "03") for l in group):
            out += group
            continue
        t = t0 + int(stamp.lstrip("+")) / 1000
        vis = sats(t)
        new = []
        cons_done = set()
        for line in group:
            f = line.split()
            if len(f) == 3 and f[1] == "03" and f[2].startswith("00"):
                body = bytes([0x00, len(vis)]) + b"".join(bytes([sat, con]) for _, con, sat, _ in vis)
                new.append(("%s 03 %s" % (stamp, body.hex())))
                continue
            if len(f) == 3 and f[1] == "02":
                p = bytes.fromhex(f[2])
                if len(p) != 20 or p[1] not in tmpl:
                    new.append(line)
                    continue
                if p[1] in cons_done:
                    continue
                cons_done.add(p[1])
                for el, con, sat, key in vis:
                    if con != p[1]:
                        continue
                    q = bytearray(p)
                    q[0] = sat
                    lock = (tracked or {}).get((con, sat))
                    shift, win = (per_sat or {}).get((con, sat), (0.0, None)) if lock is None else (0.0, None)
                    struct.pack_into("<i", q, 8, round((doppler(con, key, sat, t) + shift) * 65536))
                    q[12:20] = tmpl[con] if lock is None else bytes.fromhex(TRACK_02[con][0 if lock else 1])
                    if lock is None and con == 0x01 and gps_window:
                        struct.pack_into("<HH", q, 12, gps_window + 7, gps_window)
                    if lock is None and con != 0x01 and cr_window:
                        struct.pack_into("<HH", q, 12, cr_window + 7, cr_window)
                    if win:
                        struct.pack_into("<HH", q, 12, win + 7, win)
                    new.append("%s 02 %s" % (stamp, q.hex()))
                    done += 1
                continue
            new.append(line)
        # keep the write-group marking: first line plain, the rest "+"
        for k, line in enumerate(new):
            f = line.split(None, 1)
            ts = f[0].lstrip("+")
            out.append(("+" if k else "") + ts + " " + f[1])
    first = sats(t0)
    return out, done, len(first)


def main():
    if len(sys.argv) < 7:
        sys.exit(__doc__)
    ge = load_gpseph()
    eph = ge.load(sys.argv[2])
    lat, lon, h = map(float, sys.argv[3:6])
    start = datetime.datetime.fromisoformat(sys.argv[6]).replace(tzinfo=datetime.timezone.utc)
    offset = float(sys.argv[7]) if len(sys.argv) > 7 and not sys.argv[7].startswith("--") else -150.0
    gnss = None if "--gps-only" in sys.argv else ge.load_gnss(sys.argv[2])
    if gnss is not None and "--keep-list" not in sys.argv:
        lines, done, nsat = regenerate(open(sys.argv[1]), ge, eph, gnss, ge.ecef(lat, lon, h),
                                       lat, lon, ge.gps_seconds(start), offset)
        print("# own02 start %s offset %+.0f Hz (satellites from the ephemeris)" % (sys.argv[6], offset))
        print("\n".join(lines))
        print("own02: %d frames written, %d satellites above 5 degrees at the start" % (done, nsat),
              file=sys.stderr)
        return
    lines, done, skipped = rewrite(open(sys.argv[1]), ge, eph, ge.ecef(lat, lon, h), lat, lon,
                                   ge.gps_seconds(start), offset, gnss)
    print("# own02 start %s offset %+.0f Hz" % (sys.argv[6], offset))
    print("\n".join(lines))
    print("own02: %d frames rewritten, %d without ephemeris" % (done, skipped), file=sys.stderr)


if __name__ == "__main__":
    main()
