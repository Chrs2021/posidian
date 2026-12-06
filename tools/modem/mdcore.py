#!/usr/bin/env python3
"""Read a modem core dump (titan_modem's devcoredump, saved by save-core.sh in
/var/lib/titan-modem/crash on the phone; docs/modem.md, "Crashes"). A dump can
hold what the modem had in its debug areas: keep it on the phone or in out/,
never commit it.

Layout: "TMDCORE1", u32 version, u32 sections; each section a 16-byte name,
u32 length, the data padded to 4 bytes. Sections: reason (text), rec_ok (the
modem's MD_EX_REC_OK payload), ccif_sram, mdccci_dbg, mdss_dbg (the exception
record, the vendor's mdee_dumper_v3.h overview, as the driver decodes it).

Usage: mdcore.py CORE [--dbginfo DbgInfo_<build>] [--hex SECTION]
"""
import argparse
import os
import struct
import sys

CORE_NUM, CORE_NAME = 8, 11                 # MD_CORE_TOTAL_NUM, MD_CORE_NAME_LEN
INFO_OFF = 8 + CORE_NUM * (CORE_NAME + 1)
CONTENT_OFF = INFO_OFF + 8
TYPE_ASSERT = 0x50                          # ASSERT_FAIL_EXCEPTION


def sections(d):
    if d[:8] != b"TMDCORE1":
        raise ValueError("not a titan_modem core dump")
    _, n = struct.unpack_from("<II", d, 8)
    o, out = 16, {}
    for _ in range(n):
        name = d[o:o + 16].split(b"\0")[0].decode()
        (ln,) = struct.unpack_from("<I", d, o + 16)
        out[name] = d[o + 20:o + 20 + ln]
        o += 20 + (ln + 3) // 4 * 4
    return out


def cstr(b):
    return b.split(b"\0")[0].decode("ascii", "replace")


def decode(ov, name):
    """the exception overview: the offending core, then assert or fatal"""
    core = "?"
    for i in range(CORE_NUM):
        r = ov[8 + i * (CORE_NAME + 1):8 + (i + 1) * (CORE_NAME + 1)]
        if r[CORE_NAME]:
            core = cstr(r[:CORE_NAME])
            break
    (ex_type,) = struct.unpack_from("<H", ov, INFO_OFF)
    c = ov[CONTENT_OFF:]
    if ex_type == TYPE_ASSERT:
        line, p1, p2, p3 = struct.unpack_from("<IIII", c, 256)
        print("assert on %s: %s:%u params %#x %#x %#x" % (core, cstr(c[:256]), line, p1, p2, p3))
        return []
    c1, c2, c3 = struct.unpack_from("<III", c, 0)
    pc, lr = struct.unpack_from("<II", c, 0x24)
    print("fatal on %s (type %#x): codes %#x %#x %#x pc %s lr %s"
          % (core, ex_type, c1, c2, c3, name(pc), name(lr)))
    return [pc, lr]


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("core")
    ap.add_argument("--dbginfo", help="the modem build's DbgInfo file, to name addresses")
    ap.add_argument("--hex", metavar="SECTION", help="hex dump of a section")
    a = ap.parse_args()
    s = sections(open(a.core, "rb").read())
    name = lambda x: "%#010x" % x
    if a.dbginfo:
        sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
        import bisect
        import dbginfo
        syms = dbginfo.symbols(a.dbginfo)
        starts = [x[0] for x in syms]

        def name(x):
            i = bisect.bisect_right(starts, x) - 1
            if i >= 0 and syms[i][0] <= x < syms[i][1]:
                return "%#010x (%s+%#x)" % (x, syms[i][2], x - syms[i][0])
            return "%#010x" % x
    print("reason:", s.get("reason", b"").decode("ascii", "replace"))
    print("sections:", ", ".join("%s %d" % (k, len(v)) for k, v in s.items()))
    if len(s.get("mdss_dbg", b"")) > CONTENT_OFF + 272:
        decode(s["mdss_dbg"], name)
    if a.hex:
        d = s[a.hex]
        for o in range(0, len(d), 16):
            print("%06x  %s" % (o, d[o:o + 16].hex(" ")))


if __name__ == "__main__":
    main()
