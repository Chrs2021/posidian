//! titan-remote: the touch-friendly universal IR remote for the Titan Pocket, on titan-ui (the
//! Rust port of the Python titan-remote in the overlay).
//!
//! Browses the Flipper-IRDB library (/usr/local/share/titan-ir/Flipper-IRDB) by category, brand
//! and model, or by search, and shows a remote's buttons as a grid. Signals are sent by
//! titan-ir. While a remote is shown and the window has focus, the phone's volume keys send the
//! remote's Vol+/Vol- instead of changing the phone's volume (see titan-powerkey).
//!
//! Favorites and recent remotes: ~/.config/titan-remote/state.json

use gtk::prelude::*;
use gtk::{gdk, glib, pango};
use std::{
    cell::{Cell, RefCell},
    io::{BufRead, BufReader},
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};
use titan_ui::{
    app, assets,
    frame::{self, AppWindow},
    glass::GlassButton,
    theme, water,
};

const LIBRARY: &str = "/usr/local/share/titan-ir/Flipper-IRDB";
const TITAN_IR: &str = "/usr/local/bin/titan-ir";
const VOL_KEYS_GRAB: &str = "/run/titan/volume-keys.grab";
const SKIP_TOP: [&str; 2] = ["_Converted_", ".git"];
const MAX_RESULTS: usize = 150;
const TVB_IDLE: &str = "Turns off TVs nearby: every TV power code in the library";

const CSS: &str = "
.item { font-size: 22px; }
.detail { font-size: 15px; color: rgba(255, 255, 255, 0.78); }
.progress { font-size: 17px; color: rgba(255, 255, 255, 0.78); }
.empty { font-size: 19px; color: rgba(255, 255, 255, 0.78); }
entry { min-height: 52px; font-size: 21px; }
list row { min-height: 64px; padding: 0 16px; }
";

const STAR: &str = "M12 3.5l2.6 5.4 5.9.8-4.3 4.1 1 5.8L12 16.9l-5.2 2.7 1-5.8-4.3-4.1 5.9-.8z";

/// buttons shown first, in this order (matched on normalized names)
const PRIORITY: &[&[&str]] = &[
    &["power", "power_on", "on_off", "onoff", "standby"],
    &["vol_up", "volup", "volume_up", "vol+", "vplus"],
    &["vol_dn", "vol_down", "voldown", "volume_down", "vol-", "vminus"],
    &["mute"],
    &["ch_next", "ch_up", "chup", "channel_up", "ch+", "ch_plus"],
    &["ch_prev", "ch_down", "chdown", "channel_down", "ch-", "ch_minus"],
    &["input", "source", "src", "tv_av", "av"],
    &["menu"],
    &["home"],
    &["back", "return", "exit"],
    &["ok", "enter", "select"],
    &["up"],
    &["down"],
    &["left"],
    &["right"],
    &["play"],
    &["pause"],
    &["play_pause", "playpause"],
    &["stop"],
];
const VOL_UP: usize = 1;
const VOL_DN: usize = 2;

/// lower case, runs of spaces and dashes as one underscore
fn norm(name: &str) -> String {
    let mut out = String::new();
    let mut gap = false;
    for c in name.trim().to_lowercase().chars() {
        if c.is_whitespace() || c == '-' {
            if !gap {
                out.push('_');
            }
            gap = true;
        } else {
            out.push(c);
            gap = false;
        }
    }
    out
}

fn in_group(name: &str, group: usize) -> bool {
    PRIORITY[group].contains(&norm(name).as_str())
}

/// a remote file's buttons: the common ones first (PRIORITY's order), then the rest as in the file
fn button_names_of(text: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for line in text.lines() {
        if let Some(n) = line.strip_prefix("name:") {
            let n = n.trim();
            if !n.is_empty() && !names.iter().any(|x| x == n) {
                names.push(n.to_string());
            }
        }
    }
    let key = |i: usize, n: &str| {
        let k = norm(n);
        match PRIORITY.iter().position(|g| g.contains(&k.as_str())) {
            Some(p) => (0, p),
            None => (1, i),
        }
    };
    let mut keyed: Vec<((i32, usize), String)> = names.iter().enumerate().map(|(i, n)| (key(i, n), n.clone())).collect();
    keyed.sort_by_key(|k| k.0);
    keyed.into_iter().map(|k| k.1).collect()
}

