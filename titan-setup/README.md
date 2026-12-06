# titan-setup

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

![titan-setup](../screenshots/setup.png)

The Titan Pocket's first-boot setup, on titan-ui.

A fresh phone's first session: titan-shell starts it before Home when there's no done marker
(/var/lib/titan-setup/done) and no titan-migrate marker; it then checks for the state a fresh
phone wouldn't have (titan_setup::not_wanted) and, finding some, writes the marker and leaves.
Full screen, one page at a time, each one skippable, each doing its work through the app
or tool that already does it:

1. Welcome.
1b. This phone's files (the community edition, where titan-vendor-files is): the vendor files
   the phone copied from its own Android vendor partition at first boot (Wi-Fi, Bluetooth,
   FM, GPS, speaker, camera, video), each kind there or not, from `titan-vendor-files status`;
   "Copy again" runs `titan-vendor-files copy` (root, through sudo). Where the image carries
   the files itself there's no such page.
2. Wi-Fi: the Wi-Fi app (titan-wifi-gui) opens over the page; the page shows what
   wpa_supplicant says (wpa_cli).
3. Time zone: a guess from the serving cell's country code (titan-cellloc's report), else
   the SIM's (titan-ims' status), the country from mobile-broadband-provider-info and its
   zones from tzdata, nearest the cell estimate first if titan-cellloc has one; set as
   titan-timezone sets it (timedatectl), or the Time zone app for another.
4. Screen lock: a PIN or password through titan-authd (the titan-auth library, as Screen
   lock does).
5. Accounts: the Accounts app (`titan-accounts --add`); the page counts its accounts.
6. Privacy and radios: Location (titan-location), Bluetooth (titan-bt and bluetooth, as
   quick settings switches it) and Mobile data (titan-net cell), as they are now; nothing
   changes unless switched here.
7. Developer access: SSH takes keys only and a fresh image has none. Keys from GitHub (the
   user's public .keys), pasted, or a .pub file on the SD card, added by titan-setup-ssh
   (root, through sudo, once) which turns SSH on; or SSH off.
8. Done: what was set; the marker written.

The SIM PIN isn't asked for: titan-ims' control socket has no command for it (private notes).

    titan-setup [--first-boot] [--force] [--mock] [--windowed] [--page N]

--first-boot  (the shell's) exit at once where it isn't wanted, writing the marker if the
              phone has state; exit 3 if another copy runs
--force       run whatever the markers say (to try it on a set-up phone)
--mock        change nothing (also TITAN_SETUP_MOCK=1): commands are logged, not run, no
              marker; daemons' answers come from TITAN_SETUP_WIFI (an SSID, or empty),
              TITAN_SETUP_RADIOS (location=1,bt=0,cell=0), TITAN_SETUP_SSH (titan-setup-ssh's
              status JSON), TITAN_SETUP_SIM (titan-ims' status JSON), TITAN_SETUP_VENDOR
              (titan-vendor-files' status JSON; set, the phone's-files page is there)
--windowed    not full screen
--page N      open on page N (0-7, 0-8 with the phone's-files page; screenshots)

TITAN_SETUP_ROOT reads the files (markers, tzdata, the cell report) under another root.

| | |
|---|---|
| Programs | `titan-setup`, `titan-setup-ssh` |
| Library | yes, used by other crates |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
userspace/titan-setup/build.sh                -> out/titan-setup, out/titan-setup-ssh  (Debian 12)
SUITE=trixie userspace/titan-setup/build.sh   -> out/deb13/...  (Debian 13; linked with the
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
