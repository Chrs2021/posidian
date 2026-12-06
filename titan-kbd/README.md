# titan-kbd

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

Keyboard backlight for the Titan Pocket.

  titan-kbd daemon     light the keys while typing (titan-kbd.service)
  titan-kbd toggle     switch the backlight feature on/off
  titan-kbd on|off     same, explicitly
  titan-kbd status     print the settings
  titan-kbd level N    light at level N (1-16) for 3 s (daemon stopped)

The daemon owns GPIO 159 (see backlight.rs). It reads key presses from
every keyboard (any input device with letter keys), lights the backlight
at the configured brightness and switches it off `timeout` seconds after
the last key (timeout 0: on whenever the screen is on). While the screen
is off (titan-powerkey creates /run/titan/screen.off) it stays dark.
Settings live in /var/lib/titan-input/input.ini ([backlight]); a change
is picked up at once (inotify) and shown by lighting the keys.

| | |
|---|---|
| Programs | `titan-kbd` |
| Library | no |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
project root:  userspace/titan-kbd/build.sh   -> out/titan-kbd
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
