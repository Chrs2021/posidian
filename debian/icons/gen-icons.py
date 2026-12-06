#!/usr/bin/env python3
"""Generate Titan Pocket app icons (PNG, RGBA). Usage: gen-icons.py OUTDIR"""
import math
import os
import struct
import sys
import zlib

S = 116          # 2x the dock size, scaled down by the dock
SS = 4           # supersampling for anti-aliasing


def png(w, h, rgba):
    def chunk(t, b):
        return struct.pack(">I", len(b)) + t + b + struct.pack(">I", zlib.crc32(t + b) & 0xffffffff)
    raw = b"".join(b"\x00" + bytes(rgba[y * w * 4:(y + 1) * w * 4]) for y in range(h))
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 6, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b""))


def rounded_rect(x, y, x0, y0, x1, y1, r):
    cx = min(max(x, x0 + r), x1 - r)
    cy = min(max(y, y0 + r), y1 - r)
    return (x - cx) ** 2 + (y - cy) ** 2 <= r * r and x0 <= x <= x1 and y0 <= y <= y1


def render(shapes):
    """shapes: list of (inside(x, y) -> bool, (r, g, b, a)), painted in order"""
    out = bytearray(S * S * 4)
    for py in range(S):
        for px in range(S):
            acc = [0.0, 0.0, 0.0, 0.0]
            for sy in range(SS):
                for sx in range(SS):
                    x = px + (sx + 0.5) / SS
                    y = py + (sy + 0.5) / SS
                    col = (0, 0, 0, 0)
                    for inside, c in shapes:
                        if inside(x, y):
                            a = c[3] / 255
                            ca = col[3] / 255
                            na = a + ca * (1 - a)
                            if na > 0:
                                col = tuple((c[i] * a + col[i] * ca * (1 - a)) / na for i in range(3)) + (na * 255,)
                    w = col[3] / 255
                    for i in range(3):
                        acc[i] += col[i] * w
                    acc[3] += w
            a = acc[3] / (SS * SS)
            o = (py * S + px) * 4
            if acc[3] > 0:
                out[o:o + 3] = bytes(int(min(255, acc[i] / acc[3])) for i in range(3))
            out[o + 3] = int(a * 255)
    return out


def remote_icon():
    s = S / 48.0
    shapes = [
        # body
        (lambda x, y: rounded_rect(x, y, 14 * s, 3 * s, 34 * s, 45 * s, 5 * s), (52, 56, 64, 255)),
        (lambda x, y: rounded_rect(x, y, 15 * s, 4 * s, 33 * s, 44 * s, 4.5 * s), (74, 80, 92, 255)),
        # IR window
        (lambda x, y: rounded_rect(x, y, 20 * s, 4 * s, 28 * s, 6.5 * s, 1 * s), (30, 30, 34, 255)),
        # power button
        (lambda x, y: (x - 24 * s) ** 2 + (y - 11 * s) ** 2 <= (3.2 * s) ** 2, (220, 60, 55, 255)),
    ]
    # 3x4 key grid
    for row in range(4):
        for col in range(3):
            cx, cy = (19 + 5 * col) * s, (19 + 5 * row) * s
            shapes.append((lambda x, y, cx=cx, cy=cy: (x - cx) ** 2 + (y - cy) ** 2 <= (1.7 * s) ** 2,
                           (210, 214, 222, 255)))
    # rocker
    shapes.append((lambda x, y: rounded_rect(x, y, 20 * s, 38 * s, 28 * s, 41 * s, 1.5 * s), (120, 170, 230, 255)))
    return render(shapes)


def nfc_icon():
    s = S / 48.0

    def ring(cx, cy, r, w):
        return lambda x, y, cx=cx, cy=cy, r=r, w=w: \
            abs(((x - cx) ** 2 + (y - cy) ** 2) ** 0.5 - r) <= w and x <= cx

    shapes = [
        # card
        (lambda x, y: rounded_rect(x, y, 6 * s, 10 * s, 42 * s, 38 * s, 4 * s), (40, 44, 52, 255)),
        (lambda x, y: rounded_rect(x, y, 7.5 * s, 11.5 * s, 40.5 * s, 36.5 * s, 3 * s), (58, 120, 190, 255)),
        # emitter dot (left) + three radio arcs opening right
        (lambda x, y: (x - 14 * s) ** 2 + (y - 24 * s) ** 2 <= (2.4 * s) ** 2, (245, 245, 245, 255)),
    ]
    for r in (6, 10, 14):
        shapes.append((lambda x, y, r=r: abs(((x - 12 * s) ** 2 + (y - 24 * s) ** 2) ** 0.5 - r * s) <= 1.4 * s
                       and x > 14 * s, (245, 245, 245, 255)))
    return render(shapes)


