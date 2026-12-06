//! titan-recorder: the voice recorder for the Titan Pocket, on titan-ui (the Rust port of the
//! Python titan-recorder in the overlay).
//!
//! Records the main (bottom) microphone into AAC (.m4a, 48 kHz mono, 96 kbit/s) on the microSD
//! card: /media/sdcard/Recordings, which the Mac sees as Recordings when the card is lent as a
//! USB drive. Plays them back and deletes them.
//!
//! - The microphone: titan-mic (the codec's uplink path) and the ALSA capture device, read by
//!   arecord (read/write access) and handed to GStreamer: appsrc → audioconvert → voaacenc →
//!   mp4mux → file. While recording it is a hidden fragmented MP4 (.<name>.part, one fragment a
//!   second: playable however it ends); on stop it is remuxed, without re-encoding, into an
//!   ordinary .m4a with its index and duration. A .part left by a crash or a flat battery is
//!   remuxed the next time the app starts.
//! - While the card is lent to a computer (titan-usb-storage), recording is off: the phone
//!   doesn't have it.
//! - The level strip shows the last few seconds' peaks.
//! - Keys: Space or Enter starts and stops, Esc closes.

use gst::prelude::*;
use gtk::prelude::*;
use gtk::{cairo, gdk, glib};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    io::Read,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use titan_ui::{
    app, assets,
    droplet::Droplet,
    frame::{self, AppWindow},
    glass::GlassButton,
    theme, water,
};

const CARD: &str = "/media/sdcard";
const DIR: &str = "/media/sdcard/Recordings";
const MIC: &str = "/usr/local/bin/titan-mic";
const RATE: u64 = 48000;
const CHUNK: usize = 960; // frames per read: 20 ms
const GAIN_DB: u32 = 30; // the codec's PGA
const BITRATE: u32 = 96000;
const STRIP_S: f64 = 6.0; // seconds shown in the level strip
const RED: (f64, f64, f64) = (1.0, 0.42, 0.48);
const RED_HEX: &str = "#FF5A6E";
const SUBTITLE: &str = "Voice recordings on the SD card";

const CSS: &str = "
.timer { font-size: 54px; font-weight: bold; font-family: \"IBM Plex Mono\", monospace; }
.hint { font-size: 16px; color: rgba(255, 255, 255, 0.78); }
.name { font-size: 19px; }
.meta { font-size: 15px; color: rgba(255, 255, 255, 0.78); font-family: monospace; }
";

/// the capture device titan-mic routes: MultiMedia1 on 4.14, UL1 on Linux 6.12
fn capture() -> &'static str {
    if Path::new("/proc/asound/titanpocket").exists() { "hw:0,2" } else { "hw:0,1" }
}

