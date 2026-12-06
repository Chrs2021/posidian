//! titan-messages: text messages for the Titan Pocket, and a proof of concept for GTK apps in
//! Rust beside the Python ones. Conversations from titan-ims's store, sending through its socket.
//! It has the Python apps' CSS, but not yet their GPU water controls (docs/desktop.md).
mod db;
mod ims;

use gtk::prelude::*;
use gtk::{gdk, glib};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

const THEME: &str = include_str!("theme.css");
mod edge;
const CSS: &str = "
.page-list row { background: none; padding: 0; }
.thread-row { padding: 12px 18px; }
.peer { font-weight: 700; font-size: 17px; }
.preview { color: @titan_dim; font-size: 14px; }
.when { color: @titan_dim; font-size: 12px; }
.unread { background: @titan_accent; color: @titan_ink; border-radius: 10px; padding: 0 7px; font-size: 12px; font-weight: 700; text-shadow: none; }
.bubble { border-radius: 18px; padding: 8px 13px; font-size: 16px; }
.mms-pic { border-radius: 14px; }
.pick { border-radius: 10px; padding: 2px; }
.pick-on { background: rgba(255,210,74,0.8); }
.bubble-in { background: rgba(255,255,255,0.16); }
.bubble-out { background: rgba(255,210,74,0.30); }
.failed { color: @titan_danger; font-size: 12px; }
.note { color: @titan_dim; font-size: 12px; }
.empty { color: @titan_dim; font-size: 16px; }
entry { min-height: 44px; }
.msg-class { min-height: 44px; font-size: 13px; padding: 0 8px; }
";
const NEWEST: i64 = 500;
/// where the camera and screenshots put pictures: the attach strip shows the newest
const PICKS: usize = 12;

/// A number as titan-ims stores it (util::e164 there): US numbers get +1, so the thread the
/// app opens is the one the store files the message under
fn e164(n: &str) -> String {
    let digits = n.chars().all(|c| c.is_ascii_digit());
    if n.len() == 10 && digits {
        format!("+1{n}")
    } else if n.len() == 11 && n.starts_with('1') && digits {
        format!("+{n}")
    } else {
        n.to_string()
    }
}

thread_local! {
    /// the contacts (titan-contacts, the phone app's) as numbers to names, and when their file
    /// was read
    static NAMES: std::cell::RefCell<(Option<SystemTime>, titan_contacts::store::Index)> = Default::default();
}

/// a number's contact name, else the number
fn name_of(n: &str) -> String {
    NAMES.with(|c| {
        let mut c = c.borrow_mut();
        let dir = titan_contacts::store::data_dir();
        let stamp = titan_contacts::store::Book::stamp(&dir);
        if stamp != c.0 {
            *c = (stamp, titan_contacts::store::Index::of(&titan_contacts::store::Book::load(&dir)));
        }
        c.1.lookup(n).map(|m| m.name).unwrap_or_else(|| n.to_string())
    })
}

/// A thread's name: a group's numbers, comma-separated in the store, shown with spaces; each a
/// contact's name where it's one
fn peer_title(peer: &str) -> String {
    peer.split(',').map(name_of).collect::<Vec<_>>().join(", ")
}

/// The newest pictures under ~/Pictures (one level of folders), newest first
fn recent_pictures() -> Vec<String> {
    let mut found: Vec<(std::time::SystemTime, String)> = vec![];
    let pictures = std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| "/root".into())).join("Pictures");
    let mut dirs = vec![pictures.clone()];
    if let Ok(rd) = std::fs::read_dir(&pictures) {
        dirs.extend(rd.flatten().filter(|e| e.path().is_dir()).map(|e| e.path()));
    }
    for d in dirs {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            let ext = p.extension().map(|x| x.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
            if matches!(ext.as_str(), "jpg" | "jpeg" | "png" | "gif") {
                if let Ok(t) = e.metadata().and_then(|m| m.modified()) {
                    found.push((t, p.to_string_lossy().into_owned()));
                }
            }
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found.into_iter().take(PICKS).map(|f| f.1).collect()
}

/// GTK on the A73s: on the A53s it renders at half the frame rate (titan_water4.use_big_cores)
fn use_big_cores() {
    let mut best: Vec<(usize, u32)> = Vec::new();
    for cpu in 0..16 {
        let p = format!("/sys/devices/system/cpu/cpu{cpu}/cpu_capacity");
        if let Some(c) = std::fs::read_to_string(p).ok().and_then(|s| s.trim().parse().ok()) {
            best.push((cpu, c));
        }
    }
    let Some(top) = best.iter().map(|b| b.1).max() else { return };
    unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        for (cpu, c) in &best {
            if *c == top {
                libc::CPU_SET(*cpu, &mut set);
            }
        }
        libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &set);
    }
}