def mixer_icon():
    s = S / 48.0
    shapes = [
        # panel
        (lambda x, y: rounded_rect(x, y, 6 * s, 6 * s, 42 * s, 42 * s, 7 * s), (40, 44, 52, 255)),
        (lambda x, y: rounded_rect(x, y, 7.5 * s, 7.5 * s, 40.5 * s, 40.5 * s, 6 * s), (60, 66, 78, 255)),
    ]
    # three faders: track + knob at different levels
    for cx, knob, col in ((15, 30, (88, 160, 224, 255)), (24, 17, (90, 186, 90, 255)),
                          (33, 24, (230, 160, 60, 255))):
        shapes.append((lambda x, y, cx=cx: rounded_rect(x, y, (cx - 1.2) * s, 12 * s,
                                                           (cx + 1.2) * s, 36 * s, 1.2 * s),
                       (28, 30, 36, 255)))
        shapes.append((lambda x, y, cx=cx, knob=knob: rounded_rect(
            x, y, (cx - 4) * s, (knob - 2.6) * s, (cx + 4) * s, (knob + 2.6) * s, 1.6 * s), col))
    return render(shapes)


def input_icon():
    """a backlit keyboard"""
    s = S / 48.0
    shapes = [
        (lambda x, y: rounded_rect(x, y, 4 * s, 11 * s, 44 * s, 37 * s, 5 * s), (40, 44, 52, 255)),
        (lambda x, y: rounded_rect(x, y, 5.5 * s, 12.5 * s, 42.5 * s, 35.5 * s, 4 * s), (58, 62, 74, 255)),
    ]
    key_col, glow = (232, 226, 205, 255), (255, 200, 90, 90)
    for row, (y0, n, x0) in enumerate(((15.5, 7, 8.6), (21.5, 7, 9.8), (27.5, 5, 13.4))):
        for i in range(n):
            cx = x0 + i * 4.6
            shapes.append((lambda x, y, cx=cx, y0=y0: rounded_rect(
                x, y, (cx - 2.4) * s, (y0 - 0.6) * s, (cx + 2.4) * s, (y0 + 4.6) * s, 1.4 * s), glow))
            shapes.append((lambda x, y, cx=cx, y0=y0: rounded_rect(
                x, y, (cx - 1.8) * s, y0 * s, (cx + 1.8) * s, (y0 + 4.0) * s, 1 * s), key_col))
    shapes.append((lambda x, y: rounded_rect(x, y, 16 * s, 32.4 * s, 32 * s, 34.4 * s, 1 * s), key_col))
    return render(shapes)


def location_icon():
    """a map pin"""
    s = S / 48.0
    cx, cy, r = 24 * s, 19 * s, 11 * s

    def pin(x, y):
        if (x - cx) ** 2 + (y - cy) ** 2 <= r * r:
            return True
        # the point: a triangle from the circle down to (cx, 42)
        if cy <= y <= 42 * s:
            half = r * (42 * s - y) / (42 * s - cy) * 0.9
            return abs(x - cx) <= half
        return False
    return render([
        (lambda x, y: rounded_rect(x, y, 4 * s, 4 * s, 44 * s, 44 * s, 8 * s), (40, 44, 52, 255)),
        (pin, (226, 72, 64, 255)),
        (lambda x, y: (x - cx) ** 2 + (y - cy) ** 2 <= (4.5 * s) ** 2, (245, 245, 245, 255)),
    ])


def radio_icon():
    """a portable radio: antenna, speaker grille, tuning window"""
    s = S / 48.0

    def antenna(x, y):
        # a line from (14, 15) up to (34, 4), 1.2 wide
        ax, ay, bx, by = 14 * s, 15 * s, 34 * s, 4 * s
        dx, dy = bx - ax, by - ay
        t = max(0, min(1, ((x - ax) * dx + (y - ay) * dy) / (dx * dx + dy * dy)))
        return (x - ax - t * dx) ** 2 + (y - ay - t * dy) ** 2 <= (1.2 * s) ** 2

    shapes = [
        (antenna, (190, 196, 206, 255)),
        (lambda x, y: (x - 34 * s) ** 2 + (y - 4 * s) ** 2 <= (2 * s) ** 2, (190, 196, 206, 255)),
        # body
        (lambda x, y: rounded_rect(x, y, 4 * s, 14 * s, 44 * s, 42 * s, 6 * s), (40, 44, 52, 255)),
        (lambda x, y: rounded_rect(x, y, 5.5 * s, 15.5 * s, 42.5 * s, 40.5 * s, 5 * s), (206, 110, 52, 255)),
        # speaker
        (lambda x, y: (x - 16 * s) ** 2 + (y - 28 * s) ** 2 <= (8.5 * s) ** 2, (40, 44, 52, 255)),
        # tuning window
        (lambda x, y: rounded_rect(x, y, 28 * s, 20 * s, 39 * s, 28 * s, 1.5 * s), (236, 228, 200, 255)),
        (lambda x, y: abs(x - 33 * s) <= 0.7 * s and 20.5 * s <= y <= 27.5 * s, (210, 50, 45, 255)),
        # knob
        (lambda x, y: (x - 33.5 * s) ** 2 + (y - 34 * s) ** 2 <= (3.2 * s) ** 2, (40, 44, 52, 255)),
    ]
    # grille holes
    for gy in (-4.5, 0, 4.5):
        for gx in (-4.5, 0, 4.5):
            if gx * gx + gy * gy <= 40:
                shapes.append((lambda x, y, cx=16 + gx, cy=28 + gy: (x - cx * s) ** 2 + (y - cy * s) ** 2
                               <= (1.3 * s) ** 2, (120, 126, 138, 255)))
    return render(shapes)


