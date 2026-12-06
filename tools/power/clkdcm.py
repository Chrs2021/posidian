#!/usr/bin/env python3
"""clkdcm.py on|off|show: on the phone (root), gate the infra clocks that the vendor kernel keeps
off and nothing here uses (docs/power-rails.md, "Clocks with no user"), and set the dynamic
clock-gating (DCM) switches the vendor's golden table wants: the MCUSYS bus fabric, the CCI's
ADB400, the GIC's sync and the PMIC wrapper. Gates go through the banks' SET registers and only
those running now are touched (the clock framework counts all of them as unused: enable count 0,
so a driver that enables one later clears it as usual). off restores what on saved; a reboot
does too."""
import json, mmap, os, struct, sys

SAVE = "/run/clkdcm.json"
INFRA = 0x10001000
# bank: (STA, SET, CLR offsets, bits) from clk-mt8183.c's infra gates
BANKS = {
    "infra0": (0x90, 0x80, 0x84, [27, 8, 17, 18, 19, 23, 24, 25]),     # gce_26m icusb pwm2-4 uart1-3
    "infra1": (0x94, 0x88, 0x8c, [11, 1]),                             # cpum spi0
    "infra2": (0xac, 0xa4, 0xa8, [22, 24, 7, 18, 0, 6, 9, 10, 25, 26]),  # i2c1/2_imm i2c4 i2c5 irtx spi1-5
    "infra3": (0xc8, 0xc0, 0xc4, [7, 22, 23, 8, 0, 1, 2]),             # ap_msdc0 i2c7 i2c8 md_msdc0 msdc0-2_self
}
# (address, bits the golden table wants set); MEM_DCM_CTRL bit 27 left out: 4.14 doesn't set it
DCM = [
    (0x0c530668, 0x3fff1fff),  # mcusys_bus_fabric_dcm_ctrl
    (0x0c530740, 0x0000087f),  # MP_CCI_ADB400_DCM_CONFIG
    (0x0c530758, 0x00000001),  # gic_sync_dcm
    (0x1000d1d0, 0x0003ffff),  # PMIC wrapper DCM_EN
]

fd = os.open("/dev/mem", os.O_RDWR | os.O_SYNC)
pages = {}


def page(a):
    b = a & ~0xfff
    if b not in pages:
        pages[b] = mmap.mmap(fd, 0x1000, mmap.MAP_SHARED, mmap.PROT_READ | mmap.PROT_WRITE, offset=b)
    return pages[b], a & 0xfff


def rd(a):
    m, o = page(a)
    return struct.unpack("<I", m[o:o + 4])[0]


def wr(a, v):
    m, o = page(a)
    m[o:o + 4] = struct.pack("<I", v)


cmd = sys.argv[1] if len(sys.argv) > 1 else "show"
if cmd == "on":
    if os.path.exists(SAVE):
        sys.exit("already on (off first)")
    save = {"gates": {}, "dcm": {}}
    for k, (sta, s, c, bits) in BANKS.items():
        mask = sum(1 << b for b in bits if not (rd(INFRA + sta) >> b) & 1)
        save["gates"][k] = mask
        if mask:
            wr(INFRA + s, mask)
    for a, m in DCM:
        v = rd(a)
        save["dcm"][hex(a)] = v
        wr(a, v | m)
    json.dump(save, open(SAVE, "w"))
elif cmd == "off":
    save = json.load(open(SAVE))
    for a, v in save["dcm"].items():
        wr(int(a, 16), v)
    for k, mask in save["gates"].items():
        if mask:
            wr(INFRA + BANKS[k][2], mask)
    os.remove(SAVE)
for k, (sta, s, c, bits) in BANKS.items():
    v = rd(INFRA + sta)
    print(f"{k}: {sum(1 for b in bits if not (v >> b) & 1)} of {len(bits)} listed gates running")
for a, m in DCM:
    print(f"{a:08x}: {rd(a) & m:08x} of {m:08x}")
