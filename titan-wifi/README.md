# titan-wifi

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

![titan-wifi](../screenshots/wifi.png)

Touch-friendly Wi-Fi setup for the Titan Pocket, on titan-ui (the Rust port of
the Python titan-wifi-gui in the overlay).

Talks to wpa_supplicant (wpa_supplicant@wlan0.service) over its control socket, the same
protocol wpa_cli uses. Networks joined here are saved with SAVE_CONFIG to
/etc/wpa_supplicant/wpa_supplicant-wlan0.conf, so they reconnect at boot; systemd-networkd
does DHCP.

WPA2 passphrases are stored only as the derived 256-bit PSK (what wpa_passphrase prints),
never in plain text. WPA3-only (SAE) networks need the passphrase itself, so for those it is
stored as sae_password.

A second tab, VPN (vpn.rs: once its own app, titan-vpn), lists the WireGuard tunnels; run as
titan-vpn (a link to this) the app opens on it.

| | |
|---|---|
| Programs | `titan-wifi-gui` |
| Library | no |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
From the project root:  userspace/titan-wifi/build.sh  -> out/titan-wifi-gui
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