def android_icon():
    """Android in its container: a phone standing in an open box (no Android branding)"""
    s = S / 48.0
    shapes = [
        # the box: dark rim, teal walls, its open top's inside
        (lambda x, y: rounded_rect(x, y, 4 * s, 20 * s, 44 * s, 44 * s, 5 * s), (40, 44, 52, 255)),
        (lambda x, y: rounded_rect(x, y, 5.5 * s, 21.5 * s, 42.5 * s, 42.5 * s, 4 * s), (46, 150, 140, 255)),
        (lambda x, y: rounded_rect(x, y, 8 * s, 21.5 * s, 40 * s, 26 * s, 1.5 * s), (30, 98, 92, 255)),
        # the phone rising out of it
        (lambda x, y: rounded_rect(x, y, 16 * s, 4 * s, 32 * s, 30 * s, 3.5 * s), (40, 44, 52, 255)),
        (lambda x, y: rounded_rect(x, y, 17.5 * s, 7 * s, 30.5 * s, 28 * s, 1.5 * s), (196, 232, 214, 255)),
        (lambda x, y: (x - 24 * s) ** 2 + (y - 5.5 * s) ** 2 <= (0.8 * s) ** 2, (120, 126, 138, 255)),
        # the box's front over the phone's foot
        (lambda x, y: rounded_rect(x, y, 5.5 * s, 27 * s, 42.5 * s, 42.5 * s, 4 * s), (46, 150, 140, 255)),
        (lambda x, y: abs(y - 27.5 * s) <= 0.8 * s and 6 * s <= x <= 42 * s, (34, 116, 108, 255)),
        # two slats on its front
        (lambda x, y: rounded_rect(x, y, 11 * s, 32 * s, 37 * s, 34 * s, 1 * s), (34, 116, 108, 255)),
        (lambda x, y: rounded_rect(x, y, 11 * s, 37 * s, 37 * s, 39 * s, 1 * s), (34, 116, 108, 255)),
    ]
    return render(shapes)


def systems_icon():
    """the other systems, on the Settings page: a PDA in front of a phone (no branding)"""
    s = S / 48.0
    shapes = [
        # the phone behind, leaning right: teal, as Android's box
        (lambda x, y: rounded_rect(x, y, 22 * s, 3 * s, 42 * s, 37 * s, 4 * s), (40, 44, 52, 255)),
        (lambda x, y: rounded_rect(x, y, 24 * s, 7 * s, 40 * s, 33 * s, 1.5 * s), (46, 150, 140, 255)),
        # the PDA in front: its screen with the green title and soft-key bars
        (lambda x, y: rounded_rect(x, y, 6 * s, 11 * s, 28 * s, 45 * s, 4 * s), (40, 44, 52, 255)),
        (lambda x, y: rounded_rect(x, y, 8.5 * s, 14 * s, 25.5 * s, 35 * s, 1.2 * s), (226, 236, 228, 255)),
        (lambda x, y: rounded_rect(x, y, 8.5 * s, 14 * s, 25.5 * s, 17 * s, 1.2 * s), (34, 120, 60, 255)),
        (lambda x, y: 8.5 * s <= x <= 25.5 * s and 32 * s <= y <= 35 * s, (34, 120, 60, 255)),
        (lambda x, y: rounded_rect(x, y, 10.5 * s, 20 * s, 23 * s, 21.4 * s, 0.6 * s), (120, 130, 126, 255)),
        (lambda x, y: rounded_rect(x, y, 10.5 * s, 25 * s, 20 * s, 26.4 * s, 0.6 * s), (120, 130, 126, 255)),
        (lambda x, y: (x - 17 * s) ** 2 + (y - 40 * s) ** 2 <= (2.6 * s) ** 2, (88, 94, 104, 255)),
    ]
    return render(shapes)


