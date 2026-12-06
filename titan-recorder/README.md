# titan-recorder

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

The voice recorder for the Titan Pocket, on titan-ui (the Rust port of the
Python titan-recorder in the overlay).

Records the main (bottom) microphone into AAC (.m4a, 48 kHz mono, 96 kbit/s) on the microSD
card: /media/sdcard/Recordings, which the Mac sees as Recordings when the card is lent as a
USB drive. Plays them back and deletes them.

- The microphone: titan-mic (the codec's uplink path) and the ALSA capture device, read by
  arecord (read/write access) and handed to GStreamer: appsrc → audioconvert → voaacenc →
  mp4mux → file. While recording it is a hidden fragmented MP4 (.<name>.part, one fragment a
  second: playable however it ends); on stop it is remuxed, without re-encoding, into an
  ordinary .m4a with its index and duration. A .part left by a crash or a flat battery is
  remuxed the next time the app starts.
- While the card is lent to a computer (titan-usb-storage), recording is off: the phone
  doesn't have it.
- The level strip shows the last few seconds' peaks.
- Keys: Space or Enter starts and stops, Esc closes.

| | |
|---|---|
| Programs | `titan-recorder` |
| Library | no |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
From the project root:  userspace/titan-recorder/build.sh  -> out/titan-recorder
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
