//! The Wi-Fi app's VPN tab (once its own app, titan-vpn: the Rust port of the Python titan-vpn
//! in the overlay; titan-vpn is now a link that opens Wi-Fi on this tab).
//!
//! Lists /etc/wireguard/*.conf, each with its state (the last handshake, bytes in and out) and
//! two switches: on now (systemd's wg-quick@NAME) and on at boot (the unit enabled). The +
//! button adds one from a QR code (the config file as text), read with the rear camera through
//! libcamera and libzbar; it is saved 0600 under the name given. Keys never reach the screen or
//! a log. The panel shows a shield while a tunnel is up (the shell's status_read_vpn).

use crate::zbar;
use gst::prelude::*;
use gtk::prelude::*;
use gtk::{gdk, glib};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashSet},
    path::Path,
    rc::Rc,
    sync::{Arc, Mutex},
    time::Duration,
};
use titan_ui::{
    assets,
    check::WaterCheck,
    droplet::Droplet,
    frame::{self, AppWindow},
    glass::GlassButton,
    theme, water,
};

const CONF_DIR: &str = "/etc/wireguard";
/// libcamera's GStreamer element is built into /usr/local (as the camera app's)
pub const GST_PATH: &str = "/usr/local/lib/aarch64-linux-gnu/gstreamer-1.0";
const PREVIEW: (i32, i32) = (480, 640); // the rear camera turned upright
const SCAN_RATE: u32 = 5; // frames a second zbar looks at
const SCAN_SIZE: (usize, usize) = (480, 640);
const REFRESH_S: u32 = 2;
const NAME_HINT: &str = "Letters, digits and _=+.- (up to 15)";
const SCAN_HINT: &str = "Point the camera at a WireGuard QR code";

pub const CSS: &str = "
.tunnel-name { font-size: 21px; font-weight: 700; }
.tunnel-state { font-size: 15px; color: alpha(white, 0.75); }
.tunnel-up { color: #FFD24A; }
.scan-hint { font-size: 17px; }
entry.vpn-name { font-size: 20px; min-height: 48px; border-radius: 14px;
  background: alpha(black, 0.3); color: white; padding: 0 14px; }
";

fn unit(name: &str) -> String {
    format!("wg-quick@{name}.service")
}

/// systemctl; enabling and disabling a VPN at boot needs root: through sudo from the session
/// (sudoers.d/titan; polkit lets the session start and stop wg-quick@ units itself)
fn systemctl(args: &[&str]) -> Option<std::process::Output> {
    let mut c = if matches!(args.first(), Some(&"enable") | Some(&"disable")) {
        titan_session::as_root("systemctl")
    } else {
        std::process::Command::new("systemctl")
    };
    c.args(args).output().ok()
}

fn tunnels() -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(CONF_DIR)
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| e.file_name().to_str().and_then(|n| n.strip_suffix(".conf")).map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

/// a tunnel that's up: its newest handshake (s ago), bytes in and out
#[derive(Debug, PartialEq)]
struct Status {
    handshake: Option<i64>,
    rx: u64,
    tx: u64,
}

/// "wg show NAME dump": line 1 is the interface (its private key: skipped); then the peers: key,
/// psk, endpoint, allowed ips, latest handshake, rx, tx, keepalive
fn parse_dump(text: &str, now: i64) -> Status {
    let mut st = Status { handshake: None, rx: 0, tx: 0 };
    for line in text.lines().skip(1) {
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 7 {
            continue;
        }
        let hs: i64 = f[4].parse().unwrap_or(0);
        if hs != 0 {
            let ago = (now - hs).max(0);
            st.handshake = Some(st.handshake.map_or(ago, |h| h.min(ago)));
        }
        st.rx += f[5].parse::<u64>().unwrap_or(0);
        st.tx += f[6].parse::<u64>().unwrap_or(0);
    }
    st
}

fn status(name: &str) -> Option<Status> {
    let out = titan_session::as_root("wg").args(["show", name, "dump"]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    Some(parse_dump(&String::from_utf8_lossy(&out.stdout), now))
}

fn human_bytes(n: u64) -> String {
    let mut v = n as f64;
    for u in ["B", "KB", "MB", "GB"] {
        if v < 1024.0 || u == "GB" {
            return if u == "B" { format!("{} {u}", v as u64) } else { format!("{v:.1} {u}") };
        }
        v /= 1024.0;
    }
    unreachable!()
}

fn human_ago(s: Option<i64>) -> String {
    match s {
        None => "no handshake yet".into(),
        Some(s) if s < 60 => format!("handshake {s} s ago"),
        Some(s) if s < 3600 => format!("handshake {} min ago", s / 60),
        Some(s) => format!("handshake {} h ago", s / 3600),
    }
}

/// a WireGuard config: [Interface] with a PrivateKey, one [Peer] or more with a PublicKey
fn valid_config(text: &str) -> bool {
    let (mut sect, mut iface, mut peers, mut peer_ok) = (String::new(), HashSet::new(), 0, 0);
    for line in text.lines() {
        let line = line.split('#').next().unwrap().trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            sect = line.to_lowercase();
            if sect == "[peer]" {
                peers += 1;
            }
            continue;
        }
        let key = line.split('=').next().unwrap().trim().to_lowercase();
        if sect == "[interface]" {
            iface.insert(key);
        } else if sect == "[peer]" && key == "publickey" {
            peer_ok += 1;
        }
    }
    iface.contains("privatekey") && peers > 0 && peer_ok == peers
}

fn valid_name(n: &str) -> bool {
    (1..=15).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_alphanumeric() || b"_=+.-".contains(&b))
}