/// One at a time: a second launch quits. The lock lasts as long as the process.
fn single_instance() -> bool {
    use std::os::fd::IntoRawFd;
    let dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
    let Ok(f) = std::fs::File::create(format!("{dir}/titan-messages.lock")) else { return true };
    unsafe { libc::flock(f.into_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 }
}

fn when(at: i64) -> String {
    glib::DateTime::from_unix_local(at)
        .and_then(|d| d.format("%b %-d, %H:%M"))
        .map(|s| s.to_string())
        .unwrap_or_default()
}

fn label(text: &str, class: &str) -> gtk::Label {
    let l = gtk::Label::new(Some(text));
    l.set_xalign(0.0);
    if !class.is_empty() {
        l.add_css_class(class);
    }
    l
}

fn clear(list: &gtk::ListBox) {
    while let Some(c) = list.first_child() {
        list.remove(&c);
    }
}

/// The Home screen's wallpaper, if it is an image; otherwise the board's aurora in CSS
fn wallpaper() -> gtk::Widget {
    let ini = std::fs::read_to_string(std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| "/root".into())).join(".config/weston.ini"))
        .or_else(|_| std::fs::read_to_string("/etc/xdg/weston/weston.ini"))
        .unwrap_or_default();
    let (mut home, mut image) = (String::new(), String::new());
    let mut shell = false;
    for line in ini.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            shell = t == "[shell]";
        } else if let (true, Some((k, v))) = (shell, t.split_once('=')) {
            match k.trim() {
                "home-wallpaper" => home = v.trim().to_lowercase(),
                "background-image" => image = v.trim().to_string(),
                _ => {}
            }
        }
    }
    if home == "image" && std::path::Path::new(&image).exists() {
        let p = gtk::Picture::for_filename(&image);
        p.set_content_fit(gtk::ContentFit::Cover);
        p.set_can_shrink(true);
        return p.upcast();
    }
    let b = gtk::Box::new(gtk::Orientation::Vertical, 0);
    b.add_css_class("wall");
    b.upcast()
}

struct App {
    window: gtk::ApplicationWindow,
    stack: gtk::Stack,
    title: gtk::Label,
    subtitle: gtk::Label,
    new_btn: gtk::Button,
    threads: gtk::ListBox,
    empty: gtk::Label,
    messages: gtk::ListBox,
    scroller: gtk::ScrolledWindow,
    to: gtk::Entry,
    text: gtk::Entry,
    class_sel: Rc<Cell<u32>>,
    picks: gtk::Box,
    pick_scroll: gtk::ScrolledWindow,
    attach: RefCell<Option<String>>,
    peer: RefCell<Option<String>>,
    db: Option<db::Db>,
    ims: RefCell<Option<ims::Client>>,
    registered: Cell<bool>,
}

impl App {
    fn status(&self) -> String {
        if self.ims.borrow().is_none() {
            "voice calls are off: messages need them on".into()
        } else if self.registered.get() {
            "ready".into()
        } else {
            "connecting to the network…".into()
        }
    }

    fn show_threads(self: &Rc<Self>) {
        self.peer.replace(None);
        self.title.set_text("Messages");
        self.subtitle.set_text(&self.status());
        self.new_btn.set_visible(true);
        self.stack.set_visible_child_name("threads");
        self.refresh_threads();
    }

    fn show_new(&self) {
        self.title.set_text("New message");
        self.subtitle.set_text("");
        self.new_btn.set_visible(false);
        self.to.set_text("");
        self.stack.set_visible_child_name("new");
        self.to.grab_focus();
    }

