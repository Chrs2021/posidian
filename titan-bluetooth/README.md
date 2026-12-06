# titan-bluetooth

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

Bluetooth for the Titan Pocket (GTK 4, titan-ui): switch it on and off,
be visible to nearby devices, scan for them, pair, connect, disconnect and forget.

It drives BlueZ (bluetoothd, hci0 from titan-bt) over the system bus with gio's own D-Bus
(bluez.rs), and while it is open it is BlueZ's default pairing agent with the
KeyboardDisplay capability, so every pairing method works: it shows a passkey for a keyboard
to type (and how many digits it has typed), asks for a PIN for older devices, shows a
six-digit code to compare for phones and computers, and asks before an unknown device pairs
or uses a service. Paired devices are made trusted, so they reconnect without asking.

Off and on are what quick settings' switch does: titan-bt and bluetooth stopped or started
(the controller is then powered). Visible lasts VISIBLE_S (BlueZ's DiscoverableTimeout);
a scan stops after SCAN_S, and while pairing the scan is stopped (one radio).

The phone's name (what others see) and a paired device's are changed on their own page.

Keys: S scan, V visible, Esc back (and No on a question), Return Yes (Save on the name page).

| | |
|---|---|
| Programs | `titan-bluetooth` |
| Library | no |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
From the project root:  userspace/titan-bluetooth/build.sh  -> out/titan-bluetooth
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
