"""titan_ui4: the Titan Pocket's app frame for GTK 4 apps (docs/desktop.md,
"GTK 4 and GPU water").

titan_ui (GTK 3) in titan_water4's glass. An app is a column on the
wallpaper: the design's header pill, then its content in glass panels, and
everything you touch is water drawn on the GPU (titan_water4's controls).

    run(app_id, build)      the app: one at a time (a second launch just
                            quits), on the A73s; build(app) makes and returns
                            its AppWindow, which is shown maximized
    AppWindow(app, title)   the window: Home's wallpaper as a texture (so the
                            water can refract it), the header, then body (a
                            vertical box: the app's content), Esc or Back
                            does what the back button does, and the phone's
                            tilt for the water while the window is active.
                            Water widgets get the wallpaper and the tilt
                            when they're realized (adopt_one), lists filled
                            in later included.
    Header                  the design's app frame: a glass pill, a droplet
                            back button, the title and a subtitle, actions
    GlassButton, RoundButton    a capsule of the glass; a small droplet
    Choice                  one of a few options as glass buttons (lit)
    ICONS                   the board's 24-unit stroke icons by name
    row(label, widget)      a label with a control at the end, in a panel
    CSS (THEME_CSS)         GTK's own widgets (labels, entries, lists,
                            dialogs) in the TitanWater look

The water controls (titan_water4): WaterSlider, WaterRadio, WaterCheck (a
row with a liquid check box: a switch), NavSlider (segmented navigation),
water_scroll (kinetic scrolling with the water scroll bar), panel().
"""

import fcntl
import json
import os

os.environ.setdefault("GTK_A11Y", "none")
import gi  # noqa: E402

gi.require_version("Gtk", "4.0")
gi.require_version("Gdk", "4.0")
from gi.repository import Gdk, Gio, GLib, GObject, Gtk  # noqa: E402

import titan_water4 as water  # noqa: E402
from titan_water4 import GlassButton  # noqa: E402,F401

# the board's icons: 24-unit SVG stroke paths
ICONS = json.loads(water.asset("icons.json"))

THEME_CSS = water.asset("theme4.css")

def weston_ini():
    home = os.environ.get("XDG_CONFIG_HOME", os.path.expanduser("~/.config"))
    user = os.path.join(home, "weston.ini")
    return user if os.path.exists(user) else "/etc/xdg/weston/weston.ini"


def home_wallpaper():
    """the Home screen's wallpaper ([shell] in weston.ini, set by Display):
    ("wall", name) for one of the board's, ("image", path), ("color", 0xRRGGBB)"""
    keys, section = {}, None
    try:
        for line in open(weston_ini()):
            t = line.strip()
            if t.startswith("["):
                section = t.strip("[]").strip()
            elif section == "shell" and "=" in t and not t.startswith("#"):
                k, v = (x.strip() for x in t.split("=", 1))
                keys[k] = v
    except OSError:
        pass
    home = keys.get("home-wallpaper", "aurora").lower()
    if home in water.WALLPAPERS:
        return ("wall", home)
    if home == "image" and keys.get("background-image") and \
            os.path.exists(keys["background-image"]):
        return ("image", keys["background-image"])
    if home == "image" and keys.get("background-color"):
        try:
            return ("color", int(keys["background-color"], 16) & 0xFFFFFF)
        except ValueError:
            pass
    return ("wall", "aurora")