def about_icon():
    """About: an i in a blue disc"""
    s = S / 48.0
    shapes = [
        (lambda x, y: (x - 24 * s) ** 2 + (y - 24 * s) ** 2 <= (20 * s) ** 2, (40, 44, 52, 255)),
        (lambda x, y: (x - 24 * s) ** 2 + (y - 24 * s) ** 2 <= (18.5 * s) ** 2, (70, 140, 230, 255)),
        (lambda x, y: (x - 24 * s) ** 2 + (y - 14 * s) ** 2 <= (2.8 * s) ** 2, (255, 255, 255, 255)),
        (lambda x, y: rounded_rect(x, y, 21.5 * s, 20 * s, 26.5 * s, 35 * s, 1.5 * s), (255, 255, 255, 255)),
        (lambda x, y: rounded_rect(x, y, 19 * s, 33 * s, 29 * s, 36 * s, 1.2 * s), (255, 255, 255, 255)),
    ]
    return render(shapes)


def camera_icon():
    """a camera body with a lens"""
    s = S / 48.0
    cx, cy = 24 * s, 26 * s
    shapes = [
        # viewfinder hump + body
        (lambda x, y: rounded_rect(x, y, 16 * s, 9 * s, 32 * s, 16 * s, 2 * s), (40, 44, 52, 255)),
        (lambda x, y: rounded_rect(x, y, 4 * s, 13 * s, 44 * s, 41 * s, 6 * s), (40, 44, 52, 255)),
        (lambda x, y: rounded_rect(x, y, 5.5 * s, 14.5 * s, 42.5 * s, 39.5 * s, 5 * s), (74, 80, 92, 255)),
        # lens: ring, glass, highlight
        (lambda x, y: (x - cx) ** 2 + (y - cy) ** 2 <= (10.5 * s) ** 2, (28, 30, 36, 255)),
        (lambda x, y: (x - cx) ** 2 + (y - cy) ** 2 <= (8 * s) ** 2, (58, 120, 190, 255)),
        (lambda x, y: (x - cx) ** 2 + (y - cy) ** 2 <= (4.5 * s) ** 2, (28, 60, 110, 255)),
        (lambda x, y: (x - 21 * s) ** 2 + (y - 23 * s) ** 2 <= (1.8 * s) ** 2, (230, 238, 250, 255)),
        # flash
        (lambda x, y: rounded_rect(x, y, 35 * s, 17 * s, 40 * s, 20 * s, 1 * s), (240, 200, 90, 255)),
    ]
    return render(shapes)


def photos_icon():
    """a framed photo: sky, sun, two hills"""
    s = S / 48.0

    def hill(cx, top, half):
        return lambda x, y: y >= top * s + (abs(x - cx * s) / (half * s)) ** 1.6 * (40 - top) * s

    inner = lambda x, y: rounded_rect(x, y, 7 * s, 9 * s, 41 * s, 39 * s, 2 * s)
    shapes = [
        (lambda x, y: rounded_rect(x, y, 4 * s, 6 * s, 44 * s, 42 * s, 5 * s), (40, 44, 52, 255)),
        (inner, (120, 178, 228, 255)),
        (lambda x, y: (x - 31 * s) ** 2 + (y - 17 * s) ** 2 <= (4 * s) ** 2, (250, 214, 90, 255)),
        (lambda x, y: inner(x, y) and hill(16, 22, 16)(x, y), (64, 150, 80, 255)),
        (lambda x, y: inner(x, y) and hill(33, 27, 14)(x, y), (44, 118, 64, 255)),
    ]
    return render(shapes)


def maze_icon():
    """a maze with a drop and the goal"""
    s = S / 48.0
    bg = (lambda x, y: rounded_rect(x, y, 4 * s, 4 * s, 44 * s, 44 * s, 8 * s), (40, 44, 52, 255))
    wall = (226, 236, 250, 255)
    t = 1.3   # half a wall, in 48ths
    # a 4x4 maze in a 32-unit square from (8, 8); walls as (x0, y0, x1, y1)
    segs = [(8, 8, 40, 8), (8, 40, 40, 40), (8, 8, 8, 40), (40, 8, 40, 40),
            (16, 8, 16, 24), (8, 32, 24, 32), (24, 16, 24, 32), (24, 16, 32, 16),
            (32, 24, 32, 40), (32, 24, 40, 24)]
    shapes = [bg]
    for x0, y0, x1, y1 in segs:
        shapes.append((lambda x, y, a=x0, b=y0, c=x1, d=y1: rounded_rect(
            x, y, (min(a, c) - t) * s, (min(b, d) - t) * s, (max(a, c) + t) * s,
            (max(b, d) + t) * s, t * s), wall))
    shapes.append((lambda x, y: (x - 36 * s) ** 2 + (y - 36 * s) ** 2 <= (2.6 * s) ** 2, (255, 210, 74, 255)))
    shapes.append((lambda x, y: (x - 12 * s) ** 2 + (y - 12 * s) ** 2 <= (2.8 * s) ** 2, (110, 190, 255, 255)))
    shapes.append((lambda x, y: (x - 11.2 * s) ** 2 + (y - 11.2 * s) ** 2 <= (1.0 * s) ** 2, (255, 255, 255, 255)))
    return render(shapes)


