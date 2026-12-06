#!/usr/bin/env python3
"""
fix-ab.py: compare the fixes two GNSS daemons give in the same place, by
distance only (written for the Rust port of titan-gnss-open, 2026-11-17).

    fix-ab.py record LABEL SECONDS [DIR]   # gpsd's fixes for SECONDS into DIR/LABEL.jsonl
    fix-ab.py compare DIR                  # every label against the others

record watches gpsd (localhost:2947) and keeps each TPV with a fix (mode 2
or 3): its time, mode and position, in DIR (default /root/gnss-ab) on the
phone. compare prints, for each label, how many fixes came, when the first
came after the recording began, and the spread of its fixes about their
median (p50, p90 m); and between labels the distance of their medians.
The files say where the phone was: they stay on the phone. Nothing here
prints a position.
"""
import json
import math
import os
import socket
import statistics
import sys
import time


def record(label, seconds, d):
    os.makedirs(d, exist_ok=True)
    out = open(os.path.join(d, label + ".jsonl"), "w")
    t0 = time.time()
    out.write(json.dumps({"start": t0}) + "\n")
    end = t0 + seconds
    while time.time() < end:
        try:
            s = socket.create_connection(("127.0.0.1", 2947), timeout=5)
            s.sendall(b'?WATCH={"enable":true,"json":true}\n')
            f = s.makefile()
            while time.time() < end:
                line = f.readline()
                if not line:
                    break
                try:
                    m = json.loads(line)
                except ValueError:
                    continue
                if m.get("class") == "TPV" and m.get("mode", 0) >= 2 and "lat" in m:
                    out.write(json.dumps({"t": time.time(), "mode": m["mode"], "lat": m["lat"], "lon": m["lon"]}) + "\n")
                    out.flush()
        except (OSError, socket.timeout):
            time.sleep(2)
    out.close()


def dist(a, b):
    la1, lo1, la2, lo2 = map(math.radians, (a[0], a[1], b[0], b[1]))
    h = math.sin((la2 - la1) / 2) ** 2 + math.cos(la1) * math.cos(la2) * math.sin((lo2 - lo1) / 2) ** 2
    return 2 * 6371000 * math.asin(math.sqrt(h))


def pct(v, p):
    v = sorted(v)
    return v[min(len(v) - 1, int(p * len(v)))] if v else float("nan")


def compare(d):
    runs = {}
    for name in sorted(os.listdir(d)):
        if not name.endswith(".jsonl"):
            continue
        rows = [json.loads(l) for l in open(os.path.join(d, name))]
        start = rows[0].get("start") if rows else None
        fixes = [r for r in rows if "lat" in r]
        if not fixes:
            print("%-12s no fixes" % name[:-6])
            continue
        med = (statistics.median(r["lat"] for r in fixes), statistics.median(r["lon"] for r in fixes))
        spread = [dist(med, (r["lat"], r["lon"])) for r in fixes]
        runs[name[:-6]] = med
        print("%-12s %4d fixes, first %5.0f s in, spread p50 %5.0f m p90 %5.0f m" % (
            name[:-6], len(fixes), fixes[0]["t"] - start if start else float("nan"), pct(spread, 0.5), pct(spread, 0.9)))
    names = sorted(runs)
    for i, a in enumerate(names):
        for b in names[i + 1:]:
            print("%-12s to %-12s medians %5.0f m apart" % (a, b, dist(runs[a], runs[b])))


def main():
    a = sys.argv[1:]
    if len(a) >= 3 and a[0] == "record":
        record(a[1], float(a[2]), a[3] if len(a) > 3 else "/root/gnss-ab")
    elif len(a) >= 1 and a[0] == "compare":
        compare(a[1] if len(a) > 1 else "/root/gnss-ab")
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main()