def wallpaper_texture(w=720, h=720):
    """the Home wallpaper as a texture, w x h (an image cropped to fill)"""
    kind, value = home_wallpaper()
    if kind == "image":
        try:
            gi.require_version("GdkPixbuf", "2.0")
            from gi.repository import GdkPixbuf
            pb = GdkPixbuf.Pixbuf.new_from_file(value)
            k = max(w / pb.get_width(), h / pb.get_height())
            sw, sh = max(w, round(pb.get_width() * k)), max(h, round(pb.get_height() * k))
            pb = pb.scale_simple(sw, sh, GdkPixbuf.InterpType.BILINEAR)
            pb = pb.new_subpixbuf((sw - w) // 2, (sh - h) // 2, w, h)
            return Gdk.Texture.new_for_pixbuf(pb)
        except Exception:               # unreadable: the default
            kind, value = "wall", "aurora"
    if kind == "color":
        data = bytes([value >> 16 & 255, value >> 8 & 255, value & 255]) * (w * h)
        return Gdk.MemoryTexture.new(w, h, Gdk.MemoryFormat.R8G8B8, GLib.Bytes.new(data), w * 3)
    return water.wallpaper_texture(value, w, h)


# the frame's sizes
MARGIN = 14             # the design's: the header 14 px from the edges
GAP = 12
# Edge to edge (under titan-comp, which exports the status bar's height): the window fills the
# whole screen, its wallpaper running on behind the bar's pills, and its content starts below
# the bar. Its minimum size is the screen, which is how the compositor knows to place it so.
# Unset (Weston), the window sits below the panel as before.
EDGE_TOP = int(os.environ.get("TITAN_EDGE_TOP", "0") or 0)


def install_theme(display):
    """the TitanWater look for GTK's widgets, under each app's own CSS"""
    if getattr(install_theme, "done", None) is display:
        return
    install_theme.done = display
    Gtk.Settings.get_for_display(display).set_property("gtk-application-prefer-dark-theme",
                                                       True)
    css = Gtk.CssProvider()
    css.load_from_data(THEME_CSS.encode())
    # under each app's own CSS (APPLICATION, 600), over GTK's theme: that
    # one loads its dark variant at the same priority as SETTINGS (400)
    # when prefer-dark is set, so at 300 Adwaita's lists and entries won
    Gtk.StyleContext.add_provider_for_display(display, css,
                                              Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION - 1)
    water.install_css(display)


def add_css(display, data):
    """an app's own CSS, above the theme"""
    css = Gtk.CssProvider()
    css.load_from_data(data if isinstance(data, bytes) else data.encode())
    Gtk.StyleContext.add_provider_for_display(display, css,
                                              Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION)


def classes(widget, *names):
    for n in names:
        widget.add_css_class(n)
    return widget


def label(text="", *css, xalign=0.0, wrap=False, ellipsize=False):
    """a label with the given CSS classes"""
    lab = Gtk.Label(label=text, xalign=xalign)
    classes(lab, *css)
    if wrap:
        lab.set_wrap(True)
        lab.set_wrap_mode(2)            # Pango.WrapMode.WORD_CHAR
    if ellipsize:
        lab.set_ellipsize(3)            # Pango.EllipsizeMode.END
    return lab


def RoundButton(icon, size=46, tooltip=None):
    """a small droplet button with an icon (ICONS name or a path): the
    header's back button and its actions"""
    d = water.Droplet(ICONS.get(icon, icon), size=size, radius=size / 2 - 2,
                      icon_size=int(size * 0.46), stroke=2.4)
    if tooltip:
        d.set_tooltip_text(tooltip)
    d.set_valign(Gtk.Align.CENTER)
    return d


class Choice(Gtk.Box):
    """one of a few options as glass buttons, the chosen one lit (bright
    water, dark text): a range, a limit. expand: the buttons share the
    width. Emits "changed" (the index) when the user picks one."""

    __gsignals__ = {"changed": (GObject.SignalFlags.RUN_FIRST, None, (int,))}

    def __init__(self, labels, selected=0, expand=False, height=46, size=17):
        super().__init__(spacing=6)
        self.selected = selected
        self.buttons = []
        for i, text in enumerate(labels):
            b = GlassButton(text, height=height, size=size,
                            kind="lit" if i == selected else "")
            b.set_hexpand(expand)
            b.connect("clicked", lambda b, i=i: self.pick(i))
            self.append(b)
            self.buttons.append(b)

    def set_selected(self, i):
        """set it from the app (no "changed" signal)"""
        self.selected = i
        for k, b in enumerate(self.buttons):
            b.set_kind("lit" if k == i else "")

    def pick(self, i):
        changed = i != self.selected
        self.set_selected(i)
        if changed:
            self.emit("changed", i)


class Header(Gtk.Box):
    """the design's app frame: a glass pill, 60 px: a droplet back button
    (on_back, or the window closes), the title and a subtitle, and the
    actions on the right (GlassButtons, RoundButtons)"""

    def __init__(self, title, subtitle=None, on_back=None, actions=()):
        super().__init__(spacing=6)
        self.add_css_class("titan-header")
        self.on_back = on_back
        self.back = RoundButton("back", tooltip="Back (Esc)")
        self.back.connect("clicked", lambda b: self.go_back())
        self.append(self.back)
        texts = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, valign=Gtk.Align.CENTER)
        texts.set_margin_start(6)
        texts.set_hexpand(True)
        self.title = label(title, "titan-title", ellipsize=True)
        self.subtitle = label(subtitle or "", "titan-subtitle", ellipsize=True)
        self.subtitle.set_visible(bool(subtitle))
        texts.append(self.title)
        texts.append(self.subtitle)
        self.append(texts)
        self.actions = Gtk.Box(spacing=6, valign=Gtk.Align.CENTER)
        self.actions.set_margin_end(1)
        self.append(self.actions)
        for w in actions:
            self.add_action(w)

    def add_action(self, widget):
        widget.set_valign(Gtk.Align.CENTER)
        self.actions.append(widget)
        return widget

    def set_title(self, text):
        self.title.set_text(text)

    def set_subtitle(self, text):
        self.subtitle.set_text(text or "")
        self.subtitle.set_visible(bool(text))

    def go_back(self):
        if self.on_back:
            self.on_back()
        else:
            self.get_root().close()