    fn show_thread(self: &Rc<Self>, peer: &str) {
        self.peer.replace(Some(peer.to_string()));
        self.title.set_text(&peer_title(peer));
        self.attach.replace(None);
        self.pick_scroll.set_visible(false);
        self.subtitle.set_text(&self.status());
        self.new_btn.set_visible(false);
        self.stack.set_visible_child_name("thread");
        self.refresh_thread();
        self.text.grab_focus();
    }

    fn back(self: &Rc<Self>) {
        match self.stack.visible_child_name().as_deref() {
            Some("thread") | Some("new") => self.show_threads(),
            _ => self.window.close(),
        }
    }

    fn refresh_threads(self: &Rc<Self>) {
        clear(&self.threads);
        let Some(db) = &self.db else {
            self.empty.set_text("The message store could not be opened");
            self.empty.set_visible(true);
            return;
        };
        let rows = db.threads().unwrap_or_default();
        self.empty.set_visible(rows.is_empty());
        for t in rows {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            row.add_css_class("thread-row");
            let col = gtk::Box::new(gtk::Orientation::Vertical, 2);
            col.set_hexpand(true);
            let peer = label(&peer_title(&t.peer), "peer");
            peer.set_ellipsize(gtk::pango::EllipsizeMode::End);
            let mine = if t.outgoing { if t.state == "failed" { "Not sent: " } else { "You: " } } else { "" };
            let line = t.body.replace('\n', " ");
            let preview = label(&format!("{mine}{line}"), "preview");
            preview.set_ellipsize(gtk::pango::EllipsizeMode::End);
            col.append(&peer);
            col.append(&preview);
            row.append(&col);
            let side = gtk::Box::new(gtk::Orientation::Vertical, 4);
            side.set_valign(gtk::Align::Center);
            let w = label(&when(t.at), "when");
            w.set_xalign(1.0);
            side.append(&w);
            if t.unread > 0 {
                let u = label(&t.unread.to_string(), "unread");
                u.set_halign(gtk::Align::End);
                side.append(&u);
            }
            row.append(&side);
            let lr = gtk::ListBoxRow::new();
            lr.set_child(Some(&row));
            lr.set_widget_name(&t.peer);
            self.threads.append(&lr);
        }
    }

    fn refresh_thread(self: &Rc<Self>) {
        let peer = self.peer.borrow().clone();
        let (Some(peer), Some(db)) = (peer, &self.db) else { return };
        let _ = db.mark_read(&peer);
        clear(&self.messages);
        for m in db.messages(&peer, NEWEST).unwrap_or_default() {
            let col = gtk::Box::new(gtk::Orientation::Vertical, 2);
            col.set_halign(if m.outgoing { gtk::Align::End } else { gtk::Align::Start });
            col.set_margin_top(3);
            col.set_margin_bottom(3);
            col.set_margin_start(if m.outgoing { 44 } else { 0 });
            col.set_margin_end(if m.outgoing { 0 } else { 44 });
            // an MMS: text lines, then "[image: path]" / "[file: path]" a part
            let mut text: Vec<&str> = vec![];
            let mut pics: Vec<gtk::Widget> = vec![];
            for line in m.body.lines() {
                if let Some(p) = line.strip_prefix("[image: ").and_then(|r| r.strip_suffix(']')) {
                    if std::path::Path::new(p).exists() {
                        let pic = gtk::Picture::for_filename(p);
                        pic.set_can_shrink(true);
                        pic.set_content_fit(gtk::ContentFit::Contain);
                        pic.set_size_request(260, 260);
                        pic.add_css_class("mms-pic");
                        pics.push(pic.upcast());
                        continue;
                    }
                } else if let Some(p) = line.strip_prefix("[file: ").and_then(|r| r.strip_suffix(']')) {
                    let name = std::path::Path::new(p).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let f = label(&format!("attachment: {name}"), "note");
                    pics.push(f.upcast());
                    continue;
                }
                text.push(line);
            }
            if !text.is_empty() {
                let b = label(&text.join("\n"), "bubble");
                b.add_css_class(if m.outgoing { "bubble-out" } else { "bubble-in" });
                b.set_wrap(true);
                b.set_wrap_mode(gtk::pango::WrapMode::WordChar);
                b.set_selectable(true);
                col.append(&b);
            }
            for p in pics {
                p.set_halign(if m.outgoing { gtk::Align::End } else { gtk::Align::Start });
                col.append(&p);
            }
            let (note, class) = match m.state.as_str() {
                "failed" => ("Not sent".to_string(), "failed"),
                "sending" => ("Sending…".to_string(), "note"),
                _ => (when(m.at), "note"),
            };
            let n = label(&note, class);
            n.set_halign(if m.outgoing { gtk::Align::End } else { gtk::Align::Start });
            col.append(&n);
            let lr = gtk::ListBoxRow::new();
            lr.set_activatable(false);
            lr.set_selectable(false);
            lr.set_child(Some(&col));
            self.messages.append(&lr);
        }
        // to the newest, once the new rows have their sizes
        let s = self.scroller.clone();
        glib::timeout_add_local_once(std::time::Duration::from_millis(60), move || {
            let a = s.vadjustment();
            a.set_value(a.upper());
        });
    }

