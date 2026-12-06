# titan-compass

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

![titan-compass](../screenshots/compass.png)

A compass with the GPS beside it, on titan-ui (the Rust port of the Python
titan-compass in the overlay).

The heading is tilt-compensated: the magnetometer's field and the accelerometer's gravity
give the phone's attitude (Android's getRotationMatrix), and the heading is where the top edge
points; held upright, where the camera points. The magnetometer is calibrated by the sensor
hub, which reports how sure it is (0-3), or by our own fit (titan_ui::sensors::MagCal): move
the phone in a figure eight until it says Good. The field strength is a check too: the
Earth's is 25-65 µT; much more means a magnet or steel nearby.

The GPS button switches the receiver (titan-location, like the Location app) and the panel
shows gpsd's fix. With a fix gpsd also knows the magnetic declination there (its "magvar",
from the World Magnetic Model), and the compass can then point to true north: tap the dial to
switch. A bubble in the middle of the dial shows how level the phone is.

| | |
|---|---|
| Programs | `titan-compass` |
| Library | no |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
From the project root:  userspace/titan-compass/build.sh  -> out/titan-compass
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
