#!/usr/bin/env python3
"""Inspect / edit the Titan Pocket UFS GPT (LU2, /dev/sdc, 4096-byte sectors).

Works on offline copies of the GPT: the first 6 LBAs (protective MBR, primary
header, 4 LBAs of entries) and the last 16 LBAs (backup entries + header).

  titan_gpt.py show  <head.bin> <tail.bin>
  titan_gpt.py split <head.bin> <tail.bin> <out_head> <out_tail> [linux_gib]

`split` shrinks userdata and appends a "linux" partition (Linux filesystem
type) of linux_gib GiB (default 64) ending where userdata ended. Both headers
and entry arrays are rewritten with fresh CRCs. Nothing touches the device.
"""
import binascii
import struct
import sys
import uuid

LBA = 4096
TAIL_LBAS = 16                 # tail.bin covers the last 16 LBAs of the disk
ENTRY_LBAS = 4                 # 128 entries * 128 bytes
LINUX_FS_GUID = uuid.UUID("0FC63DAF-8483-4772-8E79-3D69D8477DE4")
ALIGN = 256                    # 1 MiB in 4 KiB LBAs

HDR = struct.Struct("<8sIIIIQQQQ16sQIII")


def crc(b):
    return binascii.crc32(b) & 0xffffffff


def parse_header(buf):
    f = HDR.unpack_from(buf, 0)
    keys = ("sig rev size crc rsv cur alt first last guid entries_lba "
            "n_entries entry_size entries_crc").split()
    h = dict(zip(keys, f))
    raw = bytearray(buf[:h["size"]])
    raw[16:20] = b"\0\0\0\0"
    h["crc_ok"] = crc(raw) == h["crc"]
    return h


def build_header(h):
    raw = bytearray(HDR.pack(h["sig"], h["rev"], h["size"], 0, h["rsv"],
                             h["cur"], h["alt"], h["first"], h["last"],
                             h["guid"], h["entries_lba"], h["n_entries"],
                             h["entry_size"], h["entries_crc"]))
    raw += b"\0" * (h["size"] - len(raw))
    struct.pack_into("<I", raw, 16, crc(raw))
    return bytes(raw) + b"\0" * (LBA - h["size"])


def parse_entries(buf, n, size):
    out = []
    for i in range(n):
        e = buf[i * size:(i + 1) * size]
        tguid, uguid = uuid.UUID(bytes_le=e[0:16]), uuid.UUID(bytes_le=e[16:32])
        first, last, attrs = struct.unpack_from("<QQQ", e, 32)
        name = e[56:128].decode("utf-16-le").rstrip("\0")
        out.append(dict(type=tguid, uniq=uguid, first=first, last=last,
                        attrs=attrs, name=name, raw=bytes(e)))
    return out


def build_entry(e):
    raw = bytearray(128)
    raw[0:16] = e["type"].bytes_le
    raw[16:32] = e["uniq"].bytes_le
    struct.pack_into("<QQQ", raw, 32, e["first"], e["last"], e["attrs"])
    nm = e["name"].encode("utf-16-le")[:72]
    raw[56:56 + len(nm)] = nm
    return bytes(raw)


def load(head_path, tail_path):
    head, tail = open(head_path, "rb").read(), open(tail_path, "rb").read()
    ph = parse_header(head[LBA:2 * LBA])
    disk_lbas = ph["alt"] + 1
    tail_base = disk_lbas - TAIL_LBAS
    bh = parse_header(tail[(ph["alt"] - tail_base) * LBA:][:LBA])
    pe_raw = head[ph["entries_lba"] * LBA:][:ph["n_entries"] * ph["entry_size"]]
    be_raw = tail[(bh["entries_lba"] - tail_base) * LBA:][:bh["n_entries"] * bh["entry_size"]]
    assert ph["sig"] == b"EFI PART" and bh["sig"] == b"EFI PART"
    assert ph["crc_ok"] and bh["crc_ok"], "header CRC mismatch"
    assert crc(pe_raw) == ph["entries_crc"] == crc(be_raw), "entry CRC mismatch"
    assert pe_raw == be_raw, "primary and backup entries differ"
    return head, tail, ph, bh, tail_base, parse_entries(pe_raw, ph["n_entries"], ph["entry_size"])


def show(entries, ph):
    print(f"disk LBAs: {ph['alt'] + 1} ({(ph['alt'] + 1) * LBA / 2**30:.1f} GiB), "
          f"usable {ph['first']}..{ph['last']}")
    for i, e in enumerate(entries):
        if e["type"].int == 0:
            continue
        n = e["last"] - e["first"] + 1
        print(f"{i + 1:3d} {e['name']:16s} {e['first']:>10d} {e['last']:>10d} "
              f"{n * LBA / 2**30:9.3f} GiB")


def write(head, tail, ph, bh, tail_base, entries, out_head, out_tail):
    earr = b"".join(build_entry(e) if "dirty" in e else e["raw"] for e in entries)
    ph = dict(ph, entries_crc=crc(earr))
    bh = dict(bh, entries_crc=crc(earr))
    head = bytearray(head)
    head[LBA:2 * LBA] = build_header(ph)
    head[ph["entries_lba"] * LBA:ph["entries_lba"] * LBA + len(earr)] = earr
    tail = bytearray(tail)
    o = (bh["entries_lba"] - tail_base) * LBA
    tail[o:o + len(earr)] = earr
    o = (bh["cur"] - tail_base) * LBA
    tail[o:o + LBA] = build_header(bh)
    open(out_head, "wb").write(head)
    open(out_tail, "wb").write(tail)


def main():
    cmd = sys.argv[1]
    head, tail, ph, bh, tail_base, entries = load(sys.argv[2], sys.argv[3])
    if cmd == "show":
        show(entries, ph)
        return
    assert cmd == "split"
    gib = int(sys.argv[6]) if len(sys.argv) > 6 else 64
    if any(e["name"] == "linux" for e in entries):
        sys.exit("a 'linux' partition already exists")
    ud = next(e for e in entries if e["name"] == "userdata")
    free = next(i for i, e in enumerate(entries) if e["type"].int == 0)
    size = gib * 2**30 // LBA
    start = (ud["last"] + 1 - size) // ALIGN * ALIGN
    assert start > ud["first"] + ALIGN, "userdata too small"
    ud["last"] = start - 1
    ud["dirty"] = True
    entries[free] = dict(type=LINUX_FS_GUID, uniq=uuid.uuid4(), first=start,
                         last=start + size - 1, attrs=0, name="linux",
                         dirty=True)
    write(head, tail, ph, bh, tail_base, entries, sys.argv[4], sys.argv[5])
    # re-load the result to prove it is self-consistent
    _, _, ph2, _, _, e2 = load(sys.argv[4], sys.argv[5])
    show(e2, ph2)


if __name__ == "__main__":
    main()
