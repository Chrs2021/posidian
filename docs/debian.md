# Debian root filesystem

The phone runs **Debian 13 (trixie, arm64)** since 2026-11-28, as a read-only system image on the
64 GiB `linux` partition (`/dev/sdc43`, label `titanroot`, see [partitioning.md](partitioning.md)),
with systemd as PID 1, on our kernel ("Debian 13" below). The partition's own **Debian 12
(bookworm)** root, described in most of this page, stays as the fallback the ramdisk boots when
the image doesn't come up.
First boot: 2026-10-11 — `systemctl is-system-running` = `running`, no failed
units, ~16 s from kernel start to login (13 s kernel, 3 s userspace).

## Boot flow

1. LK loads our boot image (kernel + initramfs).
2. The initramfs (`userspace/rootfs/init`) sets up the console, the keyboard
   Alt layer and the **USB gadget** (serial `ttyGS0` + NCM network; `titan-usb-storage` later adds
   a mass-storage LUN for the microSD card). The
   gadget lives in the kernel and survives the hand-over.
3. It finds the root by label `titanroot` (fallback: the GPT partition named
   `linux`), shows **"Press Enter within 3 s for the rescue shell"** on the
   screen, runs `fsck.ext4 -p`, mounts it read-write, moves `/dev`, `/proc`,
   `/sys` and `switch_root`s into `/sbin/init` (systemd).
4. Any failure — or pressing Enter — leaves you in the **rescue
   environment**: the old bring-up shell with telnetd/udhcpd on
   172.16.42.1 and shells on tty1 and ttyGS0.

## Access

| How | Details |
|---|---|
| Screen | the Weston desktop starts at boot on tty1 (`titan-desktop.service`, see [desktop.md](desktop.md)); its Terminal is a root shell. If Weston keeps failing, an auto-login root shell takes tty1 instead |
| USB serial | `/dev/cu.usbmodemtitanpocket1`, auto-login as root; `tools/device/sh_cmd.py` works unchanged |
| USB network | phone 172.16.42.1; `systemd-networkd` hands the host 172.16.42.2 by DHCP |
| SSH | `ssh root@172.16.42.1`, **key-only**. Keys in `userspace/debian/authorized_keys` (local, gitignored) are baked in by the build; on a running system edit `/root/.ssh/authorized_keys` |

**Security model:** no password is set for any account; root is locked
(`!*` in `/etc/shadow`), SSH password authentication is off. The auto-login
consoles are a bring-up convenience — anyone holding the phone gets a root
shell. Remove `/etc/systemd/system/{getty@tty1,serial-getty@ttyGS0}.service.d/autologin.conf`
and set a password once the system is in daily use.

## What's in it

`debootstrap --variant=minbase` plus: systemd, udev, dbus, openssh-server,
sudo, networking basics, `alsa-utils`, `evtest`, `i2c-tools`, e2fsprogs,
parted, htop, busybox, locales (en_US.UTF-8), vim-tiny/nano, iw,
wpasupplicant, wireless-regdb, rfkill. ~400 MB.

Board-specific bits (`userspace/debian/overlay/` + copied tools):

