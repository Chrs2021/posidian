//! titan-wallpaper: display settings for the Titan Pocket, on titan-ui (the Rust port of the
//! Python titan-wallpaper in the overlay), on the Settings page as "Display", in two tabs:
//! Screen (brightness and the wallpaper) and Lock (the screen timeout, then the lock screen's PIN
//! or password and the fingerprint, lock.rs: once the Screen lock app). Run as
//! titan-lock-settings (a link to it) it opens on Lock.
//!
//! Brightness: a slider applied live through titan-brightness, which keeps the level in
//! /var/lib/titan-display/brightness; the slider follows changes made elsewhere (brightness
//! shortcuts from the Input panel, the CLI).
//!
//! Wallpaper: the images in the wallpaper folders plus a few solid colours, for Home or for the
//! lock screen. For Home, picking one writes background-image / background-type /
//! background-color (or home-wallpaper) in the [shell] section of the config in effect
//! (~/.config/weston.ini if it exists, else /etc/xdg/weston/weston.ini) and sends SIGUSR1 to the
//! shell, which redraws the background without restarting. For the lock screen it writes one
//! key, [shell] lock-wallpaper: "home" (Same as Home, the default), a wallpaper's name, an
//! image's path or a colour; the lock screen reads it each time it comes up.

mod lock;

use gtk::prelude::*;
use gtk::{gdk, gdk_pixbuf, gio, glib, pango};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};
use titan_ui::{
    app,
    frame::{self, AppWindow, Choice},
    nav::NavSlider,
    paint,
    slider::WaterSlider,
    theme, water,
};

const EXTRA: [&str; 2] = ["/usr/share/weston/pattern.png", "/usr/share/weston/background.png"];
const EXTS: [&str; 4] = [".png", ".jpg", ".jpeg", ".webp"];
const COLORS: [(&str, &str); 6] = [
    ("Midnight", "0xff101820"),
    ("Graphite", "0xff2b2d31"),
    ("Navy", "0xff002244"),
    ("Forest", "0xff1e3a2b"),
    ("Plum", "0xff3b2346"),
    ("Slate", "0xff4a5568"),
];
/// Home's own wallpapers ([shell] home-wallpaper), by name and caption
const HOME_WALLS: [(&str, &str); 3] = [("aurora", "Aurora"), ("lagoon", "Lagoon"), ("dusk", "Dusk")];
const THUMB: i32 = 200;
const TITAN_BRIGHTNESS: &str = "/usr/local/bin/titan-brightness";
const BRIGHTNESS_STATE: &str = "/var/lib/titan-display/brightness";
const BRIGHTNESS_DEFAULT: f64 = 93.0;
const SET_DELAY_MS: u64 = 60; // coalesce slider drags
const USER_HOLD: Duration = Duration::from_millis(600); // don't move the slider the user just touched
/// the screen timeout ([core] idle-time): the session locks and the screen goes off after this
/// long without input (0: never)
const TIMEOUTS: [(i64, &str); 5] = [(30, "30 s"), (60, "1 min"), (120, "2 min"), (300, "5 min"), (0, "Never")];
const SCREEN_ICON: &str = "M16 12a4 4 0 1 1-8 0a4 4 0 0 1 8 0zM12 2.5v2M12 19.5v2M2.5 12h2M19.5 12h2";
const LOCK_ICON: &str = "M6 11h12v10H6zM8.5 11V7.5a3.5 3.5 0 0 1 7 0V11M12 15v2";
const TABS: [(&str, &str); 2] = [("Screen", SCREEN_ICON), ("Lock", LOCK_ICON)];
/// the name the Screen lock app had: Display opens on its Lock tab
const LOCK_NAME: &str = "titan-lock-settings";
const SCREEN_HINT: &str = "Tap a wallpaper to use it";

const CSS: &str = "
.head { font-size: 20px; font-weight: bold; }
.tile { padding: 6px; border-radius: 20px; }
.tile .thumb { border-radius: 14px; }
.selected { background: rgba(255, 255, 255, 0.22);
            box-shadow: inset 0 0 0 2px rgba(255, 255, 255, 0.9), inset 0 0 12px rgba(255, 255, 255, 0.35); }
.caption { font-size: 15px; color: rgba(255, 255, 255, 0.85); }
";

fn config_path() -> PathBuf {
    let home = std::env::var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".config"));
    let user = home.join("weston.ini");
    if user.exists() { user } else { "/etc/xdg/weston/weston.ini".into() }
}

