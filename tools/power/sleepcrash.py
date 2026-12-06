#!/usr/bin/python3
# tools/power/sleepcrash.py: how each boot ended, and the SPM/SSPM trouble on
# the way, from what titan-sleeplog keeps on disk. On the phone:
#   ssh root@172.16.42.1 python3 - < tools/power/sleepcrash.py
#   ssh root@172.16.42.1 python3 - --all < tools/power/sleepcrash.py
# or on copies (oldest first): python3 sleepcrash.py titan-boots.log
#   titan-sleep.log.old titan-sleep.log
#
# A boot's own log can't say how it ended: a reset leaves no line. The next
# boot's mt6771-spm probe does: the suspend breadcrumb in the MT6358 RTC
# (kernel #105 and later) and the PMIC/watchdog reset report (#116 and later).
# Those lines are matched to the boot before them. Boots are split on
# titan-sleeplog's "=== boot" headers; /var/log/titan-boots.log, which keeps
# only the headers and the reset lines and is never rotated, extends the list
# past what the rotating sleep log still holds.
#
# --all lists every boot, not only the ones that ended in a reset or held
# SPM/SSPM trouble.
import re, sys, os
from collections import Counter, OrderedDict

DEFAULT = ["/var/log/titan-boots.log", "/var/log/titan-sleep.log.old",
           "/var/log/titan-sleep.log"]

# the breadcrumb steps (mt6771-spm.c, crumb_names); older kernels' names differ,
# the log line's own name is printed
STEP = {0: "none", 1: "devices suspending", 2: "devices suspended",
        3: "devices resuming", 4: "resumed", 5: "suspend_enter",
        6: "in the SPM's sleep or wake", 7: "back from ATF", 8: "SSPM resumed",
        9: "ATF args set", 10: "SSPM asked to suspend",   # up to the wake: 12, 6, 7 don't land
        11: "SSPM no answer, aborting", 12: "SSPM about to be rung"}   # #123+: before the doorbell
AWAKE = (0, 4)       # steps a boot ends on when it wasn't suspending

HDR = re.compile(r"^=== boot (\S+ \S+) (\S+)(?: #(\d+))?(.*)$")
TS = re.compile(r"^\[\s*([0-9.]+)\]")
CRUMB = re.compile(r"last boot's suspend breadcrumb: step (\d+) \((.*)\), (\d+) completed")
ENDED = re.compile(r"last boot ended: PMIC power-on (0x[0-9a-f]+) \((.*?)\), "
                   r"power-off (0x[0-9a-f]+) \((.*?)\), top rst (0x[0-9a-f]+); "
                   r"WDT sta (0x[0-9a-f]+), nonrst (0x[0-9a-f]+)/(0x[0-9a-f]+) "
                   r"\(stage (\d+), last stage (\d+)\)")
# kernel #125+: the PMIC's watchdog reset input, and what the preloader logged
# of the last boot's end before it cleared the PMIC's status (the power-off
# cause the kernel itself always reads as 0)
PIN = re.compile(r"last boot's PMIC reset pin: TOP_RST_MISC (0x[0-9a-f]+) "
                 r"\(WDTRSTB (\w+), deglitch (\w+), ([^)]*)\)")
PL = re.compile(r"last boot's end, preloader: (.*)")
PL_REG = re.compile(r"\[PMIC\](\w+)\[0x[0-9a-f]+\]=(0x[0-9a-f]+)")
POFF = ["uvlo", "pgfail", "psoc", "thermal", "wdt-reset", "cold-reset",
        "pwrkey-long", "normal-off", "bwdt", "ddlo", "ap-watchdog", "11", "12",
        "pwrkey-short"]
