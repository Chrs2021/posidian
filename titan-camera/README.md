# titan-camera

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

The camera app for the Titan Pocket in Rust (GTK 4 + GStreamer), replacing the
Python titan-camera-gui. Preview, photos and video on the hardware ISP (docs/camera.md).

- Preview: the driver's YUYV (MediaTek's pass-2 ISP), rotated and scaled on the GPU, full
  screen under titan-comp (the top bar hidden while the camera is open).
- Photo: the camera restarts at the chosen size (the sensor's full or binned mode); after
  the settle frames the sharpest of a short burst is kept, rotated and saved as JPEG in
  ~/Pictures/Camera. In low light (gain at MERGE_GAIN or more, no flash) the burst is
  aligned and merged onto the sharpest instead (merge.rs): less noise at the same short
  exposure.
- Video: H.264 (the best encoder installed) + Opus sound, in ~/Videos/Camera.
- Settings: photo and video size, shutter speed and ISO. Fixing either takes exposure over
  from the driver: shutter priority or ISO priority on the preview and in video; photos may
  use shutter speeds down to 1 s (the frame stretches for them).
- Autofocus (rear): contrast detection on the preview, tap to focus, a manual focus slider
  standing on the preview's right edge (near at the top, far at the bottom).
- Flash (rear): Off, Auto, On, Torch; hold the button for the tone (Neutral, Warm, Cool).
  A flash photo is metered with a pre-flash first (meter.rs), then taken with a strobe
  pulse at the metered exposure.
- QR codes, found passively in the preview: a chip each (Copy, Open for links, Add account
  for an account code, handed to the Accounts app), a short buzz for a new one; nothing opens
  on its own.
- `--scan PREFIX`: a scanner for another app (Accounts' "Scan QR code"): the first code that
  starts with PREFIX is written to the standard output and the camera closes; Back closes it
  with nothing written.

Keys: Space/Enter shutter, V photo/video, F switch camera, R rotate, T flash, C tone,
A autofocus, S settings, Escape closes the settings, else exits (as the back button does).

| | |
|---|---|
| Programs | `titan-camera` |
| Library | no |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
userspace/titan-camera/build.sh                -> out/titan-camera        (Debian 12, GTK 4.8)
SUITE=trixie userspace/titan-camera/build.sh   -> out/deb13/titan-camera  (Debian 13, GTK 4.18:
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
