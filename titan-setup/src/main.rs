//! titan-setup: the Titan Pocket's first-boot setup, on titan-ui (private/titan-setup.md).
//!
//! A fresh phone's first session: titan-shell starts it before Home when there's no done marker
//! (/var/lib/titan-setup/done) and no titan-migrate marker; it then checks for the state a fresh
//! phone wouldn't have (titan_setup::not_wanted) and, finding some, writes the marker and leaves.
//! Full screen, one page at a time, each one skippable, each doing its work through the app
//! or tool that already does it:
//!
//! 1. Welcome.
//! 1b. This phone's files (the community edition, where titan-vendor-files is): the vendor files
//!    the phone copied from its own Android vendor partition at first boot (Wi-Fi, Bluetooth,
//!    FM, GPS, speaker, camera, video), each kind there or not, from `titan-vendor-files status`;
//!    "Copy again" runs `titan-vendor-files copy` (root, through sudo). Where the image carries
//!    the files itself there's no such page.
//! 2. Wi-Fi: the Wi-Fi app (titan-wifi-gui) opens over the page; the page shows what
//!    wpa_supplicant says (wpa_cli).
//! 3. Time zone: a guess from the serving cell's country code (titan-cellloc's report), else
//!    the SIM's (titan-ims' status), the country from mobile-broadband-provider-info and its
//!    zones from tzdata, nearest the cell estimate first if titan-cellloc has one; set as
//!    titan-timezone sets it (timedatectl), or the Time zone app for another.
//! 4. Screen lock: a PIN or password through titan-authd (the titan-auth library, as Screen
//!    lock does).
//! 5. Accounts: the Accounts app (`titan-accounts --add`); the page counts its accounts.
//! 6. Privacy and radios: Location (titan-location), Bluetooth (titan-bt and bluetooth, as
//!    quick settings switches it) and Mobile data (titan-net cell), as they are now; nothing
//!    changes unless switched here.
//! 7. Developer access: SSH takes keys only and a fresh image has none. Keys from GitHub (the
//!    user's public .keys), pasted, or a .pub file on the SD card, added by titan-setup-ssh
//!    (root, through sudo, once) which turns SSH on; or SSH off.
//! 8. Done: what was set; the marker written.
//!
//! The SIM PIN isn't asked for: titan-ims' control socket has no command for it (private notes).
//!
//!     titan-setup [--first-boot] [--force] [--mock] [--windowed] [--page N]
//!
//! --first-boot  (the shell's) exit at once where it isn't wanted, writing the marker if the
//!               phone has state; exit 3 if another copy runs
//! --force       run whatever the markers say (to try it on a set-up phone)
//! --mock        change nothing (also TITAN_SETUP_MOCK=1): commands are logged, not run, no
//!               marker; daemons' answers come from TITAN_SETUP_WIFI (an SSID, or empty),
//!               TITAN_SETUP_RADIOS (location=1,bt=0,cell=0), TITAN_SETUP_SSH (titan-setup-ssh's
//!               status JSON), TITAN_SETUP_SIM (titan-ims' status JSON), TITAN_SETUP_VENDOR
//!               (titan-vendor-files' status JSON; set, the phone's-files page is there)
//! --windowed    not full screen
//! --page N      open on page N (0-7, 0-8 with the phone's-files page; screenshots)
//!
//! TITAN_SETUP_ROOT reads the files (markers, tzdata, the cell report) under another root.

use gtk::prelude::*;
use gtk::{gio, glib, pango};
use std::{
    cell::{Cell, RefCell},
    io::{BufRead, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    rc::Rc,
    time::Duration,
};
use titan_auth::{Kind, Reply};
use titan_setup as ts;
use titan_ui::{
    app, assets,
    check::WaterCheck,
    frame::{self, AppWindow},
    glass::GlassButton,
    theme, water,
};

const CSS: &str = "
.setup .lead { font-size: 30px; font-weight: 600; }
.setup .msg { font-size: 19px; color: rgba(255, 255, 255, 0.85); }
.setup .state { font-size: 22px; }
.setup .small { font-size: 16px; color: rgba(255, 255, 255, 0.72); }
.setup .bad { color: #FF8C80; }
.setup .good { color: #7BE07B; }
.setup entry { min-height: 56px; font-size: 22px; }
.setup textview, .setup textview text { font-size: 15px; font-family: monospace; background: rgba(0, 0, 0, 0.25); color: white; }
.setup .kind { min-height: 56px; font-size: 20px; }
.setup .kind:checked { background: rgba(255, 210, 74, 0.35); }
";

const IMS_SOCK: &str = "/run/titan-ims.sock";
const SD_CARD: &str = "/media/sdcard";
const WIFI_APP: &str = "/usr/local/bin/titan-wifi-gui";
const TZ_APP: &str = "/usr/local/bin/titan-timezone";
const ACCOUNTS_APP: &str = "/usr/local/bin/titan-accounts";
const LOCATION: &str = "/usr/local/bin/titan-location";
const NET: &str = "/usr/local/bin/titan-net";
const SSH_HELPER: &str = "/usr/local/sbin/titan-setup-ssh";
const VENDOR_HELPER: &str = "/usr/local/sbin/titan-vendor-files";
const NET_STATE: &str = "/var/lib/titan-net/state.json";

#[derive(Clone, Copy, PartialEq, Debug)]
enum Page {
    Welcome,
    Device,
    Wifi,
    Timezone,
    Lock,
    Accounts,
    Radios,
    Developer,
    Done,
}

const ALL_PAGES: [Page; 9] =
    [Page::Welcome, Page::Device, Page::Wifi, Page::Timezone, Page::Lock, Page::Accounts, Page::Radios, Page::Developer, Page::Done];

/// the pages this phone has: the phone's-files page only where the image leaves those files to
/// the phone (titan-vendor-files is there), or a mock says what it would show
fn pages() -> &'static [Page] {
    static P: std::sync::OnceLock<Vec<Page>> = std::sync::OnceLock::new();
    P.get_or_init(|| {
        let device = Path::new(VENDOR_HELPER).exists() || std::env::var_os("TITAN_SETUP_VENDOR").is_some();
        ALL_PAGES.iter().copied().filter(|p| *p != Page::Device || device).collect()
    })
}

impl Page {
    fn title(self) -> &'static str {
        match self {
            Page::Welcome => "Welcome",
            Page::Device => "This phone's files",
            Page::Wifi => "Wi-Fi",
            Page::Timezone => "Time zone",
            Page::Lock => "Screen lock",
            Page::Accounts => "Accounts",
            Page::Radios => "Privacy and radios",
            Page::Developer => "Developer access",
            Page::Done => "All set",
        }
    }
    fn name(self) -> &'static str {
        match self {
            Page::Welcome => "welcome",
            Page::Device => "device",
            Page::Wifi => "wifi",
            Page::Timezone => "timezone",
            Page::Lock => "lock",
            Page::Accounts => "accounts",
            Page::Radios => "radios",
            Page::Developer => "developer",
            Page::Done => "done",
        }
    }
}

