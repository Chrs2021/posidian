//! titan-input: the Titan Pocket's keyboard settings, on titan-ui (the Rust port of the Python
//! titan-input in the overlay).
//!
//!   Keyboard   key repeat delay and rate (applied live by the compositor)
//!   Touchpad   the keyboard's touchpad as a pointing stick: rest a thumb and lean it to scroll
//!              (speed, direction, dead zone), lean sideways on Home to turn pages; titan-comp
//!              watches the file and applies them at once (its pad.rs)
//!   Backlight  light the keys while typing: on/off, brightness, how long
//!   Shortcuts  record modifier key(s) + a key, and pick an app or an action
//!
//! Everything is stored in /var/lib/titan-input/input.ini, which the compositor (repeat rate,
//! shortcuts; told to re-read it with SIGUSR1 to the desktop shell) and titan-kbd (backlight;
//! watches the file) read. Shortcuts are matched on the raw keys held, so Alt (the symbol key),
//! Sym and Fn work as modifiers; the compositor swallows the key, so it isn't typed.

use gtk::prelude::*;
use gtk::{glib, pango};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeSet,
    rc::Rc,
};
use titan_ui::{
    app, assets,
    check::WaterCheck,
    frame::{self, AppWindow},
    glass::GlassButton,
    nav::NavSlider,
    slider::WaterSlider,
    theme, water,
};

const CONFIG_DIR: &str = "/var/lib/titan-input";
const WESTON_INI: &str = "/etc/xdg/weston/weston.ini";
/// the desktop shell client (SIGUSR1: re-read input.ini, SIGUSR2: app drawer): Weston's, or
/// titan-shell. Anchored: an unanchored `pkill -f` also matches any shell whose own command line
/// contains the name, e.g. the `sh -c` running a shortcut.
const SHELL_PROC: &str = "^/usr/local/(libexec/weston-desktop-shell|bin/titan-shell)";
const LEVELS: f64 = 16.0;

const CSS: &str = "
.hint { font-size: 17px; color: rgba(255, 255, 255, 0.78); }
.combo { font-family: monospace; font-size: 21px; font-weight: bold; }
.recording { color: #FFD24A; }
.what { font-size: 19px; }
entry { min-height: 52px; }
dropdown > button { min-height: 52px; font-size: 19px; }
";

fn config() -> String {
    std::env::var("TITAN_INPUT_INI").unwrap_or_else(|_| format!("{CONFIG_DIR}/input.ini"))
}

fn default(section: &str, key: &str) -> &'static str {
    match (section, key) {
        ("keyboard", "repeat-rate") => "40",
        ("keyboard", "repeat-delay") => "400",
        ("backlight", "enabled") => "true",
        ("backlight", "brightness") => "10",
        ("backlight", "timeout") => "5",
        ("touchpad", "scroll") => "true",
        ("touchpad", "speed") => "1.0",
        ("touchpad", "reverse") => "false",
        ("touchpad", "home-pages") => "true",
        ("touchpad", "deadzone-mm") => "2.0",
        _ => "",
    }
}

/// evdev codes of keys that act as modifiers on this keyboard
fn modifier(code: u32) -> Option<&'static str> {
    Some(match code {
        100 | 56 => "Alt",
        42 | 54 => "Shift",
        127 => "Sym",
        183 => "Fn",
        29 | 97 => "Ctrl",
        125 | 126 => "Meta",
        _ => return None,
    })
}

const MOD_ORDER: [&str; 6] = ["Fn", "Sym", "Ctrl", "Meta", "Alt", "Shift"];

fn key_name(code: u32) -> String {
    let named = match code {
        57 => Some("Space"),
        28 => Some("Enter"),
        14 => Some("Del"),
        158 => Some("Back"),
        580 => Some("Menu"),
        15 => Some("Tab"),
        1 => Some("Esc"),
        103 => Some("Up"),
        108 => Some("Down"),
        105 => Some("Left"),
        106 => Some("Right"),
        _ => None,
    };
    if let Some(n) = named {
        return n.into();
    }
    for (row, first) in [("QWERTYUIOP", 16), ("ASDFGHJKL", 30), ("ZXCVBNM", 44), ("1234567890", 2)] {
        if code >= first && code < first + row.len() as u32 {
            return row[(code - first) as usize..][..1].to_string();
        }
    }
    format!("Key {code}")
}

