#!/usr/bin/python3
"""A stand-in for Chromium under titan-web, for headless tests (test.sh): the DevTools protocol
on fds 3 (in) and 4 (out), NUL-ended JSON, for the calls titan-web makes; and a GTK 4 window with
app_id titan-web-page (what Chromium's --class gives) showing the tab in front: its colour, title
and address. Every call is logged to $MOCK_LOG."""
import base64, json, os, sys
import gi
gi.require_version("Gtk", "4.0")
from gi.repository import GLib, Gtk, Gdk, GdkPixbuf

GLib.set_prgname("titan-web-page")
log = open(os.environ.get("MOCK_LOG", "/tmp/mock-engine.log"), "w", buffering=1)
tabs, state = [], {"active": None, "n": 0}
COLORS = ["#2B6CB0", "#2F855A", "#B7791F", "#9B2C2C", "#6B46C1", "#2C7A7B"]

def send(o):
    os.write(4, json.dumps(o).encode() + b"\0")

def event(method, params, sid=None):
    o = {"method": method, "params": params}
    if sid:
        o["sessionId"] = sid
    send(o)

def title_for(url):
    if url.startswith("about:"):
        return url
    host = url.split("://", 1)[-1].split("/", 1)[0]
    if "q=" in url:
        return "Results for " + url.split("q=", 1)[1].replace("+", " ")
    return host.capitalize() + " page"

def info(t):
    i = {"targetId": t["id"], "type": "page", "title": t["title"], "url": t["url"], "attached": True}
    if t.get("opener"):
        i["openerId"] = t["opener"]
    return i

def tab(tid):
    return next((t for t in tabs if t["id"] == tid), None)

def new_tab(url, opener=None, background=False):
    state["n"] += 1
    t = {"id": "T%d" % state["n"], "sid": "S%d" % state["n"], "url": "about:blank", "title": "about:blank",
         "hist": [], "idx": -1, "color": COLORS[(state["n"] - 1) % len(COLORS)], "opener": opener}
    tabs.append(t)
    event("Target.targetCreated", {"targetInfo": info(t)})
    event("Target.attachedToTarget", {"sessionId": t["sid"], "targetInfo": info(t), "waitingForDebugger": True})
    if not background or state["active"] is None:
        state["active"] = t["id"]
    navigate(t, url)
    return t

def navigate(t, url, push=True):
    if push:
        t["hist"] = t["hist"][: t["idx"] + 1] + [url]
        t["idx"] = len(t["hist"]) - 1
    t["url"], t["title"] = url, title_for(url)
    event("Page.frameStartedLoading", {"frameId": t["id"]}, t["sid"])
    event("Target.targetInfoChanged", {"targetInfo": info(t)})
    def stopped():
        event("Page.frameStoppedLoading", {"frameId": t["id"]}, t["sid"])
        return False
    GLib.timeout_add(400, stopped)
    redraw()

def handle(m):
    mid, method, p, sid = m.get("id"), m.get("method"), m.get("params", {}), m.get("sessionId")
    log.write("%s %s %s\n" % (sid or "-", method, json.dumps(p)[:160]))
    t = next((x for x in tabs if x["sid"] == sid), None)
    r = {}
    if method == "Browser.getVersion":
        r = {"product": "Chrome/156.0.8078.79", "userAgent": "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/156.0.0.0 Safari/537.36"}
    elif method == "Target.setAutoAttach":
        GLib.idle_add(lambda: (new_tab("about:blank"), False)[1])
    elif method == "Target.createTarget":
        r = {"targetId": new_tab(p.get("url", "about:blank"), background=p.get("background", False))["id"]}
    elif method == "Target.activateTarget":
        state["active"] = p["targetId"]
        redraw()
    elif method == "Target.closeTarget":
        c = tab(p["targetId"])
        if c:
            tabs.remove(c)
            event("Target.detachedFromTarget", {"sessionId": c["sid"], "targetId": c["id"]})
            event("Target.targetDestroyed", {"targetId": c["id"]})
            if state["active"] == c["id"]:
                state["active"] = tabs[-1]["id"] if tabs else None
            redraw()
        r = {"success": True}
    elif method == "Page.navigate" and t:
        navigate(t, p["url"])
        r = {"frameId": t["id"]}
    elif method == "Page.getNavigationHistory" and t:
        r = {"currentIndex": t["idx"], "entries": [{"id": i, "url": u, "title": title_for(u)} for i, u in enumerate(t["hist"])]}
    elif method == "Page.navigateToHistoryEntry" and t:
        t["idx"] = p["entryId"]
        navigate(t, t["hist"][t["idx"]], push=False)
    elif method == "Page.captureScreenshot" and t:
        pb = GdkPixbuf.Pixbuf.new(GdkPixbuf.Colorspace.RGB, False, 8, 360, 290)
        pb.fill(int(t["color"][1:], 16) << 8 | 0xFF)
        ok, buf = pb.save_to_bufferv("png", [], [])
        r = {"data": base64.b64encode(buf).decode()}
    elif method == "Browser.close":
        GLib.timeout_add(100, lambda: loop.quit())
    if mid is not None:
        send({"id": mid, "result": r, **({"sessionId": sid} if sid else {})})

buf = b""
def readable(fd, cond):
    global buf
    d = os.read(3, 65536)
    if not d:
        loop.quit()
        return False
    buf += d
    while b"\0" in buf:
        msg, buf = buf.split(b"\0", 1)
        handle(json.loads(msg))
    return True

win = Gtk.Window(title="mock page")
box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=12)
title, url = Gtk.Label(), Gtk.Label()
for l in (title, url):
    l.set_wrap(True)
box.append(title)
box.append(url)
box.set_valign(Gtk.Align.CENTER)
win.set_child(box)
css = Gtk.CssProvider()
Gtk.StyleContext.add_provider_for_display(Gdk.Display.get_default(), css, 800)

def redraw():
    t = tab(state["active"])
    col = t["color"] if t else "#222"
    css.load_from_data(("window { background: %s; } label { color: white; font-size: 26px; }" % col).encode())
    title.set_text(t["title"] if t else "(no tab)")
    url.set_text(t["url"] if t else "")

GLib.io_add_watch(3, GLib.IO_IN | GLib.IO_HUP, readable)
redraw()
win.present()
loop = GLib.MainLoop()
loop.run()