SUSP = re.compile(r"mt6771-spm: suspend (-?\d+): ")
FIELD = {k: re.compile(p) for k, p in {
    "r12": r"r12 (0x[0-9a-f]+)", "slept": r"slept (\d+) ms",
    "debug": r"debug (0x[0-9a-f]+)", "pc": r"pc (0x[0-9a-f]+)",
    "fail": r"fail (0x[0-9a-f]+)", "lost": r"crumbs lost (0x[0-9a-f]+)",
    "held": r"held (-?\d+)"}.items()}
EVENTS = [
    ("sspm_noans", re.compile(r"SSPM command \d+: no answer")),
    ("sspm_late", re.compile(r"SSPM answered a timed-out command late")),
    ("sspm_abort", re.compile(r"suspend aborted: SSPM did not answer")),
    ("sspm_err", re.compile(r"SSPM command \d+: -\d+")),
    ("oops", re.compile(r"Internal error: Oops|Kernel panic|Unable to handle|\bBUG:")),
    ("svc_wdt", re.compile(r"Failed with result 'watchdog'")),
]
# kernel #122+: why each atomic breadcrumb step failed ("12 RTC busy/10000 (0x...)")
CRUMBS = re.compile(r"mt6771-spm: crumbs: (.*)")
CRUMB_FAIL = re.compile(r"(\d+) ([^,/]+)/(\d+) \(0x[0-9a-f]+\)")


class Boot:
    def __init__(self, header, m):
        self.header = header
        self.when, self.rel, self.build = m.group(1), m.group(2), m.group(3)
        rest = m.group(4).split()
        # the booted system image (image mode, 2026-11-29+): not part of the kernel's configuration
        self.image = next((w[6:] for w in rest if w.startswith("image=")), "")
        self.params = " ".join(w for w in rest if not w.startswith("image=")).replace("mt6771_", "")
        self.full = False            # came from a sleep log, not the ledger only
        self.crumb = self.ended = self.pin = None
        self.pl = []                 # the preloader's reset lines, as logged
        self.entries = self.exits = 0
        self.susp = []               # (ret, fields) per mt6771-spm suspend line
        self.last_spm = ""
        self.ev = Counter()
        self.busy = Counter()
        self.why = Counter()          # (step, why) of failed breadcrumb writes
        self.last_ts, self.last_line, self.in_suspend = 0.0, "", False
        self.end = None              # set from the next boot

    def add(self, line):
        m = TS.match(line)
        if m:
            self.last_ts = float(m.group(1))
        body = line[m.end():].strip() if m else line.strip()
        self.last_line = body
        if (c := CRUMB.search(line)):
            self.crumb = (int(c.group(1)), c.group(2), int(c.group(3)))
        elif (c := ENDED.search(line)):
            self.ended = c.groups()
        elif (c := PIN.search(line)):
            self.pin = c.groups()
        elif (c := PL.search(line)):
            self.pl.append(c.group(1).strip())
        elif "PM: suspend entry" in line:
            self.entries += 1
            self.in_suspend = True
        elif "PM: suspend exit" in line:
            self.exits += 1
            self.in_suspend = False
        elif (c := SUSP.search(line)):
            f = {k: r.search(line) for k, r in FIELD.items()}
            self.susp.append((int(c.group(1)),
                              {k: v.group(1) for k, v in f.items() if v}))
            self.last_spm = line[c.start():].strip()
        elif (c := CRUMBS.search(line)):
            for f in CRUMB_FAIL.finditer(c.group(1)):
                self.why[(int(f.group(1)), f.group(2))] += 1
        elif (c := re.search(r"cannot sleep: (\S+) is on", line)):
            self.busy[c.group(1)] += 1
        for name, r in EVENTS:
            if r.search(line):
                self.ev[name] += 1

    def lost(self):
        """suspends whose breadcrumb writes didn't all reach the RTC (#116+)"""
        return sum(1 for s in self.susp if s[1].get("lost", "0x0") != "0x0")

    def config(self):
        return ("#" + self.build if self.build else self.rel) + " " + self.params