/// (label, command) shown before the apps
const ACTIONS: [(&str, &str); 5] = [
    ("Open the app drawer", "pkill -USR2 -f '^/usr/local/(libexec/weston-desktop-shell|bin/titan-shell)'"),
    ("Toggle keyboard backlight", "titan-kbd toggle"),
    ("Brightness up", "titan-brightness up"),
    ("Brightness down", "titan-brightness down"),
    ("Toggle location (GPS)", "titan-location toggle"),
];

/// input.ini: sections in file order (one [shortcut] per shortcut), each its (key, value) list
type Ini = Vec<(String, Vec<(String, String)>)>;

fn parse_ini(text: &str) -> Ini {
    let mut s: Ini = vec![(String::new(), Vec::new())];
    for line in text.lines() {
        let bare = line.trim();
        if bare.is_empty() || bare.starts_with('#') || bare.starts_with(';') {
            continue;
        }
        if bare.starts_with('[') && bare.ends_with(']') {
            s.push((bare[1..bare.len() - 1].trim().to_string(), Vec::new()));
        } else if let Some((k, v)) = bare.split_once('=') {
            s.last_mut().unwrap().1.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    s
}

fn read_ini() -> Ini {
    parse_ini(&std::fs::read_to_string(config()).unwrap_or_default())
}

fn ini_text(s: &Ini) -> String {
    let mut out = vec!["# Titan Pocket input settings (written by titan-input)".to_string()];
    for (name, items) in s {
        if name.is_empty() && items.is_empty() {
            continue;
        }
        if !name.is_empty() {
            out.push(String::new());
            out.push(format!("[{name}]"));
        }
        out.extend(items.iter().map(|(k, v)| format!("{k}={v}")));
    }
    out.join("\n") + "\n"
}

fn write_ini(s: &Ini) {
    let path = config();
    if let Some(d) = std::path::Path::new(&path).parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let tmp = format!("{path}.tmp");
    if std::fs::write(&tmp, ini_text(s)).is_ok() {
        let _ = std::fs::rename(&tmp, &path); // titan-kbd watches for the rename
    }
}

fn get(s: &Ini, section: &str, key: &str) -> String {
    s.iter()
        .find(|(n, _)| n == section)
        .and_then(|(_, items)| items.iter().find(|(k, _)| k == key))
        .map_or_else(|| default(section, key).to_string(), |(_, v)| v.clone())
}

fn put(s: &mut Ini, section: &str, key: &str, value: &str) {
    if let Some((_, items)) = s.iter_mut().find(|(n, _)| n == section) {
        match items.iter_mut().find(|(k, _)| k == key) {
            Some(item) => item.1 = value.into(),
            None => items.push((key.into(), value.into())),
        }
        return;
    }
    s.push((section.into(), vec![(key.into(), value.into())]));
}

type Shortcut = Vec<(String, String)>;

fn shortcuts(s: &Ini) -> Vec<Shortcut> {
    s.iter().filter(|(n, _)| n == "shortcut").map(|(_, items)| items.clone()).collect()
}

fn field<'a>(e: &'a Shortcut, k: &str) -> Option<&'a str> {
    e.iter().find(|(x, _)| x == k).map(|(_, v)| v.as_str())
}

fn set_shortcuts(s: &Ini, entries: &[Shortcut]) -> Ini {
    let mut kept: Ini = s.iter().filter(|(n, _)| n != "shortcut").cloned().collect();
    for e in entries {
        let items = ["label", "action", "key", "modifiers", "command"]
            .iter()
            .filter_map(|k| field(e, k).map(|v| (k.to_string(), v.to_string())))
            .collect();
        kept.push(("shortcut".into(), items));
    }
    kept
}

