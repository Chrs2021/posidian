//! titan-messages: text messages for the Titan Pocket, on titan-ui like the other apps (its
//! frame, water panels, glass buttons and water scroll bar). Conversations from titan-ims's
//! store, sending through its socket. In a group each message names who wrote it, by contact
//! name where the number is a contact.
mod db;
mod ims;

use gtk::prelude::*;
use gtk::glib;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};
use titan_ui::{
    app,
    droplet::Droplet,
    frame::{self, AppWindow, Choice},
    glass::GlassButton,
    theme, water,
};

const CSS: &str = "
list row { min-height: 76px; padding: 4px 10px; }
.peer { font-size: 19px; }
.peer.unread { font-weight: bold; }
.preview { font-size: 16px; color: @titan_dim; }
.when { font-size: 14px; color: rgba(255, 255, 255, 0.66); }
.count { font-size: 14px; font-weight: bold; color: @titan_ink; background: @titan_accent; border-radius: 10px; padding: 0 7px; text-shadow: none; }
.empty { font-size: 18px; color: rgba(255, 255, 255, 0.72); }
.bubble { padding: 8px 12px; border-radius: 18px; font-size: 18px; }
.mine { background: rgba(255, 210, 74, 0.30); color: white; }
.theirs { background: rgba(255, 255, 255, 0.16); color: white; }
.sender { font-size: 14px; color: rgba(255, 255, 255, 0.72); }
.meta { font-size: 13px; color: rgba(255, 255, 255, 0.60); }
.failed { font-size: 13px; color: @titan_danger; }
.picture { border-radius: 14px; }
.attachment { font-size: 15px; color: @titan_dim; }
button.pick { border-radius: 12px; padding: 2px; background: none; border-color: transparent; box-shadow: none; }
button.pick.on { background: rgba(255, 210, 74, 0.85); }
entry.compose { font-size: 19px; min-height: 50px; }
";
const NEWEST: i64 = 500;
/// where the camera and screenshots put pictures: the attach strip shows the newest
const PICKS: usize = 12;
/// the SMS message classes (TP-DCS): the selector's names, the button's short ones
const CLASSES: [(&str, &str); 5] = [("Normal", "Std"), ("Flash", "Flash"), ("Phone", "ME"), ("SIM", "SIM"), ("Terminal", "TE")];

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

