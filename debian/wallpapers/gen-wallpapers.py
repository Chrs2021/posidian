#!/usr/bin/env python3
"""
Generate the Titan Pocket's built-in wallpapers (720x720 PNG gradients).

Procedural, so they are ours to redistribute (unlike vendor images).
Usage: gen-wallpapers.py OUTDIR
"""
import math
import os
import struct
import sys
import zlib

SIZE = 720

# name: (kind, stops); stops are (position 0..1, (r, g, b))
WALLPAPERS = {
    "Dusk": ("vertical", [(0.0, (36, 22, 64)), (0.55, (128, 52, 96)), (1.0, (240, 140, 80))]),
    "Ocean": ("radial", [(0.0, (40, 150, 170)), (0.6, (16, 70, 110)), (1.0, (8, 24, 48))]),
    "Forest": ("vertical", [(0.0, (18, 40, 30)), (0.6, (40, 82, 58)), (1.0, (150, 170, 120))]),
    "Graphite": ("radial", [(0.0, (78, 82, 90)), (1.0, (22, 23, 27))]),
    "Sunrise": ("diagonal", [(0.0, (250, 200, 160)), (0.5, (236, 120, 140)), (1.0, (90, 60, 130))]),
}


def mix(stops, t):
    t = min(max(t, 0.0), 1.0)
    for (p0, c0), (p1, c1) in zip(stops, stops[1:]):
        if t <= p1:
            u = (t - p0) / (p1 - p0) if p1 > p0 else 0
            u = u * u * (3 - 2 * u)  # smoothstep
            return [c0[i] + (c1[i] - c0[i]) * u for i in range(3)]
    return list(stops[-1][1])


def render(kind, stops):
    rows = bytearray()
    for y in range(SIZE):
        rows.append(0)
        for x in range(SIZE):
            if kind == "vertical":
                t = y / (SIZE - 1)
            elif kind == "diagonal":
                t = (x + y) / (2 * (SIZE - 1))
            else:  # radial, centered slightly above the middle
                dx, dy = x - SIZE / 2, y - SIZE * 0.42
                t = math.hypot(dx, dy) / (SIZE * 0.72)
            c = mix(stops, t)
            # ordered dither against banding on the 8-bit panel
            d = ((x * 7 + y * 13) % 4) / 4.0 - 0.375
            rows += bytes(min(255, max(0, int(v + d + 0.5))) for v in c)
    return bytes(rows)


def png(raw):
    def chunk(t, b):
        return struct.pack(">I", len(b)) + t + b + struct.pack(">I", zlib.crc32(t + b) & 0xffffffff)
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", SIZE, SIZE, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b""))


def main():
    out = sys.argv[1]
    os.makedirs(out, exist_ok=True)
    for name, (kind, stops) in WALLPAPERS.items():
        with open(os.path.join(out, name + ".png"), "wb") as f:
            f.write(png(render(kind, stops)))


if __name__ == "__main__":
    main()
