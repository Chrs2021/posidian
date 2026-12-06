# titan-vendor

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

The phone's own vendor files into /var/lib/titan-vendor/firmware (lib.rs
says which and how), from the Android vendor partition inside `super`, mounted read-only
without journal replay so it's never changed.

    titan-vendor-files boot     at boot (titan-vendor-files.service): copy what's missing;
                                never fails the boot
    titan-vendor-files copy     copy them all again (root; the first-boot setup's "Copy again")
    titan-vendor-files status   each file, what it's for and whether it's there, as JSON
    ... --vendor DIR            from a vendor tree already mounted or copied (tests, builders)
    ... --dest DIR              somewhere else than /var/lib/titan-vendor/firmware

| | |
|---|---|
| Programs | `titan-vendor-files` |
| Library | yes, used by other crates |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
userspace/titan-vendor/build.sh   -> out/deb13/titan-vendor-files
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