/// (name, command) of the dock and drawer apps, from weston.ini
fn apps() -> Vec<(String, String)> {
    let Ok(text) = std::fs::read_to_string(WESTON_INI) else { return Vec::new() };
    let mut found = Vec::new();
    let (mut section, mut cur) = (String::new(), std::collections::HashMap::<String, String>::new());
    for line in text.lines().chain(std::iter::once("[end]")) {
        let bare = line.trim();
        if bare.starts_with('[') {
            if (section == "dock-item" || section == "drawer-item")
                && let (Some(n), Some(p)) = (cur.get("name"), cur.get("path"))
            {
                found.push((n.clone(), p.clone()));
            }
            section = bare.trim_matches(['[', ']']).to_string();
            cur.clear();
        } else if let Some((k, v)) = bare.split_once('=')
            && !bare.starts_with('#')
        {
            cur.insert(k.trim().into(), v.trim().into());
        }
    }
    found
}

fn combo_label(mods: &[u32], key: u32) -> String {
    let mut names: Vec<String> =
        mods.iter().map(|&m| modifier(m).map_or(format!("Key {m}"), str::to_string)).collect::<BTreeSet<_>>().into_iter().collect();
    names.sort_by_key(|n| MOD_ORDER.iter().position(|o| o == n).unwrap_or(99));
    names.push(key_name(key));
    names.join(" + ")
}

fn tell_compositor() {
    let _ = std::process::Command::new("pkill")
        .args(["-USR1", "-f", SHELL_PROC])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

/// Python's "%g": up to 6 significant digits, no trailing zeros
fn g(v: f64) -> String {
    let s = format!("{:.*}", 6usize.saturating_sub((v.abs().log10().floor() as i64 + 1).max(1) as usize), v);
    let s = if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s };
    if s == "-0" { "0".into() } else { s }
}

fn hint(text: &str) -> gtk::Label {
    let l = theme::label(text, &["hint"], 0.0);
    l.set_wrap(true);
    l
}

fn page_box() -> gtk::Box {
    let p = gtk::Box::new(gtk::Orientation::Vertical, 12);
    p.set_margin_bottom(18);
    p
}

struct Input {
    win: AppWindow,
    ini: RefCell<Ini>,
    save_timer: RefCell<Option<glib::SourceId>>,
    compositor_dirty: Cell<bool>,
    recording: Cell<bool>,
    held: RefCell<BTreeSet<u32>>,
    captured: RefCell<Option<(Vec<u32>, u32)>>,
    list: gtk::ListBox,
    record_btn: GlassButton,
    combo_lbl: gtk::Label,
    choices: Vec<(String, Option<String>)>,
    action: gtk::DropDown,
    custom: gtk::Entry,
    editor_msg: gtk::Label,
    me: RefCell<std::rc::Weak<Input>>,
}

impl Input {
    fn new(app: &gtk::Application) -> Rc<Self> {
        let win = AppWindow::new(app, "Input", Some("Keyboard, touchpad, backlight, shortcuts"), None);
        theme::add_css(&WidgetExt::display(&win), CSS);
        let mut choices: Vec<(String, Option<String>)> =
            ACTIONS.iter().map(|(n, c)| (n.to_string(), Some(c.to_string()))).collect();
        choices.extend(apps().into_iter().map(|(n, p)| (format!("Open {n}"), Some(p))));
        choices.push(("Custom command…".into(), None));
        let names: Vec<&str> = choices.iter().map(|(n, _)| n.as_str()).collect();
        let s = Rc::new(Input {
            win,
            ini: RefCell::new(read_ini()),
            save_timer: RefCell::new(None),
            compositor_dirty: Cell::new(false),
            recording: Cell::new(false),
            held: RefCell::new(BTreeSet::new()),
            captured: RefCell::new(None),
            list: gtk::ListBox::new(),
            record_btn: GlassButton::new(Some("Record keys")).with_icon(assets::icon("keyboard")),
            combo_lbl: theme::label("no keys yet", &["combo"], 0.0),
            action: gtk::DropDown::from_strings(&names),
            choices,
            custom: gtk::Entry::new(),
            editor_msg: hint(""),
            me: RefCell::new(std::rc::Weak::new()),
        });
        s.me.replace(Rc::downgrade(&s));

        let nav = NavSlider::new(
            &[
                ("Keyboard", assets::icon("keyboard")),
                ("Touchpad", assets::icon("drop")),
                ("Backlight", assets::icon("sun")),
                ("Shortcuts", assets::icon("edit")),
            ],
            0,
        );
        s.win.body().append(&nav);
        let stack = gtk::Stack::new();
        stack.set_vexpand(true);
        stack.set_transition_type(gtk::StackTransitionType::Crossfade);
        for (i, page) in [s.keyboard_page(), s.touchpad_page(), s.backlight_page(), s.shortcuts_page()].iter().enumerate() {
            stack.add_named(&frame::scroll(page, water::ACCENT), Some(&i.to_string()));
        }
        s.win.body().append(&stack);
        // the page changes as the pill lands
        nav.connect_changed(move |n, _| {
            let (st, n) = (stack.clone(), n.clone());
            glib::timeout_add_local_once(std::time::Duration::from_millis(200), move || {
                st.set_visible_child_name(&n.index().to_string());
            });
        });
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let w = Rc::downgrade(&s);
        keys.connect_key_pressed(move |_, _, code, _| match w.upgrade() {
            Some(s) if s.on_key(code, true) => glib::Propagation::Stop,
            _ => glib::Propagation::Proceed,
        });
        let w = Rc::downgrade(&s);
        keys.connect_key_released(move |_, _, code, _| {
            if let Some(s) = w.upgrade() {
                s.on_key(code, false);
            }
        });
        s.win.add_controller(keys);
        s
    }