/// the ini text with keys of section `which` set (or, with None, removed), keeping the rest;
/// missing keys go at the end of the section (a new one at the end if there's none)
fn set_keys_text(text: &str, values: &[(&str, Option<String>)], which: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut section: Option<String> = None;
    let mut done: Vec<&str> = Vec::new();
    let mut end = None;
    for line in text.lines() {
        let s = line.trim();
        if s.starts_with('[') && s.ends_with(']') {
            if section.as_deref() == Some(which) {
                end = Some(out.len());
            }
            section = Some(s[1..s.len() - 1].trim().to_string());
            out.push(line.to_string());
            continue;
        }
        if section.as_deref() == Some(which) && s.contains('=') && !s.starts_with('#') {
            let key = s.split('=').next().unwrap().trim();
            if let Some((k, v)) = values.iter().find(|(k, _)| *k == key) {
                if let Some(v) = v {
                    if !done.contains(k) {
                        out.push(format!("{k}={v}"));
                    }
                }
                done.push(k);
                continue;
            }
        }
        out.push(line.to_string());
    }
    if section.as_deref() == Some(which) {
        end = Some(out.len());
    }
    let missing: Vec<String> = values
        .iter()
        .filter(|(k, v)| v.is_some() && !done.contains(k))
        .map(|(k, v)| format!("{k}={}", v.as_ref().unwrap()))
        .collect();
    if !missing.is_empty() {
        match end {
            None => {
                out.push(String::new());
                out.push(format!("[{which}]"));
                out.extend(missing);
            }
            Some(at) => {
                out.splice(at..at, missing);
            }
        }
    }
    out.join("\n") + "\n"
}

fn set_shell_keys(path: &Path, values: &[(&str, Option<String>)], which: &str) -> std::io::Result<()> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let tmp = format!("{}.titan-new", path.display());
    std::fs::write(&tmp, set_keys_text(&text, values, which))?;
    std::fs::rename(&tmp, path)
}

/// the last value of `key` in `[section]`
fn ini_value(text: &str, section: &str, key: &str) -> Option<String> {
    let mut sec = String::new();
    let mut value = None;
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            sec = t.trim_matches(|c| c == '[' || c == ']').trim().to_string();
        } else if sec == section && !t.starts_with('#') {
            if let Some((k, v)) = t.split_once('=') {
                if k.trim() == key {
                    value = Some(v.trim().to_string());
                }
            }
        }
    }
    value
}

/// a tile: one of Home's wallpapers, an image, a colour, or (lock screen) Home's
#[derive(Debug, Clone, PartialEq)]
enum Pick {
    Same,
    Home(String),
    Image(String),
    Color(Option<String>),
}

impl Pick {
    /// the same choice (colours compare without case)
    fn matches(&self, other: &Pick) -> bool {
        match (self, other) {
            (Pick::Color(Some(a)), Pick::Color(Some(b))) => a.eq_ignore_ascii_case(b),
            _ => self == other,
        }
    }
}

/// what's in use for Home, or the lock screen, by the config's text
fn chosen(text: &str, lock: bool) -> Pick {
    if lock {
        let v = ini_value(text, "shell", "lock-wallpaper").unwrap_or_else(|| "home".into());
        let l = v.to_lowercase();
        if l == "home" {
            return Pick::Same;
        }
        if HOME_WALLS.iter().any(|(n, _)| *n == l) {
            return Pick::Home(l);
        }
        if l.starts_with("0x") {
            return Pick::Color(Some(v));
        }
        return Pick::Image(v);
    }
    let home = ini_value(text, "shell", "home-wallpaper").map_or("aurora".into(), |v| v.to_lowercase());
    if home != "image" {
        return Pick::Home(home);
    }
    match ini_value(text, "shell", "background-image") {
        Some(i) => Pick::Image(i),
        None => Pick::Color(ini_value(text, "shell", "background-color")),
    }
}

/// SIGUSR1 to the shell (Weston's panel client, or titan-shell): it rereads its settings
fn notify_shell() {
    let Ok(rd) = std::fs::read_dir("/proc") else { return };
    for e in rd.flatten() {
        let name = e.file_name();
        let Some(pid) = name.to_str().and_then(|p| p.parse::<i32>().ok()) else { continue };
        let Ok(cmd) = std::fs::read(e.path().join("cmdline")) else { continue };
        let argv0 = cmd.split(|b| *b == 0).next().unwrap_or_default();
        if argv0.ends_with(b"/weston-desktop-shell") || argv0.ends_with(b"/titan-shell") {
            unsafe { libc::kill(pid, libc::SIGUSR1) };
        }
    }
}

