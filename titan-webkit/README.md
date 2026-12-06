# titan-webkit

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

The Web browser on WebKitGTK 6, on titan-ui. The same screen design as
titan-web, but the
page is a WebKit view inside our own window: no second window for the compositor to pair, no
DevTools pipe. Passkeys and security keys come from titan-webauthn (USB, NFC through the
bridge, a phone by QR code). Run as the unprivileged browser user by the titan-webkit
launcher.

A page's own full screen (a video's button, the Fullscreen API) is the window's: WebKit puts
the window in full screen (titan-comp then hides the status bar too) and the browser's bar
and load line stay away until it ends; Back or Escape leaves it (not the page).

Kept in ~/.local/share/titan-webkit (the store's files, titan-web's format: the launcher
copies titan-web's bookmarks and history over the first time); the pages' own data (cookies,
logins, caches) in ~/.local/share/titan-webkit/web and ~/.cache/titan-webkit.

| | |
|---|---|
| Programs | `titan-webkit-app` |
| Library | no |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
From the project root:  userspace/titan-webkit/build.sh  -> out/titan-webkit-app
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