// ---- the system, or its mock ----

/// what the pages read from and do to the phone; with `mock`, nothing changes
struct Sys {
    mock: bool,
    root: PathBuf,
}

impl Sys {
    fn log(&self, msg: &str) {
        eprintln!("titan-setup: {msg}");
    }

    /// a command that changes something: (ok, its output or error); in mock mode only logged
    fn run(&self, cmd: &[&str], stdin: Option<&str>) -> (bool, String) {
        if self.mock {
            self.log(&format!("would run {}{}", cmd.join(" "), if stdin.is_some() { " < (text)" } else { "" }));
            return (true, String::new());
        }
        self.log(&cmd.join(" "));
        read_cmd(cmd, stdin)
    }

    /// an app over the setup, in its own session (as Home and quick settings start them)
    fn open(&self, cmd: &[&str]) {
        use std::os::unix::process::CommandExt;
        if self.mock {
            self.log(&format!("would open {}", cmd.join(" ")));
            return;
        }
        let mut c = Command::new(cmd[0]);
        c.args(&cmd[1..]).stdin(Stdio::null());
        unsafe {
            c.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        match c.spawn() {
            Ok(mut ch) => {
                std::thread::spawn(move || ch.wait());
            }
            Err(e) => self.log(&format!("{}: {e}", cmd[0])),
        }
    }

    /// Wi-Fi: Some(SSID) when connected, None when not; Err when it's off or unknown
    fn wifi(&self) -> Result<Option<String>, String> {
        if self.mock {
            return Ok(std::env::var("TITAN_SETUP_WIFI").ok().filter(|s| !s.is_empty()));
        }
        let net = std::fs::read_to_string(NET_STATE).unwrap_or_default();
        let flag = |k: &str| serde_json::from_str::<serde_json::Value>(&net).ok().and_then(|v| v.get(k).and_then(|x| x.as_bool()));
        if flag("airplane") == Some(true) {
            return Err("Airplane mode is on".into());
        }
        if flag("wifi") == Some(false) {
            return Err("Wi-Fi is off: the Wi-Fi app turns it on".into());
        }
        let (ok, out) = read_cmd(&["wpa_cli", "-i", "wlan0", "status"], None);
        if !ok {
            return Err("Wi-Fi isn't running yet".into());
        }
        Ok(out.contains("wpa_state=COMPLETED").then(|| out.lines().find_map(|l| l.strip_prefix("ssid=").map(str::to_string))).flatten())
    }

    /// titan-ims' status event (the SIM's network code), within a second
    fn ims_status(&self) -> Option<String> {
        if self.mock {
            return std::env::var("TITAN_SETUP_SIM").ok();
        }
        let mut s = std::os::unix::net::UnixStream::connect(IMS_SOCK).ok()?;
        s.set_read_timeout(Some(Duration::from_secs(1))).ok()?;
        s.write_all(b"{\"cmd\": \"status\"}\n").ok()?;
        let r = std::io::BufReader::new(s);
        r.lines().take(20).map_while(Result::ok).find(|l| l.contains("\"ev\"") && l.contains("\"status\""))
    }

    /// Location, Bluetooth, Mobile data now
    fn radios(&self) -> [bool; 3] {
        if self.mock {
            let v = std::env::var("TITAN_SETUP_RADIOS").unwrap_or_default();
            let on = |k: &str| v.split(',').any(|p| p == format!("{k}=1"));
            return [on("location"), on("bt"), on("cell")];
        }
        let loc = read_cmd(&[LOCATION, "status"], None).1.trim() == "on";
        let bt = read_cmd(&["systemctl", "is-active", "--quiet", "bluetooth"], None).0;
        let net = std::fs::read_to_string(NET_STATE).unwrap_or_default();
        let cell = serde_json::from_str::<serde_json::Value>(&net).ok().and_then(|v| v.get("cell").and_then(|x| x.as_bool())).unwrap_or(false);
        [loc, bt, cell]
    }

    /// titan-setup-ssh's status
    fn ssh_status(&self) -> Option<serde_json::Value> {
        let text = if self.mock {
            std::env::var("TITAN_SETUP_SSH").unwrap_or_else(|_| r#"{"active": true, "enabled": true, "keys": 0, "open": true}"#.into())
        } else {
            let (ok, out) = read_cmd(&["sudo", "-n", "--", SSH_HELPER, "status"], None);
            if !ok {
                return None;
            }
            out
        };
        serde_json::from_str(&text).ok()
    }

    /// titan-vendor-files' status: each file's purpose and whether it's there
    fn vendor_status(&self) -> Option<Vec<(String, bool)>> {
        let text = if self.mock {
            std::env::var("TITAN_SETUP_VENDOR").ok()?
        } else {
            let (ok, out) = read_cmd(&[VENDOR_HELPER, "status"], None);
            if !ok {
                return None;
            }
            out
        };
        let v: serde_json::Value = serde_json::from_str(&text).ok()?;
        Some(
            v.get("files")?
                .as_array()?
                .iter()
                .map(|f| (f["purpose"].as_str().unwrap_or("").to_string(), f["there"].as_bool().unwrap_or(false)))
                .collect(),
        )
    }

    fn accounts(&self) -> usize {
        let home = user_home();
        titan_account::account::Accounts::load(&ts::accounts_dir(&home)).accounts.len()
    }
}

/// this user's home: $HOME, as the Accounts app reads it (else the session user's)
/// each kind of vendor file (its purpose), there only if all of its files are, in first-seen order
fn vendor_summary(files: &[(String, bool)]) -> Vec<(String, bool)> {
    let mut out: Vec<(String, bool)> = Vec::new();
    for (what, ok) in files {
        match out.iter_mut().find(|(w, _)| w == what) {
            Some(e) => e.1 &= *ok,
            None => out.push((what.clone(), *ok)),
        }
    }
    out
}

fn user_home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(titan_session::home)
}

/// a command's (success, stdout or else stderr)
fn read_cmd(cmd: &[&str], stdin: Option<&str>) -> (bool, String) {
    let mut c = Command::new(cmd[0]);
    c.args(&cmd[1..]).stdout(Stdio::piped()).stderr(Stdio::piped()).stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() });
    let Ok(mut ch) = c.spawn() else { return (false, format!("{} isn't installed", cmd[0])) };
    if let (Some(text), Some(mut w)) = (stdin, ch.stdin.take()) {
        let _ = w.write_all(text.as_bytes());
    }
    match ch.wait_with_output() {
        Ok(o) if o.status.success() => (true, String::from_utf8_lossy(&o.stdout).into_owned()),
        Ok(o) => {
            let e = String::from_utf8_lossy(&o.stderr).trim().to_string();
            (false, if e.is_empty() { String::from_utf8_lossy(&o.stdout).trim().to_string() } else { e })
        }
        Err(e) => (false, e.to_string()),
    }
}