fn read_brightness() -> f64 {
    std::fs::read_to_string(BRIGHTNESS_STATE)
        .ok()
        .and_then(|s| s.trim().parse::<i64>().ok())
        .map_or(BRIGHTNESS_DEFAULT, |v| v.clamp(1, 100) as f64)
}

fn image_dirs() -> Vec<PathBuf> {
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
    vec![
        "/usr/local/share/backgrounds".into(),
        "/usr/share/backgrounds".into(),
        "/usr/share/wallpapers".into(),
        home.join("Pictures"),
    ]
}

/// the pictures in the folders (each folder's files by name, then its subfolders), and the extras
fn find_images(dirs: &[PathBuf]) -> Vec<String> {
    fn walk(dir: &Path, out: &mut Vec<String>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        let (mut files, mut subs) = (Vec::new(), Vec::new());
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                // a link to a folder is listed but not walked (os.walk's way)
                if !e.file_type().is_ok_and(|t| t.is_symlink()) {
                    subs.push(p);
                }
            } else {
                files.push(p);
            }
        }
        files.sort();
        subs.sort();
        for f in files {
            let n = f.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
            if EXTS.iter().any(|x| n.ends_with(x)) {
                out.push(f.to_string_lossy().into_owned());
            }
        }
        for s in subs {
            walk(&s, out);
        }
    }
    let mut images = Vec::new();
    for d in dirs {
        walk(d, &mut images);
    }
    images.extend(EXTRA.iter().filter(|p| Path::new(p).exists()).map(|p| p.to_string()));
    let mut seen = std::collections::HashSet::new();
    images.retain(|p| seen.insert(p.clone()));
    images
}

fn filled(rgba: u32) -> gdk::Texture {
    let pb = gdk_pixbuf::Pixbuf::new(gdk_pixbuf::Colorspace::Rgb, false, 8, THUMB, THUMB).expect("a pixbuf");
    pb.fill(rgba);
    gdk::Texture::for_pixbuf(&pb)
}

fn image_thumb(path: &str) -> gdk::Texture {
    match gdk_pixbuf::Pixbuf::from_file_at_scale(path, THUMB, THUMB, false) {
        Ok(pb) => gdk::Texture::for_pixbuf(&pb),
        Err(_) => filled(0x404040ff),
    }
}

fn color_value(v: &str) -> u32 {
    u32::from_str_radix(v.trim_start_matches("0x").trim_start_matches("0X"), 16).unwrap_or(0)
}

fn color_thumb(v: &str) -> gdk::Texture {
    filled(((color_value(v) & 0xffffff) << 8) | 0xff)
}

struct Tile {
    child: gtk::FlowBoxChild,
    tile: gtk::Box,
    pick: Pick,
}

struct Display {
    win: AppWindow,
    config: PathBuf,
    flow: gtk::FlowBox,
    tiles: RefCell<Vec<Tile>>,
    lock_target: Cell<bool>,
    slider: WaterSlider,
    pending: Cell<Option<i64>>,
    timer: Cell<bool>,
    last_user: Cell<Option<Instant>>,
    _monitor: RefCell<Option<gio::FileMonitor>>,
    nav: NavSlider,
    lock_page: RefCell<Option<Rc<lock::LockPage>>>,
}