class AppWindow(Gtk.ApplicationWindow):
    """an app's window: the wallpaper, the header, then body (a vertical box
    for the content; put a long page in scroll()). Esc and Back do what the
    header's back button does."""

    def __init__(self, app, title, subtitle=None, on_back=None, actions=(),
                 wallpaper=None, tilt=True):
        super().__init__(application=app, title=title)
        self.set_decorated(False)
        self.add_css_class("titan-app")
        install_theme(self.get_display())
        # Home's wallpaper (or the one named), as a texture the water refracts
        self.wall = (water.wallpaper_texture(wallpaper, 720, 720) if wallpaper
                     else wallpaper_texture())
        self.slosh = water.Slosh()
        root = Gtk.Overlay()
        root.set_child(water.Wallpaper(self.wall))
        self.set_child(root)
        self.root_overlay = root
        col = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=GAP)
        col.set_margin_top(MARGIN - 2 + EDGE_TOP)
        col.set_margin_start(MARGIN)
        col.set_margin_end(MARGIN)
        root.add_overlay(col)
        self.header = Header(title, subtitle, on_back, actions)
        col.append(self.header)
        self.body = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=GAP)
        self.body.set_vexpand(True)
        col.append(self.body)
        self.column = col

        keys = Gtk.EventControllerKey()
        keys.set_propagation_phase(Gtk.PropagationPhase.CAPTURE)
        keys.connect("key-pressed", self.on_key)
        self.add_controller(keys)
        # the water's tilt (tilt False: an app that reads the accelerometer
        # itself, the compass, the maze: one reader at a time)
        if tilt:
            self.connect("notify::is-active",
                         lambda w, p: self.slosh.start() if w.is_active() else self.slosh.stop())
            self.connect("close-request", lambda w: self.slosh.stop() or False)
        self.set_default_size(720, 720 if EDGE_TOP else 688)
        if EDGE_TOP:
            self.set_size_request(720, 720)
        # maximize once mapped: before, Weston's 0 x 0 maximized configure
        # kills a GTK 4 window (docs/desktop.md)
        self.connect("map", lambda w: GLib.idle_add(lambda: w.maximize() or False))

    def on_key(self, ctl, keyval, code, state):
        if (Gdk.keyval_name(keyval) or "") in ("Escape", "XF86Back"):
            if getattr(self, "_dialog", None):
                self._dialog.close(False)       # Esc cancels a question first
            else:
                self.header.go_back()
            return True
        return False

    def float_over(self, content):
        """content fills the window under the header, which floats over it
        (the design's photo frame: the grid edge to edge); show_header()
        hides and shows the header (a full screen viewer)"""
        self.body.set_visible(False)
        self.column.set_valign(Gtk.Align.START)     # covers only the header
        self.root_overlay.remove_overlay(self.column)
        self.root_overlay.add_overlay(content)
        self.root_overlay.add_overlay(self.column)

    def show_header(self, on):
        self.column.set_visible(on)

    def confirm(self, title, detail="", ok="Delete", on_ok=None, destructive=True):
        """ask before doing something: a glass card over the dimmed window
        with Cancel and ok; on_ok() if it's chosen (Esc or Cancel: nothing)"""
        scrim = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
        scrim.add_css_class("titan-scrim")
        card = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=10)
        card.add_css_class("titan-dialog")
        card.set_valign(Gtk.Align.CENTER)
        card.set_vexpand(True)
        card.set_margin_start(36)
        card.set_margin_end(36)
        inner = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=10)
        for m in ("top", "bottom", "start", "end"):
            getattr(inner, "set_margin_" + m)(20)
        inner.append(label(title, "titan-title", wrap=True))
        if detail:
            inner.append(label(detail, "titan-subtitle", wrap=True))
        row = Gtk.Box(spacing=10, halign=Gtk.Align.END)
        row.set_margin_top(8)
        cancel = GlassButton("Cancel", height=50)
        go = GlassButton(ok, height=50, kind="destructive" if destructive else "suggested")
        row.append(cancel)
        row.append(go)
        inner.append(row)
        card.append(inner)
        scrim.append(card)
        self.root_overlay.add_overlay(scrim)
        self._dialog = scrim

        def close(chosen):
            if self._dialog is scrim:
                self._dialog = None
            self.root_overlay.remove_overlay(scrim)
            if chosen and on_ok:
                on_ok()
        cancel.connect("clicked", lambda b: close(False))
        go.connect("clicked", lambda b: close(True))
        scrim.close = close
        cancel.grab_focus()

    # the water widgets announce themselves when realized (titan_water4.adopt_on_realize)
    def adopt_one(self, widget):
        if hasattr(widget, "set_backdrop") and getattr(widget, "backdrop", None) is None:
            widget.set_backdrop(self.wall, self)
        if hasattr(widget, "set_tilt"):
            self.slosh.attach(widget)

    def drop_one(self, widget):
        self.slosh.detach(widget)