fn button_names(path: &Path) -> Vec<String> {
    std::fs::read(path).map(|b| button_names_of(&String::from_utf8_lossy(&b))).unwrap_or_default()
}

fn pretty(s: &str) -> String {
    s.replace('_', " ")
}

fn stem(rel: &str) -> String {
    Path::new(rel).file_stem().unwrap_or_default().to_string_lossy().into_owned()
}

fn dirname(rel: &str) -> String {
    rel.rsplit_once('/').map_or(String::new(), |(d, _)| d.to_string())
}

fn basename(rel: &str) -> String {
    rel.rsplit_once('/').map_or(rel.to_string(), |(_, b)| b.to_string())
}

/// every .ir file under the library, relative to it: each folder's files by name, then its
/// subfolders by name (the top's without SKIP_TOP)
fn build_index(root: &Path) -> Vec<String> {
    fn walk(dir: &Path, rel: &str, top: bool, out: &mut Vec<String>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        let (mut files, mut dirs) = (Vec::new(), Vec::new());
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let p = e.path();
            if p.is_dir() {
                let link = e.file_type().is_ok_and(|t| t.is_symlink());
                if !link && !(top && SKIP_TOP.contains(&name.as_str())) {
                    dirs.push(name);
                }
            } else {
                files.push(name);
            }
        }
        files.sort();
        dirs.sort();
        let join = |n: &str| if rel.is_empty() { n.to_string() } else { format!("{rel}/{n}") };
        out.extend(files.iter().filter(|n| n.ends_with(".ir")).map(|n| join(n)));
        for d in dirs {
            walk(&dir.join(&d), &join(&d), false, out);
        }
    }
    let mut out = Vec::new();
    walk(root, "", true, &mut out);
    out
}

/// (subfolders, files) directly under prefix ("" = the top)
fn children(index: &[String], prefix: &str) -> (Vec<String>, Vec<String>) {
    let mut dirs = std::collections::BTreeSet::new();
    let mut files = Vec::new();
    for rel in index {
        let rest = if prefix.is_empty() {
            rel.as_str()
        } else {
            match rel.strip_prefix(prefix).and_then(|r| r.strip_prefix('/')) {
                Some(r) => r,
                None => continue,
            }
        };
        match rest.split_once('/') {
            Some((d, _)) => {
                dirs.insert(d.to_string());
            }
            None => files.push(rel.clone()),
        }
    }
    (dirs.into_iter().collect(), files)
}

fn search(index: &[String], text: &str) -> Vec<String> {
    let words: Vec<String> = text.to_lowercase().split_whitespace().map(str::to_string).collect();
    index.iter().filter(|r| {
        let l = r.to_lowercase();
        words.iter().all(|w| l.contains(w))
    }).cloned().collect()
}

/// one line of "titan-ir tvbgone -p": the status (and the fraction done)
fn tvb_line(line: &str) -> Option<(String, Option<f64>)> {
    let line = line.trim();
    if let Some((nt, name)) = line.split_once(' ') {
        if let Some((n, t)) = nt.split_once('/') {
            if let (Ok(n), Ok(t)) = (n.parse::<u64>(), t.parse::<u64>()) {
                if t > 0 && nt.bytes().all(|b| b.is_ascii_digit() || b == b'/') {
                    return Some((format!("Sending {n}/{t} · {}", pretty(name)), Some(n as f64 / t as f64)));
                }
            }
        }
    }
    if let Some((_, why)) = line.split_once("titan-ir: halted ") {
        if line.starts_with("titan-ir: halted") {
            return Some((format!("Stopped ({why})"), None));
        }
    }
    if line.starts_with("titan-ir:") {
        return Some((line.to_string(), None));
    }
    None
}

fn state_path() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/root".into())).join(".config/titan-remote/state.json")
}

#[derive(Default)]
struct State {
    favorites: Vec<String>,
    recent: Vec<String>,
}

impl State {
    fn load() -> Self {
        let v: serde_json::Value = std::fs::read(state_path())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or(serde_json::Value::Null);
        let list = |k: &str| -> Vec<String> {
            v.get(k)
                .and_then(|a| a.as_array())
                .map(|a| a.iter().filter_map(|s| s.as_str().map(str::to_string)).collect())
                .unwrap_or_default()
        };
        State { favorites: list("favorites"), recent: list("recent") }
    }

