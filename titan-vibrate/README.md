# titan-vibrate

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

The vibration motor of the Titan Pocket.

  titan-vibrate                 a short tick
  titan-vibrate MS              one pulse of MS milliseconds
  titan-vibrate ON,OFF,ON,...   a pattern: pulse, pause, pulse, ... (ms)
  titan-vibrate NAME            tick, click, double, heartbeat, notify, long
  titan-vibrate stop            stop a pulse in progress
  titan-vibrate --for KIND ...  what it's for (ui, notification, call, alarm): Do not disturb
                                (titan-dnd) silences notification and call buzzes; without
                                --for it's the phone's own feedback and always buzzes

The motor hangs off the MT6358 PMIC's VIBR LDO, driven by MediaTek's
vibrator driver through the LED class (/sys/class/leds/vibrator):
`duration` takes milliseconds, writing 1 to `activate` starts a pulse
that a kernel timer ends, and `activate` reads 1 while it runs. The
driver stretches pulses shorter than the device tree's vib_timer (25 ms)
to 25 ms and caps them at 15 s. The strength (vib_vol, the LDO voltage)
is fixed by the device tree. Patterns are timed here; the command
returns when the pattern is done.

On Linux 6.12 the LDO is upstream's regulator-haptic, an input device
with force feedback ("regulator-haptic", FF_RUMBLE): a pulse is a rumble
effect of that length, uploaded (EVIOCSFF) and played (an EV_FF event).
An effect lives as long as the file that uploaded it, so the command
holds the device until its pattern ends, and `stop` ends the other
titan-vibrate processes.

| | |
|---|---|
| Programs | `titan-vibrate` |
| Library | no |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
the project root:  userspace/titan-vibrate/build.sh   -> out/titan-vibrate
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
