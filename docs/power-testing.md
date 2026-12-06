# Power testing (internal)

How sleep and battery drain are tested on the 6.12 port, what each tool
measures, and the traps that have cost runs. Local only: not in
`PUBLISHED_DOCS` (tools/publish.py), and links to it from published docs
become plain text. Results belong in [power.md](power.md) (published) once
they are measured; this file is the method.

## Which sleep ran

There are two sleep states, and a test means nothing until it says which
one ran.

| | s2idle | deep |
|---|---|---|
| What | CPUs idle, timekeeping stopped; no SPM firmware | the SPM firmware takes the SoC down (26 MHz off, DRAM self-refresh) |
| Kernel line | `PM: suspend entry (s2idle)` | `PM: suspend entry (deep)`, then `mt6771-spm: suspend 0: ...` |
| Current | ~120 mA, about awake idle with the screen off | 23 mA modem stopped, 39 mA modem on (2026-11-05, SCP asleep, A73 buck cut) |
| Needs | nothing | `mt6771_spm.deep=1` on the command line |

**Defaults since 2026-11-05:** `DEBIAN=1 tools/mainline/mkboot.sh` writes
`mem_sleep_default=deep mt6771_spm.deep=1 mt6771_spm.wake_mask=0xe87d5ef
mt6771_scp.sleep=1 mt6771_spm.pcm_flags1=0x300`;
`SLEEP=s2idle` gives the old s2idle default. Before that the default was
s2idle (from 2026-11-01, when deep still reset the phone), and
`titan-powerkey`'s "mem" got s2idle unless a test script switched it.
Check on the phone before every run:

```sh
cat /sys/power/mem_sleep                       # s2idle [deep]
tr ' ' '\n' < /proc/cmdline | grep -E 'mem_sleep|spm\.'
printf '%x\n' $(cat /sys/module/mt6771_spm/parameters/wake_mask)   # e87d5ef
```

`echo deep > /sys/power/mem_sleep` and writing `wake_mask` switch a running
boot (gone at reboot).

