#!/usr/bin/python3
"""pixdiff: compare two renders pixel by pixel (titan-ui against titan_ui4/titan_water4).

    pixdiff.py A.png B.png [DIFF.png]

Prints how many pixels differ by more than the threshold (3 of 255 in any channel: rounding in
the software renderer), the largest difference, the mean over all pixels, and the bounding box
of what differs; DIFF.png shows where (differences amplified 8x over a dimmed A). Exit status 0
when nothing differs above the threshold. Runs where GdkPixbuf is (the Debian chroot).
"""
import sys

import gi

gi.require_version("GdkPixbuf", "2.0")
from gi.repository import GdkPixbuf  # noqa: E402

THRESHOLD = 3


def load(path):
    pb = GdkPixbuf.Pixbuf.new_from_file(path)
    if not pb.get_has_alpha():
        pb = pb.add_alpha(False, 0, 0, 0)
    return pb, pb.get_pixels(), pb.get_rowstride()


def main():
    a, pa, sa = load(sys.argv[1])
    b, pb, sb = load(sys.argv[2])
    w, h = a.get_width(), a.get_height()
    if (w, h) != (b.get_width(), b.get_height()):
        print("sizes differ: %dx%d against %dx%d" % (w, h, b.get_width(), b.get_height()))
        return 2
    out = bytearray(w * h * 4)
    n = worst = total = 0
    box = [w, h, -1, -1]
    for y in range(h):
        for x in range(w):
            i, j = y * sa + x * 4, y * sb + x * 4
            d = max(abs(pa[i + k] - pb[j + k]) for k in range(3))
            total += d
            o = (y * w + x) * 4
            if d > THRESHOLD:
                n += 1
                worst = max(worst, d)
                box = [min(box[0], x), min(box[1], y), max(box[2], x), max(box[3], y)]
                out[o:o + 4] = bytes((255, min(255, d * 8), 0, 255))
            else:
                out[o:o + 4] = bytes((pa[i] // 3, pa[i + 1] // 3, pa[i + 2] // 3, 255))
    print("%d of %d pixels differ (> %d), worst %d, mean %.3f%s" % (
        n, w * h, THRESHOLD, worst, total / (w * h),
        ", within x %d..%d y %d..%d" % (box[0], box[2], box[1], box[3]) if n else ""))
    if len(sys.argv) > 3:
        GdkPixbuf.Pixbuf.new_from_bytes(__import__("gi.repository.GLib", fromlist=["GLib"]).Bytes.new(bytes(out)),
                                        GdkPixbuf.Colorspace.RGB, True, 8, w, h, w * 4).savev(sys.argv[3], "png", [], [])
    return 0 if n == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