    fn weak(&self) -> std::rc::Weak<Input> {
        self.me.borrow().clone()
    }

    // ---- saving ----

    fn changed(&self, section: &str, key: &str, value: &str, compositor: bool) {
        put(&mut self.ini.borrow_mut(), section, key, value);
        if compositor {
            self.compositor_dirty.set(true);
        }
        if let Some(id) = self.save_timer.take() {
            id.remove();
        }
        let w = self.weak();
        let id = glib::timeout_add_local_once(std::time::Duration::from_millis(300), move || {
            if let Some(s) = w.upgrade() {
                s.save_timer.replace(None);
                s.save();
            }
        });
        self.save_timer.replace(Some(id));
    }

    fn save(&self) {
        write_ini(&self.ini.borrow());
        if self.compositor_dirty.replace(false) {
            tell_compositor();
        }
    }

    /// a water slider over lo..hi, its value shown by fmt, saved as `store(v)` under section/key
    fn slider(
        &self,
        label: &str,
        (lo, hi, step, value): (f64, f64, f64, f64),
        fmt: fn(f64) -> String,
        section: &'static str,
        key: &'static str,
        store: fn(f64) -> String,
        compositor: bool,
    ) -> WaterSlider {
        let sl = WaterSlider::with(label, value, lo, hi, step, Some(Box::new(fmt)));
        let w = self.weak();
        sl.connect_value_changed(move |_, v| {
            if let Some(s) = w.upgrade() {
                s.changed(section, key, &store(v), compositor);
            }
        });
        sl
    }

    fn switch(&self, label: &str, active: bool, hint: &str, on: impl Fn(&Input, bool) + 'static) -> WaterCheck {
        let sw = WaterCheck::new(label, hint, active);
        let w = self.weak();
        sw.connect_toggled(move |_, v| {
            if let Some(s) = w.upgrade() {
                on(&s, v);
            }
        });
        sw
    }

    fn flag(&self, section: &str, key: &str) -> bool {
        matches!(get(&self.ini.borrow(), section, key).as_str(), "true" | "1" | "yes" | "on")
    }

    fn num(&self, section: &str, key: &str) -> f64 {
        let v = get(&self.ini.borrow(), section, key);
        v.parse().unwrap_or_else(|_| default(section, key).parse().unwrap_or(0.0))
    }

    // ---- Keyboard ----

