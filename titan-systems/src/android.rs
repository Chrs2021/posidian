//! Android's page of titan-systems (main.rs: Other systems, on the Settings page). It manages Waydroid's
//! container through titan-waydroid's daemon, on its control socket (/run/titan/waydroid.sock,
//! group titan; the commands are titan-waydroid's manage.rs), on four tabs:
//! - System: the LineageOS build installed (with Google's services or without) and its date; a
//!   version picker (the versions Waydroid's OTA has: 17.1, 18.1, 20.0, as Android 10, 11, 13);
//!   it checks for a newer build and downloads it, with progress and Cancel (the daemon
//!   downloads, as root, so closing the app doesn't stop it). An older version than installed
//!   needs Android's data erased first (the daemon refuses otherwise).
//! - Running: the container's state; opens Android (titan-comp fades it in) or stops it
//!   (titan-comp ends its session), both on titan-comp's shell socket; and what Android does
//!   while it's away: SurfaceFlinger stopped (nothing draws) or only the display off; and total
//!   immersion: the screen's edges are Android's too, and only back or home held 2 seconds goes
//!   to the Linux Home (titan-comp's android.rs; the daemon keeps `immersive`, titan-comp is told
//!   at once with `android immersive on|off`).
//! - Storage: the space the images, Android's data and its system overlay take; removes the
//!   images or wipes Android's data (a factory reset), each confirmed first.
//! - Properties: Android properties set at its next start (`prop.NAME=VALUE` in the daemon's
//!   settings file).
//! The images and the data can't change while Android runs: the daemon refuses, and the buttons
//! say so.

use gtk::prelude::*;
use gtk::{gio, glib};
use std::{
    cell::{Cell, RefCell},
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    rc::Rc,
    time::Duration,
};
use titan_ui::{
    check::WaterCheck,
    frame::{self, AppWindow, Choice},
    glass::GlassButton,
    nav::NavSlider,
    theme, water,
};

const SOCK: &str = "/run/titan/waydroid.sock";
const SYSTEM_ICON: &str = "M8 3h8a1 1 0 0 1 1 1v16a1 1 0 0 1-1 1H8a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1zM11 18h2";
const RUN_ICON: &str = "M12 3v8M7.5 6.5a7 7 0 1 0 9 0";
const DISK_ICON: &str = "M4 6h16v12H4zM4 13h16M8 16h.01";
const PROPS_ICON: &str = "M5 7h14M5 12h14M5 17h14M9 5v4M15 10v4M11 15v4";
const TABS: [(&str, &str); 4] = [("System", SYSTEM_ICON), ("Running", RUN_ICON), ("Storage", DISK_ICON), ("Properties", PROPS_ICON)];
/// Waydroid's system images: with Google's services (apps' push needs them) or without
const TYPES: [(&str, &str); 2] = [("GAPPS", "With Google"), ("VANILLA", "Without Google")];
/// while Android is faded out (titan-waydroid's daemon.rs, `headless=`)
/// (stop-sf first, until 2026-11-29: in the container SurfaceFlinger doesn't stop, and Android froze)
const MODES: [(&str, &str); 2] = [("sleep", "Screen off only"), ("stop-sf", "Stop drawing (doesn't work yet)")];
const POLL_MS: u64 = 3000;
const POLL_BUSY_MS: u64 = 700;