def read(paths):
    """boots in file order; a ledger boot is replaced by its sleep-log copy"""
    boots = OrderedDict()
    for p in paths:
        if not os.path.exists(p):
            continue
        ledger = os.path.basename(p).startswith("titan-boots")
        cur = None
        for line in open(p, errors="replace"):
            m = HDR.match(line)
            if m:
                key = line.strip()
                if not ledger or key not in boots:
                    cur = Boot(key, m)
                    cur.full = not ledger
                    boots.pop(key, None) if not ledger else None
                    boots[key] = cur
                else:
                    cur = None       # already have the full copy
                continue
            if cur is not None:
                cur.add(line)
    return sorted(boots.values(), key=lambda b: b.when)


def classify(boots):
    for prev, nxt in zip(boots, boots[1:]):
        if not nxt.crumb:
            prev.end = ("unknown", "next boot has no breadcrumb (kernel before #105)")
            continue
        step, name, done = nxt.crumb
        last = None
        if nxt.ended:
            last = int(nxt.ended[9])
        if step not in AWAKE:
            prev.end = ("reset", "in suspend, step %d (%s)" % (step, name))
            if step == 10:   # steps 12, 6 and 7 don't reach the RTC (#121)
                prev.end = ("reset", "in suspend, step 10: SSPM call, sleep or wake")
        elif prev.ev["oops"]:
            prev.end = ("oops", "awake, after an Oops")
        elif last == 0:
            prev.end = ("lost", "awake, power lost (NONRST2 last stage 0)")
        else:
            prev.end = ("awake", "awake: reboot or shutdown")
        # the RTC counts PM_POST_SUSPEND mod 16: a mismatch means lines are missing
        if prev.full and prev.entries % 16 != done:
            prev.end += ("count: %d entries in the log, RTC says %d (mod 16)"
                         % (prev.entries, done),)
        if prev.end[0] == "reset" and prev.lost():
            prev.end += ("breadcrumb writes failed in %d of its %d suspends: the step "
                         "is the last one that reached the RTC, not where it died"
                         % (prev.lost(), len(prev.susp)),)
    if boots:
        boots[-1].end = ("running", "this boot")


