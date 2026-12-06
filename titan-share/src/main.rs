//! titan-share: the Titan Pocket's share sheet (GTK 4, titan-ui), and AirDrop receiving.
//!
//!   titan-share FILE...     share these files: pick where they go (the targets), then whom
//!   titan-share --receive   AirDrop: be visible to everyone nearby for 10 minutes
//!
//! A target is an entry in TARGETS: a name, an icon, which files it takes and the page it opens.
//! AirDrop is the first. Its page runs titan-airdrop (the session: AWDL, the Bluetooth wake-up,
//! OpenDrop), lists the people nearby as they answer, and sends the files to the one tapped; the
//! search goes on after, so the same files can go to someone else. The session's events come as
//! JSON lines (see titan-airdrop); closing the window stops it, and titan-airdrop then puts
//! Wi-Fi back on its own (it outlives the window).
//!
//! Received files go to ~/Documents/Received (on the SD card; Photos shows the photos there
//! too); a received photo opens in Photos when tapped.
//!
//! Keys: Escape back, 1-9 send to that person (AirDrop), Return the first target, R receiving
//! on and off (receive page).

use gtk::{gdk, gdk_pixbuf, gio, glib, pango, prelude::*};
use serde_json::Value;
use std::{
    cell::{Cell, RefCell},
    path::{Path, PathBuf},
    rc::Rc,
    time::{SystemTime, UNIX_EPOCH},
};
use titan_ui::{
    app,
    check::WaterCheck,
    frame::{self, AppWindow},
    glass::GlassButton,
    theme, water,
};

