#!/usr/bin/env python3
"""fliprec.py: record the desktop's launch and edge-close animations frame by frame.

A virtual touchscreen (uinput) taps a Home tile, waits for the app, then swipes in from the left
edge past 90 %; meanwhile every frame titan-comp draws is saved (its grab flag,
/run/titan/comp.grab: the next frame drawn is written to the path it names), with the time it
came, to OUT (default /run/flip-rec). Frames come only when something changes on screen.
Run on the phone as root, on Home:  python3 fliprec.py [TAP_X TAP_Y] [OUT]
"""
import fcntl, os, struct, sys, threading, time

W = H = 720
TAP = (int(sys.argv[1]), int(sys.argv[2])) if len(sys.argv) > 2 else (444, 437)  # Clock
OUT = sys.argv[3] if len(sys.argv) > 3 else "/run/flip-rec"
GRAB = "/run/titan/comp.grab"

UI_SET_EVBIT, UI_SET_KEYBIT, UI_SET_ABSBIT, UI_SET_PROPBIT = 0x40045564, 0x40045565, 0x40045567, 0x4004556E
UI_DEV_CREATE, UI_DEV_DESTROY = 0x5501, 0x5502
EV_SYN, EV_KEY, EV_ABS = 0, 1, 3
BTN_TOUCH = 0x14A
ABS_X, ABS_Y, ABS_MT_SLOT, ABS_MT_POSITION_X, ABS_MT_POSITION_Y, ABS_MT_TRACKING_ID = 0, 1, 0x2F, 0x35, 0x36, 0x39
INPUT_PROP_DIRECT = 1


class Touch:
    def __init__(self):
        self.fd = os.open("/dev/uinput", os.O_WRONLY | os.O_NONBLOCK)
        for ev in (EV_SYN, EV_KEY, EV_ABS):
            fcntl.ioctl(self.fd, UI_SET_EVBIT, ev)
        fcntl.ioctl(self.fd, UI_SET_KEYBIT, BTN_TOUCH)
        fcntl.ioctl(self.fd, UI_SET_PROPBIT, INPUT_PROP_DIRECT)
        absmax, absmin = [0] * 64, [0] * 64
        for code, mx in ((ABS_X, W - 1), (ABS_Y, H - 1), (ABS_MT_POSITION_X, W - 1), (ABS_MT_POSITION_Y, H - 1),
                         (ABS_MT_SLOT, 0), (ABS_MT_TRACKING_ID, 65535)):
            fcntl.ioctl(self.fd, UI_SET_ABSBIT, code)
            absmax[code] = mx
        dev = struct.pack("80sHHHHI", b"fliprec touch", 0x06, 0x1234, 0x5678, 1, 0)
        dev += struct.pack("64i", *absmax) + struct.pack("64i", *absmin) + struct.pack("64i", *([0] * 64)) + struct.pack("64i", *([0] * 64))
        os.write(self.fd, dev)
        fcntl.ioctl(self.fd, UI_DEV_CREATE)
        self.tid = 0

    def ev(self, t, c, v):
        os.write(self.fd, struct.pack("llHHi", 0, 0, t, c, v))

    def at(self, x, y):
        self.ev(EV_ABS, ABS_MT_POSITION_X, int(x))
        self.ev(EV_ABS, ABS_MT_POSITION_Y, int(y))
        self.ev(EV_ABS, ABS_X, int(x))
        self.ev(EV_ABS, ABS_Y, int(y))

    def down(self, x, y):
        self.tid += 1
        self.ev(EV_ABS, ABS_MT_SLOT, 0)
        self.ev(EV_ABS, ABS_MT_TRACKING_ID, self.tid)
        self.at(x, y)
        self.ev(EV_KEY, BTN_TOUCH, 1)
        self.ev(EV_SYN, 0, 0)

    def move(self, x, y):
        self.at(x, y)
        self.ev(EV_SYN, 0, 0)

    def up(self):
        self.ev(EV_ABS, ABS_MT_TRACKING_ID, -1)
        self.ev(EV_KEY, BTN_TOUCH, 0)
        self.ev(EV_SYN, 0, 0)

    def close(self):
        fcntl.ioctl(self.fd, UI_DEV_DESTROY)
        os.close(self.fd)


def record(stop, times, t0):
    n = 0
    while not stop.is_set():
        path = f"{OUT}/{n:04d}.png"
        with open(GRAB, "w") as f:
            f.write(path)
        while os.path.exists(GRAB) and not stop.is_set():
            time.sleep(0.003)
        if os.path.exists(path):
            times.append((n, time.monotonic() - t0))
            n += 1
    try:
        os.remove(GRAB)
    except FileNotFoundError:
        pass


def main():
    os.makedirs(OUT, exist_ok=True)
    for f in os.listdir(OUT):
        os.remove(os.path.join(OUT, f))
    touch = Touch()
    time.sleep(1.5)  # libinput adds the device
    t0 = time.monotonic()
    marks, times, stop = [], [], threading.Event()
    rec = threading.Thread(target=record, args=(stop, times, t0))
    rec.start()
    try:
        time.sleep(0.4)
        marks.append(("tap", time.monotonic() - t0))
        touch.down(*TAP)
        time.sleep(0.06)
        touch.up()
        time.sleep(3.2)  # the float, the flip, the growth, the app up
        marks.append(("swipe", time.monotonic() - t0))
        y = H * 0.55
        touch.down(3, y)
        steps = 40
        for i in range(1, steps + 1):
            time.sleep(0.9 / steps)
            touch.move(3 + (W - 40) * i / steps, y)
        time.sleep(0.05)
        touch.up()
        marks.append(("up", time.monotonic() - t0))
        time.sleep(2.5)  # landing, flip, float home
    finally:
        stop.set()
        rec.join()
        touch.close()
    with open(f"{OUT}/times.txt", "w") as f:
        for m, t in marks:
            f.write(f"mark {m} {t:.3f}\n")
        for n, t in times:
            f.write(f"{n:04d} {t:.3f}\n")
    print(f"{len(times)} frames, marks {marks}")


main()
