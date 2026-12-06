#!/usr/bin/env python3
"""
goldcheck.py: compare the phone's clock, PLL and PMIC registers with the
vendor's "golden settings" for suspend.

    tools/power/goldcheck.py [-a] [--blocks HEX,HEX] [root@172.16.42.1]
    tools/power/goldcheck.py --dump out/mainline/captures/hw-1114/k612

MediaTek's 4.14 tree carries, per SoC, tables of (address, mask, value):
what each clock-gate, PLL, DCM and MT6358 register should read going into
suspend (drivers/misc/mediatek/base/power/power_gs_v1/mt6771/). The vendor
kernel can print the mismatches before each suspend; this does the same
from outside, for either kernel, so a 6.12 sleep can be checked against
the list the 4.14 sleep was tuned with. Run it in the state the phone
suspends from (screen off, radios off); with the screen on, the display
and its PLLs show as mismatches.

Only blocks that are always readable are read by default: TOPCKGEN,
INFRACFG, PERICFG, APMIXEDSYS, the PMIC wrapper and MCUCFG. A register
in a power domain that is off, or behind a gated bus clock, can hang
the bus, so the rest are listed as skipped; --blocks adds some by their
address >> 12 (for example 14000 while the display domain is on).
-a also prints the rows that match.

With --dump it reads a directory written by tools/gnss/hwdump.sh
instead of the phone.
"""
import os
import re
import subprocess
import sys

ROOT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..")
GS = os.path.join(ROOT, "kernel_vol_mnt/kernel_workspace/drivers/misc/mediatek/"
                  "base/power/power_gs_v1/mt6771")
TABLES = (
    ("CG", "mtk_cg_array.c", "AP_CG_Golden_Setting_tcl_gs_suspend"),
    ("DCM", "mtk_dcm_array.c", "AP_DCM_Golden_Setting_tcl_gs_suspend"),
    ("PMIC", "mtk_power_gs_6358_array.c",
     "AP_MT6358_PMIC_Register_Mapping_E2_gs_suspend_32kless"),
)
SAFE = {0x10000, 0x10001, 0x10003, 0x1000c, 0x1000d, 0x0c530}
DUMPS = {0x10000: "topckgen", 0x10001: "infracfg", 0x1000c: "apmixedsys",
         0x10006: "spm"}

# Runs on the phone: the SoC registers asked for, and the PMIC's regmap.
REMOTE = r'''
import mmap, os, struct, sys
fd = os.open("/dev/mem", os.O_RDONLY | os.O_SYNC)
pages = {}
for a in sys.argv[1:]:
    a = int(a, 16)
    p = a & ~0xfff
    if p not in pages:
        pages[p] = mmap.mmap(fd, 0x1000, mmap.MAP_SHARED, mmap.PROT_READ, offset=p)
    print("S %08x %08x" % (a, struct.unpack("<I", pages[p][a & 0xfff:(a & 0xfff) + 4])[0]))
for l in open("/sys/kernel/debug/regmap/1000d000.pwrap/registers"):
    print("P", l.strip())
'''


def table(fname, name):
    t = open(os.path.join(GS, fname)).read()
    m = re.search(name + r"_data\[\] = \{(.*?)\n\};", t, re.S)
    rows = re.findall(r"^\s*(0x[0-9A-Fa-f]+),\s*(0x[0-9A-Fa-f]+),\s*(0x[0-9A-Fa-f]+),"
                      r"\s*/\*\s*(.*?)\s*\*/", m.group(1), re.M)
    return [(int(a, 16), int(k, 16), int(v, 16), n) for a, k, v, n in rows]


def from_phone(host, addrs):
    out = subprocess.run(["ssh", host, "python3", "-", *("%x" % a for a in addrs)],
                         input=REMOTE, capture_output=True, text=True, check=True).stdout
    soc, pmic = {}, {}
    for l in out.splitlines():
        f = l.replace(":", " ").split()
        if f[0] == "S":
            soc[int(f[1], 16)] = int(f[2], 16)
        elif f[0] == "P" and len(f) == 3:
            pmic[int(f[1], 16)] = int(f[2], 16)
    return soc, pmic


def from_dump(d):
    soc, pmic = {}, {}
    for name, into in [(n, soc) for n in DUMPS.values()] + [("pmic", pmic)]:
        p = os.path.join(d, name + ".txt")
        if os.path.exists(p):
            for l in open(p):
                a, v = l.split(":")
                into[int(a, 16)] = int(v, 16)
    return soc, pmic


def bits(x):
    return ",".join(str(b) for b in range(32) if x >> b & 1)


def main():
    args = sys.argv[1:]
    show_all = "-a" in args
    blocks = set(SAFE)
    dump = None
    host = "root@172.16.42.1"
    it = iter(a for a in args if a != "-a")
    for a in it:
        if a == "--blocks":
            blocks |= {int(b, 16) for b in next(it).split(",")}
        elif a == "--dump":
            dump = next(it)
        else:
            host = a
    tabs = [(kind, table(f, n)) for kind, f, n in TABLES]
    if dump:
        soc, pmic = from_dump(dump)
    else:
        want = sorted({a for kind, rows in tabs if kind != "PMIC"
                       for a, _, _, _ in rows if a >> 12 in blocks})
        soc, pmic = from_phone(host, want)
    for kind, rows in tabs:
        have = pmic if kind == "PMIC" else soc
        bad = ok = 0
        skipped = {}
        print("== %s: %d rows" % (kind, len(rows)))
        for a, mask, val, name in rows:
            if a not in have:
                skipped[a >> 12] = skipped.get(a >> 12, 0) + 1
                continue
            got = have[a] & mask
            if got == val:
                ok += 1
                if show_all:
                    print("   ok  %08x %-28s %08x" % (a, name, got))
                continue
            bad += 1
            print("  DIFF %08x %-28s mask %08x want %08x got %08x  bits %s (set now: %s)"
                  % (a, name, mask, val, got, bits(got ^ val), bits(got & ~val) or "-"))
        print("   %d match, %d differ, %d not read%s" % (
            ok, bad, sum(skipped.values()),
            " (blocks %s)" % " ".join("%x" % b for b in sorted(skipped)) if skipped else ""))


if __name__ == "__main__":
    main()
