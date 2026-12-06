#!/usr/bin/env python3
"""agcmon.py SECONDS [T:ACTION ...]: one GPS session with the MT6631's GPS RF registers 0x505
and 0x508 printed about once a second (connreg.py's SPI route). 0x508 is the value the
firmware's gain loop moves: on 4.14 it stays where the session starts (0x028e-0x02cf), on
6.12 it falls to 0x020f/0x0210 within 3 s (2026-11-14). ACTIONs run at T seconds:
  lna0 / lna1   drive the LNA enable (GPIO155) low / high through the GPIO block
  mode:PIN:M,.. set pin modes (0 = GPIO)
  sh:COMMAND    run a shell command
Ends with each 10 s of the session's C/N0. Run as root on the phone, connreg.py and
sess-hold.py beside it. Prints no position."""
import collections, importlib.util, mmap, os, re, select, statistics, struct, subprocess, sys, time
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import connreg
secs = int(sys.argv[1])
acts = sorted((int(a.split(":", 1)[0]), a.split(":", 1)[1]) for a in sys.argv[2:])
fd = os.open("/dev/mem", os.O_RDWR | os.O_SYNC)
gpio = mmap.mmap(fd, 0x1000, mmap.MAP_SHARED, mmap.PROT_READ | mmap.PROT_WRITE, offset=0x10005000)
rd = lambda o: struct.unpack("<I", gpio[o:o + 4])[0]
def wr(o, v): gpio[o:o + 4] = struct.pack("<I", v)
LNA = 1 << 27                                   # GPIO155: DOUT4 0x140, set +4, clear +8
def lna(): return "lna %d dir %d mode %x" % (rd(0x140) >> 27 & 1, rd(0x040) >> 27 & 1, rd(0x430) >> 12 & 0xf)
kmsg = os.open("/dev/kmsg", os.O_RDONLY | os.O_NONBLOCK); os.lseek(kmsg, 0, os.SEEK_END)
def spi(reg):
    connreg.cmd("c %x %x" % (connreg.SPI + 0x50, reg | 0x1000 | 4 << 13)); connreg.cmd("c %x 0" % (connreg.SPI + 0x54))
    connreg.cmd("b %x ffffffff" % (connreg.SPI + 0x58))
    end = time.time() + 2
    while time.time() < end:
        if not select.select([kmsg], [], [], 0.3)[0]: continue
        try: m = connreg.PAT.search(os.read(kmsg, 8192).decode(errors="replace"))
        except (BlockingIOError, BrokenPipeError): continue
        if m and int(m.group(1), 16) == connreg.SPI + 0x58: return m.group(3)[:4]
    return "----"
p = subprocess.Popen([sys.executable, os.path.join(os.path.dirname(os.path.abspath(__file__)), "sess-hold.py"), str(secs), "agc"],
                     stdout=subprocess.PIPE, text=True)
p.stdout.readline(); t0 = time.time(); connreg.cmd("DB9DB9"); last = None
try:
    while time.time() - t0 < secs - 1:
        t = time.time() - t0
        while acts and acts[0][0] <= t:
            a = acts.pop(0)[1]
            if a == "lna0": wr(0x148, LNA)
            elif a == "lna1": wr(0x144, LNA)
            elif a.startswith("mode:"):           # mode:PIN:M[,PIN:M...] sets pin modes (GPIO block 0x300)
                for pm in a[5:].split(","):
                    pin, m = map(int, pm.split(":")); o = 0x300 + (pin // 8) * 0x10; sh = (pin % 8) * 4
                    wr(o + 8, 0x7 << sh); wr(o + 4, m << sh)
            elif a.startswith("sh:"): subprocess.Popen(a[3:], shell=True)
            print("%5.1f  -> %s" % (t, a), flush=True); last = None
        v = (spi(0x505), spi(0x508), lna())
        if v != last and "----" not in v and "0000" not in v[:2]:
            print("%5.1f  505 %s  508 %s  %s" % ((t,) + v), flush=True); last = v
        time.sleep(0.5)
finally:
    pass
p.wait()
s = importlib.util.spec_from_file_location("mm", "/usr/local/lib/titan-gnss-open/meas-match.py"); mm = importlib.util.module_from_spec(s); s.loader.exec_module(mm)
b = collections.defaultdict(lambda: collections.defaultdict(list))
for l in open("/tmp/agc.log"):
    f = l.split()
    if len(f) != 4 or f[1] != "29": continue
    pl = bytes.fromhex(f[3]); r = mm.record(pl)
    if not r or r["cn0"] <= 0: continue
    b[int(f[0]) // 10000]["all"].append(r["cn0"])
    if pl[6:8] in (b"\x02\x51", b"\x02\x61"): b[int(f[0]) // 10000]["%s%d" % r["sat"]].append(r["cn0"])
for k in sorted(b):
    d = b[k]; a = sorted(d["all"])
    print("%3d s  all %2.0f p90 %2d (n %3d)  %s" % (k * 10, statistics.median(a), a[int(0.9 * (len(a) - 1))], len(a),
          " ".join("%s:%.0f" % (s, statistics.median(v)) for s, v in sorted(d.items()) if s != "all" and len(v) >= 3)))
