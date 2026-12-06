#!/usr/bin/env python3
"""
replay_py.py: the Python daemon's own session() over a recorded probe log,
for comparing the Rust port's (`titan-gnss-open replay`) with it.

    userspace/titan-gnss-open/tests/replay_py.py DIR

DIR (local, under out/: never in the repository) holds session.log (a
TITAN_GNSS_RECORD log: a "start" line, then the probe's lines), brdc.rnx
and position (the seed). The probe is replaced by the log, the clock by the
log's times, the clock taken as synchronised; the fixes go to
DIR/python-fixes.jsonl. Then

    TITAN_GNSS_REPLAY_DIR=DIR cargo test --release replay_against_python

compares the two by distance. Nothing here prints a position.
"""
import datetime
import importlib.machinery
import importlib.util
import json
import os
import shutil
import sys
import tempfile
import types

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", "..", ".."))


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    d = sys.argv[1]
    lines = open(os.path.join(d, "session.log")).read().splitlines()
    start = datetime.datetime.fromisoformat(lines[0].split()[1]).replace(tzinfo=datetime.timezone.utc).timestamp()
    lat, lon = map(float, open(os.path.join(d, "position")).read().split()[:2])
    lib = tempfile.mkdtemp()
    for f in ("gpseph.py", "snapfix.py", "own02.py", "navsub.py", "session.py", "meas-match.py", "stpgps-decode.py"):
        shutil.copy(os.path.join(ROOT, "tools", "gnss", f), lib)
    shutil.copy(os.path.join(ROOT, "userspace", "titan-gnss-open", "titan-gnss-open"), os.path.join(lib, "daemon.py"))
    state = tempfile.mkdtemp()
    shutil.copy(os.path.join(d, "brdc.rnx"), os.path.join(state, "brdc.rnx"))
    os.environ["TITAN_GNSS_OPEN_STATE"] = state
    spec = importlib.util.spec_from_loader("daemon", importlib.machinery.SourceFileLoader("daemon", os.path.join(lib, "daemon.py")))
    dm = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(dm)

    clock = [start]
    dm.time = types.SimpleNamespace(time=lambda: clock[0], sleep=lambda s: None)

    class Out:
        def __iter__(self):
            for l in lines[1:]:
                f = l.split()
                if f and f[0].isdigit():
                    clock[0] = start + int(f[0]) / 1000
                yield l + "\n"

    class Probe:
        pid = 0
        stdin = types.SimpleNamespace(write=lambda s: None, flush=lambda: None, close=lambda: None)
        stdout = Out()
        stderr = iter(())
        def poll(self):
            return None
        def wait(self):
            return 0
    dm.subprocess = types.SimpleNamespace(Popen=lambda *a, **k: Probe(), PIPE=None, run=lambda *a, **k: None)
    dm.threading = types.SimpleNamespace(Thread=lambda **k: types.SimpleNamespace(start=lambda: None))
    dm.os.killpg = lambda *a: None
    dm.status = lambda *a, **k: None
    dm.clock_synced = lambda: True

    # which fix the daemon took: its rule over `batches`, then `merged`
    attempt, fixes = [], []
    fix_from = dm.sf.fix_from
    def spy(which, ms, *a, **k):
        if not which or len(next(iter(which))) == 3:
            attempt.clear()
        g = fix_from(which, ms, *a, **k)
        attempt.append((ms, g))
        return g
    dm.sf.fix_from = spy
    def send_fix(*a, **k):
        got = None
        for ms, g in attempt:
            if g is not None and (got is None or g[4] == "full"):
                got = (ms, g)
            if got and got[1][4] == "full":
                break
        ms, g = got
        fixes.append({"ms": ms, "kind": g[4], "x": g[0][0], "y": g[0][1], "z": g[0][2], "used": g[1], "rms": g[2],
                      "dt": g[5], "sats": len(g[3])})
    dm.send_fix = send_fix
    sock = types.SimpleNamespace(sendto=lambda *a: None)
    eph = dm.ge.load(os.path.join(state, "brdc.rnx"))
    dm.session(eph, "fresh", lat, lon, sock, "modem")
    with open(os.path.join(d, "python-fixes.jsonl"), "w") as f:
        for x in fixes:
            f.write(json.dumps(x) + "\n")
    print("python: %d fixes" % len(fixes), file=sys.stderr)
    shutil.rmtree(lib)
    shutil.rmtree(state)


if __name__ == "__main__":
    main()
