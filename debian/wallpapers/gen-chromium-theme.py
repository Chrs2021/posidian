#!/usr/bin/python3
"""The Chromium theme's images (overlay usr/local/share/titan/chromium-theme):
the Home screen's Aurora wallpaper (desktop-shell.c home_walls; the same
layers as titan-wallpaper's HOME_WALLS) as Chromium's window frame, behind
the tabs, and as the new tab page. Run with python3-cairo; writes into the
directory given (default: the overlay)."""
import math
import os
import sys

import cairo

AURORA = (160, ("#10204A", "#1B3F8F", "#23125C"), 0.5,
          [(1.2, 0.8, 0.1, 0.0, "#2BD9C3", 0.55), (0.9, 0.7, 1.0, 0.2, "#7B5CFF", 0.60),
           (1.1, 0.9, 0.6, 1.0, "#FF6FA8", 0.60)])


def rgb(c):
    v = int(c.lstrip("#"), 16)
    return ((v >> 16) & 255) / 255, ((v >> 8) & 255) / 255, (v & 255) / 255


def aurora(cr, w, h):
    angle, lin, mid, radials = AURORA
    a = math.radians(angle)
    dx, dy = math.sin(a), -math.cos(a)
    length = abs(w * dx) + abs(h * dy)
    g = cairo.LinearGradient(w / 2 - dx * length / 2, h / 2 - dy * length / 2,
                             w / 2 + dx * length / 2, h / 2 + dy * length / 2)
    for at, c in ((0, lin[0]), (mid, lin[1]), (1, lin[2])):
        g.add_color_stop_rgb(at, *rgb(c))
    cr.set_source(g)
    cr.paint()
    for rx, ry, cx, cy, c, stop in reversed(radials):
        g = cairo.RadialGradient(0, 0, 0, 0, 0, 1)
        g.add_color_stop_rgba(0, *rgb(c), 1)
        g.add_color_stop_rgba(stop, *rgb(c), 0)
        m = cairo.Matrix()
        m.translate(cx * w, cy * h)
        m.scale(rx * w, ry * h)
        m.invert()
        g.set_matrix(m)
        cr.set_source(g)
        cr.paint()


def main():
    out = sys.argv[1] if len(sys.argv) > 1 else os.path.join(
        os.path.dirname(os.path.abspath(__file__)),
        "../overlay/usr/local/share/titan/chromium-theme/images")
    os.makedirs(out, exist_ok=True)
    # the page behind new tabs: the whole wallpaper, at the screen's size
    s = cairo.ImageSurface(cairo.FORMAT_RGB24, 720, 720)
    aurora(cairo.Context(s), 720, 720)
    s.write_to_png(os.path.join(out, "ntp.png"))
    # the frame: the wallpaper's top, under a dark glass tint so the tab
    # strip's text reads (Chromium tiles it from the window's top left)
    s = cairo.ImageSurface(cairo.FORMAT_RGB24, 720, 160)
    cr = cairo.Context(s)
    cr.save()
    cr.scale(1, 160 / 720 * 2.2)    # the top of the wallpaper, a little squashed
    aurora(cr, 720, 720)
    cr.restore()
    cr.set_source_rgba(12 / 255, 16 / 255, 28 / 255, 0.30)
    cr.paint()
    s.write_to_png(os.path.join(out, "frame.png"))


if __name__ == "__main__":
    main()