fn fmt_dur(s: f64) -> String {
    let s = s.max(0.0) as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s % 3600 / 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// the duration from an MP4's mvhd box (seconds)
fn mp4_duration_of(data: &[u8]) -> Option<f64> {
    let i = data.windows(4).position(|w| w == b"mvhd")?;
    if i < 4 {
        return None;
    }
    let be32 = |a: usize| data.get(a..a + 4).map(|b| u32::from_be_bytes(b.try_into().unwrap()) as u64);
    let (scale, dur) = if *data.get(i + 4)? == 1 {
        (be32(i + 24)?, data.get(i + 28..i + 36).map(|b| u64::from_be_bytes(b.try_into().unwrap()))?)
    } else {
        (be32(i + 16)?, be32(i + 20)?)
    };
    if scale == 0 { None } else { Some(dur as f64 / scale as f64) }
}

fn mp4_duration(path: &Path) -> Option<f64> {
    let mut data = Vec::new();
    std::fs::File::open(path).ok()?.take(1 << 20).read_to_end(&mut data).ok()?; // the reserved moov sits at the start
    mp4_duration_of(&data)
}

fn hidden(path: &Path, ext: &str) -> PathBuf {
    path.with_file_name(format!(".{}{ext}", path.file_name().unwrap_or_default().to_string_lossy()))
}

fn part_path(path: &Path) -> PathBuf {
    hidden(path, ".part")
}

fn size_of(p: &Path) -> u64 {
    std::fs::metadata(p).map_or(0, |m| m.len())
}

/// run a pipeline to its end (or an error, or the time-out): true at the end
fn run_to_eos(pipe: &gst::Element, timeout_s: u64) -> bool {
    let _ = pipe.set_state(gst::State::Playing);
    let msg = pipe.bus().and_then(|b| {
        b.timed_pop_filtered(gst::ClockTime::from_seconds(timeout_s), &[gst::MessageType::Eos, gst::MessageType::Error])
    });
    let _ = pipe.set_state(gst::State::Null);
    matches!(msg.map(|m| m.type_()), Some(gst::MessageType::Eos))
}

/// remux the fragmented .part into an ordinary MP4 (no re-encoding) and remove it: Some(true);
/// Some(false) (the .part kept) when that fails; None when there was no audio at all (stopped
/// within a moment of starting): nothing to keep
fn finish(path: &Path) -> Option<bool> {
    let part = part_path(path);
    if !part.exists() {
        return Some(false);
    }
    let tmp = hidden(path, ".tmp");
    let ok = gst::parse::launch("filesrc name=src ! qtdemux ! aacparse ! mp4mux ! filesink name=sink")
        .ok()
        .and_then(|p| p.downcast::<gst::Bin>().ok())
        .is_some_and(|bin| {
            bin.by_name("src").unwrap().set_property("location", part.to_str().unwrap());
            bin.by_name("sink").unwrap().set_property("location", tmp.to_str().unwrap());
            run_to_eos(bin.upcast_ref(), 120)
        });
    if !ok || size_of(&tmp) == 0 {
        let _ = std::fs::remove_file(&tmp);
        if size_of(&part) < 4096 {
            let _ = std::fs::remove_file(&part);
            return None;
        }
        return Some(false);
    }
    if std::fs::rename(&tmp, path).is_err() {
        return Some(false);
    }
    let _ = std::fs::remove_file(&part);
    Some(true)
}

/// finish what a crash left; the number of recordings saved
fn recover() -> usize {
    let Ok(rd) = std::fs::read_dir(DIR) else { return 0 };
    let mut n = 0;
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') && name.ends_with(".part") && name.len() > 6 {
            if finish(&Path::new(DIR).join(&name[1..name.len() - 5])) == Some(true) {
                n += 1;
            }
        }
    }
    n
}

/// the card is mounted (not lent to a computer)
fn card_ok() -> bool {
    match (std::fs::metadata(CARD), std::fs::metadata(Path::new(CARD).join(".."))) {
        (Ok(a), Ok(b)) => a.dev() != b.dev() || a.ino() == b.ino(),
        _ => false,
    }
}

/// what the capture thread shares: frames so far, peaks not yet drawn, an error
#[derive(Default)]
struct Shared {
    frames: AtomicU64,
    peaks: Mutex<Vec<f64>>,
    error: Mutex<Option<String>>,
}

/// arecord → GStreamer AAC/MP4; peaks for the strip
struct Recorder {
    shared: Arc<Shared>,
    proc: Option<std::process::Child>,
    pipe: Option<gst::Element>,
    src: Option<gst_app::AppSrc>,
    thread: Option<std::thread::JoinHandle<()>>,
    path: PathBuf,
}

impl Recorder {
    fn new() -> Self {
        Recorder { shared: Arc::default(), proc: None, pipe: None, src: None, thread: None, path: PathBuf::new() }
    }