    fn keyboard_page(&self) -> gtk::Box {
        let page = page_box();
        let (p, inner) = water::panel((6, 18, 8, 18), 0);
        let int = |v: f64| (v as i64).to_string();
        inner.append(&self.slider(
            "Delay before repeat",
            (150.0, 1000.0, 10.0, self.num("keyboard", "repeat-delay").trunc()),
            |v| format!("{} ms", v as i64),
            "keyboard",
            "repeat-delay",
            int,
            true,
        ));
        inner.append(&self.slider(
            "Repeat rate",
            (0.0, 60.0, 1.0, self.num("keyboard", "repeat-rate").trunc()),
            |v| if v == 0.0 { "off".into() } else { format!("{} / s", v as i64) },
            "keyboard",
            "repeat-rate",
            int,
            true,
        ));
        page.append(&p);
        page.append(&hint("Hold a key in the box to try it:"));
        page.append(&gtk::Entry::new());
        page
    }

    // ---- Touchpad ----

    fn touchpad_page(&self) -> gtk::Box {
        let page = page_box();
        let put_flag = |key: &'static str| move |s: &Input, v: bool| s.changed("touchpad", key, if v { "true" } else { "false" }, false);
        let (p, inner) = water::panel((4, 18, 4, 18), 0);
        inner.append(&self.switch(
            "Scroll with the touchpad",
            self.flag("touchpad", "scroll"),
            "rest a thumb on the keys and lean it",
            put_flag("scroll"),
        ));
        inner.append(&self.switch(
            "Reverse direction",
            self.flag("touchpad", "reverse"),
            "off: lean down to see further down",
            put_flag("reverse"),
        ));
        page.append(&p);
        let (p, inner) = water::panel((6, 18, 8, 18), 0);
        inner.append(&self.slider(
            "Scroll speed",
            (0.5, 3.0, 0.25, self.num("touchpad", "speed")),
            |v| format!("{}\u{00d7}", g(v)),
            "touchpad",
            "speed",
            g,
            false,
        ));
        page.append(&p);
        let (p, inner) = water::panel((4, 18, 4, 18), 0);
        inner.append(&self.slider(
            "Lean before it moves",
            (0.5, 3.0, 0.25, self.num("touchpad", "deadzone-mm")),
            |v| format!("{} mm", g(v)),
            "touchpad",
            "deadzone-mm",
            g,
            false,
        ));
        page.append(&p);
        let (p, inner) = water::panel((4, 18, 4, 18), 0);
        inner.append(&self.switch(
            "Turn Home\u{2019}s pages",
            self.flag("touchpad", "home-pages"),
            "lean sideways on Home; hold to keep turning",
            put_flag("home-pages"),
        ));
        page.append(&p);
        page.append(&hint(
            "The further you lean, the faster it scrolls. Apps scroll where you last touched the \
             screen. Typing doesn\u{2019}t scroll.",
        ));
        page
    }

    // ---- Backlight ----

    fn backlight_page(&self) -> gtk::Box {
        let page = page_box();
        let enabled = self.flag("backlight", "enabled");
        let level = self.num("backlight", "brightness").trunc();
        let timeout = self.num("backlight", "timeout").trunc();
        let (p, inner) = water::panel((4, 18, 4, 18), 0);
        inner.append(&self.switch("Light the keys while typing", enabled, "", |s, on| {
            s.changed("backlight", "enabled", if on { "true" } else { "false" }, false)
        }));
        page.append(&p);
        let (p, inner) = water::panel((6, 18, 8, 18), 0);
        let int = |v: f64| (v as i64).to_string();
        inner.append(&self.slider(
            "Brightness",
            (1.0, LEVELS, 1.0, level),
            |v| format!("{} of {}", v as i64, LEVELS as i64),
            "backlight",
            "brightness",
            int,
            false,
        ));
        let timeout_slider = self.slider(
            "Turn off after",
            (1.0, 30.0, 1.0, if timeout == 0.0 { 5.0 } else { timeout }),
            |v| format!("{} s", v as i64),
            "backlight",
            "timeout",
            int,
            false,
        );
        inner.append(&timeout_slider);
        page.append(&p);
        let (p, inner) = water::panel((4, 18, 4, 18), 0);
        let ts = timeout_slider.clone();
        inner.append(&self.switch("Stay on while the screen is on", timeout == 0.0, "", move |s, on| {
            ts.set_sensitive(!on);
            let v = if on { "0".to_string() } else { (ts.real() as i64).to_string() };
            s.changed("backlight", "timeout", &v, false);
        }));
        timeout_slider.set_sensitive(timeout != 0.0);
        page.append(&p);
        page.append(&hint("Changes light the keys so you can see them."));
        page
    }

