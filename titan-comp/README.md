# titan-comp

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

The Titan Pocket's Wayland compositor.

Milestone 0 runs nested: a window inside the running Weston (Smithay's winit backend, GLES on
Panfrost), so the daily desktop is never touched. Milestone 1 (`--drm`, or when there's no
WAYLAND_DISPLAY to nest in) drives the phone's display and input itself (drm.rs). It checks what the GTK 4 shell needs:
xdg-shell windows that fill the work area as the phone's apps do, wlr-layer-shell surfaces
(panel, home, lock) with their exclusive zones, xdg-popups kept on the screen, touch, and
linux-dmabuf so GTK renders with GL (the water shader). Each second it logs frames, render
time and client commits (TITAN_COMP_STATS=0 turns that off).

The gesture: swipe up from the bottom edge and hold for the switcher, where every open app
is a water bubble (switcher.rs). TITAN_COMP_DEMO=switcher opens it 4 s after start.

    titan-comp [--drm] [--shell COMMAND] [-c COMMAND]...   each COMMAND runs (sh -c) as a
                                   client of it; the shell's again whenever it exits

Nested, run from the Weston session: XDG_RUNTIME_DIR=/run/user/0 WAYLAND_DISPLAY=wayland-1.
On the display, as root on a tty with Weston stopped (run-drm.sh).

| | |
|---|---|
| Programs | `titan-comp` |
| Library | no |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
titan-messages does. From the project root:  userspace/titan-comp/build.sh  -> out/titan-comp
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
