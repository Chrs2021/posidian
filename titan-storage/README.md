# titan-storage

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

The Titan Pocket's USB drive app, on titan-ui (the Rust port of the Python
titan-storage-gui in the overlay).

A switch that lends the microSD card (where Pictures lives) to the computer the phone is
plugged into, as a USB drive; the state comes from titan-usb-storage, which does the work
(`titan-usb-storage on|off`, its state in /run/titan-usb-storage/state).

| | |
|---|---|
| Programs | `titan-storage-gui` |
| Library | no |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
From the project root:  userspace/titan-storage/build.sh  -> out/titan-storage-gui
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
