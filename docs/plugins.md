# Plug-ins

A plug-in is an app kept in a repository of its own that pOSidian's image build can put in. The
plug-in carries everything the app needs: its build, the files it installs, its units, its Home
icon and tile, a world's or system's descriptor ([worlds.md](worlds.md)), its licenses for
About, and its notes. pOSidian has only the hook that runs it, so nothing in pOSidian names a
plug-in, and pOSidian builds the same with none present.

## Where it lives

In the working tree a plug-in is a directory beside pOSidian's crates, `userspace/APP`, with a
`plugin/` directory:

| File | What it is |
|---|---|
| `plugin/install.sh` | puts the app in the image (below); required |
| `plugin/icon.py` | draws its Home icon: `plugin/icon.py OUT.png` (it carries its own copy of the drawing helpers of `debian/icons/gen-icons.py`, so it needs nothing of pOSidian's) |
| `plugin/licenses.py` | writes its licenses for About, in the form `titan-about/gen-licenses.py` writes |
| anything else | its units, descriptors, settings files: whatever `install.sh` installs |

The app's own build (`build.sh`) is run by hand, or by whatever builds the personal image,
before the image build; `install.sh` only installs what was built.

## The image build's hook

`userspace/debian/build-slim.sh` sources each `userspace/*/plugin/install.sh`, in name order, after
the system's own programs are in and before Other systems and About are set up. It runs them in
its own shell (`set -euo pipefail`), so a failing command stops the build, and `return 0` leaves
a plug-in out (for instance when its builds aren't there).

- `PLUGINS` chooses: every plug-in found by default, `PLUGINS=0` none, `PLUGINS="a b"` only
  those apps'.
- The community edition (`COMMUNITY=1`) takes no plug-ins, and refuses `PLUGINS` and the phone's
  snapshot (`HARVEST=1`), which would bring a phone's.
- `SCOPE=1` (the quick partial build) runs none.

What a plug-in's `install.sh` has:

| Name | What it is |
|---|---|
| `ROOT` | the image's tree |
| `SUITE` | `trixie` or `bookworm` |
| `PLUGIN`, `PLUGIN_NAME` | the plug-in's directory (`/workspace/userspace/APP`) and its name |
| `put MODE SRC DEST` | installs a file at `DEST` in the image (and lists it as built from source) |
| `build_of NAME` | prints a program's newest build: `out/deb13/NAME` for Debian 13 where there is one, else `out/NAME`; fails when there is none |
| `tile NAME ICON PATH [settings]` | adds a tile on Home (on the Settings page with `settings`) for `PATH`, once |
| `enable UNIT...` | starts units at boot (added to the image's enabled list) |
| `packages PACKAGE...` | installs Debian packages into the image |

## What the system reads from a plug-in

- **Icons**: `/usr/local/share/titan/icons/NAME.png`, named by its tile.
- **Worlds and other systems**: a descriptor in `/usr/local/share/titan/systems/NAME.conf`
  ([worlds.md](worlds.md)); titan-comp and Other systems (titan-systems) read them, and the image
  build puts Other systems' tile in when there is one.
- **Licenses**: `/usr/local/share/titan/licenses/plugins/NAME.json`, read by About
  (titan-about) after pOSidian's own `licenses.json`; its entries' `when` names the plug-in's
  programs, so they show only with them installed.
- **Batched apps**: `/usr/local/share/titan/batch-units.d/NAME.conf`, one unit a line (`UNIT
  pause` for one that closes its connections on SIGUSR1 and opens them on SIGUSR2): with the
  screen off, titan-powerkey keeps those units frozen and gives them a turn every few minutes
  (`titan-phone/src/bin/titan-powerkey.rs`).

## Publishing

A plug-in's directory is synced to its own repository (`tools/publish.py --personal`), never to
pOSidian's (`--userspace` skips every directory listed there).
