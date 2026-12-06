# titan-share

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

The Titan Pocket's share sheet (GTK 4, titan-ui), and AirDrop receiving.

  titan-share FILE...     share these files: pick where they go (the targets), then whom
  titan-share --receive   AirDrop: be visible to everyone nearby for 10 minutes

A target is an entry in TARGETS: a name, an icon, which files it takes and the page it opens.
AirDrop is the first. Its page runs titan-airdrop (the session: AWDL, the Bluetooth wake-up,
OpenDrop), lists the people nearby as they answer, and sends the files to the one tapped; the
search goes on after, so the same files can go to someone else. The session's events come as
JSON lines (see titan-airdrop); closing the window stops it, and titan-airdrop then puts
Wi-Fi back on its own (it outlives the window).

Received files go to ~/Documents/Received (on the SD card; Photos shows the photos there
too); a received photo opens in Photos when tapped.

Keys: Escape back, 1-9 send to that person (AirDrop), Return the first target, R receiving
on and off (receive page).

| | |
|---|---|
| Programs | `titan-share` |
| Library | no |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
From the project root:  userspace/titan-share/build.sh  -> out/titan-share
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
