# titan-dnd

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

Do not disturb (docs/desktop.md, "Do not disturb"): one state for the whole phone, and the
rules every program that buzzes, rings or wakes the screen asks.

The state is `/var/lib/titan-dnd/state` (key=value lines: `on=1`, `until=` a Unix time or 0
for "until turned off"), kept across reboots and written whole (a rename). While it's on:
- notifications (texts, chats, mail...) make no vibration or sound and don't wake the
  screen; they still arrive and still show (Home's pills, the lock screen's counts);
- calls still show, silently, without lighting the screen, except a **repeated call**: the
  same number calling again within 15 minutes rings as usual (someone who really needs you);
- alarms ring, and the phone's own feedback (taps, volume keys) stays.

Repeated calls are recognised from `/run/titan-dnd/calls` (tmpfs: gone at boot), which keeps
only a hash of each number and when it rang, for an hour.

| | |
|---|---|
| Programs | `titan-dnd` |
| Library | yes, used by other crates |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
project root:  userspace/titan-dnd/build.sh   -> out/titan-dnd
```

Source: `src/lib.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
