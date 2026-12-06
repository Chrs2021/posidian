#!/usr/bin/env python3
"""The logo partition with pOSidian's splash as LK's boot picture. MediaTek's logo partition is a
512-byte header (magic 0x58881688, the data's size, the name "logo"), then the data: a u32 count,
the data's size, count u32 offsets (from the data's start), then that many zlib streams, each one
picture of raw BGRA (the 720x720 ones fill the screen). LK shows picture 0 while it boots. This
puts a PNG in picture 0 and leaves the other pictures (charging, the low-battery warnings, ...)
byte for byte as they were.
  python3 userspace/debian/branding/mklogo.py PARTITION_DUMP SPLASH.png OUT
PARTITION_DUMP is the phone's logo partition as it is (dd of /dev/disk/by-partlabel/logo); OUT
keeps its length, the bytes after the new data as the dump had them. OUT holds the vendor's
pictures: never publish it. For this phone only: the community release keeps the stock logo
partition, and no build or installer runs this (docs/debian.md, "The stock boot logo"). Check: --roundtrip DUMP rebuilds the dump from its own picture 0."""
import struct
import sys
import zlib

MAGIC = 0x58881688
HDR = 512


def parse(d):
    magic, size = struct.unpack("<II", d[:8])
    if magic != MAGIC or d[8:12] != b"logo":
        raise SystemExit("not a logo partition")
    b = d[HDR:HDR + size]
    n, dsize = struct.unpack("<II", b[:8])
    if dsize != size:
        raise SystemExit(f"sizes differ: {size} {dsize}")
    offs = list(struct.unpack(f"<{n}I", b[8:8 + 4 * n])) + [size]
    return [b[offs[i]:offs[i + 1]] for i in range(n)], offs[0]


def build(d, pics, first):
    """the partition with these zlib streams, its header and the bytes after the data kept"""
    n = len(pics)
    if first != 8 + 4 * n:
        raise SystemExit(f"odd table: first picture at {first}")
    offs, at = [], first
    for p in pics:
        offs.append(at)
        at += len(p)
    data = struct.pack("<II", n, at) + struct.pack(f"<{n}I", *offs) + b"".join(pics)
    hdr = d[:4] + struct.pack("<I", at) + d[8:HDR]
    out = hdr + data
    if len(out) > len(d):
        raise SystemExit(f"{len(out)} bytes, the partition holds {len(d)}")
    return out + d[len(out):]


def bgra(png):
    from PIL import Image
    im = Image.open(png).convert("RGBA")
    if im.size != (720, 720):
        raise SystemExit(f"{png}: {im.size}, not 720x720")
    bg = Image.new("RGBA", im.size, (0, 0, 0, 255))
    return Image.alpha_composite(bg, im).tobytes("raw", "BGRA")


def main():
    if sys.argv[1:2] == ["--roundtrip"]:
        d = open(sys.argv[2], "rb").read()
        pics, first = parse(d)
        pics[0] = zlib.compress(zlib.decompress(pics[0]), 9)
        print("identical" if build(d, pics, first) == d else "DIFFERENT")
        return
    dump, png, out = sys.argv[1:4]
    d = open(dump, "rb").read()
    pics, first = parse(d)
    old = zlib.decompress(pics[0])
    new = bgra(png)
    if len(old) != len(new):
        raise SystemExit(f"picture 0 is {len(old)} bytes, the splash {len(new)}")
    pics[0] = zlib.compress(new, 9)
    o = build(d, pics, first)
    # read it back: picture 0 is the splash, the rest unchanged
    p2, _ = parse(o)
    assert zlib.decompress(p2[0]) == new and p2[1:] == parse(d)[0][1:]
    open(out, "wb").write(o)
    print(f"{out}: {len(pics)} pictures, data {struct.unpack('<I', o[4:8])[0]} bytes (was {struct.unpack('<I', d[4:8])[0]})")


if __name__ == "__main__":
    main()
