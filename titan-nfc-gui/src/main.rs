//! titan-nfc-gui: NFC for the Titan Pocket (GTK 4, titan-ui), the port of the Python app.
//!
//! Four modes on the navigation slider:
//! - Read: hold a tag to the top of the phone; its type, UID and NDEF records show
//!   (`titan-nfc watch`, a line per event);
//! - URL, Text: type it, tap "Write to tag", hold an NFC Forum Type 2 tag (NTAG, Ultralight)
//!   (`titan-nfc write-url` / `write-text`);
//! - Share: the phone answers as a Type 4 tag holding a URL for a minute, so another phone (an
//!   iPhone's background tag reading too) opens it when held to the top of this one
//!   (`titan-nfc emulate-url`, docs/nfc.md "Card emulation").
//!
//! `titan-nfc-gui --mode share` opens in that mode; `titan-nfc-gui --share URL` shares a URL at
//! once, and `--share-qr CONTENT` a QR code's content (Photos' NFC button on a code): a URI record
//! for links, mailto:, tel:, sms:, geo: and the like, a vCard for a contact, else text.
//!
//! The NFC work is titan-nfc's (Rust, userspace/titan-nfc). One process at a time may own the
//! controller, so writing and sharing stop the reading first and wait for it to go.

use gtk::{gio, glib, prelude::*};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
use titan_ui::{
    app, assets,
    frame::{self, AppWindow},
    glass::GlassButton,
    nav::NavSlider,
    theme, water,
};

const SHARE_SECS: u32 = 60;