    /// The attach strip: the newest pictures; a tap picks one (again: none)
    fn toggle_picks(self: &Rc<Self>) {
        let show = !self.pick_scroll.is_visible();
        self.pick_scroll.set_visible(show);
        if !show {
            return;
        }
        while let Some(c) = self.picks.first_child() {
            self.picks.remove(&c);
        }
        for path in recent_pictures() {
            let pic = gtk::Picture::for_filename(&path);
            pic.set_can_shrink(true);
            pic.set_content_fit(gtk::ContentFit::Cover);
            pic.set_size_request(96, 96);
            let b = gtk::Button::new();
            b.set_child(Some(&pic));
            b.add_css_class("pick");
            if self.attach.borrow().as_deref() == Some(path.as_str()) {
                b.add_css_class("pick-on");
            }
            let a = self.clone();
            b.connect_clicked(move |btn| {
                let on = a.attach.borrow().as_deref() != Some(path.as_str());
                a.attach.replace(if on { Some(path.clone()) } else { None });
                let mut c = a.picks.first_child();
                while let Some(w) = c {
                    w.remove_css_class("pick-on");
                    c = w.next_sibling();
                }
                if on {
                    btn.add_css_class("pick-on");
                }
            });
            self.picks.append(&b);
        }
    }

    fn send(self: &Rc<Self>) {
        let text = self.text.text().to_string();
        let peer = self.peer.borrow().clone();
        let Some(peer) = peer else { return };
        let attach = self.attach.borrow().clone();
        // a picture or a group: an MMS
        if attach.is_some() || peer.contains(',') {
            if text.trim().is_empty() && attach.is_none() {
                return;
            }
            let to: Vec<String> = peer.split(',').map(String::from).collect();
            let files: Vec<String> = attach.into_iter().collect();
            if self.ims.borrow_mut().as_mut().is_some_and(|c| c.send_mms(&to, &text, &files)) {
                self.text.set_text("");
                self.attach.replace(None);
                self.pick_scroll.set_visible(false);
            } else {
                self.subtitle.set_text(&self.status());
            }
            return;
        }
        if text.trim().is_empty() {
            return;
        }
        // the class selector: Normal (none), then Flash/ME/SIM/TE = classes 0..3
        let class = match self.class_sel.get() {
            0 => None,
            n => Some((n - 1) as u8),
        };
        let sent = self.ims.borrow_mut().as_mut().is_some_and(|c| c.send_sms(&peer, &text, class));
        if sent {
            self.text.set_text("");
        } else {
            self.subtitle.set_text(&self.status());
        }
    }

    fn on_line(self: &Rc<Self>, line: &str) {
        if let Some(r) = ims::registered(line) {
            self.registered.set(r);
            self.subtitle.set_text(&self.status());
        }
        match ims::field(line, "ev").as_deref() {
            Some("sms") | Some("sms-state") => {
                if ims::field(line, "ev").as_deref() == Some("sms") {
                    let _ = std::process::Command::new("/usr/local/bin/titan-vibrate").args(["--for", "notification", "notify"]).spawn();
                }
                if self.peer.borrow().is_some() {
                    self.refresh_thread();
                } else {
                    self.refresh_threads();
                }
            }
            Some("error") => {
                if let Some(t) = ims::field(line, "text") {
                    self.subtitle.set_text(&t);
                }
            }
            _ => {}
        }
    }

