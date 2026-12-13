# pOSidian community release 2: release notes

Released 2026-12-12. For the Unihertz Titan Pocket (MT6771, 6 GB, 128 GB). Debian 13 (trixie,
arm64), Linux 6.12.118 with our drivers, our own compositor and apps. Installed beside Android:
Android's system stays, and pOSidian lives on its own partition ([install.md](install.md)).

> **⚠️ No warranty, no responsibility.** pOSidian is an unofficial hobby project. Installing it
> can erase your data or leave the phone unable to start, and you do so entirely at your own
> risk; see [Disclaimer](#disclaimer) below.

> **⚠️ Emergency calls are not supported.** Don't rely on this phone to reach 911, 112 or any
> other emergency number.

Everything below was measured on one Titan Pocket on one carrier. "Untested" means built but
not yet tried on the real thing.

## Changes since release 1

- Group texts and picture messages (MMS) work while the phone is on Wi-Fi: MMS brings mobile data
  up for itself when it isn't, and no longer goes out on the voice (IMS) connection, which has no
  way to the carrier's MMS server. Mobile data must be on in Phone settings.
- Messages names who wrote each message in a group conversation, by contact name where the number
  is a contact. Group messages received before this release have no sender stored.
- Messages has the same look as the other apps (the water frame, panels and buttons).
- USB-C is dual role with USB Power Delivery: the phone can be a USB host. Tested with two hubs
  (USB Ethernet and a radio enumerate): one with its own charger, which charges the phone, and one
  without, which the phone powers (5 V, up to 1.3 A). A powered hub is now detected, and the port
  no longer stops responding after an interrupted suspend.

## What's in it

### System

- Read-only system image (EROFS) with the phone's own state laid over it; an image that fails to
  start three times rolls back to the previous one by itself.
- Installer from a computer: backs up the whole phone first (boot ROM mode), then partitions,
  formats, installs and reboots; an uninstall step returns the phone to Android.
- First-boot setup on the phone: vendor files, Wi-Fi, accounts, screen lock, SSH.
- Vendor firmware (Wi-Fi, Bluetooth, FM, GPS, speaker, camera and encoder tables) is copied
  at first boot from the phone's own Android vendor partition; none ships in the image.
- Quiet boot: the boot logo, then a moving-water splash that fades into the desktop; no text.
- Boot image with an unsigned AVB footer of our own (the bootloader must be unlocked).
- Everything in the image is built from source in this repository, Debian's packages and the
  upstream projects listed in About, which shows their licences.

### Phone

- LTE registration; IPv6 data, IPv4 through 464XLAT.
- VoLTE calls both ways through our own IMS client: earpiece, speaker, caller ID, hold, call
  waiting, merge into a conference, echo cancellation, AMR-WB.
- SMS and MMS both ways; voicemail notification; USSD codes; call settings (forwarding, caller
  ID) over XCAP.
- A call wakes the phone from deep sleep.
- Contacts with CardDAV sync and a call log; Recents and Contacts tabs in the dialer.

### Hardware

| Part | State |
|---|---|
| Display, GPU | 720×720, Mali-G72 (Panfrost, GLES 3.1), 60 fps |
| Touchscreen | yes |
| Keyboard | yes, with an Alt symbol layer and backlight |
| Keyboard touchpad | multitouch; phantom touches from a drifting controller baseline are caught and re-baselined |
| Wi-Fi | 2.4 and 5 GHz; WireGuard VPN |
| Bluetooth | BlueZ; pairing; A2DP audio (AAC); LE |
| Audio | speaker, earpiece, 3.5 mm headphones with plug detection, both microphones; PipeWire |
| FM radio | yes |
| GPS | GPS, GLONASS and BeiDou with our own receiver code (no MediaTek library), about 10–20 m; through gpsd |
| Sensors | accelerometer, gyroscope, magnetometer, light, proximity (screen off near the ear) |
| Cameras | both, through the hardware ISP: preview, stills, noise reduction, sharpening, QR codes |
| Video | H.264 hardware decode (V4L2, up to 1080p) and encode |
| NFC | FIDO security keys over NFC for passkeys in the browser; the NFC app (untested with a tag) |
| Battery | charging with a settable limit, gauge, charge LED |
| Vibration | yes |
| microSD | holds Pictures; lent to a computer as a USB drive on request |
| Power | deep sleep through the SoC's power manager: about 28 mA with the modem registered and VoLTE up, about 23 mA with it stopped |

### Desktop and apps

- titan-comp (Smithay) and titan-shell: Home, lock screen (answers calls, counts texts), power
  menu, quick settings, app switcher; the water interface.
- Input method: word prediction and a symbols and emoji bar.
- Apps (Rust, GTK 4): Phone, Messages, Contacts, Calendar (CalDAV, Google), Mail (IMAP, POP3,
  SMTP), Notes, Accounts, Camera, Photos, Files, Maps, Location, Compass, Clock and alarms,
  Radio, Recorder, Sound, Bluetooth, Wi-Fi (with the VPN), Display (with the screen lock),
  Phone settings (with cell towers), NFC, Music, Web (WebKitGTK, passkeys), Other systems,
  About.
- Sharing with Apple devices over AirDrop (AWDL): experimental.
- Android apps through Waydroid (Android 13): its calls, texts and mobile data go through the
  phone's own service; its cameras come from the phone's (untested in Android). Android itself
  isn't in the image: Android settings downloads it on the phone, with Google's apps or
  without (Settings → Android settings → System); signing in to Google Play needs the device
  registered with Google first (google.com/android/uncertified).

## Limitations

### Not supported

- **Emergency calls.**
- RCS (chat features), video calls, Wi-Fi calling.
- The EVS codec (patent-encumbered): calls use AMR-WB.
- The fingerprint reader: the sensor is identified, but there's no capture or matching. PIN and
  password locks only.

### Known issues

- Tested on one phone and one carrier; other carriers' IMS setups may differ.
- Deep sleep: a rare reset on waking after a long sleep was traced to the CPU's PLLs and is
  fixed in the default settings (none in 100 long sleeps), but everyday use is still being
  confirmed. Screen-off use averages more than the sleep figures because of wakes.
- Camera: fixed sizes; exposure capped at 1/100 s, so it's weak in low light.
- Charging is not characterized beyond the limit and the full-charge reading.
- Video: no HEVC or interlaced decode.
- Bluetooth headset calls (HFP) are built but untested with a headset.
- USB-C with a Mac plugged in after boot: the Mac's power offer comes later than the phone waits,
  so the port resets twice (power drops for about 2 s) and then charges at 3 A without USB PD.
- Music and Google accounts need API keys of your own ([your-own-keys.md](your-own-keys.md)).
- The installer ran from start to finish on one phone; its stock backup (boot ROM mode) and the
  end of its uninstall step (back to Android) haven't run on a phone yet.

### Requirements

- Unlocked bootloader (unlocking erases Android's data); the install also shrinks Android's
  `userdata` by 64 GiB.
- A computer with fastboot, Python 3, pyserial and mtkclient for the install.
- Android stays on the phone but needs its data formatted before it starts again.

## Disclaimer

pOSidian is an unofficial hobby project. It is not affiliated with, endorsed by or supported by
Unihertz, MediaTek, Google or any carrier.

This release is provided "as is", without warranty of any kind, express or implied, including
but not limited to the warranties of merchantability and fitness for a particular purpose, as
set out in the GNU General Public License that covers it (sections 11 and 12 of version 2,
sections 15 and 16 of version 3).

You install and use it entirely at your own risk. Unlocking the bootloader and installing it can
erase your data, void your warranty, break Android on the phone or leave the phone unable to
start. The authors and contributors accept no responsibility or liability for any damage, data
loss, cost, missed or failed calls and messages (including emergency calls), problems with your
carrier, or any other consequence of downloading, installing or using it.
