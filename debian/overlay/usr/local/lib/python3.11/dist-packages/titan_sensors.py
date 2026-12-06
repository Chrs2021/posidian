"""titan_sensors: the motion, light and proximity sensors of the Titan
Pocket, for our apps.

The accelerometer, gyroscope and magnetometer sit behind MediaTek's sensor
hub (the SCP reads the chips; the kernel's sensors-1.0 framework passes the
readings on). Each has a misc device and a sysfs directory:

    /dev/m_<s>_misc                      packed struct sensor_event records
    /sys/class/sensor/m_<s>_misc/<s>batch   "handle,flag,period_ns,latency_ns"
    /sys/class/sensor/m_<s>_misc/<s>active  write 1/0; reading gives the
                                            divisor to SI units

with <s> acc, gyro or mag. Readings are in Android's device axes: x to the
right, y to the top of the screen, z out of it. Units after the divisor:
m/s^2 (acc, +9.8 on the axis pointing up), rad/s (gyro, counter-clockwise
seen from the axis' tip), uT (mag, calibrated by the hub; status 0-3 is its
accuracy). The divisors read here: acc 1000, gyro 7505747, mag 100. On
Linux the hub reports both the gyro and the magnetometer uncalibrated
(status 0): see GyroBias and MagCal below.

    s = Sensor("acc", hz=50)
    s.start()                 # GLib: GLib.io_add_watch(s.fd, ...); or poll
    for t, (x, y, z), status in s.read(): ...
    s.stop()

Other programs share the same sensor (the shell's lock screen uses the
accelerometer and switches it off when it unlocks), so keep_alive() turns
it back on when no reading came for a while.

The light and proximity sensors ("als", "ps") are behind the hub too, with
two quirks of MediaTek's alsps framework: their batch line needs the real
handle (ID_LIGHT 4, ID_PROXIMITY 7), and alsactive takes "4,1" while
psactive takes a bare "1". Both report only on change. Light comes as x in
lux (0 to 20000, where it saturates); the divisor alsactive reads back is
never set by the hub driver and is ignored. Proximity comes as x = 0 near,
1 far (the framework sends state + 1; undone here). Don't keep_alive() the
proximity sensor: it is quiet for as long as nothing moves.

    light = Sensor("als", hz=5); light.start()
    for t, (lux, _, _), _ in light.read(): ...

On Linux 6.12 the same sensors are IIO devices of our SCP driver
(scp-accel, scp-gyro, scp-magn, scp-light, scp-proximity; docs/mainline.md),
read through the same API. Each device has several buffers, one per reader:
start() claims a free one (IIO_BUFFER_GET_FD_IOCTL), enables its scan
elements and reads samples (x, y, z as s32, then an s64 timestamp; light
and proximity a single s32) scaled by the device's own scale (the
magnetometer's is in gauss, turned into uT here). Timestamps are monotonic.
There is no hub status there (0), and keep_alive() has nothing to do: no
other reader can switch this reader's buffer off.

With titan-sensord running (Linux 6.12; docs/sensord.md), start() reads
through it instead: one server owns each sensor's buffer and serves any
number of readers, each at its own rate, so readers no longer run out of
buffers or set each other's rate. The API is the same (fd is then the
socket's; read() gives the same tuples, the status being the server's
accuracy). Without the server, or with TITAN_SENSORS_DIRECT=1, the sensors
are read directly as above. The server's own streams (gravity, motion, spin)
are there too: Sensor("gravity"), Sensor("motion"), Sensor("spin").

Heading (at the end) is the compass's heading from the accelerometer and the
magnetometer, for apps that only need where the phone points (Maps).
"""

import fcntl
import math
import os
import select
import socket
import struct
import time

EVENT = struct.Struct("<qbbbb6i")       # time_stamp, handle, flush_action,
                                        # status, reserved, word[6]