    fn connect(self: &Rc<Self>) {
        if self.ims.borrow().is_some() {
            return;
        }
        let Ok(c) = ims::Client::connect() else { return };
        use std::os::fd::AsRawFd;
        let fd = c.stream.as_raw_fd();
        self.ims.replace(Some(c));
        let app = self.clone();
        glib::source::unix_fd_add_local(fd, glib::IOCondition::IN | glib::IOCondition::HUP, move |_, _| {
            let lines = app.ims.borrow_mut().as_mut().and_then(|c| c.read());
            match lines {
                Some(lines) => {
                    for l in lines {
                        app.on_line(&l);
                    }
                    glib::ControlFlow::Continue
                }
                None => {
                    app.ims.replace(None);
                    app.registered.set(false);
                    app.subtitle.set_text(&app.status());
                    glib::ControlFlow::Break
                }
            }
        });
        self.subtitle.set_text(&self.status());
    }
}

/// tools/mainline/test/appcompare.py: the first frame's time, opening the newest conversation,
/// then the frames while it scrolls for 3 s, as Python's twin does. Then quits.
fn measure(app: &Rc<App>) {
    let ticks = Cell::new(0u32);
    let scroll_from = Cell::new(0i64);
    let frames = Cell::new(0u32);
    let a = app.clone();
    app.window.add_tick_callback(move |_, clock| {
        let t = ticks.get() + 1;
        ticks.set(t);
        if t == 2 {
            let ms = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis());
            eprintln!("first-frame {ms}");
        } else if t == 30 {
            eprintln!("rss-settled");
        } else if t == 60 {
            if let Some(peer) = a.db.as_ref().and_then(|d| d.threads().ok()).and_then(|t| t.first().map(|x| x.peer.clone())) {
                let start = std::time::Instant::now();
                a.show_thread(&peer);
                eprintln!("open-thread-ms {}", start.elapsed().as_millis());
            }
        } else if t > 90 {
            if scroll_from.get() == 0 {
                scroll_from.set(clock.frame_time());
            }
            frames.set(frames.get() + 1);
            let adj = a.scroller.vadjustment();
            let next = adj.value() - 40.0;
            adj.set_value(if next <= 0.0 { adj.upper() } else { next });
            let us = clock.frame_time() - scroll_from.get();
            if us >= 3_000_000 {
                eprintln!("scroll-fps {:.1}", frames.get() as f64 * 1e6 / us as f64);
                a.window.close();
                return glib::ControlFlow::Break;
            }
        }
        glib::ControlFlow::Continue
    });
}

