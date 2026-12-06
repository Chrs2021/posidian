# titan-wallpaper

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

![titan-wallpaper](../screenshots/display.png)

Display settings for the Titan Pocket, on titan-ui (the Rust port of the
Python titan-wallpaper in the overlay), on the Settings page as "Display", in two tabs:
Screen (brightness and the wallpaper) and Lock (the screen timeout, then the lock screen's PIN
or password and the fingerprint, lock.rs: once the Screen lock app). Run as
titan-lock-settings (a link to it) it opens on Lock.

Brightness: a slider applied live through titan-brightness, which keeps the level in
/var/lib/titan-display/brightness; the slider follows changes made elsewhere (brightness
shortcuts from the Input panel, the CLI).

Wallpaper: the images in the wallpaper folders plus a few solid colours, for Home or for the
lock screen. For Home, picking one writes background-image / background-type /
background-color (or home-wallpaper) in the [shell] section of the config in effect
(~/.config/weston.ini if it exists, else /etc/xdg/weston/weston.ini) and sends SIGUSR1 to the
shell, which redraws the background without restarting. For the lock screen it writes one
key, [shell] lock-wallpaper: "home" (Same as Home, the default), a wallpaper's name, an
image's path or a colour; the lock screen reads it each time it comes up.

| | |
|---|---|
| Programs | `titan-wallpaper` |
| Library | no |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
From the project root:  userspace/titan-wallpaper/build.sh  -> out/titan-wallpaper
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