    fn save(&self) {
        let p = state_path();
        let _ = std::fs::create_dir_all(p.parent().unwrap());
        let v = serde_json::json!({"favorites": self.favorites, "recent": self.recent});
        let mut out = Vec::new();
        let fmt = serde_json::ser::PrettyFormatter::with_indent(b" ");
        let mut ser = serde_json::Serializer::with_formatter(&mut out, fmt);
        if serde::Serialize::serialize(&v, &mut ser).is_err() {
            return;
        }
        let tmp = p.with_extension("json.new");
        if std::fs::write(&tmp, out).is_ok() {
            let _ = std::fs::rename(&tmp, &p);
        }
    }

    fn used(&mut self, rel: &str) {
        self.recent.retain(|r| r != rel);
        self.recent.insert(0, rel.to_string());
        self.recent.truncate(12);
        self.save();
    }

    fn toggle_favorite(&mut self, rel: &str) -> bool {
        if self.favorites.iter().any(|r| r == rel) {
            self.favorites.retain(|r| r != rel);
        } else {
            self.favorites.push(rel.to_string());
        }
        self.save();
        self.favorites.iter().any(|r| r == rel)
    }
}

#[derive(Clone, PartialEq)]
enum Page {
    Home,
    Folder(String),
    Remote(String),
}

struct Tvb {
    proc: Option<std::process::Child>,
    status: String,
    fraction: f64,
    /// the card's label and bar, while one is shown
    widgets: Option<(gtk::Label, gtk::ProgressBar)>,
    watch: Option<glib::SourceId>,
}

struct Remote {
    win: AppWindow,
    star: GlassButton,
    content: gtk::Box,
    state: RefCell<State>,
    index: Vec<String>,
    remote: RefCell<Option<String>>,
    remote_buttons: RefCell<Vec<String>>,
    history: RefCell<Vec<Page>>,
    page: RefCell<Option<Page>>,
    search: RefCell<Option<gtk::SearchEntry>>,
    home_body: RefCell<Option<gtk::Box>>,
    tvb: RefCell<Tvb>,
    weak: RefCell<std::rc::Weak<Remote>>,
    closing: Cell<bool>,
}

impl Remote {
    fn new(app: &gtk::Application) -> Rc<Self> {
        let star = GlassButton::new(None).with_icon(STAR).with_height(46);
        // the header: back goes up a level, or closes at the top
        let win = AppWindow::new(app, "Remote", Some(" "), None);
        win.header().add_action(&star);
        theme::add_css(&WidgetExt::display(&win), CSS);
        win.header().subtitle_label().set_ellipsize(pango::EllipsizeMode::Start);
        let content = gtk::Box::new(gtk::Orientation::Vertical, 10);
        content.set_vexpand(true);
        win.body().append(&content);
        let r = Rc::new(Remote {
            win,
            star,
            content,
            state: RefCell::new(State::load()),
            index: build_index(Path::new(LIBRARY)),
            remote: RefCell::new(None),
            remote_buttons: RefCell::new(Vec::new()),
            history: RefCell::new(Vec::new()),
            page: RefCell::new(None),
            search: RefCell::new(None),
            home_body: RefCell::new(None),
            tvb: RefCell::new(Tvb { proc: None, status: TVB_IDLE.into(), fraction: 0.0, widgets: None, watch: None }),
            weak: RefCell::new(std::rc::Weak::new()),
            closing: Cell::new(false),
        });
        r.weak.replace(Rc::downgrade(&r));
        let w = Rc::downgrade(&r);
        r.star.connect_clicked(move |_| {
            if let Some(r) = w.upgrade() {
                r.toggle_star();
            }
        });
        let w = Rc::downgrade(&r);
        r.win.header().set_on_back(move || {
            if let Some(r) = w.upgrade() {
                r.go_back();
            }
        });
        let w = Rc::downgrade(&r);
        r.win.connect_is_active_notify(move |_| {
            if let Some(r) = w.upgrade() {
                r.update_grab(None);
            }
        });
        let w = Rc::downgrade(&r);
        r.win.connect_close_request(move |_| {
            if let Some(r) = w.upgrade() {
                r.on_quit();
            }
            glib::Propagation::Proceed
        });
        let keys = gtk::EventControllerKey::new();
        let w = Rc::downgrade(&r);
        keys.connect_key_pressed(move |_, keyval, _, _| match w.upgrade() {
            Some(r) => r.on_key(keyval),
            None => glib::Propagation::Proceed,
        });
        r.win.add_controller(keys);
        r.show_home();
        r
    }

