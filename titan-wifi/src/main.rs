//! titan-wifi-gui: touch-friendly Wi-Fi setup for the Titan Pocket, on titan-ui (the Rust port of
//! the Python titan-wifi-gui in the overlay).
//!
//! Talks to wpa_supplicant (wpa_supplicant@wlan0.service) over its control socket, the same
//! protocol wpa_cli uses. Networks joined here are saved with SAVE_CONFIG to
//! /etc/wpa_supplicant/wpa_supplicant-wlan0.conf, so they reconnect at boot; systemd-networkd
//! does DHCP.
//!
//! WPA2 passphrases are stored only as the derived 256-bit PSK (what wpa_passphrase prints),
//! never in plain text. WPA3-only (SAE) networks need the passphrase itself, so for those it is
//! stored as sae_password.
//!
//! A second tab, VPN (vpn.rs: once its own app, titan-vpn), lists the WireGuard tunnels; run as
//! titan-vpn (a link to this) the app opens on it.

mod vpn;
mod zbar;

use gtk::prelude::*;
use gtk::{gio, glib, pango};
use std::{
    cell::{Cell, RefCell},
    os::{fd::AsRawFd, unix::net::UnixDatagram},
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};
use titan_ui::{
    app, assets,
    check::WaterCheck,
    frame::{self, AppWindow},
    glass::GlassButton,
    nav::NavSlider,
    theme, water,
};

const WIFI_ICON: &str = "M2 9a15 15 0 0 1 20 0M5 12.5a10 10 0 0 1 14 0M8.5 16a5 5 0 0 1 7 0M12 19.5v.01";
const VPN_ICON: &str = "M12 3l7 2.8v5.4c0 4.6-3 8-7 9.8c-4-1.8-7-5.2-7-9.8V5.8zM12 10v4";
const TABS: [(&str, &str); 2] = [("Wi-Fi", WIFI_ICON), ("VPN", VPN_ICON)];
/// the name the tunnels app had: the app opens on its tab
const VPN_NAME: &str = "titan-vpn";

const CTRL_DIR: &str = "/run/wpa_supplicant";
const CONNECT_TIMEOUT_S: u32 = 30;
const NET_STATE: &str = "/var/lib/titan-net/state.json";

const CSS: &str = "
.ssid { font-size: 24px; }
.detail { font-size: 17px; color: rgba(255, 255, 255, 0.78); }
.bars { font-size: 24px; font-family: monospace; }
entry { min-height: 58px; font-size: 24px; }
list row { min-height: 80px; padding: 0 16px; }
.message { font-size: 21px; }
.error { color: #FF6B7A; }
.field { font-size: 19px; color: rgba(255, 255, 255, 0.78); }
";

fn iface() -> String {
    std::env::var("TITAN_WIFI_IFACE").unwrap_or_else(|_| "wlan0".into())
}

fn conf() -> String {
    format!("/etc/wpa_supplicant/wpa_supplicant-{}.conf", iface())
}

/// an OS error as Python words it ("[Errno 2] No such file or directory")
fn pyerr(e: &std::io::Error) -> String {
    let s = e.to_string();
    match e.raw_os_error() {
        Some(n) => format!("[Errno {n}] {}", s.split(" (os error").next().unwrap_or(&s)),
        None => s,
    }
}

/// Wi-Fi as titan-net has it: on, unless switched off or in airplane mode
fn net_wifi_on() -> bool {
    let Some(v) = std::fs::read(NET_STATE).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()) else {
        return true;
    };
    let truthy = |k: &str, d: bool| v.get(k).map_or(d, |x| x.as_bool().unwrap_or(!x.is_null()));
    truthy("wifi", true) && !truthy("airplane", false)
}

/// one wpa_supplicant control connection (request/reply or events)
struct WpaCtrl {
    sock: UnixDatagram,
    local: PathBuf,
}

thread_local! {
    static COUNT: Cell<u32> = const { Cell::new(0) };
}

impl WpaCtrl {
    fn new(iface: &str) -> Result<Self, String> {
        let n = COUNT.with(|c| {
            c.set(c.get() + 1);
            c.get()
        });
        let local = PathBuf::from(format!("/tmp/titan-wifi-gui-{}-{n}", std::process::id()));
        let _ = std::fs::remove_file(&local);
        let sock = UnixDatagram::bind(&local).map_err(|e| pyerr(&e))?;
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&local, std::fs::Permissions::from_mode(0o600));
        let c = WpaCtrl { sock, local };
        if let Err(e) = c.sock.connect(Path::new(CTRL_DIR).join(iface)) {
            return Err(format!("wpa_supplicant is not running for {iface} ({})", pyerr(&e)));
        }
        Ok(c)
    }

    fn request_t(&self, cmd: &str, timeout: f64) -> Result<String, String> {
        let _ = self.sock.set_read_timeout(Some(Duration::from_secs_f64(timeout)));
        self.sock.send(cmd.as_bytes()).map_err(|e| pyerr(&e))?;
        let mut buf = vec![0u8; 16384];
        loop {
            let n = self.sock.recv(&mut buf).map_err(|e| if e.kind() == std::io::ErrorKind::WouldBlock { "timed out".into() } else { pyerr(&e) })?;
            let reply = String::from_utf8_lossy(&buf[..n]).into_owned();
            if !reply.starts_with('<') {
                return Ok(reply); // unsolicited events skipped
            }
        }
    }

    fn request(&self, cmd: &str) -> Result<String, String> {
        self.request_t(cmd, 5.0)
    }

    fn ok(&self, cmd: &str) -> Result<(), String> {
        let reply = self.request(cmd)?;
        let reply = reply.trim();
        if reply != "OK" {
            return Err(format!("{}: {reply}", cmd.split_whitespace().next().unwrap_or("")));
        }
        Ok(())
    }
}

