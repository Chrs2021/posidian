# titan-waydroid

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

Android (Waydroid's LXC container) on the Titan Pocket, a Rust port of
Waydroid 1.6.3's host side:

    titan-waydroid init [GAPPS|VANILLA] [VERSION]  (root) the images, from Waydroid's OTA (the
                                          newest LineageOS, or VERSION: 17.1, 18.1, 20.0)
    titan-waydroid daemon                 (root) the container's side, on /run/titan/waydroid.sock
    titan-waydroid session                titan-comp's child: binder services, the container started
    titan-waydroid ctl LINE               one line to the daemon (status, pids, headless on|off;
                                          the settings app's commands: manage.rs)
    titan-waydroid tile                   Home's Android tile: titan-comp does the rest

| | |
|---|---|
| Programs | `titan-waydroid` |
| Library | no |
| License | GPL-3.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
userspace/titan-waydroid/build.sh   -> out/deb13/titan-waydroid
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
