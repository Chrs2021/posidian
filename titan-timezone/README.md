# titan-timezone

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

The Titan Pocket's time zone picker, on titan-ui (the Rust port of the Python
titan-timezone in the overlay).

Sets /etc/localtime (a symlink into /usr/share/zoneinfo) and /etc/timezone, like
`timedatectl set-timezone` without systemd-timedated on D-Bus. The panel clock notices the
change by itself. The zones are the TZif files under the ten geographic regions, and UTC;
each one's offset now comes from the C library (TZ set to the zone, then localtime_r).

| | |
|---|---|
| Programs | `titan-timezone` |
| Library | no |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
From the project root:  userspace/titan-timezone/build.sh  -> out/titan-timezone
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