impl Drop for WpaCtrl {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.local);
    }
}

/// wpa_supplicant prints SSIDs with printf-style escapes (\xNN, \\, \")
fn unescape_ssid(s: &str) -> Vec<u8> {
    let b: Vec<char> = s.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c == '\\' && i + 1 < b.len() {
            let n = b[i + 1];
            if n == 'x' && i + 3 < b.len() {
                let hex: String = b[i + 2..i + 4].iter().collect();
                if let Ok(v) = u8::from_str_radix(&hex, 16) {
                    out.push(v);
                    i += 4;
                    continue;
                }
            }
            match n {
                'n' => out.push(b'\n'),
                'r' => out.push(b'\r'),
                't' => out.push(b'\t'),
                'e' => out.push(0x1b),
                _ => out.extend(n.to_string().as_bytes()),
            }
            i += 2;
            continue;
        }
        out.extend(c.to_string().as_bytes());
        i += 1;
    }
    out
}

fn ssid_text(raw: &[u8]) -> String {
    String::from_utf8_lossy(raw).into_owned()
}

fn parse_kv(reply: &str) -> Vec<(String, String)> {
    reply.lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

fn kv<'a>(m: &'a [(String, String)], k: &str) -> Option<&'a str> {
    m.iter().rev().find(|(a, _)| a == k).map(|(_, v)| v.as_str())
}

/// the saved config holds network keys (wpa_supplicant@.service also runs with UMask=0077;
/// this covers other setups)
fn keep_private() {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(conf(), std::fs::Permissions::from_mode(0o600));
}

fn bars(dbm: i64) -> String {
    let level = if dbm >= -55 {
        4
    } else if dbm >= -66 {
        3
    } else if dbm >= -77 {
        2
    } else if dbm >= -88 {
        1
    } else {
        0
    };
    let s: String = "▂▄▆█".chars().take(level).collect();
    s + &"·".repeat(4 - level)
}

fn security(flags: &str) -> &'static str {
    if flags.contains("SAE") && !flags.contains("PSK") {
        return "WPA3";
    }
    if flags.contains("PSK") {
        return if flags.contains("WPA2") || flags.contains("RSN") { "WPA2" } else { "WPA" };
    }
    if flags.contains("EAP") {
        return "Enterprise";
    }
    if flags.contains("WEP") {
        return "WEP";
    }
    "Open"
}