/// work off the main thread, then `done` with its result on it
fn background<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static, done: impl FnOnce(T) + 'static) {
    glib::spawn_future_local(async move {
        if let Ok(v) = gio::spawn_blocking(work).await {
            done(v);
        }
    });
}

fn msg_label(text: &str) -> gtk::Label {
    let l = theme::label(text, &["msg"], 0.0);
    l.set_wrap(true);
    l.set_wrap_mode(pango::WrapMode::WordChar);
    l
}

fn say(l: &gtk::Label, text: &str, bad: bool) {
    l.set_text(text);
    if bad {
        l.add_css_class("bad");
    } else {
        l.remove_css_class("bad");
    }
}

fn button(text: &str, kind: &str) -> GlassButton {
    GlassButton::new(Some(text)).with_height(58).with_text_size(19).with_kind(kind)
}

fn pw_entry(placeholder: &str) -> gtk::PasswordEntry {
    let e = gtk::PasswordEntry::new();
    e.set_hexpand(true);
    e.set_property("placeholder-text", placeholder);
    e.set_show_peek_icon(true);
    e
}

fn lock_reply(r: &Reply) -> (String, bool) {
    match r {
        Reply::Ok => ("Saved".into(), false),
        Reply::Bad(why) => (why.clone(), true),
        Reply::Down(_) => ("The lock service isn't running (titan-authd)".into(), true),
        Reply::Wrong(w) | Reply::Wait(w) => (format!("Try again in {}", titan_auth::wait_text(*w)), true),
        r => (r.line(), true),
    }
}

unsafe extern "C" {
    fn tzset();
}

/// a zone's offset from UTC in minutes at Unix time `t`, from the C library (TZ set to the zone,
/// then localtime_r), as titan-timezone reads it. Main thread only: it sets TZ.
fn zone_offset(zone: &str, t: i64) -> i64 {
    let old = std::env::var_os("TZ");
    unsafe {
        std::env::set_var("TZ", format!(":{zone}"));
        tzset();
        let mut tm: libc::tm = std::mem::zeroed();
        let tt = t as libc::time_t;
        libc::localtime_r(&tt, &mut tm);
        match old {
            Some(v) => std::env::set_var("TZ", v),
            None => std::env::remove_var("TZ"),
        }
        tzset();
        tm.tm_gmtoff / 60
    }
}

/// "UTC+5:30", "UTC−3"
fn offset_text(minutes: i64) -> String {
    let sign = if minutes >= 0 { "+" } else { "−" };
    let m = minutes.abs();
    if m % 60 != 0 { format!("UTC{sign}{}:{:02}", m / 60, m % 60) } else { format!("UTC{sign}{}", m / 60) }
}

/// "Kolkata (Asia)"
fn zone_text(zone: &str) -> String {
    let parts: Vec<&str> = zone.split('/').collect();
    let city = parts.last().unwrap_or(&zone).replace('_', " ");
    if parts.len() > 1 { format!("{city} ({})", parts[..parts.len() - 1].join(" / ").replace('_', " ")) } else { city }
}

// ---- the window ----

struct Setup {
    sys: Sys,
    win: AppWindow,
    stack: gtk::Stack,
    page: Cell<usize>,
    skip: GlassButton,
    next: GlassButton,
    /// each step's outcome, for the Done page and the marker
    outcome: RefCell<Vec<(Page, String)>>,
    dev_list: gtk::Box,
    dev_state: gtk::Label,
    dev_again: GlassButton,
    dev_msg: gtk::Label,
    wifi_state: gtk::Label,
    tz_now: gtk::Label,
    tz_guess: gtk::Label,
    tz_choices: gtk::Box,
    lock_kind_pin: gtk::ToggleButton,
    lock_new1: gtk::PasswordEntry,
    lock_new2: gtk::PasswordEntry,
    lock_msg: gtk::Label,
    lock_form: gtk::Box,
    acct_state: gtk::Label,
    radios: [WaterCheck; 3],
    radio_msg: gtk::Label,
    ssh_state: gtk::Label,
    ssh_form: gtk::Box,
    gh_user: gtk::Entry,
    paste: gtk::TextView,
    ssh_keys: RefCell<Vec<String>>,
    ssh_found: gtk::Label,
    ssh_add: GlassButton,
    ssh_msg: gtk::Label,
    done_list: gtk::Label,
    done_msg: gtk::Label,
}