def compass_icon():
    """a compass: a ring, the needle north red"""
    s = S / 48.0
    cx = cy = 24 * s

    def ring(x, y):
        d = math.hypot(x - cx, y - cy)
        return 14.5 * s <= d <= 17 * s

    def needle(x, y, north):
        # a thin diamond, the north half above the middle
        dy = (cy - y) if north else (y - cy)
        if dy < 0 or dy > 13 * s:
            return False
        return abs(x - cx) <= 4 * s * (1 - dy / (13 * s))
    return render([
        (lambda x, y: rounded_rect(x, y, 4 * s, 4 * s, 44 * s, 44 * s, 8 * s), (40, 44, 52, 255)),
        (ring, (226, 236, 250, 255)),
        (lambda x, y: needle(x, y, False), (226, 236, 250, 255)),
        (lambda x, y: needle(x, y, True), (255, 107, 122, 255)),
        (lambda x, y: (x - cx) ** 2 + (y - cy) ** 2 <= (1.6 * s) ** 2, (40, 44, 52, 255)),
    ])


def usb_icon():
    """a USB stick: the body and its connector"""
    s = S / 48.0
    return render([
        (lambda x, y: rounded_rect(x, y, 4 * s, 4 * s, 44 * s, 44 * s, 8 * s), (40, 44, 52, 255)),
        (lambda x, y: rounded_rect(x, y, 18 * s, 6 * s, 30 * s, 20 * s, 1 * s), (200, 206, 216, 255)),
        (lambda x, y: rounded_rect(x, y, 20.5 * s, 10 * s, 22.5 * s, 13 * s, 0.3 * s), (40, 44, 52, 255)),
        (lambda x, y: rounded_rect(x, y, 25.5 * s, 10 * s, 27.5 * s, 13 * s, 0.3 * s), (40, 44, 52, 255)),
        (lambda x, y: rounded_rect(x, y, 15 * s, 19 * s, 33 * s, 43 * s, 4 * s), (127, 208, 168, 255)),
    ])


def recorder_icon():
    """a microphone on its stand"""
    s = S / 48.0
    cx = 24 * s

    def cup(x, y):
        d = math.hypot(x - cx, y - 24 * s)
        return 10.5 * s <= d <= 12.8 * s and y >= 24 * s
    return render([
        (lambda x, y: rounded_rect(x, y, 4 * s, 4 * s, 44 * s, 44 * s, 8 * s), (40, 44, 52, 255)),
        (lambda x, y: rounded_rect(x, y, 18.5 * s, 8 * s, 29.5 * s, 30 * s, 5.5 * s), (255, 138, 122, 255)),
        (cup, (226, 236, 250, 255)),
        (lambda x, y: rounded_rect(x, y, 22.8 * s, 36 * s, 25.2 * s, 41 * s, 0.5 * s), (226, 236, 250, 255)),
        (lambda x, y: rounded_rect(x, y, 17 * s, 40 * s, 31 * s, 42.4 * s, 1.2 * s), (226, 236, 250, 255)),
    ])


def battery_icon():
    """a battery, two thirds full"""
    s = S / 48.0
    return render([
        (lambda x, y: rounded_rect(x, y, 4 * s, 4 * s, 44 * s, 44 * s, 8 * s), (40, 44, 52, 255)),
        (lambda x, y: rounded_rect(x, y, 9 * s, 15 * s, 37 * s, 33 * s, 3 * s), (226, 236, 250, 255)),
        (lambda x, y: rounded_rect(x, y, 11.5 * s, 17.5 * s, 34.5 * s, 30.5 * s, 1.5 * s), (40, 44, 52, 255)),
        (lambda x, y: rounded_rect(x, y, 13 * s, 19 * s, 28 * s, 29 * s, 1 * s), (139, 227, 106, 255)),
        (lambda x, y: rounded_rect(x, y, 37 * s, 20.5 * s, 40 * s, 27.5 * s, 1 * s), (226, 236, 250, 255)),
    ])


