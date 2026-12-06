"""titan_glance: put a line of status on Home, a glance pill ("FM 99.5 · playing").

The shell (titan-shell) listens on /run/titan/glance.sock (TITAN_GLANCE_SOCK overrides it), JSON
objects, one per line (the protocol: userspace/titan-glance/src/lib.rs):

    g = titan_glance.Glance()
    g.post("radio", "FM 99.5 · playing", app="titan-radio-gui", priority=20)
    g.clear("radio")
    g.watch()          # in a GLib app: reconnects every 2 s (and posts again) if the shell
                       # wasn't there yet or restarted

- `app` is the app a tap opens, its command's file name; `label` shows on the right (by default
  that app's tile name); `priority`: higher first (the built-in ones: unread texts 30, the
  radio 20, Muse 10); `ttl`: seconds until it goes by itself (0: until cleared).
- One line, no message contents or names: Home is seen by whoever holds the phone.
- A pill lives as long as this connection: the app quitting takes its pills with it.
Calls never raise and never wait long: without the shell, the pills wait for it.
"""

import json
import os
import socket
import time

SOCK = os.environ.get("TITAN_GLANCE_SOCK", "/run/titan/glance.sock")


class Glance:
    def __init__(self):
        self.sock = None
        self.pills = {}         # id -> (fields, posted at)
        self.last_try = 0.0
        self.timer = 0

    def _connect(self):
        if self.sock is not None:
            return True
        if time.monotonic() - self.last_try < 2:
            return False
        self.last_try = time.monotonic()
        try:
            s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM | socket.SOCK_CLOEXEC)
            s.settimeout(0.5)
            s.connect(SOCK)
        except OSError:
            return False
        self.sock = s
        for pid, (fields, at) in list(self.pills.items()):     # posted again, ttl what's left
            f = dict(fields)
            if f.get("ttl"):
                left = int(f["ttl"] - (time.monotonic() - at))
                if left <= 0:
                    continue
                f["ttl"] = left
            if not self._send(dict(op="post", id=pid, **f)):
                return False
        return True

    def _send(self, obj):
        try:
            self.sock.sendall((json.dumps(obj, ensure_ascii=False) + "\n").encode())
            return True
        except (OSError, AttributeError):
            self._drop()
            return False

    def _drop(self):
        if self.sock is not None:
            try:
                self.sock.close()
            except OSError:
                pass
        self.sock = None

    def post(self, pid, text, app=None, label=None, priority=0, ttl=0):
        fields = {"text": text, "priority": int(priority), "ttl": int(ttl)}
        if app:
            fields["app"] = app
        if label:
            fields["label"] = label
        self.pills[pid] = (fields, time.monotonic())
        if self._connect():
            self._send(dict(op="post", id=pid, **fields))

    def clear(self, pid):
        if self.pills.pop(pid, None) is not None and self._connect():
            self._send({"op": "clear", "id": pid})

    def tick(self):
        """now and then (the watch does it): notices the shell went away, connects again"""
        if self.sock is not None:
            try:
                self.sock.setblocking(False)
                gone = self.sock.recv(1) == b""     # the shell never writes: b"" is its end
            except BlockingIOError:
                gone = False
            except OSError:
                gone = True
            finally:
                if self.sock is not None:
                    self.sock.settimeout(0.5)
            if gone:
                self._drop()
        if self.pills:
            self._connect()
        return True

    def watch(self):
        """for a GLib app: tick every 2 s"""
        from gi.repository import GLib
        if not self.timer:
            self.timer = GLib.timeout_add_seconds(2, self.tick)