impl Setup {
    fn new(app: &gtk::Application, sys: Sys, start: usize) -> Rc<Setup> {
        let win = AppWindow::new(app, "Welcome", Some(" "), None);
        theme::add_css(&WidgetExt::display(&win), CSS);
        win.add_css_class("setup");
        let stack = gtk::Stack::new();
        stack.set_transition_type(gtk::StackTransitionType::SlideLeftRight);
        stack.set_transition_duration(260);
        stack.set_vexpand(true);
        win.body().append(&stack);
        let footer = gtk::Box::new(gtk::Orientation::Horizontal, 14);
        footer.set_homogeneous(true);
        footer.set_margin_bottom(14);
        let skip = button("Skip", "");
        let next = button("Next", "suggested");
        footer.append(&skip);
        footer.append(&next);
        win.body().append(&footer);

        let page_box = |p: Page| -> gtk::Box {
            let b = gtk::Box::new(gtk::Orientation::Vertical, 14);
            stack.add_named(&frame::scroll(&b, water::ACCENT), Some(p.name()));
            b
        };

        // 1. welcome
        let b = page_box(Page::Welcome);
        let (p, inner) = water::panel((22, 22, 22, 22), 14);
        inner.append(&theme::label("Your Titan Pocket", &["lead"], 0.0));
        inner.append(&msg_label(
            "A few steps get it ready: Wi-Fi, the time zone, a screen lock, accounts, the radios and developer access. \
             Each one can be skipped, and changed later in Settings.",
        ));
        b.append(&p);

        // 1b. this phone's own files
        let b = page_box(Page::Device);
        let (p, inner) = water::panel((20, 18, 20, 18), 12);
        inner.append(&msg_label(
            "Wi-Fi, Bluetooth, FM, GPS, the speaker and the camera need files that belong to MediaTek and the phone's makers, \
             so pOSidian can't include them. This phone still has them, in the Android system it came with: they were copied \
             from there when it first started. They don't leave the phone.",
        ));
        let dev_state = theme::label("", &["state"], 0.0);
        dev_state.set_wrap(true);
        inner.append(&dev_state);
        let dev_list = gtk::Box::new(gtk::Orientation::Vertical, 4);
        inner.append(&dev_list);
        let dev_again = button("Copy again", "");
        inner.append(&dev_again);
        let dev_msg = msg_label("");
        inner.append(&dev_msg);
        b.append(&p);

        // 2. Wi-Fi
        let b = page_box(Page::Wifi);
        let (p, inner) = water::panel((20, 18, 20, 18), 12);
        let wifi_state = theme::label("", &["state"], 0.0);
        wifi_state.set_wrap(true);
        inner.append(&wifi_state);
        let choose_net = button("Choose a network", "").with_icon(assets::icon("wifi"));
        inner.append(&choose_net);
        inner.append(&msg_label("The Wi-Fi app opens over this page; Back in it returns here."));
        b.append(&p);

        // 3. time zone
        let b = page_box(Page::Timezone);
        let (p, inner) = water::panel((20, 18, 20, 18), 12);
        let tz_now = theme::label("", &["state"], 0.0);
        tz_now.set_wrap(true);
        inner.append(&tz_now);
        let tz_guess = msg_label("Looking for a guess…");
        inner.append(&tz_guess);
        let tz_choices = gtk::Box::new(gtk::Orientation::Vertical, 10);
        inner.append(&tz_choices);
        let tz_other = button("Another time zone…", "");
        inner.append(&tz_other);
        b.append(&p);

        // 4. screen lock
        let b = page_box(Page::Lock);
        let (p, inner) = water::panel((20, 18, 20, 18), 12);
        inner.append(&msg_label("A PIN or password for the lock screen. Without one, pulling the bubble unlocks."));
        let lock_form = gtk::Box::new(gtk::Orientation::Vertical, 12);
        let kinds = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        let lock_kind_pin = gtk::ToggleButton::with_label("PIN");
        let pw = gtk::ToggleButton::with_label("Password");
        pw.set_group(Some(&lock_kind_pin));
        for k in [&lock_kind_pin, &pw] {
            k.add_css_class("kind");
            k.set_hexpand(true);
            kinds.append(k);
        }
        lock_kind_pin.set_active(true);
        lock_form.append(&kinds);
        let lock_new1 = pw_entry("New PIN");
        let lock_new2 = pw_entry("Again");
        lock_form.append(&lock_new1);
        lock_form.append(&lock_new2);
        inner.append(&lock_form);
        let lock_msg = msg_label("");
        inner.append(&lock_msg);
        b.append(&p);
        let (e1, e2) = (lock_new1.clone(), lock_new2.clone());
        lock_kind_pin.connect_toggled(move |b| {
            let what = if b.is_active() { "New PIN" } else { "New password" };
            e1.set_property("placeholder-text", what);
            e2.set_property("placeholder-text", "Again");
        });

        // 5. accounts
        let b = page_box(Page::Accounts);
        let (p, inner) = water::panel((20, 18, 20, 18), 12);
        inner.append(&msg_label(
            "Mail, Calendar, Notes and Contacts share accounts: Google, iCloud, Fastmail, or any IMAP, CalDAV or CardDAV server.",
        ));
        let acct_state = theme::label("", &["state"], 0.0);
        inner.append(&acct_state);
        let add_acct = button("Add an account", "");
        inner.append(&add_acct);
        b.append(&p);

        // 6. privacy and radios
        let b = page_box(Page::Radios);
        let (p, inner) = water::panel((20, 18, 20, 18), 10);
        inner.append(&msg_label("These stay as they are unless you switch them here."));
        let radios = [
            WaterCheck::new("Location", "the GPS: a position for Maps and the clock; uses the battery while on", false),
            WaterCheck::new("Bluetooth", "headsets, speakers, keyboards", false),
            WaterCheck::new("Mobile data", "the SIM's data when Wi-Fi has no connection", false),
        ];
        for r in &radios {
            inner.append(r);
        }
        let radio_msg = msg_label("");
        inner.append(&radio_msg);
        b.append(&p);

        // 7. developer access
        let b = page_box(Page::Developer);
        let (p, inner) = water::panel((20, 18, 20, 18), 12);
        let ssh_state = msg_label("");
        inner.append(&ssh_state);
        let ssh_form = gtk::Box::new(gtk::Orientation::Vertical, 12);
        ssh_form.append(&frame::section("Public keys from GitHub"));
        let gh_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        let gh_user = gtk::Entry::new();
        gh_user.set_hexpand(true);
        gh_user.set_placeholder_text(Some("GitHub user name"));
        let gh_get = GlassButton::new(Some("Get")).with_height(56).with_text_size(19);
        gh_row.append(&gh_user);
        gh_row.append(&gh_get);
        ssh_form.append(&gh_row);
        ssh_form.append(&frame::section("Or paste one"));
        let paste = gtk::TextView::new();
        paste.set_wrap_mode(gtk::WrapMode::Char);
        paste.set_size_request(-1, 96);
        paste.set_left_margin(10);
        paste.set_top_margin(8);
        ssh_form.append(&paste);
        let sd = button("Read a .pub file from the SD card", "");
        ssh_form.append(&sd);
        let ssh_found = msg_label("");
        ssh_form.append(&ssh_found);
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        row.set_homogeneous(true);
        let ssh_off = button("Keep SSH off", "");
        let ssh_add = button("Add, SSH on", "suggested");
        ssh_add.set_sensitive(false);
        row.append(&ssh_off);
        row.append(&ssh_add);
        ssh_form.append(&row);
        inner.append(&ssh_form);
        let ssh_msg = msg_label("");
        inner.append(&ssh_msg);
        b.append(&p);

        // 8. done
        let b = page_box(Page::Done);
        let (p, inner) = water::panel((22, 20, 22, 20), 12);
        inner.append(&theme::label("Ready", &["lead"], 0.0));
        let done_list = msg_label("");
        inner.append(&done_list);
        inner.append(&theme::label("Everything here is in Settings too.", &["small"], 0.0));
        let done_msg = msg_label("");
        inner.append(&done_msg);
        b.append(&p);

        let s = Rc::new(Setup {
            sys,
            win,
            stack,
            page: Cell::new(0),
            skip,
            next,
            outcome: RefCell::new(Vec::new()),
            dev_list,
            dev_state,
            dev_again,
            dev_msg,
            wifi_state,
            tz_now,
            tz_guess,
            tz_choices,
            lock_kind_pin,
            lock_new1,
            lock_new2,
            lock_msg,
            lock_form,
            acct_state,
            radios,
            radio_msg,
            ssh_state,
            ssh_form,
            gh_user,
            paste,
            ssh_keys: RefCell::new(Vec::new()),
            ssh_found,
            ssh_add,
            ssh_msg,
            done_list,
            done_msg,
        });

        let w = Rc::downgrade(&s);
        let on = move |f: fn(&Rc<Setup>)| {
            let w = w.clone();
            move || {
                if let Some(s) = w.upgrade() {
                    f(&s);
                }
            }
        };
        let f = on(|s| s.on_next());
        s.next.connect_clicked(move |_| f());
        let f = on(|s| s.on_skip());
        s.skip.connect_clicked(move |_| f());
        let f = on(|s| s.back());
        s.win.header().set_on_back(f);
        let f = on(|s| s.vendor_copy());
        s.dev_again.connect_clicked(move |_| f());
        let f = on(|s| s.sys.open(&[WIFI_APP]));
        choose_net.connect_clicked(move |_| f());
        let f = on(|s| s.sys.open(&[TZ_APP]));
        tz_other.connect_clicked(move |_| f());
        let f = on(|s| s.sys.open(&[ACCOUNTS_APP, "--add"]));
        add_acct.connect_clicked(move |_| f());
        for e in [&s.lock_new1, &s.lock_new2] {
            let f = on(|s| s.on_next());
            e.connect_activate(move |_| f());
        }
        for (i, r) in s.radios.iter().enumerate() {
            let w = Rc::downgrade(&s);
            r.connect_toggled(move |_, on| {
                if let Some(s) = w.upgrade() {
                    s.switch_radio(i, on);
                }
            });
        }
        let f = on(|s| s.github_keys());
        gh_get.connect_clicked(move |_| f());
        let f = on(|s| s.github_keys());
        s.gh_user.connect_activate(move |_| f());
        let f = on(|s| s.sd_keys());
        sd.connect_clicked(move |_| f());
        let f = on(|s| s.pasted_keys());
        s.paste.buffer().connect_changed(move |_| f());
        let f = on(|s| s.ssh_apply(true));
        s.ssh_add.connect_clicked(move |_| f());
        let f = on(|s| s.ssh_apply(false));
        ssh_off.connect_clicked(move |_| f());

        // what the pages show follows the phone while they're up (an app over the page
        // changes it): every 2 s
        let w = Rc::downgrade(&s);
        glib::timeout_add_seconds_local(2, move || match w.upgrade() {
            Some(s) => {
                s.refresh(false);
                glib::ControlFlow::Continue
            }
            None => glib::ControlFlow::Break,
        });
        s.show_page(start.min(pages().len() - 1));
        s
    }