    fn me(&self) -> std::rc::Weak<Remote> {
        self.weak.borrow().clone()
    }

    // ---- pages

    fn set_page<W: IsA<gtk::Widget>>(&self, widget: &W, title: &str, subtitle: &str, remote: Option<&str>, push: bool) {
        if push {
            if let Some(p) = self.page.borrow().clone() {
                self.history.borrow_mut().push(p);
            }
        }
        while let Some(c) = self.content.first_child() {
            self.content.remove(&c);
        }
        widget.set_vexpand(true);
        self.content.append(widget);
        self.win.header().set_title(title);
        self.win.header().set_subtitle(Some(subtitle));
        self.remote.replace(remote.map(str::to_string));
        self.star.set_visible(remote.is_some());
        if let Some(rel) = remote {
            let fav = self.state.borrow().favorites.iter().any(|f| f == rel);
            self.star.set_kind(if fav { "lit" } else { "" });
        }
        self.update_grab(None);
    }

    fn show(&self, page: Page, push: bool) {
        match page {
            Page::Home => self.show_home(),
            Page::Folder(p) => self.show_folder(&p, push),
            Page::Remote(r) => self.show_remote(&r, push),
        }
    }

    fn go_back(&self) {
        let prev = self.history.borrow_mut().pop();
        match prev {
            Some(p) => self.show(p, false),
            None => self.win.close(),
        }
    }

    fn scrolled<W: IsA<gtk::Widget>>(child: &W) -> gtk::Overlay {
        let page = gtk::Box::new(gtk::Orientation::Vertical, 8);
        page.set_margin_bottom(16);
        page.append(child);
        frame::scroll(&page, water::ACCENT)
    }

    /// items: (label, detail, payload), in a glass panel
    fn list_rows(&self, items: Vec<(String, String, Page)>) -> gtk::Box {
        let lb = gtk::ListBox::new();
        lb.set_selection_mode(gtk::SelectionMode::None);
        lb.set_activate_on_single_click(true);
        let mut pages = Vec::new();
        for (text, detail, payload) in items {
            let row = gtk::ListBoxRow::new();
            let vb = gtk::Box::new(gtk::Orientation::Vertical, 0);
            vb.set_valign(gtk::Align::Center);
            let t = theme::label(&text, &["item"], 0.0);
            t.set_ellipsize(pango::EllipsizeMode::End);
            vb.append(&t);
            if !detail.is_empty() {
                let d = theme::label(&detail, &["detail"], 0.0);
                d.set_ellipsize(pango::EllipsizeMode::Start);
                vb.append(&d);
            }
            row.set_child(Some(&vb));
            lb.append(&row);
            pages.push(payload);
        }
        let w = self.me();
        lb.connect_row_activated(move |_, row| {
            let (Some(r), Some(p)) = (w.upgrade(), pages.get(row.index() as usize).cloned()) else { return };
            r.show(p, true);
        });
        let (p, inner) = water::panel((4, 0, 4, 0), 0);
        inner.append(&lb);
        p
    }

    fn file_items(rels: &[String]) -> Vec<(String, String, Page)> {
        rels.iter().map(|r| (pretty(&stem(r)), pretty(&dirname(r)), Page::Remote(r.clone()))).collect()
    }

    fn show_home(&self) {
        let bx = gtk::Box::new(gtk::Orientation::Vertical, 10);
        let search = gtk::SearchEntry::new();
        search.set_placeholder_text(Some(&format!("Search {} remotes", self.index.len())));
        bx.append(&search);
        let home_body = gtk::Box::new(gtk::Orientation::Vertical, 8);
        bx.append(&Self::scrolled(&home_body));
        let w = self.me();
        search.connect_search_changed(move |_| {
            if let Some(r) = w.upgrade() {
                r.fill_home();
            }
        });
        self.search.replace(Some(search.clone()));
        self.home_body.replace(Some(home_body));
        self.history.borrow_mut().clear();
        self.page.replace(None);
        self.set_page(&bx, "Remote", "Flipper IR library", None, false);
        self.page.replace(Some(Page::Home));
        self.fill_home();
        search.grab_focus();
    }

