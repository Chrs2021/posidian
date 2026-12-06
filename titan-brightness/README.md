# titan-brightness

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

Screen brightness for the Titan Pocket.

  titan-brightness              print the level (1-100 %)
  titan-brightness set N        set and remember the level
  titan-brightness up|down [N]  step it (default 10)
  titan-brightness apply        re-apply the saved level (boot, screen on)

The level is kept in /var/lib/titan-display/brightness (the Display app
watches it). The screen is dimmed by the display PWM (DISP_PWM0, through
/sys/class/leds/lcd-backlight, 0-255 scaled to a 10-bit high time) feeding
the MT6370 backlight driver, and on this board the PWM is **inverted**:
a longer high time is darker, 255 is black. The bootloader leaves about
12 % duty (lcd 31), the normal brightness. The level maps to luminance on
a perceptual curve with a floor, so 1 % is dim but never black.

One write was seen not to reach the hardware, so the PWM register is read
back through /dev/mem and the write retried if needed.

On Linux 6.12 there is no lcd-backlight LED: upstream pwm-backlight
(/sys/class/backlight/backlight, 0-1023) sets the same high time
directly, so the level is written there with the same mapping.

| | |
|---|---|
| Programs | `titan-brightness` |
| Library | no |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
the project root:  userspace/titan-brightness/build.sh   -> out/titan-brightness
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
