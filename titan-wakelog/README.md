# titan-wakelog

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

What wakes the Titan Pocket from sleep, wake by wake, in everyday use.

The kernel's mt6771-spm driver prints one line for every deep sleep as the phone comes out of
it (`mt6771-spm: suspend 0: ... r12 0x100, ... slept 285144 ms, debug 0x1913ff ...`); R12 is
the SPM's record of what ended the sleep. This service reads those lines from /dev/kmsg and,
for each wake, writes one line with

  - how long the sleep was and what ended it (R12's bits by the SPM's own names:
    `CCIF0` the modem, `EINT` the PMIC (RTC alarm, power key, charger) or another external
    interrupt, `CONN2AP` the connectivity chip, `KP` the keypad, ...),
  - which of the kernel's wakeup sources counted events since the last wake
    (/sys/class/wakeup: `mt6358-rtc`, `titan-ims`, `bt_drv`, ...),
  - the screen (titan-powerkey's /run/titan/screen.off), the cable and the battery charge,
  - what the modem sent while the phone slept (titan_modem's debugfs "rx": packets per
    CCCI channel, AT lines by name only),
  - the packets the phone sent and received from the wake until it went back to sleep (at
    most WINDOW seconds): interface, direction, protocol and ports, and for TCP and UDP the
    process that owns the local socket (`[titan-mail]`, from /proc/net and the
    processes' fds; `[?]` once the socket is gone). Ephemeral ports (32768 and up) are shown
    as `*`. No addresses are kept, read past the transport header or written anywhere.

A wake with no packets and `CCIF0` came from the modem itself: an AT report or a modem
message. Once an hour (at the first wake after the hour turns) a summary line counts the
wakes by reason, the time asleep, the packets by kind and, when the cable stayed out, the
average current from the battery gauge's charge (1 mAh steps).

Packets come from an AF_PACKET socket on every interface but the loopback and USB gadget
ones, read 128 bytes at a time. While the phone sleeps this process is frozen; what arrives
at the wake is read after it, which is the moment the log wants.

Log: /var/log/titan-wakelog/YYYY-MM-DD.log, one line per wake, flushed as written. It holds
the phone's own traffic pattern: never commit or publish it.

  titan-wakelog            the service
  titan-wakelog summary [YYYY-MM-DD]
                           today's (or that day's) wakes by reason and packets by kind

| | |
|---|---|
| Programs | `titan-wakelog` |
| Library | no |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
the project root:  userspace/titan-wakelog/build.sh   -> out/titan-wakelog
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