    fn start(&mut self, path: &Path) -> Result<(), String> {
        self.shared = Arc::default();
        let st = std::process::Command::new(MIC)
            .args(["on", "main", &GAIN_DB.to_string()])
            .status()
            .map_err(|e| e.to_string())?;
        if !st.success() {
            return Err(format!("Command '{MIC} on main {GAIN_DB}' returned non-zero exit status {}", st.code().unwrap_or(-1)));
        }
        self.path = path.to_path_buf();
        let pipe = gst::parse::launch(&format!(
            "appsrc name=src format=time is-live=true do-timestamp=false \
             caps=audio/x-raw,format=S16LE,layout=interleaved,rate={RATE},channels=1 \
             ! audioconvert ! voaacenc bitrate={BITRATE} ! aacparse \
             ! mp4mux fragment-duration=1000 ! filesink name=sink"
        ))
        .map_err(|e| e.to_string())?;
        let bin = pipe.clone().downcast::<gst::Bin>().map_err(|_| "not a bin".to_string())?;
        bin.by_name("sink").unwrap().set_property("location", part_path(path).to_str().unwrap());
        let src = bin.by_name("src").unwrap().downcast::<gst_app::AppSrc>().map_err(|_| "no appsrc".to_string())?;
        pipe.set_state(gst::State::Playing).map_err(|e| e.to_string())?;
        let mut proc = std::process::Command::new("arecord")
            .args(["-q", "-D", capture(), "-t", "raw", "-f", "S16_LE", "-r", &RATE.to_string(), "-c", "2"])
            .args(["--buffer-time=200000", "--period-time=20000"])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| e.to_string())?;
        let out = proc.stdout.take().unwrap();
        let (shared, s) = (self.shared.clone(), src.clone());
        self.thread = Some(std::thread::spawn(move || pump(out, s, shared)));
        self.proc = Some(proc);
        self.pipe = Some(pipe);
        self.src = Some(src);
        Ok(())
    }

    fn seconds(&self) -> f64 {
        self.shared.frames.load(Ordering::Relaxed) as f64 / RATE as f64
    }

    /// stop and finish the file (EOS → the muxer writes its index)
    fn stop(&mut self) -> Option<bool> {
        if let Some(mut p) = self.proc.take() {
            unsafe { libc::kill(p.id() as i32, libc::SIGTERM) };
            let t = std::time::Instant::now();
            while matches!(p.try_wait(), Ok(None)) && t.elapsed() < Duration::from_secs(2) {
                std::thread::sleep(Duration::from_millis(20));
            }
            if matches!(p.try_wait(), Ok(None)) {
                let _ = p.kill();
                let _ = p.wait();
            }
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        if let (Some(pipe), Some(src)) = (self.pipe.take(), self.src.take()) {
            let _ = src.end_of_stream();
            if let Some(bus) = pipe.bus() {
                bus.timed_pop_filtered(gst::ClockTime::from_seconds(5), &[gst::MessageType::Eos, gst::MessageType::Error]);
            }
            let _ = pipe.set_state(gst::State::Null);
        }
        let _ = std::process::Command::new(MIC).arg("off").status();
        finish(&self.path)
    }
}

/// the left channel (the main mic) → mono buffers with timestamps
fn pump(mut out: std::process::ChildStdout, src: gst_app::AppSrc, shared: Arc<Shared>) {
    let need = CHUNK * 4;
    let mut data = vec![0u8; need];
    loop {
        let mut got = 0;
        while got < need {
            match out.read(&mut data[got..]) {
                Ok(0) | Err(_) => break,
                Ok(n) => got += n,
            }
        }
        if got == 0 {
            break;
        }
        let n = got / 4;
        let mut mono = Vec::with_capacity(n * 2);
        let mut peak = 0i32;
        for f in data[..n * 4].chunks_exact(4) {
            let v = i16::from_le_bytes([f[0], f[1]]);
            peak = peak.max((v as i32).abs());
            mono.extend_from_slice(&v.to_le_bytes());
        }
        let frames = shared.frames.load(Ordering::Relaxed);
        let mut buf = gst::Buffer::from_mut_slice(mono);
        {
            let b = buf.get_mut().unwrap();
            b.set_pts(gst::ClockTime::from_nseconds(frames * 1_000_000_000 / RATE));
            b.set_duration(gst::ClockTime::from_nseconds(n as u64 * 1_000_000_000 / RATE));
        }
        shared.frames.store(frames + n as u64, Ordering::Relaxed);
        if src.push_buffer(buf).is_err() {
            *shared.error.lock().unwrap() = Some("The encoder stopped".into());
            break;
        }
        shared.peaks.lock().unwrap().push(peak as f64 / 32768.0);
        if got < need {
            break;
        }
    }
}