fn free_name(have: &[String]) -> String {
    (0..100).map(|i| format!("wg{i}")).find(|n| !have.contains(n)).unwrap_or_else(|| "wg".into())
}

fn save_config(name: &str, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(CONF_DIR)?;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(Path::new(CONF_DIR).join(format!("{name}.conf")))?;
    f.write_all(format!("{}\n", text.trim()).as_bytes())
}

/// an OS error's text without " (os error N)", as Python's strerror
fn strerror(e: &std::io::Error) -> String {
    let s = e.to_string();
    s.split(" (os error").next().unwrap_or(&s).to_string()
}

/// libcamera's id for the rear camera (the camera app's camera_id)
fn rear_camera_id() -> String {
    let mut found: Vec<std::path::PathBuf> = Vec::new();
    for pat in ["/sys/devices/platform", "/sys/devices/platform/*"] {
        let dirs: Vec<std::path::PathBuf> = if pat.ends_with('*') {
            std::fs::read_dir("/sys/devices/platform").map(|rd| rd.flatten().map(|e| e.path()).collect()).unwrap_or_default()
        } else {
            vec![pat.into()]
        };
        for d in dirs {
            if let Ok(rd) = std::fs::read_dir(&d) {
                found.extend(
                    rd.flatten().map(|e| e.path()).filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("1a050000.camsv"))),
                );
            }
        }
    }
    found.sort();
    let base = found.first().cloned().unwrap_or_else(|| "/sys/devices/platform/1a050000.camsv1".into());
    let sysdir = base.join("rear");
    if let Ok(node) = std::fs::canonicalize(sysdir.join("of_node")) {
        if let Some(rest) = node.to_string_lossy().strip_prefix("/sys/firmware/devicetree") {
            return rest.to_string();
        }
    }
    format!("{} ov16880", sysdir.strip_prefix("/sys/devices").unwrap_or(&sysdir).display())
}

/// what the camera's streaming threads leave for the main thread: the newest preview frame, codes
#[derive(Default)]
struct Feed {
    frame: Mutex<Option<Vec<u8>>>,
    codes: Mutex<Vec<String>>,
}

/// the rear camera: an upright preview (RGBA) and grey frames for zbar
struct Scanner {
    pipe: gst::Element,
    feed: Arc<Feed>,
    _bus: gst::bus::BusWatchGuard,
}

