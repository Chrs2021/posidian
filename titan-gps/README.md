# titan-gps

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

An open driver for the Titan Pocket's GNSS receiver (the
MT6631's, on /dev/stpgps), to replace MediaTek's closed libmnl step by
step (docs/gnss.md). The DSP firmware patch stays MediaTek's and is read
from the phone's own libmnl.so.

| | |
|---|---|
| Programs | none (a library) |
| Library | yes |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
project root:  userspace/titan-gps/build.sh   -> out/titan-gps-probe
```

Source: `src/lib.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