/// "2026-11-24  18:49" from Recording_2026-11-24_18-49-07.m4a; other names as they are
fn title_of(name: &str) -> String {
    if name.starts_with("Recording_") && name.len() >= 29 && name.is_char_boundary(29) {
        let (d, t) = (&name[10..20], name[21..29].replace('-', ":"));
        format!("{d}  {}", &t[..5])
    } else {
        name.to_string()
    }
}

fn recordings() -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(DIR)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| {
                    let l = n.to_lowercase();
                    !n.starts_with('.') && [".m4a", ".wav", ".mp3", ".ogg", ".opus"].iter().any(|x| l.ends_with(x))
                })
                .collect()
        })
        .unwrap_or_default();
    names.sort_by(|a, b| b.cmp(a));
    names
}

struct App {
    win: AppWindow,
    btn: Droplet,
    timer: gtk::Label,
    strip: gtk::DrawingArea,
    status: gtk::Label,
    listbox: gtk::ListBox,
    rec: RefCell<Recorder>,
    recording: Cell<bool>,
    peaks: RefCell<Vec<f64>>,
    player: RefCell<Option<(gst::Element, gst::bus::BusWatchGuard)>>,
    playing: RefCell<Option<PathBuf>>,
    play_buttons: RefCell<HashMap<PathBuf, GlassButton>>,
}

