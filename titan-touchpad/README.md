# titan-touchpad

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

A test of the keyboard's touchpad (GTK 4, titan-ui). It draws the pad to
scale with a live heat map of where it was touched, and the fingers on it now.

A thread reads the pad's event device (pad::spawn_reader; TITAN_TOUCHPAD names another).
Each frame of the display drains its frames: a finger that moved warms the map along its
path, every finger down warms its spot for as long as it rests there, and the map fades
(slowly, quickly, or not at all: the choice under it). Clear empties it. It reads the device
alongside the compositor and titan-padguard (no grab: the guard must keep seeing phantoms).

The frame clock only ticks while something changes (a finger down, new events, heat still
fading); otherwise a 40 ms timer just looks for events.

| | |
|---|---|
| Programs | `titan-touchpad`, `titan-padguard` |
| Library | yes, used by other crates |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
From the project root:  userspace/titan-touchpad/build.sh  -> out/titan-touchpad, out/titan-padguard
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
