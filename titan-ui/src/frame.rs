//! The app frame (titan_ui4: AppWindow, Header, RoundButton, Choice, row, section, EDGE_TOP):
//! an app's window is the wallpaper, a glass header pill (a droplet back button, the title and
//! a subtitle, actions on the right), then the body, a vertical box for the content.

use gtk::{gdk, gio, glib, pango, prelude::*, subclass::prelude::*};
use std::{
    cell::{OnceCell, RefCell},
    rc::Rc,
};

use crate::{
    assets,
    droplet::Droplet,
    glass::GlassButton,
    paint,
    scroll::water_scroll,
    slosh::{self, Slosh},
    theme, water,
};

/// the design's: the header 14 px from the edges
pub const MARGIN: i32 = 14;
pub const GAP: i32 = 12;

/// Edge to edge under titan-comp, which exports the status bar's height: the window fills the
/// whole screen, its wallpaper running on behind the bar's pills, and its content starts below
/// the bar. Its minimum size is the screen, which is how the compositor knows to place it so.
/// 0 (Weston): the window sits below the panel.
pub fn edge_top() -> i32 {
    std::env::var("TITAN_EDGE_TOP").ok().and_then(|v| v.parse().ok()).unwrap_or(0)
}

/// the room to keep at the top for the bar now: none in full screen (titan-comp hides the bar
/// then: the app asked, or the user's quick setting), else edge_top()
pub fn inset_top<W: IsA<gtk::Window>>(w: &W) -> i32 {
    if w.is_fullscreen() { 0 } else { edge_top() }
}

/// f(the window's inset_top) now and whenever the window goes in or out of full screen
pub fn on_inset<W: IsA<gtk::Window>>(w: &W, f: impl Fn(i32) + 'static) {
    f(inset_top(w));
    w.connect_fullscreened_notify(move |w| f(inset_top(w)));
}

fn label(text: &str, css: &str, ellipsize: bool, wrap: bool) -> gtk::Label {
    let l = theme::label(text, &[css], 0.0);
    if wrap {
        l.set_wrap(true);
        l.set_wrap_mode(pango::WrapMode::WordChar);
    }
    if ellipsize {
        l.set_ellipsize(pango::EllipsizeMode::End);
    }
    l
}

/// a small droplet button with an icon (an icon's name, or a path): the header's back button and
/// its actions; size px
pub fn round_button(icon: &str, size: f64, tooltip: Option<&str>) -> Droplet {
    let d = assets::icons().get(icon).map(String::as_str).unwrap_or(icon);
    let b = Droplet::with(d, 0.5, size, size / 2.0 - 2.0, (size * 0.46) as i32, 2.4, 0.35, None, false);
    if let Some(t) = tooltip {
        b.set_tooltip_text(Some(t));
    }
    b.set_valign(gtk::Align::Center);
    b
}

/// a page that scrolls: kinetic, with the water scroll bar; it takes the height it's given
pub fn scroll<W: IsA<gtk::Widget>>(child: &W, accent: &str) -> gtk::Overlay {
    let (over, _, _) = water_scroll(child, accent);
    over.set_vexpand(true);
    over
}

/// a line in a panel: a label (and a hint under it), a control at the end
pub fn row(text: &str, widget: Option<&gtk::Widget>, hint: Option<&str>) -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let texts = gtk::Box::new(gtk::Orientation::Vertical, 0);
    texts.set_valign(gtk::Align::Center);
    texts.set_hexpand(true);
    texts.append(&label(text, "titan-row", false, false));
    if let Some(h) = hint {
        texts.append(&label(h, "hint", false, true));
    }
    b.append(&texts);
    if let Some(w) = widget {
        w.set_valign(gtk::Align::Center);
        b.append(w);
    }
    b
}

/// a panel's heading: small, bold, dim, upper case (the board's)
pub fn section(text: &str) -> gtk::Label {
    label(&text.to_uppercase(), "titan-section", false, false)
}