impl App {
    fn new(app: &gtk::Application) -> Rc<Self> {
        let win = AppWindow::new(app, "Recorder", Some(SUBTITLE), None);
        theme::add_css(&WidgetExt::display(&win), CSS);
        let (panel, inner) = water::panel((12, 18, 12, 14), 0);
        let line = gtk::Box::new(gtk::Orientation::Horizontal, 16);
        // the record button: a red droplet (a square in it while recording)
        let btn = Droplet::with(assets::icon("record"), 0.5, 108.0, 46.0, 34, 2.6, 0.85, Some(RED_HEX), true);
        btn.set_valign(gtk::Align::Center);
        line.append(&btn);
        let right = gtk::Box::new(gtk::Orientation::Vertical, 4);
        right.set_hexpand(true);
        let timer = theme::label("0:00", &["timer"], 0.0);
        right.append(&timer);
        let strip = gtk::DrawingArea::new();
        strip.set_content_height(64);
        right.append(&strip);
        let status = theme::label("", &["hint"], 0.0);
        status.set_wrap(true);
        status.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        right.append(&status);
        line.append(&right);
        inner.append(&line);
        win.body().append(&panel);
        let page = gtk::Box::new(gtk::Orientation::Vertical, 8);
        page.set_margin_bottom(16);
        let (lp, inner) = water::panel((4, 18, 4, 18), 0);
        let listbox = gtk::ListBox::new();
        listbox.set_selection_mode(gtk::SelectionMode::None);
        inner.append(&listbox);
        page.append(&lp);
        win.body().append(&frame::scroll(&page, water::ACCENT));

        let a = Rc::new(App {
            win,
            btn,
            timer,
            strip,
            status,
            listbox,
            rec: RefCell::new(Recorder::new()),
            recording: Cell::new(false),
            peaks: RefCell::new(Vec::new()),
            player: RefCell::new(None),
            playing: RefCell::new(None),
            play_buttons: RefCell::new(HashMap::new()),
        });
        let w = Rc::downgrade(&a);
        a.btn.connect_clicked(move |_| {
            if let Some(a) = w.upgrade() {
                a.toggle();
            }
        });
        let w = Rc::downgrade(&a);
        a.strip.set_draw_func(move |_, cr, width, height| {
            if let Some(a) = w.upgrade() {
                draw_strip(cr, width as f64, height as f64, &a.peaks.borrow());
            }
        });
        let keys = gtk::EventControllerKey::new();
        let w = Rc::downgrade(&a);
        keys.connect_key_pressed(move |_, keyval, _, _| {
            let Some(a) = w.upgrade() else { return glib::Propagation::Proceed };
            if matches!(keyval, gdk::Key::space | gdk::Key::Return | gdk::Key::KP_Enter) {
                if a.btn.is_sensitive() {
                    a.toggle();
                }
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        a.win.add_controller(keys);
        let w = Rc::downgrade(&a);
        a.win.connect_close_request(move |_| {
            if let Some(a) = w.upgrade() {
                if a.recording.get() {
                    a.stop(None);
                }
                a.stop_playing();
            }
            glib::Propagation::Proceed
        });
        if card_ok() {
            let n = recover();
            if n > 0 {
                a.status.set_text(&format!("Recovered {n} unfinished recording{}", if n == 1 { "" } else { "s" }));
            }
        }
        a.refresh_list();
        a.update_state();
        let w = Rc::downgrade(&a);
        glib::timeout_add_local(Duration::from_millis(100), move || match w.upgrade() {
            Some(a) => {
                a.tick();
                glib::ControlFlow::Continue
            }
            None => glib::ControlFlow::Break,
        });
        // the strip: the capture thread's peaks, at its 20 ms pace
        let w = Rc::downgrade(&a);
        glib::timeout_add_local(Duration::from_millis(20), move || match w.upgrade() {
            Some(a) => {
                a.take_peaks();
                glib::ControlFlow::Continue
            }
            None => glib::ControlFlow::Break,
        });
        let w = Rc::downgrade(&a);
        glib::timeout_add_seconds_local(2, move || match w.upgrade() {
            Some(a) => {
                a.update_state();
                glib::ControlFlow::Continue
            }
            None => glib::ControlFlow::Break,
        });
        a
    }

    // ---- state ----

    fn update_state(self: &Rc<Self>) {
        if self.recording.get() {
            return;
        }
        if !card_ok() {
            self.status.set_text("The SD card is lent to a computer (USB drive): no recording until it comes back");
            self.btn.set_sensitive(false);
        } else {
            self.btn.set_sensitive(true);
            let t = self.status.text();
            if t.is_empty() || t.starts_with("The SD card") {
                self.status.set_text("Tap to record from the bottom microphone");
                self.refresh_list();
            }
        }
    }

    fn tick(self: &Rc<Self>) {
        if self.recording.get() {
            self.timer.set_text(&fmt_dur(self.rec.borrow().seconds()));
            let err = self.rec.borrow().shared.error.lock().unwrap().clone();
            if let Some(e) = err {
                self.stop(Some(e));
            }
        }
    }

    fn take_peaks(&self) {
        let new: Vec<f64> = std::mem::take(&mut *self.rec.borrow().shared.peaks.lock().unwrap());
        if new.is_empty() {
            return;
        }
        let mut peaks = self.peaks.borrow_mut();
        peaks.extend(new);
        let keep = (STRIP_S * RATE as f64 / CHUNK as f64) as usize;
        if peaks.len() > keep {
            let cut = peaks.len() - keep;
            peaks.drain(..cut);
        }
        self.strip.queue_draw();
    }

    // ---- recording ----

    fn toggle(self: &Rc<Self>) {
        if self.recording.get() {
            self.stop(None);
        } else {
            self.start();
        }
    }

    fn start(self: &Rc<Self>) {
        if !card_ok() {
            return;
        }
        self.stop_playing();
        let _ = std::fs::create_dir_all(DIR);
        let stamp = glib::DateTime::now_local()
            .and_then(|d| d.format("Recording_%Y-%m-%d_%H-%M-%S.m4a"))
            .map_or("Recording.m4a".into(), |s| s.to_string());
        let path = Path::new(DIR).join(&stamp);
        if let Err(e) = self.rec.borrow_mut().start(&path) {
            self.status.set_text(&format!("Could not start: {e}"));
            let _ = std::process::Command::new(MIC).arg("off").status();
            return;
        }
        self.recording.set(true);
        self.peaks.borrow_mut().clear();
        self.status.set_text(&format!("Recording to Recordings/{stamp}"));
        self.win.header().set_subtitle(Some("Recording…"));
        self.btn.set_icon(assets::icon("stop"), Some(30), 2.6);
    }

    fn stop(self: &Rc<Self>, why: Option<String>) {
        if !self.recording.get() {
            return;
        }
        self.recording.set(false);
        let secs = self.rec.borrow().seconds();
        let ok = self.rec.borrow_mut().stop();
        self.win.header().set_subtitle(Some(SUBTITLE));
        let name = self.rec.borrow().path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let why = match ok {
            None => Some("Too short: nothing recorded".to_string()),
            Some(false) => Some(format!("Could not finish the file; kept as Recordings/.{name}.part")),
            Some(true) => why,
        };
        self.status.set_text(&why.unwrap_or_else(|| format!("Saved: {}", fmt_dur(secs))));
        self.btn.set_icon(assets::icon("record"), Some(34), 2.6);
        self.refresh_list();
    }

    // ---- the list ----

    fn refresh_list(self: &Rc<Self>) {
        while let Some(c) = self.listbox.first_child() {
            self.listbox.remove(&c);
        }
        self.play_buttons.borrow_mut().clear();
        let names = recordings();
        if names.is_empty() {
            self.listbox.append(&theme::label(if card_ok() { "No recordings yet" } else { "" }, &["hint"], 0.0));
        }
        for n in names {
            let row = self.make_row(&Path::new(DIR).join(n));
            self.listbox.append(&row);
        }
    }

    fn make_row(self: &Rc<Self>, path: &Path) -> gtk::Box {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        row.set_margin_top(4);
        row.set_margin_bottom(4);
        let texts = gtk::Box::new(gtk::Orientation::Vertical, 0);
        texts.set_valign(gtk::Align::Center);
        texts.set_hexpand(true);
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let t = theme::label(&title_of(&name), &["name"], 0.0);
        t.set_ellipsize(gtk::pango::EllipsizeMode::End);
        texts.append(&t);
        let dur = if name.ends_with(".m4a") { mp4_duration(path) } else { None };
        let dur = dur.filter(|d| *d != 0.0).map_or("—".into(), fmt_dur);
        texts.append(&theme::label(&format!("{dur}  ·  {:.1} MB", size_of(path) as f64 / 1e6), &["meta"], 0.0));
        row.append(&texts);
        let play = GlassButton::new(None).with_icon(assets::icon("play")).with_height(50);
        let (w, p) = (Rc::downgrade(self), path.to_path_buf());
        play.connect_clicked(move |_| {
            if let Some(a) = w.upgrade() {
                a.play(&p);
            }
        });
        self.play_buttons.borrow_mut().insert(path.to_path_buf(), play.clone());
        row.append(&play);
        let delete = GlassButton::new(None).with_icon(assets::icon("trash")).with_height(50);
        let (w, p) = (Rc::downgrade(self), path.to_path_buf());
        delete.connect_clicked(move |_| {
            if let Some(a) = w.upgrade() {
                a.delete(&p);
            }
        });
        row.append(&delete);
        row
    }

    // ---- playback ----

    fn play(self: &Rc<Self>, path: &Path) {
        if self.recording.get() {
            return;
        }
        if self.playing.borrow().as_deref() == Some(path) {
            self.stop_playing();
            return;
        }
        self.stop_playing();
        let Ok(player) = gst::ElementFactory::make("playbin").build() else { return };
        let Ok(uri) = glib::filename_to_uri(path, None) else { return };
        player.set_property("uri", uri.as_str());
        if let Ok(sink) = gst::ElementFactory::make("pulsesink").build() {
            player.set_property("audio-sink", &sink);
        }
        let w = Rc::downgrade(self);
        let guard = player.bus().unwrap().add_watch_local(move |_, msg| {
            if matches!(msg.type_(), gst::MessageType::Eos | gst::MessageType::Error) {
                let w = w.clone();
                glib::idle_add_local_once(move || {
                    if let Some(a) = w.upgrade() {
                        a.stop_playing();
                    }
                });
            }
            glib::ControlFlow::Continue
        });
        let Ok(guard) = guard else { return };
        let _ = player.set_state(gst::State::Playing);
        self.player.replace(Some((player, guard)));
        self.playing.replace(Some(path.to_path_buf()));
        if let Some(b) = self.play_buttons.borrow().get(path) {
            b.set_icon(Some(assets::icon("stop")));
            b.set_kind("lit");
        }
    }

    fn stop_playing(&self) {
        if let Some((p, guard)) = self.player.take() {
            let _ = p.set_state(gst::State::Null);
            drop(guard);
        }
        if let Some(path) = self.playing.take() {
            if let Some(b) = self.play_buttons.borrow().get(&path) {
                b.set_icon(Some(assets::icon("play")));
                b.set_kind("");
            }
        }
    }

    fn delete(self: &Rc<Self>, path: &Path) {
        let (w, p) = (Rc::downgrade(self), path.to_path_buf());
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        self.win.confirm("Delete this recording?", &name, "Delete", true, move || {
            let Some(a) = w.upgrade() else { return };
            if a.playing.borrow().as_deref() == Some(p.as_path()) {
                a.stop_playing();
            }
            if let Err(e) = std::fs::remove_file(&p) {
                let msg = e.to_string();
                let msg = msg.split(" (os error").next().unwrap_or(&msg).to_string();
                a.status.set_text(&format!("Could not delete: {msg}"));
            }
            a.refresh_list();
        });
    }
}

/// the level strip: the last STRIP_S seconds' peaks on a dB scale, newest at the right
fn draw_strip(cr: &cairo::Context, w: f64, h: f64, peaks: &[f64]) {
    let mid = h / 2.0;
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.08);
    cr.rectangle(0.0, mid - 0.5, w, 1.0);
    let _ = cr.fill();
    let n = (STRIP_S * RATE as f64 / CHUNK as f64) as usize;
    let step = w / n as f64;
    let x0 = w - peaks.len() as f64 * step;
    for (i, &p) in peaks.iter().enumerate() {
        // dB scale: -60 dBFS at the line, 0 dBFS at the edge
        let db = 20.0 * p.max(1e-6).log10();
        let bar = ((db.min(0.0) + 60.0) / 60.0 * (h / 2.0 - 2.0)).max(1.0);
        let (r, g, b) = if p > 0.98 { RED } else { (0.75, 0.92, 1.0) };
        cr.set_source_rgba(r, g, b, 0.9);
        cr.rectangle(x0 + i as f64 * step, mid - bar, (step - 1.0).max(1.0), 2.0 * bar);
        let _ = cr.fill();
    }
}

fn main() -> glib::ExitCode {
    if let Err(e) = gst::init() {
        eprintln!("titan-recorder: GStreamer: {e}");
        return glib::ExitCode::FAILURE;
    }
    app::run("org.titanpocket.recorder", Some("titan-recorder"), move |a| {
        let r = App::new(a);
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
    fn names_and_boxes() {
        assert_eq!(fmt_dur(65.9), "1:05");
        assert_eq!(fmt_dur(3725.0), "1:02:05");
        assert_eq!(fmt_dur(-3.0), "0:00");
        assert_eq!(title_of("Recording_2026-11-24_18-49-07.m4a"), "2026-11-24  18:49");
        assert_eq!(title_of("memo.m4a"), "memo.m4a");
        assert_eq!(part_path(Path::new("/r/a.m4a")), PathBuf::from("/r/.a.m4a.part"));
        let mut b = vec![0u8; 8];
        b.extend_from_slice(b"mvhd");
        b.extend_from_slice(&[0, 0, 0, 0]); // version 0, flags
        b.extend_from_slice(&[0u8; 8]); // times
        b.extend_from_slice(&1000u32.to_be_bytes());
        b.extend_from_slice(&2500u32.to_be_bytes());
        assert_eq!(mp4_duration_of(&b), Some(2.5));
    }
}