    fn tvbgone_card(&self) -> gtk::Box {
        let (bx, inner) = water::panel((12, 18, 12, 18), 8);
        let mut t = self.tvb.borrow_mut();
        let running = t.proc.is_some();
        let b = GlassButton::new(Some(if running { "Stop TV-B-Gone" } else { "TV-B-Gone" }))
            .with_icon(assets::icon(if running { "stop" } else { "remote" }))
            .with_kind(if running { "destructive" } else { "suggested" })
            .with_height(58)
            .with_text_size(20);
        b.set_halign(gtk::Align::Start);
        let w = self.me();
        b.connect_clicked(move |_| {
            if let Some(r) = w.upgrade() {
                r.tvbgone_toggle();
            }
        });
        inner.append(&b);
        let bar = gtk::ProgressBar::new();
        bar.set_fraction(t.fraction);
        bar.set_visible(running);
        inner.append(&bar);
        let label = theme::label(&t.status, &["progress"], 0.0);
        label.set_ellipsize(pango::EllipsizeMode::End);
        inner.append(&label);
        t.widgets = Some((label, bar));
        bx
    }

    fn tvbgone_set(&self, status: Option<String>, fraction: Option<f64>) {
        let mut t = self.tvb.borrow_mut();
        if let Some(s) = status {
            t.status = s;
        }
        if let Some(f) = fraction {
            t.fraction = f;
        }
        if let Some((label, bar)) = &t.widgets {
            if label.parent().is_some() {
                label.set_text(&t.status);
                bar.set_fraction(t.fraction);
            }
        }
    }