    fn current(&self) -> Page {
        pages()[self.page.get()]
    }

    fn show_page(self: &Rc<Self>, i: usize) {
        let p = pages()[i];
        self.page.set(i);
        self.stack.set_visible_child_name(p.name());
        let h = self.win.header();
        h.set_title(p.title());
        let steps = pages().len() - 2;
        h.set_subtitle(Some(&match p {
            Page::Welcome => "Setting up".to_string(),
            Page::Done => "Setup finished".to_string(),
            _ => format!("Step {i} of {steps}"),
        }));
        h.back().set_visible(i > 0);
        let (skip, next) = match p {
            Page::Welcome => ("Skip setup", "Start"),
            Page::Done => ("", "Start using it"),
            Page::Lock if titan_auth::kind().is_none() => ("Skip", "Save"),
            _ => ("Skip", "Next"),
        };
        self.skip.set_visible(!skip.is_empty());
        self.skip.set_label(Some(skip));
        self.next.set_label(Some(next));
        if p == Page::Done {
            self.fill_done();
        }
        self.refresh(true);
    }

    fn back(self: &Rc<Self>) {
        let i = self.page.get();
        if i > 0 {
            self.show_page(i - 1);
        }
    }

    fn note(&self, p: Page, what: &str) {
        let mut o = self.outcome.borrow_mut();
        o.retain(|(q, _)| *q != p);
        o.push((p, what.to_string()));
    }

    fn noted(&self, p: Page) -> Option<String> {
        self.outcome.borrow().iter().find(|(q, _)| *q == p).map(|(_, w)| w.clone())
    }

    fn forward(self: &Rc<Self>) {
        let i = self.page.get();
        if i + 1 < pages().len() {
            self.show_page(i + 1);
        }
    }

    fn on_skip(self: &Rc<Self>) {
        let p = self.current();
        match p {
            Page::Welcome => {
                let w = Rc::downgrade(self);
                self.win.confirm("Skip the setup?", "Everything is in Settings for later.", "Skip", false, move || {
                    if let Some(s) = w.upgrade() {
                        s.note(Page::Welcome, "setup skipped");
                        s.finish();
                    }
                });
            }
            Page::Done => {}
            _ => {
                // a step that did something keeps that; otherwise it was skipped
                if self.noted(p).is_none() {
                    self.note(p, "skipped");
                }
                self.forward();
            }
        }
    }

    fn on_next(self: &Rc<Self>) {
        match self.current() {
            Page::Welcome => self.forward(),
            Page::Device => {
                let t = self.dev_state.text().to_string();
                self.note(Page::Device, &t);
                self.forward();
            }
            Page::Wifi => {
                let t = self.wifi_state.text().to_string();
                self.note(Page::Wifi, &t);
                self.forward();
            }
            Page::Timezone => {
                self.note(Page::Timezone, &zone_text(&ts::current_zone(&self.sys.root)));
                self.forward();
            }
            Page::Lock => {
                if self.save_lock() {
                    self.forward();
                }
            }
            Page::Accounts => {
                let n = self.sys.accounts();
                self.note(Page::Accounts, &match n {
                    0 => "none".to_string(),
                    1 => "1 account".to_string(),
                    n => format!("{n} accounts"),
                });
                self.forward();
            }
            Page::Radios => {
                let names = ["Location", "Bluetooth", "Mobile data"];
                let on: Vec<&str> = self.radios.iter().zip(names).filter(|(r, _)| r.is_active()).map(|(_, n)| n).collect();
                self.note(Page::Radios, &if on.is_empty() { "all off".to_string() } else { format!("{} on", on.join(", ")) });
                self.forward();
            }
            Page::Developer => {
                if self.noted(Page::Developer).is_none() {
                    self.note(Page::Developer, "left as it was");
                }
                self.forward();
            }
            Page::Done => self.finish(),
        }
    }