const CSS: &str = "
.filename { font-size: 20px; }
.detail { font-size: 16px; color: rgba(255, 255, 255, 0.78); }
.status { font-size: 18px; color: rgba(255, 255, 255, 0.88); }
.note { font-size: 15px; color: rgba(255, 255, 255, 0.70); }
.empty { font-size: 18px; color: rgba(255, 255, 255, 0.70); }
.person { font-size: 22px; }
.error { color: #FF6B7A; }
.done { color: #7CF0A8; }
.countdown { font-size: 34px; font-weight: bold; }
list row { min-height: 76px; padding: 0 14px; }
";

/// AirDrop's mark: a dot and two arcs over it, 24 units
const ICON_AIRDROP: &str = "M13.5 18a1.5 1.5 0 1 1-3 0a1.5 1.5 0 0 1 3 0zM8.2 15.6a5.5 5.5 0 1 1 7.6 0M5 18.6a9.5 9.5 0 1 1 14 0";
const RECEIVE_MINUTES: u32 = 10;
/// tries when an earlier session still holds the radio (it is putting Wi-Fi back)
const BUSY_RETRIES: u32 = 12;

/// somewhere files can be shared to
struct Target {
    name: &'static str,
    hint: &'static str,
    icon: &'static str,
    /// whether it takes these files
    accepts: fn(&[PathBuf]) -> bool,
    /// open its page
    open: fn(&Rc<Share>),
}

const TARGETS: &[Target] = &[Target {
    name: "AirDrop",
    hint: "to iPhones and Macs nearby set to Everyone",
    icon: ICON_AIRDROP,
    accepts: |files| !files.is_empty(),
    open: |s| s.open_airdrop(),
}];

/// a person nearby who answered: titan-airdrop's id, the name they show, how it's going
struct Person {
    id: String,
    name: String,
    state: String,
    css: &'static str,
}

/// the running titan-airdrop
struct Session {
    _proc: gio::Subprocess,
    stdin: gio::OutputStream,
}

struct Share {
    win: AppWindow,
    stack: gtk::Stack,
    files: Vec<PathBuf>,
    /// --receive: the window is the receive page only
    receive_only: bool,
    // the targets page
    thumb: gtk::Picture,
    // the AirDrop page
    ad_status: gtk::Label,
    ad_list: gtk::ListBox,
    ad_empty: gtk::Label,
    ad_note: gtk::Label,
    people: RefCell<Vec<Person>>,
    /// a send in flight: the person's id
    sending: RefCell<Option<String>>,
    // the receive page
    rx_switch: WaterCheck,
    rx_status: gtk::Label,
    rx_count: gtk::Label,
    rx_list: gtk::ListBox,
    rx_empty: gtk::Label,
    rx_until: Cell<Option<u64>>,
    ticking: Cell<bool>,
    /// what the session is: "send" or "receive"
    mode: RefCell<String>,
    session: RefCell<Option<Session>>,
    busy_tries: Cell<u32>,
    /// a send's result is on the status line
    result_shown: Cell<bool>,
    /// the switch is being set from the session's state, not by the user
    quiet: Cell<bool>,
}

fn label(text: &str, css: &[&str], xalign: f32) -> gtk::Label {
    theme::label(text, css, xalign)
}

fn wrapped(text: &str, css: &[&str]) -> gtk::Label {
    let l = label(text, css, 0.0);
    l.set_wrap(true);
    l.set_wrap_mode(pango::WrapMode::WordChar);
    l
}

fn clear(lb: &gtk::ListBox) {
    while let Some(c) = lb.first_child() {
        lb.remove(&c);
    }
}

fn now_epoch() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn is_image(p: &Path) -> bool {
    let e = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    matches!(e.as_str(), "jpg" | "jpeg" | "png" | "gif" | "webp" | "heic" | "heif")
}

fn human_size(b: u64) -> String {
    match b {
        b if b >= 1 << 20 => format!("{:.1} MB", b as f64 / (1u64 << 20) as f64),
        b if b >= 1 << 10 => format!("{} KB", b >> 10),
        b => format!("{b} bytes"),
    }
}

/// "a photo", "3 photos", "2 files"
fn what(files: &[PathBuf]) -> String {
    let all_images = files.iter().all(|f| is_image(f));
    match (files.len(), all_images) {
        (1, true) => "1 photo".into(),
        (n, true) => format!("{n} photos"),
        (1, false) => "1 file".into(),
        (n, false) => format!("{n} files"),
    }
}

fn name_of(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn set_css(l: &gtk::Label, base: &str, extra: &str) {
    for c in ["error", "done"] {
        l.remove_css_class(c);
    }
    l.add_css_class(base);
    if !extra.is_empty() {
        l.add_css_class(extra);
    }
}

impl Share {
    fn new(app: &gtk::Application, files: Vec<PathBuf>, receive_only: bool) -> Rc<Share> {
        let sub = if receive_only { "Receive".to_string() } else { what(&files) };
        let win = AppWindow::new(app, if receive_only { "AirDrop" } else { "Share" }, Some(&sub), None);
        theme::add_css(&WidgetExt::display(&win), CSS);

        // the targets page: what is shared, then where it can go
        let tpage = gtk::Box::new(gtk::Orientation::Vertical, 12);
        tpage.set_margin_bottom(16);
        let (p, inner) = water::panel((12, 16, 12, 16), 0);
        let top = gtk::Box::new(gtk::Orientation::Horizontal, 16);
        let thumb = gtk::Picture::new();
        thumb.set_size_request(88, 88);
        thumb.set_content_fit(gtk::ContentFit::Cover);
        thumb.set_valign(gtk::Align::Center);
        thumb.set_visible(false);
        let names = gtk::Box::new(gtk::Orientation::Vertical, 2);
        names.set_valign(gtk::Align::Center);
        names.set_hexpand(true);
        for f in files.iter().take(3) {
            let l = label(&name_of(f), &["filename"], 0.0);
            l.set_ellipsize(pango::EllipsizeMode::Middle);
            names.append(&l);
        }
        let total: u64 = files.iter().filter_map(|f| f.metadata().ok()).map(|m| m.len()).sum();
        let more = if files.len() > 3 { format!("and {} more  ·  ", files.len() - 3) } else { String::new() };
        names.append(&label(&format!("{more}{}", human_size(total)), &["detail"], 0.0));
        top.append(&thumb);
        top.append(&names);
        inner.append(&top);
        tpage.append(&p);
        tpage.append(&frame::section("Send with"));
        let tbox = gtk::Box::new(gtk::Orientation::Vertical, 10);
        tpage.append(&tbox);

        // the AirDrop page
        let apage = gtk::Box::new(gtk::Orientation::Vertical, 12);
        apage.set_margin_bottom(16);
        let (p, inner) = water::panel((12, 16, 12, 16), 6);
        let ad_status = wrapped("", &["status"]);
        let ad_note = wrapped(
            "On the iPhone: Settings \u{2192} General \u{2192} AirDrop \u{2192} Everyone for 10 Minutes, and keep it unlocked. \
             Wi-Fi pauses while AirDrop is on.",
            &["note"],
        );
        inner.append(&ad_status);
        inner.append(&ad_note);
        apage.append(&p);
        apage.append(&frame::section("Nearby"));
        let (p, inner) = water::panel((4, 0, 4, 0), 0);
        let ad_list = gtk::ListBox::new();
        ad_list.set_selection_mode(gtk::SelectionMode::None);
        ad_list.set_activate_on_single_click(true);
        let ad_empty = wrapped("No one yet", &["empty"]);
        ad_empty.set_margin_start(16);
        ad_empty.set_margin_top(14);
        ad_empty.set_margin_bottom(14);
        inner.append(&ad_list);
        inner.append(&ad_empty);
        apage.append(&p);

        // the receive page
        let rpage = gtk::Box::new(gtk::Orientation::Vertical, 12);
        rpage.set_margin_bottom(16);
        let (p, inner) = water::panel((4, 8, 10, 8), 4);
        let rx_switch = WaterCheck::new(
            "Receive with AirDrop",
            &format!("from everyone nearby, for {RECEIVE_MINUTES} minutes; Wi-Fi pauses meanwhile"),
            false,
        );
        let rx_count = label("", &["countdown"], 0.0);
        rx_count.set_margin_start(10);
        rx_count.set_visible(false);
        let rx_status = wrapped("", &["status"]);
        rx_status.set_margin_start(10);
        rx_status.set_margin_end(10);
        inner.append(&rx_switch);
        inner.append(&rx_count);
        inner.append(&rx_status);
        rpage.append(&p);
        rpage.append(&frame::section("Received"));
        let (p, inner) = water::panel((4, 0, 4, 0), 0);
        let rx_list = gtk::ListBox::new();
        rx_list.set_selection_mode(gtk::SelectionMode::None);
        rx_list.set_activate_on_single_click(true);
        let rx_empty = wrapped("Nothing yet. Everything received goes to Documents \u{2192} Received; photos also show in Photos.", &["empty"]);
        rx_empty.set_margin_start(16);
        rx_empty.set_margin_end(16);
        rx_empty.set_margin_top(14);
        rx_empty.set_margin_bottom(14);
        inner.append(&rx_list);
        inner.append(&rx_empty);
        rpage.append(&p);

        let stack = gtk::Stack::new();
        stack.set_transition_type(gtk::StackTransitionType::SlideLeftRight);
        stack.set_vexpand(true);
        stack.add_named(&frame::scroll(&tpage, water::ACCENT), Some("targets"));
        stack.add_named(&frame::scroll(&apage, water::ACCENT), Some("airdrop"));
        stack.add_named(&frame::scroll(&rpage, water::ACCENT), Some("receive"));
        win.body().append(&stack);

        let s = Rc::new(Share {
            win,
            stack,
            files,
            receive_only,
            thumb,
            ad_status,
            ad_list,
            ad_empty,
            ad_note,
            people: RefCell::new(Vec::new()),
            sending: RefCell::new(None),
            rx_switch,
            rx_status,
            rx_count,
            rx_list,
            rx_empty,
            rx_until: Cell::new(None),
            ticking: Cell::new(false),
            mode: RefCell::new(String::new()),
            session: RefCell::new(None),
            busy_tries: Cell::new(0),
            result_shown: Cell::new(false),
            quiet: Cell::new(false),
        });

        for (i, t) in TARGETS.iter().enumerate() {
            if !(t.accepts)(&s.files) {
                continue;
            }
            let b = GlassButton::new(Some(t.name)).with_icon(t.icon).with_height(66).with_text_size(21);
            if i == 0 {
                b.set_kind("suggested");
            }
            b.set_tooltip_text(Some(t.hint));
            let w = Rc::downgrade(&s);
            let open = t.open;
            b.connect_clicked(move |_| {
                if let Some(s) = w.upgrade() {
                    open(&s);
                }
            });
            tbox.append(&b);
            let h = label(t.hint, &["note"], 0.0);
            h.set_margin_start(8);
            tbox.append(&h);
        }
        s.wire();
        if receive_only {
            s.stack.set_visible_child_name("receive");
        } else {
            s.load_thumb();
        }
        s
    }

    fn wire(self: &Rc<Self>) {
        macro_rules! weak {
            ($this:expr, $s:ident, |$($a:pat_param),*| $body:expr) => {{
                let w = Rc::downgrade($this);
                move |$($a),*| {
                    if let Some($s) = w.upgrade() {
                        $body;
                    }
                }
            }};
        }
        self.ad_list.connect_row_activated(weak!(self, s, |_, row| s.send_to(&row.widget_name())));
        self.rx_list.connect_row_activated(weak!(self, s, |_, row| s.open_received(&row.widget_name())));
        self.rx_switch.connect_toggled(weak!(self, s, |_, on| {
            if !s.quiet.get() {
                if on { s.start("receive") } else { s.stop() }
            }
        }));
        self.win.header().set_on_back(weak!(self, s, | | s.back()));

        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed({
            let w = Rc::downgrade(self);
            move |_, keyval, _, _| {
                let Some(s) = w.upgrade() else { return glib::Propagation::Proceed };
                let page = s.stack.visible_child_name().map(|n| n.to_string()).unwrap_or_default();
                if keyval == gdk::Key::Escape {
                    s.back();
                    return glib::Propagation::Stop;
                }
                match (page.as_str(), keyval.to_unicode()) {
                    ("targets", _) if keyval == gdk::Key::Return => (TARGETS[0].open)(&s),
                    ("airdrop", Some(c @ '1'..='9')) => {
                        let id = s.people.borrow().get(c as usize - '1' as usize).map(|p| p.id.clone());
                        if let Some(id) = id {
                            s.send_to(&id);
                        }
                    }
                    ("receive", Some('r' | 'R')) => s.rx_switch.toggle(),
                    _ => return glib::Propagation::Proceed,
                }
                glib::Propagation::Stop
            }
        });
        self.win.add_controller(keys);
    }

    /// the first photo, small (decoded at scale: a 16 MP JPEG whole takes long)
    fn load_thumb(self: &Rc<Self>) {
        let Some(f) = self.files.iter().find(|f| is_image(f)).cloned() else { return };
        let w = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            let Some(s) = w.upgrade() else { return };
            if let Ok(pb) = gdk_pixbuf::Pixbuf::from_file_at_scale(&f, 176, 176, true) {
                let pb = pb.apply_embedded_orientation().unwrap_or(pb);
                s.thumb.set_paintable(Some(&gdk::Texture::for_pixbuf(&pb)));
                s.thumb.set_visible(true);
            }
        });
    }

    fn back(self: &Rc<Self>) {
        let page = self.stack.visible_child_name().map(|n| n.to_string()).unwrap_or_default();
        if page == "airdrop" && !self.receive_only {
            self.stop();
            self.stack.set_visible_child_name("targets");
            self.win.header().set_subtitle(Some(&what(&self.files)));
        } else {
            self.win.close();
        }
    }

    // ---- the session ----

    fn start(self: &Rc<Self>, mode: &str) {
        if self.session.borrow().is_some() {
            return;
        }
        let prog = std::env::var("TITAN_AIRDROP").unwrap_or_else(|_| "/usr/local/bin/titan-airdrop".into());
        let mut argv: Vec<std::ffi::OsString> = vec![prog.into(), mode.into()];
        if mode == "send" {
            argv.extend(self.files.iter().map(|f| f.clone().into_os_string()));
        } else {
            argv.extend(["-m".into(), RECEIVE_MINUTES.to_string().into()]);
        }
        let refs: Vec<&std::ffi::OsStr> = argv.iter().map(|a| a.as_os_str()).collect();
        let proc = match gio::Subprocess::newv(&refs, gio::SubprocessFlags::STDIN_PIPE | gio::SubprocessFlags::STDOUT_PIPE) {
            Ok(p) => p,
            Err(e) => {
                self.say(&format!("Couldn't start AirDrop: {e}"), "error");
                self.set_switch(false);
                return;
            }
        };
        let (Some(stdin), Some(stdout)) = (proc.stdin_pipe(), proc.stdout_pipe()) else { return };
        self.mode.replace(mode.to_string());
        self.session.replace(Some(Session { _proc: proc, stdin }));
        if mode == "send" {
            self.people.borrow_mut().clear();
            self.refresh_people();
        }
        self.read_events(gio::DataInputStream::new(&stdout));
    }

    fn read_events(self: &Rc<Self>, input: gio::DataInputStream) {
        let w = Rc::downgrade(self);
        let again = input.clone();
        input.read_line_utf8_async(glib::Priority::DEFAULT, None::<&gio::Cancellable>, move |res| {
            let Some(s) = w.upgrade() else { return };
            match res {
                Ok(Some(line)) => {
                    if let Ok(v) = serde_json::from_str::<Value>(&line) {
                        s.on_event(&v);
                    }
                    s.read_events(again);
                }
                // the end: titan-airdrop is gone
                _ => s.finished(),
            }
        });
    }

    fn command(&self, line: &str) {
        if let Some(sess) = self.session.borrow().as_ref() {
            let _ = sess.stdin.write_all(format!("{line}\n").as_bytes(), None::<&gio::Cancellable>);
        }
    }

    /// stop the session; titan-airdrop finishes (Wi-Fi back) on its own
    fn stop(&self) {
        if let Some(sess) = self.session.borrow().as_ref() {
            let _ = sess.stdin.write_all(b"stop\n", None::<&gio::Cancellable>);
            let _ = sess.stdin.close(None::<&gio::Cancellable>);
        }
    }

    fn quit(&self) {
        self.stop();
    }

    fn receiving(&self) -> bool {
        self.mode.borrow().as_str() == "receive"
    }

    /// the page's status line
    fn say(&self, text: &str, extra: &str) {
        let l = if self.receiving() || self.receive_only { &self.rx_status } else { &self.ad_status };
        l.set_text(text);
        set_css(l, "status", extra);
    }

    fn set_switch(&self, on: bool) {
        self.quiet.set(true);
        self.rx_switch.set_active(on);
        self.quiet.set(false);
    }

    fn on_event(self: &Rc<Self>, v: &Value) {
        let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        match v.get("event").and_then(Value::as_str).unwrap_or("") {
            "status" => {
                if !(self.result_shown.get() && s("text").starts_with("Looking for people")) {
                    self.say(&s("text"), "");
                }
            }
            "ready" => {
                self.busy_tries.set(0);
                if self.receiving() {
                    self.say("On: people nearby can send to this phone", "");
                }
            }
            "ble" => {
                if v.get("on").and_then(Value::as_bool) == Some(false) && !self.receiving() && self.session.borrow().is_some() {
                    self.ad_note.set_text("Bluetooth is off, so iPhones aren't woken: only ones with AirDrop open will show. Wi-Fi pauses while AirDrop is on.");
                }
            }
            "receiver" => {
                let id = s("id");
                if !self.people.borrow().iter().any(|p| p.id == id) {
                    self.people.borrow_mut().push(Person { id, name: s("name"), state: "Tap to send".into(), css: "" });
                }
                self.refresh_people();
            }
            "asking" => {
                let id = s("id");
                self.set_person(&id, "Waiting for them to accept\u{2026}", "");
                let name = self.person_name(&id);
                self.say(&format!("Asking {name} to accept {}", s("file")), "");
            }
            "uploading" => {
                if let Some(id) = self.sending.borrow().clone() {
                    self.set_person(&id, &format!("Sending {}\u{2026}", s("file")), "");
                }
                self.say("Accepted: sending", "");
            }
            "sent" => {
                if let Some(id) = self.sending.borrow().clone() {
                    self.set_person(&id, "Sent", "done");
                }
                let to = self.sending.borrow().clone().map(|id| self.person_name(&id)).unwrap_or_default();
                self.say(&format!("Sent {} to {to}", s("file")), "done");
                // titan-airdrop sends the next file itself; after the last it looks again
            }
            "declined" => {
                let who = self.sending.take().map(|id| {
                    self.set_person(&id, "Declined", "error");
                    self.person_name(&id)
                });
                self.say(&format!("{} declined", who.as_deref().unwrap_or("They")), "error");
            }
            "failed" => {
                let text = s("text");
                if text.contains("already in use") && self.busy_tries.get() < BUSY_RETRIES {
                    // the last session is still putting Wi-Fi back: try again shortly
                    self.busy_tries.set(self.busy_tries.get() + 1);
                    self.say("Waiting for the last AirDrop to finish\u{2026}", "");
                    return;
                }
                self.busy_tries.set(0);
                if let Some(id) = self.sending.take() {
                    self.set_person(&id, &format!("Not sent: {text}"), "error");
                }
                let file = s("file");
                self.say(&if file.is_empty() { format!("Failed: {text}") } else { format!("{file}: {text}") }, "error");
            }
            "until" => {
                self.rx_until.set(v.get("epoch").and_then(Value::as_u64));
                self.tick();
            }
            "receiving" => self.say("Receiving\u{2026}", ""),
            "received" => self.add_received(&s("path"), v.get("bytes").and_then(Value::as_u64).unwrap_or(0)),
            "done" => {
                // the result stays on the status line; the search that follows doesn't replace it
                self.sending.replace(None);
                self.result_shown.set(true);
            }
            "finished" => {}
            _ => {}
        }
    }

    /// titan-airdrop ended
    fn finished(self: &Rc<Self>) {
        let mode = self.mode.replace(String::new());
        // its output closed: it is done (or finishing on its own); never killed from here,
        // so Wi-Fi always comes back
        self.session.take();
        self.sending.replace(None);
        self.rx_until.set(None);
        self.rx_count.set_visible(false);
        if self.busy_tries.get() > 0 && self.busy_tries.get() <= BUSY_RETRIES {
            // retry after a pause (the other session still holds the radio)
            let w = Rc::downgrade(self);
            glib::timeout_add_seconds_local_once(3, move || {
                if let Some(s) = w.upgrade() {
                    let page = s.stack.visible_child_name().map(|n| n.to_string()).unwrap_or_default();
                    if page == "airdrop" || (page == "receive" && s.rx_switch.is_active()) {
                        s.start(&mode);
                    } else {
                        s.busy_tries.set(0);
                    }
                }
            });
            return;
        }
        if mode == "receive" {
            self.set_switch(false);
            if !self.rx_status.has_css_class("error") {
                self.say_rx("Off");
            }
        } else if mode == "send" && !self.ad_status.has_css_class("error") {
            self.ad_status.set_text("AirDrop is off");
        }
    }

    fn say_rx(&self, text: &str) {
        self.rx_status.set_text(text);
        set_css(&self.rx_status, "status", "");
    }

    // ---- sending ----

    fn open_airdrop(self: &Rc<Self>) {
        self.stack.set_visible_child_name("airdrop");
        self.win.header().set_subtitle(Some("AirDrop"));
        self.ad_status.set_text("");
        self.start("send");
    }

    fn person_name(&self, id: &str) -> String {
        self.people.borrow().iter().find(|p| p.id == id).map(|p| p.name.clone()).unwrap_or_else(|| "them".into())
    }

    fn set_person(&self, id: &str, state: &str, css: &'static str) {
        if let Some(p) = self.people.borrow_mut().iter_mut().find(|p| p.id == id) {
            p.state = state.into();
            p.css = css;
        }
        self.refresh_people();
    }

    fn send_to(self: &Rc<Self>, id: &str) {
        if self.sending.borrow().is_some() || self.session.borrow().is_none() {
            return;
        }
        self.sending.replace(Some(id.to_string()));
        self.result_shown.set(false);
        self.command(&format!("send {id}"));
        self.set_person(id, "Asking\u{2026}", "");
    }

    fn refresh_people(&self) {
        clear(&self.ad_list);
        let people = self.people.borrow();
        self.ad_empty.set_visible(people.is_empty());
        for (i, p) in people.iter().enumerate() {
            let r = gtk::ListBoxRow::new();
            r.set_widget_name(&p.id);
            let hb = gtk::Box::new(gtk::Orientation::Horizontal, 14);
            let key = label(&format!("{}", i + 1), &["detail"], 0.5);
            key.set_width_chars(2);
            hb.append(&key);
            let vb = gtk::Box::new(gtk::Orientation::Vertical, 0);
            vb.set_valign(gtk::Align::Center);
            vb.set_hexpand(true);
            let name = label(if p.name.is_empty() { "Unnamed device" } else { &p.name }, &["person"], 0.0);
            name.set_ellipsize(pango::EllipsizeMode::End);
            vb.append(&name);
            let d = label(&p.state, &["detail"], 0.0);
            d.set_ellipsize(pango::EllipsizeMode::End);
            if !p.css.is_empty() {
                d.add_css_class(p.css);
            }
            vb.append(&d);
            hb.append(&vb);
            r.set_child(Some(&hb));
            self.ad_list.append(&r);
        }
    }

    // ---- receiving ----

    /// the countdown: a tick a second while receiving, none otherwise
    fn tick(self: &Rc<Self>) {
        if !self.show_count() || self.ticking.replace(true) {
            return;
        }
        let w = Rc::downgrade(self);
        glib::timeout_add_seconds_local(1, move || {
            let Some(s) = w.upgrade() else { return glib::ControlFlow::Break };
            if s.show_count() {
                return glib::ControlFlow::Continue;
            }
            s.ticking.set(false);
            glib::ControlFlow::Break
        });
    }

    /// the time left on the countdown; false (and hidden) when not receiving
    fn show_count(&self) -> bool {
        let Some(until) = self.rx_until.get() else {
            self.rx_count.set_visible(false);
            return false;
        };
        let left = until.saturating_sub(now_epoch());
        self.rx_count.set_text(&format!("{}:{:02}", left / 60, left % 60));
        self.rx_count.set_visible(true);
        true
    }

    fn add_received(&self, path: &str, bytes: u64) {
        let p = Path::new(path);
        let r = gtk::ListBoxRow::new();
        r.set_widget_name(path);
        let vb = gtk::Box::new(gtk::Orientation::Vertical, 0);
        vb.set_valign(gtk::Align::Center);
        let name = label(&name_of(p), &["filename"], 0.0);
        name.set_ellipsize(pango::EllipsizeMode::Middle);
        vb.append(&name);
        let place = if is_image(p) { "in Received and Photos" } else { "in Documents \u{2192} Received" };
        vb.append(&label(&format!("{}  ·  {place}", human_size(bytes)), &["detail"], 0.0));
        r.set_child(Some(&vb));
        self.rx_list.prepend(&r);
        self.rx_empty.set_visible(false);
        self.say_rx(&format!("Received {}", name_of(p)));
        set_css(&self.rx_status, "status", "done");
    }

    fn open_received(&self, path: &str) {
        let p = Path::new(path);
        if is_image(p) {
            let _ = std::process::Command::new("/usr/local/bin/titan-gallery").arg(path).spawn();
        }
    }
}

fn main() -> glib::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let receive = args.is_empty() || args.iter().any(|a| a == "--receive");
    let files: Vec<PathBuf> = args.iter().filter(|a| !a.starts_with("--")).map(PathBuf::from).filter(|p| p.is_file()).collect();
    if !receive && files.is_empty() {
        eprintln!("titan-share: nothing to share (titan-share FILE... or titan-share --receive)");
        return glib::ExitCode::FAILURE;
    }
    // one share sheet at a time; the receive page is its own
    let lock = if receive { "titan-share-receive" } else { "titan-share" };
    app::run("org.titanpocket.share", Some(lock), move |a| {
        let s = Share::new(a, files.clone(), receive);
        let win = s.win.clone();
        win.connect_close_request(move |_| {
            s.quit();
            glib::Propagation::Proceed
        });
        win
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words() {
        assert_eq!(what(&[PathBuf::from("a.jpg")]), "1 photo");
        assert_eq!(what(&[PathBuf::from("a.jpg"), PathBuf::from("b.PNG")]), "2 photos");
        assert_eq!(what(&[PathBuf::from("a.jpg"), PathBuf::from("b.pdf")]), "2 files");
        assert_eq!(human_size(5_000_000), "4.8 MB");
        assert_eq!(human_size(2048), "2 KB");
    }

    #[test]
    fn airdrop_is_first() {
        assert_eq!(TARGETS[0].name, "AirDrop");
        assert!((TARGETS[0].accepts)(&[PathBuf::from("x")]));
    }
}
