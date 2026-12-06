#!/usr/bin/env python3
"""pOSidian's logo, drawn as geometry (no font): a monoline wordmark whose "OS" is water (the
desktop's water look), whose first i is Poseidon's trident and whose second i's dot is a drop;
and a mark for square places (an icon, the boot splash): the O's water with the trident in it.
  python3 userspace/debian/branding/gen-logo.py OUT
writes OUT/posidian-wordmark-{dark,light}.svg (for dark and for light backgrounds) and
OUT/posidian-mark.svg, OUT/posidian-splash.svg (the boot splash, 720x720), and for the programs
that animate the water (titan-splash, titan-about): the splash and the dark wordmark without
their water (*-dry.svg) and the water as numbers (*-water.json). render.sh renders them."""
import json
import math
import os
import sys

W = 9.0  # stroke
BASE, XTOP, CAP, ASC, DESC = 100.0, 60.0, 44.0, 40.0, 122.0
GAP = 17.0  # between glyphs' centre lines

WATER = [("0", "#7FE3F0"), ("0.55", "#3FA9E8"), ("1", "#2A63D6")]
DEEP = [("0", "#3FA9E8"), ("1", "#1C3FA8")]


def gradient(id_, stops, x1=0, y1=0, x2=0, y2=1):
    s = "".join(f'<stop offset="{o}" stop-color="{c}"/>' for o, c in stops)
    return f'<linearGradient id="{id_}" x1="{x1}" y1="{y1}" x2="{x2}" y2="{y2}">{s}</linearGradient>'


def line(d, stroke):
    return f'<path d="{d}" fill="none" stroke="{stroke}" stroke-width="{W}" stroke-linecap="round" stroke-linejoin="round"/>'


def wave(x0, x1, y, amp, n):
    """a sine's path across x0..x1 at height y, as cubic segments"""
    seg = (x1 - x0) / n
    d = f"M{x0:.2f},{y:.2f}"
    for k in range(n):
        a, b = x0 + k * seg, x0 + (k + 1) * seg
        s = -amp if k % 2 == 0 else amp
        d += f" C{a + seg * 0.36:.2f},{y + s:.2f} {b - seg * 0.36:.2f},{y + s:.2f} {b:.2f},{y:.2f}"
    return d


# ---- glyphs: each takes the left of its centre lines, returns (svg, width) ----

def ring(cx, cy, r, stroke):
    return f'<circle cx="{cx}" cy="{cy}" r="{r}" fill="none" stroke="{stroke}" stroke-width="{W}"/>'


def g_p(x, ink):
    return line(f"M{x},{XTOP} V{DESC}", ink) + ring(x + 20, 80, 20, ink), 40


def water(cx, cy, clip, x0, x1, bottom, layers):
    """the water in a ring, for the programs that animate it (titan-splash, titan-about): a disc
    (cx, cy, clip) holding waves, each wave() as a sine, y = base - peak sin(2 pi (x - x0) /
    period + phase), phase = 2 pi speed t (speed in periods a second), filled down to bottom with
    a vertical gradient from the wave's crest (top) to bottom, at an opacity; drawn in order"""
    out = []
    for base, amp, n, stops, opacity, speed in layers:
        peak = 0.75 * amp  # a wave() half-period's height: its cubic's middle, 3/4 of amp
        out.append({"base": base, "peak": peak, "period": 2 * (x1 - x0) / n, "x0": x0, "speed": speed,
                    "opacity": opacity, "top": base - peak, "bottom": bottom,
                    "stops": [[float(o), [int(c[i:i + 2], 16) for i in (1, 3, 5)]] for o, c in stops]})
    return {"cx": cx, "cy": cy, "r": clip, "layers": out}


def g_O(x, ink, uid, waters=None):
    """the O, water in it; with a waters list, the water goes there instead (to be animated)"""
    r = (BASE - CAP) / 2
    cx, cy = x + r, CAP + r
    inner = r - W / 2
    body = wave(cx - r - 4, cx + r + 4, cy + 3, 4.5, 4) + f" V{cy + r + 4} H{cx - r - 4} Z"
    crest = wave(cx - r - 4, cx + r + 4, cy - 3.5, 3.5, 3) + f" V{cy + r + 4} H{cx - r - 4} Z"
    s = ""
    if waters is None:
        s += f'<clipPath id="o{uid}"><circle cx="{cx}" cy="{cy}" r="{inner}"/></clipPath>'
        s += f'<g clip-path="url(#o{uid})"><path d="{crest}" fill="url(#water{uid})" opacity="0.45"/><path d="{body}" fill="url(#deep{uid})"/></g>'
    else:
        waters.append(water(cx, cy, inner, cx - r - 4, cx + r + 4, cy + r + 4,
                            [(cy - 3.5, 3.5, 3, WATER, 0.45, 0.22), (cy + 3, 4.5, 4, DEEP, 1.0, -0.16)]))
    s += f'<circle cx="{cx}" cy="{cy}" r="{r}" fill="none" stroke="url(#water{uid})" stroke-width="{W}"/>'
    return s, 2 * r