    // ---- Shortcuts ----

    fn shortcuts_page(&self) -> gtk::Box {
        let page = page_box();
        page.append(&hint(
            "Hold Alt, Sym, Shift or Fn and press another key to launch an app or run an action, \
             from anywhere.",
        ));
        let (p, inner) = water::panel((4, 18, 4, 18), 0);
        self.list.set_selection_mode(gtk::SelectionMode::None);
        inner.append(&self.list);
        page.append(&p);

        // the editor: record, pick, save
        let (ed, inner) = water::panel((12, 18, 12, 18), 10);
        let rec = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        let w = self.weak();
        self.record_btn.connect_clicked(move |_| {
            if let Some(s) = w.upgrade() {
                s.start_recording();
            }
        });
        rec.append(&self.record_btn);
        self.combo_lbl.set_ellipsize(pango::EllipsizeMode::End);
        self.combo_lbl.set_hexpand(true);
        rec.append(&self.combo_lbl);
        inner.append(&rec);
        let w = self.weak();
        self.action.connect_selected_notify(move |d| {
            if let Some(s) = w.upgrade() {
                s.custom.set_visible(s.choices.get(d.selected() as usize).is_some_and(|c| c.1.is_none()));
            }
        });
        inner.append(&self.action);
        self.custom.set_placeholder_text(Some("command, e.g. foot -e htop"));
        self.custom.set_visible(false);
        inner.append(&self.custom);
        let add = GlassButton::new(Some("Save shortcut")).with_icon(assets::icon("check")).with_kind("suggested");
        add.set_halign(gtk::Align::Start);
        let w = self.weak();
        add.connect_clicked(move |_| {
            if let Some(s) = w.upgrade() {
                s.save_shortcut();
            }
        });
        inner.append(&add);
        self.editor_msg.set_visible(false);
        inner.append(&self.editor_msg);
        page.append(&ed);
        self.refresh_list();
        page
    }

    fn refresh_list(&self) {
        while let Some(c) = self.list.first_child() {
            self.list.remove(&c);
        }
        let entries = shortcuts(&self.ini.borrow());
        if entries.is_empty() {
            self.list.append(&hint("No shortcuts yet."));
        }
        for (i, e) in entries.iter().enumerate() {
            let b = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            b.append(&theme::label(field(e, "label").unwrap_or("?"), &["combo"], 0.0));
            let what = theme::label(
                &format!("→  {}", field(e, "action").or(field(e, "command")).unwrap_or("")),
                &["what"],
                0.0,
            );
            what.set_ellipsize(pango::EllipsizeMode::End);
            what.set_hexpand(true);
            b.append(&what);
            let delete = GlassButton::new(Some("Delete")).with_kind("destructive").with_height(46).with_text_size(16);
            let w = self.weak();
            delete.connect_clicked(move |_| {
                if let Some(s) = w.upgrade() {
                    s.delete_shortcut(i);
                }
            });
            b.append(&delete);
            self.list.append(&b);
        }
    }

    fn say(&self, text: &str) {
        self.editor_msg.set_text(text);
        self.editor_msg.set_visible(!text.is_empty());
    }

    fn start_recording(&self) {
        self.recording.set(true);
        self.held.borrow_mut().clear();
        self.captured.replace(None);
        self.combo_lbl.set_text("press the keys…");
        self.combo_lbl.add_css_class("recording");
        self.record_btn.set_sensitive(false);
        self.say(
            "Hold a modifier (Alt, Sym, Shift, Fn) and press a key. A combination that's already a \
             shortcut won't reach here: delete it first.",
        );
        self.win.grab_focus();
    }

