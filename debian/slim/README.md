# The image's lists, for a build without the phone's snapshot

`build-slim.sh` with `HARVEST=0` (the default with `COMMUNITY=1`) takes these instead of the lists
`tools/slim/harvest.sh` writes on the phone:

| File | What |
|---|---|
| `packages.txt` | Debian packages our programs link against |
| `enabled.txt` | the units enabled in the image (the community build drops the personal ones) |
| `modules-used.txt` | the kernel modules the phone loads; the image keeps these and their dependencies |

They were taken from the phone's harvest of 2026-11-30 and are kept by hand from now on.
