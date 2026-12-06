//! titan-ime: the Titan Pocket's input method (GTK 4, titan-ui, a layer surface).
//!
//! While a text field has input, a glass bar at the bottom of the screen offers three words: the
//! word being typed completed (or corrected), or the next word after a space. A tap types it, with
//! a space. A tap of Sym (alone: Sym held with a key is Control) opens the Sym bar: the characters
//! the keys don't have, accented letters and emoji, in pages, the recently used first; a tap types
//! one, Sym again or ✕ closes it. Words are learned from what's typed; none in secret fields
//! (passwords, PINs) or terminals, and foot gets no word bar at all (the Sym bar works there).
//!
//! Three channels: GTK's Wayland connection draws the bar (titan-ime, a top layer surface that
//! takes no keyboard); an input method on a second connection (im.rs) reads the field and types
//! into it; titan-comp's ime socket says which app has the field and when Sym was tapped. The
//! words: /usr/local/share/titan/ime (TITAN_IME_DICT), learned ones in
//! ~/.local/share/titan-ime/learned.json.

mod chars;
mod im;
mod layer;
mod predict;

use gtk::{glib, prelude::*};
use std::{
    cell::{Cell, RefCell},
    io::Read,
    os::{fd::AsRawFd, unix::net::UnixStream},
    path::PathBuf,
    rc::Rc,
};
use titan_ui::{glass::GlassButton, paint, theme, water};

const WORDS: usize = 3;
const KEY_W: i32 = 80;
/// keys in a row of the Sym bar
const PER_ROW: u32 = 8;
const KEY_H: i32 = 64;
const RECENT_MAX: usize = 30;
/// the surface's height, always: the Sym bar's with the words. Its size never changes once it's
/// shown: after a resize, Mesa 22.3's Panfrost gives GTK wrong buffer ages and partial redraws
/// leave black patches (seen on the phone). The bar sits at its bottom, the rest is clear and
/// lets touches through (the input region), and titan-comp is told the bar's height.
const FULL_H: i32 = 8 + KEY_H + 8 + 56 + 8 + (3 * KEY_H + 2 * 6) + 10;

/// how long the bar takes to slide away, the chips' last delay included, ms
const SLIDE_OUT_MS: u64 = 380;

/// the bar slides up from below the screen's edge, its words after it one by one, and back down
/// when there's nothing to show ("down": below and clear); CSS transitions, the delays staggered
const CSS: &str = "
window.imewin { background: transparent; }
.imebar { background: rgba(14, 22, 52, 0.92); border-radius: 24px 24px 0 0; padding: 8px 8px 10px 8px;
  transition: transform 200ms ease-out, opacity 160ms ease-out; }
.imebar.down { transform: translateY(110px); opacity: 0; }
.chip { transition: transform 240ms ease-out, opacity 200ms ease-out; }
.chip.down { transform: translateY(90px); opacity: 0; }
.chip.d1 { transition-delay: 60ms; }
.chip.d2 { transition-delay: 120ms; }
.chip.d3 { transition-delay: 180ms; }
.imehint { font-size: 15px; color: rgba(255, 255, 255, 0.55); }
";

struct Ime {
    win: gtk::Window,
    bar: gtk::Box,
    /// titan-comp's ime socket, to tell it the bar's height
    comp: RefCell<Option<UnixStream>>,
    bar_h: Cell<i32>,
    words: Vec<GlassButton>,
    sym_btn: GlassButton,
    word_row: gtk::Box,
    /// the bar is up (or sliding up); down, the window stays mapped while a field has input
    up: Cell<bool>,
    /// counts slides, so a slide-out's end that came too late does nothing
    slides: Cell<u32>,
    me: RefCell<std::rc::Weak<Ime>>,
    sym: gtk::Box,
    tabs: Vec<GlassButton>,
    keys: gtk::FlowBox,
    im: im::Im,
    predictor: RefCell<predict::Predictor>,
    /// the app with the field (titan-comp says), and the field's purpose by its word
    app: RefCell<String>,
    secret_by_comp: Cell<bool>,
    sym_open: Cell<bool>,
    page: Cell<usize>,
    recent: RefCell<Vec<String>>,
    shown: RefCell<Vec<String>>,
}

