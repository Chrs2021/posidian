#!/usr/bin/env python3
"""mdswprobe.py: which DVFSRC_MD_SW_CONTROL bit, if any, frees Vcore from the modem's request?
(docs/power-rails.md, "Dynamic Vcore"). Dynamic Vcore on and OPP 2 held with the modem running
(it stops at level 10: Vmodem 2, EMI 1, Vcore 1); then each bit not in the vendor's mask (0, 3, 5)
set in turn, the request changed so the DVFSRC decides again, the level read, the bit cleared.
After each bit OPP 1 must still be reached, else it stops (a stalled DVFSRC). A bit that brings
OPP 2 is held 10 s with a memory test and IMS's status. Run as root on the phone, on the cable;
reboot afterwards (the restart vcorefs=0 does leaves a state a modem restart rejects)."""
import json, mmap, os, socket, struct, sys, time

P = "/sys/module/mt6771_spm/parameters/"
fd = os.open("/dev/mem", os.O_RDWR | os.O_SYNC)
d = mmap.mmap(fd, 0x1000, mmap.MAP_SHARED, mmap.PROT_READ | mmap.PROT_WRITE, offset=0x10012000)
s = mmap.mmap(fd, 0x1000, mmap.MAP_SHARED, mmap.PROT_READ, offset=0x10006000)
rd = lambda m, o: struct.unpack("<I", m[o:o + 4])[0]
MD_SW = 0x84


def wr(o, v):
    d[o:o + 4] = struct.pack("<I", v)


def log(*a):
    print(time.strftime("%T"), *a, flush=True)


def param(name, v=None):
    if v is None:
        return open(P + name).read().strip()
    try:
        with open(P + name, "w") as f:
            f.write(str(v))
        return "ok"
    except OSError as e:
        return "error %d" % e.errno


def state():
    lv = rd(d, 0xdc) >> 16
    idx = lv.bit_length() - 1 if lv else -1
    return "level %2d (%04x) DVS_LEVEL %08x MD_SW %08x MD_REQ %x" % (idx, lv, rd(s, 0x6b4), rd(d, MD_SW), rd(d, 0x80))


def level():
    lv = rd(d, 0xdc) >> 16
    return lv.bit_length() - 1 if lv else -1


def ask(opp):
    r = param("vcore_opp", opp)
    time.sleep(0.15)
    return r


def memtest():
    t, n, ok = time.time(), 256 << 20, True
    for p in (0x00, 0xff, 0x55, 0xaa):
        b = bytearray([p]) * n
        ok &= b.count(p) == n
    return "memtest 256 MiB x4: %s (%.1f s)" % ("OK" if ok else "FAILED", time.time() - t)


def ims():
    try:
        c = socket.socket(socket.AF_UNIX)
        c.settimeout(3)
        c.connect("/run/titan-ims.sock")
        c.sendall(b'{"cmd":"status"}\n')
        return "ims registered %s" % json.loads(c.makefile().readline()).get("registered")
    except Exception as e:
        return "ims: no answer (%s)" % e


log("== start; modem", os.popen("systemctl is-active titan-modem").read().strip())
log("vcorefs=1:", param("vcorefs", 1))
found = []
try:
    log("OPP 2 asked:", ask(2), "|", state())
    base = rd(d, MD_SW)
    log("MD_SW_CONTROL with the vendor's mask: %08x" % base)
    for bit in [b for b in range(32) if b not in (0, 3, 5)]:
        wr(MD_SW, base | 1 << bit)
        ask(1)
        r = ask(2)
        got = level()
        log("bit %2d: OPP 2 %s | %s" % (bit, r, state()))
        if got in (8, 9, 0, 1):
            found.append(bit)
            log("   ** bit %d frees Vcore; holding 10 s" % bit)
            log("  ", memtest(), "|", ims())
            time.sleep(10)
            log("   after 10 s:", state(), "|", memtest(), "|", ims())
        wr(MD_SW, base)
        r = ask(1)
        if level() not in (2, 10, 6):
            log("   OPP 1 not reached after clearing bit %d (%s) | %s: stopping" % (bit, r, state()))
            break
    log("bits that freed Vcore:", found or "none")
finally:
    log("-- let go:", param("vcore_opp", -1), "| vcorefs=0:", param("vcorefs", 0))
    log(state())
    log("modem", os.popen("systemctl is-active titan-modem").read().strip(), "|", ims())
    log("== done")