    /// what the page shows, read again (first: when the page opens)
    fn refresh(self: &Rc<Self>, first: bool) {
        match self.current() {
            Page::Device if first => self.vendor_refresh(),
            Page::Wifi => {
                let w = Rc::downgrade(self);
                let sys = Sys { mock: self.sys.mock, root: self.sys.root.clone() };
                background(move || sys.wifi(), move |st| {
                    let Some(s) = w.upgrade() else { return };
                    match st {
                        Ok(Some(ssid)) => {
                            s.wifi_state.set_text(&format!("Connected to {ssid}"));
                            s.wifi_state.add_css_class("good");
                        }
                        Ok(None) => {
                            s.wifi_state.set_text("Not connected");
                            s.wifi_state.remove_css_class("good");
                        }
                        Err(e) => {
                            s.wifi_state.set_text(&e);
                            s.wifi_state.remove_css_class("good");
                        }
                    }
                });
            }
            Page::Timezone => {
                self.tz_now.set_text(&format!("Now: {}", zone_text(&ts::current_zone(&self.sys.root))));
                if first {
                    self.find_guess();
                } else {
                    self.mark_current_zone();
                }
            }
            Page::Lock => {
                let kind = titan_auth::kind();
                self.lock_form.set_visible(kind.is_none());
                if let Some(k) = kind {
                    say(&self.lock_msg, &format!("A {} is set. Settings → Screen lock changes it.", if k == Kind::Pin { "PIN" } else { "password" }), false);
                }
            }
            Page::Accounts => {
                self.acct_state.set_text(&match self.sys.accounts() {
                    0 => "No accounts yet".to_string(),
                    1 => "1 account".to_string(),
                    n => format!("{n} accounts"),
                });
            }
            Page::Radios if first => {
                let w = Rc::downgrade(self);
                let sys = Sys { mock: self.sys.mock, root: self.sys.root.clone() };
                background(move || sys.radios(), move |on| {
                    if let Some(s) = w.upgrade() {
                        for (r, v) in s.radios.iter().zip(on) {
                            r.set_active(v);
                        }
                    }
                });
            }
            Page::Developer if first => self.ssh_refresh(),
            _ => {}
        }
    }

    // ---- this phone's files ----

    fn vendor_refresh(self: &Rc<Self>) {
        let w = Rc::downgrade(self);
        let sys = Sys { mock: self.sys.mock, root: self.sys.root.clone() };
        background(move || sys.vendor_status(), move |st| {
            let Some(s) = w.upgrade() else { return };
            while let Some(c) = s.dev_list.first_child() {
                s.dev_list.remove(&c);
            }
            let Some(files) = st else {
                s.dev_state.set_text("Couldn't read which are there");
                s.dev_state.remove_css_class("good");
                return;
            };
            let kinds = vendor_summary(&files);
            for (what, ok) in &kinds {
                let l = theme::label(&format!("{}  {what}", if *ok { "✓" } else { "✗" }), &["msg", if *ok { "good" } else { "bad" }], 0.0);
                s.dev_list.append(&l);
            }
            let missing: Vec<&str> = kinds.iter().filter(|(_, ok)| !ok).map(|(w, _)| w.as_str()).collect();
            if missing.is_empty() {
                s.dev_state.set_text("All copied");
                s.dev_state.add_css_class("good");
            } else {
                s.dev_state.set_text(&format!("Missing: {}", missing.join(", ")));
                s.dev_state.remove_css_class("good");
            }
        });
    }

    fn vendor_copy(self: &Rc<Self>) {
        say(&self.dev_msg, "Copying…", false);
        self.dev_again.set_sensitive(false);
        let w = Rc::downgrade(self);
        let sys = Sys { mock: self.sys.mock, root: self.sys.root.clone() };
        background(move || sys.run(&["sudo", "-n", "--", VENDOR_HELPER, "copy"], None), move |(ok, out)| {
            let Some(s) = w.upgrade() else { return };
            s.dev_again.set_sensitive(true);
            if ok {
                say(&s.dev_msg, "Copied. Restart the phone for Wi-Fi and the others to use them.", false);
            } else {
                let why = out.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("it didn't work").to_string();
                say(&s.dev_msg, &format!("Not all copied: {why}"), true);
            }
            s.vendor_refresh();
        });
    }

    // ---- time zone ----

    fn find_guess(self: &Rc<Self>) {
        let w = Rc::downgrade(self);
        let sys = Sys { mock: self.sys.mock, root: self.sys.root.clone() };
        background(
            move || {
                let sim = sys.ims_status();
                ts::guess(&sys.root, sim.as_deref())
            },
            move |g| {
                let Some(s) = w.upgrade() else { return };
                while let Some(c) = s.tz_choices.first_child() {
                    s.tz_choices.remove(&c);
                }
                let Some(g) = g else {
                    s.tz_guess.set_text("Neither a network nor a SIM to guess from.");
                    return;
                };
                // one zone per clock (offsets in mid-January and mid-July), nearest the cell
                // estimate first when the guess had one, else zone.tab's order
                let now = ts::now_secs() as i64;
                let year = 365 * 86400;
                let jan = now - now.rem_euclid(year) + 14 * 86400;
                let zones = ts::distinct_clocks(&g.zones, |z| (zone_offset(z, jan), zone_offset(z, jan + 181 * 86400)));
                s.tz_guess.set_text(&if zones.len() == 1 {
                    format!("From {}: {}", g.source, g.name)
                } else {
                    format!("From {}: {}, {} time zones:", g.source, g.name, zones.len())
                });
                for z in zones.iter().take(6) {
                    let b = button(&format!("{}  ·  {}", zone_text(z), offset_text(zone_offset(z, now))), "");
                    b.set_widget_name(z);
                    let w = Rc::downgrade(&s);
                    let zone = z.clone();
                    b.connect_clicked(move |_| {
                        if let Some(s) = w.upgrade() {
                            s.set_zone(&zone);
                        }
                    });
                    s.tz_choices.append(&b);
                }
                s.mark_current_zone();
            },
        );
    }

    fn mark_current_zone(&self) {
        let cur = ts::current_zone(&self.sys.root);
        let mut c = self.tz_choices.first_child();
        while let Some(w) = c {
            if let Ok(b) = w.clone().downcast::<GlassButton>() {
                b.set_kind(if b.widget_name() == cur { "lit" } else { "" });
            }
            c = w.next_sibling();
        }
    }

