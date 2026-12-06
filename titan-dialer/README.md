# titan-dialer

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

![titan-dialer](../screenshots/dialer.png)

The phone. A keypad, voice calls and USSD codes, replacing the Python
titan-dialer (docs/modem.md, "Phone apps"); the same behaviour, plus the proximity sensor.

- A number calls it: through titan-ims (VoLTE) while it's registered, else ModemManager's
  Voice interface. A code that starts with * or # and ends with # is USSD (through titan-ims
  over IMS while it's registered, else ModemManager's Ussd); the network's answer is shown,
  and a menu's reply goes back in the same session. *#06# shows the IMEI,
  on the screen only.
- Calls: hang up, answer or decline, mute, the output (the loudspeaker, or a Bluetooth
  headset through titan-hfp: Headset, Phone, Speaker), DTMF from the keypad. titan-ims
  has its calls' sound; ModemManager calls get titan-call-audio while active.
- Incoming calls ring here (a quiet tone, the vibration motor); titan-call-watch starts the
  app when one comes in.
- Proximity: while a call is up on the earpiece (dialing, ringing out or active; not on the
  loudspeaker or a headset, not while one rings in), holding the phone to the ear darkens the
  panel and the app ignores touches; taking it away lights it again (src/proximity.rs).
- Emergency numbers: 911 and 112, and the list the network gives the modem (+CEN2), which
  titan-ims keeps in EMERGENCY_LIST.
- Recents and Contacts (src/people.rs): the call log titan-call-watch keeps and the contacts
  (titan-contacts, synced with the Accounts app's accounts over CardDAV); a number that's a
  contact's shows their name on the keypad and on the call screen.
- The look is titan-ui's (the app frame, glass buttons, the water theme), as the other apps.

| | |
|---|---|
| Programs | `titan-dialer` |
| Library | no |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
tree. From the project root:  userspace/titan-dialer/build.sh  -> out/titan-dialer
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