const CSS: &str = "
.android .value { font-size: 18px; color: rgba(255, 255, 255, 0.85); }
.android .note { font-size: 16px; color: rgba(255, 255, 255, 0.75); }
.android .bad { color: #FF8C80; }
.android progressbar trough { min-height: 10px; border-radius: 5px; }
.android progressbar progress { min-height: 10px; border-radius: 5px; background: #7FD8FF; }
.android entry { min-height: 50px; font-size: 18px; }
";

// ---- the daemon and the compositor ----

fn sock() -> String {
    std::env::var("TITAN_WAYDROID_SOCK").unwrap_or_else(|_| SOCK.into())
}

/// the daemon's answer: `ok [TEXT]` or `err WHY`
fn parse_reply(a: &str) -> Result<String, String> {
    let a = a.trim_end();
    if a == "ok" {
        Ok(String::new())
    } else if let Some(r) = a.strip_prefix("ok ") {
        Ok(r.to_string())
    } else if let Some(e) = a.strip_prefix("err ") {
        Err(e.to_string())
    } else if a.is_empty() {
        Err("no answer from Android's service".into())
    } else {
        Err(a.to_string())
    }
}

/// one line to the daemon (blocking: run off the main thread)
fn ask(line: &str, timeout_s: u64) -> Result<String, String> {
    let s = UnixStream::connect(sock()).map_err(|e| format!("Android's service isn't running ({e})"))?;
    s.set_read_timeout(Some(Duration::from_secs(timeout_s))).ok();
    (&s).write_all(format!("{line}\n").as_bytes()).map_err(|e| e.to_string())?;
    let mut a = String::new();
    BufReader::new(&s).read_line(&mut a).map_err(|e| e.to_string())?;
    parse_reply(&a)
}

/// a line to titan-comp's shell socket (`android show`, `android stop`): it owns Android's session
fn comp(line: &str) -> Result<(), String> {
    let p = std::env::var("TITAN_COMP_SHELL_SOCK")
        .unwrap_or_else(|_| format!("{}/titan-comp.sock", std::env::var("XDG_RUNTIME_DIR").unwrap_or_default()));
    let mut s = UnixStream::connect(&p).map_err(|e| format!("the compositor: {e}"))?;
    s.write_all(format!("{line}\n").as_bytes()).map_err(|e| e.to_string())
}

// ---- what the daemon says, as text ----

#[derive(Debug, Clone, Default, PartialEq)]
struct Job {
    running: bool,
    what: String,
    got: u64,
    total: u64,
    error: String,
    finished: u64,
}

#[derive(Debug, Clone, Default, PartialEq)]
struct Info {
    state: String,
    running: bool,
    images_ready: bool,
    system_type: String,
    system_version: String,
    system_filename: String,
    system_datetime: u64,
    vendor_datetime: u64,
    image_bytes: u64,
    headless: String,
    immersive: bool,
    props: Vec<(String, String)>,
    job: Job,
}

fn parse_info(json: &str) -> Result<Info, String> {
    let v: serde_json::Value = serde_json::from_str(json).map_err(|e| format!("info: {e}"))?;
    let s = |k: &str| v[k].as_str().unwrap_or("").to_string();
    let n = |k: &str| v[k].as_u64().unwrap_or(0);
    let j = &v["job"];
    let mut props: Vec<(String, String)> = v["props"]
        .as_object()
        .map(|m| m.iter().map(|(k, x)| (k.clone(), x.as_str().unwrap_or("").to_string())).collect())
        .unwrap_or_default();
    props.sort();
    Ok(Info {
        state: s("state"),
        running: v["running"].as_bool().unwrap_or(false),
        images_ready: v["images_ready"].as_bool().unwrap_or(false),
        system_type: s("system_type"),
        system_version: s("system_version"),
        system_filename: s("system_filename"),
        system_datetime: n("system_datetime"),
        vendor_datetime: n("vendor_datetime"),
        image_bytes: v["images"]["system"].as_u64().unwrap_or(0) + v["images"]["vendor"].as_u64().unwrap_or(0),
        headless: s("headless"),
        immersive: v["immersive"].as_bool().unwrap_or(false),
        props,
        job: Job {
            running: j["running"].as_bool().unwrap_or(false),
            what: j["what"].as_str().unwrap_or("").to_string(),
            got: j["got"].as_u64().unwrap_or(0),
            total: j["total"].as_u64().unwrap_or(0),
            error: j["error"].as_str().unwrap_or("").to_string(),
            finished: j["finished"].as_u64().unwrap_or(0),
        },
    })
}

fn human_bytes(n: u64) -> String {
    const U: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if n < 1024 {
        return format!("{n} B");
    }
    let mut v = n as f64 / 1024.0;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if v >= 100.0 { format!("{v:.0} {}", U[i]) } else { format!("{v:.1} {}", U[i]) }
}

/// a Unix time as a date (UTC), yyyy-mm-dd (Howard Hinnant's days-to-civil)
fn date(t: u64) -> String {
    let z = (t / 86400) as i64 + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Android's version for a LineageOS one
fn android_of(lineage: &str) -> Option<&'static str> {
    Some(match lineage.split('.').next()? {
        "17" => "10",
        "18" => "11",
        "19" => "12",
        "20" => "13",
        "21" => "14",
        "22" => "15",
        "23" => "16",
        _ => return None,
    })
}

/// a version's choice label: "Android 13" (LineageOS 20.0), or the LineageOS version
fn version_label(v: &str) -> String {
    match android_of(v) {
        Some(a) => format!("Android {a}"),
        None => format!("LineageOS {v}"),
    }
}

/// the server's versions (`versions TYPE`): (version, newest build's datetime, size), newest first
fn parse_versions(json: &str) -> Vec<(String, u64, u64)> {
    let Ok(serde_json::Value::Array(a)) = serde_json::from_str::<serde_json::Value>(json) else { return Vec::new() };
    a.iter()
        .filter_map(|r| Some((r["version"].as_str()?.to_string(), r["datetime"].as_u64().unwrap_or(0), r["size"].as_u64().unwrap_or(0))))
        .filter(|(v, _, _)| !v.is_empty())
        .collect()
}

fn version_key(v: &str) -> Vec<u32> {
    v.split('.').map(|n| n.parse().unwrap_or(0)).collect()
}

/// "lineage-20.0-20250809-GAPPS-waydroid_arm64-system.zip" -> "LineageOS 20.0 (Android 13)"
fn build_text(filename: &str) -> String {
    let mut it = filename.split('-');
    match (it.next(), it.next()) {
        (Some("lineage"), Some(v)) => match android_of(v) {
            Some(a) => format!("LineageOS {v} (Android {a})"),
            None => format!("LineageOS {v}"),
        },
        _ if filename.is_empty() => "Unknown build".into(),
        _ => filename.to_string(),
    }
}

fn type_text(t: &str) -> &'static str {
    match t {
        "GAPPS" => "with Google's services",
        "VANILLA" => "without Google's services",
        _ => "",
    }
}

/// the container's state, as the header says it
fn state_text(i: &Info) -> String {
    if i.job.running {
        return "Updating Android".into();
    }
    if !i.images_ready {
        return "Not installed".into();
    }
    match i.state.as_str() {
        "RUNNING" if i.running => "Running".into(),
        "RUNNING" => "Running (not from this session)".into(),
        "FROZEN" => "Paused".into(),
        "STOPPED" | "" => "Stopped".into(),
        s => s.to_lowercase(),
    }
}

/// the download's line under the progress bar
fn job_text(j: &Job) -> String {
    if j.total > 0 {
        let pct = j.got * 100 / j.total;
        format!("{}: {} of {} ({pct}%)", j.what, human_bytes(j.got), human_bytes(j.total))
    } else if j.got > 0 {
        format!("{}: {}", j.what, human_bytes(j.got))
    } else {
        j.what.clone()
    }
}

/// what a check found
fn check_text(json: &str, installed: bool) -> String {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(json) else { return "The update server's answer wasn't readable".into() };
    let size = |k: &str| v[k]["size"].as_u64().unwrap_or(0);
    let (s, ven) = (!v["system"].is_null(), !v["vendor"].is_null());
    if !s && !ven {
        return if installed { "Up to date".into() } else { "Nothing to download".into() };
    }
    let mut parts = Vec::new();
    if s {
        let f = v["system"]["filename"].as_str().unwrap_or("");
        let d = v["system"]["datetime"].as_u64().unwrap_or(0);
        parts.push(format!("{}, {}", build_text(f), date(d)));
    }
    if ven {
        parts.push("vendor image".into());
    }
    format!("{} available: {} ({})", if installed { "Update" } else { "Android" }, parts.join(" and "), human_bytes(size("system") + size("vendor")))
}

// ---- the window ----

fn page() -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Vertical, 10);
    b.set_margin_bottom(14);
    b
}

