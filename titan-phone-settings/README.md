# titan-phone-settings

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

![titan-phone-settings](../screenshots/phone-settings.png)

The modem, the SIM and the mobile network (GTK 4, titan-ui), through
ModemManager. The Rust port of the Python app of the same name,
with the same pages and the same ModemManager calls:

  Modem    the modem on or off (titan-modem.service: it holds the phone awake while it
           runs), the radio on or off (flight mode), airplane mode, cellular data and voice
           calls (titan-net), a restart (after changing the SIM), what the modem reports;
           "Call settings": forwarding, call waiting and caller ID with the carrier (calls.rs)
  SIM      unlock with the PIN, or the PUK and a new PIN, the PIN required or not, a new
           PIN; the SIM's identities (shown masked until asked)
  Network  the network found, the preferred modes (4G/3G/2G), a search for networks and a
           manual choice, or automatic; "Cell towers": the serving and neighbour cells with
           everything the modem reports about them
  APN      the data and IMS APNs the phone sets in the modem's table (titan-carrier: the
           provider database and the standards, or /etc/titan/carrier.conf), where each
           came from, and changing them for this SIM's network (titan-net apn)

Turning the radio on makes the phone transmit; every change is the user's tap. Identities
stay on the screen: never logged.

| | |
|---|---|
| Programs | `titan-phone-settings` |
| Library | no |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
From the project root:  userspace/titan-phone-settings/build.sh  -> out/titan-phone-settings
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