impl Scanner {
    fn new(on_error: impl Fn(String) + 'static) -> Result<Scanner, String> {
        let (w, h) = PREVIEW;
        let (sw, sh) = SCAN_SIZE;
        // the hardware ISP's YUYV, turned and scaled on the GPU (as the camera app)
        let pipe = gst::parse::launch(&format!(
            "libcamerasrc camera-name=\"{}\" ! video/x-raw,format=YUY2,width=2336,height=1752 ! \
             glupload ! glcolorconvert ! glvideoflip video-direction=90r ! glcolorscale ! \
             video/x-raw(memory:GLMemory),format=RGBA,width={w},height={h} ! gldownload ! \
             video/x-raw,format=RGBA ! tee name=t ! queue max-size-buffers=1 leaky=downstream ! \
             appsink name=view emit-signals=true max-buffers=1 drop=true sync=false \
             t. ! videorate max-rate={SCAN_RATE} drop-only=true ! queue max-size-buffers=1 leaky=downstream ! \
             videoscale ! video/x-raw,width={sw},height={sh} ! videoconvert ! video/x-raw,format=GRAY8 ! \
             appsink name=qr emit-signals=true max-buffers=1 drop=true sync=false",
            rear_camera_id()
        ))
        .map_err(|e| e.message().to_string())?;
        let bin = pipe.clone().downcast::<gst::Bin>().map_err(|_| "not a bin".to_string())?;
        let feed = Arc::new(Feed::default());
        let sink = |n: &str| bin.by_name(n).and_then(|e| e.downcast::<gst_app::AppSink>().ok());
        let (Some(view), Some(qr)) = (sink("view"), sink("qr")) else { return Err("no appsink".into()) };
        let f = feed.clone();
        view.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |s| {
                    let sample = s.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    if let Some(map) = sample.buffer().and_then(|b| b.map_readable().ok()) {
                        *f.frame.lock().unwrap() = Some(map.as_slice().to_vec());
                    }
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );
        let f = feed.clone();
        let mut dec: Option<zbar::Scanner> = None;
        qr.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |s| {
                    let sample = s.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    if dec.is_none() {
                        dec = zbar::Scanner::new();
                    }
                    if let (Some(d), Some(map)) = (dec.as_mut(), sample.buffer().and_then(|b| b.map_readable().ok())) {
                        let codes = d.scan_gray(map.as_slice(), SCAN_SIZE.0, SCAN_SIZE.1);
                        f.codes.lock().unwrap().extend(codes);
                    }
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );
        let bus = pipe
            .bus()
            .unwrap()
            .add_watch_local(move |_, msg| {
                if let gst::MessageView::Error(e) = msg.view() {
                    on_error(e.error().message().to_string());
                }
                glib::ControlFlow::Continue
            })
            .map_err(|e| e.to_string())?;
        pipe.set_state(gst::State::Playing).map_err(|e| e.to_string())?;
        Ok(Scanner { pipe, feed, _bus: bus })
    }
}

impl Drop for Scanner {
    fn drop(&mut self) {
        let _ = self.pipe.set_state(gst::State::Null);
    }
}

struct Row {
    title: gtk::Label,
    state: gtk::Label,
    on: GlassButton,
}

pub struct Vpn {
    win: AppWindow,
    add_btn: Droplet,
    /// the tab's pages (the list, the scanner, naming), for Wi-Fi's tab stack
    pub stack: gtk::Stack,
    /// this tab shows: the header is its
    active: Rc<Cell<bool>>,
    list_box: gtk::Box,
    preview: gtk::Picture,
    scan_hint: gtk::Label,
    name_entry: gtk::Entry,
    name_hint: gtk::Label,
    scanner: RefCell<Option<Scanner>>,
    pending: RefCell<Option<String>>,
    busy: RefCell<HashSet<String>>,
    rows: RefCell<BTreeMap<String, Row>>,
    /// set from the app: a switch's "toggled" isn't the user's
    syncing: Cell<bool>,
    weak: RefCell<std::rc::Weak<Vpn>>,
}

