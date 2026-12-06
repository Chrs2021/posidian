# titan-nfc-gui

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

![titan-nfc-gui](../screenshots/nfc.png)

NFC for the Titan Pocket (GTK 4, titan-ui), the port of the Python app.

Four modes on the navigation slider:
- Read: hold a tag to the top of the phone; its type, UID and NDEF records show
  (`titan-nfc watch`, a line per event);
- URL, Text: type it, tap "Write to tag", hold an NFC Forum Type 2 tag (NTAG, Ultralight)
  (`titan-nfc write-url` / `write-text`);
- Share: the phone answers as a Type 4 tag holding a URL for a minute, so another phone (an
  iPhone's background tag reading too) opens it when held to the top of this one
  (`titan-nfc emulate-url`, docs/nfc.md "Card emulation").

`titan-nfc-gui --mode share` opens in that mode; `titan-nfc-gui --share URL` shares a URL at
once, and `--share-qr CONTENT` a QR code's content (Photos' NFC button on a code): a URI record
for links, mailto:, tel:, sms:, geo: and the like, a vCard for a contact, else text.

The NFC work is titan-nfc's (Rust, userspace/titan-nfc). One process at a time may own the
controller, so writing and sharing stop the reading first and wait for it to go.

| | |
|---|---|
| Programs | `titan-nfc-gui` |
| Library | no |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
userspace/titan-nfc-gui/build.sh   -> out/deb13/titan-nfc-gui (SUITE=bookworm: out/titan-nfc-gui)
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
