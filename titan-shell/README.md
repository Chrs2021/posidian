# titan-shell

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

![titan-shell](../screenshots/home.png)

The Titan Pocket's shell on titan-comp:
the top bar, Home, the lock screen, the power menu and quick settings. Each is a layer-shell (or
session-lock) surface of the compositor, drawn with titan-ui's widgets, so the shell's water
is the apps' water. One process, so the theme, the indicators and the sensors are shared.

    titan-shell [panel] [home] [lock] [power] [quick]...   the parts to run (default: all)

Home shows at start (after the first-boot setup on a fresh phone: setup.rs); SIGUSR2 shows or hides it, SIGUSR1 rereads the config (the Display app
sends it when the wallpaper changes), as Weston's shell did; SIGHUP locks. Home also watches
the config file and picks up apps added to it or taken from it.

| | |
|---|---|
| Programs | `titan-shell` |
| Library | no |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
From the project root:  userspace/titan-shell/build.sh  -> out/titan-shell
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
