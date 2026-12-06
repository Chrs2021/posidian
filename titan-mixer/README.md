# titan-mixer

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

The Sound app for the Titan Pocket (GTK 4, titan-ui), the Rust port of the Python
app of the same name.

One row per app that is playing sound (a PipeWire playback stream), with a volume slider and
a mute button, plus an "All apps" row for the loudspeaker sink. Rows come and go live as apps
start and stop sound.

Talks to PipeWire through its PulseAudio interface with pactl: `pactl subscribe` for change
events, `pactl -f json list` to read, `pactl set-*` to change. WirePlumber remembers each
app's volume and mute by app name, so a setting sticks across restarts of the app.

"All apps" is the speaker level: the amp's gain, shared with the volume keys (titan-powerkey)
and the panel's volume indicator through /var/lib/titan-audio/volume, so all three always
agree, and it also sets the FM radio's loudness. Muting sets it to 0 (the indicator shows a
cross); unmute goes back to the level before. PipeWire's own sink volume stays at 100%.

"Earpiece" is the level calls play at on the earpiece: the codec's handset gain (MT6358
"Handset Volume", -10..+8 dB in 1 dB steps). titan-ims keeps it in
/var/lib/titan-ims/earpiece-db and sets it when a call starts; the slider sends it
{"cmd": "volume", "db": n}, which keeps it and, in a call on the earpiece, sets the gain at
once. The volume keys step it by 2 dB in a call, and the slider follows the file.

"Output" picks where sound plays: the phone (its speaker, or the headphones while the jack is
in use) or a connected Bluetooth audio device. The pick becomes PipeWire's default sink and
the apps playing now move to it; WirePlumber remembers it, and falls back to the phone when
the device goes. It shows only while there is more than one place to choose. A pick moves
the apps that were following the old default; an app sent somewhere of its own stays there.

Each app's row has a "›" button: the app's own page, with its volume and mute and "Play on",
where that app alone plays (pactl move-sink-input; WirePlumber remembers it per app, its
restore-target). The row says where the app plays while there's a choice.

A Bluetooth row's "›" button opens the device's page: its volume and mute, and for AirPods
their noise control (Noise Cancellation, Transparency, Adaptive, Off) and batteries, over
Apple's accessory protocol (AAP: L2CAP PSM 0x1001, as documented by the LibrePods project),
open only while the page is.

"Bluetooth" shows only while a Bluetooth audio device (headphones, a headset, a speaker) is
connected: one row per device, its PipeWire sink's volume and mute (PipeWire passes the
volume on to the device when it takes AVRCP absolute volume). BlueZ (bluetoothd, the system
bus) says which devices are connected and are for audio; PipeWire's BlueZ plugin makes the
sinks. A device with no sink yet still gets its row, with the slider off and the reason
under it.

| | |
|---|---|
| Programs | `titan-mixer` |
| Library | no |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
From the project root:  userspace/titan-mixer/build.sh  -> out/titan-mixer
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
