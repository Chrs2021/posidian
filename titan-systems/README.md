# titan-systems

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

Other systems, on the Settings page (titan-ui). One tile for the systems the
phone runs beside Linux, each a world titan-comp fades into. It opens on a list of them, each
with its state; a tap shows that system's settings, and Back returns to the list.

- Android (Waydroid's container) is built in: its tabs are a page here (android.rs), shown
  where titan-waydroid is installed.
- Any other system plugs in with a descriptor in /usr/local/share/titan/systems (or
  /var/local/share/titan/systems, for one put on an image-mode phone by hand), installed with
  it, so the system's own project keeps its settings: `NAME.conf`, key=value lines
      name=Retro
      icon=/usr/local/share/titan/icons/retro.png
      settings=/usr/local/bin/titan-retro-settings
      status=/usr/local/bin/titan-retro-settings --status
  `status` prints the row's state in a line (run every few seconds while the list shows);
  a tap starts `settings`, its own window over this one.
A system that isn't installed is left off; with only Android, it opens on Android.
`titan-systems android` opens straight on it.

| | |
|---|---|
| Programs | `titan-systems` |
| Library | no |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
userspace/titan-systems/build.sh   -> out/deb13/titan-systems
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
