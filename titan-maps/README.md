# titan-maps

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

A map with the phone on it, on titan-ui (the Rust port of the Python titan-maps in
the overlay).

OpenStreetMap's raster tiles, edge to edge under the floating header; the GPS fix from gpsd
(titan-gnss-open feeds it) as a dot, its accuracy as a circle, and where the phone points
(titan_ui::sensors::Heading, the compass's tilt-compensated heading, to true north once the
declination is known) as a cone from the dot. Drag pans, pinch or +/- zoom, a double tap
zooms in; the target button goes back to the fix and follows it.

The GPS button switches the receiver (titan-location, as Location and Compass do; off by
default: it drains the battery).

Tiles (docs/desktop.md, "Maps"): only the ones on screen are fetched, two connections at
most, with our own User-Agent, cached on disk in ~/.cache/titan-maps for as long as the server
says and at least 7 days, then revalidated (If-None-Match); a stale tile is shown meanwhile.
Without a network the cache is the map; without a tile, a coarser one stretched.
~/.config/titan-maps.json can set "tile_url", "user_agent" (add a contact) and "attribution".

| | |
|---|---|
| Programs | `titan-maps` |
| Library | no |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
From the project root:  userspace/titan-maps/build.sh  -> out/titan-maps
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
