//! titan-radio-gui: touch-friendly FM radio for the Titan Pocket (GTK 4, titan-ui), the Rust port
//! of the Python app of the same name.
//!
//! Tunes the MT6631 through /dev/fm (fmradio_drv, tuner.rs) and plays it on the loudspeaker the
//! way titan-radio does: the AFE's FM gain ("Audio FM I2S Volume") is set with tinymix and the
//! hostless FM route (PCM device 21) is held open with spk-hold; titan-speakerd powers the
//! speaker amp while it is open. FM bypasses PipeWire.
//!
//! On Linux 6.12 (card titanpocket) FM plays through PipeWire instead: the CONNSYS I2S is
//! captured on UL2 (hw:0,3, routed by /etc/udev/rules.d/91-titan-audio.rules) and piped from
//! arecord into pw-cat, a playback stream "FM radio" on the default sink (the limiter, then the
//! speaker). Capture and playback run on the AFE's clock, so they don't drift. The volume slider
//! sets that stream's volume.
//!
//! The driver powers the FM function down when the last handle on /dev/fm closes, so the radio
//! plays while this window is open (or until the power button is tapped) and stops when it
//! closes.
//!
//! RDS: the driver parses RDS itself; the status timer polls what it read. Shown: the station
//! name (PS), the radio text, the programme type (RBDS names in the Americas, RDS names
//! elsewhere) and, for North American stations whose PI code follows NRSC-4, the call letters.
//!
//! The last frequency, the volume, the favorites, the last scan and the station names RDS
//! reported are kept in ~/.config/titan-radio/state.json (the Python app's file: the two read
//! each other's).
//!
//! Keys: Left/Right step 100 kHz, Up/Down seek, Space power, F favorite.

mod tuner;

use gtk::{gdk, glib, prelude::*};
use std::{
    cell::RefCell,
    collections::HashMap,
    io,
    os::unix::process::CommandExt,
    process::{Child, Command, Stdio},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};
use titan_ui::{
    app, assets,
    frame::{self, AppWindow},
    glass::GlassButton,
    slider::WaterSlider,
    theme, water,
};
use tuner::{FM_DEV, FREQ_MAX, FREQ_MIN, RDS_EV_PI, RDS_EV_PS, RDS_EV_PTY, RDS_EV_RT, STEP, Tuner, wrap_freq};

const SPK_HOLD: [&str; 4] = ["spk-hold", "0", "21", "48000"]; // hostless FM_I2S_Playback
const GAIN_CONTROL: &str = "Audio FM I2S Volume";
const FM_CAPTURE: [&str; 12] = ["arecord", "-q", "-D", "hw:CARD=titanpocket,DEV=3", "-f", "S16_LE", "-r", "48000", "-c", "2", "-t", "wav"];
const FM_STREAM: &str = "FM radio";
const FM_APP: &str = "Radio"; // the stream's application.name
const GAIN_0DB: f64 = 0x80000 as f64;
const GAIN_DB_MIN: i32 = -48;
const GAIN_DB_MAX: i32 = 0;
const GAIN_DB_DEFAULT: i32 = -24;
const FREQ_DEFAULT: i32 = 9950;

/// signal in GETRSSI units (raw * 6 / 16, ~dBm): the meter's range, from the station threshold
/// (raw -296 = -111) up to a strong station
const RSSI_LOW: f64 = -112.0;
const RSSI_HIGH: f64 = -72.0;

const STATUS_MS: u64 = 1000; // signal / stereo refresh
const DIAL_DELAY_MS: u64 = 150; // coalesce dial drags into tune ioctls
const WORKER_POLL_MS: u64 = 30; // a scan's progress, as the window takes it

const PTY_RBDS: [&str; 32] = [
    "", "News", "Information", "Sports", "Talk", "Rock", "Classic Rock", "Adult Hits", "Soft Rock", "Top 40", "Country", "Oldies", "Soft",
    "Nostalgia", "Jazz", "Classical", "R&B", "Soft R&B", "Language", "Religious Music", "Religious Talk", "Personality", "Public", "College",
    "Spanish Talk", "Spanish Music", "Hip Hop", "", "", "Weather", "Emergency Test", "Emergency",
];
const PTY_RDS: [&str; 32] = [
    "", "News", "Current Affairs", "Information", "Sport", "Education", "Drama", "Culture", "Science", "Varied", "Pop Music", "Rock Music",
    "Easy Listening", "Light Classical", "Serious Classical", "Other Music", "Weather", "Finance", "Children's", "Social Affairs", "Religion",
    "Phone-In", "Travel", "Leisure", "Jazz", "Country", "National Music", "Oldies", "Folk", "Documentary", "Alarm Test", "Alarm",
];

