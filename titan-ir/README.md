# titan-ir

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

Infrared remote for the Titan Pocket.

Sends codes from Flipper Zero ".ir" files (Flipper-IRDB, CC0) through
the MediaTek IR blaster (/dev/irtx; /dev/lirc0 on Linux 6.12). Timings are
sent unmodified.

| | |
|---|---|
| Programs | `titan-ir` |
| Library | no |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
userspace/titan-ir/build.sh
Outputs: out/titan-ir, out/Flipper-IRDB (used by build-rootfs.sh)
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