    /// as titan-timezone sets it: systemd-timedated (polkit lets the session's user)
    fn set_zone(self: &Rc<Self>, zone: &str) {
        let (ok, err) = self.sys.run(&["timedatectl", "set-timezone", zone], None);
        if ok {
            self.note(Page::Timezone, &zone_text(zone));
            if self.sys.mock {
                self.tz_now.set_text(&format!("Now: {} (mock)", zone_text(zone)));
            } else {
                self.refresh(false);
            }
        } else {
            self.tz_guess.set_text(&err);
        }
    }

    // ---- screen lock ----

    /// Save: true to move on (saved, or nothing to save because one is set)
    fn save_lock(&self) -> bool {
        if titan_auth::kind().is_some() {
            return true;
        }
        let kind = if self.lock_kind_pin.is_active() { Kind::Pin } else { Kind::Password };
        let (a, b) = (self.lock_new1.text().to_string(), self.lock_new2.text().to_string());
        if a.is_empty() && b.is_empty() {
            say(&self.lock_msg, "Type it twice, or Skip", true);
            return false;
        }
        if a != b {
            say(&self.lock_msg, "The two differ", true);
            return false;
        }
        if let Some(why) = kind.check(&a) {
            say(&self.lock_msg, &why, true);
            return false;
        }
        let r = if self.sys.mock {
            self.sys.log(&format!("would set a {}", kind.name()));
            Reply::Ok
        } else {
            titan_auth::set(kind, None, &a)
        };
        let (t, bad) = lock_reply(&r);
        say(&self.lock_msg, &t, bad);
        if r != Reply::Ok {
            return false;
        }
        self.lock_new1.set_text("");
        self.lock_new2.set_text("");
        self.note(Page::Lock, if kind == Kind::Pin { "a PIN" } else { "a password" });
        true
    }

    // ---- radios ----

    /// the switches as quick settings and the apps work them
    fn switch_radio(self: &Rc<Self>, i: usize, on: bool) {
        let cmd: Vec<&str> = match (i, on) {
            (0, true) => vec![LOCATION, "on"],
            (0, false) => vec![LOCATION, "off"],
            (1, true) => vec!["systemctl", "start", "titan-bt", "bluetooth"],
            (1, false) => vec!["systemctl", "stop", "bluetooth", "titan-bt"],
            (2, true) => vec![NET, "cell", "on"],
            _ => vec![NET, "cell", "off"],
        };
        let cmd: Vec<String> = cmd.into_iter().map(str::to_string).collect();
        let w = Rc::downgrade(self);
        let sys = Sys { mock: self.sys.mock, root: self.sys.root.clone() };
        background(
            move || {
                let c: Vec<&str> = cmd.iter().map(String::as_str).collect();
                sys.run(&c, None)
            },
            move |(ok, err)| {
                let Some(s) = w.upgrade() else { return };
                if ok {
                    say(&s.radio_msg, "", false);
                } else {
                    s.radios[i].set_active(!on);
                    say(&s.radio_msg, &err, true);
                }
            },
        );
    }

    // ---- developer access ----

    fn ssh_refresh(self: &Rc<Self>) {
        let w = Rc::downgrade(self);
        let sys = Sys { mock: self.sys.mock, root: self.sys.root.clone() };
        background(move || sys.ssh_status(), move |st| {
            let Some(s) = w.upgrade() else { return };
            let Some(st) = st else {
                s.ssh_state.set_text("SSH's state can't be read here (titan-setup-ssh through sudo).");
                s.ssh_form.set_visible(false);
                return;
            };
            let b = |k: &str| st.get(k).and_then(|v| v.as_bool()).unwrap_or(false);
            let keys = st.get("keys").and_then(|v| v.as_u64()).unwrap_or(0);
            let running = if b("active") { "on" } else { "off" };
            s.ssh_state.set_text(&match keys {
                0 => format!("SSH is {running}. It takes keys only, and this phone has none yet, so no one can log in."),
                n => format!("SSH is {running}, with {n} key{}.", if n == 1 { "" } else { "s" }),
            });
            s.ssh_form.set_visible(b("open"));
            if !b("open") && s.noted(Page::Developer).is_none() {
                s.ssh_msg.set_text("Already set: SSH is managed as root from here on.");
            }
        });
    }

    fn set_keys(&self, keys: Vec<String>, from: &str) {
        self.ssh_found.remove_css_class("bad");
        let text = match keys.len() {
            0 => {
                self.ssh_found.add_css_class("bad");
                format!("No public key in {from}")
            }
            n => format!(
                "{n} key{} from {from}:\n{}",
                if n == 1 { "" } else { "s" },
                keys.iter().map(|k| ts::key_label(k)).collect::<Vec<_>>().join("\n")
            ),
        };
        self.ssh_found.set_text(&text);
        self.ssh_add.set_sensitive(!keys.is_empty());
        self.ssh_keys.replace(keys);
    }

    fn pasted_keys(&self) {
        let buf = self.paste.buffer();
        let text = buf.text(&buf.start_iter(), &buf.end_iter(), false).to_string();
        if text.trim().is_empty() {
            self.set_keys(Vec::new(), "the text");
            self.ssh_found.set_text("");
            return;
        }
        self.set_keys(ts::parse_keys(&text), "the text");
    }

    /// the user's public keys from GitHub (https://github.com/USER.keys), over curl
    fn github_keys(self: &Rc<Self>) {
        let user = self.gh_user.text().trim().to_string();
        if !ts::valid_github_user(&user) {
            self.set_keys(Vec::new(), "that name");
            self.ssh_found.set_text("That isn't a GitHub user name");
            return;
        }
        self.ssh_found.remove_css_class("bad");
        self.ssh_found.set_text("Asking GitHub…");
        let url = format!("https://github.com/{user}.keys");
        let w = Rc::downgrade(self);
        background(move || read_cmd(&["curl", "-fsSL", "--max-time", "15", "--max-filesize", "65536", &url], None), move |(ok, out)| {
            let Some(s) = w.upgrade() else { return };
            if ok {
                s.set_keys(ts::parse_keys(&out), &format!("GitHub ({user})"));
            } else {
                s.set_keys(Vec::new(), "GitHub");
                s.ssh_found.set_text(&format!("GitHub didn't answer: {}", out.lines().last().unwrap_or("")));
            }
        });
    }

