# titan-battery

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

The Titan Pocket's Battery app, on titan-ui (the Rust port of the Python
titan-battery-gui in the overlay).

The battery now (the OZ8806 gauge), a graph of its level over the last day or week, and the
charge limit. The history is titan-charge's log (/var/log/titan-charge/YYYY-MM.csv: a line
when the percentage changes, at plugging in and out, and every minute while plugged in); the
graph shades when the screen was on and when the phone was plugged in. While the phone sleeps
nothing is logged, so a drop that happened asleep shows at the next wake.

The limit buttons run `titan-charge limit N` (100: none): at the limit charging stops and the
phone runs from USB; it resumes 5 % below.

| | |
|---|---|
| Programs | `titan-battery-gui` |
| Library | no |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
From the project root:  userspace/titan-battery/build.sh  -> out/titan-battery-gui
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