const CSS: &str = "
.state { font-size: 26px; font-weight: bold; }
.scanning { color: #9FE3FF; }
.writing { color: #FFD24A; }
.ok { color: #7BE07B; }
.err { color: #FF6B7A; }
.tagline { font-size: 22px; }
.mono { font-family: \"IBM Plex Mono\", monospace; font-size: 19px; color: rgba(255, 255, 255, 0.78); }
.ndef { font-size: 20px; color: white; }
.info { font-size: 17px; color: rgba(255, 255, 255, 0.78); }
entry { min-height: 52px; font-size: 21px; }
";

#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode {
    Read,
    Url,
    Text,
    Share,
}

/// the modes: (mode, its name on the slider, its icon: a name in the theme's set, or a path)
const MODES: [(Mode, &str, &str); 4] = [
    (Mode::Read, "Read", "nfc"),
    (Mode::Url, "URL", LINK),
    (Mode::Text, "Text", "edit"),
    (Mode::Share, "Share", "share"),
];
/// a chain link (24-unit stroke, like the theme's icons)
const LINK: &str = "M10 14a4 4 0 0 0 5.7 0l3-3a4 4 0 0 0-5.7-5.7l-1 1M14 10a4 4 0 0 0-5.7 0l-3 3a4 4 0 0 0 5.7 5.7l1-1";

fn icon_of(i: &'static str) -> &'static str {
    if i.starts_with('M') { i } else { assets::icon(i) }
}

/// titan-nfc: $TITAN_NFC, else the one beside this program (a deployed pair), else the image's
fn titan_nfc() -> String {
    if let Ok(p) = std::env::var("TITAN_NFC") {
        return p;
    }
    let beside = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("titan-nfc")));
    match beside {
        Some(p) if p.is_file() => p.to_string_lossy().into_owned(),
        _ => "/usr/local/bin/titan-nfc".into(),
    }
}

/// a line of `titan-nfc watch` (main.rs, `watch`)
#[derive(Debug, PartialEq)]
enum Event {
    Ready(String),
    Wait,
    Tag { desc: String, uid: String, sak: String },
    Ndef(String),
    Info(String),
    End,
    Other(String),
}

fn parse_event(line: &str) -> Event {
    let (tag, rest) = line.split_once('|').unwrap_or((line, ""));
    match tag {
        "READY" => Event::Ready(rest.into()),
        "WAIT" => Event::Wait,
        "TAG" => {
            let mut p = rest.splitn(3, '|');
            let desc = p.next().unwrap_or("").to_string();
            let uid = p.next().unwrap_or("").to_string();
            let sak = p.next().unwrap_or("").to_string();
            Event::Tag { desc, uid, sak }
        }
        "NDEF" => Event::Ndef(rest.into()),
        "INFO" => Event::Info(rest.into()),
        "END" => Event::End,
        _ => Event::Other(line.into()),
    }
}

/// "UID 04 A2 33 …   SAK 00": the UID in byte pairs, the SAK when there is one
fn uid_line(uid: &str, sak: &str) -> String {
    let pairs: Vec<String> = uid.as_bytes().chunks(2).map(|c| String::from_utf8_lossy(c).into_owned()).collect();
    let sak = if sak.is_empty() || sak == "-" { String::new() } else { format!("   SAK {sak}") };
    format!("UID {}{sak}", pairs.join(" "))
}

/// a write's or a share's last word from titan-nfc's output: what it said, without its name
fn summary(lines: &[String], ok: bool) -> String {
    let text = lines
        .iter()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty() && !l.starts_with("Hold "))
        .map(|l| l.trim_start_matches("titan-nfc: "))
        .collect::<Vec<_>>()
        .join(" ");
    if text.is_empty() { (if ok { "done" } else { "failed" }).into() } else { text }
}

/// a URL as typed: a bare host gets https://
fn url_of(text: &str) -> String {
    let t = text.trim();
    if t.is_empty() || t.contains("://") || t.starts_with("mailto:") || t.starts_with("tel:") {
        t.into()
    } else {
        format!("https://{t}")
    }
}

/// what a share carries, as which NDEF record
#[derive(Debug, PartialEq, Clone)]
enum Payload {
    /// a URI record: web links, and mailto:, tel:, sms:, geo: and the like
    Uri(String),
    /// a contact (a vCard record)
    Vcard(String),
    /// anything else, as a text record
    Text(String),
}

/// the schemes shared as a URI record (a phone reading one offers to open it); others, like a
/// QR code's WIFI:, go as text
const URI_SCHEMES: [&str; 10] = ["http", "https", "mailto", "tel", "sms", "smsto", "geo", "ftp", "sip", "facetime"];

/// a QR code's content as what to share
fn qr_payload(content: &str) -> Payload {
    let t = content.trim();
    if t.len() >= 11 && t.is_char_boundary(11) && t[..11].eq_ignore_ascii_case("BEGIN:VCARD") {
        return Payload::Vcard(t.to_string());
    }
    let uri = t.split_once(':').is_some_and(|(scheme, rest)| {
        URI_SCHEMES.contains(&scheme.to_lowercase().as_str()) && !rest.is_empty() && !t.chars().any(char::is_whitespace)
    });
    if uri { Payload::Uri(t.to_string()) } else { Payload::Text(t.to_string()) }
}

impl Payload {
    /// how it shows while shared
    fn shown(&self) -> String {
        match self {
            Payload::Uri(u) => u.clone(),
            Payload::Text(t) => t.clone(),
            Payload::Vcard(v) => {
                let name = v.lines().find_map(|l| l.strip_prefix("FN:").or_else(|| l.strip_prefix("FN;CHARSET=UTF-8:")));
                format!("Contact: {}", name.map(str::trim).unwrap_or("(no name)"))
            }
        }
    }
}

/// a running titan-nfc and which one it is (lines from an older one are ignored)
struct Job {
    proc: gio::Subprocess,
    id: u64,
}

struct Nfc {
    win: AppWindow,
    nav: NavSlider,
    state: gtk::Label,
    taginfo: gtk::Label,
    uidline: gtk::Label,
    records: gtk::Box,
    writebox: gtk::Box,
    entry: gtk::Entry,
    go: GlassButton,
    mode: Cell<Mode>,
    watch: RefCell<Option<Job>>,
    oneshot: RefCell<Option<Job>>,
    next_id: Cell<u64>,
    /// the one-shot's output so far
    out: RefCell<Vec<String>>,
    /// a share's reads so far
    reads: Cell<u32>,
}

fn label(text: &str, css: &str) -> gtk::Label {
    let l = theme::label(text, &[css], 0.0);
    l.set_wrap(true);
    l.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    l
}

impl Nfc {
    fn new(application: &gtk::Application, start: Mode) -> Rc<Self> {
        let win = AppWindow::new(application, "NFC", Some(" "), None);
        theme::add_css(&WidgetExt::display(&win), CSS);
        let tabs: Vec<(&str, &str)> = MODES.iter().map(|(_, n, i)| (*n, icon_of(i))).collect();
        let nav = NavSlider::new(&tabs, 0);
        win.body().append(&nav);

        // the state card
        let (card, inner) = water::panel((14, 18, 10, 18), 6);
        card.set_vexpand(true);
        inner.set_vexpand(true);
        let state = label("", "state");
        let taginfo = label("", "tagline");
        let uidline = label("", "mono");
        let records = gtk::Box::new(gtk::Orientation::Vertical, 4);
        records.set_margin_top(6);
        inner.append(&state);
        inner.append(&taginfo);
        inner.append(&uidline);
        inner.append(&frame::scroll(&records, water::ACCENT));
        win.body().append(&card);

        // writing and sharing: the entry and its button
        let writebox = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        let entry = gtk::Entry::new();
        entry.set_hexpand(true);
        let go = GlassButton::new(Some("Write to tag")).with_icon(assets::icon("nfc")).with_kind("suggested").with_height(56);
        writebox.append(&entry);
        writebox.append(&go);
        win.body().append(&writebox);
        win.body().set_margin_bottom(14);

        let n = Rc::new(Nfc {
            win,
            nav,
            state,
            taginfo,
            uidline,
            records,
            writebox,
            entry,
            go,
            mode: Cell::new(Mode::Read),
            watch: RefCell::new(None),
            oneshot: RefCell::new(None),
            next_id: Cell::new(1),
            out: RefCell::new(Vec::new()),
            reads: Cell::new(0),
        });
        let w = Rc::downgrade(&n);
        n.nav.connect_changed(move |_, i| {
            if let Some(n) = w.upgrade() {
                n.set_mode(MODES[i.min(MODES.len() - 1)].0);
            }
        });
        let w = Rc::downgrade(&n);
        n.go.connect_clicked(move |_| {
            if let Some(n) = w.upgrade() {
                n.on_go();
            }
        });
        let w = Rc::downgrade(&n);
        n.entry.connect_activate(move |_| {
            if let Some(n) = w.upgrade() {
                n.on_go();
            }
        });
        let w = Rc::downgrade(&n);
        n.win.connect_close_request(move |_| {
            if let Some(n) = w.upgrade() {
                n.stop_all();
            }
            glib::Propagation::Proceed
        });
        // the slider's "changed" switches to another mode
        match MODES.iter().position(|(m, _, _)| *m == start) {
            Some(i) if i > 0 => n.nav.select(i as i64, 0.0),
            _ => n.set_mode(Mode::Read),
        }
        n
    }

    // ---- mode ----

    fn set_mode(self: &Rc<Self>, mode: Mode) {
        if self.oneshot.borrow().is_some() {
            // a write or a share is running: stay
            if let Some(i) = MODES.iter().position(|(m, _, _)| *m == self.mode.get()) {
                self.nav.select(i as i64, 0.0);
            }
            return;
        }
        self.mode.set(mode);
        self.writebox.set_visible(mode != Mode::Read);
        self.clear();
        match mode {
            Mode::Read => {
                self.start_watch();
                self.show_scanning();
                if self.win.header().subtitle_label().text().trim().is_empty() {
                    self.win.header().set_subtitle(Some("starting the controller…"));
                }
            }
            Mode::Url | Mode::Text | Mode::Share => {
                self.stop_watch(|| {});
                self.entry.set_placeholder_text(Some(if mode == Mode::Text { "text to write" } else { "https://…" }));
                self.go.set_label(Some(if mode == Mode::Share { "Share" } else { "Write to tag" }));
                self.go.set_icon(Some(assets::icon(if mode == Mode::Share { "share" } else { "nfc" })));
                self.go.set_kind("suggested");
                self.set_state(
                    match mode {
                        Mode::Url => "Enter a URL, then tap a tag",
                        Mode::Text => "Enter text, then tap a tag",
                        _ => "Enter a URL to share: another phone held to this one opens it",
                    },
                    "writing",
                );
                self.entry.grab_focus();
            }
        }
    }

    // ---- display ----

    fn set_state(&self, text: &str, css: &str) {
        self.state.set_text(text);
        for c in ["scanning", "writing", "ok", "err"] {
            self.state.remove_css_class(c);
        }
        self.state.add_css_class(css);
    }

    fn clear(&self) {
        self.taginfo.set_text("");
        self.uidline.set_text("");
        while let Some(c) = self.records.first_child() {
            self.records.remove(&c);
        }
    }

    fn show_scanning(&self) {
        self.set_state("Hold a tag to the top of the phone", "scanning");
        self.clear();
    }

    fn add_record(&self, text: &str, css: &str) {
        let l = label(text, css);
        l.set_selectable(true);
        self.records.append(&l);
    }

    // ---- titan-nfc ----

    fn spawn(self: &Rc<Self>, args: &[&str]) -> Result<Job, String> {
        let prog = titan_nfc();
        let mut argv: Vec<&std::ffi::OsStr> = vec![prog.as_ref()];
        argv.extend(args.iter().map(|a| std::ffi::OsStr::new(*a)));
        let proc = gio::Subprocess::newv(&argv, gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_MERGE)
            .map_err(|e| format!("{prog}: {}", e.message()))?;
        let id = self.next_id.get();
        self.next_id.set(id + 1);
        if let Some(out) = proc.stdout_pipe() {
            self.read_lines(gio::DataInputStream::new(&out), id);
        }
        Ok(Job { proc, id })
    }

    fn read_lines(self: &Rc<Self>, input: gio::DataInputStream, id: u64) {
        let w = Rc::downgrade(self);
        let again = input.clone();
        input.read_line_utf8_async(glib::Priority::DEFAULT, None::<&gio::Cancellable>, move |res| {
            let Some(n) = w.upgrade() else { return };
            match res {
                Ok(Some(line)) => {
                    n.on_line(id, line.trim_end());
                    n.read_lines(again, id);
                }
                _ => n.on_end(id),
            }
        });
    }

    fn is_watch(&self, id: u64) -> bool {
        self.watch.borrow().as_ref().is_some_and(|j| j.id == id)
    }

    fn is_oneshot(&self, id: u64) -> bool {
        self.oneshot.borrow().as_ref().is_some_and(|j| j.id == id)
    }

    fn on_line(self: &Rc<Self>, id: u64, line: &str) {
        if self.is_watch(id) {
            self.on_event(parse_event(line));
        } else if self.is_oneshot(id) {
            self.on_oneshot_line(line);
        }
    }

    fn on_end(self: &Rc<Self>, id: u64) {
        if self.is_watch(id) {
            let last = self.out.borrow().last().cloned().unwrap_or_default();
            self.watch.replace(None);
            if self.mode.get() == Mode::Read {
                let why = last.trim_start_matches("titan-nfc: ");
                self.set_state(if why.is_empty() { "The controller stopped" } else { why }, "err");
            }
        } else if self.is_oneshot(id) {
            let job = self.oneshot.borrow().as_ref().map(|j| j.proc.clone());
            let Some(proc) = job else { return };
            let w = Rc::downgrade(self);
            let done = proc.clone();
            proc.wait_async(None::<&gio::Cancellable>, move |_| {
                let Some(n) = w.upgrade() else { return };
                if !n.is_oneshot(id) {
                    return;
                }
                let ok = done.has_exited() && done.exit_status() == 0;
                n.oneshot.replace(None);
                n.oneshot_done(ok);
            });
        }
    }

    // ---- reading ----

    fn start_watch(self: &Rc<Self>) {
        if self.watch.borrow().is_some() || self.oneshot.borrow().is_some() {
            return;
        }
        self.out.borrow_mut().clear();
        match self.spawn(&["watch"]) {
            Ok(job) => {
                self.watch.replace(Some(job));
            }
            Err(e) => self.set_state(&e, "err"),
        }
    }

    /// stop reading; `then` runs once the controller is free
    fn stop_watch(self: &Rc<Self>, then: impl FnOnce() + 'static) {
        let Some(job) = self.watch.take() else {
            then();
            return;
        };
        job.proc.send_signal(libc_sigterm());
        job.proc.wait_async(None::<&gio::Cancellable>, move |_| then());
    }

    fn on_event(&self, ev: Event) {
        match ev {
            Event::Ready(status) => self.win.header().set_subtitle(Some(&status)),
            Event::Wait => {
                if self.mode.get() == Mode::Read && self.taginfo.text().is_empty() {
                    self.show_scanning();
                }
            }
            Event::Tag { desc, uid, sak } => {
                self.clear();
                self.set_state("Tag detected", "ok");
                self.taginfo.set_text(&desc);
                self.uidline.set_text(&uid_line(&uid, &sak));
            }
            Event::Ndef(r) => self.add_record(&r, "ndef"),
            Event::Info(t) => self.add_record(&t, "info"),
            Event::End => {}
            // anything else is titan-nfc saying why it stopped
            Event::Other(line) => self.out.borrow_mut().push(line),
        }
    }

    // ---- writing and sharing ----

    fn on_go(self: &Rc<Self>) {
        if let Some(job) = self.oneshot.borrow().as_ref() {
            // the button is Stop while sharing
            job.proc.send_signal(libc_sigterm());
            return;
        }
        let mode = self.mode.get();
        let text = self.entry.text().trim().to_string();
        if mode == Mode::Read || text.is_empty() {
            return;
        }
        match mode {
            Mode::Url => self.run_oneshot(vec!["write-url".into(), url_of(&text)], mode, String::new()),
            Mode::Text => self.run_oneshot(vec!["write-text".into(), text], mode, String::new()),
            _ => self.share(Payload::Uri(url_of(&text))),
        }
    }

    /// share something as a tag for SHARE_SECS seconds (the Share mode's button, --share-qr)
    fn share(self: &Rc<Self>, p: Payload) {
        let secs = SHARE_SECS.to_string();
        let args = match &p {
            Payload::Uri(u) => vec!["emulate-url".into(), u.clone(), secs],
            Payload::Text(t) => vec!["emulate-text".into(), t.clone(), secs],
            Payload::Vcard(v) => {
                let dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
                let f = std::path::Path::new(&dir).join("titan-nfc-share.vcf");
                if let Err(e) = std::fs::write(&f, v) {
                    self.set_state(&format!("{}: {e}", f.display()), "err");
                    return;
                }
                vec!["emulate-vcard".into(), f.to_string_lossy().into_owned(), secs]
            }
        };
        self.run_oneshot(args, Mode::Share, p.shown());
    }

    /// run a write or a share, once the reading has let go of the controller
    fn run_oneshot(self: &Rc<Self>, args: Vec<String>, mode: Mode, value: String) {
        self.clear();
        self.out.borrow_mut().clear();
        self.reads.set(0);
        let w = Rc::downgrade(self);
        self.stop_watch(move || {
            let Some(n) = w.upgrade() else { return };
            let refs: Vec<&str> = args.iter().map(String::as_str).collect();
            match n.spawn(&refs) {
                Ok(job) => {
                    n.oneshot.replace(Some(job));
                    if mode == Mode::Share {
                        n.set_state("Sharing: hold another phone to the top of this one", "writing");
                        n.taginfo.set_text(&value);
                        n.go.set_label(Some("Stop"));
                        n.go.set_icon(Some(assets::icon("stop")));
                        n.go.set_kind("destructive");
                    } else {
                        n.set_state("Hold a tag to the top of the phone to write it…", "writing");
                        n.go.set_sensitive(false);
                    }
                }
                Err(e) => n.set_state(&e, "err"),
            }
        });
    }

    fn on_oneshot_line(&self, line: &str) {
        let t = line.trim();
        if self.mode.get() == Mode::Share {
            if let Some(n) = t.strip_prefix("read ").and_then(|r| r.parse::<u32>().ok()) {
                self.reads.set(n);
                self.set_state(&format!("Read ✓  ({n}×)"), "ok");
                return;
            }
            if t == "reader in field" && self.reads.get() == 0 {
                self.set_state("A reader is near…", "writing");
            }
        }
        self.out.borrow_mut().push(t.to_string());
    }

    fn oneshot_done(self: &Rc<Self>, ok: bool) {
        self.go.set_sensitive(true);
        let msg = summary(&self.out.borrow(), ok);
        match self.mode.get() {
            Mode::Share => {
                self.go.set_label(Some("Share"));
                self.go.set_icon(Some(assets::icon("share")));
                self.go.set_kind("suggested");
                let n = self.reads.get();
                if n > 0 {
                    self.set_state(&format!("Shared: read {n}×"), "ok");
                } else if ok {
                    self.set_state("Stopped sharing: nobody read it", "writing");
                } else {
                    // stopped with the button (SIGTERM) or failed
                    let stopped = self.out.borrow().iter().all(|l| !l.starts_with("titan-nfc: "));
                    if stopped {
                        self.set_state("Stopped sharing", "writing");
                    } else {
                        self.set_state(&format!("Sharing failed: {msg}"), "err");
                    }
                }
            }
            _ if ok => self.set_state(&format!("Written ✓  {msg}"), "ok"),
            _ => self.set_state(&format!("Write failed: {msg}"), "err"),
        }
    }

    fn stop_all(&self) {
        for j in [self.watch.take(), self.oneshot.take()].into_iter().flatten() {
            j.proc.send_signal(libc_sigterm());
        }
    }
}

const fn libc_sigterm() -> i32 {
    15
}

/// an option's value from the command line
fn opt(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

/// `--mode read|url|text|share`: the mode to open in; `--share URL`: share it at once;
/// `--share-qr CONTENT`: share a QR code's content, as a URI, contact or text record
fn start(args: &[String]) -> (Mode, Option<Payload>) {
    if let Some(u) = opt(args, "--share") {
        return (Mode::Share, Some(Payload::Uri(url_of(&u))));
    }
    if let Some(c) = opt(args, "--share-qr").filter(|c| !c.trim().is_empty()) {
        return (Mode::Share, Some(qr_payload(&c)));
    }
    let name = opt(args, "--mode").map(|s| s.to_lowercase());
    let mode = MODES.iter().find(|(_, n, _)| Some(n.to_lowercase()) == name).map_or(Mode::Read, |(m, _, _)| *m);
    (mode, None)
}

fn main() -> glib::ExitCode {
    app::run("org.titanpocket.nfc", Some("titan-nfc-gui"), |a| {
        let args: Vec<String> = std::env::args().collect();
        let (mode, share) = start(&args);
        let n = Nfc::new(a, mode);
        if let Some(p) = share {
            if let Payload::Uri(u) = &p {
                n.entry.set_text(u);
            }
            n.share(p);
        }
        let win = n.win.clone();
        // the window keeps the app (its callbacks hold weak references)
        win.connect_close_request(move |_| {
            let _ = &n;
            glib::Propagation::Proceed
        });
        win
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events() {
        assert_eq!(parse_event("READY|ST21NFC · NCI 2.0 · 02"), Event::Ready("ST21NFC · NCI 2.0 · 02".into()));
        assert_eq!(parse_event("WAIT"), Event::Wait);
        assert_eq!(
            parse_event("TAG|NTAG215 (Type 2)|04A2B3C4D5E6F7|00"),
            Event::Tag { desc: "NTAG215 (Type 2)".into(), uid: "04A2B3C4D5E6F7".into(), sak: "00".into() }
        );
        assert_eq!(parse_event("NDEF|URI https://a.b/c|d"), Event::Ndef("URI https://a.b/c|d".into()));
        assert_eq!(parse_event("INFO|no NDEF message on tag"), Event::Info("no NDEF message on tag".into()));
        assert_eq!(parse_event("END"), Event::End);
        assert_eq!(parse_event("titan-nfc: open /dev/st21nfc: busy"), Event::Other("titan-nfc: open /dev/st21nfc: busy".into()));
    }

    #[test]
    fn uids() {
        assert_eq!(uid_line("04A2B3", "00"), "UID 04 A2 B3   SAK 00");
        assert_eq!(uid_line("04A2B3", "-"), "UID 04 A2 B3");
    }

    #[test]
    fn summaries() {
        let l = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(summary(&l(&["Hold a tag to the top of the phone...", "NTAG213 · UID 04 11", "wrote 22 bytes"]), true), "NTAG213 · UID 04 11 wrote 22 bytes");
        assert_eq!(summary(&l(&["titan-nfc: no tag detected"]), false), "no tag detected");
        assert_eq!(summary(&[], false), "failed");
    }

    #[test]
    fn options() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(start(&a(&["x"])), (Mode::Read, None));
        assert_eq!(start(&a(&["x", "--mode", "Text"])), (Mode::Text, None));
        assert_eq!(start(&a(&["x", "--share", "a.b"])), (Mode::Share, Some(Payload::Uri("https://a.b".into()))));
        assert_eq!(start(&a(&["x", "--share-qr", "tel:+15550100"])), (Mode::Share, Some(Payload::Uri("tel:+15550100".into()))));
    }

    #[test]
    fn qr_payloads() {
        assert_eq!(qr_payload(" https://example.com/x "), Payload::Uri("https://example.com/x".into()));
        assert_eq!(qr_payload("MAILTO:a@b.c"), Payload::Uri("MAILTO:a@b.c".into()));
        assert_eq!(qr_payload("WIFI:S:Home;T:WPA;P:pw;;"), Payload::Text("WIFI:S:Home;T:WPA;P:pw;;".into()));
        assert_eq!(qr_payload("hello world"), Payload::Text("hello world".into()));
        assert_eq!(qr_payload("https://a b"), Payload::Text("https://a b".into()));
        let v = "BEGIN:VCARD\nVERSION:3.0\nFN:Ada Lovelace\nEND:VCARD";
        assert_eq!(qr_payload(v), Payload::Vcard(v.into()));
        assert_eq!(qr_payload(v).shown(), "Contact: Ada Lovelace");
    }

    #[test]
    fn urls() {
        assert_eq!(url_of("example.com"), "https://example.com");
        assert_eq!(url_of(" http://x.y "), "http://x.y");
        assert_eq!(url_of("tel:+15551234"), "tel:+15551234");
    }
}
