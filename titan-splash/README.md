# titan-splash

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

The boot splash. Early in boot (titan-splash.service, before sysinit.target)
it draws pOSidian's logo, centred on black, on the framebuffer (the DRM driver's fbdev
emulation, /dev/fb0) and puts the console under it in graphics mode, so neither the kernel's
messages nor systemd's status lines are drawn over it. The water in the logo moves (water.rs:
the logo without its water, *-dry.png, and the water's numbers, *-water.json, both from
gen-logo.py), redrawn where it is, about 30 times a second, until the compositor (titan-comp,
or Weston) takes the console (it turns the console's keyboard off: K_OFF; the console is
opened again when systemd's hang-up of it for the compositor's service closes ours), a SIGTERM, or
MAX_SECONDS; the last frame stays until the compositor's first. Without the water files, the
still picture (splash.png, the same logo at t = 0) and exit. The compositor gives the console
back in text mode when it stops.
  titan-splash [--image PNG] [--dry PNG --water JSON | --still] [--fb DEV] [--vt TTY | --no-vt]
  titan-splash --frame T --png OUT [--dry PNG --water JSON]     the logo at T s, as a PNG
  titan-splash --image PNG --out FILE --size WxH[xSTRIDE]     the page into a file (a test)
  titan-splash --info [--fb DEV]     the framebuffer's geometry, nothing drawn
  titan-splash --text [--vt TTY]     the console back in text mode (before the console's
                                     login takes tty1, when neither desktop could start)
The defaults: /usr/local/share/titan/splash{,-dry}.png and splash-water.json, /dev/fb0,
/dev/tty1. It never fails the boot: anything wrong is a line on stderr and exit status 1.

| | |
|---|---|
| Programs | `titan-splash` |
| Library | no |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
userspace/titan-splash/build.sh   -> out/deb13/titan-splash, out/logo/posidian-splash.png
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