// ---- Choice ----

mod choice_imp {
    use super::*;
    use glib::subclass::Signal;
    use std::{cell::Cell, sync::OnceLock};

    #[derive(Default)]
    pub struct Choice {
        pub selected: Cell<usize>,
        pub buttons: RefCell<Vec<GlassButton>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Choice {
        const NAME: &'static str = "TitanChoice";
        type Type = super::Choice;
        type ParentType = gtk::Box;
    }

    impl ObjectImpl for Choice {
        fn signals() -> &'static [Signal] {
            static S: OnceLock<Vec<Signal>> = OnceLock::new();
            S.get_or_init(|| vec![Signal::builder("changed").param_types([i32::static_type()]).build()])
        }
    }
    impl WidgetImpl for Choice {}
    impl BoxImpl for Choice {}
}

glib::wrapper! {
    /// one of a few options as glass buttons, the chosen one lit (bright water, dark text): a
    /// range, a limit. Emits "changed" (the index) when the user picks one.
    pub struct Choice(ObjectSubclass<choice_imp::Choice>) @extends gtk::Box, gtk::Widget, @implements gtk::Orientable;
}

impl Choice {
    /// expand: the buttons share the width; height px, labels size px (the design's 46, 17)
    pub fn new(labels: &[&str], selected: usize, expand: bool, height: i32, size: i32) -> Self {
        let c: Self = glib::Object::builder().property("spacing", 6).build();
        c.imp().selected.set(selected);
        for (i, text) in labels.iter().enumerate() {
            let b = GlassButton::new(Some(text)).with_height(height).with_text_size(size).with_kind(if i == selected { "lit" } else { "" });
            b.set_hexpand(expand);
            let w = c.downgrade();
            b.connect_clicked(move |_| {
                if let Some(c) = w.upgrade() {
                    c.pick(i);
                }
            });
            c.append(&b);
            c.imp().buttons.borrow_mut().push(b);
        }
        c
    }

    pub fn selected(&self) -> usize {
        self.imp().selected.get()
    }

    /// set it from the app (no "changed" signal)
    pub fn set_selected(&self, i: usize) {
        self.imp().selected.set(i);
        for (k, b) in self.imp().buttons.borrow().iter().enumerate() {
            b.set_kind(if k == i { "lit" } else { "" });
        }
    }

    pub fn pick(&self, i: usize) {
        let changed = i != self.selected();
        self.set_selected(i);
        if changed {
            self.emit_by_name::<()>("changed", &[&(i as i32)]);
        }
    }

    pub fn connect_changed<F: Fn(&Self, usize) + 'static>(&self, f: F) -> glib::SignalHandlerId {
        self.connect_local("changed", false, move |v| {
            f(&v[0].get::<Self>().unwrap(), v[1].get::<i32>().unwrap() as usize);
            None
        })
    }
}

// ---- Header ----

mod header_imp {
    use super::*;

    #[derive(Default)]
    pub struct Header {
        pub on_back: RefCell<Option<Rc<dyn Fn()>>>,
        pub back: RefCell<Option<Droplet>>,
        pub title: OnceCell<gtk::Label>,
        pub subtitle: OnceCell<gtk::Label>,
        pub actions: OnceCell<gtk::Box>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Header {
        const NAME: &'static str = "TitanHeader";
        type Type = super::Header;
        type ParentType = gtk::Box;
    }

