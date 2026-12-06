#!/usr/bin/python3
"""A text field for titan-ime's headless test (test.sh): a GTK 4 window (app_id entry-test) with
a big echo of the field's text at the top and the field near the bottom, where the bar would
cover it (titan-comp then slides the window up)."""
import gi
gi.require_version("Gtk", "4.0")
from gi.repository import GLib, Gtk, Gdk
GLib.set_prgname("entry-test")
win = Gtk.Window(title="entry test")
win.set_default_size(720, 720)
box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=12)
echo = Gtk.Label(label="(empty)")
echo.set_wrap(True)
entry = Gtk.Entry()
entry.connect("changed", lambda e: echo.set_text(e.get_text() or "(empty)"))
spacer = Gtk.Box()
spacer.set_vexpand(True)
for w in (echo, spacer, entry):
    box.append(w)
box.set_margin_bottom(20); box.set_margin_top(40); box.set_margin_start(20); box.set_margin_end(20)
css = Gtk.CssProvider()
css.load_from_data(b"window { background: #234; } label { color: white; font-size: 30px; } entry { font-size: 26px; min-height: 60px; }")
Gtk.StyleContext.add_provider_for_display(Gdk.Display.get_default(), css, 800)
win.set_child(box)
win.present()
GLib.timeout_add(500, lambda: (entry.grab_focus(), False)[1])
GLib.MainLoop().run()