def pct(c, n=4):
    t = sum(c.values())
    return " ".join("%s %d%%" % (k, 100 * v // t) for k, v in c.most_common(n))


def summary(boots):
    full = [b for b in boots if b.full]
    susp = [s for b in full for s in b.susp]
    ok = [s for s in susp if s[0] == 0]
    print("boots %d (%s .. %s), %d with full logs"
          % (len(boots), boots[0].when, boots[-1].when, len(full)))
    print("suspends: %d entered, %d SPM lines (%d returned an error), "
          "%d aborted at once (slept 0 ms)"
          % (sum(b.entries for b in full), len(susp), len(susp) - len(ok),
             sum(1 for s in ok if s[1].get("slept") == "0")))
    fails = Counter(s[1]["fail"] for s in susp if s[1].get("fail", "0x0") != "0x0")
    pcs = Counter(s[1]["pc"] for s in susp if s[1].get("pc", "0x0") != "0x0")
    print("SPM firmware: fail set %d (%s), pc set %d (%s)"
          % (sum(fails.values()), " ".join("%s x%d" % kv for kv in fails.most_common(6)) or "-",
             sum(pcs.values()), " ".join("%s x%d" % kv for kv in pcs.most_common(6)) or "-"))
    lost = sum(b.lost() for b in full)
    held = Counter(s[1]["held"] for s in susp if "held" in s[1])
    print("breadcrumbs: writes lost in %d suspends; step held into the sleep: %s"
          % (lost, " ".join("%s x%d" % kv for kv in sorted(held.items())) or "-"))
    why = sum((b.why for b in full), Counter())
    if why:
        print("  why: " + ", ".join("step %d %s x%d" % (k[0], k[1], n)
                                    for k, n in sorted(why.items())))
    ev = sum((b.ev for b in full), Counter())
    print("SSPM: %d no answer, %d late answer, %d suspends aborted for it, %d errors"
          % (ev["sspm_noans"], ev["sspm_late"], ev["sspm_abort"], ev["sspm_err"]))
    busy = sum((b.busy for b in full), Counter())
    print("other: %d Oops/panic, %d service watchdog kills, refused for busy domains: %s"
          % (ev["oops"], ev["svc_wdt"],
             " ".join("%s x%d" % kv for kv in busy.most_common()) or "-"))
    ends = Counter(b.end[0] for b in boots if b.end)
    steps = Counter(b.end[1] for b in boots if b.end and b.end[0] == "reset")
    print("ends: " + ", ".join("%s %d" % kv for kv in ends.most_common()))
    for k, n in steps.most_common():
        print("  %3d  %s" % (n, k))
    # what woke the last suspend before each reset, against every wake
    before = Counter(b.susp[-1][1].get("r12") for b in full
                     if b.end and b.end[0] == "reset" and b.susp)
    wakes = Counter(s[1].get("r12") for s in ok)
    if before:
        print("last wake before a reset (r12): %s; all wakes: %s"
              % (pct(before), pct(wakes)))
    # rate per configuration (kernel build when the header has it, else params)
    print("\nresets in suspend per configuration:")
    rows = OrderedDict()
    for b in boots:
        if not b.full or not b.end or b.end[0] == "running" or b.end[0] == "unknown":
            continue
        r = rows.setdefault(b.config(), [0, 0, 0])
        r[0] += 1
        r[1] += b.entries
        r[2] += b.end[0] == "reset"
    for cfg, (n, e, r) in rows.items():
        print("  %3d boots %5d suspends %3d resets %9s  %s"
              % (n, e, r, "1 in %d" % (e // r) if r and e else "-", cfg.strip()))


def detail(boots, everything):
    print("\nboot                 build  awake s  susp  end")
    for b in boots:
        trouble = (b.end and b.end[0] not in ("awake", "running", "unknown")) or \
            b.ev["sspm_noans"] or b.ev["sspm_abort"] or b.ev["oops"]
        if not (everything or trouble):
            continue
        end = b.end or ("?", "")
        print("%s  %5s  %7s  %4s  %s: %s"
              % (b.when, "#" + b.build if b.build else "-",
                 "%.0f" % b.last_ts if b.full else "-",
                 b.entries if b.full else "-", end[0], end[1]))
        for extra in end[2:]:
            print("    " + extra)
        notes = ["%s %d" % kv for kv in b.ev.items() if kv[1]]
        if b.lost():
            notes.append("crumbs lost in %d of %d suspends" % (b.lost(), len(b.susp)))
        if notes:
            print("    events: " + ", ".join(notes))
        if b.full and end[0] not in ("awake", "running"):
            print("    last line%s: %s" % (" (in suspend)" if b.in_suspend else "",
                                         b.last_line[:150]))
            if b.last_spm:
                print("    last SPM line: " + b.last_spm[:200])
        if trouble or everything:
            for extra in cause(b):
                print("    " + extra)


def cause(b):
    """the next boot's word on how this one ended: the preloader's PMIC status
    (kernel #125+), decoded, and the watchdog reset pin's latch"""
    out = []
    pl = getattr(b, "next_pl", [])
    regs = dict(m.groups() for l in pl for m in [PL_REG.search(l)] if m)
    if "POFFSTS" in regs:
        v = int(regs["POFFSTS"], 16)
        names = [POFF[i] for i in range(len(POFF)) if v >> i & 1]
        out.append("PMIC power-off cause %s (%s)" % (regs["POFFSTS"], " ".join(names) or "none")
                   + "".join(", %s %s" % (k, regs[k]) for k in
                             ("PGSTATUS0", "PSOCSTATUS", "BUCK_OC_SDN_STATUS",
                              "THERMALSTATUS", "TOP_RST_STATUS") if k in regs))
    said = [l for l in pl if l.startswith("[pmic_check_rst]") or l.startswith("[RGU] rst from")]
    if said:
        out.append("preloader: " + "; ".join(said))
    pin = getattr(b, "next_pin", None)
    if pin:
        out.append("reset pin: TOP_RST_MISC %s, deglitch %s, %s" % (pin[0], pin[2], pin[3]))
    return out


def main():
    args = [a for a in sys.argv[1:] if a != "--all"]
    boots = read(args or DEFAULT)
    if not boots:
        sys.exit("no boots found in " + " ".join(args or DEFAULT))
    # the next boot's reset report belongs to this one
    for prev, nxt in zip(boots, boots[1:]):
        if nxt.ended:
            prev.report = nxt.ended
        prev.next_pl, prev.next_pin = nxt.pl, nxt.pin
    classify(boots)
    summary(boots)
    detail(boots, "--all" in sys.argv)
    # titan-sleeplog (2026-11-11 on) copies the preloader's verdict on every
    # reset from expdb into the ledger (UTC). WDT STA 0x2 is the SPM's watchdog,
    # 0x40000000 a software reset (reboot); a "Cold Reset" right after either
    # is LK power-cycling once more, which it does after every watchdog reset.
    pl = set()
    for path in (args or DEFAULT):
        if os.path.exists(path):
            pl.update(l.strip() for l in open(path, errors="replace") if l.startswith("preloader: "))
    if pl:
        kinds = Counter()
        for l in pl:
            m = re.search(r"\] poffsts (\S+) rst_misc \S+ (.*) wdt_sta (\S+)", l)
            if m:
                kinds["%s, POFFSTS %s, WDT STA %s" % (m.group(2), m.group(1), m.group(3))] += 1
        print("\npreloader verdicts in expdb (one per preloader run):")
        for k, n in kinds.most_common():
            print("  %3d  %s%s" % (n, k, "  <- the SPM's watchdog" if k.endswith("STA 0x2") else ""))
    # kernel #127+: the step marked in TOPRGU's NONRST_REG at a watchdog reset
    MARK = {1: "devices suspending", 2: "devices suspended", 3: "devices resuming",
            4: "resumed (awake)", 5: "in suspend_enter", 9: "ATF args set",
            10: "MCDI paused, asking the SSPM", 12: "SSPM mailbox rung",
            11: "SSPM no answer", 6: "SSPM suspended, setting the suspend up",
            13: "in PSCI: the SPM's sleep, its wake, ATF", 7: "back from PSCI",
            14: "SPM requests held, telling the SSPM", 8: "SSPM resumed, unpausing MCDI",
            15: "SPM watchdog off", 0: "awake since boot"}
    marks = set()
    for path in (args or DEFAULT):
        if os.path.exists(path):
            marks.update(l.strip() for l in open(path, errors="replace")
                         if l.startswith("preloader-mark: "))
    if marks:
        print("\nstep marked at each watchdog reset (kernel #127+):")
        for l in sorted(marks):
            m = re.search(r"(\[.*?\]) nonrst (0x[0-9a-fA-F]+)", l)
            v = int(m.group(2), 16)
            print("  %s  step %d (%s), %d suspends done"
                  % (m.group(1), v & 0xff, MARK.get(v & 0xff, "?"), v >> 8 & 0xffff))
    reps =[(b.when, getattr(b, "report")) for b in boots if getattr(b, "report", None)]
    if reps:
        print("\nreset reports (the next boot's PMIC/watchdog status, kernel #116+):")
        for when, r in reps:
            print("  %s  pon %s (%s) poff %s (%s) top rst %s wdt sta %s nonrst2 %s "
                  "stage %s last %s" % ((when,) + r[:6] + r[7:]))


if __name__ == "__main__":
    main()