def g_S(x, stroke):
    r1, r2 = 13.0, 15.0
    c = x + r2
    y1, y2 = CAP + r1, BASE - r2
    a = math.radians(32)
    sx, sy = c + r1 * math.cos(a), y1 - r1 * math.sin(a)
    ex, ey = c - r2 * math.cos(a), y2 + r2 * math.sin(a)
    d = f"M{sx:.2f},{sy:.2f} A{r1},{r1} 0 1 0 {c},{y1 + r1} A{r2},{r2} 0 1 1 {ex:.2f},{ey:.2f}"
    return line(d, stroke), 2 * r2


def g_trident(x, ink):
    """the first i: a trident (a ψ): the stem runs up into the middle prong, the side prongs
    curve up from a cross-piece; each prong ends in a barbed point"""
    s = x + 14
    top, fork = 27.0, 54.0
    d = f"M{s},{BASE} V{top}"
    d += f" M{s - 14},{top + 6} V{fork - 9} Q{s - 14},{fork} {s},{fork} Q{s + 14},{fork} {s + 14},{fork - 9} V{top + 6}"
    out = line(d, ink)
    for px, py in ((s, top), (s - 14, top + 6), (s + 14, top + 6)):
        out += barb(px, py, 4.6, 8.5, ink)
    return out, 28


def barb(px, py, half, tall, ink):
    """a prong's point: an arrowhead on the prong's end"""
    return f'<path d="M{px - half},{py + 3} L{px},{py - tall} L{px + half},{py + 3} Z" fill="{ink}" stroke="{ink}" stroke-width="2" stroke-linejoin="round"/>'


def g_d(x, ink):
    return line(f"M{x + 40},{ASC} V{BASE}", ink) + ring(x + 20, 80, 20, ink), 40


def g_i_drop(x, ink, uid):
    s = x + 5
    drop = f"M{s},{CAP - 8} C{s + 1.5},{CAP - 4} {s + 5.5},{CAP + 1} {s + 5.5},{CAP + 4.5} A5.5,5.5 0 1 1 {s - 5.5},{CAP + 4.5} C{s - 5.5},{CAP + 1} {s - 1.5},{CAP - 4} {s},{CAP - 8} Z"
    return line(f"M{s},{XTOP + 2} V{BASE}", ink) + f'<path d="{drop}" fill="url(#water{uid})"/>', 10


def g_a(x, ink):
    return line(f"M{x + 40},{XTOP} V{BASE}", ink) + ring(x + 20, 80, 20, ink), 40


def g_n(x, ink):
    return line(f"M{x},{XTOP} V{BASE} M{x},80 A20,20 0 0 1 {x + 40},80 V{BASE}", ink), 40


def wordmark(ink, uid, underline=True, waters=None):
    defs = gradient(f"water{uid}", WATER) + gradient(f"deep{uid}", DEEP) + gradient(f"sgrad{uid}", WATER)
    x = W / 2 + 6
    parts = []
    seq = [
        lambda x: g_p(x, ink),
        lambda x: g_O(x, ink, uid, waters),
        lambda x: g_S(x, f"url(#sgrad{uid})"),
        lambda x: g_trident(x, ink),
        lambda x: g_d(x, ink),
        lambda x: g_i_drop(x, ink, uid),
        lambda x: g_a(x, ink),
        lambda x: g_n(x, ink),
    ]
    for k, g in enumerate(seq):
        s, w = g(x)
        parts.append(s)
        x += w + (GAP if k < len(seq) - 1 else 0)
    width = x + W / 2 + 6
    if underline:
        # a swell under the word, from the p's foot to the n
        parts.append(f'<path d="{wave(W / 2 + 60, width - 8, 128, 3, 6)}" fill="none" stroke="url(#water{uid})" stroke-width="3.5" stroke-linecap="round" opacity="0.8"/>')
    h = 140
    return (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 12 {width:.0f} {h}" width="{width * 2:.0f}" height="{h * 2}">'
            f"<defs>{defs}</defs>{''.join(parts)}</svg>\n")


