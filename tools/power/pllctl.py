#!/usr/bin/env python3
"""
pllctl.py: the APMIXEDSYS PLL controls 6.12 leaves as the bootloader set
them, for sleep-current A/B tests. Run ON THE PHONE (python3 /root/pllctl.py ...).

    show        the PLLs (enable, power, isolation) and AP_PLL_CON3/4/8
    handover    AP_PLL_CON3 &= 0x007d5550, AP_PLL_CON4 &= 0x7f5: the two
                writes the vendor's clock driver does at boot (clk-mt6771.c,
                mtk_apmixedsys_init: "MPLL, CCIPLL, MAINPLL, TDCLKSQ,
                CLKSQ1"), which put those under the SPM's sleep control.
                6.12 never does them (0x07ffffff / reset value), so the
                SPM firmware's PLL-off step (SPM_PLL_CON) has nothing to act on
    cpu         handover, and the CPU PLLs' bits as well (AP_PLL_CON3 &=
                ~0x00791110, AP_PLL_CON4 &= ~0x2001): the vendor's "hardware
                mode", which its hotplug code keeps set while a cluster is
                online (mtk_cpuhp_mt6771.c); 4.14 reads 0x00044440 awake.
                Kernel #132 does both itself: mt6771_spm.pll_sleep=1 or 2
    off NAME..  a PLL off the vendor's way: enable clear, isolation set,
                power clear. Only for a PLL with no user (clk_summary
                enable count 0): tvdpll, apll1, apll2, mfgpll, msdcpll, mmpll
    restore     put back what the first handover/off of this boot saved
                (/run/pllctl.save)

Everything is lost at reboot. docs/power-rails.md has the measurements.
"""
import json
import mmap
import os
import struct
import sys

BASE = 0x1000C000
CON3, CON4, CON8 = 0x0C, 0x10, 0x20
# name: (CON0, PWR_CON0)
PLLS = {"armpll_ll": (0x200, 0x20C), "armpll_l": (0x210, 0x21C), "mainpll": (0x220, 0x22C),
        "univpll": (0x230, 0x23C), "mfgpll": (0x240, 0x24C), "msdcpll": (0x250, 0x25C),
        "tvdpll": (0x260, 0x26C), "mmpll": (0x270, 0x27C), "mpll": (0x280, 0x28C),
        "ccipll": (0x290, 0x29C), "apll1": (0x2A0, 0x2B0), "apll2": (0x2B4, 0x2C4)}
MAY_OFF = ("tvdpll", "apll1", "apll2", "mfgpll", "msdcpll", "mmpll")
SAVE = "/run/pllctl.save"

fd = os.open("/dev/mem", os.O_RDWR | os.O_SYNC)
m = mmap.mmap(fd, 0x1000, mmap.MAP_SHARED, mmap.PROT_READ | mmap.PROT_WRITE, offset=BASE)


def rd(o):
    return struct.unpack("<I", m[o:o + 4])[0]


def wr(o, v):
    m[o:o + 4] = struct.pack("<I", v)


def save(offsets):
    s = json.load(open(SAVE)) if os.path.exists(SAVE) else {}
    for o in offsets:
        s.setdefault(str(o), rd(o))
    json.dump(s, open(SAVE, "w"))


def show():
    print("AP_PLL_CON3 %08x  CON4 %08x  CON8 %08x" % (rd(CON3), rd(CON4), rd(CON8)))
    for n, (c, p) in PLLS.items():
        v, pw = rd(c), rd(p)
        print("%-10s %s  CON0 %08x  PWR %08x (%s%s)" % (
            n, "on " if v & 1 else "off", v, pw,
            "powered" if pw & 1 else "unpowered", ", isolated" if pw & 2 else ""))


def main():
    cmd = sys.argv[1] if len(sys.argv) > 1 else "show"
    if cmd == "handover":
        save((CON3, CON4))
        wr(CON3, rd(CON3) & 0x007d5550)
        wr(CON4, rd(CON4) & 0x7f5)
    elif cmd == "cpu":
        save((CON3, CON4))
        wr(CON3, rd(CON3) & 0x007d5550 & ~0x00791110)
        wr(CON4, rd(CON4) & 0x7f5 & ~0x2001)
    elif cmd == "off":
        for n in sys.argv[2:]:
            if n not in MAY_OFF:
                sys.exit("not turning off %s" % n)
            c, p = PLLS[n]
            save((c, p))
            wr(c, rd(c) & ~1)
            wr(p, rd(p) | 2)
            wr(p, rd(p) & ~1)
    elif cmd == "restore":
        if os.path.exists(SAVE):
            s = {int(k): v for k, v in json.load(open(SAVE)).items()}
            pwr = {p for _, p in PLLS.values()}
            # power and isolation first, then the enables and the controls
            for o in sorted(s, key=lambda o: o not in pwr):
                if o in pwr:
                    wr(o, rd(o) | 1)
                    wr(o, s[o])
                else:
                    wr(o, s[o])
            os.remove(SAVE)
    elif cmd != "show":
        sys.exit(__doc__)
    show()


if __name__ == "__main__":
    main()