impl Display {
    fn new(app: &gtk::Application, start_tab: usize) -> Rc<Self> {
        let win = AppWindow::new(app, "Display", Some("Brightness and wallpaper"), None);
        theme::add_css(&WidgetExt::display(&win), CSS);
        theme::add_css(&WidgetExt::display(&win), lock::CSS);
        let config = config_path();
        let nav = NavSlider::new(&TABS, start_tab);
        let stack = gtk::Stack::new();
        stack.set_transition_type(gtk::StackTransitionType::Crossfade);
        stack.set_vexpand(true);
        let page = gtk::Box::new(gtk::Orientation::Vertical, 12);
        page.set_margin_bottom(18);
        let lock_tab = gtk::Box::new(gtk::Orientation::Vertical, 14);
        lock_tab.set_margin_bottom(18);

        // brightness
        let (bp, inner) = water::panel((6, 18, 8, 18), 0);
        let slider = WaterSlider::with("Brightness", read_brightness(), 1.0, 100.0, 1.0, None);
        inner.append(&slider);
        page.append(&bp);

        // the screen timeout, first on the Lock tab
        let (tp, inner) = water::panel((10, 18, 12, 18), 8);
        inner.append(&theme::label("Lock after", &["head"], 0.0));
        let now = ini_value(&std::fs::read_to_string(&config).unwrap_or_default(), "core", "idle-time")
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(0);
        let labels: Vec<&str> = TIMEOUTS.iter().map(|t| t.1).collect();
        let at = TIMEOUTS.iter().position(|t| t.0 == now).unwrap_or(0);
        let lock = Choice::new(&labels, at, true, 48, 16);
        inner.append(&lock);
        lock_tab.append(&tp);

        // the wallpaper for Home, or for the lock screen (which can also be Home's): the tiles
        // set the one chosen here
        let head = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        let sec = frame::section("Wallpaper");
        sec.set_hexpand(true);
        sec.set_valign(gtk::Align::Center);
        head.append(&sec);
        let targets = Choice::new(&["Home", "Lock screen"], 0, false, 44, 16);
        head.append(&targets);
        page.append(&head);
        let flow = gtk::FlowBox::new();
        flow.set_selection_mode(gtk::SelectionMode::None);
        flow.set_homogeneous(true);
        flow.set_min_children_per_line(3);
        flow.set_max_children_per_line(3);
        flow.set_row_spacing(10);
        flow.set_column_spacing(10);
        flow.set_activate_on_single_click(true);
        page.append(&flow);
        stack.add_named(&frame::scroll(&page, water::ACCENT), Some(TABS[0].0));
        stack.add_named(&frame::scroll(&lock_tab, water::ACCENT), Some(TABS[1].0));
        stack.set_visible_child_name(TABS[start_tab].0);
        win.body().append(&nav);
        win.body().append(&stack);

        let d = Rc::new(Display {
            win,
            config,
            flow,
            tiles: RefCell::new(Vec::new()),
            lock_target: Cell::new(false),
            slider,
            pending: Cell::new(None),
            timer: Cell::new(false),
            last_user: Cell::new(None),
            _monitor: RefCell::new(None),
            nav,
            lock_page: RefCell::new(None),
        });
        // the PIN / password panels; their kind is the header's subtitle while Lock shows
        let w = Rc::downgrade(&d);
        let lp = lock::LockPage::new(move |kind| {
            if let Some(d) = w.upgrade() {
                if d.nav.index() == 1 {
                    d.win.header().set_subtitle(Some(&format!("PIN or password: {kind}")));
                }
            }
        });
        lock_tab.append(&lp.root);
        d.lock_page.replace(Some(lp));
        let (st, w) = (stack.clone(), Rc::downgrade(&d));
        d.nav.connect_changed(move |_, i| {
            st.set_visible_child_name(TABS[i].0);
            if let Some(d) = w.upgrade() {
                d.tab_subtitle();
            }
        });

        // the lock screen's "Same as Home" (shown for the lock screen only)
        d.add_tile(Some(&paint::home_texture(THUMB, THUMB)), "Same as Home", Pick::Same);
        for (name, caption) in HOME_WALLS {
            d.add_tile(Some(&paint::wallpaper_texture(name, THUMB, THUMB)), caption, Pick::Home(name.into()));
        }
        // pictures: decoding them takes a while (~65 ms each), so the window shows first and
        // they fill in
        let mut todo = VecDeque::new();
        for path in find_images(&image_dirs()) {
            let stem = Path::new(&path).file_stem().unwrap_or_default().to_string_lossy().into_owned();
            let pic = d.add_tile(None, &stem, Pick::Image(path.clone()));
            todo.push_back((pic, path));
        }
        if !todo.is_empty() {
            glib::idle_add_local(move || {
                if let Some((pic, path)) = todo.pop_front() {
                    pic.set_paintable(Some(&image_thumb(&path)));
                }
                glib::ControlFlow::from(!todo.is_empty())
            });
        }
        for (name, value) in COLORS {
            d.add_tile(Some(&color_thumb(value)), name, Pick::Color(Some(value.into())));
        }
        d.mark();
        d.tab_subtitle();

        let w = Rc::downgrade(&d);
        d.slider.connect_value_changed(move |_, v| {
            if let Some(d) = w.upgrade() {
                d.on_brightness(v);
            }
        });
        // changes from shortcuts / the CLI
        let file = gio::File::for_path(BRIGHTNESS_STATE);
        if let Ok(mon) = file.monitor_file(gio::FileMonitorFlags::WATCH_MOVES, None::<&gio::Cancellable>) {
            let w = Rc::downgrade(&d);
            mon.connect_changed(move |_, _, _, _| {
                if let Some(d) = w.upgrade() {
                    d.show_brightness();
                }
            });
            d._monitor.replace(Some(mon));
        }
        let w = Rc::downgrade(&d);
        lock.connect_changed(move |_, i| {
            if let Some(d) = w.upgrade() {
                d.on_timeout(TIMEOUTS[i].0);
            }
        });
        let w = Rc::downgrade(&d);
        targets.connect_changed(move |_, i| {
            if let Some(d) = w.upgrade() {
                d.lock_target.set(i == 1);
                d.mark();
                d.win.header().set_subtitle(Some(if i == 1 {
                    "Tap a wallpaper for the lock screen"
                } else {
                    "Tap a wallpaper for Home"
                }));
            }
        });
        let w = Rc::downgrade(&d);
        d.flow.connect_child_activated(move |_, child| {
            if let Some(d) = w.upgrade() {
                d.on_pick(child);
            }
        });
        d
    }