def scroll(child, accent=water.ACCENT):
    """a page that scrolls: kinetic, with the water scroll bar; it takes the
    height it's given"""
    sc = water.water_scroll(child, accent)
    sc.set_vexpand(True)
    return sc


def row(text, widget=None, hint=None):
    """a line in a panel: a label (and a hint under it), a control at the end"""
    box = Gtk.Box(spacing=12)
    texts = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, valign=Gtk.Align.CENTER)
    texts.set_hexpand(True)
    texts.append(label(text, "titan-row"))
    if hint:
        texts.append(label(hint, "hint", wrap=True))
    box.append(texts)
    if widget is not None:
        widget.set_valign(Gtk.Align.CENTER)
        box.append(widget)
    return box


def section(text):
    """a panel's heading: small, bold, dim, upper case (the board's)"""
    lab = label(text.upper(), "titan-section")
    return lab


def single_instance(name):
    """True if no other copy of the app runs (the lock is held while it does)"""
    path = os.path.join(os.environ.get("XDG_RUNTIME_DIR", "/tmp"), name + ".lock")
    lock = open(path, "w")
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError:
        lock.close()
        return False
    single_instance.locks = getattr(single_instance, "locks", []) + [lock]
    return True


def run(app_id, build, lock=None):
    """run an app: build(app) returns its AppWindow. One at a time (lock: the
    lock file's name; a second launch quits); GTK on the big cores (on the
    A53s GTK 4 renders at 30 fps)"""
    if lock and not single_instance(lock):
        return 0
    water.use_big_cores()
    app = Gtk.Application(application_id=app_id, flags=Gio.ApplicationFlags.NON_UNIQUE)

    def activate(app):
        win = build(app)
        water.debug(win, win.root_overlay, getattr(win, "script", ()))
        win.present()
    app.connect("activate", activate)
    return app.run([])


__all__ = ["run", "AppWindow", "Header", "GlassButton", "RoundButton", "Choice", "ICONS", "row",
           "section", "label", "classes", "scroll", "add_css", "install_theme", "GObject"]