    impl ObjectImpl for Header {}
    impl WidgetImpl for Header {}
    impl BoxImpl for Header {}
}

glib::wrapper! {
    /// the design's app frame: a glass pill, 60 px: a droplet back button (on_back, or the
    /// window closes), the title and a subtitle, and the actions on the right
    pub struct Header(ObjectSubclass<header_imp::Header>) @extends gtk::Box, gtk::Widget, @implements gtk::Orientable;
}

impl Header {
    pub fn new(title: &str, subtitle: Option<&str>) -> Self {
        let h: Self = glib::Object::builder().property("spacing", 6).build();
        h.add_css_class("titan-header");
        let imp = h.imp();
        let back = round_button("back", 46.0, Some("Back (Esc)"));
        let w = h.downgrade();
        back.connect_clicked(move |_| {
            if let Some(h) = w.upgrade() {
                h.go_back();
            }
        });
        h.append(&back);
        let texts = gtk::Box::new(gtk::Orientation::Vertical, 0);
        texts.set_valign(gtk::Align::Center);
        texts.set_margin_start(6);
        texts.set_hexpand(true);
        let t = label(title, "titan-title", true, false);
        let s = label(subtitle.unwrap_or(""), "titan-subtitle", true, false);
        s.set_visible(subtitle.is_some_and(|s| !s.is_empty()));
        texts.append(&t);
        texts.append(&s);
        h.append(&texts);
        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        actions.set_valign(gtk::Align::Center);
        actions.set_margin_end(1);
        h.append(&actions);
        imp.back.replace(Some(back));
        let _ = imp.title.set(t);
        let _ = imp.subtitle.set(s);
        let _ = imp.actions.set(actions);
        h
    }

    pub fn back(&self) -> Droplet {
        self.imp().back.borrow().clone().unwrap()
    }

    /// the back droplet at size px (46, the design's, by default): a new one in its place
    pub fn set_back_size(&self, size: f64) {
        let old = self.back();
        let back = round_button("back", size, Some("Back (Esc)"));
        let w = self.downgrade();
        back.connect_clicked(move |_| {
            if let Some(h) = w.upgrade() {
                h.go_back();
            }
        });
        self.insert_child_after(&back, Some(&old));
        self.remove(&old);
        self.imp().back.replace(Some(back));
    }

    pub fn add_action<W: IsA<gtk::Widget>>(&self, widget: &W) {
        widget.set_valign(gtk::Align::Center);
        self.imp().actions.get().unwrap().append(widget);
    }

    pub fn set_title(&self, text: &str) {
        self.imp().title.get().unwrap().set_text(text);
    }

    /// the subtitle's label (to ellipsize it elsewhere, say)
    pub fn subtitle_label(&self) -> &gtk::Label {
        self.imp().subtitle.get().unwrap()
    }

    pub fn set_subtitle(&self, text: Option<&str>) {
        let s = self.imp().subtitle.get().unwrap();
        s.set_text(text.unwrap_or(""));
        s.set_visible(text.is_some_and(|t| !t.is_empty()));
    }

    /// what Back does (by default the window closes)
    pub fn set_on_back<F: Fn() + 'static>(&self, f: F) {
        self.imp().on_back.replace(Some(Rc::new(f)));
    }

    pub fn go_back(&self) {
        let f = self.imp().on_back.borrow().clone();
        match f {
            Some(f) => f(),
            None => {
                if let Some(w) = self.root().and_then(|r| r.downcast::<gtk::Window>().ok()) {
                    w.close();
                }
            }
        }
    }
}

// ---- AppWindow ----

mod window_imp {
    use super::*;

    #[derive(Default)]
    pub struct AppWindow {
        pub wall: OnceCell<gdk::Texture>,
        pub overlay: OnceCell<gtk::Overlay>,
        pub column: OnceCell<gtk::Box>,
        pub header: OnceCell<Header>,
        pub body: OnceCell<gtk::Box>,
        pub slosh: OnceCell<Rc<Slosh>>,
        /// the tilt is read while active (off: an app that reads the accelerometer itself)
        pub tilt: std::cell::Cell<bool>,
        /// a question on screen: its scrim, and what closes it
        pub dialog: RefCell<Option<(gtk::Box, Rc<dyn Fn(bool)>)>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for AppWindow {
        const NAME: &'static str = "TitanAppWindow";
        type Type = super::AppWindow;
        type ParentType = gtk::ApplicationWindow;
    }