DATA_ACTION = 0
SYS = "/sys/class/sensor/m_%s_misc/%s%s"
DEV = "/dev/m_%s_misc"
FALLBACK_DIV = {"acc": 1000.0, "gyro": 7505747.0, "mag": 100.0, "als": 1.0, "ps": 1.0}
# the batch line's handle (alsps checks it; the motion sensors ignore it)
HANDLE = {"als": 4, "ps": 7}
ON_CHANGE = ("als", "ps")

# Linux 6.12: IIO devices of our SCP driver
IIO = "/sys/bus/iio/devices"
IIO_NAME = {"acc": "scp-accel", "gyro": "scp-gyro", "mag": "scp-magn",
            "als": "scp-light", "ps": "scp-proximity"}
IIO_TYPE = {"acc": "accel", "gyro": "anglvel", "mag": "magn"}
IIO_BUFFER_GET_FD_IOCTL = 0xc0046991     # _IOWR('i', 0x91, int)
IIO_VECTOR = struct.Struct("<iii4xq")
IIO_SCALAR = struct.Struct("<i4xq")

# titan-sensord (docs/sensord.md): a SOCK_SEQPACKET socket; "sub STREAM HZ"
# lines out, 32-byte records in (stream id, flags, accuracy, pad, x, y, z,
# screen x, y as float32, time in ns)
SENSORD = os.environ.get("TITAN_SENSORS_SOCK", "/run/titan-sensors.sock")
SD_RECORD = struct.Struct("<BBBx5fQ")
SD_STREAM = {"acc": "acc", "gyro": "gyro", "mag": "mag", "als": "light", "ps": "prox",
             "gravity": "gravity", "motion": "motion", "spin": "spin"}
SD_ID = {"acc": 1, "gyro": 2, "mag": 3, "light": 4, "prox": 5, "gravity": 6, "motion": 7,
         "spin": 8}
SD_STATUS = 0x80


def _read(path):
    try:
        with open(path) as f:
            return f.read().strip()
    except OSError:
        return None


def _iio_device(name):
    """the sysfs directory of the IIO device for a sensor, or None"""
    try:
        for d in os.listdir(IIO):
            if _read(os.path.join(IIO, d, "name")) == IIO_NAME[name]:
                return os.path.join(IIO, d)
    except OSError:
        pass
    return None


def _write(path, value):
    try:
        with open(path, "w") as f:
            f.write(value)
        return True
    except OSError:
        return False