def calendar_icon():
    """a page of a calendar: a red band with two rings, a grid of days, one marked"""
    s = S / 48.0
    page = (lambda x, y: rounded_rect(x, y, 7 * s, 9 * s, 41 * s, 41 * s, 6 * s), (246, 248, 252, 255))
    band = (lambda x, y: rounded_rect(x, y, 7 * s, 9 * s, 41 * s, 41 * s, 6 * s) and y <= 18 * s, (226, 72, 90, 255))
    shapes = [page, band]
    for rx in (16, 32):
        shapes.append((lambda x, y, rx=rx: rounded_rect(x, y, (rx - 1.6) * s, 5.5 * s, (rx + 1.6) * s, 13 * s, 1.6 * s), (90, 98, 116, 255)))
    for row in range(3):
        for col in range(4):
            cx, cy = (13 + col * 7.4) * s, (24 + row * 6) * s
            colour = (226, 72, 90, 255) if (row, col) == (1, 2) else (150, 160, 178, 255)
            shapes.append((lambda x, y, cx=cx, cy=cy: abs(x - cx) <= 2 * s and abs(y - cy) <= 1.8 * s, colour))
    return render(shapes)


def maps_icon():
    """a folded map with a pin"""
    s = S / 48.0
    cx, cy, r = 27 * s, 19 * s, 6.5 * s

    def panel(i):
        # three folds, the middle one darker
        x0, dy = (8 + 11 * i) * s, (2 if i % 2 else 0) * s
        return lambda x, y: x0 <= x <= x0 + 11 * s and 12 * s + dy <= y <= 38 * s + dy

    def pin(x, y):
        if (x - cx) ** 2 + (y - cy) ** 2 <= r * r:
            return True
        if cy <= y <= 32 * s:
            return abs(x - cx) <= r * (32 * s - y) / (32 * s - cy) * 0.9
        return False
    return render([
        (lambda x, y: rounded_rect(x, y, 4 * s, 4 * s, 44 * s, 44 * s, 8 * s), (40, 44, 52, 255)),
        (panel(0), (126, 200, 140, 255)),
        (panel(1), (96, 168, 112, 255)),
        (panel(2), (126, 200, 140, 255)),
        (lambda x, y: abs(y - (24 * s + (x - 8 * s) * 0.25)) <= 1.3 * s and 8 * s <= x <= 41 * s,
         (245, 230, 170, 255)),
        (pin, (42, 125, 225, 255)),
        (lambda x, y: (x - cx) ** 2 + (y - cy) ** 2 <= (2.6 * s) ** 2, (245, 245, 245, 255)),
    ])


def music_icon():
    """two beamed eighth notes on a raspberry tile"""
    s = S / 48.0

    def beam(x, y):
        # from (17, 12.5) to (36.4, 9), 4.2 thick
        if not 17 * s <= x <= 36.4 * s:
            return False
        top = (12.5 + (x / s - 17) * (9 - 12.5) / (36.4 - 17)) * s
        return top <= y <= top + 4.2 * s
    white = (248, 248, 252, 255)
    return render([
        (lambda x, y: rounded_rect(x, y, 4 * s, 4 * s, 44 * s, 44 * s, 8 * s), (40, 44, 52, 255)),
        (lambda x, y: rounded_rect(x, y, 5.5 * s, 5.5 * s, 42.5 * s, 42.5 * s, 7 * s), (214, 52, 104, 255)),
        (beam, white),
        (lambda x, y: 17 * s <= x <= 19.4 * s and 13 * s <= y <= 33.5 * s, white),
        (lambda x, y: 34 * s <= x <= 36.4 * s and 9.5 * s <= y <= 30 * s, white),
        (lambda x, y: ((x - 15.2 * s) / (4.4 * s)) ** 2 + ((y - 33.8 * s) / (3.6 * s)) ** 2 <= 1, white),
        (lambda x, y: ((x - 32.2 * s) / (4.4 * s)) ** 2 + ((y - 30.3 * s) / (3.6 * s)) ** 2 <= 1, white),
    ])