    fn tvbgone_toggle(&self) {
        if self.tvb.borrow().proc.is_some() {
            let _ = std::process::Command::new(TITAN_IR).arg("stop").stderr(std::process::Stdio::null()).status();
            return;
        }
        // stdout and stderr both into one pipe, as "stderr=STDOUT"
        let (rd, wr) = match std::io::pipe() {
            Ok(p) => p,
            Err(e) => return self.tvbgone_set(Some(e.to_string()), None),
        };
        let child = match wr.try_clone() {
            Ok(wr2) => std::process::Command::new(TITAN_IR).args(["tvbgone", "-p"]).stdout(wr).stderr(wr2).spawn(),
            Err(e) => Err(e),
        };
        let child = match child {
            Ok(c) => c,
            Err(e) => return self.tvbgone_set(Some(e.to_string()), None),
        };
        self.tvb.borrow_mut().proc = Some(child);
        self.tvbgone_set(Some("Starting…".into()), Some(0.0));
        let fd = rd.as_raw_fd();
        let mut reader = BufReader::new(rd);
        let w = self.me();
        let id = glib::source::unix_fd_add_local(fd, glib::IOCondition::IN | glib::IOCondition::HUP, move |_, _| {
            let Some(r) = w.upgrade() else { return glib::ControlFlow::Break };
            // every whole line read (a read can bring several)
            loop {
                let mut line = String::new();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => {
                        r.tvbgone_done();
                        return glib::ControlFlow::Break;
                    }
                    Ok(_) => {
                        if let Some((s, f)) = tvb_line(&line) {
                            r.tvbgone_set(Some(s), f);
                        }
                    }
                }
                if !reader.buffer().contains(&b'\n') {
                    return glib::ControlFlow::Continue;
                }
            }
        });
        self.tvb.borrow_mut().watch = Some(id);
        self.refresh_home();
    }

    fn tvbgone_done(&self) {
        let proc = {
            let mut t = self.tvb.borrow_mut();
            t.watch = None;
            t.proc.take()
        };
        let ok = proc.and_then(|mut p| p.wait().ok()).is_some_and(|s| s.success());
        if ok && !self.tvb.borrow().status.starts_with("Stopped") {
            self.tvbgone_set(Some("Done: all codes sent".into()), Some(1.0));
        }
        if !self.closing.get() {
            self.refresh_home();
        }
    }

    fn refresh_home(&self) {
        if *self.page.borrow() == Some(Page::Home) && self.home_body.borrow().is_some() {
            self.fill_home();
        }
    }

    fn fill_home(&self) {
        let Some(body) = self.home_body.borrow().clone() else { return };
        while let Some(c) = body.first_child() {
            body.remove(&c);
        }
        let text = self.search.borrow().as_ref().map(|s| s.text().to_string()).unwrap_or_default();
        if text.split_whitespace().next().is_some() {
            let hits = search(&self.index, &text);
            let n = hits.len();
            body.append(&frame::section(&format!(
                "{n} match{}{}",
                if n == 1 { "" } else { "es" },
                if n > MAX_RESULTS { format!(" (first {MAX_RESULTS})") } else { String::new() }
            )));
            if n > 0 {
                body.append(&self.list_rows(Self::file_items(&hits[..n.min(MAX_RESULTS)])));
            }
            return;
        }
        body.append(&self.tvbgone_card());
        let favs: Vec<String> = self.state.borrow().favorites.iter().filter(|r| self.index.contains(r)).cloned().collect();
        if !favs.is_empty() {
            body.append(&frame::section("Favorites"));
            body.append(&self.list_rows(Self::file_items(&favs)));
        }
        let recent: Vec<String> = self
            .state
            .borrow()
            .recent
            .iter()
            .filter(|r| self.index.contains(r) && !favs.contains(r))
            .take(6)
            .cloned()
            .collect();
        if !recent.is_empty() {
            body.append(&frame::section("Recent"));
            body.append(&self.list_rows(Self::file_items(&recent)));
        }
        body.append(&frame::section("Browse"));
        let grid = gtk::Grid::new();
        grid.set_row_spacing(10);
        grid.set_column_spacing(10);
        grid.set_column_homogeneous(true);
        for (k, cat) in children(&self.index, "").0.into_iter().enumerate() {
            let b = GlassButton::new(Some(&pretty(&cat))).with_height(62).with_text_size(19);
            b.set_hexpand(true);
            let w = self.me();
            b.connect_clicked(move |_| {
                if let Some(r) = w.upgrade() {
                    r.show_folder(&cat, true);
                }
            });
            grid.attach(&b, (k % 2) as i32, (k / 2) as i32, 1, 1);
        }
        body.append(&grid);
    }

    fn show_folder(&self, prefix: &str, push: bool) {
        let (dirs, files) = children(&self.index, prefix);
        let mut items: Vec<(String, String, Page)> =
            dirs.iter().map(|d| (pretty(d), String::new(), Page::Folder(format!("{prefix}/{d}")))).collect();
        items.extend(Self::file_items(&files).into_iter().map(|(t, _, p)| (t, String::new(), p)));
        let page = Self::scrolled(&self.list_rows(items));
        self.set_page(&page, &pretty(&basename(prefix)), &pretty(&dirname(prefix)), None, push);
        self.page.replace(Some(Page::Folder(prefix.to_string())));
    }

    fn show_remote(&self, rel: &str, push: bool) {
        let names = button_names(&Path::new(LIBRARY).join(rel));
        self.remote_buttons.replace(names.clone());
        // the keypad: glass keys, three a row, power in red
        let grid = gtk::Grid::new();
        grid.set_row_spacing(10);
        grid.set_column_spacing(10);
        grid.set_column_homogeneous(true);
        for (k, n) in names.iter().enumerate() {
            let power = in_group(n, 0);
            let b = GlassButton::new(Some(&pretty(n)))
                .with_height(70)
                .with_text_size(19)
                .with_kind(if power { "destructive" } else { "" });
            b.set_hexpand(true);
            let (w, n) = (self.me(), n.clone());
            b.connect_clicked(move |b| {
                if let Some(r) = w.upgrade() {
                    r.send(&n, Some((b, power)));
                }
            });
            grid.attach(&b, (k % 3) as i32, (k / 3) as i32, 1, 1);
        }
        let title = pretty(&stem(rel));
        let sub = pretty(&dirname(rel));
        if names.is_empty() {
            self.set_page(&theme::label("No buttons in this file", &["empty"], 0.0), &title, &sub, Some(rel), push);
        } else {
            self.set_page(&Self::scrolled(&grid), &title, &sub, Some(rel), push);
        }
        self.page.replace(Some(Page::Remote(rel.to_string())));
        self.state.borrow_mut().used(rel);
    }

    // ---- actions

    fn send(&self, name: &str, button: Option<(&GlassButton, bool)>) {
        let Some(remote) = self.remote.borrow().clone() else { return };
        let r = std::process::Command::new(TITAN_IR)
            .arg("send")
            .arg(Path::new(LIBRARY).join(remote))
            .arg(name)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        match r {
            Ok(child) => {
                std::thread::spawn(move || {
                    let mut c = child;
                    let _ = c.wait();
                });
            }
            Err(e) => {
                self.win.header().set_subtitle(Some(&e.to_string()));
                return;
            }
        }
        if let Some((b, power)) = button {
            // it lights up as it sends
            b.set_kind("lit");
            let b = b.clone();
            glib::timeout_add_local_once(Duration::from_millis(180), move || {
                b.set_kind(if power { "destructive" } else { "" });
            });
        }
    }

    fn toggle_star(&self) {
        let Some(rel) = self.remote.borrow().clone() else { return };
        let fav = self.state.borrow_mut().toggle_favorite(&rel);
        self.star.set_kind(if fav { "lit" } else { "" });
    }

    fn find_button(&self, group: usize) -> Option<String> {
        self.remote_buttons.borrow().iter().find(|n| in_group(n, group)).cloned()
    }

    fn has_volume(&self) -> bool {
        self.remote.borrow().is_some() && (self.find_button(VOL_UP).is_some() || self.find_button(VOL_DN).is_some())
    }

    /// own the hardware volume keys while a remote with volume is shown
    fn update_grab(&self, focused: Option<bool>) {
        let focused = focused.unwrap_or_else(|| self.win.is_active());
        if focused && self.has_volume() {
            // our PID: titan-powerkey ignores the grab once we're gone
            let _ = std::fs::write(VOL_KEYS_GRAB, format!("{}\n", std::process::id()));
        } else if Path::new(VOL_KEYS_GRAB).exists() {
            let _ = std::fs::remove_file(VOL_KEYS_GRAB);
        }
    }

    fn on_key(&self, keyval: gdk::Key) -> glib::Propagation {
        let name = keyval.name().map(|n| n.to_string()).unwrap_or_default();
        if (name == "XF86AudioRaiseVolume" || name == "XF86AudioLowerVolume") && self.has_volume() {
            if let Some(b) = self.find_button(if name == "XF86AudioRaiseVolume" { VOL_UP } else { VOL_DN }) {
                self.send(&b, None);
            }
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    }

    fn on_quit(&self) {
        self.closing.set(true);
        if self.tvb.borrow().proc.is_some() {
            let _ = std::process::Command::new(TITAN_IR).arg("stop").stderr(std::process::Stdio::null()).status();
        }
        self.remote.replace(None);
        self.update_grab(Some(false));
    }
}

