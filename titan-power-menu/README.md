# titan-power-menu

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

![titan-power-menu](../screenshots/power-menu.png)

The power menu as an app, on titan-ui (the Rust port of the Python
titan-power-menu in the overlay). titan-shell has its own power menu; titan-powerkey starts
this one only when nobody takes /run/titan/power-menu.request within a second (no
titan-shell, as under Weston).

Power off and Restart ask first; Suspend does what a short press does (titan-powerkey's FIFO);
Lock shows the lock screen with the screen left on (the compositor's lock request); Cancel,
Back or Esc close it. On the keyboard the arrows and Tab move between the buttons (in the
question too), Return or Space presses one, and the first letters (P, R, S, L) pick an
action; in a question the same letter again says yes. It closes by itself when the screen
goes off or the session locks.

--dry-run (or the file /run/titan/power-menu.dry-run) only logs what Power off and Restart
would run, for testing.

| | |
|---|---|
| Programs | `titan-power-menu` |
| Library | no |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
From the project root:  userspace/titan-power-menu/build.sh  -> out/titan-power-menu
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
