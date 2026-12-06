#!/usr/bin/python3
# tools/power/cellpower.py [SECONDS]: run ON THE PHONE (as root), unplugged, screen off:
#   systemd-run --unit=cellpower --collect python3 /root/cellpower.py 600
# The cellular cost, one thing added at a time: radio off, registered, VoLTE, data. For each,
# the average current from the gauge's coulomb counter, and what wakes the CPU: interrupts,
# each process's wake-ups (voluntary context switches) and CPU. The modem's wake lock keeps the
# phone awake throughout. Names and counts only: no arguments, no modem data. -> /root/cellpower.log
import os, re, subprocess, sys, time
SECS = int(sys.argv[1]) if len(sys.argv) > 1 else 600
def sh(c, t=120):
    try: return subprocess.run(c, shell=True, capture_output=True, text=True, timeout=t).stdout
    except subprocess.TimeoutExpired: return ""
L = open("/root/cellpower.log", "w", buffering=1)
def log(s): L.write(s + "\n")
def irqs():
    out = {}
    for line in open("/proc/interrupts"):
        f = line.split()
        if not f or not f[0].endswith(":"): continue
        n = sum(int(x) for x in f[1:9] if x.isdigit())
        out[f[0][:-1] + " " + (f[-1] if not f[0][:-1].isdigit() or len(f) > 10 else "")] = n
    return out
def procs():
    out = {}
    for d in os.listdir("/proc"):
        if not d.isdigit(): continue
        try:
            comm = open("/proc/%s/comm" % d).read().strip()
            st = open("/proc/%s/stat" % d).read().rsplit(")", 1)[1].split()
            cpu = int(st[11]) + int(st[12])
            vol = 0
            for t in os.listdir("/proc/%s/task" % d):
                for line in open("/proc/%s/task/%s/status" % (d, t)):
                    if line.startswith("voluntary_ctxt"): vol += int(line.split()[1])
            out[(d, comm)] = (vol, cpu)
        except (OSError, IndexError, ValueError):
            pass
    return out
def cpustat():
    f = open("/proc/stat").readline().split()[1:8]; v = list(map(int, f)); return sum(v), v[3] + v[4]
def ctxt():
    for l in open("/proc/stat"):
        if l.startswith("ctxt"): return int(l.split()[1])
B = "/sys/class/power_supply/oz8806-battery/"
def num(n):
    try: return int(open(B + n).read())
    except (OSError, ValueError): return 0
def plugged():
    return any(open(p).read().strip() == "1" for p in sh("ls /sys/class/power_supply/*/online").split())
def screen_off():
    return os.path.exists("/run/titan/screen.off")
def stage(name):
    log("=== %s" % name)
    time.sleep(60)
    i0, p0, c0, x0, t0 = irqs(), procs(), cpustat(), ctxt(), time.time()
    q0, cur, n = num("charge_now"), 0, 0
    while time.time() - t0 < SECS:
        cur += num("current_now"); n += 1
        time.sleep(5)
    q1 = num("charge_now")
    i1, p1, c1, x1, dt = irqs(), procs(), cpustat(), ctxt(), time.time() - t0
    busy = 100 * (1 - (c1[1] - c0[1]) / max(1, c1[0] - c0[0]))
    log("current: %.1f mA by the coulomb counter (%d uAh in %.0f s), %.1f mA sampled; plugged %s, screen off %s" % (
        (q0 - q1) * 3.6 / dt, q0 - q1, dt, -cur / max(1, n) / 1000, plugged(), screen_off()))
    log("cpu busy %.1f%%, context switches %.0f/s" % (busy, (x1 - x0) / dt))
    top = sorted(((i1[k] - i0.get(k, 0)) / dt, k) for k in i1)[-9:]
    log("irqs/s: " + ", ".join("%s %.1f" % (k.split()[-1][:22], r) for r, k in reversed(top) if r > 0.05))
    rows = []
    for k, (v, c) in p1.items():
        if k in p0:
            rows.append(((v - p0[k][0]) / dt, (c - p0[k][1]) / os.sysconf("SC_CLK_TCK") / dt * 100, k[1]))
    for w, c, nm in sorted(rows, reverse=True)[:12]:
        if w > 0.05 or c > 0.1: log("  %-18s %7.2f wakes/s  %5.2f%% cpu" % (nm[:18], w, c))
    log("wake locks: %s; modem state %s; asserts %s" % (
        open("/sys/power/wake_lock").read().strip()[:50],
        (re.search(r"generic.state +: (\S+)", sh("mmcli -m any -K")) or [None, "?"])[1],
        sh("journalctl -k -b --no-pager | grep -cE 'modem assert|modem exception|CLDMA error'").strip()))
sh("systemctl stop titan-net titan-gnss-open")
sh("kill $(pidof titan-messages)")
log("waiting for the screen to go off and no cable")
end = time.time() + 900
while (plugged() or not screen_off()) and time.time() < end:
    time.sleep(2)
log("starting: plugged %s, screen off %s, %s%%" % (plugged(), screen_off(), num("capacity")))
sh("systemctl stop titan-ims")
sh("mmcli -m any -d", 60)
stage("C: modem running, radio off")
sh("mmcli -m any -e", 60)
stage("D: registered")
sh("systemctl start --no-block titan-ims")
stage("F: + VoLTE registered")
log("ims: %s" % sh("journalctl -u titan-ims --since '-12min' --no-pager -o cat | grep -cE '^REGISTERED'").strip())
o = sh("python3 /usr/local/lib/titan-modem/ltedata.py --default", 60)
log("data: %s" % ("up" if "ready" in o else "not up"))
stage("E: + data PDN")
sh("systemctl start titan-net")
log("DONE")