/// the WPA2 PSK of a passphrase (wpa_passphrase's), as hex
fn psk(pass: &str, ssid: &[u8]) -> String {
    let mut out = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<sha1::Sha1>(pass.as_bytes(), ssid, 4096, &mut out);
    hex(&out)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// a network in the list: from a scan, or saved and not in range (dbm None)
#[derive(Clone, Debug)]
struct Net {
    ssid: Vec<u8>,
    freq: i64,
    dbm: Option<i64>,
    flags: String,
}

/// raw ssid -> (id, flags), in wpa_supplicant's order
fn parse_saved(reply: &str) -> Vec<(Vec<u8>, (String, String))> {
    let mut nets: Vec<(Vec<u8>, (String, String))> = Vec::new();
    for line in reply.lines().skip(1) {
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() >= 2 {
            let raw = unescape_ssid(f[1]);
            let v = (f[0].to_string(), f.get(3).unwrap_or(&"").to_string());
            match nets.iter_mut().find(|(s, _)| *s == raw) {
                Some(n) => n.1 = v,
                None => nets.push((raw, v)),
            }
        }
    }
    nets
}

/// the strongest of each name, strongest first (hidden networks left out)
fn parse_scan(reply: &str) -> Vec<Net> {
    let mut best: Vec<Net> = Vec::new();
    for line in reply.lines().skip(1) {
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 5 || f[4].is_empty() {
            continue;
        }
        let (Ok(freq), Ok(dbm)) = (f[1].parse::<i64>(), f[2].parse::<i64>()) else { continue };
        let e = Net { ssid: unescape_ssid(f[4]), freq, dbm: Some(dbm), flags: f[3].to_string() };
        match best.iter_mut().find(|b| b.ssid == e.ssid) {
            Some(b) if e.dbm > b.dbm => *b = e,
            Some(_) => {}
            None => best.push(e),
        }
    }
    best.sort_by_key(|e| -e.dbm.unwrap_or(0));
    best
}

struct Pending {
    nid: String,
    timer: Option<glib::SourceId>,
}

struct Wifi {
    win: AppWindow,
    scan_button: GlassButton,
    stack: gtk::Stack,
    wifi_switch: WaterCheck,
    listbox: gtk::ListBox,
    rows: RefCell<Vec<Net>>,
    join_hint: gtk::Label,
    entry: gtk::Entry,
    show_pw: WaterCheck,
    join_msg: gtk::Label,
    join_button: GlassButton,
    saved_msg: gtk::Label,
    saved_connect: GlassButton,
    ctrl: RefCell<Option<WpaCtrl>>,
    events: RefCell<Option<WpaCtrl>>,
    event_watch: RefCell<Option<glib::SourceId>>,
    pending: RefCell<Option<Pending>>,
    selected: RefCell<Option<Net>>,
    saved_id: RefCell<String>,
    current: RefCell<Option<Vec<u8>>>,
    ticks: Cell<u32>,
    status_text: RefCell<String>,
    wifi_busy: Cell<bool>,
    wifi_on: Cell<bool>,
    /// the Wi-Fi tab shows: the header is its
    active: Rc<Cell<bool>>,
    nav: NavSlider,
    vpn: Rc<vpn::Vpn>,
    weak: RefCell<std::rc::Weak<Wifi>>,
}

macro_rules! weak_cb {
    ($s:expr, |$v:ident $(, $a:tt)*| $body:expr) => {{
        let w = $s.me();
        move |$($a),*| {
            if let Some($v) = w.upgrade() {
                $body;
            }
        }
    }};
}

impl Wifi {
    fn new(app: &gtk::Application, start_tab: usize) -> Rc<Self> {
        let scan_button = GlassButton::new(Some("Scan")).with_icon(assets::icon("refresh")).with_height(46).with_text_size(17);
        // one header for the three pages; on the list the connection state is its subtitle
        let win = AppWindow::new(app, "Wi-Fi", Some(" "), None);
        win.header().add_action(&scan_button);
        theme::add_css(&gtk::prelude::WidgetExt::display(&win), CSS);
        let stack = gtk::Stack::new();
        stack.set_transition_type(gtk::StackTransitionType::SlideLeftRight);
        stack.set_vexpand(true);

        // the list
        let page = gtk::Box::new(gtk::Orientation::Vertical, 0);
        page.set_margin_bottom(16);
        let (p, inner) = water::panel((4, 8, 4, 8), 0);
        let wifi_switch = WaterCheck::new("Wi-Fi", "off stays off across restarts", false);
        inner.append(&wifi_switch);
        page.append(&p);
        let (p, inner) = water::panel((4, 0, 4, 0), 0);
        let listbox = gtk::ListBox::new();
        listbox.set_selection_mode(gtk::SelectionMode::None);
        listbox.set_activate_on_single_click(true);
        inner.append(&listbox);
        page.append(&p);
        stack.add_named(&frame::scroll(&page, water::ACCENT), Some("list"));

        // joining
        let bx = gtk::Box::new(gtk::Orientation::Vertical, 12);
        bx.set_margin_bottom(16);
        let (p, inner) = water::panel((14, 18, 10, 18), 10);
        let join_hint = theme::label("Passphrase", &["field"], 0.0);
        inner.append(&join_hint);
        let entry = gtk::Entry::new();
        entry.set_visibility(false);
        entry.set_activates_default(true);
        entry.set_input_purpose(gtk::InputPurpose::Password);
        inner.append(&entry);
        let show_pw = WaterCheck::new("Show passphrase", "", false);
        inner.append(&show_pw);
        bx.append(&p);
        let join_msg = theme::label("", &["message"], 0.0);
        join_msg.set_wrap(true);
        join_msg.set_wrap_mode(pango::WrapMode::WordChar);
        bx.append(&join_msg);
        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer.set_vexpand(true);
        bx.append(&spacer);
        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 14);
        buttons.set_homogeneous(true);
        let cancel = GlassButton::new(Some("Cancel")).with_height(62).with_text_size(20);
        let join_button = GlassButton::new(Some("Connect"))
            .with_icon(assets::icon("wifi"))
            .with_height(62)
            .with_text_size(20)
            .with_kind("suggested");
        buttons.append(&cancel);
        buttons.append(&join_button);
        bx.append(&buttons);
        stack.add_named(&bx, Some("join"));

        // a saved network
        let bx = gtk::Box::new(gtk::Orientation::Vertical, 14);
        let (p, inner) = water::panel((14, 18, 14, 18), 0);
        let saved_msg = theme::label("", &["message"], 0.0);
        saved_msg.set_wrap(true);
        saved_msg.set_wrap_mode(pango::WrapMode::WordChar);
        inner.append(&saved_msg);
        bx.append(&p);
        let saved_connect = GlassButton::new(Some("Connect"))
            .with_icon(assets::icon("wifi"))
            .with_height(62)
            .with_text_size(20)
            .with_kind("suggested");
        bx.append(&saved_connect);
        let forget = GlassButton::new(Some("Forget this network"))
            .with_icon(assets::icon("trash"))
            .with_height(62)
            .with_text_size(20)
            .with_kind("destructive");
        bx.append(&forget);
        stack.add_named(&bx, Some("saved"));

        // the tabs: these pages, and the VPN tab's (its + button beside Scan in the header)
        theme::add_css(&gtk::prelude::WidgetExt::display(&win), vpn::CSS);
        let nav = NavSlider::new(&TABS, start_tab);
        let tabs = gtk::Stack::new();
        tabs.set_transition_type(gtk::StackTransitionType::Crossfade);
        tabs.set_vexpand(true);
        tabs.add_named(&stack, Some(TABS[0].0));
        let add_btn = frame::round_button("plus", 46.0, Some("Add a tunnel from a QR code"));
        win.header().add_action(&add_btn);
        let vpn_active = Rc::new(Cell::new(false));
        let vpn = vpn::Vpn::new(&win, add_btn, vpn_active);
        tabs.add_named(&vpn.stack, Some(TABS[1].0));
        win.body().append(&nav);
        win.body().append(&tabs);

        let wf = Rc::new(Wifi {
            win,
            scan_button,
            stack,
            wifi_switch,
            listbox,
            rows: RefCell::new(Vec::new()),
            join_hint,
            entry,
            show_pw,
            join_msg,
            join_button,
            saved_msg,
            saved_connect,
            ctrl: RefCell::new(None),
            events: RefCell::new(None),
            event_watch: RefCell::new(None),
            pending: RefCell::new(None),
            selected: RefCell::new(None),
            saved_id: RefCell::new(String::new()),
            current: RefCell::new(None),
            ticks: Cell::new(0),
            status_text: RefCell::new(String::new()),
            wifi_busy: Cell::new(false),
            wifi_on: Cell::new(true),
            active: Rc::new(Cell::new(true)),
            nav,
            vpn,
            weak: RefCell::new(std::rc::Weak::new()),
        });
        wf.weak.replace(Rc::downgrade(&wf));
        wf.scan_button.connect_clicked(weak_cb!(wf, |s, _| s.start_scan()));
        wf.win.header().set_on_back(weak_cb!(wf, |s| if s.active.get() { s.go_back() } else { s.vpn.back() }));
        let tabs_c = tabs.clone();
        wf.nav.connect_changed(weak_cb!(wf, |s, _, i| s.show_tab(&tabs_c, i)));
        wf.wifi_switch.connect_toggled(weak_cb!(wf, |s, _, on| s.set_wifi(on)));
        wf.listbox.connect_row_activated(weak_cb!(wf, |s, _, row| s.on_row(row.index())));
        let e = wf.entry.clone();
        wf.show_pw.connect_toggled(move |_, on| e.set_visibility(on));
        wf.entry.connect_activate(weak_cb!(wf, |s, _| s.do_join()));
        cancel.connect_clicked(weak_cb!(wf, |s, _| s.cancel_join()));
        wf.join_button.connect_clicked(weak_cb!(wf, |s, _| s.do_join()));
        wf.saved_connect.connect_clicked(weak_cb!(wf, |s, _| s.connect_saved()));
        forget.connect_clicked(weak_cb!(wf, |s, _| s.forget_saved()));
        let w = wf.me();
        wf.win.connect_close_request(move |_| {
            if let Some(s) = w.upgrade() {
                s.on_quit();
            }
            glib::Propagation::Proceed
        });

        wf.wifi_on.set(net_wifi_on());
        wf.wifi_switch.set_active(wf.wifi_on.get());
        let w = wf.me();
        glib::timeout_add_seconds_local(5, move || match w.upgrade() {
            Some(s) => {
                s.periodic();
                glib::ControlFlow::Continue
            }
            None => glib::ControlFlow::Break,
        });
        if !wf.wifi_on.get() {
            wf.show_off();
        } else if wf.connect_wpa() {
            wf.refresh_status();
            wf.start_scan();
        }
        if start_tab == 1 {
            wf.show_tab(&tabs, 1);
        }
        wf
    }

    /// a tab shown: its pages, header and buttons
    fn show_tab(&self, tabs: &gtk::Stack, i: usize) {
        tabs.set_visible_child_name(TABS[i].0);
        if i == 1 {
            self.active.set(false);
            self.scan_button.set_visible(false);
            self.vpn.activate();
        } else {
            self.vpn.deactivate();
            self.active.set(true);
            let p = self.page();
            self.show_page(&p, "", "");
        }
    }

    fn me(&self) -> std::rc::Weak<Wifi> {
        self.weak.borrow().clone()
    }

    fn connect_wpa(&self) -> bool {
        let r = (|| {
            let ctrl = WpaCtrl::new(&iface())?;
            let events = WpaCtrl::new(&iface())?;
            events.ok("ATTACH")?;
            Ok::<_, String>((ctrl, events))
        })();
        match r {
            Ok((ctrl, events)) => {
                let fd = events.sock.as_raw_fd();
                self.ctrl.replace(Some(ctrl));
                self.events.replace(Some(events));
                let w = self.me();
                let id = glib::source::unix_fd_add_local(fd, glib::IOCondition::IN, move |_, _| {
                    if let Some(s) = w.upgrade() {
                        s.on_event();
                    }
                    glib::ControlFlow::Continue
                });
                self.event_watch.replace(Some(id));
                true
            }
            Err(e) => {
                self.ctrl.replace(None);
                self.events.replace(None);
                self.flash_status(&e);
                false
            }
        }
    }

    fn disconnect_wpa(&self) {
        if let Some(id) = self.event_watch.take() {
            id.remove();
        }
        self.ctrl.replace(None);
        self.events.replace(None);
    }

    fn request(&self, cmd: &str) -> Result<String, String> {
        match self.ctrl.borrow().as_ref() {
            Some(c) => c.request(cmd),
            None => Err("wpa_supplicant is not connected".into()),
        }
    }

    fn ok(&self, cmd: &str) -> Result<(), String> {
        match self.ctrl.borrow().as_ref() {
            Some(c) => c.ok(cmd),
            None => Err("wpa_supplicant is not connected".into()),
        }
    }

    fn show_off(&self) {
        self.disconnect_wpa();
        self.scan_button.set_sensitive(false);
        while let Some(r) = self.listbox.first_child() {
            self.listbox.remove(&r);
        }
        self.flash_status("Wi-Fi is off");
    }

    /// titan-net keeps this across boots, and airplane mode holds it off
    fn set_wifi(&self, on: bool) {
        self.wifi_on.set(on);
        self.wifi_busy.set(true);
        let w = self.me();
        let argv = ["titan-net", "wifi", if on { "on" } else { "off" }].map(std::ffi::OsStr::new);
        match gio::Subprocess::newv(&argv, gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_MERGE) {
            Ok(p) => {
                let pp = p.clone();
                p.communicate_utf8_async(None, None::<&gio::Cancellable>, move |r| {
                    let out = r.ok().and_then(|(o, _)| o).map(|o| o.trim().to_string()).unwrap_or_default();
                    let rc = if pp.has_exited() { pp.exit_status() } else { 1 };
                    if let Some(s) = w.upgrade() {
                        s.wifi_changed(on, rc, &out);
                    }
                });
            }
            Err(e) => {
                let msg = e.message().to_string();
                glib::idle_add_local_once(move || {
                    if let Some(s) = w.upgrade() {
                        s.wifi_changed(on, 127, &msg);
                    }
                });
            }
        }
        if on {
            self.flash_status("Turning Wi-Fi on…");
        } else {
            self.show_off();
        }
    }

    fn wifi_changed(&self, on: bool, rc: i32, out: &str) {
        self.wifi_busy.set(false);
        if rc != 0 {
            self.flash_status(&format!("titan-net: {}", if out.is_empty() { "failed" } else { out }));
        } else if on && net_wifi_on() {
            self.scan_button.set_sensitive(true);
        } else if on {
            self.wifi_switch.set_active(false);
            self.wifi_on.set(false);
            self.flash_status("Airplane mode is on");
        }
    }

    // ---- pages

    fn page(&self) -> String {
        self.stack.visible_child_name().map(|s| s.to_string()).unwrap_or_default()
    }

    fn show_page(&self, name: &str, title: &str, subtitle: &str) {
        self.stack.set_visible_child_name(name);
        self.scan_button.set_visible(name == "list" && self.active.get());
        if !self.active.get() {
            return;
        }
        if name == "list" {
            self.win.header().set_title("Wi-Fi");
            self.win.header().set_subtitle(Some(&self.status_text.borrow()));
        } else {
            self.win.header().set_title(title);
            self.win.header().set_subtitle(Some(subtitle));
        }
    }

    /// the header's back button and Esc: out of a page, or close
    fn go_back(&self) {
        match self.page().as_str() {
            "join" => self.cancel_join(),
            "saved" => self.show_page("list", "", ""),
            _ => self.win.close(),
        }
    }

    // ---- wpa_supplicant state

    fn saved_networks(&self) -> Vec<(Vec<u8>, (String, String))> {
        self.request("LIST_NETWORKS").map(|r| parse_saved(&r)).unwrap_or_default()
    }

    fn refresh_status(&self) {
        let st = match self.request("STATUS") {
            Ok(r) => parse_kv(&r),
            Err(_) => {
                // it stopped: periodic reconnects
                self.disconnect_wpa();
                return;
            }
        };
        let state = kv(&st, "wpa_state").unwrap_or("?");
        let text = if state == "COMPLETED" {
            let mut t = format!("Connected to {}", ssid_text(&unescape_ssid(kv(&st, "ssid").unwrap_or(""))));
            match kv(&st, "ip_address") {
                Some(ip) if !ip.is_empty() => t += &format!("  ·  {ip}"),
                _ => t += "  ·  getting address…",
            }
            t
        } else if ["SCANNING", "ASSOCIATING", "ASSOCIATED", "4WAY_HANDSHAKE", "GROUP_HANDSHAKE"].contains(&state) {
            if self.pending.borrow().is_some() { "Connecting…" } else { "Searching…" }.to_string()
        } else {
            "Not connected".to_string()
        };
        self.flash_status(&text);
        self.current.replace(if state == "COMPLETED" { kv(&st, "ssid").map(unescape_ssid) } else { None });
    }

    fn start_scan(&self) {
        if self.ctrl.borrow().is_none() {
            return;
        }
        if let Ok(reply) = self.request("SCAN") {
            let r = reply.trim();
            if r == "OK" || r == "FAIL-BUSY" {
                self.scan_button.set_label(Some("Scanning…"));
                self.scan_button.set_sensitive(false);
                // a fallback if no event comes
                let w = self.me();
                glib::timeout_add_seconds_local_once(10, move || {
                    if let Some(s) = w.upgrade() {
                        s.scan_done();
                    }
                });
            }
        }
        if self.listbox.first_child().is_none() {
            self.fill_list();
        }
    }

    fn scan_done(&self) {
        self.scan_button.set_label(Some("Scan"));
        self.scan_button.set_sensitive(true);
        self.fill_list();
    }

    fn periodic(&self) {
        if self.wifi_busy.get() {
            return; // titan-net is still at it
        }
        // follow titan-net (airplane mode, or Wi-Fi switched elsewhere)
        let on = net_wifi_on();
        if on != self.wifi_on.get() {
            self.wifi_on.set(on);
            self.wifi_switch.set_active(on);
            if !on {
                self.show_off();
            }
        }
        if !self.wifi_on.get() {
            return;
        }
        if self.ctrl.borrow().is_none() {
            if !self.connect_wpa() {
                return;
            }
            self.scan_button.set_sensitive(true);
            self.start_scan();
        }
        // status every 5 s; the list is only rebuilt after a scan (every 30 s while it is
        // shown), so it does not jump under a finger
        self.refresh_status();
        self.ticks.set(self.ticks.get() + 1);
        if self.ticks.get() % 6 == 0 && self.page() == "list" && self.pending.borrow().is_none() {
            self.start_scan();
        }
    }

    // ---- list

    fn fill_list(&self) {
        while let Some(r) = self.listbox.first_child() {
            self.listbox.remove(&r);
        }
        let saved = self.saved_networks();
        self.refresh_status();
        let mut nets = self.request("SCAN_RESULTS").map(|r| parse_scan(&r)).unwrap_or_default();
        for (raw, _) in &saved {
            if !nets.iter().any(|n| &n.ssid == raw) {
                // saved but not in range
                nets.push(Net { ssid: raw.clone(), freq: 0, dbm: None, flags: String::new() });
            }
        }
        for n in &nets {
            self.listbox.append(&self.make_row(n, &saved));
        }
        self.rows.replace(nets);
    }

    fn make_row(&self, e: &Net, saved: &[(Vec<u8>, (String, String))]) -> gtk::ListBoxRow {
        let row = gtk::ListBoxRow::new();
        let hb = gtk::Box::new(gtk::Orientation::Horizontal, 14);
        hb.append(&theme::label(&e.dbm.map_or("    ".into(), bars), &["bars"], 0.0));
        let vb = gtk::Box::new(gtk::Orientation::Vertical, 0);
        vb.set_valign(gtk::Align::Center);
        vb.set_hexpand(true);
        let name = theme::label(&ssid_text(&e.ssid), &["ssid"], 0.0);
        name.set_ellipsize(pango::EllipsizeMode::End);
        vb.append(&name);
        let mut details: Vec<&str> = Vec::new();
        if self.current.borrow().as_ref() == Some(&e.ssid) {
            details.push("Connected");
        } else if saved.iter().any(|(s, _)| *s == e.ssid) {
            details.push("Saved");
        }
        match e.dbm {
            None => details.push("not in range"),
            Some(_) => {
                details.push(if e.freq >= 4900 { "5 GHz" } else { "2.4 GHz" });
                details.push(security(&e.flags));
            }
        }
        vb.append(&theme::label(&details.join("  ·  "), &["detail"], 0.0));
        hb.append(&vb);
        row.set_child(Some(&hb));
        row
    }

    fn on_row(&self, i: i32) {
        let Some(e) = self.rows.borrow().get(i as usize).cloned() else { return };
        let saved = self.saved_networks();
        if let Some((_, (id, _))) = saved.iter().find(|(s, _)| *s == e.ssid) {
            let current = self.current.borrow().as_ref() == Some(&e.ssid);
            self.saved_id.replace(id.clone());
            self.saved_msg.set_text(if current { "Connected." } else { "Saved network; joins automatically when in range." });
            self.saved_connect.set_visible(!current && e.dbm.is_some());
            self.show_page("saved", &ssid_text(&e.ssid), "Saved network");
            self.selected.replace(Some(e));
            return;
        }
        let sec = security(&e.flags);
        if sec == "Enterprise" || sec == "WEP" {
            self.flash_status(&format!("{sec} networks are not supported here"));
            return;
        }
        let title = ssid_text(&e.ssid);
        self.selected.replace(Some(e));
        self.entry.set_text("");
        self.show_pw.set_active(false);
        self.entry.set_visibility(false);
        self.set_join_message("", false);
        let open = sec == "Open";
        self.join_hint.set_visible(!open);
        self.entry.set_visible(!open);
        self.show_pw.set_visible(!open);
        self.join_button.set_sensitive(true);
        self.show_page("join", &title, "Join network");
        if !open {
            self.entry.grab_focus();
        }
    }

    fn flash_status(&self, text: &str) {
        self.status_text.replace(text.to_string());
        if self.page() == "list" && self.active.get() {
            self.win.header().set_subtitle(Some(text));
        }
    }

    fn set_join_message(&self, text: &str, error: bool) {
        self.join_msg.set_text(text);
        if error {
            self.join_msg.add_css_class("error");
        } else {
            self.join_msg.remove_css_class("error");
        }
    }

    // ---- joining

    fn do_join(&self) {
        let Some(e) = self.selected.borrow().clone() else { return };
        let sec = security(&e.flags);
        let pw = self.entry.text().to_string();
        if sec != "Open" && !(8..=63).contains(&pw.len()) {
            self.set_join_message("A passphrase has 8 to 63 characters.", true);
            return;
        }
        let r = (|| {
            let nid = self.request("ADD_NETWORK")?.trim().to_string();
            if nid.is_empty() || !nid.bytes().all(|b| b.is_ascii_digit()) {
                return Err(format!("ADD_NETWORK: {nid}"));
            }
            self.ok(&format!("SET_NETWORK {nid} ssid {}", hex(&e.ssid)))?;
            match sec {
                "Open" => self.ok(&format!("SET_NETWORK {nid} key_mgmt NONE"))?,
                "WPA3" => {
                    self.ok(&format!("SET_NETWORK {nid} key_mgmt SAE"))?;
                    self.ok(&format!("SET_NETWORK {nid} ieee80211w 2"))?;
                    self.ok(&format!("SET_NETWORK {nid} sae_password \"{}\"", pw.replace('"', "\\\"")))?;
                }
                _ => self.ok(&format!("SET_NETWORK {nid} psk {}", psk(&pw, &e.ssid)))?,
            }
            self.ok(&format!("SELECT_NETWORK {nid}"))?;
            Ok(nid)
        })();
        let nid = match r {
            Ok(n) => n,
            Err(err) => {
                self.set_join_message(&err, true);
                return;
            }
        };
        self.entry.set_text("");
        self.join_button.set_sensitive(false);
        self.set_join_message("Connecting…", false);
        let w = self.me();
        let timer = glib::timeout_add_seconds_local_once(CONNECT_TIMEOUT_S, move || {
            if let Some(s) = w.upgrade() {
                if let Some(p) = s.pending.borrow_mut().as_mut() {
                    p.timer = None; // this one: it's ending by itself
                }
                if s.pending.borrow().is_some() {
                    s.finish_join(false, &format!("No connection after {CONNECT_TIMEOUT_S} s."));
                }
            }
        });
        self.pending.replace(Some(Pending { nid, timer: Some(timer) }));
    }

    fn finish_join(&self, ok: bool, message: &str) {
        let Some(p) = self.pending.take() else { return };
        if let Some(t) = p.timer {
            t.remove();
        }
        if !ok {
            let _ = self.request(&format!("REMOVE_NETWORK {}", p.nid));
        }
        // SELECT_NETWORK disabled the other saved networks; re-enable them
        let _ = self.request("ENABLE_NETWORK all");
        if self.request("SAVE_CONFIG").is_ok() {
            keep_private();
        }
        if ok {
            self.show_page("list", "", "");
            self.fill_list();
        } else {
            self.join_button.set_sensitive(true);
            self.set_join_message(message, true);
        }
    }

    fn cancel_join(&self) {
        if self.pending.borrow().is_some() {
            self.finish_join(false, "");
        }
        self.show_page("list", "", "");
    }

    // ---- saved networks

    fn connect_saved(&self) {
        let id = self.saved_id.borrow().clone();
        if let Err(err) = self.ok(&format!("SELECT_NETWORK {id}")).and_then(|_| self.request("ENABLE_NETWORK all").map(|_| ())) {
            self.saved_msg.set_text(&err);
            return;
        }
        self.show_page("list", "", "");
    }

    fn forget_saved(&self) {
        let id = self.saved_id.borrow().clone();
        if let Err(err) = self.ok(&format!("REMOVE_NETWORK {id}")).and_then(|_| self.ok("SAVE_CONFIG")) {
            self.saved_msg.set_text(&err);
            return;
        }
        keep_private();
        self.show_page("list", "", "");
        self.fill_list();
    }

    // ---- events

    fn on_event(&self) {
        let msg = {
            let ev = self.events.borrow();
            let Some(ev) = ev.as_ref() else { return };
            let mut buf = vec![0u8; 4096];
            match ev.sock.recv(&mut buf) {
                Ok(n) => String::from_utf8_lossy(&buf[..n]).into_owned(),
                Err(_) => return,
            }
        };
        // "<3>CTRL-EVENT-..." without the level
        let msg = match msg.strip_prefix('<').and_then(|r| r.split_once('>')) {
            Some((lvl, rest)) if !lvl.is_empty() && lvl.bytes().all(|b| b.is_ascii_digit()) => rest.to_string(),
            _ => msg,
        };
        let pending = self.pending.borrow().is_some();
        if msg.starts_with("CTRL-EVENT-SCAN-RESULTS") {
            self.scan_done();
        } else if msg.starts_with("CTRL-EVENT-CONNECTED") {
            if pending {
                self.finish_join(true, "");
            }
            self.refresh_status();
        } else if msg.starts_with("CTRL-EVENT-SSID-TEMP-DISABLED") && pending {
            if msg.contains("reason=WRONG_KEY") {
                self.finish_join(false, "Wrong passphrase.");
            } else if msg.contains("reason=CONN_FAILED") || msg.contains("reason=AUTH_FAILED") {
                self.finish_join(false, "The network refused the connection.");
            }
        } else if msg.starts_with("CTRL-EVENT-DISCONNECTED") {
            self.refresh_status();
        }
    }

    fn on_quit(&self) {
        if self.pending.borrow().is_some() {
            self.finish_join(false, "");
        }
        self.disconnect_wpa();
    }
}

