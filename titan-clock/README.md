# titan-clock

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

![titan-clock](../screenshots/clock.png)

Alarms and a world clock for the Titan Pocket (GTK 4, titan-ui).

Alarms: a list (time, label, days, on or off), and an editor: the time with big buttons
(an hour back or on; 5 and 1 minutes back or on) or typed on the keyboard ("0730"), the
days it repeats, a label, snooze. The app only edits the alarms' file (alarms.rs); titan-alarmd
rings them, waking the phone, and the app follows the file (a one-time alarm turns itself
off when it has rung).

While an alarm rings (/run/titan-alarm, titan-alarmd's), the app shows it with Snooze and
Stop; titan-alarmd starts it with --ringing when the session isn't locked, and it closes
again when the alarm is done if that's why it opened.

World clock: here, then the chosen cities, each with its time and how it stands to here
("Tomorrow, +14 h"), a tap to remove; Add city searches every zone in the tzdb and big
cities that share one (cities.rs). The times move on at each minute.

Keys: A a new alarm, W the world clock, L the alarms, Esc back; in the editor digits type the
time, Return saves. While ringing: S snooze, Space or Return stop.

| | |
|---|---|
| Programs | `titan-clock`, `titan-alarmd` |
| Library | yes, used by other crates |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
From the project root:  userspace/titan-clock/build.sh  -> out/titan-clock, out/titan-alarmd
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