    impl ObjectImpl for AppWindow {}
    impl WidgetImpl for AppWindow {}
    impl WindowImpl for AppWindow {}
    impl ApplicationWindowImpl for AppWindow {}
}

glib::wrapper! {
    /// an app's window: the wallpaper, the header, then body() (a vertical box for the content).
    /// Esc and Back do what the header's back button does.
    pub struct AppWindow(ObjectSubclass<window_imp::AppWindow>)
        @extends gtk::ApplicationWindow, gtk::Window, gtk::Widget,
        @implements gio::ActionGroup, gio::ActionMap, gtk::Accessible, gtk::Buildable,
            gtk::ConstraintTarget, gtk::Native, gtk::Root, gtk::ShortcutManager;
}

impl AppWindow {
    /// wallpaper: one of the board's by name, or None for Home's
    pub fn new<A: IsA<gtk::Application>>(app: &A, title: &str, subtitle: Option<&str>, wallpaper: Option<&str>) -> Self {
        let win: Self = glib::Object::builder().property("application", app).property("title", title).build();
        win.set_decorated(false);
        win.add_css_class("titan-app");
        theme::install_theme(&WidgetExt::display(&win));
        // Home's wallpaper (or the one named), as a texture the water refracts
        let wall = match wallpaper {
            Some(name) => paint::wallpaper_texture(name, 720, 720),
            None => paint::home_texture(720, 720),
        };
        water::set_window_backdrop(&win, &wall);
        let root = gtk::Overlay::new();
        root.set_child(Some(&paint::Wallpaper::new(&wall)));
        win.set_child(Some(&root));
        let col = gtk::Box::new(gtk::Orientation::Vertical, GAP);
        let top = edge_top();
        // below the bar, or from the top in full screen (no bar then)
        let c = col.downgrade();
        on_inset(&win, move |inset| {
            if let Some(c) = c.upgrade() {
                c.set_margin_top(MARGIN - 2 + inset);
            }
        });
        col.set_margin_start(MARGIN);
        col.set_margin_end(MARGIN);
        root.add_overlay(&col);
        let header = Header::new(title, subtitle);
        col.append(&header);
        let body = gtk::Box::new(gtk::Orientation::Vertical, GAP);
        body.set_vexpand(true);
        col.append(&body);

        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let w = win.downgrade();
        keys.connect_key_pressed(move |_, keyval, _, _| {
            let Some(win) = w.upgrade() else { return glib::Propagation::Proceed };
            let name = keyval.name().map(|n| n.to_string()).unwrap_or_default();
            if matches!(name.as_str(), "Escape" | "XF86Back") {
                let dialog = win.imp().dialog.borrow().as_ref().map(|(_, close)| close.clone());
                match dialog {
                    Some(close) => close(false), // Esc cancels a question first
                    None => win.header().go_back(),
                }
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        win.add_controller(keys);
        // the water's tilt, while it's the active window
        let sl = Slosh::new(1.0, 0.6);
        slosh::register(&win, &sl);
        win.imp().tilt.set(true);
        let s = Rc::downgrade(&sl);
        win.connect_is_active_notify(move |w| {
            if let Some(sl) = s.upgrade() {
                if w.is_active() && w.imp().tilt.get() {
                    sl.start();
                } else {
                    sl.stop();
                }
            }
        });
        let s = Rc::downgrade(&sl);
        win.connect_close_request(move |_| {
            if let Some(sl) = s.upgrade() {
                sl.stop();
            }
            glib::Propagation::Proceed
        });
        let _ = win.imp().slosh.set(sl);
        win.set_default_size(720, if top > 0 { 720 } else { 688 });
        if top > 0 {
            win.set_size_request(720, 720);
        }
        // maximize once mapped: before, Weston's 0 x 0 maximized configure kills a GTK 4
        // window (docs/desktop.md)
        win.connect_map(|w| {
            let w = w.downgrade();
            glib::idle_add_local_once(move || {
                if let Some(w) = w.upgrade() {
                    w.maximize();
                }
            });
        });
        let imp = win.imp();
        let _ = imp.wall.set(wall);
        let _ = imp.overlay.set(root);
        let _ = imp.column.set(col);
        let _ = imp.header.set(header);
        let _ = imp.body.set(body);
        win
    }

    /// off: the app reads the accelerometer itself (the compass, the maze: one reader at a time)
    pub fn set_tilt_reader(&self, on: bool) {
        self.imp().tilt.set(on);
        if !on && let Some(s) = self.imp().slosh.get() {
            s.stop();
        }
    }

    /// the wallpaper its water refracts
    pub fn wall(&self) -> &gdk::Texture {
        self.imp().wall.get().unwrap()
    }

    pub fn header(&self) -> &Header {
        self.imp().header.get().unwrap()
    }

    pub fn body(&self) -> &gtk::Box {
        self.imp().body.get().unwrap()
    }

    pub fn overlay(&self) -> &gtk::Overlay {
        self.imp().overlay.get().unwrap()
    }

    /// content fills the window under the header, which floats over it (the design's photo
    /// frame: the grid edge to edge); show_header() hides and shows the header
    pub fn float_over<W: IsA<gtk::Widget>>(&self, content: &W) {
        let col = self.imp().column.get().unwrap();
        self.body().set_visible(false);
        col.set_valign(gtk::Align::Start); // covers only the header
        let o = self.overlay();
        o.remove_overlay(col);
        o.add_overlay(content);
        o.add_overlay(col);
    }

    pub fn show_header(&self, on: bool) {
        self.imp().column.get().unwrap().set_visible(on);
    }

    /// ask before doing something: a glass card over the dimmed window with Cancel and ok;
    /// on_ok() if it's chosen (Esc or Cancel: nothing)
    pub fn confirm<F: Fn() + 'static>(&self, title: &str, detail: &str, ok: &str, destructive: bool, on_ok: F) {
        let scrim = gtk::Box::new(gtk::Orientation::Vertical, 0);
        scrim.add_css_class("titan-scrim");
        let card = gtk::Box::new(gtk::Orientation::Vertical, 10);
        card.add_css_class("titan-dialog");
        card.set_valign(gtk::Align::Center);
        card.set_vexpand(true);
        card.set_margin_start(36);
        card.set_margin_end(36);
        let inner = gtk::Box::new(gtk::Orientation::Vertical, 10);
        inner.set_margin_top(20);
        inner.set_margin_bottom(20);
        inner.set_margin_start(20);
        inner.set_margin_end(20);
        inner.append(&label(title, "titan-title", false, true));
        if !detail.is_empty() {
            inner.append(&label(detail, "titan-subtitle", false, true));
        }
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        row.set_halign(gtk::Align::End);
        row.set_margin_top(8);
        let cancel = GlassButton::new(Some("Cancel")).with_height(50);
        let go = GlassButton::new(Some(ok)).with_height(50).with_kind(if destructive { "destructive" } else { "suggested" });
        row.append(&cancel);
        row.append(&go);
        inner.append(&row);
        card.append(&inner);
        scrim.append(&card);
        self.overlay().add_overlay(&scrim);
        let w = self.downgrade();
        let s = scrim.downgrade(); // the scrim holds the buttons, which hold this
        let close: Rc<dyn Fn(bool)> = Rc::new(move |chosen| {
            let (Some(win), Some(s)) = (w.upgrade(), s.upgrade()) else { return };
            let mine = win.imp().dialog.borrow().as_ref().is_some_and(|(d, _)| *d == s);
            if mine {
                win.imp().dialog.replace(None);
            }
            win.overlay().remove_overlay(&s);
            if chosen {
                on_ok();
            }
        });
        self.imp().dialog.replace(Some((scrim, close.clone())));
        let c = close.clone();
        cancel.connect_clicked(move |_| c(false));
        go.connect_clicked(move |_| close(true));
        cancel.grab_focus();
    }
}
