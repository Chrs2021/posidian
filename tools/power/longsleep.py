#!/usr/bin/python3
# tools/power/longsleep.py: run ON THE PHONE (as root). Do long sleeps die,
# and what does it depend on? (power-testing.md, "The fatal sleeps are the
# long ones".) Timed sleeps in sets, each set until TARGET sleeps of 60 s
# or more have ended (survived or reset) or its time is up:
#
#   scp tools/power/longsleep.py root@172.16.42.1:/root/
#   ssh root@172.16.42.1 python3 /root/longsleep.py install \
#       off:0:30:5400 off:0x200:30:5400 on:0:30:7200 on:0x200:30:7200
#
# A set is MODEM:FLAGS:TARGET:SECONDS[:PLL]: the modem on or off (titan-net
# voice and cell), bits to OR into mt6771_spm.pcm_flags (0x200 =
# DIS_VPROC_VSRAM_DVS: no CPU sleep voltages), the number of long sleeps, the
# time limit, and mt6771_spm.pll_sleep for the set's sleeps (kernel #132 and
# later; written again after a reset): 0 (the default) as booted, 1 the main
# PLLs under the SPM's sleep control, 2 and the CPU PLLs in the vendor's
# hardware mode across each sleep (power-rails.md). "install" writes the plan and a systemd unit that runs it now
# and again after every boot, so a reset in a sleep is counted and the set
# goes on. It waits for the USB cable to come out, and waits again whenever
# it is back in. A power-key press (screen on) ends the whole run.
#
# The screen-off state is titan-powerkey's own ("off" into its FIFO); a
# userspace wakelock keeps it from suspending, and this loop does it instead:
# RTC alarm in ALARM seconds, "mem", note the length. Results in
# /root/longsleep/: log.csv (set, n, entry, exit, seconds, ok; a "reset" row
# for a sleep that never came back) and state.json; "status" prints a
# summary. At the end the modem and pcm_flags go back and the wakelock is
# released, so titan-powerkey sleeps the phone as usual.
import json, os, subprocess, sys, time

OUT = "/root/longsleep"
STATE = OUT + "/state.json"
LOG = OUT + "/log.csv"
UNIT = "/etc/systemd/system/titan-longsleep.service"
FLAGS = "/sys/module/mt6771_spm/parameters/pcm_flags"
PLL = "/sys/module/mt6771_spm/parameters/pll_sleep"
SCREEN_OFF = "/run/titan/screen.off"
CTL = "/run/titan-powerkey.ctl"
LOCK = "titan-longsleep"
ALARM = 120
LONG = 60
SETTLE = 90     # after a boot or a modem switch, before the first sleep

def sh(*cmd):
    return subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True).stdout

def put(path, text):
    with open(path, "w") as f:
        f.write(text)

def save(st):
    with open(STATE + ".tmp", "w") as f:
        json.dump(st, f); f.flush(); os.fsync(f.fileno())
    os.replace(STATE + ".tmp", STATE)

def note(*a):
    with open(LOG, "a") as f:
        f.write(",".join(str(x) for x in a) + "\n"); f.flush(); os.fsync(f.fileno())

def plugged():
    base = "/sys/class/power_supply"
    for s in os.listdir(base):
        try:
            if open("%s/%s/type" % (base, s)).read().strip() in ("USB", "Mains") and \
               open("%s/%s/online" % (base, s)).read().strip() == "1":
                return True
        except OSError:
            pass
    return False

def unplugged_wait():
    out = 0
    while out < 5:      # online lingers a moment after unplugging
        out = out + 1 if not plugged() else 0
        time.sleep(1)

def modem(on):
    was = json.loads(sh("titan-net", "status") or "{}")
    if bool(was.get("voice")) == on and bool(was.get("cell")) == on:
        return False
    for what in ("voice", "cell"):
        sh("titan-net", what, "on" if on else "off")
    return True

def screen_off():
    if os.path.exists(SCREEN_OFF):
        return True
    try:
        fd = os.open(CTL, os.O_WRONLY | os.O_NONBLOCK)
        os.write(fd, b"off\n"); os.close(fd)
    except OSError:
        return False
    for _ in range(100):
        if os.path.exists(SCREEN_OFF):
            return True
        time.sleep(0.1)
    return False

def name(s):
    return "%s:%#x" % (s["modem"], s["flags"]) + (":pll" + s["pll"] if s.get("pll", "0") != "0" else "")

def pll(mode):
    try:
        put(PLL, mode)
        return "pll_sleep " + open(PLL).read().strip()
    except OSError:
        return "no pll_sleep parameter (kernel before #132)"

