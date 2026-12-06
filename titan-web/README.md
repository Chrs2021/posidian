# titan-web

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

The Titan Pocket's browser (GTK 4, titan-ui) around Chromium.

Chromium draws the web; this app draws everything else: a bar at the bottom (Back, the
address pill, the tabs, the menu: 88 px targets for a shaky hand) and, in its own window, the
address page, the tabs and the menu (no popovers). Chromium runs in kiosk mode (no UI of its
own) as the browser user through titan-chromium, driven over the DevTools protocol on a pipe
(cdp.rs): tabs, navigation, titles and addresses, screenshots for the tab cards.

The two windows are put together by titan-comp (its page.rs): told on its page socket that
Chromium's window (app_id titan-web-page) is this window's page and where it goes, it keeps it
just above this one, over the area above the bar; `show 0` hides it while a page of ours is
up. Keys typed on the page go to Chromium; a script in each page hands Ctrl+L / F6 (address),
Ctrl+T, Ctrl+W, Alt+Left/Right and F5 to us through a binding.

| | |
|---|---|
| Programs | `titan-web` |
| Library | no |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
From the project root:  userspace/titan-web/build.sh  -> out/titan-web
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