**Hang detection (kernel #10, flashed 2026-11-21 evening, verified by hash).** On 2026-11-21 the phone stopped
answering the power key with the screen off: the last suspend had resumed (breadcrumb "step 4
(resumed)"), the hardware watchdog never fired, and nothing was left to read (the journal is
volatile, and the long-press restart is a cold reset that empties pstore). Kernel #10
(`out/mainline/boot-6.12.118-hangdetect.img`, #9 plus `titanpocket.config`'s lockup options) panics
on a soft lockup, a hard lockup (the buddy detector: CPUs watch each other) or a task stuck 180 s in
uninterruptible wait, and `PANIC_TIMEOUT=5` reboots it: a warm reset, so ramoops' console (LK's
pstore area, on the command line) is in `/sys/fs/pstore` on the next boot. A hang in user space that
leaves no task blocked in the kernel still won't be caught.

## Reading the SPM line

Each deep suspend logs one line on resume (`mt6771-spm.c`). The fields
that decide a run:

- `slept N ms`: the SPM's own count. **`slept 0 ms` means the suspend was
  aborted at once,** whatever the kernel's `PM:` lines say.
- `r12`: what woke it, PCM R12 bits (`pcm_def_mt6771.h`). Seen so far:
  `0x40` bit 6 EINT (RTC alarm, keys through EINT), `0x100` bit 8 CCIF0
  (the modem: a call), `0x800` bit 11 SCP (the sensor hub, see below).
  The modem's other lines: CCIF1 18, MD2AP_PEER 23, MD1_WDT 25, CLDMA 26.
- `wake src`: the mask the suspend ran with. `0xe87ddef` is ATF's default
  (the driver's `wake_mask=0`); `0xe87d5ef` is that without bit 11.
- `debug`: how far the sleep ladder got (bits in [spm-firmware.md](spm-firmware.md)).
  `0x1910ff` and `0x1913ff`: the full deep path (26 MHz off). `0x11000`:
  stopped at the start, seen with every aborted suspend.
- `fail`, `pc`: non-zero means the firmware hit a timeout or a breadcrumb.
  Decode with `--annotate` (spm-firmware.md).

**The SCP trap (2026-11-05).** The sensor hub's SCP stays awake (its sleep
is off unless `mt6771_scp.sleep=1`, not proven) and raises
`R12_SCP_SPM_IRQ_B`. With ATF's mask that ends every deep suspend at once:
48 suspends in 3 minutes, each `slept 0 ms`, `debug 0x11000`, `r12 0x800`,
`titan-powerkey` logging "woken by something else, back to sleep" every
~4 s. Probably costlier than s2idle. `wake_mask=0xe87d5ef` drops only bit
11 (checked: CCIF0, CCIF1, MD2AP_PEER, MD1_WDT, CLDMA, EINT, the keypad
and CONN2AP all stay), and the next run slept 179 s.
The firmware explains the wakes ([scp-firmware.md](scp-firmware.md)):
every IPI the SCP sends first writes `SCP_TO_SPM_REG`, so each message to
the AP is an SPM wake; its sleep mode 2 (no-wakeup) silences it while the
AP is suspended.

## What blocks or distorts a run

- **The USB cable.** `titan-powerkey` does not suspend while any USB or
  mains supply is online (`plugged()`), and a direct suspend
  (`echo mem > /sys/power/state`, `rtcwake -m mem`) is refused with the
  cable in: `rtcwake: write error`, one failure in `suspend_stats/fail`.
  `deep-test.sh` sets the USB role to `none` first, which lets a deep sleep
  run with the cable in; that also changes what is measured. For drain
  numbers the phone must be unplugged.
- **No shell while asleep.** Unplugged, the USB network is gone, and with
  the screen off `titan-powerkey` switches the Wi-Fi and Bluetooth
  functions off (`TITAN_SLEEP_RADIOS=on` keeps them). Scripts write to
  `/root` and `sync`; read them after the screen is back on (Wi-Fi returns
  with it) or the cable is in again.
- **Wakelocks.** `cat /sys/power/wake_lock` must be empty (kernel #94 and
  later have `/sys/power/wake_lock`; before that nothing could hold the
  phone awake, the GPS's lock included). `titan-modem.service` takes the
  lock `titan-modem` while it runs unless `/var/lib/titan-modem/allow-sleep`
  exists (on the phone since 2026-11-04 18:56): without that file the phone
  never sleeps with the modem on. `titan-ims` holds one for a call and a
  short time after.
- **`sleep N` does not count suspended time** (it is monotonic). A script
  that should end after 20 minutes of wall time sets an RTC alarm
  (`rtcwake -m no -s 1200`) and checks `date +%s` after each wake;
  `titan-powerkey` sends the phone back to sleep after a wake that isn't
  the power key, but the script gets to run first.
- **Logs.** The journal is volatile (`journald.conf.d/titan.conf`), so a
  reboot loses it, and the kernel ring buffer wraps within hours (the
  Wi-Fi driver is chatty: 1283 lines covered the last ~10 h on one run).
  `titan-sleeplog` keeps the kernel lines on disk:
  `/var/log/titan-sleep.log`. `dmesg -w` stamped as it reads (calltest.sh)
  gives wall times; kernel timestamps do not advance in suspend, so a
  `PM: suspend entry`/`exit` pair 0.5 s apart can bracket three minutes.
- **The gauge's resolution.** See below: a short sleep cannot be measured
  from the counter.
- **Never `pkill -f` over ssh.** The pattern is in the ssh shell's own
  command line and kills it (twice on 2026-11-03, again 2026-11-05). Kill
  by PID (`pgrep -x dmesg`, `pgrep -f '^/bin/sh /root/x.sh'`).
- **Jobs that need the cable.** A flash started from the Mac waits for
  fastboot; if the cable comes out first it hangs, and would reboot or
  flash when it returns. Stop it (`TaskStop` / kill) before anything else.

## Measuring current

- **Coulomb counter.** The OZ8806 keeps counting while the SoC sleeps.
  Its raw CAR register (I2C 0x2f, reg 0x14, word, signed) is 0.5 mAh a
  count with the 10 mOhm sense resistor (`power612.sh`'s `car()`; retry,
  the first read after a resume can fail). `charge_now` in sysfs is in
  1 mAh steps. Over 20 minutes one CAR count is ±1.5 mA; over 3 minutes
  it is ±10 mA, useless for a sleep figure.
- **`current_now`** is sampled only while awake: it cross-checks awake
  idle and says nothing about the sleep.
- **`/var/log/titan-charge/YYYY-MM.csv`** (titan-charge): a tick a minute
  while awake plus `plug`/`unplug` events, with `charge_mAh`. Good for
  bounds. Example, 2026-11-05: 3723 -> 3714 mAh over 289 s (unplug to
  plug) held ~62 s awake with the screen on, a 179 s deep sleep and a 47 s
  call; the awake parts account for the 9 mAh, so the sleep's share is not
  resolvable.
- **Separating awake from asleep.** Count the suspends and add the SPM's
  `slept` times against the wall time: the asleep fraction. A sleep current
  from a mixed run needs the awake current known; prefer runs long enough
  that sleep dominates, and report the wake count with the figure.

## Tools

| Tool | What it measures |
|---|---|
| `tools/mainline/test/power612.sh` | one timed suspend (RTC wake) and awake idle around it, from CAR; `DEEP=1`, `WAKE_MASK=`, `RADIOS=off\|down`; decodes the SPM line; backlight off. Drives the suspend itself, not titan-powerkey |
| `tools/mainline/test/deep-test.sh`, `deep-usb.sh` | one deep suspend with USB role `none` (works with the cable in); USB PHY registers around it |
| `tools/power/sleepcost.sh` | everyday standby: waits for the cable to come out, screen off, titan-powerkey sleeping; ends after SECONDS of wall time through titan-powerkey's RTC alarm (`/run/titan-wake-at`, shared with titan-ims); CAR, asleep fraction, wake sources, debug words. `SLEEP=` deep or s2idle; `CYCLE=300` wakes every 300 s and logs each wake's SPM record and CAR at once (synced), so a reset still leaves the cycles before it |
| `tools/power/sleepcost-nomodem.sh`, `-modemonly.sh` (`RADIO=on`), `-net.sh` (`VOICE=`, `CELL=`) | sleepcost.sh with the modem stopped, running without VoLTE or data (radio off, or registered), or with VoLTE and data set; `PRE=`/`POST=` commands around the run |
| `tools/power/alloff.sh off\|on` | every board chip down for a run, and back: camera module out, touchscreen unbound (its supply off), touchpad unbound and GPIO 158 low, NFC unbound and GPIO 19 low, keypad scanning unbound, microSD controller unbound. Never hold the AW9523 (keyboard) in reset: it never answered on I2C again and unbinding its controller hung (2026-11-05) |
| `tools/power/cellpower.py` | the modem's cost while held awake, stage by stage (radio off, registered, VoLTE, data): CAR, interrupts, wake-ups per process |
| `tools/power/calltest.sh` | an event recorder for a call to a sleeping phone: suspend/SPM/CLDMA/assert kernel lines and titan-ims/call-watch/powerkey events, wall-clock stamped, identities masked; 20 min |
| `tools/power/drainlog.sh` | charge, current, voltage every 5 s while awake |
| `tools/power/sleepcrash.py` | how each boot ended (reset in suspend at which breadcrumb step, power lost, Oops, reboot) and the SPM/SSPM trouble per boot, from titan-sleeplog's files; reset rate per configuration; see "Resets during a run" |
| `tools/power/longsleep.py` | timed sleeps in sets (modem on or off, extra `pcm_flags` bits) until so many sleeps of a minute or more have ended; goes on after a reset and counts it; see "The fatal sleeps are the long ones" |
| `tools/power/sleepstats.sh` | suspend cycles, wake sources, sleep lengths since a time, from `journalctl -k` (current boot only: the journal is volatile) |
| `tools/power/sleepfloor.py`, `sleeptest.py` | the 4.14 sleep-floor and sleep tests (11.9 mA on 4.14) |
| `tools/power/goldcheck.py`, `rails.py` | the phone's clock, PLL, DCM and MT6358 registers against the vendor's suspend golden settings; every rail decoded from PMIC dumps (power-rails.md) |
| `tools/power/pllctl.py`, `pll-ab.sh` | the PLL sleep-control hand-over and unused PLLs at run time; deep-sleep current by `mt6771_spm.pll_sleep` level (`ARMS=`, default the kernel's level 2 alone; modem on unless `MODEM=off`) |
| `tools/power/modemwake.sh` | a timed standby run with no wake of its own (sleepcost.sh without `CYCLE`) and tcpdump alongside: each wake's R12 and the packets after it, by interface, direction, protocol and port, no addresses |
| `titan-wakelog` (service, `userspace/titan-wakelog`) | the same, all the time, in everyday use: one line per wake in `/var/log/titan-wakelog/DATE.log` (sleep length, R12 by name, wakeup sources that counted, screen, cable, charge, packets until the next suspend or 15 s) and an hourly line with the current while unplugged; from 2026-11-16 each wake also has `modem:`, what the modem sent while the phone slept (titan_modem's debugfs `rx`: packets per CCCI channel by the vendor's names, AT lines by name only, so no cell IDs or identities); `titan-wakelog summary [DATE]` tallies the screen-off wakes. Never publish the logs |
| `tools/power/wlan-rx-count.py`, `connlog.py` | what reaches the Wi-Fi while idle; connection log during use |
| `tools/mainline/test/idlepower.sh` | awake idle with and without the power-down idle states |
| `tools/power/screenpower.sh` | awake current by phase, the phone held by a wakelock: the screen on and still (`on`), with SODI (`sodi`), the screen off as a short power press does it through titan-powerkey's FIFO (`off`), with SODI or SODI3 (`offsodi`, `offsodi3`); per phase `current_now` mean/min/max, CAR, GPU active time, the DISP/MFG domains, UNIVPLL and the USB controller halfway, the SODI/SODI3 counters' change. Sets the screen timeout to 0 for the run (restored after) and restarts titan-powerkey if its FIFO is stale. Start unlocked on Home: the lock screen animates |
| `tools/mainline/test/dpms612.sh` | the display pipeline off and on while awake (fbdev blank, desktop stopped): commit times, display interrupts, DISP domain and clocks, kernel errors over `CYCLES`; with `POWER_S` and the cable out, CAR with the pipeline running at backlight 0 against it off |

## The call-wake test

What the user does, from their own phone (outward facing: ask first, and
only with the user's go-ahead):

1. Phone unplugged, screen off with one power press, VoLTE registered
   (`journalctl -u titan-ims` shows `REGISTERED`, no `failed` since).
2. Wait 2 minutes, call. Answer, talk a few seconds, hang up.
3. Report: rang or not, both sides heard, screen on by itself. No ring
   after ~30 s: one power press.

Before it: `calltest.sh` running, wakelocks empty (`allow-sleep` present), `mem_sleep` and
`wake_mask` as above, the modem's `power/wakeup` `enabled`
(`/sys/devices/platform/soc/10209000.modem/power/wakeup`). After it, from
`/root/calltest.log`: a pass is a deep suspend with `slept` > 0 and a
full-path `debug`, `r12 0x100` (CCIF0) for the call, `CLDMA set up again
after deep sleep` (the driver's restore, `cldma_restore()`), `call N:
incoming` and `screen on` within a second of the resume, audio packets
both ways with 0 bad.

Runs on 2026-11-05 (kernel #104):

| Run | Sleep | Result |
|---|---|---|
| 1 | s2idle (the old default), 736 s | rang 0.35 s after the wake; answered, both ways, 235/66 packets, 0 bad |
| 2 | deep, ATF's wake mask | rang, both ways, but no sleep: 48 suspends aborted by the SCP (`slept 0 ms`) |
| 3 | deep, `wake_mask=0xe87d5ef` | **slept 179 s** (`debug 0x1913ff`), woken by CCIF0 (`r12 0x100`), CLDMA restored, rang within 0.5 s, 31 s call, 1578/709 packets, 0 bad |

Before the CLDMA restore (2026-11-04), the modem asserted a minute or more
after a deep sleep (`errc_chm_main.c:8825`): the SPM's deep sleep resets
CLDMA's PDN registers (`UL_START` 0, transmit interrupts masked), so
nothing could be sent.

## Resets during a run

Since kernel #105 the SPM driver writes how far each suspend got into the
MT6358 RTC's `RTC_SPAR0` bits 8-15 (low nibble the step, high nibble the
suspends completed, mod 16) and logs the last boot's at probe:

```
mt6771-spm ...: last boot's suspend breadcrumb: step 6 (SSPM suspended: in the SPM's sleep or its wake), 9 completed (mod 16)
```

| Step | Where |
|---|---|
| 1 | devices suspending (PM notifier) |
| 2 | devices suspended (the SPM's `suspend_noirq`), CPUs going off |
| 5 | in `suspend_enter`, the other CPUs off |
| 9 | ATF's arguments set (wake mask, PCM watchdog), pausing MCDI |
| 10 | MCDI paused, the SSPM asked to suspend |
| 12 | the SSPM command written, its mailbox about to be rung (before the doorbell since #123) |
| 11 | the SSPM did not answer: suspend refused (devices resume) |
| 6 | the SSPM suspended: in the SPM's sleep or its wake |
| 7 | back from ATF: the SPM woke us |
| 8 | the SSPM told of the resume |
| 3 | devices resuming (`resume_noirq`) |
| 4 | resumed |

Steps 5 to 10 are written straight through the PMIC wrapper's WACS2
channel (one CPU left, interrupts off, nobody else on the wrapper); the
others through its regmap. After a reset also read `NONRST2`
(`busybox devmem 0x10007024`: 0x40002000 for these resets, 0x48002000 after
an orderly reboot). What doesn't survive a reset: pstore (even with the
watchdog's DDR reserve bit), the SPM's spare registers, the PMIC's non-RTC
registers. Writing `RTC_SPAR0` takes `RTC_WRTGR` (0x5c2) = 1 and waiting for
`RTC_BBPU` (0x588) bit 6 to clear; keep bit 7. Over WACS2 only a read
waits for `WFVLDCLR`; a write goes back to idle (upstream `pwrap_write16`).
Kernel #120's `wacs2()` waited after writes too, so every atomic step timed
out (`crumbs lost 0x17e0`, `held 2` on all 28 suspends it logged) and never
reached the RTC: a reset under #120 shows step 2 whatever call it died in.
Fixed in the driver 2026-11-09: kernel #121, flashed the same day.
On #121 (two deep sleeps, 5 s and 241 s) steps 5, 9, 10 and 8 reach the
RTC, but 12, 6 and 7 still don't (`crumbs lost 0x10c0`, `held 10`): from
the SSPM's mailbox being rung until it is told of the resume, a breadcrumb
write doesn't commit. The readback just after step 6 worked, so the
wrapper still takes reads then. Kernel #122 logs why each step failed
(`mt6771-spm: crumbs:` after the suspend line, only when one did): on an
832 s sleep, `5 ok/15, 9 ok/16, 10 ok/14, 12 RTC busy/10000 (0x41), 6 RTC
busy/10000 (0x41), 7 RTC busy/10000 (0x41), 8 ok/17`. The wrapper takes
the `SPAR0` write and the `WRTGR` trigger, but the RTC's commit (`RTC_BBPU`
bit 6, `CBUSY`) doesn't finish in 10000 polls, where it normally takes
14-17: from the moment the SSPM is asked to suspend until it is told of
the resume, RTC writes stall. The SSPM's SUSPEND gates the RTC's clocks
until its RESUME ([sspm-firmware.md](sspm-firmware.md)), so since kernel #123
step 12 is written before the doorbell and lands; 6 and 7 still can't. **So up to #122 step 10 covers
everything from asking the SSPM, through the whole sleep, to the wake**
(from #123, step 12),
and older kernels were very likely the same: the step-10 resets below are
not placed at the SSPM call (no boot ever logged an SSPM `no answer`).

**Tracking them.** `titan-sleeplog` keeps the kernel lines, and since
2026-11-09 also appends each boot's header (with the build number) and the
driver's two "last boot" lines to `/var/log/titan-boots.log`, which is
never rotated. `tools/power/sleepcrash.py` reads both and pairs each
boot's log with the next boot's breadcrumb and reset report. On the
image-based system (2026-11-29) that ledger comes from its own unit,
`titan-bootlog.service` (`titan-sleeplog boot`: the record only, a
oneshot, on by default in the image); the header also names the booted
image (`image=NAME`, which sleepcrash keeps apart from the kernel's
configuration), and `/var` is the state partition's, so the ledger
outlives image changes. The full sleep log stays a debug tool, off. The
image left both out from 2026-11-21 to 11-29, so those eight days have no
ledger; the preloader's records still in expdb for them show no reset by
the SPM's watchdog (STA 0x2) and no `preloader-mark` line:

```
ssh root@172.16.42.1 python3 - < tools/power/sleepcrash.py          # resets and trouble
ssh root@172.16.42.1 python3 - --all < tools/power/sleepcrash.py    # every boot
```

It prints the counts (suspends, aborted sleeps, SPM `fail`/`pc` set, lost
breadcrumbs, SSPM no-answer/late/aborted, Oopses), the ends by kind and
step, the reset rate per configuration, then each boot that ended badly
with its last log line and last SPM line. It flags a boot whose suspend
count doesn't match the RTC's (lines missing) and a reset in a boot whose
breadcrumb writes were failing (the step is then too early).

History on 2026-11-09 (132 boots since 2026-11-02, 79 of them before the
breadcrumbs): 30 resets in suspend, 27 of them at step 10 (from the SSPM
call through the sleep to the wake, see above), one each at steps 1, 2 and 5; with today's
boot parameters 28 resets in 2912 suspends (1 in 104). No `SSPM ... no
answer` line in any boot, and no SPM `fail` or `pc` set. The last wake
before a reset was CCIF0 (`r12 0x100`) 86 % of the time, against 77 % of
all wakes: not a lead. Two more boots ended awake with `NONRST2`'s last
stage 0 (power lost, or a long power-key press); `POFFSTS` read 0 in all
four reset reports so far.

**Experiment: the A73 buck kept on in sleep (from 2026-11-09 22:28).**
If the resets are a rail failing as it goes to its sleep level or comes
back, the big buck's cut (`pcm_flags1=0x300`: off at entry, on at the
wake) is the first suspect. Kernel #122 runs with
`mt6771_spm.pcm_flags1=0` (`out/mainline/boot-6.12-122-buckon.img`, only
that parameter changed) for about a day of normal use; sleepcrash.py's
per-configuration table gives its reset rate against 1 in 104. At ~1000
suspends a day, 0x300 would expect about 10 resets, so none would be
clear. It costs sleep current (the buck's cut was part of 35 -> 23 mA).
Result (2026-11-10): 4 resets in 33 suspends with the buck kept on,
against 1 in 104 with it cut. The cut is not the cause, and kernels from #123 keep
`0x300`. A small sample, but the wrong way round for a rail that fails as
it is switched.

**Against the vendor's software (2026-11-11, offline).** The stock 4.14
system sleeps through the same SPM and SSPM firmware without resetting, so
what differs is ours. Compared, from the vendor kernel's source
(`spm_v4/mtk_spm_sleep.c`), the ATF and preloader images
(`Firmware/tee-verified.img`, `Firmware/preloader_*.bin`, disassembled
with capstone; listings stay in `out/atf/`, `out/preloader/`) and the
register captures of both kernels (`out/mainline/captures/`):

- **The SPM's watchdog (PCM WDT).** ATF arms it as the vendor's does: the
  `SPM_ARGS_PCM_WDT` call writes its third argument into `PCM_TIMER_VAL`
  when it isn't 0 and sets the watchdog 30 s past the timer; the suspend
  call then writes the real timer value and sets the watchdog again. With
  our timer (the maximum, 36.4 h less 30 s) it can't fire in a sleep. Same
  call, same order as 4.14.
- **The SoC watchdog** is stopped across suspend (`mtk_wdt_suspend`, also
  when only the kernel pings it). `WDT_REQ_MODE` (0x3f0012) and the reset
  deglitch registers read the same on both kernels.
- **Thermal.** The mainline `auxadc_thermal` resets the controller at
  probe and sets no hardware over-temperature reset.
- **The MT6358's regulators.** The CPU, core, modem and SRAM rails'
  enable, sleep-voltage and low-power registers read the same on 4.14 and
  6.12 (apart from what `mt6358_lp[]` and the SSPM set, above).
- **The MT6358's reset input: different.** `TOP_RST_MISC` (0x14c) reads
  **0x0221 on 4.14 and 0x1005 on 6.12**. Bit 5 is `RG_WDTRSTB_DEB`, the
  deglitch on the pin through which the SoC's watchdog resets the PMIC
  (`WDTRSTB`, enabled by bit 0). The preloader sets it at every boot
  (`pmic_wdt_set`: SET 0x20, CLR 0x02, SET 0x01). Mainline's
  `mtk-pmic-keys` then clears it: its MT6358 table uses the MT6397's
  layout for the long-press reset bits (enable bits 6 and 5, time bits
  9:8), where the MT6358 has the MT6331's (enable bits 9 and 8, time bits
  13:12; vendor `upmu_hw.h`), and with no long-press mode in the device
  tree it clears all of them. So every 6.12 boot up to #124 ran with the
  PMIC's watchdog-reset input not deglitched, which the stock system never
  does. In the same captures bit 2, `WDTRSTB_STATUS` (the PMIC has seen
  the pin low), is set on 6.12 and clear on 4.14; neither the preloader
  nor the vendor kernel writes its clear bit.

The deglitch is fixed in kernel #126 (below), but it was not the cause.

**The cause: the SPM's watchdog (2026-11-11).** The preloader logs the
PMIC's power-off cause and the watchdog's status at every boot and then
clears them, which is why our kernel always read `POFFSTS` 0. LK saves the
preloader's log to the `expdb` partition (`strings
/dev/disk/by-partlabel/expdb`; times are the RTC's, UTC). It held a record
for each of that day's 7 sleep resets, all the same:

```
POFFSTS 0x400   [pmic_check_rst] AP Watchdog   TOP_RST_MISC 0x1004   [RGU] STA 0x2
```

`STA` bit 1 is `MTK_WDT_STATUS_SPM_RST` (vendor `mtk_wdt.h`): the SPM asked
the SoC's watchdog for the reset, and the watchdog pulled the PMIC's reset
pin (`POFFSTS` bit 10, the latched pin in `TOP_RST_MISC` bit 2). Two to
three seconds later each record is followed by a second one, `POFFSTS
0x20` "Cold Reset" with `STA` 0: after every watchdog reset LK power-cycles
the phone once more (it does the same after a plain `reboot`, measured
with #126). That second reset is why `NONRST2`'s last stage reads 0 after
these resets: it was never a sign of a power failure.

The SPM resets through its PCM watchdog. ATF's `SPM_ARGS_PCM_WDT` (cmd 8)
writes its argument into `PCM_TIMER_VAL` and arms the watchdog at that
value plus 30 s (`PCM_WDT_VAL`, `PCM_CON1` bit 8); the suspend call
(`SPM_SUSPEND_ARGS`) writes the sleep timer and arms it again. We, like
MediaTek's kernel, passed 30, so from that call until the suspend call the
watchdog stood at about 30 s, and every reset whose breadcrumb we have
falls after it (steps 10 and 12: the SSPM call, the sleep, the wake). How
the counter it compares against runs between suspends is not known, so
this is the leading explanation, not a proven one.

**Kernel #126** (`out/mainline/boot-6.12-126.img`, built and flashed
2026-11-11, same command line as #124):

- `mt6771_spm.pcm_wdt_timer` (default `PCM_TIMER_MAX`, 0xfff0ffff, ATF's
  clamp): the value passed to `SPM_ARGS_PCM_WDT`. The watchdog stands at the
  same 36.4 h limit as the sleep timer from the start. Writable at run
  time; 30 restores the vendor's value for an A/B run.
- `mtk-pmic-keys` uses the MT6358's bit layout, so the deglitch stays on
  (`TOP_RST_MISC` reads 0x0025 on #126, against 0x1005 before).
- `mt6771-spm` logs at boot `last boot's PMIC reset pin: ...` (and clears
  the pin's latch) and `last boot's end, preloader: ...`: the current
  preloader run's lines, from the buffer LK passes in `/chosen` `log_store`
  (SRAM header at 0x11df00). After a watchdog reset these show LK's
  second, cold reset; the first record is in `expdb`.
- `titan-sleeplog` (installed on the phone the same day) copies one
  `preloader:` line per preloader run from `expdb` into
  `/var/log/titan-boots.log` at each boot, and `sleepcrash.py` counts them
  by verdict, marking the SPM watchdog's.

Rates before #126, from `sleepcrash.py`: #123 1 in 44 suspends, #124 1 in
96 (all with `pcm_flags1=0x300`).

**#126 did not stop them** (2026-11-12): one more reset, again `STA 0x2`,
after 14 suspends, with `pcm_wdt_timer` at the maximum. The SPM firmware
explains it (`tools/spm/spmfw.py --annotate`, the resume at `b23`): at
every wake from a suspend it writes `PCM_WDT_VAL = 0xf0000` (30 s) itself,
kicks the watchdog and raises the interrupt to the CPU. `PCM_WDT_VAL` reads
0x000f0000 awake, whatever ATF set for the sleep. So the watchdog is the
firmware's guard on the wake: the kernel has 30 s to come back and switch
it off (`SPM_ARGS_PCM_WDT` 0). The resets are **wakes that hang**, turned
into resets 30 s later; the watchdog is the messenger. The fatal sleeps
were not short: from the logs, the reset came about 100 to 1600 s after
the last suspend entry (estimated from each boot's summed sleep times).

What LK keeps of such a reset, all in `expdb`: the preloader's log, and
the kernel's last console (ramoops, which survives the watchdog reset but
not LK's cold reset after it). The console ends at `printk: Suspending
console(s)`, so it doesn't show the wake.

**Kernel #127** (`out/mainline/boot-6.12-127.img`, built 2026-11-12): the
breadcrumb steps also go to TOPRGU's `NONRST_REG` (0x10007020; `spm_mark()`:
0x5c, the suspends completed, the step). It is a plain register write, so
it works where the RTC can't, and the preloader prints `[RGU] NONRST_REG:`
before it overwrites it. New steps around the sleep: 13 into PSCI, 7 back,
14 SPM requests held, 8 SSPM told, 15 the SPM's watchdog off. Steps 6 and
7 no longer try the RTC (they never landed and each cost 10000 polls,
awake). `titan-sleeplog` copies the value as a `preloader-mark:` line and
`sleepcrash.py` names the step. A reset at 13 is in the SPM's wake, ATF or
the CPU's power-up; 7, 14 or 8 is our own code after the return.

**The first marked reset (2026-11-12, #127, after 3 suspends): step 13.**
The kernel never came back from PSCI. LK's crash dump of the same reset
(it writes one to the start of `expdb` after every watchdog reset; the
preloader log lists the sections and their offsets, `kedump add: ...`)
adds:

- `SYS_LAST_SPM_DATA`: the SPM's latched registers. The firmware's PC is
  `b79`, the awake loop of its common scenario, with all resources awake
  (`0xf9088098`): the SPM had finished its wake.
- `SYS_ATF_RAW_LOG`: ATF's log ends with CPU 1 powered off for the
  suspend. A good cycle goes on with `spm_wake_reason=...` after the wake;
  here nothing follows. CPU 0 never ran ATF's resume.
- `SYS_LAST_CPU_BUS`: the last-PC latch isn't valid (DFD), no bus timeout.
- The preloader's `latch VPROC...` lines, the rails' settings at the
  reset: at all five hung wakes with a valid latch the CPU 0 cluster's
  rail (VPROC12) was at **1.00 V**, its SRAM rail at 1.10 V: the top
  operating point. An ordinary reboot showed 0.82 V.

So the SPM wakes, brings the CPU rails back from their sleep state and
restarts CPU 0, and CPU 0 doesn't start. Our kernel does its own CPU DVFS
and went to sleep at whatever the governor had, usually the top point
after the suspend's own work; MediaTek's leaves DVFS to the SSPM, which
stops it for the suspend. The fatal sleeps were the long ones, where the
rails really drop. The reading that fits: CPU 0 is restarted at ~2 GHz
before its rail is back at 1.0 V. Not proven; the latch may just show
where the governor usually is.

**Kernel #128** (`out/mainline/boot-6.12-128.img`, built 2026-11-12,
flashed the same day): `mediatek-cpufreq` sleeps at a fixed point
(`cpufreq_generic_suspend`; the fastest OPP at or below
`mediatek_cpufreq.suspend_microvolt`, default 800000, the rails' power-on
voltage; 0 restores the old behaviour), and the suspend line ends with
`cpu0 N kHz`, the frequency slept at. The test is the reset rate, and the
latch at any further reset.

**#128's result (2026-11-12): no change.** 4 resets in 525 suspends (1 in
131; #124 had 1 in 96), all marked step 13. Every suspend slept at
`cpu0 1417000 kHz`, and the latch at three of the four resets read
VPROC11 and VPROC12 0.80 V, VSRAM_PROC 0.90 V (the fourth latch read all
zeros). So the CPU was not restarted at its top point: that reading is
out.

**The fatal sleeps are the long ones.** For each sleep reset on #124 to
#128 (15 of them), the time from the last logged suspend entry to the
preloader's reset time was 85 to 2190 s, 30 s of it the watchdog; the
ordinary sleep there is short (1353 sleeps: median 6.9 s, 90 % under
62 s, because the modem wakes the phone every few seconds, `r12 0x100`,
CCIF0). Sleeps under a minute: about 1210, none fatal. Sleeps over a
minute: about 140, of which 14 or 15 were fatal, about 1 in 10. The last
entry is estimated (boot time, awake time and summed sleep times; the
log's last lines before a reset may not reach the disk), so each figure
can be one cycle short. ATF's log of the latest one agrees: its last
line, CPU 1 off, is about 75 s before the reset. The per-suspend rate
therefore mostly counts how often the phone sleeps long.

Checked against the vendor's PMIC capture: the static settings of
VPROC11/12 and VSRAM_PROC11/12 (`CON0`, `CFG0`, `OP_EN`, `OP_CFG`) are
the same. One difference in the sleep path that is not shown to matter:
MediaTek's kernel unmasks the SPM's interrupt (SPI 187) and runs the
system CIRQ over the sleep (`spm_v4/mtk_spm_sleep.c`); ours takes
neither. Only the PMIC's interrupt is a wake interrupt at the GIC.

**The timed test (2026-11-12 evening, #128, `tools/power/longsleep.py`).**
Unplugged, screen off, sleeps ended by an RTC alarm after 2 min, in four
sets of 30 sleeps of a minute or more; `0x200` is `DIS_VPROC_VSRAM_DVS`
(`pcm_flags` bit 9: the CPU rails keep their voltage, the big buck stays
on):

| Set | Sleeps | Asleep | 60 s or more, survived | Resets |
|---|---|---|---|---|
| modem off | 30 | 58 min | 29 | 1 |
| modem off, `0x200` | 30 | 60 min | 30 | 0 |
| modem on | 106 | 69 min | 28 | 2 |
| modem on, `0x200` | 63 | 63 min | 29 | 1 |

All four resets are the same hung wake: the preloader's "AP Watchdog",
step 13 marked, rails latched at the sleep point (VPROC 0.80 V, VSRAM_PROC
0.90 V). From the sleep's entry to the reset: 149 s, 149 s, 125 s, 116 s,
so the wakes that hung came 119 s (twice: the alarm itself), 95 s and 86 s
into the sleep. With the modem on it wakes the phone every ~10 s, and the
112 sleeps under a minute in those two sets all survived.

What it settles:

- **The modem is not needed.** One reset came with the modem stopped,
  where the only wake is the RTC alarm through the PMIC's interrupt, which
  worked the other 59 times. 1 in 60 without the modem against 3 in 60
  with it is too few to say the modem makes it more likely.
- **The CPU sleep voltages are not needed.** One reset came with
  `DIS_VPROC_VSRAM_DVS` set (1 in 60 against 3 in 60: again too few to say
  it helps).
- **The rate**: 4 in 120 sleeps of 2 min, 1 in 30, or about one per hour
  asleep. The ledger's 1 in 10 was for longer sleeps, so the chance may go
  with the time asleep; nothing under 55 s asleep has died in either
  count.

Two more resets followed in ordinary sleep that night (00:39 and 02:38
EST, both step 13), then 118 suspends over 7.8 h without one, a 578 s
sleep among them.

So: the SPM finishes its wake, CPU 0 doesn't start, only after about a
minute or more asleep, with or without the modem and whatever the CPU
rails do. What is left is what the rest of the firmware's ladder turns off
(CPU top, infra, DDR PHY, bus clock, SYSRAM and SSPM SRAM retention) and
what the SSPM does to the PMIC (VSRAM_OTHERS at 0.60 V, VS1 low power).
Next: the same test with all of those kept up by `pcm_flags`, 120 sleeps
(4 h, to tell 1 in 30 from none), then halve.

**Which flags can be tested (2026-11-13).** One 12 s sleep per flag, the
USB gadget unbound for it (`mtu3` refuses to suspend with a host on the
cable: "ip sleep failed", -16). `DIS_INFRA_PDN`, `DIS_DDRPHY_PDN`,
`DIS_BUS_CLOCK_OFF`, `DIS_SYSRAM_SLEEP`, `DIS_SSPM_SRAM_SLEEP`, all five
together (`0x30046`) and with `DIS_VPROC_VSRAM_DVS` (`0x30246`) sleep and
wake; only `DIS_SSPM_SRAM_SLEEP` shows in the SPM line (`debug 0x913ff`:
bit 20, the SSPM's SRAM slept, clear). **`DIS_CPU_PDN` hangs the wake,
every record the same as the resets we are hunting**: AP Watchdog, step
13, the SPM in its awake loop (`b79`), ATF's log ending with CPU 1 powered
off. That is expected of the flag (ATF has CPU 0 wait in WFI for a reset
that the firmware then never gives), and it shows what the records of a
hung wake cannot tell apart: a CPU 0 that failed to start, and a CPU 0
that was never reset at all.

The test now installed: `on:0x30246:120:21600`, the modem on, everything
but the CPU top kept up, until 120 sleeps of a minute or more.

## Privacy

Test output reaches the transcript. Mask before printing: runs of 7+
digits, `sip:`/`tel:` URIs, IPv4 and IPv6 addresses (the `mask()` in
calltest.sh). Never print raw AT unsolicited reports, SIP bodies, or
ModemManager at debug level: they carry the IMSI, IMEI, number and cell.

## Open

- **Check the path before trusting a drain figure** (2026-11-15): a night
  at `debug 0x191300` (DRAM self-refresh only) drew 48.8 mA with nothing
  else wrong in the logs. The modem's uplink ring had jammed
  (`/sys/kernel/debug/titan-modem/cldma`: `tx in flight 128`) and the modem
  held its clock request. `sleepcost.sh` prints the debug words; a run that
  is not all `0x1913ff`/`0x1910ff` measures something else
  (power-rails.md, "Findings").
- Deep sleep with the modem registered and VoLTE up: 39.0 mA (power.md,
  "Measured"), 28.5 mA since #151 (one run, power.md "SODI"). Next: the split (radio off, registered, data on its own) and
  the packets on `ccmni0` during a run.
- One call is not 20 of 20: repeat, and a text, and a call after a long
  sleep (an hour) when the TCP connection to the P-CSCF may have expired.
- **Screen-off awake time (2026-11-19).** One hour on battery, screen
  off, drew 61.6 mA while the phone was asleep only 27 % of it; the
  sleeps' median was 4.4 s, nearly all ended by the modem (`CCIF0`) with
  HTTPS traffic in the wake. Deep sleep itself is 28.5 mA, so the wakes,
  not the sleep, are what to cut. Two changes went to the phone, neither
  measured yet: titan-powerkey waits 1 s instead of 3 s for a key press
  after a wake that did not come through the PMIC or keypad
  (`/sys/power/pm_wakeup_irq`), and rechecks a held userspace wakelock
  every 2 s instead of 30 s; titan-wakelog names the process that owns
  each TCP/UDP packet's local socket (`[NAME]`). Suspects for
  the traffic: a chat client, which pings its gateway every 10 s while awake,
  and musegadget, whose connection dies of a keepalive timeout and is then
  retried every 80 s (DNS, TLS, a 20 s handshake timeout). Built, not
  yet on the phone: with the screen off titan-powerkey keeps both frozen
  (`systemctl freeze`) and thaws them for 30 s every 5 min, an RTC alarm
  waking the phone for each turn. The emergency number reports
  (`+CEN1`/`+CEN2`, 70 at screen-off wakes that day) go off with the
  screen too (`AT+CEN=0`); titan-ims reads the list with `AT+CEN?` instead
  (modem.md, "Emergency calls").
- **The first two changes, measured (2026-11-19, 18:38-19:09, in a pocket,
  screen off, on battery; titan-wakelog's lines, gauge in 1 mAh steps):
  40.2 mA ±1.9, asleep 87 % of the time, 73 wakes an hour** (against
  61.6 mA and 27 % asleep before; that hour had other traffic too, so the
  comparison is rough). What wakes it now, by the process tags: each
  5-minute turn's RTC alarm, then the apps' reconnects in it (one turn had
  117 packets in for the chat client), and after every wake titan-ims's
  keepalive (an ESP exchange on the IMS PDN: its 30 s ping is wall-clock
  timed, so it is always due after a sleep, and the answer is another
  modem wake). Next: time that keepalive on time awake (or lengthen it),
  and see whether the apps can keep their connection across a turn.
- **Three hours the same way (2026-11-19, 19:15-22:15, pocket, screen off,
  on battery; titan-wakelog's gauge readings): 43.1 mA (44.8, 43.1, 42.6
  by the hour), asleep 85 %, 90 wakes an hour.** By cause, of 270 wakes:
  57 packets on the chat client's sockets while it was frozen (its servers
  ping every 5 minutes, at :x2:17, :x7:16, ..., usually with a second
  packet 8-10 s later; the kernel answers for the frozen app), 43 RTC
  alarms for the turns, 45 titan-ims keepalives (ESP), 98 modem wakes
  with nothing visible or AT traffic only (mostly the modem's follow-ups
  1-10 s after one of the others), 20 other packets (musegadget among
  them), 7 keypad presses in the pocket. The chat client's socket
  also gave up on its pongs (30 s) after every freeze, so it reconnected at
  each turn anyway.
- **Both fixed (2026-11-19, 23:05; not yet measured):** the chat client's
  daemon closes its sockets on SIGUSR1 and reconnects on SIGUSR2;
  titan-powerkey sends them 1.5 s before each freeze and after each thaw
  (on the phone: the two sockets close, and are back 1 s after the resume;
  an idle HTTPS connection of its HTTP client stays open until the server
  closes it). titan-ims's keepalive (the AT ping and CRLF on the SIP
  connection) now runs every 30 s of time awake (CLOCK_MONOTONIC, which
  stops in suspend) instead of wall-clock time, so it no longer falls due
  at every wake; IMS registered with it.
- **Measured (2026-11-19 23:53 to 00:26, kernel 6.12.118, screen off, on
  battery): 42.4 mA, asleep 86 %, 94 wakes an hour; 52 deep sleeps, none
  failed, no reset.** The two fixes did what they were for: no keepalive
  exchange at all (45 in the 3 hours before), and the chat client's traffic
  only inside its turns, so between turns the phone now sleeps 263-288 s.
  The draw hardly moved, because the turns grew: each one reconnects the
  chat client (60-130 packets of TLS and sync) and musegadget, with DNS
  lookups and the modem's wakes for each burst; most of the remaining
  wakes are those, 1-10 s apart inside a turn. Next: fewer or cheaper
  turns (one every 10-15 minutes, or keeping the connections across a
  turn so a turn costs no handshake).
- **musegadget made passive (2026-11-21, 16:56).** It kept one WebSocket (TLS + Noise) to its server
  and pinged every 20 s with a 20 s pong deadline, so every sleep longer than that ended in a full
  reconnect (token, VM fetch over HTTPS, TLS, Noise, register) at the next turn. Measured on the
  phone with `ss -ti`: the server only ever answered the client's pings, and with the pings off the
  connection sat silent for 5 minutes, no packet either way and no reconnect. Now
  (`out/pending/musegadget-passive.patch`, applied to `/opt/musegadget`, original in
  `/root/link_client.py.before-passive`): no WebSocket pings, and the kernel's TCP keepalive on the
  socket (a probe after 240 s quiet, then every 30 s, 4 unanswered closes it; its timers stop in
  suspend). One reconnect remains at screen off, when Wi-Fi goes off and the connection moves to
  LTE; after that it should hold across the turns. Not yet measured over a night. A musegadget
  upgrade overwrites the patch.
- **Services trimmed (2026-11-21).** On the phone and in `build-rootfs.sh`: the apt, apt-upgrade and
  man-db timers masked (no automatic updates are configured, so they woke only to exit; a package
  upgrade would re-enable a merely disabled timer), `dpkg-db-backup` and `e2scrub_all` timers and
  the boot units `e2scrub_reap`, `keyboard-setup` and `console-setup` disabled (no LVM, no text
  console), and `titan-sleeplog` disabled (a debug logger writing to UFS at every wake;
  `titan-wakelog` stays while the power work goes on). Kept: `fstrim` (weekly UFS TRIM),
  tmpfiles cleanup, `serial-getty@ttyGS0` (the USB console for rescue). Boot was 11.4 s before and
  11.3 s after (1.86 s kernel, 9.46 s user space; graphical target at 7.8 s, IMS registered at
  25.8 s): the trimmed units ran alongside, off the critical path, which is titan-wifi (2.5 s),
  titan-modem (2.4 s) and titan-comp (1.6 s).
- **The modem no longer waits for Wi-Fi at boot (2026-11-21).** titan-net, which starts the modem (for
  voice, through IMS), was ordered after `titan-wifi` and `network.target` (which `titan-wifi` is
  before), so the modem started only once the connectivity chip had brought Wi-Fi up (2.5 s); its
  first act, `apply_wifi`, also waited for `titan-wifi`. Now the unit is ordered after networkd,
  resolved and ModemManager only, and the daemon starts the modem first (`--no-block`, voice on and
  airplane off only; data still starts it only without Wi-Fi). Three boots: titan-net started at
  8.0 / 7.3 / 5.5 s (original, without the titan-wifi order, without network.target too), the modem
  at 8.9 / 7.4 / 5.6 s, its HS2 at 9.6 / 8.7 / 6.8 s, IMS registered at 25.8 / 24.6 / 23.5 s, boot
  11.3 / 10.4 / 9.7 s. Wi-Fi now comes up later (`titan-wifi` done at 8.3 s, associated at 10.9 s,
  against 7.1 and 9.6): the two chips' bring-ups overlap.
- **Where the awake time went** (the same half hour, from titan-wakelog's
  times and sleep lengths): 264 s awake, 215 s of it in the turns, each
  about 33 s: the turn's fixed 30 s, long after the reconnects were done.
  Since 2026-11-20 00:30 a turn ends once no byte has moved on any network
  interface for 3 s (at least 5 s in, at most 30 s; `TURN_QUIET_S`,
  `TURN_MIN_S`), and titan-powerkey logs each turn's length
  (`turn: N s`).
- **Measured overnight (2026-11-20 02:54-06:24, 3.5 h, kernel 6.12.118,
  screen off, on battery; titan-wakelog's gauge readings): 34.2 mA,
  asleep 94 %, 43 wakes an hour** (42.4 mA, 86 % and 94 an hour with
  30 s turns); 07:01-07:25 the same way: 32.7 mA. The night's 43 turns
  lasted 7.0 s on average (5-24 s), none ran to 30 s. Shorter turns also
  halved the wakes: the modem's follow-up wakes came while the phone was
  still held awake in a turn. No reset (7.9 h up); the only failed
  suspends were with a cable in (USB controller, -16).
- **VS1 in low power during sleep: worse** (2026-11-20 07:38-08:59,
  `tools/power/param-ab.sh`, four 20-minute arms of `sleepcost.sh`,
  6.12.118, modem registered, unplugged): full power (`vs1_sleep_lp=N`,
  the default) 36.0 and 46.5 mA, low power (`=Y`, the SSPM's own
  setting) 55.5 and 57.0 mA; asleep 91-93 % in all, every sleep the full
  ladder (`0x1913ff`), no reset. The two full-power arms differ by 10 mA,
  so 20-minute arms are noisy, but low power cost more in both pairs. The
  default stays. (The last arm's SPM summary came out empty though 40
  suspends ran; the charge reading is unaffected.)
- `mt6771_scp.sleep=1` is the default since 2026-11-05 (the sensors work);
  the SCP's wake line stays masked.
