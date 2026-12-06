#!/usr/bin/env python3
"""
rails.py: the MT6358's bucks and LDOs, decoded from register dumps.

    tools/power/rails.py DUMP [DUMP ...]
    ssh root@172.16.42.1 cat /sys/kernel/debug/regmap/1000d000.pwrap/registers \
        | tools/power/rails.py -

A dump is the PMIC wrapper's regmap file ("addr: value" lines; hwdump.sh
writes it as pmic.txt). For every rail and dump, one cell:

    on 0.800>0.600 lp:S0      enabled (DA status), VOSEL > sleep VOSEL in
                              volts, low power while SRCLKEN0 is low
    off                       disabled
    on  off:S1                switched off while SRCLKEN1 is low
    SW-LP                     software low-power bit set

The fields come from the vendor header's PMIC_*_ADDR/MASK/SHIFT lines
(upmu_hw.h, MT6771), so nothing here is hand-copied. OP_EN bit 0 is the
software vote and bits 1-4 hardware inputs SRCLKEN0-3; for an enabled
input, OP_CFG says what its low level does: 1 low power, 0 off
(pmic_lp_api.c). SRCLKEN0 is the SPM's 26 MHz request (the last step of
its sleep ladder), SRCLKEN1 the modem's.
"""
import os
import re
import sys

ROOT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..")
HDR = os.path.join(ROOT, "kernel_vol_mnt/kernel_workspace/drivers/misc/mediatek/"
                   "include/mt-plat/mt6771/include/mach/upmu_hw.h")
BUCKS = "VPROC11 VPROC12 VCORE VGPU VMODEM VS1 VS2 VPA VDRAM1".split()
LDOS = ("VSRAM_PROC11 VSRAM_PROC12 VSRAM_OTHERS VSRAM_GPU VXO22 VRF18 VRF12 VEFUSE "
        "VCN33 VCN28 VCN18 VCAMA1 VCAMA2 VCAMD VCAMIO VLDO28 VA12 VAUX18 VAUD28 "
        "VIO28 VIO18 VFE28 VDRAM2 VMC VMCH VEMC VSIM1 VSIM2 VIBR VUSB VBIF28").split()
# base, step in microvolts (drivers/regulator/mt6358-regulator.c)
VOLT = {"VPROC11": (500000, 6250), "VPROC12": (500000, 6250), "VCORE": (500000, 6250),
        "VGPU": (500000, 6250), "VMODEM": (500000, 6250), "VS1": (1000000, 12500),
        "VS2": (500000, 12500), "VPA": (500000, 50000), "VDRAM1": (500000, 12500),
        "VSRAM_PROC11": (500000, 6250), "VSRAM_PROC12": (500000, 6250),
        "VSRAM_OTHERS": (500000, 6250), "VSRAM_GPU": (500000, 6250)}


def header():
    t = open(HDR).read().replace("\\\n", " ")
    regs = {n: int(a, 16) for n, a in re.findall(
        r"#define\s+(MT6358_\w+)\s+\(\(unsigned int\)\(PMIC_BASE\+(0x[0-9a-fA-F]+)\)\)", t)}
    f = {}
    for name, kind, val in re.findall(r"#define\s+PMIC_(\w+?)_(ADDR|MASK|SHIFT)\s+(\S+)", t):
        f.setdefault(name, {})[kind] = val
    fields = {}
    for name, d in f.items():
        if len(d) == 3 and d["ADDR"] in regs:
            fields[name] = (regs[d["ADDR"]], int(d["MASK"], 0), int(d["SHIFT"], 0))
    return regs, fields


def load(path):
    d = {}
    for l in (sys.stdin if path == "-" else open(path)):
        p = l.split(":")
        if len(p) == 2:
            try:
                d[int(p[0], 16)] = int(p[1], 16)
            except ValueError:
                pass
    return d


def get(d, fields, *names):
    for n in names:
        if n in fields:
            a, m, s = fields[n]
            if a in d:
                return d[a] >> s & m
    return None


def volts(rail, code):
    if rail not in VOLT or code is None:
        return None
    b, s = VOLT[rail]
    return (b + s * code) / 1e6


def cell(d, regs, fields, kind, rail):
    p = "RG_%s_%s" % (kind, rail)
    en = get(d, fields, p + "_EN", p + "_EN_0", p + "_0_EN")
    lp = get(d, fields, p + "_LP", p + "_LP_0", p + "_0_LP")
    da = get(d, fields, "DA_%s_EN" % rail, "DA_QI_%s_EN" % rail)
    on = da if da is not None else en
    out = ["on" if on else "off"]
    if da is not None and en is not None and da != en:
        out[0] += "(sw %d)" % en
    v = volts(rail, get(d, fields, "DA_%s_VOSEL" % rail, "DA_QI_%s_VOSEL" % rail,
                        p + "_VOSEL"))
    vs = volts(rail, get(d, fields, p + "_VOSEL_SLEEP"))
    if v is not None:
        out.append("%.3f%s" % (v, ">%.3f" % vs if vs is not None else ""))
    if lp:
        out.append("SW-LP")
    base = "MT6358_%s_%s" % (kind, rail)
    op_en = d.get(regs.get(base + "_OP_EN", regs.get(base + "_OP_EN_0", -1)))
    op_cfg = d.get(regs.get(base + "_OP_CFG", regs.get(base + "_OP_CFG_0", -1)), 0)
    if op_en:
        for i in range(4):
            if op_en >> (i + 1) & 1:
                out.append("%s:S%d" % ("lp" if op_cfg >> (i + 1) & 1 else "off", i))
    return " ".join(out)


def main():
    paths = sys.argv[1:]
    if not paths:
        sys.exit(__doc__)
    regs, fields = header()
    dumps = [load(p) for p in paths]
    w = 30
    print("%-13s" % "rail" + "".join("%-*s" % (w, os.path.basename(os.path.dirname(
        os.path.abspath(p))) if p != "-" else "phone") for p in paths))
    for kind, rails in (("BUCK", BUCKS), ("LDO", LDOS)):
        for r in rails:
            print("%-13s" % r + "".join("%-*s" % (w, cell(d, regs, fields, kind, r))
                                        for d in dumps))


if __name__ == "__main__":
    main()
