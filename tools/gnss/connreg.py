#!/usr/bin/env python3
"""connreg.py OUT RANGE...: read CONNSYS registers through the firmware.

Each read is the WMT driver's debug command 0xb (/proc/driver/wmt_dbg), which
sends the firmware a register-read command over STP; the address is in the
connectivity MCU's own map (0x80000000 = the chip configuration block, chip id
at +8), and the answer comes back in the kernel log. The chip must be powered
(a GPS session, or `echo "7 2 1"` to the same file).

RANGE is START[-END] in hex (END inclusive, step 4), or @FILE with one range a
line. OUT gets "address: value" lines; the address about to be read is
written and synced first, so after a hang the last line names the culprit.
Stops at the first failed read (the driver asserts the firmware then).

connreg.py --spi ID OUT RANGE... reads the RF chip's (MT6631) registers
instead, through the SPI master at 0x81026000: the request (register | read
bit 12 | ID << 13; ID 4 = GPS, 5 = top) is written to the top slot's
address register (+0x50, debug command 0xc) and the answer read from +0x58.
RANGE is then in register numbers (step 1 unless --step N).

Never read CONNSYS from the AP side (/dev/mem, command 0x17) outside the
blocks the drivers map: a read into an unclocked block stalls the bus and the
watchdog reboots the phone (2026-11-14)."""
import os, re, select, sys, time

DBG = "/proc/driver/wmt_dbg"
PAT = re.compile(r"read combo chip register \(0x([0-9a-f]{8})\) with mask \(0x[0-9a-f]{8}\) (\w+), value = 0x([0-9a-f]{8})")

def ranges(args):
    for a in args:
        if a.startswith("@"):
            yield from ranges(l.split("#")[0].strip() for l in open(a[1:]) if l.split("#")[0].strip())
            continue
        lo, _, hi = a.partition("-")
        lo = int(lo, 16); hi = int(hi, 16) if hi else lo
        yield from range(lo, hi + 1, STEP)

def cmd(s):
    fd = os.open(DBG, os.O_WRONLY)
    try:
        os.write(fd, s.encode())
    finally:
        os.close(fd)

SPI = 0x81026000
STEP = 4

def main():
    spi = None
    if sys.argv[1] == "--spi":
        spi = int(sys.argv[2]); del sys.argv[1:3]
        globals()["STEP"] = 1
    if sys.argv[1] == "--step":
        globals()["STEP"] = int(sys.argv[2]); del sys.argv[1:3]
    out = open(sys.argv[1], "a")
    kmsg = os.open("/dev/kmsg", os.O_RDONLY | os.O_NONBLOCK)
    os.lseek(kmsg, 0, os.SEEK_END)
    cmd("DB9DB9")
    n = 0
    for reg in ranges(sys.argv[2:]):
        out.write("%08x: " % reg); out.flush(); os.fsync(out.fileno())
        addr = reg
        if spi is not None:
            cmd("c %x %x" % (SPI + 0x50, (reg & 0xfff) | 0x1000 | spi << 13))
            cmd("c %x 0" % (SPI + 0x54))
            addr = SPI + 0x58
        cmd("b %x ffffffff" % addr)
        end = time.time() + 6; got = None
        while time.time() < end and got is None:
            if not select.select([kmsg], [], [], 0.5)[0]:
                continue
            try:
                line = os.read(kmsg, 8192).decode(errors="replace")
            except (BlockingIOError, BrokenPipeError):
                continue
            m = PAT.search(line)
            if m and int(m.group(1), 16) == addr:
                got = (m.group(2), m.group(3))
        if got is None or got[0] != "succeed":
            out.write("FAILED\n"); out.flush()
            sys.exit("read of %08x failed (%r) after %d reads" % (reg, got, n))
        out.write(got[1] + "\n"); n += 1
    out.flush(); os.fsync(out.fileno())
    print("%d registers read" % n)

if __name__ == "__main__":
    main()
