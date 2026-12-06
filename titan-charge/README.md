# titan-charge

<!-- written by userspace/gen-readmes.py from the crate's own doc comment -->

Battery and charging for the Titan Pocket: a log, a charge
limit and the indicator LED.

Every 10 s it reads the battery (the OZ8806 gauge), the charger and a few
temperatures.

**Charge limit** (/var/lib/titan-charge/limit, 50-100, default 100: none):
at the limit charging stops and the phone runs from USB; it resumes at
the limit minus RESUME_GAP. The switch is MediaTek's charger manager's
`cmd_discharging` (/proc/mtk_battery_cmd/current_cmd: "0 1" stops, "0 0"
charges). Its own smart-charging limit (sc_tuisoc) would work off
MediaTek's battery percentage, which is -1 here: the gauge is the OZ8806.
On Linux 6.12 the switch is the charger's `charge_behaviour`
(/sys/class/power_supply/mt6370-charger: "inhibit-charge" stops, "auto"
charges), which our mt6370-charger combines with its temperature stop.
Unplugging clears the hold, so the next plug-in starts charging. The hold
also needs the cell above HOLD_MIN_MV, so a wrong percentage can't keep
an empty battery from charging.

**LED** (MT6370 RGB: led1 red, led2 green, led3 blue, as the stock lights
HAL maps them): red while charging, green when full or held at the limit,
a short red flash every 2 s below LOW % on battery (the chip's own PWM
blink: no wake-ups; on 6.12 the timer trigger, which upstream's
leds-mt6370-rgb hands to the same hardware blink), off otherwise.

**Log**: a CSV line to /var/log/titan-charge/YYYY-MM.csv

  - when the battery percentage changes (event `pct`),
  - on plugging in and out (`plug`, `unplug`),
  - every minute while plugged in (`tick`), so the whole charge curve is
    there, the constant-voltage tail after 100 % included,
  - once at start (`start`).

While asleep (suspend to RAM) nothing runs; the first reading after a wake
catches up. A charge or a discharge is a few hundred lines, so the flash
barely notices. Each line is written and flushed on its own: a crash
loses at most the line being written.

Events also `hold` and `resume` (the limit).

Columns: time (local), event, plugged (0/1), status (the gauge's), percent,
voltage_mV, current_mA (positive = charging), temp_C (battery),
charge_mAh (gauge), vbus_mV (charger input), input_limit_mA (USB
CURRENT_MAX: 500 on a computer's port), mtk_status, mtk_percent (MediaTek's
own battery view, which the charger framework uses), charger_C, soc_C,
screen (on/off).

  titan-charge               the service
  titan-charge status        one reading, the limit and the hold state
  titan-charge limit [N]     show or set the charge limit (100: none)

| | |
|---|---|
| Programs | `titan-charge` |
| Library | no |
| License | GPL-2.0-or-later |

## Building

From the project root (in the `titan_build_ubuntu` container's Debian tree):

```
the project root:  userspace/titan-charge/build.sh   -> out/titan-charge
```

Source: `src/main.rs` and the rest of `src/`. This README is written from its doc comment by `userspace/gen-readmes.py`.
