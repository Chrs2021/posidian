# titan-files

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

![titan-files](../screenshots/files.png)

Files for the Titan Pocket (GTK 4, titan-ui).

- Files: a folder's contents (folders first). A tap opens a folder or views a file; a long
  press (or Select) starts choosing, and the bar at the bottom then copies, moves, renames or
  deletes what's chosen. Copied or moved items wait in a bar ("Paste here") while you go to
  the folder they go into.
- Viewing: pictures and text in the window, audio played (pw-play), anything else described;
  the same actions as the list.
- Places: Home, Pictures, Documents, Videos, Received, the SD card (and how full it is), the
  phone's whole file system.
- Trash: deleting moves things to the trash (the home's, or the card's own), with Undo for a
  while after; here they're restored or deleted for good.

Folders are read again when the window comes to the front and after each operation (no file
watchers: an open watch on the card would keep it from being lent to a computer). Keys:
Backspace up, Return open, Ctrl+A all, Ctrl+C copy, Ctrl+X move, Ctrl+V paste, Delete,
F2 rename, Ctrl+N new folder, Ctrl+H hidden files, Esc back. TITAN_FILES_START opens a folder.

| | |
|---|---|
| Programs | `titan-files` |
| Library | yes, used by other crates |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
From the project root:  userspace/titan-files/build.sh  -> out/titan-files
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