fn main() -> glib::ExitCode {
    let sock = Path::new(CTRL_DIR).join(iface());
    let writable = std::ffi::CString::new(sock.to_string_lossy().as_bytes())
        .is_ok_and(|c| unsafe { libc::access(c.as_ptr(), libc::W_OK) } == 0);
    if unsafe { libc::geteuid() } != 0 && !writable {
        eprintln!("titan-wifi-gui: needs root or the netdev group");
    }
    // the VPN tab's QR scanner: libcamera's GStreamer element is built into /usr/local
    let gp = std::env::var("GST_PLUGIN_PATH").unwrap_or_default();
    if !gp.contains(vpn::GST_PATH) {
        let v = if gp.is_empty() { vpn::GST_PATH.to_string() } else { format!("{}:{gp}", vpn::GST_PATH) };
        // SAFETY: no other thread yet
        unsafe { std::env::set_var("GST_PLUGIN_PATH", v) };
    }
    if let Err(e) = gst::init() {
        eprintln!("titan-wifi-gui: GStreamer: {e}");
    }
    let start_tab = usize::from(std::env::args().next().is_some_and(|a| a.rsplit('/').next() == Some(VPN_NAME)));
    // one window at a time (the panel indicator may be tapped repeatedly)
    app::run("org.titanpocket.wifi", Some("titan-wifi-gui"), move |a| {
        let s = Wifi::new(a, start_tab);
        let win = s.win.clone();
        win.connect_destroy(move |_| {
            let _ = &s;
        });
        win
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wpa_text() {
        assert_eq!(unescape_ssid(r#"caf\xc3\xa9 \\ \"x\""#), "café \\ \"x\"".as_bytes());
        assert_eq!(bars(-50), "▂▄▆█");
        assert_eq!(bars(-70), "▂▄··");
        assert_eq!(bars(-95), "····");
        assert_eq!(security("[WPA2-PSK-CCMP][ESS]"), "WPA2");
        assert_eq!(security("[RSN-SAE-CCMP][ESS]"), "WPA3");
        assert_eq!(security("[WPA-PSK-TKIP]"), "WPA");
        assert_eq!(security("[ESS]"), "Open");
        // IEEE 802.11i test vector (wpa_passphrase "IEEE" "password")
        assert_eq!(psk("password", b"IEEE"), "f42c6fc52df0ebef9ebb4b90b38a5f902e83fe1b135a70e23aed762e9710a12e");
        let scan = "bssid / frequency / signal level / flags / ssid\n\
                    aa\t2412\t-70\t[WPA2-PSK-CCMP]\tHome\n\
                    bb\t5180\t-50\t[WPA2-PSK-CCMP]\tHome\n\
                    cc\t2437\t-60\t[ESS]\tCafe\n\
                    dd\t2437\t-40\t[ESS]\t\n";
        let r = parse_scan(scan);
        assert_eq!(r.len(), 2);
        assert_eq!((r[0].ssid.as_slice(), r[0].dbm, r[0].freq), (b"Home".as_slice(), Some(-50), 5180));
        let saved = parse_saved("network id / ssid / bssid / flags\n0\tHome\tany\t[CURRENT]\n1\tOld\tany\t\n");
        assert_eq!(saved[1], (b"Old".to_vec(), ("1".into(), "".into())));
        assert_eq!(pyerr(&std::io::Error::from_raw_os_error(2)), "[Errno 2] No such file or directory");
    }
}
