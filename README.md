# pOSidian

The userspace of a clean Linux system for the Unihertz Titan Pocket (MediaTek MT6771): no
Android userspace, no Halium or libhybris. The kernel (MediaTek's 4.14 tree, our drivers and the
Linux 6.12 port) is in its own repository, TitanPocket-OpenLinux; this one holds everything that
runs on top of it.

## Screenshots

Rendered without a phone (`userspace/titan-comp/app-shots.sh`: the compositor nested in a headless
Weston, each app with an empty home folder), at the phone's 720×720.

<table>
<tr><td align="center"><img src="screenshots/home.png" width="200" alt="Home"><br>Home</td><td align="center"><img src="screenshots/dialer.png" width="200" alt="Phone"><br>Phone</td><td align="center"><img src="screenshots/messages.png" width="200" alt="Messages"><br>Messages</td><td align="center"><img src="screenshots/calendar.png" width="200" alt="Calendar"><br>Calendar</td></tr>
<tr><td align="center"><img src="screenshots/clock.png" width="200" alt="Clock"><br>Clock</td><td align="center"><img src="screenshots/notes.png" width="200" alt="Notes"><br>Notes</td><td align="center"><img src="screenshots/mail.png" width="200" alt="Mail"><br>Mail</td><td align="center"><img src="screenshots/accounts.png" width="200" alt="Accounts"><br>Accounts</td></tr>
<tr><td align="center"><img src="screenshots/photos.png" width="200" alt="Photos"><br>Photos</td><td align="center"><img src="screenshots/files.png" width="200" alt="Files"><br>Files</td><td align="center"><img src="screenshots/compass.png" width="200" alt="Compass"><br>Compass</td><td align="center"><img src="screenshots/maze.png" width="200" alt="Maze"><br>Maze</td></tr>
<tr><td align="center"><img src="screenshots/display.png" width="200" alt="Display"><br>Display</td><td align="center"><img src="screenshots/wifi.png" width="200" alt="Wi-Fi"><br>Wi-Fi</td><td align="center"><img src="screenshots/phone-settings.png" width="200" alt="Phone settings"><br>Phone settings</td><td align="center"><img src="screenshots/nfc.png" width="200" alt="NFC"><br>NFC</td></tr>
<tr><td align="center"><img src="screenshots/power-menu.png" width="200" alt="Power menu"><br>Power menu</td><td align="center"><img src="screenshots/setup.png" width="200" alt="First-boot setup"><br>First-boot setup</td><td align="center"><img src="screenshots/about.png" width="200" alt="About"><br>About</td></tr>
</table>

## Apps, services and libraries

Each crate has a README from its own doc comment (`gen-readmes.py`), with how it builds.

