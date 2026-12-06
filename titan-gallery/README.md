# titan-gallery

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

![titan-gallery](../screenshots/photos.png)

The photo gallery for the Titan Pocket, on titan-ui (the Rust port of the
Python titan-gallery in the overlay).

- Grid: every JPEG/PNG under ~/Pictures (the Camera app saves into ~/Pictures/Camera) and
  ~/Documents/Received (AirDrop), newest first, four square thumbnails per row.
- Selecting: hold a photo (or tap Select): it's picked and taps pick or unpick more; the
  header counts them and offers Select all and Delete (to the trash, after asking). Back or
  Escape ends it. Thumbnails are made on a worker thread and cached in ~/.cache/titan-gallery
  (keyed by path, size and mtime, as the Python app's); new and removed files show up by
  themselves (a file monitor on each folder).
- Viewer: tap a thumbnail. It goes full screen (titan-comp hides the top bar; a swipe down
  from the top brings the bar back a moment), and a single tap on the photo hides or shows
  its caption, QR chips and toolbar. The photo fits the window; swipe or Left/Right for the
  previous/next one, pinch or double-tap to zoom, drag to pan when zoomed. The toolbar has
  back, previous, next, info and delete; delete asks first and moves the photo to the trash,
  it isn't erased: on the SD card (where ~/Pictures is, see titan-usb-storage) the card's own
  .Trash-0, reached through /media/sdcard since GIO won't trash on the ~/Pictures bind mount;
  elsewhere ~/.local/share/Trash.
- QR codes: a background thread scans every photo once (newest first; the one being viewed
  jumps the queue), QR only, with libzbar: at 2000 px on the long side, then at full size if
  that finds nothing (the Python app used zxing-cpp at full size first). Results are cached in
  ~/.cache/titan-gallery/qr.json by path and mtime. Grid tiles of photos with codes get a "QR"
  badge; the viewer shows each code as a chip (what it holds; Copy, Open for web links, and
  NFC, which shares the code as a tag another phone reads through the NFC app's Share mode,
  `titan-nfc-gui --share-qr`: nothing opens or goes out without a tap).
- Share: the viewer's share button, or Share while picking, opens the share sheet
  (titan-share; AirDrop) with the photo(s).
- titan-gallery PATH opens the viewer on that photo.

Keys: Left/Right previous/next, Escape/Backspace back to the grid, Delete delete, I info,
+/- zoom. On the grid: Escape ends selecting (or closes), Delete deletes the picked photos.

| | |
|---|---|
| Programs | `titan-gallery` |
| Library | no |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
From the project root:  userspace/titan-gallery/build.sh  -> out/titan-gallery
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