fn value_row(text: &str) -> (gtk::Box, gtk::Label) {
    let v = theme::label("", &["value"], 1.0);
    v.set_hexpand(true);
    v.set_ellipsize(gtk::pango::EllipsizeMode::End);
    (frame::row(text, Some(v.upcast_ref()), None), v)
}

fn note(text: &str) -> gtk::Label {
    let l = theme::label(text, &["note"], 0.0);
    l.set_wrap(true);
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

pub struct Android {
    win: AppWindow,
    /// the page: its tabs and their stack (main.rs shows it)
    pub root: gtk::Box,
    /// its state in a few words (the list's row, the header while shown), and who's told
    status: RefCell<String>,
    on_status: RefCell<Option<Box<dyn Fn()>>>,
    info: RefCell<Info>,
    // System
    build: gtk::Label,
    built: gtk::Label,
    kind: Choice,
    /// the version picker, made once the server's list is in (ver_box holds it)
    ver_box: gtk::Box,
    ver_choice: RefCell<Option<Choice>>,
    versions: RefCell<Vec<(String, u64, u64)>>,
    ver_note: gtk::Label,
    check: GlassButton,
    download: GlassButton,
    cancel: GlassButton,
    progress: gtk::ProgressBar,
    sys_msg: gtk::Label,
    /// the last job seen ending (its `finished`), so its result is said once
    seen_finish: Cell<u64>,
    // Running
    state: gtk::Label,
    pids: gtk::Label,
    open: GlassButton,
    stop: GlassButton,
    mode: Choice,
    immersive: WaterCheck,
    run_msg: gtk::Label,
    // Storage
    images: gtk::Label,
    data: gtk::Label,
    overlay: gtk::Label,
    remove: GlassButton,
    wipe: GlassButton,
    store_msg: gtk::Label,
    // Properties
    prop_list: gtk::Box,
    prop_name: gtk::Entry,
    prop_value: gtk::Entry,
    prop_msg: gtk::Label,
    shown_props: RefCell<Vec<(String, String)>>,
    nav: NavSlider,
    /// a request is out: the poll waits
    asking: Cell<bool>,
    weak: RefCell<std::rc::Weak<Android>>,
}

impl Android {
    pub fn new(win: &AppWindow) -> Rc<Self> {
        let win = win.clone();
        theme::add_css(&WidgetExt::display(&win), CSS);
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.add_css_class("android");
        let nav = NavSlider::new(&TABS, 0);
        let stack = gtk::Stack::new();
        stack.set_transition_type(gtk::StackTransitionType::Crossfade);
        stack.set_vexpand(true);

        // ---- System ----
        let sys = page();
        let (p, inner) = water::panel((10, 18, 12, 18), 6);
        let (r, build) = value_row("Installed");
        inner.append(&r);
        let (r, built) = value_row("Built");
        inner.append(&r);
        sys.append(&p);
        let (p, inner) = water::panel((10, 18, 12, 18), 10);
        inner.append(&frame::section("Get Android"));
        let kind = Choice::new(&[TYPES[0].1, TYPES[1].1], 0, true, 48, 16);
        inner.append(&kind);
        inner.append(&note("Google's services let apps get their notifications through Google. Changing it downloads the whole system image again; Android's apps and data stay."));
        inner.append(&frame::section("Version"));
        let ver_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        inner.append(&ver_box);
        let ver_note = note("Asking the update server for its versions…");
        inner.append(&ver_note);
        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        buttons.set_homogeneous(true);
        let check = GlassButton::new(Some("Check")).with_height(54);
        let download = GlassButton::new(Some("Download")).with_height(54).with_kind("suggested");
        buttons.append(&check);
        buttons.append(&download);
        inner.append(&buttons);
        let progress = gtk::ProgressBar::new();
        progress.set_visible(false);
        inner.append(&progress);
        let cancel = GlassButton::new(Some("Cancel")).with_height(50);
        cancel.set_visible(false);
        inner.append(&cancel);
        let sys_msg = note("");
        inner.append(&sys_msg);
        sys.append(&p);

        // ---- Running ----
        let run = page();
        let (p, inner) = water::panel((10, 18, 12, 18), 6);
        let (r, state) = value_row("State");
        inner.append(&r);
        let (r, pids) = value_row("Android's system");
        inner.append(&r);
        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        buttons.set_homogeneous(true);
        let open = GlassButton::new(Some("Open")).with_height(54).with_kind("suggested");
        let stop = GlassButton::new(Some("Stop")).with_height(54).with_kind("destructive");
        buttons.append(&open);
        buttons.append(&stop);
        inner.append(&buttons);
        let run_msg = note("");
        inner.append(&run_msg);
        run.append(&p);
        let (p, inner) = water::panel((10, 18, 12, 18), 10);
        inner.append(&frame::section("While Android is away"));
        let mode = Choice::new(&[MODES[0].1, MODES[1].1], 0, true, 48, 16);
        inner.append(&mode);
        inner.append(&note("Stop drawing: Android's compositor (SurfaceFlinger) is stopped while it's faded out, so nothing draws; notifications keep coming. Screen off only: it idles instead, and comes back quicker. Taken the next time Android goes away."));
        run.append(&p);
        let (p, inner) = water::panel((10, 18, 12, 18), 10);
        let immersive = WaterCheck::new(
            "Total immersion",
            "Swipes at the screen's edges stay in Android. Hold back or home for 2 seconds to return to the Linux Home.",
            false,
        );
        inner.append(&immersive);
        run.append(&p);

        // ---- Storage ----
        let store = page();
        let (p, inner) = water::panel((10, 18, 12, 18), 6);
        let (r, images) = value_row("System images");
        inner.append(&r);
        let (r, data) = value_row("Apps and data");
        inner.append(&r);
        let (r, overlay) = value_row("System changes");
        inner.append(&r);
        store.append(&p);
        let (p, inner) = water::panel((10, 18, 12, 18), 10);
        let remove = GlassButton::new(Some("Remove system images")).with_height(54);
        let wipe = GlassButton::new(Some("Erase Android's data")).with_height(54).with_kind("destructive");
        inner.append(&remove);
        inner.append(&note("Removing the images frees their space; Android won't start until it's downloaded again. Apps and data stay."));
        inner.append(&wipe);
        inner.append(&note("Erasing is a factory reset: every app, account and file inside Android is deleted."));
        let store_msg = note("");
        inner.append(&store_msg);
        store.append(&p);

        // ---- Properties ----
        let props = page();
        let (p, inner) = water::panel((10, 18, 12, 18), 8);
        inner.append(&frame::section("Set at Android's next start"));
        let prop_list = gtk::Box::new(gtk::Orientation::Vertical, 6);
        inner.append(&prop_list);
        props.append(&p);
        let (p, inner) = water::panel((10, 18, 12, 18), 8);
        inner.append(&frame::section("Add or change"));
        let prop_name = gtk::Entry::new();
        prop_name.set_placeholder_text(Some("Name, e.g. ro.sf.lcd_density"));
        prop_name.set_input_hints(gtk::InputHints::NO_SPELLCHECK | gtk::InputHints::LOWERCASE);
        inner.append(&prop_name);
        let prop_value = gtk::Entry::new();
        prop_value.set_placeholder_text(Some("Value (empty: remove it)"));
        prop_value.set_input_hints(gtk::InputHints::NO_SPELLCHECK);
        inner.append(&prop_value);
        let set = GlassButton::new(Some("Save")).with_height(52).with_kind("suggested");
        set.set_halign(gtk::Align::End);
        inner.append(&set);
        let prop_msg = note("");
        inner.append(&prop_msg);
        props.append(&p);

        for (i, pg) in [&sys, &run, &store, &props].into_iter().enumerate() {
            stack.add_named(&frame::scroll(pg, water::ACCENT), Some(TABS[i].0));
        }
        root.append(&nav);
        root.append(&stack);

        let a = Rc::new(Android {
            win,
            root,
            status: RefCell::new("…".into()),
            on_status: RefCell::new(None),
            info: RefCell::new(Info::default()),
            build,
            built,
            kind,
            ver_box,
            ver_choice: RefCell::new(None),
            versions: RefCell::new(Vec::new()),
            ver_note,
            check,
            download,
            cancel,
            progress,
            sys_msg,
            seen_finish: Cell::new(0),
            state,
            pids,
            open,
            stop,
            mode,
            immersive,
            run_msg,
            images,
            data,
            overlay,
            remove,
            wipe,
            store_msg,
            prop_list,
            prop_name,
            prop_value,
            prop_msg,
            shown_props: RefCell::new(Vec::new()),
            nav,
            asking: Cell::new(false),
            weak: RefCell::new(std::rc::Weak::new()),
        });
        a.weak.replace(Rc::downgrade(&a));
        let st = stack.clone();
        let w = a.me();
        a.nav.connect_changed(move |_, i| {
            st.set_visible_child_name(TABS[i].0);
            if let Some(a) = w.upgrade() {
                match i {
                    1 => a.load_pids(),
                    2 => a.load_sizes(),
                    _ => {}
                }
            }
        });
        macro_rules! on {
            ($btn:expr, $f:ident) => {{
                let w = a.me();
                $btn.connect_clicked(move |_| {
                    if let Some(a) = w.upgrade() {
                        a.$f();
                    }
                });
            }};
        }
        on!(a.check, on_check);
        on!(a.download, on_download);
        on!(a.cancel, on_cancel);
        on!(a.open, on_open);
        on!(a.stop, on_stop);
        on!(a.remove, on_remove);
        on!(a.wipe, on_wipe);
        on!(set, on_set_prop);
        let w = a.me();
        a.prop_value.connect_activate(move |_| {
            if let Some(a) = w.upgrade() {
                a.on_set_prop();
            }
        });
        let w = a.me();
        a.kind.connect_changed(move |_, _| {
            if let Some(a) = w.upgrade() {
                a.load_versions();
            }
        });
        let w = a.me();
        a.mode.connect_changed(move |_, i| {
            if let Some(a) = w.upgrade() {
                a.request(&format!("headless-mode {}", MODES[i].0), &a.run_msg.clone(), "Saved", false);
            }
        });
        let w = a.me();
        a.immersive.connect_toggled(move |_, on| {
            if let Some(a) = w.upgrade() {
                // titan-comp at once (if it runs Android now), the daemon for the next start
                let _ = comp(if on { "android immersive on" } else { "android immersive off" });
                a.request(if on { "immersive on" } else { "immersive off" }, &a.run_msg.clone(), "Saved", false);
            }
        });
        a.poll();
        a.load_versions();
        a
    }

    /// the server's versions for the chosen type, as the picker
    fn load_versions(&self) {
        let t = self.system_type();
        self.send(format!("versions {t}"), 30, move |a, r| match r {
            Ok(j) => {
                let list = parse_versions(&j);
                if list.is_empty() {
                    say(&a.ver_note, "The update server listed no versions", true);
                    return;
                }
                a.show_versions(list);
            }
            Err(e) => say(&a.ver_note, &format!("Couldn't get the versions: {e}"), true),
        });
    }

    fn show_versions(&self, list: Vec<(String, u64, u64)>) {
        // the installed one chosen, else what was chosen, else the newest
        let want = {
            let i = self.info.borrow();
            let picked = self.selected_version();
            if i.images_ready && !i.system_version.is_empty() { Some(i.system_version.clone()) } else { picked }
        };
        let at = want.and_then(|w| list.iter().position(|(v, _, _)| *v == w)).unwrap_or(0);
        while let Some(c) = self.ver_box.first_child() {
            self.ver_box.remove(&c);
        }
        let labels: Vec<String> = list.iter().map(|(v, _, _)| version_label(v)).collect();
        let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
        let ch = Choice::new(&refs, at, true, 48, 16);
        let w = self.me();
        ch.connect_changed(move |_, _| {
            if let Some(a) = w.upgrade() {
                a.version_changed();
            }
        });
        self.ver_box.append(&ch);
        self.ver_choice.replace(Some(ch));
        self.versions.replace(list);
        self.version_changed();
    }

    /// the version picked (None before the list is in)
    fn selected_version(&self) -> Option<String> {
        let i = self.ver_choice.borrow().as_ref()?.selected();
        self.versions.borrow().get(i).map(|v| v.0.clone())
    }

    /// the note under the picker and the download button, for the version picked
    fn version_changed(&self) {
        let Some(v) = self.selected_version() else { return };
        let vs = self.versions.borrow();
        let Some((_, dt, size)) = vs.iter().find(|x| x.0 == v) else { return };
        say(&self.ver_note, &format!("LineageOS {v}, newest build {} ({})", date(*dt), human_bytes(*size)), false);
        drop(vs);
        self.update_download_label();
    }

    /// Download (nothing installed), Update (the same version and type), Install (another)
    fn update_download_label(&self) {
        let i = self.info.borrow();
        let same = i.system_version == self.selected_version().unwrap_or_default() && i.system_type == self.system_type();
        self.download.set_label(Some(if !i.images_ready {
            "Download"
        } else if same {
            "Update"
        } else {
            "Install"
        }));
    }

    pub fn status(&self) -> String {
        self.status.borrow().clone()
    }

    /// `f` each time the status changes
    pub fn on_status(&self, f: impl Fn() + 'static) {
        self.on_status.replace(Some(Box::new(f)));
    }

    fn set_status(&self, s: &str) {
        if *self.status.borrow() != s {
            self.status.replace(s.to_string());
            if let Some(f) = &*self.on_status.borrow() {
                f();
            }
        }
    }

    fn me(&self) -> std::rc::Weak<Android> {
        self.weak.borrow().clone()
    }

    /// `line` to the daemon off the main thread, then `done` with its answer here
    fn send(&self, line: String, timeout_s: u64, done: impl FnOnce(&Rc<Android>, Result<String, String>) + 'static) {
        let w = self.me();
        glib::spawn_future_local(async move {
            let r = gio::spawn_blocking(move || ask(&line, timeout_s)).await.unwrap_or_else(|_| Err("failed".into()));
            if let Some(a) = w.upgrade() {
                done(&a, r);
            }
        });
    }

    /// a command whose answer is just said in `label` (and the state refreshed)
    fn request(&self, line: &str, label: &gtk::Label, ok_text: &'static str, sizes_after: bool) {
        let label = label.clone();
        say(&label, "…", false);
        self.send(line.to_string(), 120, move |a, r| {
            match r {
                Ok(_) => say(&label, ok_text, false),
                Err(e) => say(&label, &e, true),
            }
            a.refresh();
            if sizes_after {
                a.load_sizes();
            }
        });
    }

    fn poll(self: &Rc<Self>) {
        self.refresh();
        let w = self.me();
        glib::timeout_add_local_once(Duration::from_millis(POLL_MS), move || {
            if let Some(a) = w.upgrade() {
                a.poll_again();
            }
        });
    }

    /// polls faster while a download runs
    fn poll_again(self: &Rc<Self>) {
        if !self.asking.get() {
            self.refresh();
        }
        let ms = if self.info.borrow().job.running { POLL_BUSY_MS } else { POLL_MS };
        let w = self.me();
        glib::timeout_add_local_once(Duration::from_millis(ms), move || {
            if let Some(a) = w.upgrade() {
                a.poll_again();
            }
        });
    }

    fn refresh(&self) {
        self.asking.set(true);
        self.send("info".into(), 5, |a, r| {
            a.asking.set(false);
            match r.and_then(|j| parse_info(&j)) {
                Ok(i) => a.show(i),
                Err(e) => {
                    a.set_status("Android's service isn't answering");
                    say(&a.sys_msg, &e, true);
                }
            }
        });
    }

    fn show(&self, i: Info) {
        self.set_status(&state_text(&i));
        let installed = i.images_ready;
        if installed {
            let t = type_text(&i.system_type);
            self.build.set_text(&if t.is_empty() { build_text(&i.system_filename) } else { format!("{}, {t}", build_text(&i.system_filename)) });
            self.built.set_text(&date(i.system_datetime));
        } else {
            self.build.set_text("Nothing yet");
            self.built.set_text("—");
        }
        if let Some(k) = TYPES.iter().position(|t| t.0 == i.system_type) {
            if self.info.borrow().system_type != i.system_type {
                self.kind.set_selected(k);
            }
        }
        let up = i.state != "STOPPED" && !i.state.is_empty();
        let busy = i.job.running;
        self.download.set_sensitive(!busy && !up && self.ver_choice.borrow().is_some());
        self.check.set_sensitive(!busy);
        self.cancel.set_visible(busy);
        self.progress.set_visible(busy);
        if busy {
            if i.job.total > 0 {
                self.progress.set_fraction(i.job.got as f64 / i.job.total as f64);
            } else {
                self.progress.pulse();
            }
            say(&self.sys_msg, &job_text(&i.job), false);
        } else if i.job.finished != 0 && i.job.finished != self.seen_finish.get() {
            // the download just ended (or ended while the app was closed: said once)
            self.seen_finish.set(i.job.finished);
            if i.job.error.is_empty() {
                say(&self.sys_msg, "Android is up to date", false);
            } else if i.job.error == "cancelled" {
                say(&self.sys_msg, "Cancelled", false);
            } else {
                say(&self.sys_msg, &format!("The download failed: {}", i.job.error), true);
            }
        } else if up && !busy && self.sys_msg.text().is_empty() {
            say(&self.sys_msg, "Stop Android to update it", false);
        }

        self.state.set_text(&state_text(&i));
        self.open.set_sensitive(installed && !busy);
        self.stop.set_sensitive(up);
        if let Some(m) = MODES.iter().position(|m| m.0 == i.headless) {
            if self.mode.selected() != m {
                self.mode.set_selected(m);
            }
        }
        if self.immersive.is_active() != i.immersive {
            self.immersive.set_active(i.immersive);
        }
        if !up {
            self.pids.set_text("—");
        }

        self.images.set_text(&human_bytes(i.image_bytes));
        self.remove.set_sensitive(installed && !up && !busy);
        self.wipe.set_sensitive(!up && !busy);

        if *self.shown_props.borrow() != i.props {
            self.show_props(&i.props);
        }
        // a version newly installed: the picker follows it
        let new_version = i.images_ready && i.system_version != self.info.borrow().system_version;
        let v = i.system_version.clone();
        self.info.replace(i);
        if new_version {
            let at = self.versions.borrow().iter().position(|x| x.0 == v);
            if let (Some(at), Some(ch)) = (at, self.ver_choice.borrow().as_ref()) {
                ch.set_selected(at);
            }
        }
        self.update_download_label();
    }

    fn show_props(&self, props: &[(String, String)]) {
        while let Some(c) = self.prop_list.first_child() {
            self.prop_list.remove(&c);
        }
        if props.is_empty() {
            self.prop_list.append(&note("None: Android starts with titan-waydroid's own."));
        }
        for (k, v) in props {
            let edit = GlassButton::new(Some("Edit")).with_height(44).with_text_size(16);
            let r = frame::row(k, Some(edit.upcast_ref()), Some(v));
            let (w, k2, v2) = (self.me(), k.clone(), v.clone());
            edit.connect_clicked(move |_| {
                if let Some(a) = w.upgrade() {
                    a.prop_name.set_text(&k2);
                    a.prop_value.set_text(&v2);
                    a.prop_value.grab_focus();
                }
            });
            self.prop_list.append(&r);
        }
        self.shown_props.replace(props.to_vec());
    }

    fn load_pids(&self) {
        let st = self.info.borrow().state.clone();
        if st != "RUNNING" {
            return;
        }
        self.send("pids".into(), 10, |a, r| {
            // "system_server N surfaceflinger M (running)"
            a.pids.set_text(&match r {
                Ok(t) => {
                    let w: Vec<&str> = t.split_whitespace().collect();
                    let ss = w.get(1).is_some_and(|p| p.parse::<u32>().is_ok());
                    let sf = w.get(3).is_some_and(|p| p.parse::<u32>().is_ok());
                    match (ss, sf) {
                        (true, true) => "Up, drawing".to_string(),
                        (true, false) => "Up, not drawing".to_string(),
                        (false, _) => "Starting".to_string(),
                    }
                }
                Err(e) => e,
            });
        });
    }

    fn load_sizes(&self) {
        say(&self.store_msg, "", false);
        for l in [&self.data, &self.overlay] {
            l.set_text("…");
        }
        self.send("sizes".into(), 120, |a, r| match r.and_then(|j| serde_json::from_str::<serde_json::Value>(&j).map_err(|e| e.to_string())) {
            Ok(v) => {
                a.images.set_text(&human_bytes(v["images"].as_u64().unwrap_or(0)));
                a.data.set_text(&human_bytes(v["data"].as_u64().unwrap_or(0)));
                a.overlay.set_text(&human_bytes(v["overlay"].as_u64().unwrap_or(0)));
            }
            Err(e) => say(&a.store_msg, &e, true),
        });
    }

    fn system_type(&self) -> &'static str {
        TYPES[self.kind.selected().min(TYPES.len() - 1)].0
    }

    /// "TYPE [VERSION]" for the daemon
    fn target(&self) -> String {
        match self.selected_version() {
            Some(v) => format!("{} {v}", self.system_type()),
            None => self.system_type().to_string(),
        }
    }

    fn on_check(&self) {
        say(&self.sys_msg, "Asking Waydroid's update server…", false);
        self.check.set_sensitive(false);
        let installed = {
            let i = self.info.borrow();
            i.images_ready && i.system_type == self.system_type() && Some(i.system_version.clone()) == self.selected_version()
        };
        self.send(format!("check {}", self.target()), 60, move |a, r| {
            a.check.set_sensitive(true);
            match r {
                Ok(j) => say(&a.sys_msg, &check_text(&j, installed), false),
                Err(e) => say(&a.sys_msg, &format!("Couldn't check: {e}"), true),
            }
        });
    }

    fn on_download(&self) {
        let (t, v) = (self.system_type(), self.selected_version().unwrap_or_default());
        let (installed, have_t, have_v) = {
            let i = self.info.borrow();
            (i.images_ready, i.system_type.clone(), i.system_version.clone())
        };
        let go = {
            let w = self.me();
            move || {
                if let Some(a) = w.upgrade() {
                    a.download.set_sensitive(false);
                    a.request(&format!("update {}", a.target()), &a.sys_msg.clone(), "Downloading…", false);
                }
            }
        };
        if !installed || (have_t == t && have_v == v) {
            go();
        } else if !have_v.is_empty() && version_key(&v) < version_key(&have_v) {
            self.win.confirm(
                &format!("Go back to {}?", version_label(&v)),
                &format!("An older Android can't use {}'s apps and data: erase Android's data first (Storage), then install.", version_label(&have_v)),
                "Install",
                true,
                go,
            );
        } else if have_v != v {
            self.win.confirm(
                &format!("Move to {}?", version_label(&v)),
                "Both images (about 1.5 GB) are downloaded. Android updates its apps and data at the next start, and can't go back to the older version with them.",
                "Install",
                false,
                go,
            );
        } else {
            self.win.confirm(
                "Switch Android's system?",
                "The whole system image (about 1 GB) is downloaded again. Apps and data inside Android stay.",
                "Download",
                false,
                go,
            );
        }
    }

    fn on_cancel(&self) {
        self.request("cancel", &self.sys_msg.clone(), "Cancelling…", false);
    }

    fn on_open(&self) {
        match comp("android show") {
            Ok(()) => say(&self.run_msg, "", false),
            Err(e) => say(&self.run_msg, &e, true),
        }
    }

    fn on_stop(&self) {
        let w = self.me();
        self.win.confirm("Stop Android?", "Its apps close and its notifications stop until it's opened again.", "Stop", true, move || {
            let Some(a) = w.upgrade() else { return };
            // titan-comp ends its session (the daemon then stops the container); a container no
            // session holds is stopped by the daemon directly
            let r = if a.info.borrow().running { comp("android stop") } else { Err(String::new()) };
            match r {
                Ok(()) => say(&a.run_msg, "Stopping…", false),
                Err(_) => a.request("stop", &a.run_msg.clone(), "Stopped", false),
            }
        });
    }

    fn on_remove(&self) {
        let w = self.me();
        self.win.confirm(
            "Remove Android's system images?",
            "About 1 GB is freed. Android won't start until it's downloaded again; apps and data stay.",
            "Remove",
            true,
            move || {
                if let Some(a) = w.upgrade() {
                    a.request("remove-images", &a.store_msg.clone(), "Removed", true);
                }
            },
        );
    }

    fn on_wipe(&self) {
        let w = self.me();
        self.win.confirm(
            "Erase everything in Android?",
            "Every app, account, setting and file inside Android is deleted. This can't be undone.",
            "Erase",
            true,
            move || {
                if let Some(a) = w.upgrade() {
                    a.request("wipe-data", &a.store_msg.clone(), "Erased: Android starts fresh next time", true);
                }
            },
        );
    }

    fn on_set_prop(&self) {
        let (n, v) = (self.prop_name.text().trim().to_string(), self.prop_value.text().trim().to_string());
        if n.is_empty() {
            say(&self.prop_msg, "Give the property's name", true);
            return;
        }
        let line = if v.is_empty() { format!("prop {n}") } else { format!("prop {n} {v}") };
        let msg = self.prop_msg.clone();
        say(&msg, "…", false);
        self.send(line, 10, move |a, r| {
            match r {
                Ok(_) => {
                    say(&msg, if v.is_empty() { "Removed: taken at Android's next start" } else { "Saved: taken at Android's next start" }, false);
                    a.prop_name.set_text("");
                    a.prop_value.set_text("");
                }
                Err(e) => say(&msg, &e, true),
            }
            a.refresh();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replies() {
        assert_eq!(parse_reply("ok\n"), Ok(String::new()));
        assert_eq!(parse_reply("ok started\n"), Ok("started".into()));
        assert_eq!(parse_reply("err Android is running: stop it first\n"), Err("Android is running: stop it first".into()));
        assert!(parse_reply("").is_err());
    }

    #[test]
    fn info_and_texts() {
        let j = r#"{"state":"STOPPED","running":false,"images_ready":true,"system_type":"GAPPS",
            "system_filename":"lineage-20.0-20250809-GAPPS-waydroid_arm64-system.zip","system_datetime":1754697600,
            "vendor_filename":"","vendor_datetime":0,"images":{"system":1000,"vendor":24},"headless":"sleep",
            "props":{"ro.sf.lcd_density":"260","a.b":"1"},
            "job":{"running":true,"what":"Android system","got":536870912,"total":1073741824,"error":"","finished":0}}"#;
        let i = parse_info(j).unwrap();
        assert_eq!(i.image_bytes, 1024);
        assert_eq!(i.props, vec![("a.b".into(), "1".into()), ("ro.sf.lcd_density".into(), "260".into())]);
        assert_eq!(state_text(&i), "Updating Android");
        assert_eq!(job_text(&i.job), "Android system: 512 MB of 1.0 GB (50%)");
        assert_eq!(build_text(&i.system_filename), "LineageOS 20.0 (Android 13)");
        assert_eq!(build_text(""), "Unknown build");
        assert_eq!(build_text("lineage-99.0-x"), "LineageOS 99.0");
        assert_eq!(date(1754697600), "2025-08-09");
        assert_eq!(date(0), "1970-01-01");
        let mut idle = i.clone();
        idle.job = Job::default();
        assert_eq!(state_text(&idle), "Stopped");
        idle.images_ready = false;
        assert_eq!(state_text(&idle), "Not installed");
        assert!(parse_info("nope").is_err());
    }

    #[test]
    fn versions() {
        let j = r#"[{"version":"20.0","datetime":1790466910,"filename":"a","size":10},{"version":"18.1","datetime":5,"filename":"b","size":2},{"version":"","datetime":1}]"#;
        assert_eq!(parse_versions(j), vec![("20.0".into(), 1790466910, 10), ("18.1".into(), 5, 2)]);
        assert!(parse_versions("{}").is_empty());
        assert_eq!(version_label("20.0"), "Android 13");
        assert_eq!(version_label("17.1"), "Android 10");
        assert_eq!(version_label("99.0"), "LineageOS 99.0");
        assert!(version_key("18.1") < version_key("20.0"));
    }

    #[test]
    fn sizes_and_checks() {
        assert_eq!(human_bytes(512), "512 B");
        assert_eq!(human_bytes(1536), "1.5 KB");
        assert_eq!(human_bytes(812 << 20), "812 MB");
        assert_eq!(check_text(r#"{"system":null,"vendor":null}"#, true), "Up to date");
        let t = check_text(r#"{"system":{"datetime":1754697600,"filename":"lineage-20.0-20250809-GAPPS-waydroid_arm64-system.zip","size":1073741824},"vendor":null}"#, true);
        assert_eq!(t, "Update available: LineageOS 20.0 (Android 13), 2025-08-09 (1.0 GB)");
    }
}