def mark(bg=True, uid="m", waters=None):
    """the trident standing in a disc of water; without bg, on nothing (the boot splash); with a
    waters list, the water goes there instead of into the drawing (to be animated)"""
    defs = gradient(f"water{uid}", WATER) + gradient(f"deep{uid}", DEEP) + gradient("bg", [("0", "#16243A"), ("1", "#0B1220")])
    cx, cy, r = 64, 72, 44
    inner = r - 4
    body = wave(cx - r - 6, cx + r + 6, cy + 14, 6, 4) + f" V{cy + r + 6} H{cx - r - 6} Z"
    crest = wave(cx - r - 6, cx + r + 6, cy + 6, 5, 3) + f" V{cy + r + 6} H{cx - r - 6} Z"
    s = f'<rect x="0" y="0" width="128" height="128" rx="28" fill="url(#bg)"/>' if bg else ""
    s += f'<clipPath id="mc{uid}"><circle cx="{cx}" cy="{cy}" r="{inner}"/></clipPath>'
    # the trident, white, its foot in the water; it rises through a gap at the ring's top
    t = cx
    top, fork = 15.0, 50.0
    d = f"M{t},{cy + 28} V{top} M{t - 17},{top + 9} V{fork - 11} Q{t - 17},{fork} {t},{fork} Q{t + 17},{fork} {t + 17},{fork - 11} V{top + 9}"
    gap = math.radians(31)
    ax, ay = cx + r * math.sin(gap), cy - r * math.cos(gap)
    bx = cx - r * math.sin(gap)
    s += f'<path d="M{ax:.2f},{ay:.2f} A{r},{r} 0 1 1 {bx:.2f},{ay:.2f}" fill="none" stroke="url(#water{uid})" stroke-width="8" stroke-linecap="round"/>'
    s += f'<path d="{d}" fill="none" stroke="#F4F7FB" stroke-width="7" stroke-linecap="round" stroke-linejoin="round"/>'
    for px, py in ((t, top), (t - 17, top + 9), (t + 17, top + 9)):
        s += barb(px, py, 5.4, 9, "#F4F7FB")
    if waters is None:
        s += f'<g clip-path="url(#mc{uid})"><path d="{crest}" fill="url(#water{uid})" opacity="0.5"/><path d="{body}" fill="url(#deep{uid})" opacity="0.92"/></g>'
    else:
        waters.append(water(cx, cy, inner, cx - r - 6, cx + r + 6, cy + r + 6,
                            [(cy + 6, 5, 3, WATER, 0.5, 0.15), (cy + 14, 6, 4, DEEP, 0.92, -0.11)]))
    return f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 128" width="512" height="512"><defs>{defs}</defs>{s}</svg>\n'


def placed(waters, vb, x, y, w, h):
    """waters drawn in viewBox vb, as a nested svg at x, y, w x h shows them (preserveAspectRatio's
    default: scaled to fit, centred)"""
    k = min(w / vb[2], h / vb[3])
    dx, dy = x + (w - vb[2] * k) / 2 - vb[0] * k, y + (h - vb[3] * k) / 2 - vb[1] * k
    out = []
    for wt in waters:
        ls = [dict(l, base=l["base"] * k + dy, peak=l["peak"] * k, period=l["period"] * k, x0=l["x0"] * k + dx,
                   top=l["top"] * k + dy, bottom=l["bottom"] * k + dy) for l in wt["layers"]]
        out.append({"cx": wt["cx"] * k + dx, "cy": wt["cy"] * k + dy, "r": wt["r"] * k, "layers": ls})
    return out


def viewbox(svg):
    return [float(v) for v in svg.split('viewBox="')[1].split('"')[0].split()]


def splash(size=720, waters=None):
    """the boot splash: the mark and, under it, the wordmark, on black (the panel's off colour,
    so the edges don't show), size x size; nested svgs, which librsvg draws. With a waters list,
    the splash without its water, and the water (in the splash's pixels) in the list"""
    mw = [] if waters is not None else None
    ow = [] if waters is not None else None
    mx, my, ms = round(size * 0.31), round(size * 0.17), round(size * 0.38)
    m = mark(bg=False, uid="s", waters=mw)
    m = m.replace('width="512" height="512"', f'x="{mx}" y="{my}" width="{ms}" height="{ms}"')
    w = wordmark("#F4F7FB", "sw", waters=ow)
    vb = viewbox(w)
    ww = round(size * 0.62)
    wh = round(ww * vb[3] / vb[2])
    wx, wy = round((size - ww) / 2), round(size * 0.6)
    w = w.replace(w[w.index('width="'):w.index('>')], f'x="{wx}" y="{wy}" width="{ww}" height="{wh}"')
    if waters is not None:
        waters += placed(mw, viewbox(m), mx, my, ms, ms) + placed(ow, vb, wx, wy, ww, wh)
    return (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {size} {size}" width="{size}" height="{size}">'
            f'<rect width="{size}" height="{size}" fill="#000"/>{m}{w}</svg>\n')


def main():
    out = sys.argv[1]
    os.makedirs(out, exist_ok=True)
    for name, ink in (("dark", "#F4F7FB"), ("light", "#1B2430")):
        with open(os.path.join(out, f"posidian-wordmark-{name}.svg"), "w") as f:
            f.write(wordmark(ink, name))
    with open(os.path.join(out, "posidian-mark.svg"), "w") as f:
        f.write(mark())
    with open(os.path.join(out, "posidian-splash.svg"), "w") as f:
        f.write(splash())
    # the same without their water, and the water as numbers, for the programs that animate it
    ws = []
    with open(os.path.join(out, "posidian-splash-dry.svg"), "w") as f:
        f.write(splash(waters=ws))
    with open(os.path.join(out, "posidian-splash-water.json"), "w") as f:
        json.dump({"viewbox": [0, 0, 720, 720], "waters": ws}, f, indent=1)
    ws = []
    svg = wordmark("#F4F7FB", "dark", waters=ws)
    with open(os.path.join(out, "posidian-wordmark-dark-dry.svg"), "w") as f:
        f.write(svg)
    with open(os.path.join(out, "posidian-wordmark-water.json"), "w") as f:
        json.dump({"viewbox": viewbox(svg), "waters": ws}, f, indent=1)


if __name__ == "__main__":
    main()