fn build(gtk_app: &gtk::Application) {
    let display = gdk::Display::default().expect("a display");
    gtk::Settings::for_display(&display).set_gtk_application_prefer_dark_theme(true);
    let provider = gtk::CssProvider::new();
    provider.load_from_data(&format!(
        "{THEME}\n{CSS}\n.wall {{ background: linear-gradient(160deg, #1B2C66, #10204A 60%, #0E3A52); }}\n"
    ));
    gtk::style_context_add_provider_for_display(&display, &provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);

    let window = gtk::ApplicationWindow::new(gtk_app);
    edge::window(&window);
    window.set_title(Some("Messages"));
    window.set_decorated(false);
    window.add_css_class("titan-app");
    let root = gtk::Overlay::new();
    root.set_child(Some(&wallpaper()));
    window.set_child(Some(&root));
    let col = gtk::Box::new(gtk::Orientation::Vertical, 12);
    col.set_margin_top(12 + edge::top());
    col.set_margin_start(14);
    col.set_margin_end(14);
    col.set_margin_bottom(10);
    root.add_overlay(&col);

    let header = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    header.add_css_class("titan-header");
    let back = gtk::Button::from_icon_name("go-previous-symbolic");
    back.set_size_request(46, 46);
    back.set_valign(gtk::Align::Center);
    header.append(&back);
    let texts = gtk::Box::new(gtk::Orientation::Vertical, 0);
    texts.set_hexpand(true);
    texts.set_valign(gtk::Align::Center);
    texts.set_margin_start(6);
    let title = label("Messages", "titan-title");
    title.set_ellipsize(gtk::pango::EllipsizeMode::End);
    let subtitle = label("", "titan-subtitle");
    subtitle.set_ellipsize(gtk::pango::EllipsizeMode::End);
    texts.append(&title);
    texts.append(&subtitle);
    header.append(&texts);
    let new_btn = gtk::Button::with_label("New");
    new_btn.set_valign(gtk::Align::Center);
    header.append(&new_btn);
    col.append(&header);

    let stack = gtk::Stack::new();
    stack.set_vexpand(true);
    col.append(&stack);

    // the conversations
    let list_page = gtk::Box::new(gtk::Orientation::Vertical, 0);
    list_page.add_css_class("water-panel");
    let threads = gtk::ListBox::new();
    threads.add_css_class("page-list");
    threads.set_selection_mode(gtk::SelectionMode::None);
    threads.set_activate_on_single_click(true);
    let empty = label("No messages yet", "empty");
    empty.set_xalign(0.5);
    empty.set_margin_top(40);
    let list_scroll = gtk::ScrolledWindow::new();
    list_scroll.set_vexpand(true);
    list_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    list_scroll.set_child(Some(&threads));
    list_page.append(&empty);
    list_page.append(&list_scroll);
    stack.add_named(&list_page, Some("threads"));

    // one conversation
    let thread_page = gtk::Box::new(gtk::Orientation::Vertical, 8);
    let messages = gtk::ListBox::new();
    messages.add_css_class("page-list");
    messages.set_selection_mode(gtk::SelectionMode::None);
    let scroller = gtk::ScrolledWindow::new();
    scroller.set_vexpand(true);
    scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroller.set_child(Some(&messages));
    thread_page.append(&scroller);
    let compose = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    // SMS message class, compact so the row fits a narrow screen: a small menu button whose
    // popover lists the classes (Flash = 0, shown on the screen and not stored; ME 1, SIM 2, TE 3)
    let class_sel = Rc::new(Cell::new(0u32));
    let class_btn = gtk::Button::with_label("Std");
    class_btn.add_css_class("msg-class");
    class_btn.set_tooltip_text(Some("Message class"));
    // The classes as an in-window segmented row that slides up over the composer. A popover is
    // an xdg_popup, and Weston 10 does not flip or slide popups to fit, so one anchored at the
    // screen's bottom edge is drawn off screen.
    let class_bar = gtk::Revealer::new();
    class_bar.set_transition_type(gtk::RevealerTransitionType::SlideUp);
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    row.add_css_class("linked");
    row.set_homogeneous(true);
    let mut first: Option<gtk::ToggleButton> = None;
    for (i, (long, short)) in [("Normal", "Std"), ("Flash", "Flash"), ("Phone", "ME"), ("SIM", "SIM"), ("Terminal", "TE")].iter().enumerate() {
        let b = gtk::ToggleButton::with_label(long);
        b.add_css_class("msg-class");
        match &first {
            None => {
                b.set_active(true);
                first = Some(b.clone());
            }
            Some(f) => b.set_group(Some(f)),
        }
        let (sel, cb, bar, short) = (class_sel.clone(), class_btn.clone(), class_bar.clone(), short.to_string());
        b.connect_clicked(move |b| {
            if b.is_active() {
                sel.set(i as u32);
                cb.set_label(&short);
            }
            bar.set_reveal_child(false);
        });
        row.append(&b);
    }
    class_bar.set_child(Some(&row));
    {
        let bar = class_bar.clone();
        class_btn.connect_clicked(move |_| bar.set_reveal_child(!bar.reveals_child()));
    }
    let text = gtk::Entry::new();
    text.set_hexpand(true);
    text.set_width_chars(1); // let it shrink so Send never leaves the screen
    text.set_placeholder_text(Some("Message"));
    let send = gtk::Button::with_label("Send");
    let attach_btn = gtk::Button::from_icon_name("insert-image-symbolic");
    attach_btn.set_tooltip_text(Some("Attach a picture"));
    compose.append(&attach_btn);
    compose.append(&class_btn);
    compose.append(&text);
    compose.append(&send);
    // the newest pictures, in-window (Weston 10 keeps popovers off screen)
    let picks = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let pick_scroll = gtk::ScrolledWindow::new();
    pick_scroll.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Never);
    pick_scroll.set_min_content_height(104);
    pick_scroll.set_child(Some(&picks));
    pick_scroll.set_visible(false);
    thread_page.append(&pick_scroll);
    thread_page.append(&class_bar);
    thread_page.append(&compose);
    stack.add_named(&thread_page, Some("thread"));

    // a new one: the number
    let new_page = gtk::Box::new(gtk::Orientation::Vertical, 10);
    let to = gtk::Entry::new();
    to.set_placeholder_text(Some("Phone number (commas for a group)"));
    to.set_input_purpose(gtk::InputPurpose::Phone);
    let go = gtk::Button::with_label("Continue");
    new_page.append(&to);
    new_page.append(&go);
    stack.add_named(&new_page, Some("new"));

    let app = Rc::new(App {
        window: window.clone(),
        stack,
        title,
        subtitle,
        new_btn: new_btn.clone(),
        threads: threads.clone(),
        empty,
        messages,
        scroller,
        to: to.clone(),
        text: text.clone(),
        class_sel: class_sel.clone(),
        picks,
        pick_scroll,
        attach: RefCell::new(None),
        peer: RefCell::new(None),
        db: db::Db::open(&std::env::var("TITAN_MESSAGES_DB").unwrap_or_else(|_| db::PATH.into())).ok(),
        ims: RefCell::new(None),
        registered: Cell::new(false),
    });

    let a = app.clone();
    back.connect_clicked(move |_| a.back());
    let a = app.clone();
    new_btn.connect_clicked(move |_| a.show_new());
    let a = app.clone();
    threads.connect_row_activated(move |_, row| {
        let peer = row.widget_name();
        a.show_thread(&peer);
    });
    let a = app.clone();
    send.connect_clicked(move |_| a.send());
    let a = app.clone();
    attach_btn.connect_clicked(move |_| a.toggle_picks());
    let a = app.clone();
    text.connect_activate(move |_| a.send());
    let go_to = {
        let a = app.clone();
        move || {
            // several numbers (commas or spaces between): a group, sent as MMS
            let mut nums: Vec<String> = a
                .to
                .text()
                .split([',', ';', ' '])
                .map(|p| e164(&p.chars().filter(|c| c.is_ascii_digit() || *c == '+').collect::<String>()))
                .filter(|n| !n.is_empty())
                .collect();
            nums.sort();
            nums.dedup();
            if !nums.is_empty() {
                a.show_thread(&nums.join(","));
            }
        }
    };
    let g = go_to.clone();
    go.connect_clicked(move |_| g());
    to.connect_activate(move |_| go_to());
    let keys = gtk::EventControllerKey::new();
    let a = app.clone();
    keys.connect_key_pressed(move |_, key, _, _| {
        if key == gdk::Key::Escape || key == gdk::Key::Back {
            a.back();
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    window.add_controller(keys);

    app.connect();
    let a = app.clone();
    glib::timeout_add_seconds_local(5, move || {
        a.connect();
        glib::ControlFlow::Continue
    });
    app.show_threads();

    if std::env::var_os("TITAN_APP_TIMING").is_some() {
        measure(&app);
    }
    // maximize once mapped: before, Weston's 0 x 0 maximized configure is an error (titan_ui4)
    window.connect_map(|w| {
        let w = w.clone();
        glib::idle_add_local_once(move || w.maximize());
    });
    window.present();
}

fn main() -> glib::ExitCode {
    std::env::set_var("GTK_A11Y", "none");
    if !single_instance() {
        return glib::ExitCode::SUCCESS;
    }
    use_big_cores();
    let app = gtk::Application::builder()
        .application_id("org.titanpocket.messages")
        .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.connect_activate(build);
    app.run_with_args::<&str>(&[])
}
