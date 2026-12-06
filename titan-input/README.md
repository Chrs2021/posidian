# titan-input

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

The Titan Pocket's keyboard settings, on titan-ui (the Rust port of the Python
titan-input in the overlay).

  Keyboard   key repeat delay and rate (applied live by the compositor)
  Touchpad   the keyboard's touchpad as a pointing stick: rest a thumb and lean it to scroll
             (speed, direction, dead zone), lean sideways on Home to turn pages; titan-comp
             watches the file and applies them at once (its pad.rs)
  Backlight  light the keys while typing: on/off, brightness, how long
  Shortcuts  record modifier key(s) + a key, and pick an app or an action

Everything is stored in /var/lib/titan-input/input.ini, which the compositor (repeat rate,
shortcuts; told to re-read it with SIGUSR1 to the desktop shell) and titan-kbd (backlight;
watches the file) read. Shortcuts are matched on the raw keys held, so Alt (the symbol key),
Sym and Fn work as modifiers; the compositor swallows the key, so it isn't typed.

| | |
|---|---|
| Programs | `titan-input` |
| Library | no |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
From the project root:  userspace/titan-input/build.sh  -> out/titan-input
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
