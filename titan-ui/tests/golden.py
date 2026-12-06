#!/usr/bin/python3
"""Record titan_water4's physics as tests/golden.json for titan-ui's tests (physics.rs): a
spring settling, and the membrane pressed at the rim, in the middle, leaning, sloshing, then
released. Run with titan_water4 importable (the Debian chroot: PYTHONPATH=.../dist-packages).

    python3 golden.py > golden.json
"""
import json
import sys

import titan_water4 as w


def spring():
    s = w.Spring(0.0, 200, 19, 0.001)
    s.t = 1.0
    out = []
    for _ in range(60):
        s.step(1 / 120)
        out.append([s.x, s.v])
    return out


def membrane(name, poke=None, lean=None, ext=None, frames=90, release_at=45):
    m = w.Membrane()
    if lean:
        m.set_lean(*lean)
    if poke:
        m.poke_at(*poke)
    if ext:
        m.ext = tuple(ext)
    out = []
    for i in range(frames):
        if i == release_at:
            m.poke = None
            m.ext = (0.0, 0.0, 0.0)
        moving = m.step(1 / 60)
        out.append({"o": m.o.tolist(), "f": w.fourier(m.o), "moving": bool(moving)})
    case = {"name": name, "frames": out, "release_at": release_at}
    if poke:
        case["poke"] = list(poke)
    if lean:
        case["lean"] = list(lean)
    if ext:
        case["ext"] = list(ext)
    return case


json.dump({
    "spring": spring(),
    "membrane": [
        membrane("rim", poke=(40.0, 12.0)),
        membrane("middle", poke=(3.0, -2.0)),
        membrane("lean", lean=(0.4, 0.7)),
        membrane("slosh", ext=(3.0, -1.5, 0.8)),
        membrane("everything", poke=(-30.0, 25.0), lean=(-0.3, 0.2), ext=(-2.0, 1.0, 0.0)),
    ],
}, sys.stdout)
