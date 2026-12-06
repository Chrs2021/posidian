# titan-webauthn

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

WebAuthn (passkeys and security keys) for WebKitGTK apps, which WebKitGTK
itself lacks (WebKit bug 205350). A CTAP 2 client in Rust talks to security keys over USB
HID, NFC ones included through titan-nfc fido-bridge; a page script gives the page
navigator.credentials; `webkit::attach` joins them for a WebKitGTK 6 web view.

Security rests on three things done here as a browser does them: the origin comes from the
web view, never from the page; the RP ID a page names must be its own domain or a parent of
it that isn't a public suffix; and only the top frame can ask (frames can't reach the
isolated world's message handler, nor the top document's events).

| | |
|---|---|
| Programs | `titan-webauthn-demo` |
| Library | yes, used by other crates |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
From the project root:  userspace/titan-webauthn/build.sh  -> out/titan-webauthn
```

Source: `src/lib.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
