#!/usr/bin/env python3
"""vcoreauto.py: dynamic Vcore in use (docs/power-rails.md, "Dynamic Vcore"): where the DVFSRC sits
idle, under a memory load, during a download over LTE, and across a 15 s system suspend. Prints
level histograms (the level index, 0-15) and checks IMS and the modem. Downloads 5 MB over the
cellular interface. Run as root on the phone, detached (the suspend drops USB)."""
import json, mmap, os, socket, struct, subprocess, threading, time

fd = os.open("/dev/mem", os.O_RDONLY | os.O_SYNC)
d = mmap.mmap(fd, 0x1000, mmap.MAP_SHARED, mmap.PROT_READ, offset=0x10012000)
s = mmap.mmap(fd, 0x1000, mmap.MAP_SHARED, mmap.PROT_READ, offset=0x10006000)
dr = mmap.mmap(fd, 0x1000, mmap.MAP_SHARED, mmap.PROT_READ, offset=0x1022a000)
rd = lambda m, o: struct.unpack("<I", m[o:o + 4])[0]


def log(*a):
    print(time.strftime("%T"), *a, flush=True)


def sample(secs):
    """level index -> count, DRAM shuffle -> count, Vcore slot -> count, MD_REQUEST values"""
    lv, sh, vc, md = {}, {}, {}, set()
    t = time.time()
    while time.time() - t < secs:
        l = rd(d, 0xdc) >> 16
        i = l.bit_length() - 1 if l else -1
        lv[i] = lv.get(i, 0) + 1
        k = (rd(dr, 0xe4) >> 1) & 3
        sh[k] = sh.get(k, 0) + 1
        v = "0.8" if rd(s, 0x6b4) & 2 else "0.725"
        vc[v] = vc.get(v, 0) + 1
        md.add(rd(d, 0x80))
        time.sleep(0.005)
    return "levels %s | DRAM shuffles %s | Vcore %s | MD_REQUEST %s" % (
        dict(sorted(lv.items())), dict(sorted(sh.items())), vc, sorted("%x" % m for m in md))


def ims():
    try:
        c = socket.socket(socket.AF_UNIX)
        c.settimeout(3)
        c.connect("/run/titan-ims.sock")
        c.sendall(b'{"cmd":"status"}\n')
        return "ims registered %s" % json.loads(c.makefile().readline()).get("registered")
    except Exception as e:
        return "ims: no answer (%s)" % e


def during(secs, work):
    out = {}
    t = threading.Thread(target=lambda: out.setdefault("s", sample(secs)))
    t.start()
    r = work()
    t.join()
    return r, out["s"]


def memload():
    a = bytearray(64 << 20)
    t, n = time.time(), 0
    while time.time() - t < 5:
        b = bytes(a)
        n += len(b)
    return "%.0f MB/s copied" % (n / 5 / 1e6)


def download():
    r = subprocess.run(["curl", "-6", "-s", "-o", "/dev/null", "--interface", "ccmni0", "-m", "40", "-w",
                        "%{size_download} bytes, %{speed_download} B/s, %{time_total} s",
                        "https://speed.cloudflare.com/__down?bytes=5000000"],
                       capture_output=True, text=True)
    return r.stdout or r.stderr.strip() or "curl exit %d" % r.returncode


log("== start", os.uname().version[:40])
log("idle 10 s:", sample(10))
r, sm = during(5, memload)
log("memory load (%s):" % r, sm)
r, sm = during(12, download)
log("LTE download (%s):" % r, sm)
log(ims(), "| modem", subprocess.run(["systemctl", "is-active", "titan-modem"], capture_output=True, text=True).stdout.strip())
mark = len(subprocess.run(["dmesg"], capture_output=True, text=True).stdout.splitlines())
log("-- suspend 15 s")
r = subprocess.run(["rtcwake", "-m", "mem", "-s", "15"], capture_output=True, text=True)
log("rtcwake:", (r.stdout + r.stderr).strip().splitlines()[-1:] or r.returncode)
time.sleep(5)
log("after resume:", sample(5))
time.sleep(10)
log(ims(), "| modem", subprocess.run(["systemctl", "is-active", "titan-modem"], capture_output=True, text=True).stdout.strip())
for line in subprocess.run(["dmesg"], capture_output=True, text=True).stdout.splitlines()[mark:]:
    if any(k in line for k in ("mt6771-spm", "modem assert", "modem exception", "PM: suspend", "Freezing")):
        log("  ", line[:160])
log("== done")
