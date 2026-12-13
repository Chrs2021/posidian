#!/usr/bin/env python3
"""Refuse app binaries older than their sources: for each crate under userspace/ with a build
in out/ (out/NAME, out/deb13/NAME, out/titan-phone/NAME, out/titan-ims/NAME), its newest
source file (.rs, .toml, .lock, .glsl, .css), its path dependencies' included, must not be newer
than the build. A release image once shipped a titan-shell from before its first-boot hook
existed (2026-12-01), so the setup never started.

    tools/slim/check-stale.py [ROOT]      exit 1 and list them if any is stale
"""
import glob
import os
import re
import sys
import time

ROOT = sys.argv[1] if len(sys.argv) > 1 else os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
SRC = (".rs", ".toml", ".lock", ".glsl", ".css")
# builds no image installs any more
IGNORE = {"titan-gnss"}   # the libmnl bridge, replaced by titan-gnss-open


def deps(d, seen):
    if d in seen:
        return
    seen.add(d)
    t = open(os.path.join(d, "Cargo.toml")).read()
    for m in re.finditer(r'path\s*=\s*"([^"]+)"', t):
        p = os.path.normpath(os.path.join(d, m.group(1)))
        if os.path.exists(os.path.join(p, "Cargo.toml")):
            deps(p, seen)


def newest(d):
    best = (0.0, "")
    for root, dirs, files in os.walk(d):
        dirs[:] = [x for x in dirs if not x.startswith("target")]
        for f in files:
            if f.endswith(SRC):
                p = os.path.join(root, f)
                best = max(best, (os.path.getmtime(p), p))
    return best


stale = []
for ct in sorted(glob.glob(os.path.join(ROOT, "userspace", "titan-*", "Cargo.toml"))):
    d = os.path.dirname(ct)
    names = set(re.findall(r'name\s*=\s*"([^"]+)"', open(ct).read()))
    for n in sorted(names - IGNORE):
        outs = [os.path.join(ROOT, "out", sub, n) for sub in ("deb13", "", "titan-phone", "titan-ims")]
        outs = [p for p in outs if os.path.isfile(p)]
        if not outs:
            continue
        # build-slim.sh takes the Debian 13 build where there is one, so that one is judged
        # (a newer Debian 12 build hid a stale out/deb13/titan-dialer, 2026-12-12)
        deb13 = os.path.join(ROOT, "out", "deb13", n)
        built = os.path.getmtime(deb13) if deb13 in outs else max(os.path.getmtime(p) for p in outs)
        seen = set()
        deps(d, seen)
        src = max(newest(x) for x in seen)
        if src[0] > built + 60:
            stale.append(f"{n}: built {time.strftime('%m-%d %H:%M', time.localtime(built))}, "
                         f"{os.path.relpath(src[1], ROOT)} {time.strftime('%m-%d %H:%M', time.localtime(src[0]))}")
for s in stale:
    print("stale:", s, file=sys.stderr)
sys.exit(1 if stale else 0)