    /// *.pub and authorized_keys at the SD card's top level
    fn sd_keys(&self) {
        let mut text = String::new();
        let mut files = 0;
        for e in std::fs::read_dir(SD_CARD).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if (name.ends_with(".pub") || name == "authorized_keys") && e.metadata().is_ok_and(|m| m.is_file() && m.len() < 65536) {
                text += &std::fs::read_to_string(e.path()).unwrap_or_default();
                text.push('\n');
                files += 1;
            }
        }
        if files == 0 {
            self.set_keys(Vec::new(), "the SD card");
            self.ssh_found.set_text(if Path::new(SD_CARD).read_dir().is_ok() { "No .pub file on the SD card" } else { "No SD card" });
            return;
        }
        self.set_keys(ts::parse_keys(&text), "the SD card");
    }

    fn ssh_apply(self: &Rc<Self>, add: bool) {
        let keys = self.ssh_keys.borrow().join("\n");
        if add && keys.is_empty() {
            return;
        }
        let w = Rc::downgrade(self);
        let sys = Sys { mock: self.sys.mock, root: self.sys.root.clone() };
        let n = self.ssh_keys.borrow().len();
        background(
            move || {
                if add {
                    sys.run(&["sudo", "-n", "--", SSH_HELPER, "add"], Some(&keys))
                } else {
                    sys.run(&["sudo", "-n", "--", SSH_HELPER, "off"], None)
                }
            },
            move |(ok, out)| {
                let Some(s) = w.upgrade() else { return };
                if ok {
                    s.note(Page::Developer, &if add { format!("SSH on, {n} key{}", if n == 1 { "" } else { "s" }) } else { "SSH off".to_string() });
                    say(&s.ssh_msg, if add { "Added: SSH is on" } else { "SSH is off" }, false);
                    s.ssh_form.set_visible(false);
                    if !s.sys.mock {
                        s.ssh_refresh();
                    }
                } else {
                    say(&s.ssh_msg, out.trim().trim_start_matches("titan-setup-ssh: "), true);
                }
            },
        );
    }

    // ---- done ----

    fn summary(&self) -> Vec<(String, String)> {
        pages()[1..pages().len() - 1]
            .iter()
            .map(|p| (p.title().to_string(), self.noted(*p).unwrap_or_else(|| "skipped".into())))
            .collect()
    }

    fn fill_done(&self) {
        let lines: Vec<String> = self.summary().iter().map(|(k, v)| format!("{k}: {v}")).collect();
        self.done_list.set_text(&lines.join("\n"));
    }

    /// the marker, then the window goes and Home comes
    fn finish(self: &Rc<Self>) {
        let mut summary = self.summary();
        if let Some(w) = self.noted(Page::Welcome) {
            summary.insert(0, ("Setup".into(), w));
        }
        if self.sys.mock {
            self.sys.log(&format!("would write {} ({} lines)", ts::DONE, summary.len()));
        } else if let Err(e) = ts::mark_done(&self.sys.root, &summary) {
            // without the marker it would come back at the next start: say so, and go anyway
            self.sys.log(&format!("{}: {e}", ts::DONE));
            say(&self.done_msg, &format!("Couldn't note that setup is done ({e}); it will open again next time."), true);
        }
        if let Some(app) = self.win.application() {
            app.quit();
        }
    }
}

fn main() -> glib::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |a: &str| args.iter().any(|x| x == a);
    let mock = has("--mock") || std::env::var("TITAN_SETUP_MOCK").is_ok_and(|v| v == "1");
    let root = PathBuf::from(std::env::var("TITAN_SETUP_ROOT").unwrap_or_else(|_| "/".into()));
    let page = args
        .iter()
        .position(|a| a == "--page")
        .and_then(|i| args.get(i + 1))
        .and_then(|v| v.parse().ok())
        .or_else(|| std::env::var("TITAN_SETUP_PAGE").ok().and_then(|v| v.parse().ok()))
        .unwrap_or(0usize);
    if !has("--force") {
        if let Some(why) = ts::not_wanted(&root, &user_home()) {
            eprintln!("titan-setup: not needed: {why} (--force runs it anyway)");
            // a phone with state needn't be asked again: noted for the shell
            if has("--first-boot") && why.starts_with("the phone has state") && !mock {
                if let Err(e) = ts::mark_done(&root, &[("Setup".into(), why)]) {
                    eprintln!("titan-setup: {}: {e}", ts::DONE);
                }
            }
            return glib::ExitCode::SUCCESS;
        }
    }
    // one copy; the shell shows Home when the copy it started ends, except for this exit
    if !app::single_instance("titan-setup") {
        eprintln!("titan-setup: already running");
        return glib::ExitCode::from(3);
    }
    let windowed = has("--windowed");
    let sys = Rc::new(RefCell::new(Some(Sys { mock, root })));
    app::run("org.titanpocket.setup", None, move |a| {
        let sys = sys.borrow_mut().take().expect("one window");
        let s = Setup::new(a, sys, page);
        if !windowed {
            s.win.fullscreen();
        }
        let win = s.win.clone();
        win.connect_close_request(move |_| {
            let _ = &s;
            glib::Propagation::Proceed
        });
        win
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texts() {
        assert_eq!(zone_text("America/Argentina/Buenos_Aires"), "Buenos Aires (America / Argentina)");
        assert_eq!(zone_text("UTC"), "UTC");
        assert_eq!(offset_text(330), "UTC+5:30");
        assert_eq!(offset_text(-180), "UTC−3");
        // 2026-01-15 and 2026-07-15: Phoenix keeps its clock, Denver doesn't
        let (jan, jul) = (1_768_435_200, 1_784_073_600);
        assert_eq!((zone_offset("America/Denver", jan), zone_offset("America/Denver", jul)), (-420, -360));
        assert_eq!((zone_offset("America/Phoenix", jan), zone_offset("America/Phoenix", jul)), (-420, -420));
        assert_eq!(zone_offset("Asia/Kolkata", jan), 330);
        assert_eq!(lock_reply(&Reply::Ok), ("Saved".into(), false));
        assert!(lock_reply(&Reply::Down("x".into())).1);
        assert_eq!(ALL_PAGES.iter().map(|p| p.name()).collect::<std::collections::HashSet<_>>().len(), ALL_PAGES.len());
        assert_eq!(vendor_summary(&[("Wi-Fi".into(), true), ("GPS".into(), false), ("GPS".into(), true)]), vec![("Wi-Fi".to_string(), true), ("GPS".to_string(), false)]);
    }

    #[test]
    fn mock_runs_nothing() {
        let sys = Sys { mock: true, root: PathBuf::from("/nonexistent") };
        assert_eq!(sys.run(&["/bin/false"], None), (true, String::new()));
        unsafe { std::env::set_var("TITAN_SETUP_RADIOS", "location=0,bt=1,cell=0") };
        assert_eq!(sys.radios(), [false, true, false]);
        unsafe { std::env::set_var("TITAN_SETUP_WIFI", "Home") };
        assert_eq!(sys.wifi(), Ok(Some("Home".into())));
        assert_eq!(sys.ssh_status().unwrap()["open"], serde_json::Value::Bool(true));
    }
}