| File | Purpose |
|---|---|
| `/etc/fstab` | `LABEL=titanroot / ext4 defaults,noatime` |
| `/etc/systemd/network/50-usb0.network` | static 172.16.42.1/24 + DHCP server for the host |
| `getty@tty1` / `serial-getty@ttyGS0` drop-ins | auto-login |
| `titan-keymap.service` | loads the keyboard's Alt symbols (`/usr/local/bin/titan-keymap`) |
| `titan-wifi.service` + `/usr/local/sbin/titan-wifi-on` | Wi-Fi bring-up (`titan-wmt`, modules, NVRAM, `wlan0`) |
| `/etc/systemd/network/30-wlan0.network`, `/etc/wpa_supplicant/wpa_supplicant-wlan0.conf` | Wi-Fi DHCP + networks |
| `/lib/modules/4.14.186-titanpocket/extra/` | `wmt_drv`, `wmt_chrdev_wifi`, `wlan_drv_gen3` (built by `modules/connectivity/build.sh`) |
| `/usr/local/bin/titan-speaker-test` | speaker test (renamed; Debian's `speaker-test` is the ALSA one) |
| `/usr/local/bin/{spk-hold,tiny*,reboot-bootloader}` | audio helpers, patched tinyalsa, fastboot reboot |
| `/lib/firmware/fs16xx_01s_mono.preset` | speaker amp tuning (from the phone's vendor partition; not redistributable) |
| `/lib/firmware/{WMT_SOC.cfg,ROMv4_be_patch_1_*_hdr.bin,WIFI_RAM_CODE_6759}` | CONNSYS firmware (vendor partition; not redistributable) |
| `/etc/systemd/journald.conf.d/titan.conf` | the journal in RAM, 96 MB ([debugging.md](debugging.md)) |
| `titan-usb-storage.service` + `/usr/local/sbin/titan-usb-storage` | microSD card → `/media/sdcard`, its Pictures and Documents on `~/Pictures` and `~/Documents`, USB mass storage on request ([desktop.md](desktop.md#usb-drive-titan-storage-gui)) |
| `titan-powerkey.service` + `/usr/local/sbin/titan-powerkey` | power key, suspend, volume keys, screenshots ([power.md](power.md)) |
| `/usr/local/bin/titan-mic` | the microphone path ([audio.md](audio.md#microphones)) |
| `titan-charge.service` + `/usr/local/bin/titan-charge` | battery log (`/var/log/titan-charge/`), charge limit, indicator LED ([power.md](power.md#charging)) |
| `/usr/local/lib/python3.11/dist-packages/{titan_ui4,titan_water4,titan_sensors}.py` | the apps' frame and GPU water controls (GTK 4), and the motion sensors ([desktop.md](desktop.md), [hardware.md](hardware.md#motion-sensors)); `titan_ui.py` is the old GTK 3 look |
| `/usr/local/bin/titan-*` | the apps (each documented in [desktop.md](desktop.md#apps)) |

`systemctl reboot bootloader` also reaches fastboot.

## Building and installing

```sh
# build (in the container; ~5-10 min, downloads packages)
container exec titan_build_ubuntu bash /workspace/userspace/debian/build-rootfs.sh
#   -> out/debian-rootfs.tar.gz

# install: boot the phone, press Enter at the 3 s prompt (rescue shell), then
tools/device/install_rootfs.sh                 # extract over existing files
tools/device/install_rootfs.sh out/debian-rootfs.tar.gz --wipe   # fresh install
```

Packages are verified against the official bookworm signing keys in
`userspace/debian/keys/` (fetched from https://ftp-master.debian.org/keys/;
Ubuntu 20.04's `debian-archive-keyring` is too old for bookworm).

Notes:
- **Don't edit `build-rootfs.sh` while it runs** — bash reads scripts
  incrementally; an edit mid-run made it execute garbage once.
- A *rebuilt* rootfs has new SSH host keys, so the Mac will warn about a
  changed host key: `ssh-keygen -R 172.16.42.1`. Reinstalling the same
  tarball keeps them.
- BusyBox `tar` in the initramfs does not restore file capabilities
  (e.g. `ping`'s `cap_net_raw`); irrelevant while everything runs as root.
- Wi-Fi (`wlan0`) comes up at boot via `titan-wifi.service`; add a network
  with `wpa_passphrase` (see [drivers/connectivity.md](drivers/connectivity.md)),
  then `apt` works directly.

## Debian 13 (trixie)

Both root filesystem builds can make Debian 13. The phone has run it since 2026-11-28 as a
system image (`build-slim.sh` with `SUITE=trixie IMAGE=1`, the ramdisk's image mode,
[mainline.md](mainline.md) "Image mode"), with the Debian 12 root kept on the same partition as
the fallback:

```sh
container exec titan_build_ubuntu env SUITE=trixie bash /workspace/userspace/debian/build-rootfs.sh
#   -> out/debian13-rootfs.tar.gz, tree in /tmp/debian13-rootfs
container exec titan_build_ubuntu env SUITE=trixie bash /workspace/userspace/debian/build-slim.sh
```

What Debian 13 brings: GTK 4.18.6, glibc 2.41, systemd 257, PipeWire 1.4.2 with WirePlumber
0.5.8, Mesa 25.0.7, Weston 14.0.2, Python 3.13, Chromium 156, Thunderbird 140 ESR.

What the builds do differently for it:

- **debootstrap:** Ubuntu 20.04's (1.0.118) has no trixie script and can't unpack trixie's
  `base-files`, which carries the merged-`/usr` links itself ("file already exists").
  `userspace/debian/debootstrap.sh` fetches trixie's own (1.0.141) once into
  `/opt/debootstrap-trixie`. Its `.deb` is checked against the trixie index, and the index's hash
  against the `Release` file. That file is signed by the 12/bookworm archive key as well as 13's,
  so `keys/bookworm-keyring.gpg` checks both suites.
- **Packages:** debootstrap's resolver doesn't follow virtual packages (`logind`,
  `dbus-session-bus` and `gir1.2-xlib-2.0` are provided by others in 13). On trixie it makes
  only the base system, and apt installs the list without recommends. Changes to the list:
  - `libzbar0` is `libzbar0t64` (the 64-bit `time_t` transition);
  - `fonts-ibm-plex` moved to contrib;
  - `libglib2.0-bin` (`glib-compile-schemas`) and `rtkit` are listed, because in 13 nothing else
    brings them.

  The slim build maps the phone's package names the same way (`foo` → `foot64` where Debian 13
  renamed it) and builds its no-Python stub against 13's Python.
- **WirePlumber 0.5** doesn't read 0.4's Lua scripts. `overlay/etc/wireplumber/wireplumber.conf.d/`
  holds the same rules in its format: the UCM card and its three nodes, and Bluetooth without
  HSP/HFP. On 13 the Lua directories are left out. WirePlumber 0.5 in the tree reads both
  fragments without an error. The rules haven't met the card yet.
- **Python:** the overlay's modules go to `/usr/local/lib/python3.13/dist-packages`.
- **Weston:** our Weston 10 build (`out/weston-stage`) is Debian 12's, so on 13 the fallback
  desktop is Debian's Weston 14. It ignores the dock and indicator sections of `weston.ini`.
- **The build set:** the tree is also the sysroot the programs' `build.sh` scripts link against.
  Its `-dev` packages had been added to the Debian 12 tree by hand. `build-rootfs.sh` now
  installs them (`SYSROOT_DEV`) after the tarball is made, so the phone's system doesn't carry
  them.

Measured on 2026-11-28 (offline, in the container):

- Every program `build-rootfs.sh` installs in `/usr/local` was built against Debian 12, and all
  of them resolve their libraries and symbols on 13 (`ldd -r`) with no rebuild.
- The slim scoping build (`SCOPE=1`) makes a 533-package, 1,423 MB tree (Debian 12: 540
  packages, 1,331 MB). It reports the same Python leftovers and the same two missing WebKit
  libraries as 12's scoping run.
- **GTK 4.18 has no `GskGLShader`.** GTK removed the old GL renderer in 4.18; its new renderers
  (NGL, Vulkan) don't run GL shader nodes. At first every water control fell back to its CSS
  look. titan-ui and the shell now run their shaders in a GL context of their own
  ([desktop.md](desktop.md), "GTK 4.18 has no `GskGLShader` nodes"). The same binaries draw the
  water on both Debian 12 and 13 (headless screenshots, 2026-11-28).
- **Linking against 13:** the container's binutils 2.34 can't read glibc 2.41's `.relr.dyn`
  sections. The Rust toolchain's own lld can:

  ```
  -C link-arg=-fuse-ld=lld -C link-arg=-B$(rustc --print sysroot)/lib/rustlib/aarch64-unknown-linux-gnu/bin/gcc-ld
  ```

  With that flag and `C=/tmp/debian13-rootfs`, titan-dialer builds, its tests pass in the 13
  chroot, and all its symbols resolve.

Order of the move: programs built against 12 run on 13, but not the other way round. So the
`build.sh` scripts keep linking against the Debian 12 tree until the phone runs 13. Then they move
to `/tmp/debian13-rootfs` with the lld flag. Debian 13 is meant for the 6.12 kernel; it has
not been tried on the vendor 4.14 one.

**On the phone (2026-11-28):**
- The first boot came up in about 30 s to SSH, `systemctl` "running" with no failed unit, `/` the
  EROFS image, the boot count cleared. titan-migrate brought the data over (home, `/root`,
  `/var/lib`, the phone's own `/etc` files), owners matched by name (`pocket` was 1001, is 1000
  now). The modem registered and LTE data came up; Bluetooth and titan-hfp ran; Wi-Fi stayed off,
  as it had been switched.
- **Every GTK 4.18 app crashed** (SIGSEGV while opening the display), titan-shell and titan-ime
  included: GTK binds `zwp_linux_dmabuf_v1` at the version the compositor offers, and Smithay
  offers 6 with feedback, which leaves out `main_device`; GTK's `linux_dmabuf_tranche_done()`
  then appends to a list only `main_device` creates. (GTK 4.8 doesn't read the feedback; the
  nested titan-comp in the headless tests offers version 3.) Found from a core dump with Debian's
  GTK debug symbols. titan-comp now offers version 5
  (`userspace/titan-comp/patches/smithay-0002-dmabuf-v5-for-gtk.patch`); with it the shell, the
  input method and the apps run.
- **No UCM:** the image lacked `alsa-ucm-conf` (ALSA's top-level `ucm.conf`), so PipeWire's card
  fell back to `output:stereo-fallback`: the loudspeaker worked (its node rule still matched),
  the microphones had no source. The package is in the slim list now; with it ACP still offers
  no HiFi profile (its probe can't open the headphones' PCM), so the hand-made loudspeaker sink
  is back ([audio.md](audio.md), "PipeWire on the UCM profile").

- **Corrupted status pill** (fixed): rectangles of the panel's right pill showed the wallpaper
  with no pill, over its glyphs and text. Tested on the phone with a grab every 20 s
  (`out/.pill-ab.sh`; `fbgrab` | `titan-powerkey png`; a pixel count of wallpaper inside the
  pill, 14-27 clean, 200+ corrupted), each setting in a drop-in on `titan-comp.service`:
  corrupted with titan-comp's full redraw (13 of 13 grabs), GTK's (`GSK_DEBUG=full-redraw`, 8 of
  14), both at once, without titan-ui's own GL context (`TITAN_UI_GSK_SHADERS=1`, 11 of 14),
  without the frost behind quick settings, with the pill's drawing areas made textures, with the
  GPU renderer's occlusion culling off (`GSK_GPU_DISABLE=occlusion`); clean with GTK's Cairo
  renderer (`GSK_RENDERER=cairo`, 0 of 9). So GTK 4.18's GPU renderer on Panfrost. The renderer
  is chosen per process, and Home and the lock screen need the GPU, so the bar alone renders
  through a Cairo renderer of its own: `titan-shell/src/cairo_bin.rs` draws its widgets into one
  texture (layout and input stay theirs); clean on the phone (every grab that showed the bar).
- **Camera preview hot pink:** the zero-copy view (gtk4paintablesink, built against GTK 4.8) made
  its GL textures the old way (`gdk_gl_texture_new`, no format, no sync); GTK 4.18 refused them
  and drew (255, 105, 180), its colour for a texture it can't use. Built for GTK 4.14+ (the
  camera's `gtk414` feature, the sink's `gtk_v4_14`: `GdkGLTextureBuilder` with the format and a
  GL sync) against the Debian 13 tree (`SUITE=trixie userspace/titan-camera/build.sh`, into
  `out/deb13/`, which `build-slim.sh` prefers for trixie), the view is right on the phone.
- **Silent earpiece in calls:** titan-ims plays the call through `pw-cat` from a pipe (`-`). PipeWire
  1.4's pw-cat reads standard input as a sound file (libsndfile) unless given `--raw` (0.3 had no
  such option and read it raw), so the player died at every start ("failed to open audio file
  \"-\": Format not recognised", 62 restarts in a 17 s call) and nothing reached the earpiece.
  titan-ims now passes `--raw` when `pw-cat --help` lists it. (FM radio's pipe carries a WAV
  header, which the new pw-cat reads.)
- **Home not redrawing:** a page turn happened but showed only when something else made the
  compositor draw (the Sym key's bar). Headless (llvmpipe) the cube spun right; on the phone,
  hiding `GL_EXT_buffer_storage` from GTK (`MESA_EXTENSION_OVERRIDE=-GL_EXT_buffer_storage`, set
  in `titan-comp.service`, inherited by the shell and its apps) fixed it: GTK 4.18's GPU renderer
  streams its draw data through persistently mapped buffers, which on Panfrost gave it stale
  frames. The status pill's holes stayed with it, so the bar keeps its Cairo renderer.
- **Bar vanishing at an app's close** (titan-comp; not Debian 13's doing): the bar is hidden while
  a full-screen app is on top, and a full-screen app left open behind (the camera) became the
  "top app" as soon as the one over it closed or slid away, for the half second until Home's
  surface mapped (caught on the phone: 5-6 grabs at 0.1 s without the bar, four times in 30 s).
  `bar_hidden()` now also needs Home not coming (`home_asked`, set when Home is asked for and
  cleared when an app is opened or raised) and no launch, close, handover or edge animation;
  `bar_log()` logs each change with what decided it. On the phone the log then showed the bar
  never hidden while it still vanished at a landing: not this rule.
- **No implicit sync in titan-comp:** it used a client's dmabuf as soon as it was attached, while
  GTK 4.18's renderer could still be drawing into it; Mesa 25 on Panfrost doesn't make that wait
  on its own. Likely behind the bar vanishing at an app's landing (the GPU busy) and possibly
  the pill's holes and Home's late frames. titan-comp now adds Smithay's dmabuf blocker to each
  commit (`new_surface` in `handlers.rs`, as anvil does): the commit applies once the buffer's
  fence has signalled. On the phone 2026-11-28, not yet checked by hand.
- **Location wouldn't turn on:** `titan-gps-driver.service` failed ("Module gps_drv not found"),
  and `titan-gnss-open` with it. The image keeps only the modules loaded when the phone was
  harvested (`modules-used.txt`) plus a list loaded on demand; Location and the radio were off
  then, so `gps_drv` and `fmradio_drv` were left out. Both are on that list now (`ONDEMAND` in
  `build-slim.sh`).
- **Gestures over Home** (titan-comp; not Debian 13's doing): with Home showing, the left edge's
  swipe still slid the newest app window (backgrounded behind Home) away and closed it, and a swipe
  up let go without holding asked for Home, which was already there, so only a hold opened the
  bubbles. With Home's layer up (the shell unmaps it when an app shows), the left edge is now
  Home's and a swipe up opens the switcher. From Home no app is lifted as the swipe's card: the
  first fix still lifted the backgrounded app over Home and left no bubble for it. Confirmed on
  the phone by the user (2026-11-28).
- **microSD card not mounted:** the image's `/media` was empty, and its root is read-only, so
  `titan-usb-storage` couldn't mount the card on `/media/sdcard` and retried every second (44 min
  of CPU over the image's first ~2.5 h). `build-slim.sh` now makes `/media/sdcard` in the tree.

Open: the shader path's cost on the phone; the UCM profile under ACP (the headphones' PCM); moving the
`build.sh` scripts to the 13 tree.

## The community edition

`COMMUNITY=1 SUITE=trixie build-slim.sh` builds the image others can have (2026-11-30). It differs
from this phone's own image in three ways.

**Apps left out.** No plug-ins ([plugins.md](plugins.md)): the apps kept in repositories of their
own aren't built for it or put in. Matrix and Muse-ai stay personal: their programs, units, icons
and Home tiles are taken out (`drop-tile.awk` removes a tile from weston.ini by its path). The VPN
(Wi-Fi's VPN tab) stays. `PRIVATE=1`, and the phone's snapshot (`HARVEST=1`, which would bring a
phone's plug-ins), are refused with it.

**No vendor files.** The image carries none of the phone's vendor files; each phone copies its
own from its Android vendor partition, which is still on the phone inside `super`:

| File in /lib/firmware | For | Taken from the vendor partition |
|---|---|---|
| `WMT_SOC.cfg`, `ROMv4_be_patch_1_{0,1}_hdr.bin` | the Wi-Fi/Bluetooth/FM chip | `firmware/`, as is |
| `WIFI_RAM_CODE_6759` | Wi-Fi | `firmware/`, as is |
| `BT_FW.cfg` | Bluetooth | `firmware/`, as is |
| `fm_cust.cfg`, `mt6631_fm_v1_{patch,coeff}.bin` | FM radio | `firmware/`, as is |
| `fs16xx_01s_mono.preset` | the speaker amplifier | `etc/smartpa_params/`, as is |
| `titan/mt6631-gnss-patch.bin` | GPS | inside `lib/libmnl.so`: the patch header's marker and the image's CRC-32 (as `tools/gnss/extract-patch.py`) |
| `titan/venc_rc.bin` | the video encoder | inside `lib/libvcodecdrv.so`: 0x4040 bytes, found by the CRC-32 of their first 64 bytes and of all of them |
| `titan/lsc-ov16880.bin`, `titan/lsc-ov8865.bin` | the cameras' lens shading | inside `lib64/<sensor>_mipi_raw_tuning.so`: the shading NVRAM's 16-byte header (5, 0x298, width << 16 \| 17 << 8 \| 17, height) and its 0x6000-byte tables, as `gen-lsc.py`'s file |
| `titan/dip-ov16880.bin`, `titan/dip-ov8865.bin` | the cameras' colour, gamma, noise reduction and sharpening | made from `lib64/libCamera_<sensor>mipiraw_Scene_{Preview,Capture}.so`'s tables and the ISO levels in `<sensor>_mipi_raw_tuning.so`, redoing what the stock HAL does with them ([camera.md](camera.md), "The tuning as a file the phone makes") |

`titan-vendor-files` (Rust, `userspace/titan-vendor`) finds `vendor` in `super`'s dynamic
partition metadata (one linear extent; on this phone 421 MiB at byte 1,843,396,608 of `super`),
mounts it read-only without journal replay (`ro,noload,loop,offset=,sizelimit=`), copies and
extracts the 15 files into `/var/lib/titan-vendor/firmware` and writes `manifest.json` there.
The image's `/usr/lib/firmware` has links to them. `titan-vendor-files.service` runs it at every
boot before udev and the Wi-Fi start (`boot`: it does nothing once all 15 are there). The source
holds checksums, never bytes of those files. The camera and encoder tables used to need the
libraries run in an emulator (Unicorn); they turned out to be in the libraries as they are. The
cameras' pass-2 tuning still comes from the HAL's arithmetic, redone in Rust.

Checked on this phone (2026-11-30, into a scratch folder): all 13 in 0.3 s (all 15, with the
camera tuning added later that day, also 0.3 s; both tuning files byte for byte the emulation's). The 8 firmware files
are byte for byte the image's, and the GPS patch and encoder code are the ones the phone runs.
Both shading tables are byte for byte what `gen-lsc.py`'s emulation made. The speaker preset
differs from the image's in 28 bytes: the image's came from a downloaded stock firmware
(`build-rootfs.sh`, `Firmware/super_ext`), the new one from the phone's own partition. The
phone's NVRAM (MAC addresses, calibration) was already read from its own partitions at each
boot (`tools/modem/nvcopy.sh`).

The first-boot setup (titan-setup) has a page for them after Welcome, "This phone's files",
where `titan-vendor-files` is installed. It shows each kind as there or missing
(`titan-vendor-files status`), and "Copy again" runs `titan-vendor-files copy` as root (sudoers:
`^copy$`).

**The stock boot logo.** The community release leaves the phone's `logo` partition as it is:
LK shows the stock picture at power-on. Nothing in the community image, in
`COMMUNITY=1 build-slim.sh`, or in `tools/install/posidian-install.py` writes that partition.
Checked 2026-11-30:
- The installer writes only the boot partition (through `fastboot`), the partition table and
  the linux partition.
- The image build puts the splash's files in the root filesystem only.

pOSidian's logo in LK's picture (`userspace/debian/branding/mklogo.py`,
[desktop.md](desktop.md), "The boot logo") is for this phone only. Its output carries the
vendor's other pictures and is never published. The boot splash (`titan-splash`, in the root
filesystem, on at boot) is separate from it.

**Keys.** None of Google's or Apple's: [your-own-keys.md](your-own-keys.md) is the owner's guide
to making them (a Google OAuth client for Accounts; a MusicKit key and Widevine for Music).

**Not shareable yet** (first community build, 2026-11-30, `out/slim-community`, 3.0 GB; checked
in its tree: none of the left-out apps, the vendor files only as links (13 then, 15 since the
camera tuning moved out of the module, below), the copying unit enabled, 585 copyright files, no
SSH keys or VPN configs):
- The image still starts from this phone's harvest (`system.tgz`: 10,485 files without a build in
  the repo, per `harvest-debt.txt`).
- The installer ([install.md](install.md), `tools/install/`) has not run from start to finish on
  a new phone: its read-only helpers and copies were checked on this one (2026-11-30).

**Without the harvest** (2026-12-01). The community build no longer starts from the phone's
snapshot: `HARVEST=0`, its default with `COMMUNITY=1`, leaves `system.tgz` out and takes everything
from the repo instead:
- the lists of packages, enabled units and used modules from `userspace/debian/slim/`;
- the kernel's modules from its own build (`KMODS`, default the build tree's `staging/`), and the
  out-of-tree ones (connectivity, camera, encoder, NFC, Android's camera nodes) from their
  `out612/` builds;
- the programs the snapshot brought from their crates (`out/`) and `userspace/build.sh`'s C
  programs (tinyalsa, the connectivity chip, FM, the speaker);
- the icons, sounds and wallpapers from their generators, the keyboard's word lists from
  `out/titan-ime-dict`;
- libcamera 0.7.2 with our patch and gtk4-layer-shell 1.3.0, newer than Debian 13's, built for
  it by `userspace/debian/build-libs13.sh` into `out/deb13-libs`.
What the snapshot carried and nothing replaces stays out: the old Python versions of programs
since ported to Rust, Weston's files, test tools, 4.14-only drop-ins.

**Personal parts left out.** Besides the apps above: the IR remote with Flipper's IR database
(Flipper-IRDB, whose older entries aren't under its CC0 licence), the EVS codec
(`libtitan-evs.so`: 3GPP's reference code is patent-encumbered, so it is never distributed;
titan-ims calls with AMR-WB without it) and the call voice changer (titan-ims's `voicefx`
feature; the community build's `titan-ims-community` has a stand-in, and the dialer shows no
Voice page).

**Quiet boot.** A release boots quietly in both stages. The boot image is made with `QUIET=1`
(`tools/mainline/mkboot.sh`: `quiet loglevel=3 logo.nologo vt.global_cursor_default=0` in place of
`ignore_loglevel`), and `make-bundle.sh` refuses one without `quiet`. The image's half comes with
`COMMUNITY=1`: systemd shows a unit's status on the screen only when it fails
(`system.conf.d/10-quiet-boot.conf`, `ShowStatus=error`), and the console takes only the kernel's
critical messages once userspace starts (`sysctl.d/20-quiet-console.conf`, `kernel.printk = 3 4 1
3`). The boot image's own AVB footer is ours, unsigned, since 2026-12-01 (docs/mainline.md, "What
LK needs before it hands over"), so it carries nothing of Unihertz's but the header LK expects.

Tested on this phone (2026-12-01, `out/mainline/boot-6.12.118-20-quiet.img` with both files put in
its `/etc` for the test, then taken out and the verbose image flashed back): the text console was
empty after the boot (0 lines; the verbose boot leaves all 45 full of kernel and `[  OK  ]`
lines). The splash ran 7.1 s (215 frames) and stopped when titan-comp took the console. The
system reached `running`, with no failed units and the image's try count cleared.

The camera module no longer carries vendor tables (2026-11-30): its DIP tuning is the
`titan/dip-<sensor>.bin` above, so the image's `titan_camera.ko` is the same for everyone. The
NFC app is Rust since the same day (`titan-nfc-gui`, in `REPO_APPS`, with `titan-nfc` from
`out/titan-nfc`); the community image leaves out the MIFARE Classic key dictionary, which nothing
reads any more.

**Other systems' plug-ins.** Other systems (titan-systems) has Android built in. Any other system
plugs in with a descriptor in `/usr/local/share/titan/systems` (`NAME.conf`: name, icon,
settings, status), installed by that system's own plug-in ([plugins.md](plugins.md)). On an
image-mode phone a hand deploy puts it in `/var/local/share/titan/systems`.

## Known issues / next steps

- MediaTek kernel debug spam is logged at warning level (idle/SPM stats).
- systemd 252 on a 4.14 kernel: works; cgroup v2 controllers newer than 4.14
  (e.g. cpu) are unavailable.
- Give the phone internet over USB (NAT on the Mac) so `apt` works directly.
- Graphical session: fbdev only for now (no GPU acceleration).
