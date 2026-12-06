# titan-radio

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

Touch-friendly FM radio for the Titan Pocket (GTK 4, titan-ui), the Rust port
of the Python app of the same name.

Tunes the MT6631 through /dev/fm (fmradio_drv, tuner.rs) and plays it on the loudspeaker the
way titan-radio does: the AFE's FM gain ("Audio FM I2S Volume") is set with tinymix and the
hostless FM route (PCM device 21) is held open with spk-hold; titan-speakerd powers the
speaker amp while it is open. FM bypasses PipeWire.

On Linux 6.12 (card titanpocket) FM plays through PipeWire instead: the CONNSYS I2S is
captured on UL2 (hw:0,3, routed by /etc/udev/rules.d/91-titan-audio.rules) and piped from
arecord into pw-cat, a playback stream "FM radio" on the default sink (the limiter, then the
speaker). Capture and playback run on the AFE's clock, so they don't drift. The volume slider
sets that stream's volume.

The driver powers the FM function down when the last handle on /dev/fm closes, so the radio
plays while this window is open (or until the power button is tapped) and stops when it
closes.

RDS: the driver parses RDS itself; the status timer polls what it read. Shown: the station
name (PS), the radio text, the programme type (RBDS names in the Americas, RDS names
elsewhere) and, for North American stations whose PI code follows NRSC-4, the call letters.

The last frequency, the volume, the favorites, the last scan and the station names RDS
reported are kept in ~/.config/titan-radio/state.json (the Python app's file: the two read
each other's).

Keys: Left/Right step 100 kHz, Up/Down seek, Space power, F favorite.

| | |
|---|---|
| Programs | `titan-radio-gui` |
| Library | no |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
From the project root:  userspace/titan-radio/build.sh  -> out/titan-radio-gui
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
