# titan-hfp

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

Bluetooth headsets for calls. The phone's side of the Hands-Free Profile (the
Audio Gateway), between a headset and titan-ims, which has the calls and their sound.

- **The profile:** registered with BlueZ (ProfileManager1, the HFP AG UUID, RFCOMM channel
  13); bluetoothd hands over each headset's RFCOMM socket (Profile1.NewConnection).
- **The control channel** (at.rs): the service level connection, then the headset's buttons
  (answer, decline, hang up, redial, hold, DTMF) become titan-ims commands, and the calls'
  states go back as indicators, RING with the number, call waiting, volume.
- **The voice link** (sco.rs): opened when a call is up (or dialing) and a headset is
  connected, after codec negotiation (mSBC when both sides have it, else CVSD); closed when
  the calls end, the user picks another output, or the headset hands the sound back. titan-ims
  is told `bt-audio` and moves the call's sound to the BTCVSD PCM (its bt.rs).

titan-ims's socket: this sends `bt` (headset name), `bt-audio` and the call commands, and
reads its `call`/`status` events, `bt-want` (the dialer's output choice) and `bt-volume`
(the volume keys). Runs as root beside bluetoothd (titan-hfp.service).

| | |
|---|---|
| Programs | `titan-hfp` |
| Library | no |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
userspace/titan-hfp/build.sh   -> out/titan-hfp/titan-hfp
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