impl Vpn {
    /// in Wi-Fi's window: `add_btn` is in its header (shown by this tab); `active` says when
    /// this tab shows
    pub fn new(win: &AppWindow, add_btn: Droplet, active: Rc<Cell<bool>>) -> Rc<Self> {
        let win = win.clone();
        add_btn.set_visible(false);
        let stack = gtk::Stack::new();
        stack.set_transition_type(gtk::StackTransitionType::Crossfade);
        stack.set_vexpand(true);
        let list_box = gtk::Box::new(gtk::Orientation::Vertical, 12);
        list_box.set_margin_bottom(18);
        stack.add_named(&frame::scroll(&list_box, water::ACCENT), Some("list"));

        let scan = gtk::Box::new(gtk::Orientation::Vertical, 12);
        let preview = gtk::Picture::new();
        preview.set_content_fit(gtk::ContentFit::Cover);
        preview.set_vexpand(true);
        let (fr, inner) = water::panel((8, 8, 8, 8), 0);
        fr.set_vexpand(true);
        inner.set_vexpand(true);
        inner.append(&preview);
        scan.append(&fr);
        let scan_hint = theme::label(SCAN_HINT, &["scan-hint"], 0.5);
        scan_hint.set_wrap(true);
        scan_hint.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        scan.append(&scan_hint);
        stack.add_named(&scan, Some("scan"));

        let (name, inner) = water::panel((16, 18, 16, 18), 12);
        inner.append(&theme::label("Found a tunnel. Name it:", &["titan-row"], 0.0));
        let name_entry = gtk::Entry::new();
        name_entry.add_css_class("vpn-name");
        name_entry.set_max_length(15);
        inner.append(&name_entry);
        let name_hint = theme::label(NAME_HINT, &["hint"], 0.0);
        name_hint.set_wrap(true);
        name_hint.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        inner.append(&name_hint);
        let save = GlassButton::new(Some("Save")).with_height(52).with_kind("suggested");
        save.set_halign(gtk::Align::End);
        inner.append(&save);
        let page = gtk::Box::new(gtk::Orientation::Vertical, 0);
        page.append(&name);
        stack.add_named(&page, Some("name"));

        let v = Rc::new(Vpn {
            win,
            add_btn,
            stack,
            active,
            list_box,
            preview,
            scan_hint,
            name_entry,
            name_hint,
            scanner: RefCell::new(None),
            pending: RefCell::new(None),
            busy: RefCell::new(HashSet::new()),
            rows: RefCell::new(BTreeMap::new()),
            syncing: Cell::new(false),
            weak: RefCell::new(std::rc::Weak::new()),
        });
        v.weak.replace(Rc::downgrade(&v));
        let w = Rc::downgrade(&v);
        v.add_btn.connect_clicked(move |_| {
            if let Some(v) = w.upgrade() {
                v.show_scan();
            }
        });
        let w = Rc::downgrade(&v);
        v.name_entry.connect_activate(move |_| {
            if let Some(v) = w.upgrade() {
                v.save_pending();
            }
        });
        let w = Rc::downgrade(&v);
        save.connect_clicked(move |_| {
            if let Some(v) = w.upgrade() {
                v.save_pending();
            }
        });
        v.rebuild();
        let w = Rc::downgrade(&v);
        glib::timeout_add_seconds_local(REFRESH_S, move || match w.upgrade() {
            Some(v) => {
                v.refresh();
                glib::ControlFlow::Continue
            }
            None => glib::ControlFlow::Break,
        });
        let w = Rc::downgrade(&v);
        v.win.connect_close_request(move |_| {
            if let Some(v) = w.upgrade() {
                v.stop_scan();
            }
            glib::Propagation::Proceed
        });
        v
    }

    fn me(&self) -> std::rc::Weak<Vpn> {
        self.weak.borrow().clone()
    }

    // ---- pages ----

    /// the tab shown: its title, button and subtitle
    pub fn activate(&self) {
        self.active.set(true);
        self.win.header().set_title("VPN");
        self.sub(" ");
        self.show_list();
        self.refresh();
    }

    /// another tab shown: the camera off, back to the list
    pub fn deactivate(&self) {
        self.active.set(false);
        self.stop_scan();
        self.pending.replace(None);
        self.stack.set_visible_child_name("list");
        self.add_btn.set_visible(false);
    }

    /// the header's subtitle, while this tab shows
    fn sub(&self, text: &str) {
        if self.active.get() {
            self.win.header().set_subtitle(Some(text));
        }
    }

    /// the header's back button and Esc: out of a page, or close
    pub fn back(&self) {
        if self.stack.visible_child_name().as_deref() == Some("list") {
            self.win.close();
        } else {
            self.stop_scan();
            self.pending.replace(None);
            self.show_list();
        }
    }

    fn show_list(&self) {
        self.stack.set_visible_child_name("list");
        self.add_btn.set_visible(self.active.get());
        self.rebuild();
    }

    fn show_scan(&self) {
        if !zbar::available() {
            self.sub("libzbar is missing");
            return;
        }
        self.stack.set_visible_child_name("scan");
        self.add_btn.set_visible(false);
        self.sub("Scan a QR code");
        self.scan_hint.set_text(SCAN_HINT);
        let w = self.me();
        match Scanner::new(move |msg| {
            if let Some(v) = w.upgrade() {
                v.on_camera_error(&msg);
            }
        }) {
            Ok(s) => {
                self.scanner.replace(Some(s));
                // the streaming threads' frames and codes, on the main thread
                let w = self.me();
                glib::timeout_add_local(Duration::from_millis(16), move || {
                    let Some(v) = w.upgrade() else { return glib::ControlFlow::Break };
                    v.take_feed()
                });
            }
            Err(e) => self.on_camera_error(&e),
        }
    }