/// The group messages whose writer is shown above them: the first of each run by one person
/// (a run ends at a message of ours or of someone else). None where it isn't known.
fn sender_heads(group: bool, msgs: &[db::Message]) -> Vec<Option<&str>> {
    let mut prev: Option<&str> = None;
    msgs.iter()
        .map(|m| {
            let who = if group && !m.outgoing { m.sender.as_deref().filter(|s| !s.is_empty()) } else { None };
            let head = who.filter(|w| prev != Some(*w));
            prev = who;
            head
        })
        .collect()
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

fn when(at: i64) -> String {
    glib::DateTime::from_unix_local(at)
        .and_then(|d| d.format("%b %-d, %H:%M"))
        .map(|s| s.to_string())
        .unwrap_or_default()
}

fn label(text: &str, css: &[&str], xalign: f32) -> gtk::Label {
    theme::label(text, css, xalign)
}

fn clear_list(list: &gtk::ListBox) {
    while let Some(c) = list.first_child() {
        list.remove(&c);
    }
}

fn clear_box(b: &gtk::Box) {
    while let Some(c) = b.first_child() {
        b.remove(&c);
    }
}

struct App {
    win: AppWindow,
    stack: gtk::Stack,
    new_btn: Droplet,
    threads: gtk::ListBox,
    empty: gtk::Label,
    messages: gtk::Box,
    scroller: gtk::ScrolledWindow,
    to: gtk::Entry,
    text: gtk::Entry,
    class_btn: GlassButton,
    class_bar: gtk::Revealer,
    class_sel: Cell<usize>,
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

    fn set_status(&self, text: &str) {
        self.win.header().set_subtitle(Some(text));
    }

    fn show_threads(self: &Rc<Self>) {
        self.peer.replace(None);
        self.win.header().set_title("Messages");
        self.set_status(&self.status());
        self.new_btn.set_visible(true);
        self.stack.set_visible_child_name("threads");
        self.refresh_threads();
    }

    fn show_new(&self) {
        self.win.header().set_title("New message");
        self.set_status("");
        self.new_btn.set_visible(false);
        self.to.set_text("");
        self.stack.set_visible_child_name("new");
        self.to.grab_focus();
    }

    fn show_thread(self: &Rc<Self>, peer: &str) {
        self.peer.replace(Some(peer.to_string()));
        self.win.header().set_title(&peer_title(peer));
        self.attach.replace(None);
        self.pick_scroll.set_visible(false);
        self.class_bar.set_reveal_child(false);
        // a group goes as MMS, which has no message class
        self.class_btn.set_visible(!peer.contains(','));
        self.set_status(&self.status());
        self.new_btn.set_visible(false);
        self.stack.set_visible_child_name("thread");
        self.refresh_thread();
        self.text.grab_focus();
    }

    fn back(self: &Rc<Self>) {
        match self.stack.visible_child_name().as_deref() {
            Some("thread") | Some("new") => self.show_threads(),
            _ => self.win.close(),
        }
    }

    fn refresh_threads(self: &Rc<Self>) {
        clear_list(&self.threads);
        let Some(db) = &self.db else {
            self.empty.set_text("The message store could not be opened");
            self.empty.set_visible(true);
            return;
        };
        let rows = db.threads().unwrap_or_default();
        self.empty.set_visible(rows.is_empty());
        for t in rows {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            let col = gtk::Box::new(gtk::Orientation::Vertical, 2);
            col.set_hexpand(true);
            col.set_valign(gtk::Align::Center);
            let peer = label(&peer_title(&t.peer), &["peer"], 0.0);
            if t.unread > 0 {
                peer.add_css_class("unread");
            }
            peer.set_ellipsize(gtk::pango::EllipsizeMode::End);
            // whose the last message is: ours, or in a group its writer's
            let who = if t.outgoing {
                if t.state == "failed" { "Not sent: ".to_string() } else { "You: ".to_string() }
            } else {
                match t.sender.as_deref().filter(|s| !s.is_empty() && t.peer.contains(',')) {
                    Some(s) => format!("{}: ", name_of(s)),
                    None => String::new(),
                }
            };
            let preview = label(&format!("{who}{}", t.body.replace('\n', " ")), &["preview"], 0.0);
            preview.set_ellipsize(gtk::pango::EllipsizeMode::End);
            col.append(&peer);
            col.append(&preview);
            row.append(&col);
            let side = gtk::Box::new(gtk::Orientation::Vertical, 4);
            side.set_valign(gtk::Align::Center);
            side.append(&label(&when(t.at), &["when"], 1.0));
            if t.unread > 0 {
                let u = label(&t.unread.to_string(), &["count"], 0.5);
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

    /// One message: in a group, its writer above it; its text and pictures; then its time or state
    fn message(&self, m: &db::Message, head: Option<&str>) -> gtk::Widget {
        let side = if m.outgoing { gtk::Align::End } else { gtk::Align::Start };
        let col = gtk::Box::new(gtk::Orientation::Vertical, 3);
        col.set_halign(side);
        col.set_margin_top(if head.is_some() { 10 } else { 3 });
        col.set_margin_bottom(3);
        col.set_margin_start(if m.outgoing { 56 } else { 4 });
        col.set_margin_end(if m.outgoing { 4 } else { 56 });
        if let Some(who) = head {
            let s = label(&name_of(who), &["sender"], 0.0);
            s.set_margin_start(12);
            s.set_ellipsize(gtk::pango::EllipsizeMode::End);
            col.append(&s);
        }
        // an MMS: text lines, then "[image: path]" / "[file: path]" a part
        let mut text: Vec<&str> = vec![];
        let mut parts: Vec<gtk::Widget> = vec![];
        for line in m.body.lines() {
            if let Some(p) = line.strip_prefix("[image: ").and_then(|r| r.strip_suffix(']')) {
                if std::path::Path::new(p).exists() {
                    let pic = gtk::Picture::for_filename(p);
                    pic.set_can_shrink(true);
                    pic.set_content_fit(gtk::ContentFit::Contain);
                    pic.set_size_request(260, 260);
                    pic.add_css_class("picture");
                    parts.push(pic.upcast());
                    continue;
                }
            } else if let Some(p) = line.strip_prefix("[file: ").and_then(|r| r.strip_suffix(']')) {
                let name = std::path::Path::new(p).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                parts.push(label(&format!("attachment: {name}"), &["attachment"], 0.0).upcast());
                continue;
            }
            text.push(line);
        }
        if !text.is_empty() {
            let b = label(&text.join("\n"), &["bubble", if m.outgoing { "mine" } else { "theirs" }], 0.0);
            b.set_wrap(true);
            b.set_wrap_mode(gtk::pango::WrapMode::WordChar);
            b.set_max_width_chars(34);
            b.set_selectable(true);
            b.set_halign(side);
            col.append(&b);
        }
        for p in parts {
            p.set_halign(side);
            col.append(&p);
        }
        let (note, class) = match m.state.as_str() {
            "failed" => ("Not sent".to_string(), "failed"),
            "sending" => ("Sending…".to_string(), "meta"),
            _ => (when(m.at), "meta"),
        };
        let n = label(&note, &[class], 0.0);
        n.set_halign(side);
        n.set_margin_start(8);
        n.set_margin_end(8);
        col.append(&n);
        col.upcast()
    }

    fn refresh_thread(self: &Rc<Self>) {
        let peer = self.peer.borrow().clone();
        let (Some(peer), Some(db)) = (peer, &self.db) else { return };
        let _ = db.mark_read(&peer);
        clear_box(&self.messages);
        let msgs = db.messages(&peer, NEWEST).unwrap_or_default();
        for (m, head) in msgs.iter().zip(sender_heads(peer.contains(','), &msgs)) {
            self.messages.append(&self.message(m, head));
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
        clear_box(&self.picks);
        for path in recent_pictures() {
            let pic = gtk::Picture::for_filename(&path);
            pic.set_can_shrink(true);
            pic.set_content_fit(gtk::ContentFit::Cover);
            pic.set_size_request(96, 96);
            let b = gtk::Button::new();
            b.set_child(Some(&pic));
            b.add_css_class("pick");
            if self.attach.borrow().as_deref() == Some(path.as_str()) {
                b.add_css_class("on");
            }
            let a = self.clone();
            b.connect_clicked(move |btn| {
                let on = a.attach.borrow().as_deref() != Some(path.as_str());
                a.attach.replace(if on { Some(path.clone()) } else { None });
                let mut c = a.picks.first_child();
                while let Some(w) = c {
                    w.remove_css_class("on");
                    c = w.next_sibling();
                }
                if on {
                    btn.add_css_class("on");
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
                self.set_status(&self.status());
            }
            return;
        }
        if text.trim().is_empty() {
            return;
        }
        // Normal (none), then Flash/ME/SIM/TE = classes 0..3
        let class = match self.class_sel.get() {
            0 => None,
            n => Some((n - 1) as u8),
        };
        if self.ims.borrow_mut().as_mut().is_some_and(|c| c.send_sms(&peer, &text, class)) {
            self.text.set_text("");
        } else {
            self.set_status(&self.status());
        }
    }

    fn on_line(self: &Rc<Self>, line: &str) {
        if let Some(r) = ims::registered(line) {
            self.registered.set(r);
            if self.stack.visible_child_name().as_deref() != Some("new") {
                self.set_status(&self.status());
            }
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
                    self.set_status(&t);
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
                    app.set_status(&app.status());
                    glib::ControlFlow::Break
                }
            }
        });
        self.set_status(&self.status());
    }
}

/// tools/mainline/test/appcompare.py: the first frame's time, opening the newest conversation,
/// then the frames while it scrolls for 3 s, as Python's twin does. Then quits.
fn measure(app: &Rc<App>) {
    let ticks = Cell::new(0u32);
    let scroll_from = Cell::new(0i64);
    let frames = Cell::new(0u32);
    let a = app.clone();
    app.win.add_tick_callback(move |_, clock| {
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
                a.win.close();
                return glib::ControlFlow::Break;
            }
        }
        glib::ControlFlow::Continue
    });
}

fn build(gtk_app: &gtk::Application) -> AppWindow {
    let win = AppWindow::new(gtk_app, "Messages", Some(" "), None);
    theme::add_css(&WidgetExt::display(&win), CSS);
    let new_btn = frame::round_button("plus", 46.0, Some("New message"));
    win.header().add_action(&new_btn);

    // the conversations
    let list_page = gtk::Box::new(gtk::Orientation::Vertical, 8);
    list_page.set_margin_bottom(16);
    let (panel, inner) = water::panel((4, 0, 4, 0), 0);
    let threads = gtk::ListBox::new();
    threads.set_selection_mode(gtk::SelectionMode::None);
    threads.set_activate_on_single_click(true);
    inner.append(&threads);
    let empty = label("No messages yet", &["empty"], 0.0);
    empty.set_margin_start(16);
    empty.set_margin_top(16);
    empty.set_margin_bottom(16);
    inner.append(&empty);
    list_page.append(&panel);

    // one conversation
    let thread_page = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let messages = gtk::Box::new(gtk::Orientation::Vertical, 0);
    messages.set_margin_bottom(6);
    let (over, scroller, _) = titan_ui::scroll::water_scroll(&messages, water::ACCENT);
    over.set_vexpand(true);
    thread_page.append(&over);
    // the newest pictures, in the window (Weston keeps popovers off screen)
    let picks = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let pick_scroll = gtk::ScrolledWindow::new();
    pick_scroll.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Never);
    pick_scroll.set_min_content_height(104);
    pick_scroll.set_child(Some(&picks));
    pick_scroll.set_visible(false);
    thread_page.append(&pick_scroll);
    // the SMS message class, as a row that slides up over the composer (a popover anchored at
    // the screen's bottom is drawn off screen: Weston doesn't flip popups to fit)
    let classes = Choice::new(&CLASSES.map(|c| c.0), 0, true, 46, 15);
    classes.set_margin_start(6);
    classes.set_margin_end(6);
    let class_bar = gtk::Revealer::new();
    class_bar.set_transition_type(gtk::RevealerTransitionType::SlideUp);
    class_bar.set_child(Some(&classes));
    thread_page.append(&class_bar);
    let compose = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    compose.set_margin_start(6);
    compose.set_margin_end(6);
    compose.set_margin_bottom(10);
    let attach_btn = frame::round_button("photo", 50.0, Some("Attach a picture"));
    compose.append(&attach_btn);
    let class_btn = GlassButton::new(Some(CLASSES[0].1)).with_height(56).with_text_size(15);
    class_btn.set_tooltip_text(Some("Message class"));
    compose.append(&class_btn);
    let text = gtk::Entry::new();
    text.add_css_class("compose");
    text.set_hexpand(true);
    text.set_width_chars(1); // let it shrink so Send never leaves the screen
    text.set_placeholder_text(Some("Message"));
    compose.append(&text);
    let send = GlassButton::new(Some("Send")).with_height(56).with_text_size(19);
    compose.append(&send);
    thread_page.append(&compose);

    // a new one: the numbers
    let new_page = gtk::Box::new(gtk::Orientation::Vertical, 10);
    let to = gtk::Entry::new();
    to.add_css_class("compose");
    to.set_placeholder_text(Some("Phone number (commas for a group)"));
    to.set_input_purpose(gtk::InputPurpose::Phone);
    new_page.append(&to);
    let go = GlassButton::new(Some("Continue")).with_height(56).with_text_size(19);
    new_page.append(&go);

    let stack = gtk::Stack::new();
    stack.set_transition_type(gtk::StackTransitionType::SlideLeftRight);
    stack.set_vexpand(true);
    stack.add_named(&frame::scroll(&list_page, water::ACCENT), Some("threads"));
    stack.add_named(&thread_page, Some("thread"));
    stack.add_named(&new_page, Some("new"));
    win.body().append(&stack);

    let app = Rc::new(App {
        win: win.clone(),
        stack,
        new_btn: new_btn.clone(),
        threads: threads.clone(),
        empty,
        messages,
        scroller,
        to: to.clone(),
        text: text.clone(),
        class_btn: class_btn.clone(),
        class_bar: class_bar.clone(),
        class_sel: Cell::new(0),
        picks,
        pick_scroll,
        attach: RefCell::new(None),
        peer: RefCell::new(None),
        db: db::Db::open(&std::env::var("TITAN_MESSAGES_DB").unwrap_or_else(|_| db::PATH.into())).ok(),
        ims: RefCell::new(None),
        registered: Cell::new(false),
    });

    let w = Rc::downgrade(&app);
    win.header().set_on_back(move || {
        if let Some(a) = w.upgrade() {
            a.back();
        }
    });
    let a = app.clone();
    new_btn.connect_clicked(move |_| a.show_new());
    let a = app.clone();
    threads.connect_row_activated(move |_, row| a.show_thread(&row.widget_name()));
    let a = app.clone();
    send.connect_clicked(move |_| a.send());
    let a = app.clone();
    text.connect_activate(move |_| a.send());
    let a = app.clone();
    attach_btn.connect_clicked(move |_| a.toggle_picks());
    let bar = class_bar.clone();
    class_btn.connect_clicked(move |_| bar.set_reveal_child(!bar.reveals_child()));
    let a = app.clone();
    classes.connect_changed(move |_, i| {
        a.class_sel.set(i);
        a.class_btn.set_label(Some(CLASSES[i].1));
        a.class_bar.set_reveal_child(false);
    });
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

    app.connect();
    let a = app.clone();
    glib::timeout_add_seconds_local(5, move || {
        a.connect();
        glib::ControlFlow::Continue
    });
    app.show_threads();
    if let Ok(peer) = std::env::var("TITAN_MESSAGES_OPEN") {
        app.show_thread(&peer); // a conversation at once (screenshots)
    }
    if std::env::var_os("TITAN_APP_TIMING").is_some() {
        measure(&app);
    }
    win
}

fn main() -> glib::ExitCode {
    std::env::set_var("GTK_A11Y", "none");
    app::run("org.titanpocket.messages", Some("titan-messages"), build)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(outgoing: bool, sender: Option<&str>) -> db::Message {
        db::Message { body: String::new(), at: 0, outgoing, state: "read".into(), sender: sender.map(String::from) }
    }

    #[test]
    fn a_group_names_the_first_of_each_persons_run() {
        let m = [msg(false, Some("+1")), msg(false, Some("+1")), msg(false, Some("+2")), msg(true, None), msg(false, Some("+2")), msg(false, None)];
        assert_eq!(sender_heads(true, &m), [Some("+1"), None, Some("+2"), None, Some("+2"), None]);
        // one to one: never
        assert_eq!(sender_heads(false, &m), [None; 6]);
    }

    #[test]
    fn numbers_are_stored_as_titan_ims_stores_them() {
        assert_eq!(e164("5551234567"), "+15551234567");
        assert_eq!(e164("15551234567"), "+15551234567");
        assert_eq!(e164("+445551234567"), "+445551234567");
    }
}