def clock_icon():
    """an alarm clock: a white face with two bells, the hands at ten past ten"""
    s = S / 48.0
    cx, cy, r = 24 * s, 27 * s, 14 * s

    def hand(x, y, ang, length, width):
        # a line from the middle at angle ang (radians, 0 = up, clockwise)
        dx, dy = math.sin(ang), -math.cos(ang)
        t = max(0, min(length, (x - cx) * dx + (y - cy) * dy))
        return (x - cx - t * dx) ** 2 + (y - cy - t * dy) ** 2 <= width ** 2

    def bell(bx, by):
        return lambda x, y: (x - bx) ** 2 + (y - by) ** 2 <= (6 * s) ** 2 and y <= by + 1 * s
    orange = (232, 120, 52, 255)
    return render([
        (lambda x, y: rounded_rect(x, y, 4 * s, 4 * s, 44 * s, 44 * s, 8 * s), (40, 44, 52, 255)),
        (bell(12.5 * s, 12.5 * s), orange),
        (bell(35.5 * s, 12.5 * s), orange),
        (lambda x, y: (x - cx) ** 2 + (y - cy) ** 2 <= (r + 2.2 * s) ** 2, orange),
        (lambda x, y: (x - cx) ** 2 + (y - cy) ** 2 <= r ** 2, (248, 246, 240, 255)),
        (lambda x, y: hand(x, y, -math.pi / 3, 7.5 * s, 1.3 * s), (40, 44, 52, 255)),
        (lambda x, y: hand(x, y, math.pi / 3, 10.5 * s, 1.0 * s), (40, 44, 52, 255)),
        (lambda x, y: (x - cx) ** 2 + (y - cy) ** 2 <= (1.8 * s) ** 2, orange),
    ])


def mail_icon():
    """an envelope, its flap folded down, on a blue tile"""
    s = S / 48.0
    x0, y0, x1, y1 = 9 * s, 14 * s, 39 * s, 34 * s

    def line(ax, ay, bx, by, w):
        # a segment from (ax, ay) to (bx, by), w thick
        def inside(x, y):
            dx, dy = bx - ax, by - ay
            t = max(0, min(1, ((x - ax) * dx + (y - ay) * dy) / (dx * dx + dy * dy)))
            return (x - ax - t * dx) ** 2 + (y - ay - t * dy) ** 2 <= w * w
        return inside
    blue = (42, 91, 215, 255)
    left, right = line(x0 + 1.5 * s, y0 + 1.5 * s, 24 * s, 25 * s, 1.6 * s), line(24 * s, 25 * s, x1 - 1.5 * s, y0 + 1.5 * s, 1.6 * s)
    return render([
        (lambda x, y: rounded_rect(x, y, 4 * s, 4 * s, 44 * s, 44 * s, 8 * s), (90, 169, 255, 255)),
        (lambda x, y: rounded_rect(x, y, x0, y0, x1, y1, 3 * s), (246, 248, 252, 255)),
        (lambda x, y: left(x, y) or right(x, y), blue),
    ])


def notes_icon():
    """a page with a folded corner and lines of writing, on an amber tile"""
    s = S / 48.0
    x0, y0, x1, y1 = 12 * s, 9 * s, 36 * s, 39 * s
    fold = 8 * s

    def page(x, y):
        # the page, its top right corner cut off by the fold
        return rounded_rect(x, y, x0, y0, x1, y1, 2.5 * s) and (x - (x1 - fold)) + (y0 - y) < 0

    def corner(x, y):
        return x1 - fold <= x <= x1 and y0 <= y <= y0 + fold and (x - (x1 - fold)) + (y0 - y) >= 0 - 0 and y >= y0 + (x - (x1 - fold))

    def lines(x, y):
        for k, (a, b) in enumerate([(16, 32), (16, 32), (16, 26)]):
            ly = (20 + 6 * k) * s
            if a * s <= x <= b * s and abs(y - ly) <= 1.2 * s:
                return True
        return False
    return render([
        (lambda x, y: rounded_rect(x, y, 4 * s, 4 * s, 44 * s, 44 * s, 8 * s), (255, 200, 64, 255)),
        (page, (255, 252, 240, 255)),
        (corner, (232, 214, 160, 255)),
        (lines, (150, 120, 60, 255)),
    ])


def files_icon():
    """a folder, its tab up, on an amber tile: files"""
    s = S / 48.0
    return render([
        (lambda x, y: rounded_rect(x, y, 4 * s, 4 * s, 44 * s, 44 * s, 8 * s), (245, 166, 35, 255)),
        (lambda x, y: rounded_rect(x, y, 10 * s, 13 * s, 22 * s, 20 * s, 2 * s), (255, 236, 196, 255)),
        (lambda x, y: rounded_rect(x, y, 10 * s, 16 * s, 38 * s, 35 * s, 2.5 * s), (255, 248, 230, 255)),
        (lambda x, y: rounded_rect(x, y, 10 * s, 20 * s, 38 * s, 35 * s, 2.5 * s), (255, 255, 255, 255)),
    ])