    fn take_feed(&self) -> glib::ControlFlow {
        let (frame, codes) = {
            let s = self.scanner.borrow();
            let Some(s) = s.as_ref() else { return glib::ControlFlow::Break };
            (s.feed.frame.lock().unwrap().take(), std::mem::take(&mut *s.feed.codes.lock().unwrap()))
        };
        if let Some(data) = frame {
            let (w, h) = PREVIEW;
            let tex = gdk::MemoryTexture::new(w, h, gdk::MemoryFormat::R8g8b8a8, &glib::Bytes::from_owned(data), (w * 4) as usize);
            self.preview.set_paintable(Some(&tex));
        }
        for c in codes {
            self.on_code(&c);
            if self.scanner.borrow().is_none() {
                return glib::ControlFlow::Break;
            }
        }
        glib::ControlFlow::Continue
    }

    pub fn stop_scan(&self) {
        let s = self.scanner.take();
        drop(s);
    }

    fn on_camera_error(&self, msg: &str) {
        self.stop_scan();
        self.scan_hint.set_text("The camera did not start (is the Camera app open?)");
        eprintln!("titan-vpn: camera: {msg}");
    }

    fn on_code(&self, text: &str) {
        if self.scanner.borrow().is_none() {
            return;
        }
        if !valid_config(text) {
            self.scan_hint.set_text("That QR code is not a WireGuard tunnel");
            return;
        }
        self.stop_scan();
        self.pending.replace(Some(text.to_string()));
        self.name_entry.set_text(&free_name(&tunnels()));
        self.name_hint.set_text(NAME_HINT);
        self.stack.set_visible_child_name("name");
        self.sub("New tunnel");
        self.name_entry.grab_focus();
    }

    fn save_pending(&self) {
        let name = self.name_entry.text().trim().to_string();
        if !valid_name(&name) {
            self.name_hint.set_text("Use letters, digits and _=+.- (up to 15)");
            return;
        }
        if tunnels().contains(&name) {
            self.name_hint.set_text(&format!("There is a tunnel called {name} already"));
            return;
        }
        let Some(text) = self.pending.borrow().clone() else { return };
        if let Err(e) = save_config(&name, &text) {
            self.name_hint.set_text(&format!("Not saved: {}", strerror(&e)));
            return;
        }
        self.pending.replace(None);
        self.show_list();
    }

    // ---- the list ----

