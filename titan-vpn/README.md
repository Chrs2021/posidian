# titan-vpn

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

Tunnels, on titan-ui (the Rust port of the Python titan-vpn in the overlay).

Lists /etc/wireguard/*.conf, each with its state (the last handshake, bytes in and out) and
two switches: on now (systemd's wg-quick@NAME) and on at boot (the unit enabled). The +
button adds one from a QR code (the config file as text), read with the rear camera through
libcamera and libzbar; it is saved 0600 under the name given. Keys never reach the screen or
a log. The panel shows a shield while a tunnel is up (the shell's status_read_vpn).

| | |
|---|---|
| Programs | `titan-vpn` |
| Library | no |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
From the project root:  userspace/titan-vpn/build.sh  -> out/titan-vpn
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
