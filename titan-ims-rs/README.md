# titan-ims (Rust)

An IMS client for voice over LTE: SIP registration over IPsec, VoLTE calls and
SMS, with the sound on the AP. The Rust rewrite of the Python
`titan-ims` (`userspace/debian/overlay/usr/local/sbin/titan-ims`); same
behaviour, same control socket. Background and the protocol are in
[docs/modem.md](../../docs/modem.md), "IMS".

Its own crate, not part of `titan-phone`, because it links differently: it is a
**glibc dynamic** binary (~0.7 MB), where the `titan-phone` services are static
musl. It `dlopen`s the AMR codec libraries and `libsqlite3` at runtime (as the
Python did with `ctypes`), so it depends on nothing but glibc and `libdl` and
the build needs no codec libraries. Everything else is the standard library plus
small C calls; it shells out to `mmcli`, `gdbus`, `amixer`, `ip` and `pactl`.

## Modules

| file | what |
|---|---|
| `util.rs` | log, run programs, randomness, MD5, base64, JSON (parse/dump matching Python's `json`), SIP text helpers |
| `net.rs` | IPv6 sockets bound to the IMS interface (options set before `bind`), `poll` |
| `modem.rs` | AT channels, the SIM's ISIM over `AT+CGLA`, the IMS PDN, the identities |
| `codec.rs` | AMR / AMR-WB through `opencore-amr` and `vo-amrwbenc` (`dlopen`), RFC 4867 packing |
| `sms.rs` | GSM 7-bit, TS 23.040 TPDUs, TS 24.011 RP, the SQLite message store (`libsqlite3` via `dlopen`) |
| `ussd.rs` | USSD over IMS (TS 24.390): the dialstring URI, the multipart `INVITE` body, `<ussd-data>` documents; the session is in `ua.rs` |
| `sip.rs` | the message parser, SDP, the IPsec SAs (`Xfrm`, `ip xfrm`), the per-call record |
| `media.rs` | RTP, the jitter buffer, audio routing, the earpiece gain and in-call volume |
| `ua.rs` | the SIP user agent: registration (AKA + IPsec), calls, SMS, USSD sessions, the control socket, the event loop |
| `main.rs` | the service: bring up the PDN, read the identities, register, run; `titan-ims ussd CODE`, the command-line USSD client |

The SIM performs its own authentication. `modem.rs` only relays the
`AUTHENTICATE` APDU to the SIM and hands the CK/IK the SIM returns to the
kernel's IPsec; no key material is computed here (beyond the standard SIP digest).

## Build

Cross-compiled in the `titan_build_ubuntu` container for
`aarch64-unknown-linux-gnu` (needs `libc6-dev-arm64-cross`). From the project
root:

```bash
userspace/titan-ims-rs/build.sh    # runs the tests, then builds -> out/titan-ims/titan-ims
```

## Deploy and roll back

The binary has the same CLI (`titan-ims run`) and control socket as the Python
one, so it drops into `titan-ims.service` unchanged.

```bash
# back up the Python one, then install the Rust binary
ssh root@172.16.42.1 'cp -f /usr/local/sbin/titan-ims /usr/local/lib/titan-py/titan-ims'
scp out/titan-ims/titan-ims root@172.16.42.1:/usr/local/sbin/titan-ims
ssh root@172.16.42.1 'systemctl restart titan-ims'

# roll back to Python
ssh root@172.16.42.1 'cp -f /usr/local/lib/titan-py/titan-ims /usr/local/sbin/titan-ims && systemctl restart titan-ims'
```

`build-rootfs.sh` installs the **Python** version until the Rust one has carried
calls for a while; it is not yet wired into the image.

## Status

Registration verified on the phone (2026-11-06): the bearer comes up, the SIM's
AKA challenge runs, IPsec is negotiated (hmac-sha-1-96 / aes-cbc), it registers
for 3600 s and answers the control socket, with identities masked in the log.
It has since carried a real incoming call (earpiece audio, jitter buffer 0
dropped / 0 player restarts) and SMS both ways. It is the running service on the
test phone; `build-rootfs.sh` still installs the Python one until the Rust one
has run longer.

## Hygiene

Identities, keys, addresses and SIP bodies are never logged — only status lines
and the headers in `SAFE_HEADERS`. The message store (`/var/lib/titan-ims/`,
mode 600) and the per-phone earpiece level stay on the phone. Do not commit
anything that carries an IMSI/IMEI/ICCID/number.