| Crate | What it is |
|---|---|
| [titan-about](titan-about/README.md) | About, on the Settings page (titan-ui) |
| [titan-account](titan-account/README.md) | The accounts the Accounts app (titan-accounts) keeps for Mail, Calendar and Notes, in one place (account),… |
| [titan-accounts](titan-accounts/README.md) | Accounts, on Home's Settings page (GTK 4, titan-ui) |
| [titan-airdrop](titan-airdrop/README.md) | One AirDrop session on the Titan Pocket, for titan-share (or a shell) |
| [titan-auth](titan-auth/README.md) | The screen lock's secret (a PIN or a password) and, later, the fingerprint |
| [titan-battery](titan-battery/README.md) | The Titan Pocket's Battery app, on titan-ui (the Rust port of the Python titan-battery-gui in the overlay) |
| [titan-bluetooth](titan-bluetooth/README.md) | Bluetooth for the Titan Pocket (GTK 4, titan-ui): switch it on and off, be visible to nearby devices, scan… |
| [titan-brightness](titan-brightness/README.md) | Screen brightness for the Titan Pocket |
| [titan-calendar](titan-calendar/README.md) | A calendar for the Titan Pocket (GTK 4, titan-ui) that syncs with Google Calendar and CalDAV servers… |
| [titan-camera](titan-camera/README.md) | The camera app for the Titan Pocket in Rust (GTK 4 + GStreamer), replacing the Python titan-camera-gui |
| [titan-carrier](titan-carrier/README.md) | What differs between carriers, found from the SIM's MCC and MNC, so the phone stack (titan-ims,… |
| [titan-charge](titan-charge/README.md) | Battery and charging for the Titan Pocket: a log, a charge limit and the indicator LED |
| [titan-clock](titan-clock/README.md) | Alarms and a world clock for the Titan Pocket (GTK 4, titan-ui) |
| [titan-comp](titan-comp/README.md) | The Titan Pocket's Wayland compositor |
| [titan-compass](titan-compass/README.md) | A compass with the GPS beside it, on titan-ui (the Rust port of the Python titan-compass in the overlay) |
| [titan-contacts](titan-contacts/README.md) | The phone's contacts and call log, shared by the phone app (titan-dialer), Messages, Calendar's birthdays… |
| [titan-dialer](titan-dialer/README.md) | The phone |
| [titan-dnd](titan-dnd/README.md) | Do not disturb (docs/desktop.md, "Do not disturb"): one state for the whole phone, and the rules every… |
| [titan-files](titan-files/README.md) | Files for the Titan Pocket (GTK 4, titan-ui) |
| [titan-gallery](titan-gallery/README.md) | The photo gallery for the Titan Pocket, on titan-ui (the Rust port of the Python titan-gallery in the overlay) |
| [titan-glance](titan-glance/README.md) | Glance pills: how an app puts a line of status on Home ("2 new messages", "FM 99.5 · playing"), the… |
| [titan-gnss-open](titan-gnss-open/README.md) | GPS positions for gpsd with no libmnl (docs/gnss-open.md) |
| [titan-gnss](titan-gnss/README.md) | GNSS for the Titan Pocket, through MediaTek's engine |
| [titan-gps](titan-gps/README.md) | An open driver for the Titan Pocket's GNSS receiver (the MT6631's, on /dev/stpgps), to replace MediaTek's… |
| [titan-hfp](titan-hfp/README.md) | Bluetooth headsets for calls |
| [titan-ime](titan-ime/README.md) | The Titan Pocket's input method (GTK 4, titan-ui, a layer surface) |
| [titan-ims-rs](titan-ims-rs/README.md) | An IMS client for voice over LTE |
| [titan-input](titan-input/README.md) | The Titan Pocket's keyboard settings, on titan-ui (the Rust port of the Python titan-input in the overlay) |
| [titan-ir](titan-ir/README.md) | Infrared remote for the Titan Pocket |
| [titan-kbd](titan-kbd/README.md) | Keyboard backlight for the Titan Pocket |
| [titan-location](titan-location/README.md) | The Titan Pocket's Location app, on titan-ui (the Rust port of the Python app in the overlay, which is no… |
| [titan-lock-settings](titan-lock-settings/README.md) | Screen lock, on the Settings page |
| [titan-mail](titan-mail/README.md) | Mail for the Titan Pocket (GTK 4, titan-ui) |
| [titan-maps](titan-maps/README.md) | A map with the phone on it, on titan-ui (the Rust port of the Python titan-maps in the overlay) |
| [titan-maze](titan-maze/README.md) | Tilt the phone to roll a drop of water through a maze, on titan-ui (the Rust port of the Python titan-maze… |
| [titan-messages](titan-messages/README.md) | Text messages for the Titan Pocket, and a proof of concept for GTK apps in Rust beside the Python ones |
| [titan-mixer](titan-mixer/README.md) | The Sound app for the Titan Pocket (GTK 4, titan-ui), the Rust port of the Python app of the same name |
| [titan-mnld](titan-mnld/README.md) | An open replacement for MediaTek's `mnld`, the GNSS daemon around MediaTek's closed navigation engine… |
| [titan-music](titan-music/README.md) | Apple Music, YouTube Music and Spotify for the Titan Pocket (GTK 4, titan-ui) |
| [titan-nfc-gui](titan-nfc-gui/README.md) | NFC for the Titan Pocket (GTK 4, titan-ui), the port of the Python app |
| [titan-nfc](titan-nfc/README.md) | NFC for the Titan Pocket (STMicro ST21NFC, NCI over I2C) |
| [titan-notes](titan-notes/README.md) | Notes for the Titan Pocket (GTK 4, titan-ui) |
| [titan-pad](titan-pad/README.md) | The keyboard touchpad without a display: its event device and frames of contacts (pad), and telling… |
| [titan-phone-settings](titan-phone-settings/README.md) | The modem, the SIM and the mobile network (GTK 4, titan-ui), through ModemManager |
| [titan-phone](titan-phone/README.md) | What the phone's services share |
| [titan-power-menu](titan-power-menu/README.md) | The power menu as an app, on titan-ui (the Rust port of the Python titan-power-menu in the overlay) |
| [titan-radio](titan-radio/README.md) | Touch-friendly FM radio for the Titan Pocket (GTK 4, titan-ui), the Rust port of the Python app of the… |
| [titan-recorder](titan-recorder/README.md) | The voice recorder for the Titan Pocket, on titan-ui (the Rust port of the Python titan-recorder in the… |
| [titan-remote](titan-remote/README.md) | The touch-friendly universal IR remote for the Titan Pocket, on titan-ui (the Rust port of the Python… |
| [titan-sensord](titan-sensord/README.md) | Titan-sensord's protocol and client (docs/sensord.md), and the IIO reading it shares with the programs… |
| [titan-session](titan-session/README.md) | The session's user, for the services that run as root (docs/desktop.md, "The session user") |
| [titan-setup](titan-setup/README.md) | The Titan Pocket's first-boot setup, on titan-ui |
| [titan-share](titan-share/README.md) | The Titan Pocket's share sheet (GTK 4, titan-ui), and AirDrop receiving |
| [titan-shell](titan-shell/README.md) | The Titan Pocket's shell on titan-comp: the top bar, Home, the lock screen, the power menu and quick settings |
| [titan-splash](titan-splash/README.md) | The boot splash |
| [titan-storage](titan-storage/README.md) | The Titan Pocket's USB drive app, on titan-ui (the Rust port of the Python titan-storage-gui in the overlay) |
| [titan-systems](titan-systems/README.md) | Other systems, on the Settings page (titan-ui) |
| [titan-timezone](titan-timezone/README.md) | The Titan Pocket's time zone picker, on titan-ui (the Rust port of the Python titan-timezone in the overlay) |
| [titan-touchpad](titan-touchpad/README.md) | A test of the keyboard's touchpad (GTK 4, titan-ui) |
| [titan-ui](titan-ui/README.md) | The Titan Pocket's app frame and water controls for GTK 4 apps in Rust, a port of titan_ui4.py and… |
| [titan-vcam](titan-vcam/README.md) | Feeds the titan_vcam kernel module's MJPEG camera nodes (modules/vcam), which Android in Waydroid takes as… |
| [titan-vendor](titan-vendor/README.md) | The phone's own vendor files into /var/lib/titan-vendor/firmware (lib.rs says which and how), from the… |
| [titan-vibrate](titan-vibrate/README.md) | The vibration motor of the Titan Pocket |
| [titan-vpn](titan-vpn/README.md) | Tunnels, on titan-ui (the Rust port of the Python titan-vpn in the overlay) |
| [titan-wakelog](titan-wakelog/README.md) | What wakes the Titan Pocket from sleep, wake by wake, in everyday use |
| [titan-wallpaper](titan-wallpaper/README.md) | Display settings for the Titan Pocket, on titan-ui (the Rust port of the Python titan-wallpaper in the… |
| [titan-waydroid](titan-waydroid/README.md) | Android (Waydroid's LXC container) on the Titan Pocket, a Rust port of Waydroid 1.6.3's host side |
| [titan-web](titan-web/README.md) | The Titan Pocket's browser (GTK 4, titan-ui) around Chromium |
| [titan-webauthn](titan-webauthn/README.md) | WebAuthn (passkeys and security keys) for WebKitGTK apps, which WebKitGTK itself lacks (WebKit bug 205350) |
| [titan-webkit](titan-webkit/README.md) | The Web browser on WebKitGTK 6, on titan-ui |
| [titan-wifi](titan-wifi/README.md) | Touch-friendly Wi-Fi setup for the Titan Pocket, on titan-ui (the Rust port of the Python titan-wifi-gui… |

## Layout

| Path | What |
|---|---|
| `titan-comp/` | the compositor (Smithay): DRM/KMS on the display, the app switcher, session lock, idle, the glass-of-water backdrop |
| `titan-shell/` | the shell (GTK 4, layer shell): the top bar, Home, the lock screen, the power menu, glance pills |
| `titan-ui/` | the shared widgets: water and glass controls, the app frame, tilt |
| `titan-*/` | apps and services: phone (modem, IMS calls and SMS), dialer, messages, camera, sensors, GNSS, NFC, IR, charging, keyboard, vibration, brightness |
| `src/` | small C programs (the connectivity chip, FM, Wi-Fi commands, the speaker) and hardware smoke tests |
| `debian/` | the Debian 12 rootfs build (`build-rootfs.sh`) and its overlay: services, Python apps and libraries, configuration |
| `weston/` | the Weston patch the desktop runs on until titan-comp replaces it |
| `libcamera/`, `third_party/` | patched upstream pieces (tinyalsa vendored; e2fsprogs fetched by `third_party/fetch.sh`) |
| `rootfs/` | the early initramfs shell |
| `tools/` | phone-side tools: power measurement, phone, modem, GNSS; the installer (`tools/install/`, guide in `docs/install.md`) and the GPT tool it uses |
| `docs/` | the desktop, userspace, Debian, power-testing, sensor server, install, own-keys docs and the release notes |
| `screenshots/` | the screenshots above |

Building: `docs/userspace.md` and `docs/debian.md`; the Rust programs build in the
`titan_build_ubuntu` container against the Debian rootfs (each crate's `build.sh`).

This repository is synced from the working tree by `tools/publish.py --userspace`.

## Disclaimer

pOSidian is an unofficial hobby project, not affiliated with or endorsed by Unihertz, MediaTek,
Google or any carrier. It comes with no warranty of any kind (see the GPL's sections on that),
and you install and use it entirely at your own risk: installing can erase your data or leave
the phone unable to start, and emergency calls are not supported. The authors and contributors
accept no responsibility for any damage, data loss or other consequence of using it. The full
text is in the [release notes](docs/release-notes.md#disclaimer).

## License

pOSidian's own programs are free software under the GNU General Public License, version 2 or
(at your option) any later version ([LICENSE](LICENSE)), except `titan-airdrop` and
`titan-waydroid`, which are GPL-3.0-or-later ([LICENSE-GPL-3](LICENSE-GPL-3)); each crate's
`Cargo.toml` says which. Third-party code keeps its own license (`third_party/tinyalsa`: BSD-3-Clause;
the trees `third_party/fetch.sh` downloads: theirs).