fn main() -> glib::ExitCode {
    app::run("org.titanpocket.remote", Some("titan-remote"), move |a| {
        let r = Remote::new(a);
        let win = r.win.clone();
        win.connect_destroy(move |_| {
            let _ = &r;
        });
        win
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn library() {
        assert_eq!(norm("  Vol - Up "), "vol_up");
        assert_eq!(norm("CH+"), "ch+");
        let names = button_names_of("name: Mute\nname: Foo\nname: POWER\nname: Vol_up\nname: Foo\nname: Bar\n");
        assert_eq!(names, ["POWER", "Vol_up", "Mute", "Foo", "Bar"]);
        let idx: Vec<String> =
            ["TVs/Samsung/a.ir", "TVs/LG/b.ir", "TVs/top.ir", "ACs/x.ir"].iter().map(|s| s.to_string()).collect();
        assert_eq!(children(&idx, ""), (vec!["ACs".into(), "TVs".into()], vec![]));
        assert_eq!(children(&idx, "TVs"), (vec!["LG".into(), "Samsung".into()], vec!["TVs/top.ir".into()]));
        assert_eq!(search(&idx, "tvs SAM"), ["TVs/Samsung/a.ir"]);
        assert_eq!(dirname("TVs/Samsung/a.ir"), "TVs/Samsung");
        assert_eq!(basename("TVs"), "TVs");
        assert_eq!(dirname("TVs"), "");
        assert_eq!(tvb_line("3/120 Samsung_TV\n"), Some(("Sending 3/120 · Samsung TV".into(), Some(0.025))));
        assert_eq!(tvb_line("titan-ir: halted by stop"), Some(("Stopped (by stop)".into(), None)));
        assert_eq!(tvb_line("titan-ir: no device"), Some(("titan-ir: no device".into(), None)));
        assert_eq!(tvb_line("hello"), None);
    }
}