def accounts_icon():
    """a person in a ring, on a periwinkle tile: the accounts"""
    s = S / 48.0
    cx = 24 * s
    white = (246, 248, 252, 255)
    return render([
        (lambda x, y: rounded_rect(x, y, 4 * s, 4 * s, 44 * s, 44 * s, 8 * s), (110, 125, 230, 255)),
        (lambda x, y: (x - cx) ** 2 + (y - 24 * s) ** 2 <= (15 * s) ** 2, (75, 87, 201, 255)),
        (lambda x, y: (x - cx) ** 2 + (y - 19.5 * s) ** 2 <= (5.2 * s) ** 2, white),
        # the shoulders: the top of a wide ellipse, cut by the ring
        (lambda x, y: ((x - cx) / (9.5 * s)) ** 2 + ((y - 35 * s) / (8.5 * s)) ** 2 <= 1 and (x - cx) ** 2 + (y - 24 * s) ** 2 <= (15 * s) ** 2, white),
    ])


def touchpad_icon():
    """the keyboard's touchpad, wide and rounded, with a heat spot on it, on a slate tile"""
    s = S / 48.0

    def spot(cx, cy, r):
        return lambda x, y: (x - cx * s) ** 2 + (y - cy * s) ** 2 <= (r * s) ** 2
    return render([
        (lambda x, y: rounded_rect(x, y, 4 * s, 4 * s, 44 * s, 44 * s, 8 * s), (52, 62, 84, 255)),
        (lambda x, y: rounded_rect(x, y, 8 * s, 15 * s, 40 * s, 33 * s, 3.5 * s), (24, 30, 44, 255)),
        (spot(21, 24, 7.5), (40, 110, 255, 200)),
        (spot(21, 24, 5.5), (0, 220, 255, 230)),
        (spot(21, 24, 3.8), (255, 200, 40, 255)),
        (spot(21, 24, 2.0), (255, 70, 40, 255)),
        (spot(32, 27, 3.5), (40, 110, 255, 170)),
        (spot(32, 27, 2.0), (0, 220, 255, 220)),
    ])


def main():
    out = sys.argv[1]
    os.makedirs(out, exist_ok=True)
    with open(os.path.join(out, "remote.png"), "wb") as f:
        f.write(png(S, S, remote_icon()))
    with open(os.path.join(out, "nfc.png"), "wb") as f:
        f.write(png(S, S, nfc_icon()))
    with open(os.path.join(out, "mixer.png"), "wb") as f:
        f.write(png(S, S, mixer_icon()))
    with open(os.path.join(out, "input.png"), "wb") as f:
        f.write(png(S, S, input_icon()))
    with open(os.path.join(out, "location.png"), "wb") as f:
        f.write(png(S, S, location_icon()))
    with open(os.path.join(out, "radio.png"), "wb") as f:
        f.write(png(S, S, radio_icon()))
    with open(os.path.join(out, "camera.png"), "wb") as f:
        f.write(png(S, S, camera_icon()))
    with open(os.path.join(out, "photos.png"), "wb") as f:
        f.write(png(S, S, photos_icon()))
    with open(os.path.join(out, "maze.png"), "wb") as f:
        f.write(png(S, S, maze_icon()))
    with open(os.path.join(out, "compass.png"), "wb") as f:
        f.write(png(S, S, compass_icon()))
    with open(os.path.join(out, "usb.png"), "wb") as f:
        f.write(png(S, S, usb_icon()))
    with open(os.path.join(out, "recorder.png"), "wb") as f:
        f.write(png(S, S, recorder_icon()))
    with open(os.path.join(out, "battery.png"), "wb") as f:
        f.write(png(S, S, battery_icon()))
    with open(os.path.join(out, "maps.png"), "wb") as f:
        f.write(png(S, S, maps_icon()))
    with open(os.path.join(out, "calendar.png"), "wb") as f:
        f.write(png(S, S, calendar_icon()))
    with open(os.path.join(out, "music.png"), "wb") as f:
        f.write(png(S, S, music_icon()))
    with open(os.path.join(out, "clock.png"), "wb") as f:
        f.write(png(S, S, clock_icon()))
    with open(os.path.join(out, "mail.png"), "wb") as f:
        f.write(png(S, S, mail_icon()))
    with open(os.path.join(out, "notes.png"), "wb") as f:
        f.write(png(S, S, notes_icon()))
    with open(os.path.join(out, "files.png"), "wb") as f:
        f.write(png(S, S, files_icon()))
    with open(os.path.join(out, "accounts.png"), "wb") as f:
        f.write(png(S, S, accounts_icon()))
    with open(os.path.join(out, "touchpad.png"), "wb") as f:
        f.write(png(S, S, touchpad_icon()))
    with open(os.path.join(out, "android.png"), "wb") as f:
        f.write(png(S, S, android_icon()))
    with open(os.path.join(out, "systems.png"), "wb") as f:
        f.write(png(S, S, systems_icon()))
    with open(os.path.join(out, "about.png"), "wb") as f:
        f.write(png(S, S, about_icon()))


if __name__ == "__main__":
    main()
