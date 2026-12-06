# titan-location

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

The Titan Pocket's Location app, on titan-ui (the Rust
port of the Python app in the overlay, which is no longer kept in step).

A switch for the GPS receiver (titan-location on/off: titan-gnss-open by
default, or MediaTek's libmnl engine; off by default because it drains
the battery), its live state and fix from gpsd (TPV), and the satellites
overhead with what each is doing. With titan-gnss-open the list comes
from its status file (/run/titan-gnss-open.status, "sats": in the fix,
locked, heard, whether its orbit is known yet); with the libmnl engine
from gpsd's SKY reports (in the fix, heard, not heard).

Above the list, a sky plot (north up, east right, rings at 0, 30 and 60
degrees elevation) with each satellite as a dot in its state's colour, over
a map of where the sky is open or blocked: 30-degree sectors in three
bands, shaded by how often the satellites passing through were heard and
how strongly, built up while the app is open. The Phone clock row is
titan-gnss-open's "time": the phone's clock against the satellites'.

A second switch shows altitude, speed and accuracy in feet, mph and miles
instead of metres, km/h and km (2026-11-23); the choice is kept in
$XDG_CONFIG_HOME/titan-location/units ("imperial" or "metric"). The
satellites' orbit accuracy stays in metres, as broadcast.

TITAN_LOCATION_MASK=1 shows "(masked)" for latitude and longitude, and
TITAN_LOCATION_STATUS=FILE reads a made-up status instead of the daemon's,
for screenshots in tests (a real sky plot at a known time says roughly
where the phone is).

| | |
|---|---|
| Programs | `titan-location-gui` |
| Library | no |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
From the project root:  userspace/titan-location/build.sh  -> out/titan-location-gui
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