class Sensor:
    def __init__(self, name, hz=50):
        self.name = name
        self.period_ns = int(1e9 / hz)
        self.fd = -1
        self.div = FALLBACK_DIV.get(name, 1.0)
        self.last = 0.0          # monotonic time of the last reading
        self.started = 0.0
        self.status = 0
        self.hz = hz
        self.iio = _iio_device(name) if name in IIO_NAME else None     # Linux 6.12
        self.iio_dev_fd = -1
        self.iio_buf = None              # this reader's bufferN directory
        self.sock = None                 # through titan-sensord
        self.keep = False                # titan-sensord: on while the screen is off too

    def available(self):
        return (self.iio is not None or os.path.exists(DEV % self.name)
                or (self.name in SD_STREAM and os.path.exists(SENSORD)))

    def _sd_start(self):
        """subscribe through titan-sensord: False if it isn't running (or
        hasn't this sensor)"""
        if os.environ.get("TITAN_SENSORS_DIRECT") == "1" or self.name not in SD_STREAM:
            return False
        stream = SD_STREAM[self.name]
        try:
            s = socket.socket(socket.AF_UNIX, socket.SOCK_SEQPACKET | socket.SOCK_CLOEXEC)
            s.connect(SENSORD)
            s.send(("sub %s %d%s\n" % (stream, self.hz, " keep" if self.keep else "")).encode())
        except OSError:
            return False
        sid = SD_ID[stream]
        self.early = []
        end = time.monotonic() + 1.0
        while True:                     # the answer: available or not
            left = end - time.monotonic()
            if left <= 0 or not select.select([s], [], [], left)[0]:
                s.close()
                return False
            try:
                buf = s.recv(SD_RECORD.size * 256)
            except OSError:
                buf = b""
            if not buf:
                s.close()
                return False
            ok = None
            for i in range(len(buf) // SD_RECORD.size):
                r = SD_RECORD.unpack_from(buf, i * SD_RECORD.size)
                if r[0] == sid and r[1] & SD_STATUS:
                    ok = r[3] != 0
                else:
                    self.early.append(r)
            if ok is not None:
                break
        if not ok:
            s.close()
            return False
        s.setblocking(False)
        self.sock = s
        self.fd = s.fileno()
        self.div = 1.0
        self.started = self.last = time.monotonic()
        return True

    def _sd_read(self):
        out, recs = [], self.early
        self.early = []
        while True:
            try:
                buf = self.sock.recv(SD_RECORD.size * 256)
            except (BlockingIOError, InterruptedError):
                break
            except OSError:
                buf = b""
            if not buf:                 # the server went away
                self._sd_lost()
                break
            for i in range(len(buf) // SD_RECORD.size):
                recs.append(SD_RECORD.unpack_from(buf, i * SD_RECORD.size))
        for sid, flags, acc, x, y, z, _sx, _sy, t in recs:
            if flags & SD_STATUS:
                continue
            out.append((t / 1e9, (x, y, z), acc))
            self.status = acc
        if out:
            self.last = time.monotonic()
        return out

    def _sd_lost(self):
        """the server stopped: carry on reading directly if possible (the fd
        changes: a caller watching it sees the old one hang up)"""
        self.sock.close()
        self.sock = None
        self.fd = -1
        if self.iio is not None:
            self._iio_start()

    def _iio_start(self):
        """claim a free buffer of the IIO device and start it"""
        dev = "/dev/" + os.path.basename(self.iio)
        try:
            self.iio_dev_fd = os.open(dev, os.O_RDONLY | os.O_CLOEXEC)
        except OSError:
            return False
        for i in range(8):
            arg = struct.pack("i", i)
            try:
                arg = fcntl.ioctl(self.iio_dev_fd, IIO_BUFFER_GET_FD_IOCTL, arg)
            except OSError:
                continue            # in use, or no such buffer
            self.fd = struct.unpack("i", arg)[0]
            self.iio_buf = os.path.join(self.iio, "buffer%d" % i)
            break
        # the device node is exclusive while open: close it, so the next
        # reader can claim its own buffer (the buffer's fd stays valid)
        os.close(self.iio_dev_fd)
        self.iio_dev_fd = -1
        if self.fd < 0:
            return False
        os.set_blocking(self.fd, False)
        for f in os.listdir(self.iio_buf):
            if f.endswith("_en"):
                _write(os.path.join(self.iio_buf, f), "1")
        _write(os.path.join(self.iio, "current_timestamp_clock"), "monotonic")
        if self.name in IIO_TYPE:
            t = IIO_TYPE[self.name]
            _write(os.path.join(self.iio, "in_%s_sampling_frequency" % t), "%d" % self.hz)
            scale = float(_read(os.path.join(self.iio, "in_%s_scale" % t)) or 0)
            self.div = 1 / (scale * (100 if self.name == "mag" else 1)) if scale else self.div
        else:
            self.div = 1.0
        _write(os.path.join(self.iio_buf, "length"), "256")   # the default 2 drops samples
        if not _write(os.path.join(self.iio_buf, "enable"), "1"):
            self.stop()
            return False
        self.started = self.last = time.monotonic()
        return True

    def _iio_read(self):
        out = []
        rec = IIO_SCALAR if self.name in ON_CHANGE else IIO_VECTOR
        while True:
            try:
                buf = os.read(self.fd, rec.size * 32)
            except OSError:
                break
            if not buf:
                break
            for i in range(len(buf) // rec.size):
                v = rec.unpack_from(buf, i * rec.size)
                d = self.div
                if rec is IIO_SCALAR:
                    out.append((v[1] / 1e9, (v[0] / d, 0.0, 0.0), 0))
                else:
                    out.append((v[3] / 1e9, (v[0] / d, v[1] / d, v[2] / d), 0))
            if len(buf) < rec.size * 32:
                break
        if out:
            self.last = time.monotonic()
        return out

    def _sys(self, attr, value):
        return _write(SYS % (self.name, self.name, attr), value)

    def _active(self, on):
        if self.name == "als":
            return self._sys("active", "%d,%d" % (HANDLE["als"], on))
        return self._sys("active", "%d" % on)

    def _enable(self):
        self._sys("batch", "%d,0,%d,0" % (HANDLE.get(self.name, 0), self.period_ns))
        self._active(1)

    def start(self):
        if self.fd >= 0:
            return True
        if self._sd_start():
            return True
        if self.iio:
            return self._iio_start()
        try:
            self.fd = os.open(DEV % self.name, os.O_RDONLY | os.O_NONBLOCK | os.O_CLOEXEC)
        except OSError:
            self.fd = -1
            return False
        if self.name not in ON_CHANGE:
            try:
                with open(SYS % (self.name, self.name, "active")) as f:
                    div = float(f.read().strip())
                if div > 0:
                    self.div = div
            except (OSError, ValueError):
                pass
        self._enable()
        self.started = self.last = time.monotonic()
        return True

    def stop(self):
        if self.sock is not None:
            self.sock.close()
            self.sock = None
            self.fd = -1
            return
        if self.iio:
            if self.iio_buf:
                _write(os.path.join(self.iio_buf, "enable"), "0")
                self.iio_buf = None
            for fd in (self.fd, self.iio_dev_fd):
                if fd >= 0:
                    os.close(fd)
            self.fd = self.iio_dev_fd = -1
            return
        if self.fd < 0:
            return
        self._active(0)
        os.close(self.fd)
        self.fd = -1

    def keep_alive(self, quiet=0.6):
        """Turn the sensor on again when it went quiet (another program
        switched it off)."""
        if self.iio or self.sock is not None:
            return
        if self.fd >= 0 and time.monotonic() - self.last > quiet:
            self._enable()
            self.last = time.monotonic()

    def read(self):
        """The readings waiting: a list of (timestamp_s, (x, y, z), status)."""
        out = []
        if self.fd < 0:
            return out
        if self.sock is not None:
            return self._sd_read()
        if self.iio:
            return self._iio_read()
        while True:
            try:
                buf = os.read(self.fd, EVENT.size * 32)
            except BlockingIOError:
                break
            except OSError:
                break
            if not buf:
                break
            for i in range(len(buf) // EVENT.size):
                ts, _h, action, status, _r, x, y, z, _a, _b, _c = EVENT.unpack_from(buf, i * EVENT.size)
                if action != DATA_ACTION:
                    continue
                if self.name == "ps":
                    x -= 1
                elif self.name != "als" and x == 0 and y == 0 and z == 0:
                    continue
                d = self.div
                out.append((ts / 1e9, (x / d, y / d, z / d), status))
                self.status = status
            if len(buf) < EVENT.size * 32:
                break
        if out:
            self.last = time.monotonic()
        return out


def screen_off():
    """titan-powerkey's flag: the panel is blanked."""
    return os.path.exists("/run/titan/screen.off")


# ---- calibration ----
#
# The hub calibrates neither sensor on Linux (status stays 0): Android's HAL
# loaded the factory calibration from NVRAM. At rest the gyro reads several
# degrees per second, and the magnetometer's hard-iron offset puts the
# field's centre ~50 uT away from zero. Both are measured here instead and
# kept in ~/.local/share/titan-sensors/.

STATE = os.path.expanduser("~/.local/share/titan-sensors")
GYRO_SETTLE = 0.6       # s after starting: the gyro's first readings swing


def _load(name):
    import json
    try:
        with open(os.path.join(STATE, name)) as f:
            return json.load(f)
    except (OSError, ValueError):
        return None


def _save(name, data):
    import json
    try:
        os.makedirs(STATE, exist_ok=True)
        p = os.path.join(STATE, name)
        with open(p + ".tmp", "w") as f:
            json.dump(data, f)
        os.replace(p + ".tmp", p)
    except OSError:
        pass


class GyroBias:
    """The gyro's zero offset, learned while the phone lies still: when the
    rate stays within a band around its own recent mean for 0.4 s, that
    mean (slowly) becomes the bias."""

    def __init__(self):
        saved = _load("gyro.json")
        self.b = tuple(saved["bias"]) if saved else (0.0, 0.0, 0.0)
        self.learned = saved is not None
        self.win = []
        self.still = False

    def feed(self, ts, w):
        self.win.append((ts, w))
        while self.win and ts - self.win[0][0] > 0.4:
            self.win.pop(0)
        if len(self.win) < 20:
            self.still = False
            return
        n = len(self.win)
        mean = [sum(v[i] for _, v in self.win) / n for i in range(3)]
        spread = max(abs(v[i] - mean[i]) for _, v in self.win for i in range(3))
        self.still = spread < 0.04 and all(abs(m) < 0.35 for m in mean)
        if self.still:
            k = 0.05 if self.learned else 0.3
            self.b = tuple(o + k * (m - o) for o, m in zip(self.b, mean))
            self.learned = True

    def correct(self, w):
        return (w[0] - self.b[0], w[1] - self.b[1], w[2] - self.b[2])

    def save(self):
        if self.learned:
            _save("gyro.json", {"bias": list(self.b)})


class MagCal:
    """The magnetometer's hard-iron offset: a sphere fitted (least squares)
    to readings from many directions. Turning the phone through a figure
    eight gathers them; the fit is kept when it is tight."""

    MIN_POINTS = 40

    def __init__(self):
        saved = _load("mag.json")
        self.c = tuple(saved["centre"]) if saved else None
        self.r = saved["radius"] if saved else None
        self.pts = []
        self.fit_err = None

    def calibrated(self):
        return self.c is not None

    def coverage(self):
        """0..1: how much of the sphere the gathered points cover (by octant
        and axis, roughly)."""
        if not self.pts:
            return 0.0
        n = len(self.pts)
        cx = [sum(p[i] for p in self.pts) / n for i in range(3)]
        oct_ = {tuple(p[i] > cx[i] for i in range(3)) for p in self.pts}
        return min(1.0, len(oct_) / 8 * min(1.0, n / self.MIN_POINTS))

    def feed(self, m):
        for p in self.pts:
            if sum((a - b) ** 2 for a, b in zip(p, m)) < 36.0:     # 6 uT apart
                return
        self.pts.append(m)
        if len(self.pts) > 300:
            self.pts.pop(0)
        if len(self.pts) >= self.MIN_POINTS and len(self.pts) % 5 == 0 and self.coverage() >= 0.99:
            self._fit()

    def _fit(self):
        # |m|^2 = 2 m.c + k: linear in (c, k); normal equations, 4x4
        A = [[0.0] * 5 for _ in range(4)]
        for x, y, z in self.pts:
            row = (2 * x, 2 * y, 2 * z, 1.0)
            rhs = x * x + y * y + z * z
            for i in range(4):
                for j in range(4):
                    A[i][j] += row[i] * row[j]
                A[i][4] += row[i] * rhs
        for i in range(4):
            piv = max(range(i, 4), key=lambda r: abs(A[r][i]))
            if abs(A[piv][i]) < 1e-9:
                return
            A[i], A[piv] = A[piv], A[i]
            for r in range(4):
                if r != i:
                    f = A[r][i] / A[i][i]
                    for c in range(i, 5):
                        A[r][c] -= f * A[i][c]
        c = tuple(A[i][4] / A[i][i] for i in range(3))
        k = A[3][4] / A[3][3]
        r2 = k + sum(v * v for v in c)
        if r2 <= 0:
            return
        r = r2 ** 0.5
        err = (sum((sum((p[i] - c[i]) ** 2 for i in range(3)) ** 0.5 - r) ** 2
                   for p in self.pts) / len(self.pts)) ** 0.5
        self.fit_err = err
        if 15 < r < 90 and err < 0.08 * r:
            self.c, self.r = c, r
            _save("mag.json", {"centre": list(c), "radius": r})

    def correct(self, m):
        """The reading with the offset taken off, unless the hub has already
        done it: during a session it may start applying its own calibration
        while still reporting status 0. Whichever version's strength stays
        closer to the fitted field's wins (low-passed, so it doesn't flicker)."""
        if self.c is None:
            return m
        fit = (m[0] - self.c[0], m[1] - self.c[1], m[2] - self.c[2])
        e_raw = abs(sum(v * v for v in m) ** 0.5 - self.r)
        e_fit = abs(sum(v * v for v in fit) ** 0.5 - self.r)
        self.err_raw = getattr(self, "err_raw", e_raw) * 0.9 + 0.1 * e_raw
        self.err_fit = getattr(self, "err_fit", e_fit) * 0.9 + 0.1 * e_fit
        self.using_fit = self.err_fit <= self.err_raw
        return fit if self.using_fit else m

    def restart(self):
        self.pts = []
        self.fit_err = None


# ---- heading ----

def _cross(a, b):
    return (a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0])


def _norm(v):
    m = sum(c * c for c in v) ** 0.5
    return tuple(c / m for c in v) if m > 1e-9 else None


class Heading:
    """Where the phone points, for apps (titan-compass's heading): tilt-
    compensated, as Android's getRotationMatrix (east = field x gravity,
    north = gravity x east). The top edge's direction while the phone is
    fairly flat, the camera's when it's upright (55-125 degrees of tilt,
    with hysteresis; face down is the top edge again). Degrees clockwise
    from magnetic north: add the declination for true north.

        h = Heading(); h.start()
        deg = h.update()          # each frame: reads what's waiting; None
                                  # without data
        h.stop()

    quality() doesn't take a calibration on trust: a saved fit goes stale
    when the phone's own magnetism changes (a case, a magnet: 15 uT off on
    2026-10-30), and the hub's "calibrated" output still carried an 8 uT
    offset then. Corrected readings must be about as strong as the fitted
    field, and their angle to gravity (the dip) must stay put as the phone
    turns: Earth's field makes the same angle with gravity however the
    phone is held, a leftover offset doesn't.
    """

    STRENGTH_TOL = (0.08, 0.12)     # corrected |B| off the fit's by this fraction:
                                    # good again below the first, stale above the second
    STILL = 0.3             # m/s^2: a reading this close to the smoothed gravity is held still
    DIP_SPREAD = 8.0        # deg: the dip's spread across orientations, at most
    APART = math.cos(math.radians(20))      # orientations this far apart count

    def __init__(self, hz=50):
        self.acc = Sensor("acc", hz=hz)
        self.mag = Sensor("mag", hz=hz)
        self.cal = MagCal()
        self.g = None           # gravity, smoothed (device axes, m/s^2)
        self.m = None           # field, smoothed (uT)
        self.mode = "top"       # "top" edge or "back" (camera) points
        self.tilt = 0.0
        self.hub = False        # the readings are the hub's calibrated ones
        self.seen = []          # (field direction, dip) from distinct orientations
        self.steady = None      # the dip stays put: True, False, None (not known yet)
        self.still = False      # the last accelerometer reading had no hand acceleration in it
        self.strong = True      # the corrected field is as strong as the fit says

    def available(self):
        return self.mag.available() and self.acc.available()

    def start(self):
        self.acc.start()
        self.mag.start()

    def stop(self):
        self.acc.stop()
        self.mag.stop()

    def update(self):
        """read what's waiting; the heading, or None"""
        self.acc.keep_alive()
        self.mag.keep_alive()
        for _t, a, _s in self.acc.read():
            self.g = a if self.g is None else tuple(o + 0.2 * (n - o) for o, n in zip(self.g, a))
            self.still = sum((x - y) ** 2 for x, y in zip(a, self.g)) ** 0.5 < self.STILL
        for _t, b, st in self.mag.read():
            hub = st >= 2
            c = self.cal.c
            if not hub:                     # the hub's own calibration isn't there
                self.cal.feed(b)
                b = self.cal.correct(b)
            if hub != self.hub or self.cal.c != c:      # another correction: start over
                self.hub, self.seen, self.steady, self.m = hub, [], None, None
            self.m = b if self.m is None else tuple(o + 0.2 * (n - o) for o, n in zip(self.m, b))
        self._check_dip()
        return self.heading()

    def _check_dip(self):
        """note the dip in each new orientation (held still, no hand
        acceleration), new when the field points 20 degrees or more away
        from every one seen (in the phone's frame: any turn does that,
        turning on the spot included); steady once three or more agree"""
        if self.g is None or self.m is None:
            return
        gn = sum(c * c for c in self.g) ** 0.5
        f = sum(c * c for c in self.m) ** 0.5
        if not self.still or gn < 1.0 or f < 1e-6:
            return
        A = tuple(c / gn for c in self.g)
        F = tuple(c / f for c in self.m)
        if any(sum(a * b for a, b in zip(F, s)) > self.APART for s, _ in self.seen):
            return
        dip = math.degrees(math.asin(max(-1.0, min(1.0, -sum(a * b for a, b in zip(A, F))))))
        self.seen = (self.seen + [(F, dip)])[-24:]
        if len(self.seen) >= 3:
            d = [x for _, x in self.seen]
            mu = sum(d) / len(d)
            self.steady = (sum((x - mu) ** 2 for x in d) / len(d)) ** 0.5 <= self.DIP_SPREAD

    def heading(self):
        if self.g is None or self.m is None:
            return None
        A = _norm(self.g)
        H = _norm(_cross(self.m, self.g))   # east
        if A is None or H is None:
            return None
        M = _cross(A, H)                    # north
        self.tilt = math.degrees(math.acos(max(-1.0, min(1.0, A[2]))))
        if self.mode == "top" and 55 < self.tilt < 125:
            self.mode = "back"
        elif self.mode == "back" and not 45 < self.tilt < 135:
            self.mode = "top"
        if self.mode == "top":
            e, n = H[1], M[1]
        else:
            e, n = -H[2], -M[2]
        return math.degrees(math.atan2(e, n)) % 360

    def quality(self):
        """0 (unreliable) .. 3 (good). A dip that wanders as the phone turns
        is 0 whatever claims a calibration; otherwise the hub's accuracy when
        it calibrates, else MagCal's fit if the field is as strong as it
        says (1 if not: stale)."""
        if self.steady is False:
            return 0
        if self.hub:
            return self.mag.status
        if not self.cal.calibrated():
            return 0
        if self.m is not None:
            off = abs(sum(c * c for c in self.m) ** 0.5 - self.cal.r) / self.cal.r
            if off > self.STRENGTH_TOL[1]:
                self.strong = False
            elif off < self.STRENGTH_TOL[0]:
                self.strong = True
        return 3 if self.strong else 1

    def disturbed(self):
        """a magnet or steel nearby: Earth's horizontal field is 12 uT or
        more outside the polar regions, its total 20-70 uT"""
        if self.m is None or self.g is None:
            return False
        A = _norm(self.g)
        if A is None:
            return False
        up = sum(a * b for a, b in zip(self.m, A))
        f = sum(c * c for c in self.m) ** 0.5
        hz = max(0.0, f * f - up * up) ** 0.5
        return hz < 12 or not 20 <= f <= 70
