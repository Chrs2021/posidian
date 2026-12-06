# titan-remote

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

The touch-friendly universal IR remote for the Titan Pocket, on titan-ui (the
Rust port of the Python titan-remote in the overlay).

Browses the Flipper-IRDB library (/usr/local/share/titan-ir/Flipper-IRDB) by category, brand
and model, or by search, and shows a remote's buttons as a grid. Signals are sent by
titan-ir. While a remote is shown and the window has focus, the phone's volume keys send the
remote's Vol+/Vol- instead of changing the phone's volume (see titan-powerkey).

Favorites and recent remotes: ~/.config/titan-remote/state.json

| | |
|---|---|
| Programs | `titan-remote` |
| Library | no |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
From the project root:  userspace/titan-remote/build.sh  -> out/titan-remote
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