    /// the header's subtitle for the tab showing
    fn tab_subtitle(&self) {
        let text = if self.nav.index() == 1 {
            let kind = self.lock_page.borrow().as_ref().map_or("", |l| l.kind_text());
            format!("PIN or password: {kind}")
        } else {
            SCREEN_HINT.to_string()
        };
        self.win.header().set_subtitle(Some(&text));
    }

    fn add_tile(&self, texture: Option<&gdk::Texture>, caption: &str, pick: Pick) -> gtk::Picture {
        let vb = gtk::Box::new(gtk::Orientation::Vertical, 6);
        vb.add_css_class("tile");
        let pic = gtk::Picture::new();
        pic.set_paintable(texture); // None: filled in later
        pic.set_can_shrink(true);
        pic.set_content_fit(gtk::ContentFit::Cover);
        pic.set_size_request(-1, 170);
        pic.set_overflow(gtk::Overflow::Hidden);
        pic.add_css_class("thumb");
        vb.append(&pic);
        let lab = theme::label(caption, &["caption"], 0.5);
        lab.set_ellipsize(pango::EllipsizeMode::End);
        lab.set_max_width_chars(14);
        vb.append(&lab);
        let child = gtk::FlowBoxChild::new();
        child.set_child(Some(&vb));
        self.flow.append(&child);
        self.tiles.borrow_mut().push(Tile { child, tile: vb, pick });
        pic
    }

    /// light the tile in use; "Same as Home" only for the lock screen
    fn mark(&self) {
        let lock = self.lock_target.get();
        let now = chosen(&std::fs::read_to_string(&self.config).unwrap_or_default(), lock);
        for t in self.tiles.borrow().iter() {
            if t.pick == Pick::Same {
                t.child.set_visible(lock);
            }
            if t.pick.matches(&now) {
                t.tile.add_css_class("selected");
            } else {
                t.tile.remove_css_class("selected");
            }
        }
    }

    fn on_pick(&self, child: &gtk::FlowBoxChild) {
        let Some(pick) = self.tiles.borrow().iter().find(|t| &t.child == child).map(|t| t.pick.clone()) else {
            return;
        };
        let keys: Vec<(&str, Option<String>)> = if self.lock_target.get() {
            // one key: Home's, a wallpaper's name, an image, a colour
            let v = match &pick {
                Pick::Same => "home".to_string(),
                Pick::Home(n) => n.clone(),
                Pick::Image(p) => p.clone(),
                Pick::Color(c) => c.clone().unwrap_or_default(),
            };
            vec![("lock-wallpaper", Some(v))]
        } else {
            match &pick {
                Pick::Same => return,
                Pick::Home(n) => vec![("home-wallpaper", Some(n.clone()))],
                Pick::Image(p) => {
                    // patterns: tile them
                    let small = gdk_pixbuf::Pixbuf::file_info(p).is_some_and(|(_, w, h)| w <= 360 && h <= 360);
                    vec![
                        ("background-image", Some(p.clone())),
                        ("background-type", Some(if small { "tile" } else { "scale-crop" }.into())),
                        ("background-color", None),
                        ("home-wallpaper", Some("image".into())),
                    ]
                }
                Pick::Color(c) => vec![
                    ("background-image", None),
                    ("background-type", None),
                    ("background-color", c.clone()),
                    ("home-wallpaper", Some("image".into())),
                ],
            }
        };
        if let Err(e) = set_shell_keys(&self.config, &keys, "shell") {
            self.win.header().set_subtitle(Some(&format!("Cannot save: {e}")));
            return;
        }
        notify_shell();
        self.mark();
        self.win.header().set_subtitle(Some(if self.lock_target.get() {
            "Lock screen wallpaper set"
        } else {
            "Wallpaper set"
        }));
    }