    fn rebuild(&self) {
        while let Some(c) = self.list_box.first_child() {
            self.list_box.remove(&c);
        }
        self.rows.borrow_mut().clear();
        let names = tunnels();
        if names.is_empty() {
            let (empty, inner) = water::panel((16, 18, 16, 18), 0);
            let l = theme::label(
                "No tunnels yet. Tap + and scan the QR code your WireGuard server or app shows.",
                &["titan-row"],
                0.0,
            );
            l.set_wrap(true);
            l.set_wrap_mode(gtk::pango::WrapMode::WordChar);
            inner.append(&l);
            self.list_box.append(&empty);
        }
        for name in names {
            let (p, inner) = water::panel((12, 18, 12, 18), 4);
            let top = gtk::Box::new(gtk::Orientation::Horizontal, 12);
            let texts = gtk::Box::new(gtk::Orientation::Vertical, 0);
            texts.set_hexpand(true);
            let title = theme::label(&name, &["tunnel-name"], 0.0);
            let state = theme::label("", &["tunnel-state"], 0.0);
            state.set_ellipsize(gtk::pango::EllipsizeMode::End);
            texts.append(&title);
            texts.append(&state);
            top.append(&texts);
            let on = GlassButton::new(Some("Off")).with_height(46).with_toggle(false);
            let (w, n) = (self.me(), name.clone());
            on.connect_toggled(move |_, active| {
                if let Some(v) = w.upgrade() {
                    if !v.syncing.get() {
                        v.switch(&n, active);
                    }
                }
            });
            top.append(&on);
            inner.append(&top);
            let enabled = systemctl(&["is-enabled", &unit(&name)])
                .is_some_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "enabled");
            let boot = WaterCheck::new("On at boot", "", enabled);
            let n = name.clone();
            boot.connect_toggled(move |_, active| {
                systemctl(&[if active { "enable" } else { "disable" }, &unit(&n)]);
            });
            let bottom = gtk::Box::new(gtk::Orientation::Horizontal, 12);
            boot.set_hexpand(true);
            bottom.append(&boot);
            let rm = GlassButton::new(None).with_icon(assets::icon("trash")).with_height(46);
            let (w, n) = (self.me(), name.clone());
            rm.connect_clicked(move |_| {
                if let Some(v) = w.upgrade() {
                    v.remove(&n);
                }
            });
            bottom.append(&rm);
            inner.append(&bottom);
            self.list_box.append(&p);
            self.rows.borrow_mut().insert(name, Row { title, state, on });
        }
        self.refresh();
    }

    fn refresh(&self) {
        let mut up = 0;
        let rows = self.rows.borrow();
        for (name, r) in rows.iter() {
            let st = status(name);
            let busy = self.busy.borrow().contains(name);
            match &st {
                _ if busy => r.state.set_text("switching…"),
                None => r.state.set_text("off"),
                Some(s) => {
                    up += 1;
                    r.state.set_text(&format!("{} · ↓ {} ↑ {}", human_ago(s.handshake), human_bytes(s.rx), human_bytes(s.tx)));
                }
            }
            let is_up = st.is_some();
            if is_up {
                r.title.add_css_class("tunnel-up");
            } else {
                r.title.remove_css_class("tunnel-up");
            }
            if r.on.is_active() != is_up && !busy {
                self.syncing.set(true);
                r.on.set_active(is_up);
                self.syncing.set(false);
            }
            r.on.set_label(Some(if is_up { "On" } else { "Off" }));
            r.on.set_kind(if is_up { "lit" } else { "" });
        }
        if self.stack.visible_child_name().as_deref() == Some("list") {
            let n = rows.len();
            let sub = if up > 0 {
                format!("{up} on")
            } else if n > 0 {
                format!("{n} tunnel{}", if n == 1 { "" } else { "s" })
            } else {
                String::new()
            };
            self.sub(&sub);
        }
    }

    fn switch(&self, name: &str, active: bool) {
        if self.busy.borrow().contains(name) {
            return;
        }
        self.busy.borrow_mut().insert(name.to_string());
        self.refresh();
        let verb = if active { "start" } else { "stop" };
        let done = {
            let (w, n) = (self.me(), name.to_string());
            move |ok: bool| {
                if !ok {
                    eprintln!("titan-vpn: {verb} {n} failed");
                }
                if let Some(v) = w.upgrade() {
                    v.busy.borrow_mut().remove(&n);
                    v.refresh();
                }
            }
        };
        match std::process::Command::new("systemctl")
            .args([verb, &unit(name)])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            Ok(child) => {
                glib::child_watch_add_local(glib::Pid(child.id() as i32), move |_, status| done(status == 0));
            }
            Err(_) => done(false),
        }
    }

    fn remove(&self, name: &str) {
        let (w, n) = (self.me(), name.to_string());
        self.win.confirm(&format!("Remove {name}?"), "Its keys are deleted from the phone.", "Remove", true, move || {
            let Some(v) = w.upgrade() else { return };
            systemctl(&["disable", "--now", &unit(&n)]);
            if let Err(e) = std::fs::remove_file(Path::new(CONF_DIR).join(format!("{n}.conf"))) {
                v.sub(&format!("Not removed: {}", strerror(&e)));
            }
            v.rebuild();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configs_and_status() {
        let good = "[Interface]\nPrivateKey = x\nAddress = 10.0.0.2/32\n\n[Peer]\nPublicKey = y # c\nEndpoint = e:1\n";
        assert!(valid_config(good));
        assert!(!valid_config("[Interface]\nAddress = a\n[Peer]\nPublicKey = y\n"));
        assert!(!valid_config("[Interface]\nPrivateKey = x\n[Peer]\nEndpoint = e\n"));
        assert!(!valid_config("hello"));
        assert!(valid_name("wg0") && valid_name("home_net.1") && !valid_name("") && !valid_name("a b"));
        assert!(!valid_name("sixteen_chars_xx"));
        assert_eq!(free_name(&["wg0".into(), "wg1".into()]), "wg2");
        let dump = "PRIV\tPUB\t51820\toff\nK1\t(none)\th:1\t0.0.0.0/0\t990\t2048\t5000000\t25\nK2\t(none)\th:2\t::/0\t0\t1\t2\toff\n";
        assert_eq!(parse_dump(dump, 1000), Status { handshake: Some(10), rx: 2049, tx: 5000002 });
        assert_eq!(human_bytes(512), "512 B");
        assert_eq!(human_bytes(2049), "2.0 KB");
        assert_eq!(human_bytes(5000002), "4.8 MB");
        assert_eq!(human_ago(Some(3700)), "handshake 1 h ago");
        assert_eq!(human_ago(Some(125)), "handshake 2 min ago");
    }
}
