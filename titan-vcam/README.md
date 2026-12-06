# titan-vcam

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

Feeds the titan_vcam kernel module's MJPEG camera nodes (modules/vcam), which
Android in Waydroid takes as external cameras: Android 13's external camera HAL accepts MJPEG
devices only, and the phone's own camera node gives raw Bayer and the hardware ISP's YUYV.

One thread per camera waits on its control node (/dev/titan-vcamN). When Android starts
streaming, it runs that camera through libcamera at the asked size (the ISP's resizer scales,
the driver's own auto exposure runs), encodes JPEG (the hardware encoder when its driver is
there) and writes each frame into the control node; when Android stops, the camera stops.
Idle, nothing runs but two blocked reads.

Orientation: the HAL gives every external camera one orientation (its config; Waydroid's
default 0). The rear sensor needs 90 degrees clockwise and the front 270, so the front's
frames are turned by 180 here and both then need 90.

| | |
|---|---|
| Programs | `titan-vcam` |
| Library | no |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
userspace/titan-vcam/build.sh                -> out/titan-vcam        (Debian 12)
SUITE=trixie userspace/titan-vcam/build.sh   -> out/deb13/titan-vcam  (Debian 13, linked with
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