    fn on_timeout(&self, secs: i64) {
        if let Err(e) = set_shell_keys(&self.config, &[("idle-time", Some(secs.to_string()))], "core") {
            self.win.header().set_subtitle(Some(&format!("Cannot save: {e}")));
            return;
        }
        notify_shell(); // the compositor rereads it (reload_config)
        let text = match TIMEOUTS.iter().find(|t| t.0 == secs) {
            Some(t) if secs != 0 => format!("Locks after {}", t.1),
            _ => "Never locks by itself".into(),
        };
        self.win.header().set_subtitle(Some(&text));
    }

    fn show_brightness(&self) {
        if self.last_user.get().is_some_and(|t| t.elapsed() < USER_HOLD) || self.slider.held() {
            return;
        }
        self.slider.set_value(read_brightness(), false, true);
    }

    fn on_brightness(self: &Rc<Self>, v: f64) {
        self.last_user.set(Some(Instant::now()));
        self.pending.set(Some(v as i64));
        if !self.timer.get() {
            self.timer.set(true);
            let w = Rc::downgrade(self);
            glib::timeout_add_local_once(Duration::from_millis(SET_DELAY_MS), move || {
                if let Some(d) = w.upgrade() {
                    d.apply_brightness();
                }
            });
        }
    }

    fn apply_brightness(&self) {
        self.timer.set(false);
        let Some(level) = self.pending.take() else { return };
        if let Ok(mut child) = std::process::Command::new(TITAN_BRIGHTNESS)
            .args(["set", &level.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            std::thread::spawn(move || child.wait());
        }
    }
}

fn main() -> glib::ExitCode {
    let start_tab = usize::from(std::env::args().next().is_some_and(|a| a.rsplit('/').next() == Some(LOCK_NAME)));
    app::run("org.titanpocket.display", Some("titan-wallpaper"), move |a| {
        let d = Display::new(a, start_tab);
        let win = d.win.clone();
        win.connect_close_request(move |_| {
            let _ = &d;
            glib::Propagation::Proceed
        });
        win
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ini_keys() {
        let t = "[core]\nidle-time=60\n\n[shell]\nbackground-color=0xff000000\n# x=1\n\n[output]\nname=DSI-1\n";
        let o = set_keys_text(
            t,
            &[("background-color", None), ("background-image", Some("/a.png".into())), ("home-wallpaper", Some("image".into()))],
            "shell",
        );
        assert_eq!(o, "[core]\nidle-time=60\n\n[shell]\n# x=1\n\nbackground-image=/a.png\nhome-wallpaper=image\n[output]\nname=DSI-1\n");
        assert_eq!(set_keys_text(t, &[("idle-time", Some("0".into()))], "core"), t.replace("=60", "=0"));
        assert_eq!(set_keys_text("", &[("lock-wallpaper", Some("home".into()))], "shell"), "\n[shell]\nlock-wallpaper=home\n");
        assert_eq!(ini_value(t, "core", "idle-time").as_deref(), Some("60"));
        assert_eq!(chosen(t, false), Pick::Home("aurora".into()));
        assert_eq!(chosen(&o, false), Pick::Image("/a.png".into()));
        assert_eq!(chosen("[shell]\nhome-wallpaper=image\nbackground-color=0xFF101820\n", false), Pick::Color(Some("0xFF101820".into())));
        assert!(Pick::Color(Some("0xff101820".into())).matches(&Pick::Color(Some("0xFF101820".into()))));
        assert_eq!(chosen("[shell]\nlock-wallpaper=Dusk\n", true), Pick::Home("dusk".into()));
        assert_eq!(chosen("", true), Pick::Same);
        assert_eq!(color_value("0xff002244") & 0xffffff, 0x002244);
    }
}