    fn on_key(&self, keycode: u32, pressed: bool) -> bool {
        if !self.recording.get() {
            return false;
        }
        let code = keycode.saturating_sub(8); // XKB keycode -> evdev
        if modifier(code).is_some() {
            if pressed {
                self.held.borrow_mut().insert(code);
            } else {
                self.held.borrow_mut().remove(&code);
            }
            return true;
        }
        if pressed {
            if self.held.borrow().is_empty() {
                self.say("Hold a modifier key too (Alt, Sym, Shift or Fn).");
                return true;
            }
            let mods: Vec<u32> = self.held.borrow().iter().copied().collect();
            self.combo_lbl.set_text(&combo_label(&mods, code));
            self.captured.replace(Some((mods, code)));
            self.recording.set(false);
            self.record_btn.set_sensitive(true);
            self.combo_lbl.remove_css_class("recording");
            self.say("Pick what it does, then Save.");
        }
        true
    }

    fn save_shortcut(&self) {
        let Some((mods, key)) = self.captured.borrow().clone() else {
            self.say("Record the keys first.");
            return;
        };
        let (mut name, cmd) = self.choices[self.action.selected() as usize].clone();
        let cmd = match cmd {
            Some(c) => c,
            None => {
                let c = self.custom.text().trim().to_string();
                if c.is_empty() {
                    self.say("Type the command to run.");
                    return;
                }
                name = c.clone();
                c
            }
        };
        let mod_str = mods.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
        let mut entries: Vec<Shortcut> = shortcuts(&self.ini.borrow())
            .into_iter()
            .filter(|e| !(field(e, "key") == Some(&key.to_string()) && field(e, "modifiers") == Some(&mod_str)))
            .collect();
        let label = combo_label(&mods, key);
        entries.push(vec![
            ("label".into(), label.clone()),
            ("action".into(), name.clone()),
            ("key".into(), key.to_string()),
            ("modifiers".into(), mod_str),
            ("command".into(), cmd),
        ]);
        let ini = set_shortcuts(&self.ini.borrow(), &entries);
        self.ini.replace(ini);
        write_ini(&self.ini.borrow());
        tell_compositor();
        self.captured.replace(None);
        self.combo_lbl.set_text("no keys yet");
        self.say(&format!("Saved: {label} → {name}"));
        self.refresh_list();
    }

    fn delete_shortcut(&self, index: usize) {
        let mut entries = shortcuts(&self.ini.borrow());
        if index < entries.len() {
            entries.remove(index);
        }
        let ini = set_shortcuts(&self.ini.borrow(), &entries);
        self.ini.replace(ini);
        write_ini(&self.ini.borrow());
        tell_compositor();
        self.refresh_list();
    }
}

fn main() -> glib::ExitCode {
    app::run("org.titanpocket.input", Some("titan-input"), move |a| {
        let s = Input::new(a);
        let win = s.win.clone();
        win.connect_close_request(move |_| {
            if s.save_timer.take().is_some() {
                s.save(); // a change still waiting to be written
            }
            glib::Propagation::Proceed
        });
        win
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ini_round_trip() {
        let mut s = parse_ini(
            "# c\n[keyboard]\nrepeat-rate=30\n\n[shortcut]\nlabel=Alt + Q\nkey=16\nmodifiers=100\n\
             [shortcut]\nlabel=Sym + W\nkey=17\nmodifiers=127\n",
        );
        assert_eq!(get(&s, "keyboard", "repeat-rate"), "30");
        assert_eq!(get(&s, "keyboard", "repeat-delay"), "400");
        put(&mut s, "touchpad", "speed", "1.5");
        put(&mut s, "keyboard", "repeat-rate", "20");
        assert_eq!(shortcuts(&s).len(), 2);
        let t = ini_text(&s);
        assert!(t.contains("[keyboard]\nrepeat-rate=20") && t.contains("[touchpad]\nspeed=1.5"));
        let one = set_shortcuts(&s, &shortcuts(&s)[1..]);
        assert_eq!(shortcuts(&one).len(), 1);
    }

    #[test]
    fn labels_and_numbers() {
        assert_eq!(combo_label(&[127, 100], 16), "Sym + Alt + Q");
        assert_eq!(combo_label(&[183], 57), "Fn + Space");
        assert_eq!(key_name(2), "1");
        assert_eq!(key_name(999), "Key 999");
        assert_eq!(g(1.0), "1");
        assert_eq!(g(1.25), "1.25");
        assert_eq!(g(0.5), "0.5");
        assert_eq!(g(2.75), "2.75");
    }
}
