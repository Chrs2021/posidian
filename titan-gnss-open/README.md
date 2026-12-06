# titan-gnss-open

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

GPS positions for gpsd with no libmnl (docs/gnss-open.md).
The Rust port of the Python daemon (userspace/titan-gnss-open/titan-gnss-open),
with the same behaviour, files and environment settings.

Each session it:
  1. makes sure it has GPS broadcast ephemeris no older than an hour or so
     (IGS's merged file, from the first of BRDC_URLS that serves a valid
     one, kept in STATE/brdc.rnx). Without the network it falls back, in
     order: the file up to EPH_MAX_AGE old with what the chip decoded
     before; then, up to SEARCH_MAX_AGE old, only to aim the search, so the
     chip can decode fresh ephemeris from the sky; the solver never uses
     orbits that old; then the almanac the chip sent before (STATE/
     almanac.rnx, entries up to state::ALMANAC_MAX_AGE), also only to aim;
  2. starts titan-gps-probe and writes it the session as it goes
     (session::Cycles, with the search assignments (02) and satellite list
     (03) of own02::regenerate for the satellites above the horizon at each
     moment, from the last position), CHUNK s at a time, LEAD s ahead. One
     session runs on (up to SESSION_MAX), with new orbits added as the file
     is renewed;
  3. reads the chip's 29 records as they come and, every couple of seconds,
     solves a snapshot fix over the last WINDOW s of batches
     (snapfix::fix_from): with five satellites the full rule (with a steady
     velocity when the phone clearly moves), with four a rough fix (the
     height and the clock held; only while the kernel says the clock is
     synchronised), reported with a larger DOP. It sends NMEA GGA and RMC to
     gpsd (udp 127.0.0.1:10110); with and between fixes GSV and GSA.

While it runs it holds a wakelock (WAKE_LOCK) that lapses WAKE_HOLD s after
the last renewal, so a daemon that dies doesn't keep the phone awake.
/run/titan-gnss-open.status says what it is doing, for titan-location-gui,
in JSON: never a position.

The receiver must be told the crystal's offset (session::CLOCKS); the
daemon starts with the clock that last worked (STATE/clock), and a session
that has tracked nothing after NO_TRACK s is ended; after two such the
other is tried, with a growing pause between sessions while neither tracks.

STATE (/var/lib/titan-gnss-open) holds brdc.rnx, chip.rnx and
chip-gnss.json (ephemeris the chip sent), almanac.rnx, iono, clock, and position: "lat
lon", the last fix, which seeds the next session (before the first fix it
must hold a rough position, within some tens of km). They say where the
phone is or was: they stay on the phone.

  titan-gnss-open                  the daemon (titan-gnss-open.service)
  titan-gnss-open replay LOG BRDC POSITION OUT [STATE]
                                   the session's record handling over a
                                   recorded probe log (TITAN_GNSS_RECORD),
                                   its fixes written to OUT (keep it local)

| | |
|---|---|
| Programs | `titan-gnss-open` |
| Library | no |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
userspace/titan-gnss-open/build.sh   -> out/titan-gnss-open
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