def status():
    path = STATE if os.path.exists(STATE) else OUT + "/state.done"
    if not os.path.exists(path):
        print("no run"); return
    st = json.load(open(path))
    rows = [l.strip().split(",") for l in open(LOG)] if os.path.exists(LOG) else []
    print("run %s, set %d of %d%s" % (st.get("end", "going"), min(st["idx"] + 1, len(st["plan"])), len(st["plan"]),
          ", in a sleep since %s" % time.strftime("%T", time.localtime(st["in_sleep"])) if st.get("in_sleep") else ""))
    for s in st["plan"]:
        mine = [r for r in rows if r[0] == name(s)]
        ok = [float(r[4]) for r in mine if r[1] != "reset" and r[5] == "1"]
        lng = [d for d in ok if d >= LONG]
        resets = sum(1 for r in mine if r[1] == "reset")
        print("  modem %-3s flags|%#-6x pll %-8s: %3d sleeps (%.0f min asleep), %2d of %d s or more survived, %d reset, %d refused" % (
            s["modem"], s["flags"], s.get("pll", "0"), len(ok), sum(ok) / 60, len(lng), LONG, resets,
            sum(1 for r in mine if r[1] != "reset" and r[5] == "0")))

def install(sets):
    os.makedirs(OUT, exist_ok=True)
    if os.path.exists(LOG):     # an earlier run's
        os.replace(LOG, "%s.%d" % (LOG, time.time()))
    plan = []
    for a in sets:
        m, fl, target, cap, *mode = a.split(":")
        if mode and mode[0] not in ("0", "1", "2"):
            sys.exit("pll_sleep: 0, 1 or 2")
        plan.append(dict(modem=m, flags=int(fl, 0), target=int(target), cap=int(cap), spent=0,
                         pll=mode[0] if mode else "0"))
    was = json.loads(sh("titan-net", "status") or "{}")
    save(dict(plan=plan, idx=0, in_sleep=None, n=0,
              flags0=int(open(FLAGS).read()), modem0=bool(was.get("voice"))))
    put(UNIT, "[Unit]\nDescription=Long-sleep reset test (tools/power/longsleep.py)\n"
              "ConditionPathExists=%s\n\n[Service]\nExecStart=/usr/bin/python3 /root/longsleep.py run\n\n"
              "[Install]\nWantedBy=multi-user.target\n" % STATE)
    sh("systemctl", "daemon-reload")
    sh("systemctl", "enable", "titan-longsleep")
    sh("systemctl", "start", "--no-block", "titan-longsleep")

def finish(st, why):
    put(FLAGS, str(st["flags0"]))
    pll("0")
    modem(st["modem0"])
    try:
        put("/sys/power/wake_unlock", LOCK)
    except OSError:
        pass
    st["end"] = why
    save(st)
    os.replace(STATE, OUT + "/state.done")
    sh("systemctl", "disable", "titan-longsleep")
    note("# end", why, "%.0f" % time.time())

def run():
    st = json.load(open(STATE))
    if st.get("in_sleep"):      # the last sleep never came back
        s = st["plan"][st["idx"]]
        note(name(s), "reset", "%.3f" % st["in_sleep"], "", "", "")
        st["in_sleep"] = None
        save(st)
    put("/sys/power/wake_lock", LOCK)       # titan-powerkey leaves suspending to us
    settle = max(0, SETTLE - float(open("/proc/uptime").read().split()[0]))
    while st["idx"] < len(st["plan"]):
        s = st["plan"][st["idx"]]
        unplugged_wait()
        put(FLAGS, str(st["flags0"] | s["flags"]))
        note("# pll", name(s), pll(s.get("pll", "0")))
        if modem(s["modem"] == "on"):
            settle = SETTLE
        time.sleep(settle); settle = 0
        if not screen_off():
            note("# no screen off", "%.0f" % time.time())
            time.sleep(30)
            continue
        rows = [l.strip().split(",") for l in open(LOG)] if os.path.exists(LOG) else []
        done = sum(1 for r in rows if r[0] == name(s) and
                   (r[1] == "reset" or (r[5] == "1" and float(r[4]) >= LONG)))
        last = time.time()
        while done < s["target"] and s["spent"] < s["cap"]:
            if plugged():
                break       # back to unplugged_wait
            if not os.path.exists(SCREEN_OFF):
                return finish(st, "screen on")
            put("/sys/class/rtc/rtc0/wakealarm", "0")
            put("/sys/class/rtc/rtc0/wakealarm", "+%d" % ALARM)
            st["n"] += 1
            t0 = time.time()
            s["spent"] += t0 - last; last = t0
            st["in_sleep"] = t0
            save(st)
            try:
                put("/sys/power/state", "mem")
                ok = 1
            except OSError:
                ok = 0
            t1 = time.time()
            st["in_sleep"] = None
            save(st)
            note(name(s), st["n"], "%.3f" % t0, "%.3f" % t1, "%.3f" % (t1 - t0), ok)
            if ok and t1 - t0 >= LONG:
                done += 1
            time.sleep(1 if ok else 3)
        else:
            st["idx"] += 1
            save(st)
    finish(st, "done")

if __name__ == "__main__":
    cmd = sys.argv[1] if len(sys.argv) > 1 else "status"
    if cmd == "install":
        install(sys.argv[2:])
    elif cmd == "run":
        run()
    else:
        status()