const CSS: &str = "
.freq { font-size: 72px; font-weight: bold; }
.freq.off { color: rgba(255, 255, 255, 0.45); }
.unit { font-size: 30px; color: rgba(255, 255, 255, 0.78); }
.badge { font-size: 17px; }
.state { font-size: 17px; color: rgba(255, 255, 255, 0.78); }
.state.err { color: #FF6B7A; }
.station { font-size: 24px; font-weight: bold; }
.station.current { color: #FFD24A; }
.detail { font-size: 16px; color: rgba(255, 255, 255, 0.78); }
.ps { font-size: 24px; font-weight: bold; }
.rt { font-size: 17px; color: rgba(255, 255, 255, 0.78); }
.rowps { font-size: 20px; color: #FFD24A; font-weight: bold; }
.empty { font-size: 18px; color: rgba(255, 255, 255, 0.78); }
levelbar block { min-height: 14px; }
levelbar block.filled { background-image: none; background-color: rgba(255, 255, 255, 0.88); }
levelbar block.filled.low { background-color: #FFD24A; }
list row { padding: 4px 16px; }
";

const STAR: &str = "M12 3.5l2.6 5.4 5.9.8-4.3 4.1 1 5.8L12 16.9l-5.2 2.7 1-5.8-4.3-4.1 5.9-.8z";
const POWER: &str = "M12 3.5v8M7.2 6.6a7 7 0 1 0 9.6 0";
const SEEK_DOWN: &str = "M6.5 6v12M18 6.5l-8 5.5 8 5.5z";
const SEEK_UP: &str = "M17.5 6v12M6 6.5l8 5.5-8 5.5z";

/// North America uses RBDS programme types (and PI call letters)
fn rbds_region() -> bool {
    let Ok(tz) = std::fs::canonicalize("/etc/localtime") else { return false };
    let tz = tz.to_string_lossy();
    tz.contains("/America/") || tz.contains("/US/") || tz.contains("/Canada/")
}

/// NRSC-4 call letters from a North American PI code
fn call_letters(pi: u16) -> Option<String> {
    let (prefix, n) = match pi {
        0x1000..=0x54a7 => ('K', pi as u32 - 0x1000),
        0x54a8..=0x994f => ('W', pi as u32 - 0x54a8),
        _ => return None,
    };
    let c = |k: u32| char::from(b'A' + k as u8);
    Some(format!("{prefix}{}{}{}", c(n / 676), c(n % 676 / 26), c(n % 26)))
}

fn mhz(freq: i32) -> String {
    format!("{}.{}", freq / 100, freq / 10 % 10)
}

fn clamp_freq(f: f64) -> i32 {
    ((water::round_half_even(f / STEP as f64) as i32) * STEP).clamp(FREQ_MIN, FREQ_MAX)
}

/// an error as Python's strerror shows it: "No such file or directory", no "(os error 2)"
fn strerror(e: &io::Error) -> String {
    let s = e.to_string();
    match s.find(" (os error") {
        Some(i) => s[..i].to_string(),
        None => s,
    }
}

/// SIGTERM the child when this app dies, however it dies, so spk-hold never keeps the FM route
/// open on its own
fn die_with_parent(c: &mut Command) -> &mut Command {
    unsafe {
        c.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        })
    }
}

fn quiet(c: &mut Command) -> &mut Command {
    c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
}

fn on_612() -> bool {
    std::path::Path::new("/proc/asound/titanpocket").exists()
}

// ---- the state file ----

fn state_file() -> std::path::PathBuf {
    let dir = std::env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|d| !d.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/root".into())).join(".config"));
    dir.join("titan-radio").join("state.json")
}

#[derive(Default)]
struct Rds {
    pi: Option<u16>,
    pty: Option<u8>,
    ps: Option<String>,
    rt: Option<String>,
}

/// what a scan or seek ends with
enum Done {
    Seek(Option<i32>),
    Scan(Vec<(i32, i32)>),
}

enum Msg {
    Progress(f64, i32, usize),
    Done(io::Result<Done>),
}

struct St {
    freq: i32,
    gain_db: i32,
    favorites: Vec<i32>,
    /// the last scan: (frequency, GETRSSI units)
    stations: Vec<(i32, i32)>,
    /// station names RDS reported, by frequency
    names: HashMap<i32, String>,
    rds: Rds,
    /// the station list's rows: the row, its frequency, its name label
    rows: Vec<(gtk::ListBoxRow, i32, gtk::Label)>,
    /// spk-hold (4.14): the FM audio route
    hold: Option<Child>,
    /// 6.12: arecord | pw-cat, the FM audio
    stream: Vec<Child>,
    /// the scan or seek thread
    worker: Option<std::thread::JoinHandle<()>>,
    dial_timer: Option<glib::SourceId>,
    gain_timer: Option<glib::SourceId>,
}

struct Radio {
    win: AppWindow,
    fav: GlassButton,
    freq_label: gtk::Label,
    ps_label: gtk::Label,
    pty_label: gtk::Label,
    rt_label: gtk::Label,
    meter: gtk::LevelBar,
    stereo: gtk::Label,
    rssi_label: gtk::Label,
    state: gtk::Label,
    dial: WaterSlider,
    volume: WaterSlider,
    power: GlassButton,
    scan_btn: GlassButton,
    progress: gtk::ProgressBar,
    listbox: gtk::ListBox,
    tuner: Arc<Tuner>,
    cancel: Arc<AtomicBool>,
    rbds: bool,
    st: RefCell<St>,
    /// Home's pill while it plays ("FM 99.5 · playing"; titan-glance), and what it last said
    glance: RefCell<titan_glance::Client>,
    pill: RefCell<String>,
}

fn load_state() -> St {
    let v: serde_json::Value = std::fs::read_to_string(state_file())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .filter(serde_json::Value::is_object)
        .unwrap_or_default();
    let num = |x: &serde_json::Value| x.as_f64();
    let freq = clamp_freq(v.get("freq").and_then(num).unwrap_or(FREQ_DEFAULT as f64));
    let gain_db = v.get("gain_db").and_then(num).map_or(GAIN_DB_DEFAULT, |g| g as i32).clamp(GAIN_DB_MIN, GAIN_DB_MAX);
    let mut favorites: Vec<i32> = v.get("favorites").and_then(|f| f.as_array()).map_or(Vec::new(), |a| a.iter().filter_map(num).map(clamp_freq).collect());
    favorites.sort();
    favorites.dedup();
    let stations = v
        .get("stations")
        .and_then(|s| s.as_array())
        .map_or(Vec::new(), |a| {
            a.iter()
                .filter_map(|p| {
                    let p = p.as_array()?;
                    Some((clamp_freq(num(p.first()?)?), num(p.get(1)?)? as i32))
                })
                .collect()
        });
    let names = v
        .get("names")
        .and_then(|n| n.as_object())
        .map_or(HashMap::new(), |o| o.iter().filter_map(|(f, n)| Some((f.parse::<i32>().ok()?, n.as_str()?.to_string()))).collect());
    St {
        freq,
        gain_db,
        favorites,
        stations,
        names,
        rds: Rds::default(),
        rows: Vec::new(),
        hold: None,
        stream: Vec::new(),
        worker: None,
        dial_timer: None,
        gain_timer: None,
    }
}

fn set_class<W: IsA<gtk::Widget>>(w: &W, class: &str, on: bool) {
    if on {
        w.add_css_class(class);
    } else {
        w.remove_css_class(class);
    }
}

fn label(text: &str, css: &str) -> gtk::Label {
    theme::label(text, &[css], 0.0)
}

impl Radio {
    fn new(app: &gtk::Application) -> Rc<Radio> {
        let win = AppWindow::new(app, "Radio", Some("FM"), None);
        // the header, the favourite star its action
        let fav = GlassButton::new(None).with_icon(STAR).with_height(46);
        win.header().add_action(&fav);
        theme::add_css(&WidgetExt::display(&win), CSS);
        let st = load_state();

        let page = gtk::Box::new(gtk::Orientation::Vertical, 12);
        page.set_margin_bottom(18);
        win.body().append(&frame::scroll(&page, water::ACCENT));

        // the frequency, RDS, the signal
        let (p, inner) = water::panel((8, 18, 12, 18), 4);
        let freqbox = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        freqbox.set_halign(gtk::Align::Center);
        let freq_label = label("", "freq");
        freqbox.append(&freq_label);
        let unit = label("MHz", "unit");
        unit.set_valign(gtk::Align::End);
        unit.set_margin_bottom(12);
        freqbox.append(&unit);
        inner.append(&freqbox);
        let line = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        line.set_halign(gtk::Align::Center);
        let ps_label = label("", "ps");
        line.append(&ps_label);
        let pty_label = label("", "detail");
        line.append(&pty_label);
        inner.append(&line);
        let rt_label = theme::label("", &["rt"], 0.5);
        rt_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        rt_label.set_max_width_chars(48);
        inner.append(&rt_label);
        let sig = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        sig.set_margin_top(6);
        let meter = gtk::LevelBar::new();
        meter.set_mode(gtk::LevelBarMode::Discrete);
        meter.set_min_value(0.0);
        meter.set_max_value(5.0);
        meter.remove_offset_value(Some(gtk::LEVEL_BAR_OFFSET_LOW));
        meter.remove_offset_value(Some(gtk::LEVEL_BAR_OFFSET_HIGH));
        meter.add_offset_value("low", 1.0);
        meter.set_size_request(150, -1);
        meter.set_valign(gtk::Align::Center);
        sig.append(&meter);
        let stereo = label("STEREO", "badge");
        sig.append(&stereo);
        let rssi_label = label("", "detail");
        sig.append(&rssi_label);
        let state = theme::label("", &["state"], 1.0);
        state.set_ellipsize(gtk::pango::EllipsizeMode::End);
        state.set_hexpand(true);
        sig.append(&state);
        inner.append(&sig);
        page.append(&p);

        // the dial and the volume (the FM gain; the speaker level stays with the volume keys):
        // water sliders
        let (p, inner) = water::panel((6, 18, 8, 18), 0);
        let dial = WaterSlider::with(
            "Dial",
            st.freq as f64 / 100.0,
            FREQ_MIN as f64 / 100.0,
            FREQ_MAX as f64 / 100.0,
            0.1,
            Some(Box::new(|v| format!("{v:.1} MHz"))),
        );
        inner.append(&dial);
        let volume = WaterSlider::with(
            "Volume",
            st.gain_db as f64,
            GAIN_DB_MIN as f64,
            GAIN_DB_MAX as f64,
            1.0,
            Some(Box::new(|v| format!("{} dB", v.trunc() as i64))),
        );
        inner.append(&volume);
        page.append(&p);

        // transport: seek down, step down, power, step up, seek up
        let nav = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        nav.set_halign(gtk::Align::Center);
        let seek_down = GlassButton::new(None).with_icon(SEEK_DOWN).with_height(64);
        let step_down = GlassButton::new(None).with_icon(assets::icon("back")).with_height(64);
        let power = GlassButton::new(None).with_icon(POWER).with_height(64).with_toggle(false);
        power.set_size_request(104, -1);
        let step_up = GlassButton::new(None).with_icon(assets::icon("forward")).with_height(64);
        let seek_up = GlassButton::new(None).with_icon(SEEK_UP).with_height(64);
        for b in [&seek_down, &step_down, &power, &step_up, &seek_up] {
            nav.append(b);
        }
        page.append(&nav);

        // stations
        let hdr = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        hdr.set_margin_top(4);
        let sec = frame::section("Stations");
        sec.set_valign(gtk::Align::Center);
        hdr.append(&sec);
        let progress = gtk::ProgressBar::new();
        progress.set_valign(gtk::Align::Center);
        progress.set_hexpand(true);
        progress.set_visible(false);
        hdr.append(&progress);
        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        hdr.append(&spacer);
        let scan_btn = GlassButton::new(Some("Scan")).with_icon(assets::icon("search")).with_height(46).with_text_size(17);
        hdr.append(&scan_btn);
        page.append(&hdr);

        let (p, inner) = water::panel((4, 0, 4, 0), 0);
        let listbox = gtk::ListBox::new();
        listbox.set_selection_mode(gtk::SelectionMode::None);
        listbox.set_activate_on_single_click(true);
        let empty = theme::label("Tap Scan to find stations", &["empty"], 0.5);
        empty.set_margin_top(18);
        empty.set_margin_bottom(18);
        listbox.set_placeholder(Some(&empty));
        inner.append(&listbox);
        page.append(&p);

        let r = Rc::new(Radio {
            win,
            fav,
            freq_label,
            ps_label,
            pty_label,
            rt_label,
            meter,
            stereo,
            rssi_label,
            state,
            dial,
            volume,
            power,
            scan_btn,
            progress,
            listbox,
            tuner: Arc::new(Tuner::new()),
            cancel: Arc::new(AtomicBool::new(false)),
            rbds: rbds_region(),
            st: RefCell::new(st),
            glance: RefCell::new(titan_glance::Client::new()),
            pill: RefCell::new(String::new()),
        });

        // the signals, each holding the radio weakly (the widgets hold the closures)
        let weak = |r: &Rc<Radio>| Rc::downgrade(r);
        macro_rules! on {
            ($r:expr, |$x:ident| $body:expr) => {{
                let w = weak($r);
                move |_: &_| {
                    if let Some($x) = w.upgrade() {
                        $body
                    }
                }
            }};
        }
        r.fav.connect_clicked(on!(&r, |r| {
            let f = r.st.borrow().freq;
            r.toggle_favorite(f)
        }));
        seek_down.connect_clicked(on!(&r, |r| r.on_seek(-1)));
        step_down.connect_clicked(on!(&r, |r| r.on_step(-1)));
        r.power.connect_clicked(on!(&r, |r| r.on_power()));
        step_up.connect_clicked(on!(&r, |r| r.on_step(1)));
        seek_up.connect_clicked(on!(&r, |r| r.on_seek(1)));
        r.scan_btn.connect_clicked(on!(&r, |r| r.on_scan()));
        let w = weak(&r);
        r.dial.connect_value_changed(move |_, v| {
            if let Some(r) = w.upgrade() {
                r.on_dial(v);
            }
        });
        let w = weak(&r);
        r.volume.connect_value_changed(move |_, v| {
            if let Some(r) = w.upgrade() {
                r.on_volume(v);
            }
        });
        let w = weak(&r);
        r.listbox.connect_row_activated(move |_, row| {
            if let Some(r) = w.upgrade() {
                let f = r.st.borrow().rows.iter().find(|x| x.0 == *row).map(|x| x.1);
                if let Some(f) = f {
                    r.on_row(f);
                }
            }
        });
        let keys = gtk::EventControllerKey::new();
        let w = weak(&r);
        keys.connect_key_pressed(move |_, keyval, _, _| {
            let Some(r) = w.upgrade() else { return glib::Propagation::Proceed };
            if r.on_key(keyval) { glib::Propagation::Stop } else { glib::Propagation::Proceed }
        });
        r.win.add_controller(keys);
        // the radio lives as long as its window
        let keep = RefCell::new(Some(r.clone()));
        r.win.connect_close_request(move |_| {
            if let Some(r) = keep.borrow_mut().take() {
                r.on_quit();
            }
            glib::Propagation::Proceed
        });

        r.show_freq();
        r.refresh_list();
        let w = weak(&r);
        glib::timeout_add_local(Duration::from_millis(STATUS_MS), move || match w.upgrade() {
            Some(r) => {
                r.on_status_timer();
                glib::ControlFlow::Continue
            }
            None => glib::ControlFlow::Break,
        });
        let w = weak(&r);
        glib::idle_add_local_once(move || {
            if let Some(r) = w.upgrade() {
                r.power_on();
            }
        });
        r
    }

    // ---- the state file ----

    fn save_state(&self) {
        let st = self.st.borrow();
        let names: serde_json::Map<String, serde_json::Value> = st.names.iter().map(|(f, n)| (f.to_string(), n.clone().into())).collect();
        let v = serde_json::json!({
            "freq": st.freq,
            "gain_db": st.gain_db,
            "favorites": st.favorites,
            "stations": st.stations.iter().map(|(f, r)| [*f, *r]).collect::<Vec<_>>(),
            "names": names,
        });
        let path = state_file();
        let tmp = path.with_extension("json.tmp");
        let _ = std::fs::create_dir_all(path.parent().unwrap())
            .and_then(|_| std::fs::write(&tmp, v.to_string()))
            .and_then(|_| std::fs::rename(&tmp, &path));
    }

    // ---- display ----

    fn set_state(&self, text: &str, err: bool) {
        self.state.set_text(text);
        set_class(&self.state, "err", err);
    }

    fn show_freq(&self) {
        let st = self.st.borrow();
        self.freq_label.set_text(&mhz(st.freq));
        set_class(&self.freq_label, "off", !self.tuner.is_open());
        if !self.dial.held() {
            self.dial.set_value(st.freq as f64 / 100.0, false, true);
        }
        self.fav.set_kind(if st.favorites.contains(&st.freq) { "lit" } else { "" });
        for (_, f, name) in &st.rows {
            set_class(name, "current", *f == st.freq);
        }
        let text = if self.tuner.is_open() { format!("FM {} \u{b7} playing", mhz(st.freq)) } else { String::new() };
        drop(st);
        self.show_pill(&text);
    }

    /// Home's pill: posted while the radio plays (a tap brings the radio back), gone when it
    /// stops; the connection closing (the app quitting) takes it too
    fn show_pill(&self, text: &str) {
        if *self.pill.borrow() == text {
            return;
        }
        self.pill.replace(text.to_string());
        let mut g = self.glance.borrow_mut();
        if text.is_empty() {
            g.clear("radio");
        } else {
            g.post("radio", titan_glance::Pill::new(text).app("titan-radio-gui").label("Radio").priority(20));
        }
    }

    fn clear_rds(&self) {
        self.st.borrow_mut().rds = Rds::default();
        self.show_rds();
    }

    fn show_rds(&self) {
        let st = self.st.borrow();
        let r = &st.rds;
        self.ps_label.set_text(r.ps.as_deref().unwrap_or(""));
        let mut extra = Vec::new();
        if let Some(pi) = r.pi.filter(|p| *p != 0 && self.rbds)
            && let Some(cl) = call_letters(pi)
        {
            extra.push(cl);
        }
        let names = if self.rbds { &PTY_RBDS } else { &PTY_RDS };
        if let Some(pty) = r.pty
            && let Some(n) = names.get(pty as usize).filter(|n| pty > 0 && !n.is_empty())
        {
            extra.push(n.to_string());
        }
        self.pty_label.set_text(&extra.join(" · "));
        self.rt_label.set_text(r.rt.as_deref().unwrap_or(""));
    }

    fn poll_rds(self: &Rc<Self>) {
        let Some(d) = self.tuner.read_rds() else { return };
        let ev = d.event;
        let mut changed = false;
        let mut named = false;
        {
            let mut st = self.st.borrow_mut();
            if d.pi != 0 && (ev & RDS_EV_PI != 0 || st.rds.pi.is_none()) {
                st.rds.pi = Some(d.pi);
                changed = true;
            }
            if ev & RDS_EV_PTY != 0 || (st.rds.pty.is_none() && d.pty != 0) {
                st.rds.pty = Some(d.pty & 0x1f);
                changed = true;
            }
            if !d.ps.is_empty() && (ev & RDS_EV_PS != 0 || st.rds.ps.is_none()) {
                st.rds.ps = Some(d.ps.clone());
                changed = true;
                let f = st.freq;
                if st.names.get(&f) != Some(&d.ps) {
                    st.names.insert(f, d.ps.clone());
                    named = true;
                }
            }
            if ev & RDS_EV_RT != 0 && !d.rt.is_empty() {
                st.rds.rt = Some(d.rt.clone());
                changed = true;
            }
        }
        if named {
            self.save_state();
            self.refresh_list();
        }
        if changed {
            self.show_rds();
        }
    }

    fn show_signal(&self, sig: Option<(i32, bool)>) {
        let (rssi, stereo) = (sig.map(|s| s.0), sig.is_some_and(|s| s.1));
        self.rssi_label.set_text(&rssi.map_or(String::new(), |r| format!("{r} dBm")));
        let frac = rssi.map_or(0.0, |r| ((r as f64 - RSSI_LOW) / (RSSI_HIGH - RSSI_LOW)).clamp(0.0, 1.0));
        self.meter.set_value(water::round_half_even(frac * 5.0));
        set_class(&self.stereo, "on", stereo);
        self.stereo.set_text(if stereo { "STEREO" } else { "MONO" });
    }

    fn refresh_list(self: &Rc<Self>) {
        let rows: Vec<gtk::ListBoxRow> = self.st.borrow_mut().rows.drain(..).map(|r| r.0).collect();
        for row in rows {
            self.listbox.remove(&row);
        }
        let (order, rssi) = {
            let st = self.st.borrow();
            let mut order: Vec<(i32, bool)> = st.favorites.iter().map(|f| (*f, true)).collect();
            order.extend(st.stations.iter().filter(|(f, _)| !st.favorites.contains(f)).map(|(f, _)| (*f, false)));
            let rssi: HashMap<i32, i32> = st.stations.iter().copied().collect();
            (order, rssi)
        };
        for (f, fav) in order {
            let (row, name) = self.make_row(f, rssi.get(&f).copied(), fav);
            self.listbox.append(&row);
            self.st.borrow_mut().rows.push((row, f, name));
        }
        self.show_freq();
    }

    fn make_row(self: &Rc<Self>, freq: i32, rssi: Option<i32>, fav: bool) -> (gtk::ListBoxRow, gtk::Label) {
        let row = gtk::ListBoxRow::new();
        let b = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        row.set_child(Some(&b));
        let name = label(&format!("{} MHz", mhz(freq)), "station");
        name.set_valign(gtk::Align::Center);
        b.append(&name);
        if let Some(n) = self.st.borrow().names.get(&freq).filter(|n| !n.is_empty()) {
            let ps = label(n, "rowps");
            ps.set_valign(gtk::Align::Center);
            b.append(&ps);
        }
        let d = label(&rssi.map_or(String::new(), |r| format!("{r} dBm")), "detail");
        d.set_valign(gtk::Align::Center);
        d.set_hexpand(true);
        b.append(&d);
        let star = GlassButton::new(None).with_icon(STAR).with_height(48).with_kind(if fav { "lit" } else { "" });
        let w = Rc::downgrade(self);
        star.connect_clicked(move |_| {
            if let Some(r) = w.upgrade() {
                // not while the list is rebuilt under this click: after it
                glib::idle_add_local_once(move || r.toggle_favorite(freq));
            }
        });
        b.append(&star);
        (row, name)
    }

    // ---- power / audio ----

    fn power_on(self: &Rc<Self>) {
        if self.tuner.is_open() {
            return;
        }
        self.set_state("Starting…", false);
        let ctx = glib::MainContext::default();
        while ctx.pending() {
            ctx.iteration(false);
        }
        match self.start() {
            Ok(chip) => {
                self.set_state(&if chip != 0 { format!("MT{chip:04x}") } else { String::new() }, false);
                self.power.set_active(true);
                self.show_freq();
                self.on_status_timer();
            }
            Err(msg) => {
                self.power_off();
                self.set_state(&format!("FM unavailable: {msg}"), true);
                self.power.set_active(false);
            }
        }
    }

    /// the module, the audio, the tuner: the chip's ID
    fn start(&self) -> Result<u16, String> {
        let e = |e: io::Error| strerror(&e);
        if !self.tuner.is_fake() {
            if !std::path::Path::new(FM_DEV).exists() {
                let ok = quiet(titan_session::as_root("modprobe").arg("fmradio_drv")).status().map_err(e)?;
                if !ok.success() {
                    return Err("modprobe fmradio_drv failed".into());
                }
                for _ in 0..25 {
                    if std::path::Path::new(FM_DEV).exists() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(200));
                }
            }
            if on_612() {
                self.start_stream().map_err(e)?;
            } else {
                self.apply_gain();
                // the FM route first, then power up the tuner (as titan-radio)
                let hold = die_with_parent(quiet(Command::new(SPK_HOLD[0]).args(&SPK_HOLD[1..]))).spawn().map_err(e)?;
                self.st.borrow_mut().hold = Some(hold);
            }
        }
        self.tuner.open().map_err(e)?;
        let freq = self.st.borrow().freq;
        self.tuner.power_up(freq).map_err(e)?;
        let chip = self.tuner.chip_id().map_err(e)?;
        let _ = self.tuner.rds_on(true); // no RDS: the radio still plays
        Ok(chip)
    }

    fn power_off(&self) {
        self.cancel.store(true, Ordering::SeqCst);
        let worker = self.st.borrow_mut().worker.take();
        if let Some(h) = worker {
            let _ = h.join();
        }
        self.tuner.close();
        let procs: Vec<Child> = {
            let mut st = self.st.borrow_mut();
            st.hold.take().into_iter().chain(st.stream.drain(..)).collect()
        };
        for mut p in procs {
            unsafe { libc::kill(p.id() as libc::pid_t, libc::SIGTERM) };
            let mut gone = false;
            for _ in 0..30 {
                if matches!(p.try_wait(), Ok(Some(_))) {
                    gone = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            if !gone {
                let _ = p.kill();
                let _ = p.wait();
            }
        }
        self.show_signal(None);
        self.clear_rds();
        self.show_freq();
    }

    /// the session's own PipeWire (its runtime directory, as the app was started with)
    fn pipewire(c: &mut Command) -> &mut Command {
        c
    }

    fn volume_linear(&self) -> f64 {
        10f64.powf(self.st.borrow().gain_db as f64 / 20.0)
    }

    /// 6.12: the FM capture into a PipeWire stream at the slider's level
    fn start_stream(&self) -> io::Result<()> {
        let mut rec = die_with_parent(Command::new(FM_CAPTURE[0]).args(&FM_CAPTURE[1..]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null())).spawn()?;
        let out = rec.stdout.take().unwrap(); // pw-cat owns the pipe now
        let props = format!("{{ media.name = \"{FM_STREAM}\" application.name = \"{FM_APP}\" }}");
        let play = die_with_parent(
            Self::pipewire(Command::new("pw-cat").args(["--playback", "--volume", &format!("{:.4}", self.volume_linear()), "-P", &props, "-"]))
                .stdin(out)
                .stdout(Stdio::null())
                .stderr(Stdio::null()),
        )
        .spawn();
        match play {
            Ok(play) => {
                self.st.borrow_mut().stream = vec![rec, play];
                Ok(())
            }
            Err(e) => {
                let _ = rec.kill();
                let _ = rec.wait();
                Err(e)
            }
        }
    }

    /// 6.12: the playing FM stream's volume to the slider. pw-cat's --volume is the node's
    /// "volume" (linear), which this sets again; the channel volumes (what pactl and the mixer
    /// change, and WirePlumber restores) stay at 1.0, as they multiply with it. The stream is
    /// found by application.name: pw-cat sets media.name to its file, "-".
    fn stream_volume(&self) {
        let Ok(out) = Self::pipewire(Command::new("pactl").args(["-f", "json", "list", "sink-inputs"])).stderr(Stdio::null()).output() else { return };
        let Ok(v) = serde_json::from_slice::<serde_json::Value>(&out.stdout) else { return };
        for si in v.as_array().into_iter().flatten() {
            let props = &si["properties"];
            if props["application.name"].as_str() != Some(FM_APP) {
                continue;
            }
            let id = match &props["object.id"] {
                serde_json::Value::String(s) => s.clone(),
                serde_json::Value::Number(n) => n.to_string(),
                _ => continue,
            };
            let set = format!("{{ volume: {:.4} channelVolumes: [ 1.0 1.0 ] }}", self.volume_linear());
            let _ = quiet(Self::pipewire(Command::new("pw-cli").args(["set-param", &id, "Props", &set]))).status();
        }
    }

    fn apply_gain(&self) {
        if self.tuner.is_fake() {
            return;
        }
        if on_612() {
            if !self.st.borrow().stream.is_empty() {
                self.stream_volume();
            }
            return;
        }
        let gain = (GAIN_0DB * self.volume_linear()) as i64;
        let _ = quiet(Command::new("tinymix").args(["-D", "0", "set", GAIN_CONTROL, &gain.to_string()])).status();
    }

    // ---- tuning ----

    fn tune_to(self: &Rc<Self>, freq: i32) {
        let freq = clamp_freq(freq as f64);
        if freq != self.st.borrow().freq {
            self.clear_rds();
        }
        self.st.borrow_mut().freq = freq;
        self.show_freq();
        self.save_state();
        if self.tuner.is_open() && !self.busy() {
            if let Err(e) = self.tuner.tune(freq) {
                self.set_state(&format!("Tune failed: {}", strerror(&e)), true);
                return;
            }
            self.on_status_timer();
        }
    }

    fn busy(&self) -> bool {
        self.st.borrow().worker.as_ref().is_some_and(|h| !h.is_finished())
    }

    /// job(tuner, cancel, progress) on a thread; its progress and then finish() on the GTK thread
    fn run_worker<J>(self: &Rc<Self>, job: J)
    where
        J: FnOnce(&Tuner, &AtomicBool, &dyn Fn(f64, i32, usize)) -> io::Result<Done> + Send + 'static,
    {
        self.cancel.store(false, Ordering::SeqCst);
        let (tx, rx) = mpsc::channel::<Msg>();
        let (tuner, cancel) = (self.tuner.clone(), self.cancel.clone());
        let h = std::thread::spawn(move || {
            let ptx = tx.clone();
            let progress = move |frac: f64, f: i32, n: usize| {
                let _ = ptx.send(Msg::Progress(frac, f, n));
            };
            let res = job(&tuner, &cancel, &progress);
            let _ = tx.send(Msg::Done(res));
        });
        self.st.borrow_mut().worker = Some(h);
        let w = Rc::downgrade(self);
        glib::timeout_add_local(Duration::from_millis(WORKER_POLL_MS), move || {
            let Some(r) = w.upgrade() else { return glib::ControlFlow::Break };
            loop {
                match rx.try_recv() {
                    Ok(Msg::Progress(frac, f, n)) => r.on_scan_progress(frac, f, n),
                    Ok(Msg::Done(res)) => {
                        r.finish(res);
                        return glib::ControlFlow::Break;
                    }
                    Err(mpsc::TryRecvError::Empty) => return glib::ControlFlow::Continue,
                    Err(mpsc::TryRecvError::Disconnected) => return glib::ControlFlow::Break,
                }
            }
        });
    }

    fn finish(self: &Rc<Self>, res: io::Result<Done>) {
        self.st.borrow_mut().worker = None;
        self.scan_btn.set_label(Some("Scan"));
        self.progress.set_visible(false);
        match res {
            Err(e) => self.set_state(&format!("FM error: {}", strerror(&e)), true),
            Ok(Done::Seek(found)) => {
                self.clear_rds();
                match found {
                    Some(f) => {
                        self.st.borrow_mut().freq = f;
                        self.set_state("", false);
                    }
                    None => self.set_state("No station found", false),
                }
                self.show_freq();
                self.save_state();
            }
            Ok(Done::Scan(stations)) => {
                if self.cancel.load(Ordering::SeqCst) {
                    self.set_state("Scan stopped", false);
                } else {
                    let n = stations.len();
                    self.st.borrow_mut().stations = stations;
                    self.set_state(&format!("{n} station{}", if n == 1 { "" } else { "s" }), false);
                    self.save_state();
                    self.refresh_list();
                }
            }
        }
        self.on_status_timer();
    }

    // ---- callbacks ----

    fn on_power(self: &Rc<Self>) {
        if self.power.is_active() {
            self.power_on();
        } else {
            self.power_off();
            self.set_state("Off", false);
        }
    }

    fn on_step(self: &Rc<Self>, direction: i32) {
        if !self.busy() {
            let f = self.st.borrow().freq;
            self.tune_to(wrap_freq(f + direction * STEP));
        }
    }

    /// the tuner, powered up if it wasn't: whether it's on
    fn ensure_on(self: &Rc<Self>) -> bool {
        if !self.tuner.is_open() {
            self.power_on();
        }
        self.tuner.is_open()
    }

    fn on_seek(self: &Rc<Self>, direction: i32) {
        if self.busy() || !self.ensure_on() {
            return;
        }
        self.set_state("Seeking…", false);
        let start = self.st.borrow().freq;
        self.run_worker(move |t, cancel, _| t.seek(start, direction, cancel).map(Done::Seek));
    }

    fn on_scan(self: &Rc<Self>) {
        if self.busy() {
            self.cancel.store(true, Ordering::SeqCst); // the button reads "Stop" while scanning
            return;
        }
        if !self.ensure_on() {
            return;
        }
        self.scan_btn.set_label(Some("Stop"));
        self.progress.set_fraction(0.0);
        self.progress.set_visible(true);
        self.set_state("Scanning…", false);
        let current = self.st.borrow().freq;
        self.run_worker(move |t, cancel, progress| t.scan(current, cancel, progress).map(Done::Scan));
    }

    fn on_scan_progress(&self, frac: f64, f: i32, n: usize) {
        if self.busy() {
            self.progress.set_fraction(frac);
            self.set_state(&format!("Scanning {} · {n} found", mhz(f)), false);
        }
    }

    fn on_dial(self: &Rc<Self>, value: f64) {
        self.freq_label.set_text(&mhz(clamp_freq(water::round_half_even(value * 100.0))));
        if let Some(t) = self.st.borrow_mut().dial_timer.take() {
            t.remove();
        }
        let w = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(Duration::from_millis(DIAL_DELAY_MS), move || {
            if let Some(r) = w.upgrade() {
                r.st.borrow_mut().dial_timer = None;
                if r.busy() {
                    r.show_freq();
                } else {
                    r.tune_to(water::round_half_even(r.dial.real() * 100.0) as i32);
                }
            }
        });
        self.st.borrow_mut().dial_timer = Some(id);
    }

    fn on_volume(self: &Rc<Self>, value: f64) {
        self.st.borrow_mut().gain_db = water::round_half_even(value) as i32;
        if let Some(t) = self.st.borrow_mut().gain_timer.take() {
            t.remove();
        }
        let w = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(Duration::from_millis(DIAL_DELAY_MS), move || {
            if let Some(r) = w.upgrade() {
                r.st.borrow_mut().gain_timer = None;
                r.apply_gain();
                r.save_state();
            }
        });
        self.st.borrow_mut().gain_timer = Some(id);
    }

    fn toggle_favorite(self: &Rc<Self>, freq: i32) {
        {
            let mut st = self.st.borrow_mut();
            match st.favorites.iter().position(|f| *f == freq) {
                Some(i) => {
                    st.favorites.remove(i);
                }
                None => {
                    st.favorites.push(freq);
                    st.favorites.sort();
                }
            }
        }
        self.save_state();
        self.refresh_list();
    }

    fn on_row(self: &Rc<Self>, freq: i32) {
        if self.busy() {
            return;
        }
        if !self.tuner.is_open() {
            self.st.borrow_mut().freq = freq;
            self.power_on();
        }
        self.tune_to(freq);
    }

    fn on_status_timer(self: &Rc<Self>) {
        if !self.tuner.is_open() {
            return;
        }
        // the shell restarted: the pill again
        self.glance.borrow_mut().tick();
        if let Ok(Some(sig)) = self.tuner.status() {
            self.show_signal(Some(sig));
        }
        if !self.busy() {
            self.poll_rds();
        }
    }

    fn on_key(self: &Rc<Self>, keyval: gdk::Key) -> bool {
        let name = keyval.name().map(|n| n.to_string()).unwrap_or_default();
        match name.as_str() {
            "Left" | "Right" => self.on_step(if name == "Right" { 1 } else { -1 }),
            "Up" | "Down" => self.on_seek(if name == "Up" { 1 } else { -1 }),
            "space" => self.power.activate_button(),
            "f" | "F" => {
                let f = self.st.borrow().freq;
                self.toggle_favorite(f);
            }
            _ => return false,
        }
        true
    }

    fn on_quit(&self) {
        self.save_state();
        self.power_off();
    }
}

fn main() -> glib::ExitCode {
    app::run("org.titanpocket.radio", Some("titan-radio-gui"), |app| {
        let r = Radio::new(app);
        // however it's told to stop, the FM route is let go (power_off, on close)
        for sig in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            let w = r.win.downgrade();
            glib::unix_signal_add_local(sig, move || {
                if let Some(win) = w.upgrade() {
                    win.close();
                }
                glib::ControlFlow::Break
            });
        }
        r.win.clone()
    })
}
