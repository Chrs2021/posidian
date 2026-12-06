# titan-sensord: one owner for the motion and ambient sensors

Status (2026-11-11): built, tested, and installed on the phone (enabled at
boot), with the Python modules and Weston shell that use it (below). Source: `userspace/titan-sensord` (the server, its
protocol and client library `titan_sensors`, and `titan-sensors-cat`).

## Why

On Linux 6.12 every sensor behind the SCP sensor hub is an IIO device of
our `mt6771-scp` driver (`scp-accel`, `scp-gyro`, `scp-magn`, `scp-light`,
`scp-proximity`; [mainline.md](mainline.md)). Until now each program opened
them itself, claiming one of the device's buffers
(`IIO_BUFFER_GET_FD_IOCTL`): `titan_sensors.py` (every Python app's water
through `titan_water4.Slosh`, the compass, the maze, maps), the Rust apps'
water (`titan-ui`), the dialer's proximity and the compositor's bubbles.
That had limits:

- **Four readers per sensor.** The driver gives each device 4 buffers
  (`SCP_BUFFERS`). Several apps with water, the compositor and a tool are
  enough to run out.
- **One rate for all.** The sampling frequency is the device's: the last
  reader to start set it for everyone.
- **The same filters twice.** The tremor-safe motion filter existed in
  Python and in Rust, slightly different.
- **No common power policy.** Each program decided when to stop on screen
  off.
- **The lock screen had no tilt on 6.12:** the Weston shell read 4.14's
  `/dev/m_acc_misc` only.

The SH3001 quirk (the hub powers the accelerometer only through the
gyroscope) turned out to be handled already in the driver, which runs the
gyroscope on the hub whenever either is wanted; readers needn't know.

## What it does

`titan-sensord` (Rust, a single-threaded `poll` loop, no dependencies but
libc) alone holds one buffer of each sensor in use and serves any number of
clients over a Unix socket.