/// apps that get no word bar (the Sym bar still): foot, as asked; Chromium (titan-web's page,
/// the Chromium app), which tells the input method its text when a field is focused or the
/// cursor is moved by touch but not as keys are typed (Chromium 156, measured on the phone), so
/// its words would be stale and taking one would delete the wrong letters
fn no_words_for(app: &str) -> bool {
    matches!(app, "foot" | "titan-web-page" | "chromium" | "chromium-browser") || app.starts_with("chrome")
}

fn data_dir() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/root".into());
    PathBuf::from(home).join(".local/share/titan-ime")
}

impl Ime {
    fn new(app: &gtk::Application, im: im::Im) -> Rc<Ime> {
        let win = gtk::Window::builder().application(app).title("titan-ime").decorated(false).build();
        layer::init(&win, layer::Layer::Top, "titan-ime", &[layer::Edge::Bottom, layer::Edge::Left, layer::Edge::Right], 0, layer::Keyboard::None);
        theme::install_theme(&WidgetExt::display(&win));
        theme::add_css(&WidgetExt::display(&win), CSS);
        water::set_window_backdrop(&win, &paint::home_texture(720, 720));
        let bar = gtk::Box::new(gtk::Orientation::Vertical, 8);
        bar.add_css_class("imebar");

        // the words, and a way to the Sym bar by touch
        let word_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let mut words = Vec::new();
        for i in 0..WORDS {
            let b = GlassButton::new(Some(" ")).with_height(KEY_H).with_text_size(22);
            b.add_css_class("chip");
            b.add_css_class(&format!("d{i}"));
            b.set_hexpand(true);
            word_row.append(&b);
            words.push(b);
        }
        let sym_btn = GlassButton::new(Some("☺")).with_height(KEY_H).with_text_size(26);
        sym_btn.set_size_request(KEY_W, KEY_H);
        sym_btn.add_css_class("chip");
        sym_btn.add_css_class(&format!("d{WORDS}"));
        word_row.append(&sym_btn);
        bar.append(&word_row);

        // the Sym bar: tabs, then the page's keys (three rows show, the rest scroll)
        let sym = gtk::Box::new(gtk::Orientation::Vertical, 8);
        let tab_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let tab_scroll = gtk::ScrolledWindow::new();
        tab_scroll.set_policy(gtk::PolicyType::External, gtk::PolicyType::Never);
        tab_scroll.set_hexpand(true);
        let mut tabs = Vec::new();
        let recent_tab = GlassButton::new(Some("⏱")).with_height(56).with_text_size(22);
        recent_tab.set_size_request(KEY_W, 56);
        tab_row.append(&recent_tab);
        tabs.push(recent_tab);
        for p in chars::PAGES {
            let t = GlassButton::new(Some(p.tab)).with_height(56).with_text_size(22);
            t.set_size_request(KEY_W, 56);
            tab_row.append(&t);
            tabs.push(t);
        }
        tab_scroll.set_child(Some(&tab_row));
        // the tabs scroll sideways; ✕ stays at the end
        let tabs_line = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        tabs_line.append(&tab_scroll);
        let close = GlassButton::new(Some("✕")).with_height(56).with_text_size(22).with_kind("destructive");
        close.set_size_request(KEY_W, 56);
        tabs_line.append(&close);
        sym.append(&tabs_line);
        let keys = gtk::FlowBox::new();
        keys.set_selection_mode(gtk::SelectionMode::None);
        keys.set_min_children_per_line(PER_ROW);
        keys.set_max_children_per_line(PER_ROW);
        keys.set_homogeneous(true);
        keys.set_row_spacing(6);
        keys.set_column_spacing(6);
        keys.set_valign(gtk::Align::Start);
        let scroller = gtk::ScrolledWindow::new();
        scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scroller.set_kinetic_scrolling(true);
        scroller.set_min_content_height(3 * KEY_H + 2 * 6);
        scroller.set_max_content_height(3 * KEY_H + 2 * 6);
        scroller.set_child(Some(&keys));
        sym.append(&scroller);
        sym.set_visible(false);
        bar.append(&sym);
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let clear = gtk::Box::new(gtk::Orientation::Vertical, 0);
        clear.set_vexpand(true);
        root.append(&clear);
        bar.set_valign(gtk::Align::End);
        root.append(&bar);
        win.add_css_class("imewin");
        win.set_child(Some(&root));
        win.set_default_size(720, FULL_H);
        win.set_size_request(-1, FULL_H);

        let dict_dir = std::env::var("TITAN_IME_DICT").unwrap_or_else(|_| "/usr/local/share/titan/ime".into());
        let dict = predict::Dict::load(std::path::Path::new(&dict_dir));
        if dict.len() == 0 {
            eprintln!("titan-ime: no words in {dict_dir}: the word bar stays empty");
        }
        let predictor = predict::Predictor::new(dict, Some(data_dir().join("learned.json")));
        let recent: Vec<String> = std::fs::read(data_dir().join("recent.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();

        let me = Rc::new(Ime {
            win,
            bar,
            comp: RefCell::new(None),
            bar_h: Cell::new(0),
            words,
            sym_btn: sym_btn.clone(),
            word_row,
            up: Cell::new(false),
            slides: Cell::new(0),
            me: RefCell::new(std::rc::Weak::new()),
            sym,
            tabs,
            keys,
            im,
            predictor: RefCell::new(predictor),
            app: RefCell::new(String::new()),
            secret_by_comp: Cell::new(false),
            sym_open: Cell::new(false),
            page: Cell::new(if recent.is_empty() { 1 } else { 0 }),
            recent: RefCell::new(recent),
            shown: RefCell::new(Vec::new()),
        });

        *me.me.borrow_mut() = Rc::downgrade(&me);
        for (i, b) in me.words.iter().enumerate() {
            let w = Rc::downgrade(&me);
            b.connect_clicked(move |_| {
                if let Some(me) = w.upgrade() {
                    me.take_word(i);
                }
            });
        }
        for (i, t) in me.tabs.iter().enumerate() {
            let w = Rc::downgrade(&me);
            t.connect_clicked(move |_| {
                if let Some(me) = w.upgrade() {
                    me.show_page(i);
                }
            });
        }
        let w = Rc::downgrade(&me);
        sym_btn.connect_clicked(move |_| {
            if let Some(me) = w.upgrade() {
                me.toggle_sym();
            }
        });
        let w = Rc::downgrade(&me);
        close.connect_clicked(move |_| {
            if let Some(me) = w.upgrade() {
                me.sym_open.set(false);
                me.refresh();
            }
        });
        me
    }

    /// whether the word bar is for this field: prose, not a secret, not foot
    fn predicting(&self) -> bool {
        let st = self.im.state.borrow();
        let f = &st.field;
        let secret = matches!(f.purpose, 8 | 9) || f.hint & (0x40 | 0x80) != 0 || self.secret_by_comp.get();
        // words for prose only: normal, alpha and name fields, not digits, numbers, phone,
        // addresses (url, email), dates and times, or terminals
        let prose = matches!(f.purpose, 0 | 1 | 7);
        f.active && prose && !secret && !no_words_for(&self.app.borrow())
    }

    fn before_cursor(&self) -> String {
        let st = self.im.state.borrow();
        st.field.text.get(..st.field.cursor).unwrap_or("").to_string()
    }

    /// the bar and its words below the edge and clear, or not
    fn set_down(&self, down: bool) {
        let ws: Vec<gtk::Widget> = std::iter::once(self.bar.clone().upcast())
            .chain(self.words.iter().map(|b| b.clone().upcast()))
            .chain(std::iter::once(self.sym_btn.clone().upcast()))
            .collect();
        for w in ws {
            if down {
                w.add_css_class("down");
            } else {
                w.remove_css_class("down");
            }
        }
    }

    /// what shows: the word bar while there are words, the Sym bar while open; the bar slides up
    /// as it comes and down as it goes
    fn refresh(&self) {
        let active = self.im.state.borrow().field.active;
        if !active {
            self.sym_open.set(false);
        }
        // the words, if any: the bar shows only when there are some (or the Sym bar is open)
        let words = if self.predicting() { self.predictor.borrow().suggest(&self.before_cursor(), WORDS) } else { Vec::new() };
        let has_words = !words.is_empty();
        if has_words {
            for (i, b) in self.words.iter().enumerate() {
                let w = words.get(i).cloned().unwrap_or_default();
                b.set_label(Some(if w.is_empty() { " " } else { &w }));
                b.set_sensitive(!w.is_empty());
            }
            *self.shown.borrow_mut() = words;
            self.word_row.set_visible(true);
        } else if self.sym_open.get() {
            // the Sym bar alone (the word row's last words stay while it slides away)
            self.word_row.set_visible(false);
            self.shown.borrow_mut().clear();
        } else {
            self.shown.borrow_mut().clear();
        }
        self.sym.set_visible(self.sym_open.get());
        let want = active && (has_words || self.sym_open.get());
        if want {
            self.slides.set(self.slides.get() + 1);
            if !self.win.is_visible() {
                self.set_down(true);
                self.win.set_visible(true);
            }
            if !self.up.replace(true) {
                // a moment down first, so the transitions run from there
                let w = self.me.borrow().clone();
                let n = self.slides.get();
                glib::timeout_add_local_once(std::time::Duration::from_millis(30), move || {
                    if let Some(me) = w.upgrade()
                        && me.up.get()
                        && me.slides.get() == n
                    {
                        me.set_down(false);
                    }
                });
            }
        } else if self.up.replace(false) {
            self.set_down(true);
            self.slides.set(self.slides.get() + 1);
            let n = self.slides.get();
            let w = self.me.borrow().clone();
            glib::timeout_add_local_once(std::time::Duration::from_millis(SLIDE_OUT_MS), move || {
                if let Some(me) = w.upgrade()
                    && me.slides.get() == n
                    && !me.im.state.borrow().field.active
                {
                    me.win.set_visible(false);
                }
            });
        } else if !active && self.win.is_visible() {
            self.win.set_visible(false);
        }
        // where touches land (the bar, while up), and what titan-comp keeps the cursor above
        let up = self.up.get() && self.win.is_visible();
        let full = self.bar.measure(gtk::Orientation::Vertical, 720).1.min(FULL_H);
        if let Some(s) = self.win.surface() {
            let region = if up {
                gtk::cairo::Region::create_rectangle(&gtk::cairo::RectangleInt::new(0, FULL_H - full, 720, full))
            } else {
                gtk::cairo::Region::create()
            };
            s.set_input_region(&region);
        }
        // (down: 0 at once, so the app eases back down as the bar slides away)
        let h = if up { full } else { 0 };
        if h != self.bar_h.replace(h) {
            let mut c = self.comp.borrow_mut();
            if let Some(s) = c.as_mut()
                && std::io::Write::write_all(s, format!("bar {h}\n").as_bytes()).is_err()
            {
                *c = None;
            }
        }
    }

    fn take_word(&self, i: usize) {
        let Some(word) = self.shown.borrow().get(i).cloned() else { return };
        let before = self.before_cursor();
        let (typed, _, _) = predict::context(&before);
        self.im.type_text(typed.len(), &format!("{word} "));
    }

    fn toggle_sym(self: &Rc<Self>) {
        if !self.im.state.borrow().field.active {
            return;
        }
        let open = !self.sym_open.get();
        self.sym_open.set(open);
        if open {
            let p = if self.recent.borrow().is_empty() && self.page.get() == 0 { 1 } else { self.page.get() };
            self.show_page(p);
        }
        self.refresh();
    }

    /// page 0 is the recently used, then chars::PAGES
    fn show_page(self: &Rc<Self>, page: usize) {
        self.page.set(page);
        for (i, t) in self.tabs.iter().enumerate() {
            t.set_kind(if i == page { "suggested" } else { "" });
        }
        while let Some(c) = self.keys.first_child() {
            self.keys.remove(&c);
        }
        let list: Vec<String> = if page == 0 {
            self.recent.borrow().clone()
        } else {
            chars::PAGES[page - 1].chars.iter().map(|s| s.to_string()).collect()
        };
        for ch in list {
            let k = GlassButton::new(Some(&ch)).with_height(KEY_H).with_text_size(26);
            k.set_size_request(KEY_W, KEY_H);
            let w = Rc::downgrade(self);
            k.connect_clicked(move |_| {
                if let Some(me) = w.upgrade() {
                    me.type_char(&ch);
                }
            });
            self.keys.insert(&k, -1);
        }
    }

    fn type_char(&self, ch: &str) {
        self.im.type_text(0, ch);
        let mut r = self.recent.borrow_mut();
        r.retain(|c| c != ch);
        r.insert(0, ch.to_string());
        r.truncate(RECENT_MAX);
        let _ = std::fs::create_dir_all(data_dir());
        let _ = std::fs::write(data_dir().join("recent.json"), serde_json::to_string(&*r).unwrap_or_default());
    }

    /// the field changed (im.rs): learn, then show what fits
    fn field_changed(&self, was_active: bool) {
        let active = self.im.state.borrow().field.active;
        if std::env::var_os("TITAN_IME_DEBUG").is_some() {
            // the field's text: only when asked for, it can be anything typed
            let f = self.im.state.borrow().field.clone();
            eprintln!("titan-ime: field active {} purpose {} hint {:#x} cursor {} text {:?} app {}", f.active, f.purpose, f.hint, f.cursor, f.text, self.app.borrow());
        }
        let before = self.before_cursor();
        if active && !was_active {
            self.predictor.borrow_mut().reset(&before);
        } else if active && self.predicting() {
            self.predictor.borrow_mut().observe(&before);
        }
        if !active && was_active {
            self.predictor.borrow_mut().save();
        }
        self.refresh();
    }

    /// a line from titan-comp's ime socket
    fn comp_line(self: &Rc<Self>, line: &str) {
        let w: Vec<&str> = line.split_whitespace().collect();
        match w.as_slice() {
            ["on", app, purpose] => {
                *self.app.borrow_mut() = app.to_string();
                self.secret_by_comp.set(*purpose == "secret");
                self.refresh();
            }
            ["off"] => {
                self.app.borrow_mut().clear();
                self.secret_by_comp.set(false);
            }
            ["sym"] => self.toggle_sym(),
            _ => {}
        }
    }
}

fn main() -> glib::ExitCode {
    if !titan_ui::app::single_instance("titan-ime") {
        return glib::ExitCode::SUCCESS;
    }
    titan_ui::app::use_big_cores();
    glib::set_prgname(Some("titan-ime"));
    let app = gtk::Application::builder()
        .application_id("org.titanpocket.ime")
        .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.connect_activate(|app| {
        if !layer::supported() {
            eprintln!("titan-ime: the compositor has no layer shell");
            app.quit();
            return;
        }
        let im = match im::Im::connect() {
            Ok(im) => im,
            Err(e) => {
                eprintln!("titan-ime: {e}");
                app.quit();
                return;
            }
        };
        let me = Ime::new(app, im);
        // stays running with no window shown
        std::mem::forget(app.hold());
        let fd = me.im.fd();
        let w = Rc::downgrade(&me);
        let a = app.clone();
        glib::unix_fd_add_local(fd, glib::IOCondition::IN | glib::IOCondition::HUP, move |_, _| {
            let Some(me) = w.upgrade() else { return glib::ControlFlow::Break };
            let was = me.im.state.borrow().field.active;
            match me.im.pump() {
                Ok(true) => me.field_changed(was),
                Ok(false) => {}
                Err(e) => {
                    eprintln!("titan-ime: the compositor has gone ({e})");
                    me.predictor.borrow_mut().save();
                    a.quit();
                    return glib::ControlFlow::Break;
                }
            }
            if me.im.state.borrow().unavailable {
                eprintln!("titan-ime: another input method has the seat");
                a.quit();
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
        // titan-comp's word on the app and on Sym
        let dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
        let path = std::env::var("TITAN_COMP_IME_SOCK").unwrap_or_else(|_| format!("{dir}/titan-comp-ime.sock"));
        match UnixStream::connect(&path) {
            Ok(s) => {
                let _ = s.set_nonblocking(true);
                if let Ok(w) = s.try_clone() {
                    me.comp.replace(Some(w));
                }
                let fd = s.as_raw_fd();
                let w = Rc::downgrade(&me);
                let mut s = s;
                let mut buf = Vec::new();
                glib::unix_fd_add_local(fd, glib::IOCondition::IN | glib::IOCondition::HUP, move |_, _| {
                    let Some(me) = w.upgrade() else { return glib::ControlFlow::Break };
                    let mut b = [0u8; 512];
                    match s.read(&mut b) {
                        Ok(0) => return glib::ControlFlow::Break,
                        Ok(n) => buf.extend_from_slice(&b[..n]),
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                        Err(_) => return glib::ControlFlow::Break,
                    }
                    while let Some(i) = buf.iter().position(|c| *c == b'\n') {
                        let line: Vec<u8> = buf.drain(..=i).collect();
                        me.comp_line(String::from_utf8_lossy(&line).trim());
                    }
                    glib::ControlFlow::Continue
                });
            }
            Err(e) => eprintln!("titan-ime: {path}: {e} (no Sym bar, the app isn't known)"),
        }
        // the window, unshown, keeps the app's state alive
        let keep = me.clone();
        me.win.connect_destroy(move |_| {
            keep.predictor.borrow_mut().save();
        });
        me.refresh();
    });
    app.run_with_args::<&str>(&[])
}