- **Streams:**

  | Stream | What | Units |
  |---|---|---|
  | `acc` | accelerometer | m/s², device axes |
  | `gyro` | gyroscope | rad/s |
  | `mag` | magnetometer (uncalibrated: `MagCal` stays in the client) | uT |
  | `light` | ambient light, on change | lux (x) |
  | `prox` | proximity, on change | x: 0 near, 1 far |
  | `gravity` | 0.4 s low-pass of `acc`; screen form: the screen's up (x right, y down, length at most 1) | m/s² |
  | `motion` | the phone's own motion: what's left of `acc`, low-passed twice at 2.5 Hz, a 0.6 m/s² dead zone on its length, at most 8 m/s² (Slosh's filter); screen form x right, y down | m/s² |
  | `spin` | the gyroscope's turn about the screen's normal, its drift followed while still (3 s), the same low-pass and a 0.12 rad/s dead zone (titan-comp's filter); z, and screen x | rad/s |

  Axes are Android's device axes (x right, y to the top of the screen, z
  out). Times are the IIO timestamps (CLOCK_MONOTONIC, ns).
- **Rates.** A client asks for a rate per stream. Each sensor runs at the
  highest rate any active subscriber wants (50 Hz when none says, at most
  100), and each client gets its own decimation: the sample nearest each
  due time, so the average rate is the one asked for even when it doesn't
  divide the sensor's (20 Hz from 50: 41 readings in 2 s). On-change
  streams are never decimated. A sensor with no active subscriber is off.
- **Power.** While `/run/titan/screen.off` exists (titan-powerkey's screen
  off; checked twice a second) only subscriptions marked `keep` are served
  (the dialer's proximity during a call); sensors nobody else keeps switch
  off. When the screen comes back, paused subscribers of on-change streams
  get the current state again.
- **On-change state.** Before starting the light or proximity buffer the
  server reads the state directly (`in_illuminance_input`,
  `in_proximity_raw`, possible only while none of the device's buffers
  runs) and sends it to each subscriber, flagged initial; after that it
  keeps the last reading. The direct read waits for the hub's next report:
  light answered in 284 ms, proximity held still timed out after the
  driver's 1 s (`READ_TIMEOUT_MS`), since the hub reports it only on
  change. So these two start on a helper thread and the loop goes on
  serving everyone; a proximity whose state couldn't be read is unknown
  until it changes (the dialer then assumes far, as before).
- **Fake readings** (`titan-sensord --fake tilt=X,Y shake=AMP,HZ spin=W
  light=LUX prox=0|1`): the phone held still at a tilt (the screen's up, x
  right, y down), optionally shaken along x and turning, with the light and
  proximity given. Tests and screenshots run the real client path with it.
- `-v` logs subscriptions and sensors switching on and off. SIGTERM removes
  the socket.

Not built (from the design): `heading` and `orientation` streams, and
calibration kept by the server (gyroscope bias, magnetometer iron,
accelerometer scale). `GyroBias`, `MagCal` and `Heading` stay in
`titan_sensors.py`, on top of the raw streams; the accelerometer still
reads several percent off 9.81 (below).

## The socket

`/run/titan-sensors.sock` (`TITAN_SENSORS_SOCK` overrides it, for tests),
`SOCK_SEQPACKET`, mode 0660, group `sensors` if it exists (all apps run as
root today).

- **Client to server: text lines**, one or more per packet:
  `sub STREAM [HZ] [keep]` (HZ 0 or none: the sensor's rate), `unsub
  STREAM`, `rate STREAM HZ`.
- **Server to client: packets of 32-byte records**, little-endian: stream
  id (u8: acc 1, gyro 2, mag 3, light 4, prox 5, gravity 6, motion 7,
  spin 8), flags (u8: 1 the state at subscription, 0x80 the answer to a
  subscription), accuracy (u8, 0), pad, x, y, z (f32), screen x, y (f32),
  time (u64 ns). Every `sub` is answered first by a record with flag 0x80
  and x = 1 (available) or 0 (no such sensor). Python reads a record with
  `struct.Struct("<BBBx5fQ")`. A client that doesn't keep up loses
  readings (sends never block), not its connection.

## Clients

Every client reads through the server when it runs and falls back to the
IIO device itself when it doesn't (or with `TITAN_SENSORS_DIRECT=1`), so
nothing depends on the server being installed:

- **Python, `titan_sensors.Sensor`:** same API (`Sensor("acc", hz=50)`,
  `start`, `read`, `stop`, `fd` for a GLib watch); the server's streams are
  there too (`Sensor("gravity")`). If the server stops, the sensor goes on
  reading directly and its `fd` changes; `Slosh` follows the new fd. The
  compass, maze and maps poll `read()` and need no change.
- **Rust, the `titan_sensors` library** (`userspace/titan-sensord`,
  `Source::open(stream, hz, keep)`): used by `titan-ui` (the Rust apps'
  `Slosh`), `titan-comp` (the switcher's bubbles) and `titan-dialer`
  (proximity, subscribed with `keep`; it takes the state at subscription
  from the server's answer). `Source::read` returns `None` when the server
  went away; the callers open the source again (falling back to the
  device), and the dialer treats it as far so the screen isn't left dark.
- **The Weston lock screen** (`titan-weston.patch`): subscribes to `acc` at
  25 Hz while it's lit; without the server it reads 4.14's
  `/dev/m_acc_misc` as before. This gives it tilt on 6.12.
- **`titan-sensors-cat STREAM[@HZ]... [--keep] [-n COUNT]`** prints
  readings as text, for a look from a shell.

## Measured

In the build container's chroot, with `--fake tilt=0.4,-0.6 shake=3,1
spin=0.8`:

- three Rust clients at once for 2 s: acc at 50 Hz 100 readings, acc and
  gravity at 10 Hz 20 each, motion and spin at 25 Hz 50 each; gravity's
  screen form settled on the tilt; the 1 Hz, 3 m/s² shake came through
  `motion` (peak 2.1 m/s² after the dead zone); spin 0.68 rad/s (0.8 less
  the dead zone); light and proximity each delivered their state, flagged
  initial; every sensor switched off when its last reader left.
- Python and Rust clients together: acc at 50 Hz 100 readings, at 20 Hz 41,
  gravity at 10 Hz 21, Rust acc at 25 Hz 50; proximity's state on
  subscription. Stopping the server: the Python sensor saw it go (`fd`
  -1, no IIO devices in the chroot to fall back to).
- The UI check pages (`userspace/titan-comp/uirender.sh`) with the tilt
  coming from the fake server instead of `TITAN_WATER_TILT`: the Python
  and Rust renders are pixel-identical to each other (`water`, `frame`), and
  `water` is identical to the held-tilt render. On `frame` the glass
  buttons differ from the held render: a glass button redraws for the tilt
  only while its liquid moves, so a tilt that arrives after its first
  frame shows at its next redraw (as before; the held tilt is applied
  before the first frame).

On the phone (6.12, screen on, two apps' water already holding two
accelerometer buffers), the server run from `/tmp` on a test socket, four
`titan-sensors-cat` clients for 3 s:

- each sensor took one more buffer whatever the number of clients
  (accelerometer 3 of the device's buffers in use, the others 1);
- rates per client: acc at 50 Hz 145 readings, acc and gravity at 10 Hz 29
  each, gyro and spin at 25 Hz 73 and 72, mag at 10 Hz 28; the sampling
  frequencies set to 50, 25 and 10 Hz; when the 50 Hz reader left, the
  accelerometer went to 10 Hz;
- |acc| 9.14 m/s² on average at rest (7 % under 9.81: the known
  uncalibrated scale), |mag| 26.4 uT;
- light and proximity sent their states first (flagged initial), then
  changes;
- after the clients left, the server released every buffer (only the two
  apps' accelerometer buffers stayed on).

(In `/sys/bus/iio/devices/*/buffer*/enable` the glob also matches `buffer`,
an alias of `buffer0`: "11000" is one reader.)

Installed (titan-sensord.service enabled; the Python modules, the shared
UI files in `/usr/local/share/titan/ui` and `weston-desktop-shell` updated;
the replaced files kept in `/root/backup-before-sensord-20261111`), then:

- the first install stalled: a proximity subscription timed out, because
  the direct read above blocked the loop for 1 s and the answer came after
  the client's 1 s wait. Fixed as described (helper thread; every
  subscription answered at once). After the fix, a proximity and light
  subscription while a 50 Hz accelerometer client ran: 152 readings in 3 s,
  the largest gap 21 ms.
- the compass app (Python: accelerometer, magnetometer, and its water's
  accelerometer through `Slosh`) ran through the server: one buffer per
  sensor, the server's, while it was open; none after it closed.
- Not checked yet: the lock screen's tilt (it subscribes while lit), the
  pause on screen off, and the Rust dialer's proximity (the phone's dialer
  is still the Python one, which doesn't read proximity).

## Installing

`userspace/titan-sensord/build.sh` builds `out/titan-sensord` and
`out/titan-sensors-cat`; `build-rootfs.sh` installs them
(`/usr/local/sbin`, `/usr/local/bin`) and enables `titan-sensord.service`
(ordered before the desktop). On a running phone: copy the two binaries and
the unit, `systemctl enable --now titan-sensord`, then restart the apps (or
the desktop) so they connect; the updated `titan_sensors.py`,
`titan_water4.py`, the Rust apps, titan-comp and Weston are needed for
them to use it.

## Not chosen

- **iio-sensor-proxy** (freedesktop, D-Bus): coarse orientation, light,
  compass and proximity for desktops. No 50 Hz streams, no motion or
  calibrated gyro, and it expects standard IIO triggers our driver doesn't
  have.
- **D-Bus for the readings:** a broker hop and a message per sample at
  50 Hz per client; the socket is lighter. A D-Bus face for coarse things
  (orientation, light) can sit on top later if a desktop program wants it.

## Next

- `heading` and `orientation` streams, and calibration kept by the server
  (`/var/lib/titan-sensord/calibration`: per-phone data, never committed or
  published), replacing `GyroBias`, `MagCal` and `Heading` in the clients.
- The accelerometer's scale: measure the six orientations once
  (mainline-handoff.md) or learn |g| = 9.81 at rest.
- Python `Slosh` could subscribe to `gravity` and `motion` instead of
  filtering itself (the filter is the same; one less copy).
