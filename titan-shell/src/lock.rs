//! The lock screen (Weston's titan_lock, ported call for call; docs/desktop.md, "Lock screen"):
//! on the Home wallpaper under a light veil, a flip clock (two dark glass cards, hours and
//! minutes; when one changes its old top half folds down over the hinge and the new bottom half
//! unfolds), the date, and a water bubble floating below. Pull the bubble and it stretches toward
//! the finger (the droplet membrane, bulging); let go and it wobbles back. Pull it hard (past
//! POP_DIST radii) and it pops: a ring, a spray of droplets, a vibration tick, and the session
//! unlocks. Enter or Space pops it from the keyboard. Top right, the status: the cellular signal,
//! the VPN's shield while it's up, the battery and its percentage; popped, it fades out first
//! (STATUS_FADE_MS), so it's gone before the unlock brings the top bar's own.
//!
//! The bubble floats a slow lazy path over its space, and uphill: the accelerometer (titan-sensord
//! at 25 Hz, while the screen is lit) gives it buoyancy, and it bumps soft walls. It refracts what
//! is behind it (the static layer seen through a lens, a faint rainbow at the rim): on the GPU
//! (lens.glsl), or on the CPU (refract) where the shader can't be compiled. A frame is render
//! nodes (gpu.rs): the back, the cards, the status and the still skin as textures uploaded once.
//! Untouched for REST_AFTER_MS, it floats back into the background (smaller, fainter, its drift
//! and wobble settling) and holds still: no physics, no accelerometer, a frame only when
//! something on the screen changes (the clock, the status, a call or text, what plays). A touch
//! anywhere, the screen coming on or a ringing call brings it forward again.
//!
//! What plays (titan-music's /run/titan/nowplaying, media.rs): a glass bar above the hint, the
//! album art, the title and artist, and big previous, play/pause and next buttons (taps go to
//! the player's socket); the bubble then floats between the clock and the bar. Not during a
//! call.
//!
//! A ringing alarm (titan-alarmd's /run/titan-alarm) takes the bar's place: its time and label,
//! and big Snooze and Stop buttons (to titan-alarmd's socket).
//!
//! Calls and texts: titan-call-watch keeps /run/titan-lockinfo (call=ringing|active|none,
//! caller=, since=, texts=). Never a text's sender or words, only how many. A ringing call grows
//! the bubble and puts the number in it ("Pull the bubble to answer"); popping it then asks for
//! the answer (/run/titan/call.answer) before it unlocks. A call in progress shows its time.
//!
//! The session lock (ext-session-lock-v1, titan-comp's lock.rs): titan-powerkey asks for it with
//! /run/titan/lock.request (taken and deleted here) and waits for /run/titan/locked (there while
//! locked); titan-comp says `idle` after the screen timeout: then it locks and writes "off" to
//! titan-powerkey's FIFO (/run/titan-powerkey.ctl), the screen off. The screen going off any
//! other way (/run/titan/screen.off appears) locks too, as does titan-comp's `lock` (the session
//! is locked and the lock screen's client went away: a restarted shell). Frames: 60 fps while
//! something moves, 20 for the lazy float, 1 while the screen is off or the bubble rests (and
//! then drawn only when something changed).
//!
//! For screenshots: TITAN_SHELL_TIME="HH:MM" (or a file holding it: flip::test_time) and
//! TITAN_SHELL_DATE hold the clock and the date, TITAN_SHELL_LOCK_FLOAT holds the bubble at that
//! place on its path (no drift, no nudges), TITAN_SHELL_STATUS the status; TITAN_SHELL_SOUNDS=0
//! keeps it quiet.
//!
//! Unlocking onto Home, the lock screen's background fades out and its clock falls into Home's
//! (home.rs, draw_trans): titan-comp holds the lock screen's last frame until Home's first frame
//! of it is up. Onto an app, titan-comp drops the lock screen down its shaft as before.

use gtk::{
    cairo::{self, Context, Format, ImageSurface},
    gdk, gio, glib, graphene,
    prelude::*,
    subclass::prelude::*,
};
use std::{
    cell::{Cell, RefCell},
    f64::consts::PI,
    path::Path,
    rc::Rc,
    time::{Duration, SystemTime},
};

use crate::{
    auth::{self, Act, Entry, Finger},
    draw::{FONT, baseline, font, rounded_rect, set_rgb_a, shadow, text_draw, text_width},
    drop::{DROP_N, Drop},
    flip::{self, Geom},
    gpu::{self, Shader, Textures},
    layer::SessionLock,
    media,
    status::{self, Status},
};

const CARD_W: f64 = 300.0;
const CARD_H: f64 = 250.0;
const CARD_GAP: f64 = 20.0;
const CARD_Y: f64 = 130.0;
const GEOM: Geom = Geom { w: CARD_W, h: CARD_H, r: 26.0, font: 200.0 };
const BUBBLE_R: f64 = 52.0; // at rest; Lock::r is the radius now
const CALL_R: f64 = 84.0; // during a call: room for the caller
const POP_DIST: f64 = 2.4; // bubble radii from its middle: pops
const REST_AFTER_MS: f64 = 6000.0; // untouched this long: the bubble rests in the background
const REST_IN_S: f64 = 1.2; // floating back
const REST_OUT_S: f64 = 0.35; // coming forward on a touch
const REST_SCALE: f64 = 0.28; // rested: 72 % of its size
const REST_FADE: f64 = 0.45; // and 55 % of its opacity
/// the unlock's pace: the pop, the lock screen falling away (titan-comp's FALL_MS) and the
/// cards into Home (home.rs TRANS_MS) all run this much faster than they were drawn up (user,
/// 2026-11-15: it felt drawn out)
const POP_SPEED: f64 = 2.0;
const POP_MS: f64 = 520.0 / POP_SPEED; // then unlock
const DROPS: usize = 22;
const STATUS_FADE_MS: f64 = 300.0 / POP_SPEED; // popped: the status glyphs go first (the top bar's come next)
const STATUS_H: f64 = 70.0; // their strip, at the top
const ACCENT: u32 = 0xFFD24A;
/// the player bar: its height, the artwork's and the buttons' size (big: a shaky finger), above
/// the hint
const BAR_H: f64 = 112.0;
const BAR_ART: f64 = 88.0;
const BTN_D: f64 = 88.0;
const BTN_GAP: f64 = 8.0;
const BAR_CMDS: [&str; 3] = ["prev", "toggle", "next"];
/// the alarm's buttons in the bar: Snooze, Stop
const ALARM_BTN_W: f64 = 170.0;

const INFO: &str = "/run/titan-lockinfo";
const ANSWER: &str = "/run/titan/call.answer";
const LOCKED_FLAG: &str = "/run/titan/locked";
const LOCK_REQUEST: &str = "/run/titan/lock.request";
const SCREEN_OFF: &str = "/run/titan/screen.off";
const POWERKEY_CTL: &str = "/run/titan-powerkey.ctl";
const SOUNDS: &str = "/usr/local/share/titan/sounds";
const SPEAKER: &str = "/proc/asound/card0/pcm7p/sub0/status";

#[derive(Clone, Copy, PartialEq)]
enum Call {
    None,
    Ringing,
    Active,
}

#[derive(Clone, Copy, Default)]
struct Spray {
    x: f64,
    y: f64,
    vx: f64,
    vy: f64,
    r: f64,
}

fn now_ms() -> f64 {
    glib::monotonic_time() as f64 / 1000.0
}

fn screen_off() -> bool {
    Path::new(SCREEN_OFF).exists()
}

fn surface(fmt: Format, w: f64, h: f64) -> ImageSurface {
    ImageSurface::create(fmt, w.ceil().max(1.0) as i32, h.ceil().max(1.0) as i32).unwrap()
}

/// the date under the clock ("Wednesday, November 11")
fn date() -> String {
    if let Ok(d) = std::env::var("TITAN_SHELL_DATE") {
        return d;
    }
    glib::DateTime::now_local().ok().and_then(|n| n.format("%A, %B %-d").ok()).map(|s| s.to_string()).unwrap_or_default()
}

/// the UI sounds (userspace/debian/sounds) through pw-play; a sleeping speaker takes ~250 ms to
/// wake, so then the copy with silence in front (-cold) plays; "wake" is only silence, played
/// while the bubble is held so the speaker is on by the time it pops
fn sound(name: &str) {
    if std::env::var("TITAN_SHELL_SOUNDS").is_ok_and(|v| v == "0") {
        return;
    }
    let awake = std::fs::read_to_string(SPEAKER).map_or(true, |s| !s.starts_with("closed"));
    if name == "wake" && awake {
        return;
    }
    let path = format!("{SOUNDS}/{name}{}.wav", if awake || name == "wake" { "" } else { "-cold" });
    if !Path::new(&path).exists() || !Path::new("/usr/bin/pw-play").exists() {
        return;
    }
    spawn(&["/usr/bin/pw-play", &path], &[]); // the session's own PipeWire
}

fn spawn(argv: &[&str], env: &[(&str, &str)]) {
    use std::os::unix::process::CommandExt;
    let mut c = std::process::Command::new(argv[0]);
    c.args(&argv[1..]).stdin(std::process::Stdio::null());
    for (k, v) in env {
        c.env(k, v);
    }
    unsafe {
        c.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    // reaped by a thread: no zombies
    if let Ok(mut child) = c.spawn() {
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
}

fn vibrate() {
    if Path::new("/usr/local/bin/titan-vibrate").exists() {
        spawn(&["/usr/local/bin/titan-vibrate", "tick"], &[]);
    }
}

/// one channel (B G R x = 0 1 2) of the static layer at (x, y), bilinear
#[inline]
fn sample(px: &[u8], stride: usize, w: usize, h: usize, x: f64, y: f64, c: usize) -> f64 {
    let x = x.clamp(0.0, w as f64 - 1.001);
    let y = y.clamp(0.0, h as f64 - 1.001);
    let (x0, y0) = (x as usize, y as usize);
    let (fx, fy) = (x - x0 as f64, y - y0 as f64);
    let p = y0 * stride + x0 * 4 + c;
    (px[p] as f64 * (1.0 - fx) + px[p + 4] as f64 * fx) * (1.0 - fy)
        + (px[p + stride] as f64 * (1.0 - fx) + px[p + stride + 4] as f64 * fx) * fy
}

pub struct Lock {
    width: f64,
    height: f64,
    /// wallpaper, date, status, hint, card shadows
    back: Option<ImageSurface>,
    /// hours, minutes: at rest
    card: [Option<ImageSurface>; 2],
    /// the droplet while its skin is still
    drop_img: Option<ImageSurface>,
    /// the status glyphs (a strip at the top, over the back): they fade first on unlock
    status_surf: Option<ImageSurface>,
    /// where the bubble rests (it's pulled from there): a little body on the lazy path's
    /// spring, floated uphill by the phone's tilt
    hx: f64,
    hy: f64,
    hvx: f64,
    hvy: f64,
    body_ok: bool,
    wall_hit: [bool; 4],
    /// the accelerometer, low-passed (while the screen is lit)
    acc: Option<titan_ui::sensors::Source>,
    gx: f64,
    gy: f64,
    gz: f64,
    /// the cards' text, and before a flip
    shown: [String; 2],
    old: [String; 2],
    flip_start: [f64; 2],
    clock_at: f64,
    date: String,
    status: Status,
    status_at: f64,
    last: f64,
    /// the drift's clock: still while held
    float_t: f64,
    nudge_t: f64,
    /// TITAN_SHELL_LOCK_FLOAT: the float held there, no nudges (screenshots)
    float_held: bool,
    drop: Drop,
    cx: f64,
    cy: f64,
    /// offset from the float, and speed
    ox: f64,
    oy: f64,
    ovx: f64,
    ovy: f64,
    holding: bool,
    fx: f64,
    fy: f64,
    pop_start: f64,
    drops: [Spray; DROPS],
    /// the pop is done: unlock
    pub unlocked: bool,
    /// the bubble's radius: grows for a call
    r: f64,
    call: Call,
    caller: String,
    call_since: i64,
    texts: i32,
    info_mtime: Option<SystemTime>,
    info_read: bool,
    info_at: f64,
    /// what plays, and its artwork (its path, the image)
    media: Option<media::Now>,
    media_mtime: Option<SystemTime>,
    media_read: bool,
    media_art: Option<(String, ImageSurface)>,
    alarm: Option<media::Alarm>,
    alarm_mtime: Option<SystemTime>,
    alarm_read: bool,
    rng: u64,
    /// the last touch (or the screen coming on); resting: untouched long enough; rest: 0 in
    /// front .. 1 back and still
    touch_at: f64,
    resting: bool,
    rest: f64,
    screen_was_off: bool,
    /// resting, something on the screen changed: one frame
    dirty: bool,
    /// titan-auth's secret (its kind; looked at every SECRET_CHECK_MS) and, popped with one
    /// set, the entry pane (auth.rs); authed: the secret or a finger was right
    secret: Option<titan_auth::Kind>,
    secret_at: f64,
    entry: Option<Entry>,
    /// the emergency call pane over the entry pane (sos.rs)
    sos: Option<crate::sos::Sos>,
    authed: bool,
    /// the fingerprint watcher while the screen is lit, and when to ask again after the sensor
    /// was unavailable
    finger: Option<Finger>,
    finger_retry: f64,
}

impl Lock {
    fn new() -> Lock {
        let seed = glib::real_time() as u64 | 1;
        let mut lk = Lock {
            width: 0.0,
            height: 0.0,
            back: None,
            card: [None, None],
            drop_img: None,
            status_surf: None,
            hx: 0.0,
            hy: 0.0,
            hvx: 0.0,
            hvy: 0.0,
            body_ok: false,
            wall_hit: [false; 4],
            acc: None,
            gx: 0.0,
            gy: 0.0,
            gz: 0.0,
            shown: flip::time(),
            old: [String::new(), String::new()],
            flip_start: [0.0; 2],
            clock_at: now_ms(),
            date: date(),
            status: status::read_status(),
            status_at: now_ms(),
            last: now_ms(),
            float_t: 0.0,
            nudge_t: 0.0,
            float_held: false,
            drop: Drop { max_out: 1.1, ..Default::default() }, // stretches far before it pops
            cx: 0.0,
            cy: 0.0,
            ox: 0.0,
            oy: 0.0,
            ovx: 0.0,
            ovy: 0.0,
            holding: false,
            fx: 0.0,
            fy: 0.0,
            pop_start: 0.0,
            drops: [Spray::default(); DROPS],
            unlocked: false,
            r: BUBBLE_R,
            call: Call::None,
            caller: String::new(),
            call_since: 0,
            texts: 0,
            info_mtime: None,
            info_read: false,
            info_at: 0.0,
            media: None,
            media_mtime: None,
            media_read: false,
            media_art: None,
            alarm: None,
            alarm_mtime: None,
            alarm_read: false,
            rng: seed,
            touch_at: now_ms(),
            resting: false,
            rest: 0.0,
            screen_was_off: false,
            dirty: true,
            secret: auth::secret_kind(),
            secret_at: now_ms(),
            entry: None,
            sos: None,
            authed: false,
            finger: None,
            finger_retry: 0.0,
        };
        // somewhere new along its path
        let held: Option<f64> = std::env::var("TITAN_SHELL_LOCK_FLOAT").ok().and_then(|v| v.parse().ok());
        lk.float_held = held.is_some();
        lk.float_t = held.unwrap_or((lk.rand() % 200) as f64);
        lk.nudge_t = lk.float_t + 1.0;
        lk.info();
        lk.media_info();
        lk.alarm_info();
        // a call already ringing: the bubble starts grown
        if lk.call != Call::None {
            lk.r = CALL_R;
        }
        let (x, y) = lk.bubble_rest();
        lk.cx = x;
        lk.cy = y;
        lk
    }

    fn rand(&mut self) -> u64 {
        // xorshift64
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        self.rng
    }

    fn card_x(&self, i: usize) -> f64 {
        ((self.width - 2.0 * CARD_W - CARD_GAP) / 2.0).trunc() + i as f64 * (CARD_W + CARD_GAP)
    }

    fn render_card(&mut self, i: usize) {
        let s = surface(Format::ARgb32, CARD_W, CARD_H);
        {
            let cr = Context::new(&s).unwrap();
            flip::card_face(&cr, &GEOM, &self.shown[i], 0.0, 0.0, 0);
        }
        self.card[i] = Some(s);
    }

    // ---- the static layer ----

    /// `[shell] lock-wallpaper` (the Display app): one of Home's wallpapers by name, an image's
    /// path (scaled to cover), or a colour (0xAARRGGBB); "home" (the default): Home's own
    fn paint_wall(&self, cr: &Context) {
        let (w, h) = (self.width, self.height);
        let wall = crate::config::shell_key("lock-wallpaper").unwrap_or_else(|| "home".into());
        if crate::home::paint_named_wall(cr, &wall, w, h) {
            return;
        }
        if let Some(hex) = wall.strip_prefix("0x").or_else(|| wall.strip_prefix("0X"))
            && let Ok(c) = u32::from_str_radix(hex, 16)
        {
            set_rgb_a(cr, c & 0xFFFFFF, 1.0);
            let _ = cr.paint();
            return;
        }
        if wall.starts_with('/')
            && let Some(img) = crate::draw::load_image(&wall)
        {
            crate::home::paint_cover(cr, &img, w, h);
            return;
        }
        let home = crate::config::shell_key("home-wallpaper").unwrap_or_else(|| "aurora".into()).to_lowercase();
        crate::home::paint_home_wall(cr, &home, w, h);
    }

    /// Top right: the cellular signal, the VPN's shield while it's up, the battery (the
    /// design's 26 x 16 box: green while charging, red when low) and "96 %"
    fn draw_status(&self, cr: &Context) {
        let k = 30.0 / 26.0;
        let cy = 34.0;
        let mut x = self.width - 24.0;
        if let Some((level, charging)) = self.status.battery {
            let text = format!("{level} %");
            font(cr, FONT, true, 21.0);
            let ext = cr.text_extents(&text).unwrap();
            x -= ext.x_advance();
            text_draw(cr, &text, x, cy + ext.height() / 2.0 - 1.0, 0.0, 1.0, 1.0, 3.0, 0.4);
            x -= 12.0 + 26.0 * k;
            let _ = cr.save();
            cr.translate(x, cy - 8.0 * k);
            cr.scale(k, k);
            cr.set_line_width(1.8);
            cr.set_source_rgba(1.0, 1.0, 1.0, 1.0);
            rounded_rect(cr, 1.0, 2.0, 21.0, 12.0, 3.0);
            let _ = cr.stroke();
            cr.set_line_cap(cairo::LineCap::Round);
            cr.move_to(24.5, 6.0);
            cr.line_to(24.5, 10.0);
            let _ = cr.stroke();
            if level <= 15 {
                cr.set_source_rgba(1.0, 0.35, 0.35, 1.0);
            } else if charging {
                cr.set_source_rgba(0.45, 0.9, 0.45, 1.0);
            }
            rounded_rect(cr, 3.5, 4.5, (15.0 * level as f64 / 100.0).max(3.0), 7.0, 1.5);
            let _ = cr.fill();
            let _ = cr.restore();
        }
        // the panel's glyphs, at the battery's scale: the shield, then the bars
        let glyph = |cr: &Context, x: f64, w: f64, f: &dyn Fn(&Context, f64, f64)| {
            let _ = cr.save();
            cr.translate(x, cy - 8.0 * k);
            cr.scale(k, k);
            f(cr, w, 16.0);
            let _ = cr.restore();
        };
        if self.status.vpn {
            x -= 12.0 + 14.0 * k;
            glyph(cr, x, 14.0, &|cr, w, h| crate::panel::draw_shield(cr, w, h));
        }
        x -= 12.0 + 18.0 * k;
        let bars = self.status.cell;
        glyph(cr, x, 18.0, &|cr, w, h| crate::panel::draw_cell(cr, w, h, bars));
    }

    /// "3 new messages" in a glass pill under the date
    fn draw_texts(&self, cr: &Context) {
        if self.texts <= 0 {
            return;
        }
        let text = if self.texts == 1 { "1 new message".to_string() } else { format!("{} new messages", self.texts) };
        let (h, y) = (38.0, CARD_Y + CARD_H + 80.0);
        font(cr, FONT, true, 17.0);
        let tw = text_width(cr, &text, 0.0);
        let w = tw + 33.0 + 18.0;
        let x = (self.width - w) / 2.0;
        shadow(cr, x, y, w, h, h / 2.0, 6.0, 14.0, 0.35);
        rounded_rect(cr, x, y, w, h, h / 2.0);
        cr.set_source_rgba(0.04, 0.07, 0.16, 0.5);
        let _ = cr.fill_preserve();
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.22);
        cr.set_line_width(1.0);
        let _ = cr.stroke();
        set_rgb_a(cr, ACCENT, 1.0);
        cr.arc(x + 14.0 + 4.5, y + h / 2.0, 4.5, 0.0, 2.0 * PI);
        let _ = cr.fill();
        text_draw(cr, &text, x + 33.0, baseline(cr, y, h), 0.0, 1.0, 1.0, 2.0, 0.4);
    }

    /// in the bubble: the caller and "Incoming call", or the call's time
    fn draw_call(&self, cr: &Context) {
        let a = (self.r - BUBBLE_R) / (CALL_R - BUBBLE_R);
        if self.call == Call::None || a < 0.3 {
            return;
        }
        let a = ((a - 0.3) / 0.7).min(1.0);
        let status = if self.call == Call::Ringing {
            "Incoming call".to_string()
        } else {
            let now = glib::real_time() / 1_000_000;
            let t = if self.call_since != 0 { (now - self.call_since).max(0) } else { 0 };
            format!("{}:{:02}", t / 60, t % 60)
        };
        let src: Vec<char> = if self.caller.is_empty() { "Unknown".chars().collect() } else { self.caller.chars().collect() };
        font(cr, FONT, true, 17.0);
        // too wide: shortened from the left (a number's end is what tells)
        let mut off = 0;
        let mut name: String = src.iter().collect();
        while text_width(cr, &name, 0.0) > 1.7 * self.r && src.len() - off > 4 {
            off += 1;
            name = format!("\u{2026}{}", src[off..].iter().collect::<String>());
        }
        let w = text_width(cr, &name, 0.0);
        text_draw(cr, &name, self.cx - w / 2.0, self.cy - 2.0, 0.0, a, 1.0, 2.0, 0.6);
        font(cr, FONT, false, 14.0);
        let w = text_width(cr, &status, 0.0);
        text_draw(cr, &status, self.cx - w / 2.0, self.cy + 20.0, 0.0, 0.85 * a, 1.0, 2.0, 0.6);
    }

    /// the static layer: the wallpaper, the cards' shadows (unless not), the date, the texts'
    /// pill, the hint (the status is a layer of its own)
    fn paint_back(&self, card_shadows: bool) -> ImageSurface {
        let back = surface(Format::Rgb24, self.width, self.height);
        {
            let cr = Context::new(&back).unwrap();
            self.paint_wall(&cr);
            // a light veil: the lock screen reads as "not yet"
            cr.set_source_rgba(0.03, 0.05, 0.12, 0.25);
            let _ = cr.paint();
            if card_shadows {
                for i in 0..2 {
                    shadow(&cr, self.card_x(i), CARD_Y, CARD_W, CARD_H, 26.0, 14.0, 30.0, 0.45);
                }
            }
            font(&cr, FONT, true, 28.0);
            let ext = cr.text_extents(&self.date).unwrap();
            text_draw(&cr, &self.date, (self.width - ext.x_advance()) / 2.0, CARD_Y + CARD_H + 58.0, 0.0, 1.0, 1.0, 3.0, 0.4);
            self.draw_texts(&cr);
            self.draw_media(&cr);
            self.draw_alarm(&cr);
            let hint = if self.call == Call::Ringing { "Pull the bubble to answer" } else { "Pull the bubble to unlock" };
            font(&cr, FONT, false, 16.0);
            let ext = cr.text_extents(hint).unwrap();
            text_draw(&cr, hint, (self.width - ext.x_advance()) / 2.0, self.height - 26.0, 0.0, 0.75, 1.0, 2.0, 0.4);
        }
        back
    }

    fn render_back(&mut self) {
        self.back = Some(self.paint_back(true));
        let st = surface(Format::ARgb32, self.width, STATUS_H);
        self.draw_status(&Context::new(&st).unwrap());
        self.status_surf = Some(st);
    }

    /// what Home needs to take the lock screen's clock into its own on unlock: the background
    /// without the cards or their shadows, where the cards are, their size
    pub fn handoff(&self) -> Option<(ImageSurface, [(f64, f64); 2], Geom)> {
        (self.width > 0.0).then(|| (self.paint_back(false), [(self.card_x(0), CARD_Y), (self.card_x(1), CARD_Y)], GEOM))
    }

    fn back_changed(&mut self) {
        if self.back.is_some() {
            self.render_back();
        }
        self.dirty = true;
    }

    /// the lock info (titan-call-watch's); true if anything changed
    fn info(&mut self) -> bool {
        let m = std::fs::metadata(INFO).and_then(|m| m.modified()).ok();
        if self.info_read && m == self.info_mtime {
            return false;
        }
        self.info_read = true;
        self.info_mtime = m;
        let (mut call, mut caller, mut since, mut texts) = (Call::None, String::new(), 0i64, 0i32);
        for line in std::fs::read_to_string(INFO).unwrap_or_default().lines() {
            match line.split_once('=') {
                Some(("call", "ringing")) => call = Call::Ringing,
                Some(("call", "active")) => call = Call::Active,
                Some(("caller", v)) => caller = v.chars().take(47).collect(),
                Some(("since", v)) => since = v.trim().parse().unwrap_or(0),
                Some(("texts", v)) => texts = v.trim().parse().unwrap_or(0),
                _ => {}
            }
        }
        // the hint and the texts' pill are on the static layer
        // (and the player bar, which steps aside for any call)
        let back = texts != self.texts
            || (call == Call::Ringing) != (self.call == Call::Ringing)
            || (call == Call::None) != (self.call == Call::None);
        self.call = call;
        self.caller = caller;
        self.call_since = since;
        self.texts = texts;
        if back {
            self.back_changed();
        }
        true
    }

    // ---- the player bar ----

    /// the player bar shows: something plays (or is paused), no call and no alarm ringing
    fn media_shown(&self) -> bool {
        self.media.is_some() && self.call == Call::None && self.alarm.is_none()
    }

    /// the alarm's bar shows: an alarm rings and no call
    fn alarm_shown(&self) -> bool {
        self.alarm.is_some() && self.call == Call::None
    }

    /// titan-alarmd's ringing file; true if anything changed
    fn alarm_info(&mut self) -> bool {
        let m = std::fs::metadata(media::ALARM).and_then(|m| m.modified()).ok();
        if self.alarm_read && m == self.alarm_mtime {
            return false;
        }
        self.alarm_read = true;
        self.alarm_mtime = m;
        let a = media::read_alarm();
        if a == self.alarm {
            return false;
        }
        self.alarm = a;
        self.back_changed();
        true
    }

    /// the alarm's buttons: (x, y, w, h) of Snooze (if it snoozes) and Stop
    fn alarm_buttons(&self) -> (Option<(f64, f64, f64, f64)>, (f64, f64, f64, f64)) {
        let (x, y, w, h) = self.bar_rect();
        let bh = BTN_D;
        let by = y + (h - bh) / 2.0;
        let stop = (x + w - 12.0 - ALARM_BTN_W, by, ALARM_BTN_W, bh);
        let snooze = self.alarm.as_ref().is_some_and(|a| a.snooze).then(|| (stop.0 - 10.0 - ALARM_BTN_W, by, ALARM_BTN_W, bh));
        (snooze, stop)
    }

    /// the ringing alarm's bar: the time and label, Snooze and Stop
    fn draw_alarm(&self, cr: &Context) {
        if !self.alarm_shown() {
            return;
        }
        let Some(a) = self.alarm.as_ref() else { return };
        let (x, y, w, h) = self.bar_rect();
        shadow(cr, x, y, w, h, 24.0, 8.0, 22.0, 0.4);
        rounded_rect(cr, x, y, w, h, 24.0);
        cr.set_source_rgba(0.04, 0.07, 0.16, 0.62);
        let _ = cr.fill_preserve();
        set_rgb_a(cr, ACCENT, 0.7);
        cr.set_line_width(1.5);
        let _ = cr.stroke();
        let (snooze, stop) = self.alarm_buttons();
        let tx = x + 20.0;
        let max = snooze.unwrap_or(stop).0 - 12.0 - tx;
        font(cr, FONT, true, 40.0);
        let time = Self::fit(cr, &a.time, max);
        text_draw(cr, &time, tx, y + h / 2.0 + 4.0, 0.0, 1.0, 1.0, 2.0, 0.4);
        font(cr, FONT, false, 17.0);
        let lbl = Self::fit(cr, &a.label, max);
        text_draw(cr, &lbl, tx, y + h / 2.0 + 30.0, 0.0, 0.85, 1.0, 2.0, 0.4);
        let pill = |cr: &Context, r: (f64, f64, f64, f64), text: &str, strong: bool| {
            rounded_rect(cr, r.0, r.1, r.2, r.3, r.3 / 2.0);
            if strong {
                set_rgb_a(cr, ACCENT, 0.9);
            } else {
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.14);
            }
            let _ = cr.fill_preserve();
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.35);
            cr.set_line_width(1.2);
            let _ = cr.stroke();
            font(cr, FONT, true, 24.0);
            let tw = text_width(cr, text, 0.0);
            if strong {
                cr.set_source_rgba(0.08, 0.08, 0.12, 1.0);
                cr.move_to(r.0 + (r.2 - tw) / 2.0, baseline(cr, r.1, r.3));
                let _ = cr.show_text(text);
            } else {
                text_draw(cr, text, r.0 + (r.2 - tw) / 2.0, baseline(cr, r.1, r.3), 0.0, 1.0, 1.0, 2.0, 0.4);
            }
        };
        if let Some(r) = snooze {
            pill(cr, r, "Snooze", false);
        }
        pill(cr, stop, "Stop", true);
    }

    /// a tap on Snooze or Stop; true if it was one
    fn press_alarm(&mut self, x: f64, y: f64) -> bool {
        if !self.alarm_shown() {
            return false;
        }
        let inside = |r: (f64, f64, f64, f64)| x >= r.0 - 6.0 && x <= r.0 + r.2 + 6.0 && y >= r.1 - 6.0 && y <= r.1 + r.3 + 6.0;
        let (snooze, stop) = self.alarm_buttons();
        let cmd = if snooze.is_some_and(inside) {
            "snooze"
        } else if inside(stop) {
            "stop"
        } else {
            return false;
        };
        let ctl = self.alarm.as_ref().map(|a| a.ctl.clone()).unwrap_or_default();
        media::send(&ctl, cmd);
        vibrate();
        // gone at once; titan-alarmd removes its file a moment later
        self.alarm = None;
        self.back_changed();
        true
    }

    /// x, y, w, h
    fn bar_rect(&self) -> (f64, f64, f64, f64) {
        let (w, h) = (if self.width > 0.0 { self.width } else { 720.0 }, if self.height > 0.0 { self.height } else { 720.0 });
        (24.0, h - 48.0 - BAR_H, w - 48.0, BAR_H)
    }

    /// the buttons' middles: previous, play/pause, next
    fn bar_buttons(&self) -> [(f64, f64); 3] {
        let (x, y, w, h) = self.bar_rect();
        let cy = y + h / 2.0;
        let next = x + w - 12.0 - BTN_D / 2.0;
        [(next - 2.0 * (BTN_D + BTN_GAP), cy), (next - (BTN_D + BTN_GAP), cy), (next, cy)]
    }

    /// titan-music's now-playing file; true if anything changed
    fn media_info(&mut self) -> bool {
        let m = std::fs::metadata(media::NOW).and_then(|m| m.modified()).ok();
        if self.media_read && m == self.media_mtime {
            return false;
        }
        self.media_read = true;
        self.media_mtime = m;
        let now = media::read();
        if now == self.media {
            return false;
        }
        let art = now.as_ref().map(|n| n.art.clone()).unwrap_or_default();
        if self.media_art.as_ref().map(|a| a.0.as_str()) != Some(art.as_str()) {
            self.media_art = if art.is_empty() { None } else { crate::draw::load_image(&art).map(|i| (art, i)) };
        }
        self.media = now;
        self.back_changed();
        true
    }

    /// text cut with an ellipsis to fit max px in the current font
    fn fit(cr: &Context, text: &str, max: f64) -> String {
        if text_width(cr, text, 0.0) <= max {
            return text.to_string();
        }
        let mut c: Vec<char> = text.chars().collect();
        while !c.is_empty() {
            c.pop();
            let t = format!("{}\u{2026}", c.iter().collect::<String>().trim_end());
            if text_width(cr, &t, 0.0) <= max {
                return t;
            }
        }
        String::new()
    }

    /// the bar: glass, the artwork, the title and artist, previous, play/pause and next
    fn draw_media(&self, cr: &Context) {
        if !self.media_shown() {
            return;
        }
        let Some(n) = self.media.as_ref() else { return };
        let (x, y, w, h) = self.bar_rect();
        shadow(cr, x, y, w, h, 24.0, 8.0, 22.0, 0.4);
        rounded_rect(cr, x, y, w, h, 24.0);
        cr.set_source_rgba(0.04, 0.07, 0.16, 0.55);
        let _ = cr.fill_preserve();
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.22);
        cr.set_line_width(1.0);
        let _ = cr.stroke();
        // the artwork, rounded; a faint square without one
        let (ax, ay) = (x + 12.0, y + (h - BAR_ART) / 2.0);
        let _ = cr.save();
        rounded_rect(cr, ax, ay, BAR_ART, BAR_ART, 14.0);
        cr.clip();
        match self.media_art.as_ref() {
            Some((_, img)) => {
                let k = (BAR_ART / img.width() as f64).max(BAR_ART / img.height() as f64);
                cr.translate(ax + (BAR_ART - img.width() as f64 * k) / 2.0, ay + (BAR_ART - img.height() as f64 * k) / 2.0);
                cr.scale(k, k);
                let _ = cr.set_source_surface(img, 0.0, 0.0);
                cr.source().set_filter(cairo::Filter::Good);
                let _ = cr.paint();
            }
            None => {
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.12);
                let _ = cr.paint();
            }
        }
        let _ = cr.restore();
        // the names, between the artwork and the buttons
        let b = self.bar_buttons();
        let tx = ax + BAR_ART + 14.0;
        let max = b[0].0 - BTN_D / 2.0 - 10.0 - tx;
        font(cr, FONT, true, 19.0);
        let title = Self::fit(cr, &n.title, max);
        text_draw(cr, &title, tx, y + h / 2.0 - 6.0, 0.0, 1.0, 1.0, 2.0, 0.4);
        font(cr, FONT, false, 16.0);
        let artist = Self::fit(cr, &n.artist, max);
        text_draw(cr, &artist, tx, y + h / 2.0 + 20.0, 0.0, 0.8, 1.0, 2.0, 0.4);
        // the buttons
        for (i, &(bx, by)) in b.iter().enumerate() {
            cr.arc(bx, by, BTN_D / 2.0 - 2.0, 0.0, 2.0 * PI);
            cr.set_source_rgba(1.0, 1.0, 1.0, if i == 1 { 0.18 } else { 0.08 });
            let _ = cr.fill_preserve();
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.3);
            cr.set_line_width(1.2);
            let _ = cr.stroke();
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.95);
            let s = 11.0; // the glyphs' half size
            match i {
                1 if n.playing => {
                    rounded_rect(cr, bx - s, by - s, 0.75 * s, 2.0 * s, 2.0);
                    rounded_rect(cr, bx + 0.25 * s, by - s, 0.75 * s, 2.0 * s, 2.0);
                    let _ = cr.fill();
                }
                1 => {
                    cr.move_to(bx - 0.6 * s, by - s);
                    cr.line_to(bx + s, by);
                    cr.line_to(bx - 0.6 * s, by + s);
                    cr.close_path();
                    let _ = cr.fill();
                }
                _ => {
                    // a triangle and a bar: pointing left (previous) or right (next)
                    let d = if i == 0 { -1.0 } else { 1.0 };
                    cr.move_to(bx - d * 0.7 * s, by - 0.9 * s);
                    cr.line_to(bx + d * 0.5 * s, by);
                    cr.line_to(bx - d * 0.7 * s, by + 0.9 * s);
                    cr.close_path();
                    let _ = cr.fill();
                    let bar_x = if d > 0.0 { bx + 0.5 * s } else { bx - 0.5 * s - 0.3 * s };
                    rounded_rect(cr, bar_x, by - 0.9 * s, 0.3 * s, 1.8 * s, 1.0);
                    let _ = cr.fill();
                }
            }
        }
    }

    /// a tap on the bar's buttons; true if it was one
    fn press_media(&mut self, x: f64, y: f64) -> bool {
        if !self.media_shown() {
            return false;
        }
        let Some(i) = self.bar_buttons().iter().position(|(bx, by)| (x - bx).hypot(y - by) <= BTN_D / 2.0 + 4.0) else { return false };
        let Some(n) = self.media.as_mut() else { return false };
        media::send(&n.ctl, BAR_CMDS[i]);
        vibrate();
        if i == 1 {
            // at once; the player's file says so a moment later
            n.playing = !n.playing;
            self.back_changed();
        }
        true
    }

    // ---- the bubble ----

    /// the bubble's middle stays in here: from just under the cards (so it can float over the
    /// date) down to the hint, a margin from the sides
    fn area(&self) -> (f64, f64, f64, f64) {
        let w = if self.width > 0.0 { self.width } else { 720.0 };
        let h = if self.height > 0.0 { self.height } else { 720.0 };
        let bottom = if self.media_shown() || self.alarm_shown() { self.bar_rect().1 - 8.0 - self.r } else { h - 48.0 - self.r };
        (30.0 + self.r, CARD_Y + CARD_H + 8.0 + self.r, w - 30.0 - self.r, bottom)
    }

    /// the lazy path: all over the bubble's space, slow (typically 15 px/s), never quite
    /// repeating (two sines a little out of step on each axis)
    fn bubble_rest(&self) -> (f64, f64) {
        let t = self.float_t;
        let u = 0.62 * (t * 0.076).sin() + 0.38 * (t * 0.2 + 1.3).sin();
        let v = 0.65 * (t * 0.103 + 0.7).sin() + 0.35 * (t * 0.27 + 2.1).sin();
        let (l, top, r, b) = self.area();
        ((l + r) / 2.0 + u * (r - l) / 2.0, (top + b) / 2.0 + v * (b - top) / 2.0)
    }

    /// The bubble refracts what's behind it: inside its skin the static layer is drawn through a
    /// lens. Near the middle the light comes nearly straight through (a touch magnified); toward
    /// the edge from further out, so the surroundings out to about 1.6 radii are squeezed into
    /// the rim. Red, green and blue bend a little differently there: the soap bubble's faint
    /// rainbow fringe. It follows the membrane.
    fn refract(&self, cr: &Context) {
        let Some(back) = self.back.as_ref() else { return };
        let r0 = self.r;
        let mut rim = [0.0; DROP_N];
        let mut reach: f64 = 0.0;
        let mut round_skin = true;
        for k in 0..DROP_N {
            rim[k] = r0 * (1.0 + self.drop.o[k]);
            reach = reach.max(rim[k]);
            if self.drop.o[k].abs() > 0.004 {
                round_skin = false;
            }
        }
        reach += 1.0;
        let size = (2.0 * reach).ceil() as i32 + 2;
        let x0 = (self.cx - size as f64 / 2.0).floor() as i32;
        let y0 = (self.cy - size as f64 / 2.0).floor() as i32;
        let Ok(mut lens) = ImageSurface::create(Format::ARgb32, size, size) else { return };
        let dstride = lens.stride() as usize / 4;
        let (w, h) = (back.width() as usize, back.height() as usize);
        let sstride = back.stride() as usize;
        back.flush();
        {
            let Ok(mut dbytes) = lens.data() else { return };
            let dst: &mut [u32] = bytemuck_u32(&mut dbytes);
            let _ = back.with_data(|src| {
                for y in 0..size as usize {
                    let dy = y0 as f64 + y as f64 + 0.5 - self.cy;
                    for x in 0..size as usize {
                        let dx = x0 as f64 + x as f64 + 0.5 - self.cx;
                        let d = dx.hypot(dy);
                        if d > reach {
                            dst[y * dstride + x] = 0;
                            continue;
                        }
                        let rr = if round_skin {
                            r0
                        } else {
                            // the skin's radius this way: between two points
                            let mut a = dy.atan2(dx);
                            if a < 0.0 {
                                a += 2.0 * PI;
                            }
                            let mut fk = a / (2.0 * PI) * DROP_N as f64;
                            let i0 = fk as usize % DROP_N;
                            let i1 = (i0 + 1) % DROP_N;
                            fk -= fk.floor();
                            rim[i0] * (1.0 - fk) + rim[i1] * fk
                        };
                        let alpha = (rr - d + 0.5).clamp(0.0, 1.0); // anti-aliased skin
                        if alpha <= 0.0 {
                            dst[y * dstride + x] = 0;
                            continue;
                        }
                        let s = d / rr;
                        let e = s * s * s * s; // the edge's pull
                        let mut out = [0.0; 3];
                        if e < 0.08 {
                            // the middle: no fringe, one look
                            let f = 0.9 + 0.75 * e;
                            for (c, o) in out.iter_mut().enumerate() {
                                *o = sample(src, sstride, w, h, self.cx + dx * f, self.cy + dy * f, c);
                            }
                        } else {
                            for (c, o) in out.iter_mut().enumerate() {
                                // B, G, R: red bends least, blue most
                                let disp = if c == 2 { 0.94 } else if c == 0 { 1.07 } else { 1.0 };
                                let f = 0.9 + 0.75 * e * disp; // how far out it looks
                                *o = sample(src, sstride, w, h, self.cx + dx * f, self.cy + dy * f, c);
                            }
                        }
                        // a little brighter toward the rim, where it gathers light
                        for o in out.iter_mut() {
                            *o = (*o * (1.0 + 0.12 * e)).min(255.0);
                        }
                        dst[y * dstride + x] = (((alpha * 255.0 + 0.5) as u32) << 24)
                            | (((out[2] * alpha + 0.5) as u32) << 16)
                            | (((out[1] * alpha + 0.5) as u32) << 8)
                            | ((out[0] * alpha + 0.5) as u32);
                    }
                }
            });
        }
        lens.mark_dirty();
        let _ = cr.set_source_surface(&lens, x0 as f64, y0 as f64);
        let _ = cr.paint();
    }

    fn draw_card(&mut self, cr: &Context, i: usize, now: f64) {
        let (x, y) = (self.card_x(i), CARD_Y);
        if self.flip_start[i] > 0.0 {
            let t = (now - self.flip_start[i]) / flip::FLIP_MS;
            if t < 1.0 {
                flip::card_flipping(cr, &GEOM, &self.shown[i], &self.old[i], x, y, t);
                return;
            }
            self.flip_start[i] = 0.0;
            self.render_card(i);
        }
        let _ = cr.set_source_surface(self.card[i].as_ref().unwrap(), x, y);
        let _ = cr.paint();
    }

    /// a frame as render nodes (gpu.rs): the back, the cards and the status as textures, the
    /// bubble's lens on the GPU (lens.glsl), its skin from its cache while still
    pub fn snapshot(&mut self, s: &gtk::Snapshot, tex: &mut Textures, lens: &mut Shader, widget: &LockView, w: f64, h: f64) {
        if w <= 0.0 {
            return;
        }
        let now = now_ms();
        if w != self.width || h != self.height || self.back.is_none() {
            self.width = w;
            self.height = h;
            self.render_back();
            for i in 0..2 {
                self.render_card(i);
            }
            if !self.body_ok {
                let (x, y) = self.bubble_rest();
                self.cx = x;
                self.cy = y;
            }
        }
        gpu::image(s, tex, self.back.as_ref().unwrap(), 0.0, 0.0, 1.0);
        for i in 0..2 {
            let (x, y) = (self.card_x(i), CARD_Y);
            if self.flip_start[i] > 0.0 && (now - self.flip_start[i]) / flip::FLIP_MS < 1.0 {
                // the flaps lean out of the card as they fold: room around it
                let m = (0.3 * CARD_W).ceil();
                let cr = gpu::cairo(s, x - m, y - m, CARD_W + 2.0 * m, CARD_H + 2.0 * m);
                self.draw_card(&cr, i, now);
            } else {
                if self.flip_start[i] > 0.0 {
                    self.flip_start[i] = 0.0;
                    self.render_card(i);
                }
                gpu::image(s, tex, self.card[i].as_ref().unwrap(), x, y, 1.0);
            }
        }

        // the status: popped, it fades before anything else (so it's gone before the top bar's
        // own glyphs come with the unlock)
        let a = if self.pop_start > 0.0 { 1.0 - ((now - self.pop_start) / STATUS_FADE_MS).min(1.0) } else { 1.0 };
        if let Some(st) = self.status_surf.as_ref() {
            gpu::image(s, tex, st, 0.0, 0.0, a);
        }

        if self.pop_start == 0.0 {
            let e = self.rest * self.rest * (3.0 - 2.0 * self.rest); // eased
            if e > 0.0 {
                // resting: further back, smaller and fainter, about its middle
                let k = 1.0 - REST_SCALE * e;
                s.save();
                s.translate(&graphene::Point::new(self.cx as f32, self.cy as f32));
                s.scale(k as f32, k as f32);
                s.translate(&graphene::Point::new(-self.cx as f32, -self.cy as f32));
                s.push_opacity(1.0 - REST_FADE * e);
                self.snap_bubble(s, tex, lens, widget);
                s.pop();
                s.restore();
            } else {
                self.snap_bubble(s, tex, lens, widget);
            }
            if self.call != Call::None {
                let m = 1.2 * self.r + 20.0;
                let cr = gpu::cairo(s, self.cx - m, self.cy - m, 2.0 * m, 2.0 * m);
                self.draw_call(&cr);
            }
        } else {
            let (x0, y0, x1, y1) = self.pop_box(now);
            let cr = gpu::cairo(s, x0, y0, x1 - x0, y1 - y0);
            self.draw_pop(&cr, now);
        }
        if let Some(e) = self.entry.as_ref() {
            let cr = gpu::cairo(s, 0.0, 0.0, w, h);
            e.draw(&cr, w, h, now);
        }
        if let Some(sos) = self.sos.as_ref() {
            let cr = gpu::cairo(s, 0.0, 0.0, w, h);
            sos.draw(&cr, w, h, now);
        }
    }

    /// how far the skin reaches out from the middle now (px)
    fn reach(&self) -> f64 {
        self.r * (1.0 + self.drop.o.iter().fold(0.0f64, |m, &o| m.max(o)))
    }

    /// the bubble: the lens, then the skin, rim and lights (from their cache while the skin is
    /// still: the bubble only drifts)
    fn snap_bubble(&mut self, s: &gtk::Snapshot, tex: &mut Textures, lens: &mut Shader, widget: &LockView) {
        if !self.lens(s, tex, lens, widget) {
            let m = self.reach() + 2.0;
            let cr = gpu::cairo(s, self.cx - m, self.cy - m, 2.0 * m, 2.0 * m);
            self.refract(&cr);
        }
        let half = (self.r * 1.4).ceil() + 4.0;
        let still = (0..DROP_N).all(|k| self.drop.o[k].abs() < 0.004 && self.drop.v[k].abs() < 0.05);
        if !still {
            let m = (self.reach() * 1.4).ceil() + 4.0;
            let cr = gpu::cairo(s, self.cx - m, self.cy - m, 2.0 * m, 2.0 * m);
            self.drop.draw(&cr, self.cx, self.cy, self.r);
            return;
        }
        if self.drop_img.is_none() {
            let img = surface(Format::ARgb32, 2.0 * half, 2.0 * half);
            {
                let c = Context::new(&img).unwrap();
                self.drop.draw(&c, half, half, self.r);
            }
            self.drop_img = Some(img);
        }
        gpu::image(s, tex, self.drop_img.as_ref().unwrap(), self.cx - half, self.cy - half, 1.0);
    }

    /// refract's lens as a shader over what's behind the bubble (the back, the same texture the
    /// frame starts with); the node reaches as far as the rim looks (1.7 radii out), the
    /// membrane goes in as its Fourier series. False when the shader isn't available.
    fn lens(&self, s: &gtk::Snapshot, tex: &mut Textures, lens: &mut Shader, widget: &LockView) -> bool {
        let Some(back) = self.back.as_ref() else { return true };
        if !lens.ready(widget) {
            return false;
        }
        let half = (1.75 * (self.reach() + 1.0)).ceil() + 2.0;
        let (bx, by) = ((self.cx - half).floor(), (self.cy - half).floor());
        let f = fourier(&self.drop.o);
        let v = |i: usize| [f[i] as f32, f[i + 1] as f32, f[i + 2] as f32, f[i + 3] as f32];
        let args = lens.args(&[
            ("u_f0", v(0)),
            ("u_f1", v(4)),
            ("u_f2", v(8)),
            ("u_f3", v(12)),
            ("u_f4", [f[16] as f32, f[17] as f32, f[18] as f32, 0.0]),
            ("u_geo", [(self.cx - bx) as f32, (self.cy - by) as f32, self.r as f32, 0.0]),
            ("u_clip", [-bx as f32, -by as f32, (self.width - bx) as f32, (self.height - by) as f32]),
        ]);
        let behind = titan_ui::gl::Behind::texture(tex.get(back), gpu::rect(0.0, 0.0, back.width() as f64, back.height() as f64));
        titan_ui::gl::push(s, widget, lens.shader(), &gpu::rect(bx, by, 2.0 * half, 2.0 * half), &args, &behind)
    }

    /// the pop's ring and spray, and the box they're in
    fn pop_t(&self, now: f64) -> f64 {
        (now - self.pop_start) / 1000.0 * POP_SPEED
    }

    fn pop_box(&self, now: f64) -> (f64, f64, f64, f64) {
        let t = self.pop_t(now);
        let k = (t / 0.35).min(1.0);
        let ring = self.r * (1.0 + 1.6 * k) + 4.0;
        let (mut x0, mut y0, mut x1, mut y1) = (self.cx - ring, self.cy - ring, self.cx + ring, self.cy + ring);
        for d in self.drops.iter() {
            x0 = x0.min(d.x - d.r - 1.0);
            y0 = y0.min(d.y - d.r - 1.0);
            x1 = x1.max(d.x + d.r + 1.0);
            y1 = y1.max(d.y + d.r + 1.0);
        }
        (x0.max(0.0), y0.max(0.0), x1.min(self.width), y1.min(self.height))
    }

    fn draw_pop(&self, cr: &Context, now: f64) {
        // (the pop's own time: the same pop, POP_SPEED faster)
        let t = self.pop_t(now);
        let k = (t / 0.35).min(1.0);
        // the ring the skin leaves, and the spray
        cr.arc(self.cx, self.cy, self.r * (1.0 + 1.6 * k), 0.0, 2.0 * PI);
        cr.set_line_width(3.0 * (1.0 - k) + 0.5);
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.7 * (1.0 - k));
        let _ = cr.stroke();
        for d in self.drops.iter() {
            let r = d.r * (1.0 - (t / 0.55).min(1.0));
            if r < 0.5 {
                continue;
            }
            cr.arc(d.x, d.y, r, 0.0, 2.0 * PI);
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.5);
            let _ = cr.fill();
            cr.arc(d.x - r * 0.3, d.y - r * 0.3, r * 0.35, 0.0, 2.0 * PI);
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.9);
            let _ = cr.fill();
        }
    }

    // ---- motion ----

    fn pop(&mut self) {
        if self.pop_start > 0.0 {
            return;
        }
        let pull = (self.fy - self.cy).atan2(self.fx - self.cx);
        self.pop_start = now_ms();
        self.holding = false;
        for i in 0..DROPS {
            let a = 2.0 * PI * i as f64 / DROPS as f64 + (self.rand() % 100) as f64 / 300.0;
            let v = 260.0 + (self.rand() % 380) as f64;
            let r = 3.0 + (self.rand() % 7) as f64;
            // flung outward, more so the way it was pulled
            self.drops[i] = Spray {
                x: self.cx + self.r * a.cos(),
                y: self.cy + self.r * a.sin(),
                vx: (v * a.cos() + 160.0 * pull.cos()) * POP_SPEED,
                vy: (v * a.sin() + 160.0 * pull.sin() - 120.0) * POP_SPEED,
                r,
            };
        }
        vibrate();
        sound("pop");
        if self.call == Call::Ringing {
            // answer it, then unlock
            let _ = std::fs::File::create(ANSWER);
        }
    }

    /// The accelerometer (titan-sensord's "acc" at 25 Hz), only while the screen is lit: only
    /// its direction is used. Android's axes (x right, y to the top, z out of the screen); at
    /// rest it reads the reaction to gravity, so the phone's "up" on the screen is (x, -y).
    fn sensor(&mut self, on: bool) {
        if on && self.acc.is_none() {
            self.acc = titan_ui::sensors::accel(25);
        } else if !on {
            self.acc = None;
        }
        let Some(acc) = self.acc.as_mut() else { return };
        match acc.read() {
            Some(v) => {
                for (_, g) in v {
                    self.gx += 0.25 * (g[0] - self.gx);
                    self.gy += 0.25 * (g[1] - self.gy);
                    self.gz += 0.25 * (g[2] - self.gz);
                }
            }
            None => self.acc = None, // gone: opened again next time
        }
    }

    /// where the bubble rests, moved one step: a weak spring toward the lazy path, buoyancy
    /// uphill (the tilt: 0 flat, 1 on edge), drag, soft walls; arriving at a wall with some speed
    /// squashes its skin there
    fn body(&mut self, dt: f64) {
        let (tx, ty) = self.bubble_rest();
        if !self.body_ok {
            self.hx = tx;
            self.hy = ty;
            self.body_ok = true;
        }
        let g = (self.gx * self.gx + self.gy * self.gy + self.gz * self.gz).sqrt();
        let (upx, upy) = if g > 1.0 { (self.gx / g, -self.gy / g) } else { (0.0, 0.0) };
        let (l, t, r, b) = self.area();
        let mut ax = 0.15 * (tx - self.hx) + 90.0 * upx - 1.6 * self.hvx;
        let mut ay = 0.15 * (ty - self.hy) + 90.0 * upy - 1.6 * self.hvy;
        let pen = [l - self.hx, t - self.hy, self.hx - r, self.hy - b];
        let nx = [-1.0, 0.0, 1.0, 0.0];
        let ny = [0.0, -1.0, 0.0, 1.0];
        for i in 0..4 {
            if pen[i] <= 0.0 {
                self.wall_hit[i] = false;
                continue;
            }
            ax -= nx[i] * 60.0 * pen[i]; // the wall pushes back
            ay -= ny[i] * 60.0 * pen[i];
            let sp = self.hvx * nx[i] + self.hvy * ny[i];
            if !self.wall_hit[i] && sp > 12.0 {
                // bump: the skin on that side flattens a moment
                let a = f64::atan2(ny[i], nx[i]);
                for k in 0..DROP_N {
                    let c = (2.0 * PI * k as f64 / DROP_N as f64 - a).cos();
                    if c > 0.0 {
                        self.drop.v[k] -= (sp * 0.04).min(2.5) * c * c;
                    }
                }
            }
            self.wall_hit[i] = true;
        }
        self.hvx += ax * dt;
        self.hvy += ay * dt;
        self.hx += self.hvx * dt;
        self.hy += self.hvy * dt;
    }

    /// one frame's step: the float, the membrane, the pull spring, flips, the pop
    pub fn tick(&mut self) {
        let now = now_ms();
        let dt = ((now - self.last) / 1000.0).min(0.05);
        self.last = now;
        if self.unlocked {
            return;
        }
        // the screen coming on counts as a touch; while it's off the bubble rests at once
        let off = screen_off();
        if off != self.screen_was_off {
            self.screen_was_off = off;
            self.dirty = true;
            if !off {
                self.touch_at = now;
            } else if !self.sos.as_ref().is_some_and(|s| s.in_call()) {
                // what was typed doesn't wait on a dark screen (a call in progress does)
                self.sos = None;
                self.cancel_entry();
            }
        }
        if let Some(sos) = self.sos.as_mut() {
            sos.poll(now);
            self.dirty = true;
        }
        if self.auth_step(now, off) {
            return;
        }

        // calls and texts; the bubble grows for a call and shrinks after
        if now - self.info_at >= 300.0 {
            self.info_at = now;
            if self.info() | self.media_info() | self.alarm_info() {
                self.dirty = true;
            }
        }
        let k = if self.call != Call::None { CALL_R } else { BUBBLE_R };
        if (k - self.r).abs() > 0.2 {
            self.r += (k - self.r) * (6.0 * dt).min(1.0);
            self.drop_img = None; // drawn at the old size
        }

        // a new minute: flip what changed (looked at each second)
        if now - self.clock_at >= 1000.0 {
            self.clock_at = now;
            let hm = flip::time();
            for i in 0..2 {
                if hm[i] != self.shown[i] && self.flip_start[i] == 0.0 {
                    self.old[i] = std::mem::replace(&mut self.shown[i], hm[i].clone());
                    self.flip_start[i] = now;
                    self.dirty = true;
                }
            }
            let d = date();
            if d != self.date {
                self.date = d;
                self.back_changed();
            }
        }
        // the status: every 10 s (plugged in, it shows within that)
        if now - self.status_at >= 10_000.0 {
            self.status_at = now;
            let st = status::read_status();
            if st != self.status {
                self.status = st;
                self.back_changed();
            }
        }

        if self.pop_start > 0.0 {
            let t = now - self.pop_start;
            // the same arcs in less time: speeds x POP_SPEED, gravity x POP_SPEED squared
            for d in self.drops.iter_mut() {
                d.vy += 1400.0 * POP_SPEED * POP_SPEED * dt;
                d.x += d.vx * dt;
                d.y += d.vy * dt;
            }
            if t >= POP_MS {
                // a secret set (looked at again now): the entry pane instead of the unlock
                self.secret = auth::secret_kind();
                if let Some(kind) = self.secret.filter(|_| !self.authed) {
                    if self.entry.is_none() {
                        self.entry = Some(Entry::new(kind));
                        self.sensor(false);
                        self.dirty = true;
                    }
                    return;
                }
                self.unlocked = true;
                self.sensor(false);
            }
            return;
        }

        // resting: untouched long enough (not while held, during a call, or for screenshots);
        // it floats back, its drift and wobble settling, then holds still
        self.resting = off
            || (now - self.touch_at >= REST_AFTER_MS && !self.holding && self.call == Call::None && !self.float_held);
        let target = if self.resting { 1.0 } else { 0.0 };
        if self.rest != target {
            self.rest = if off {
                target
            } else if self.resting {
                (self.rest + dt / REST_IN_S).min(1.0)
            } else {
                (self.rest - dt / REST_OUT_S).max(0.0)
            };
            self.dirty = true;
            if self.rest >= 1.0 {
                // arrived: perfectly still (the skin drawn once, from its cache)
                for k in 0..DROP_N {
                    self.drop.o[k] = 0.0;
                    self.drop.v[k] = 0.0;
                }
                self.hvx = 0.0;
                self.hvy = 0.0;
                self.ox = 0.0;
                self.oy = 0.0;
                self.ovx = 0.0;
                self.ovy = 0.0;
                self.cx = self.hx;
                self.cy = self.hy;
            }
        }
        if self.rest >= 1.0 && self.resting {
            self.sensor(false);
            return;
        }
        if self.resting {
            // settling: the skin and the body calm down as it goes back
            let calm = (1.0 - 3.0 * dt * self.rest).max(0.0);
            for k in 0..DROP_N {
                self.drop.v[k] *= calm;
            }
            self.hvx *= calm;
            self.hvy *= calm;
        }

        // the bubble: drifting (not while held), now and then a little wobble; pulled, its
        // middle follows the finger a little and the skin bulges toward it
        if !self.holding && !self.float_held {
            self.float_t += dt * (1.0 - self.rest);
        }
        if !self.holding && !self.float_held && !self.resting && self.float_t > self.nudge_t {
            // a squash along a random axis (it keeps its volume): it jiggles for a moment, as a
            // bubble in the air does
            let a = (self.rand() % 628) as f64 / 100.0;
            for i in 0..DROP_N {
                self.drop.v[i] += (2.0 * (2.0 * PI * i as f64 / DROP_N as f64 - a)).cos();
            }
            self.nudge_t = self.float_t + 3.0 + (self.rand() % 400) as f64 / 100.0;
        }
        self.sensor(!off && !self.resting);
        if !self.holding {
            for _ in 0..4 {
                self.body(dt / 4.0);
            }
        }
        let (rx, ry) = (self.hx, self.hy);
        if self.holding {
            let dx = self.fx - (rx + self.ox);
            let dy = self.fy - (ry + self.oy);
            let dist = (self.fx - rx).hypot(self.fy - ry);
            if dist > POP_DIST * BUBBLE_R {
                self.pop();
                return;
            }
            let k = ((dist - 0.2 * BUBBLE_R) / BUBBLE_R).clamp(0.0, 1.0);
            self.drop.poking = true;
            self.drop.ang = dy.atan2(dx);
            self.drop.depth = -0.85 * k; // outward
            self.drop.sigma = 0.5;
            self.drop.spread = 0.0;
            // the middle chases 30 % of the pull
            self.ovx += (180.0 * (0.3 * (self.fx - rx) - self.ox) - 18.0 * self.ovx) * dt;
            self.ovy += (180.0 * (0.3 * (self.fy - ry) - self.oy) - 18.0 * self.ovy) * dt;
        } else {
            self.drop.poking = false;
            self.ovx += (-160.0 * self.ox - 10.0 * self.ovx) * dt; // springs back
            self.ovy += (-160.0 * self.oy - 10.0 * self.ovy) * dt;
        }
        self.ox += self.ovx * dt;
        self.oy += self.ovy * dt;
        for _ in 0..4 {
            self.drop.step(dt / 4.0);
        }
        self.cx = rx + self.ox;
        self.cy = ry + self.oy;
    }

    /// the frame period now: 60 fps while something moves, 20 for the lazy float; 1 s while the
    /// screen is off (titan-powerkey's flag)
    fn period_ms(&self) -> u64 {
        if let Some(s) = self.sos.as_ref() {
            // a call's state and clock; quick while a key is held
            return if s.busy() { 50 } else { 100 };
        }
        if let Some(e) = self.entry.as_ref() {
            // the pane: smooth while the dots shake or a check runs, else a countdown's pace
            return if e.busy(now_ms()) { 16 } else { 100 };
        }
        let busy = self.holding || (self.pop_start > 0.0 && now_ms() - self.pop_start < POP_MS + 100.0) || self.flip_start != [0.0; 2] || self.hvx.hypot(self.hvy) > 30.0;
        if screen_off() {
            1000
        } else if self.finger.is_some() && !busy {
            // a finger's answer is looked for at this pace
            if self.is_still() { 250 } else { 50 }
        } else if busy {
            16
        } else if self.is_still() {
            1000
        } else {
            50
        }
    }

    /// rested and nothing moving: frames only when something changed
    fn is_still(&self) -> bool {
        self.rest >= 1.0 && self.resting && !self.holding && self.pop_start == 0.0 && self.flip_start == [0.0; 2]
    }

    /// draw this frame? Always, unless the bubble rests and nothing changed
    pub fn take_dirty(&mut self) -> bool {
        let d = std::mem::take(&mut self.dirty);
        d || !self.is_still()
    }

    fn press(&mut self, x: f64, y: f64) {
        // a touch anywhere brings a resting bubble forward
        self.touch_at = now_ms();
        self.resting = false;
        self.dirty = true;
        if let Some(s) = self.sos.as_mut() {
            s.press(self.width, x, y);
            return;
        }
        if let Some(e) = self.entry.as_mut() {
            e.press(self.width, x, y);
            return;
        }
        if self.pop_start > 0.0 {
            return;
        }
        if (x - self.cx).hypot(y - self.cy) > self.r * 1.5 {
            if !self.press_alarm(x, y) {
                self.press_media(x, y);
            }
            return;
        }
        self.holding = true;
        self.fx = x;
        self.fy = y;
        sound("wake"); // the speaker on by the time it pops
    }

    fn motion(&mut self, x: f64, y: f64) {
        self.touch_at = now_ms();
        if self.holding {
            self.fx = x;
            self.fy = y;
        }
    }

    /// the finger up (at x, y)
    fn release(&mut self, x: f64, y: f64) {
        self.holding = false;
        self.touch_at = now_ms();
        let now = now_ms();
        if let Some(s) = self.sos.as_mut() {
            self.dirty = true;
            if s.release(self.width, x, y, now) == crate::sos::Act::Back {
                self.sos = None;
            }
            return;
        }
        if let Some(e) = self.entry.as_mut() {
            self.dirty = true;
            match e.release(self.width, x, y, now) {
                Act::Cancel => self.cancel_entry(),
                Act::Emergency => self.sos = Some(crate::sos::Sos::new()),
                Act::None => {}
            }
        }
    }

    /// a key: true when it was the lock screen's. In the entry pane every key is: text, Enter,
    /// Backspace, Escape. On the bubble, Enter or Space pop it; with a secret set, typing starts
    /// the entry at once.
    fn key(&mut self, key: gdk::Key) -> bool {
        let name = key.name().map(|n| n.to_string()).unwrap_or_default();
        let now = now_ms();
        self.touch_at = now;
        self.dirty = true;
        if let Some(s) = self.sos.as_mut() {
            match name.as_str() {
                "Return" | "KP_Enter" => s.submit(now),
                "BackSpace" => s.backspace(),
                "Escape" if !s.in_call() => self.sos = None,
                _ => {
                    if let Some(c) = key.to_unicode() {
                        s.type_char(c);
                    }
                }
            }
            return true;
        }
        if let Some(e) = self.entry.as_mut() {
            match name.as_str() {
                "Return" | "KP_Enter" => e.submit(now),
                "BackSpace" => e.backspace(),
                "Escape" => self.cancel_entry(),
                _ => {
                    if let Some(c) = key.to_unicode() {
                        e.type_char(c, now);
                    }
                }
            }
            return true;
        }
        if matches!(name.as_str(), "Return" | "KP_Enter" | "space") {
            self.key_pop();
            return true;
        }
        let c = key.to_unicode().filter(|c| !c.is_control() && *c != ' ');
        if let (Some(c), Some(kind), true) = (c, self.secret, self.pop_start == 0.0) {
            if kind == titan_auth::Kind::Pin && !c.is_ascii_digit() {
                return false;
            }
            // straight to the pane, the pop's spray long gone
            self.pop_start = now - 10.0 * POP_MS;
            self.holding = false;
            self.sensor(false);
            let mut e = Entry::new(kind);
            e.type_char(c, now);
            self.entry = Some(e);
            return true;
        }
        false
    }

    /// the pane closed (Cancel, Escape, the screen off): the bubble back where it rests
    fn cancel_entry(&mut self) {
        if self.entry.take().is_none() {
            return;
        }
        self.pop_start = 0.0;
        self.holding = false;
        self.ox = 0.0;
        self.oy = 0.0;
        self.ovx = 0.0;
        self.ovy = 0.0;
        self.cx = self.hx;
        self.cy = self.hy;
        self.drop_img = None;
        self.touch_at = now_ms();
        self.dirty = true;
    }

    /// the secret's and the finger's part of a frame; true: unlocking now
    fn auth_step(&mut self, now: f64, off: bool) -> bool {
        if now - self.secret_at >= 2000.0 {
            self.secret_at = now;
            self.secret = auth::secret_kind();
        }
        // the finger: watched while the screen is lit and a secret is set
        // (not while an emergency call is placed or up from here: it stays on this pane)
        let want = !off && self.secret.is_some() && !self.authed && !self.sos.as_ref().is_some_and(|s| s.in_call());
        if !want {
            self.finger = None;
        } else if self.finger.is_none() && now >= self.finger_retry {
            self.finger = Some(Finger::start());
        }
        if let Some(r) = self.finger.as_ref().and_then(|f| f.poll()) {
            self.finger = None;
            match r {
                titan_auth::Reply::Ok => self.authed = true,
                // not this finger: watch again (a tick for the miss)
                titan_auth::Reply::NoMatch => vibrate(),
                _ => self.finger_retry = now + auth::FINGER_RETRY_MS,
            }
        }
        if let Some(e) = self.entry.as_mut() {
            if e.poll(now) {
                self.authed = true;
            }
            self.dirty = true;
        }
        if self.authed {
            if self.entry.is_some() {
                self.entry = None;
                self.sos = None;
                self.unlocked = true;
                self.sensor(false);
                return true;
            }
            if self.pop_start == 0.0 {
                self.key_pop(); // the bubble pops; the pop's end unlocks
            }
        }
        false
    }

    /// Enter or Space: popped as if pulled up
    fn key_pop(&mut self) {
        self.fx = self.cx;
        self.fy = self.cy - self.r;
        self.pop();
    }
}

/// &mut [u8] (a Cairo image, 4-byte aligned rows) as pixels
/// the membrane's offsets as the lens shader takes them: mean, then a1, b1 .. a9, b9 (the k-th
/// point is at 2 pi k / DROP_N, as refract reads it)
fn fourier(o: &[f64; DROP_N]) -> [f64; 19] {
    let n = DROP_N as f64;
    let mut f = [0.0; 19];
    f[0] = o.iter().sum::<f64>() / n;
    for h in 1..=9 {
        let (mut a, mut b) = (0.0, 0.0);
        for (k, v) in o.iter().enumerate() {
            let t = 2.0 * PI * (h * k) as f64 / n;
            a += v * t.cos();
            b += v * t.sin();
        }
        f[2 * h - 1] = 2.0 * a / n;
        f[2 * h] = 2.0 * b / n;
    }
    f
}

fn bytemuck_u32(b: &mut [u8]) -> &mut [u32] {
    assert!(b.as_ptr() as usize % 4 == 0);
    unsafe { std::slice::from_raw_parts_mut(b.as_mut_ptr() as *mut u32, b.len() / 4) }
}

// ---- the widget, the window and the session lock ----

mod imp {
    use super::*;

    pub struct LockView {
        pub lock: RefCell<Option<super::Lock>>,
        pub tex: RefCell<Textures>,
        pub lens: RefCell<Shader>,
    }

    impl Default for LockView {
        fn default() -> Self {
            LockView { lock: RefCell::default(), tex: RefCell::default(), lens: RefCell::new(Shader::new(include_str!("lens.glsl"))) }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for LockView {
        const NAME: &'static str = "TitanLockView";
        type Type = super::LockView;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for LockView {}

    impl WidgetImpl for LockView {
        fn snapshot(&self, s: &gtk::Snapshot) {
            let obj = self.obj();
            let (w, h) = (obj.width() as f64, obj.height() as f64);
            let mut tex = self.tex.borrow_mut();
            if let Some(lk) = self.lock.borrow_mut().as_mut() {
                lk.snapshot(s, &mut tex, &mut self.lens.borrow_mut(), &obj, w, h);
            }
            tex.sweep();
        }
    }
}

glib::wrapper! {
    pub struct LockView(ObjectSubclass<imp::LockView>) @extends gtk::Widget;
}

impl LockView {
    fn with<R>(&self, f: impl FnOnce(&mut Lock) -> R) -> Option<R> {
        self.imp().lock.borrow_mut().as_mut().map(f)
    }
}

type UnlockHook = Box<dyn Fn(ImageSurface, [(f64, f64); 2], Geom) -> bool>;

/// The lock: asked for by titan-powerkey's request file, titan-comp's `idle`, or lock()
pub struct LockScreen {
    app: gtk::Application,
    lock: SessionLock,
    view: RefCell<Option<LockView>>,
    timer: RefCell<Option<(glib::SourceId, u64)>>,
    /// asked for, or held
    active: Cell<bool>,
    locked: Cell<bool>,
    /// the screen goes off once locked (idle)
    off_after: Cell<bool>,
    /// unlocking: Home takes the clock into its own (main.rs: HomeWindow::unlock_transition)
    on_unlock: RefCell<Option<UnlockHook>>,
    /// locking: what goes at once (the power menu)
    on_lock: RefCell<Option<Box<dyn Fn()>>>,
    _watch: RefCell<Option<gio::FileMonitor>>,
    _watch_off: RefCell<Option<gio::FileMonitor>>,
    _link: RefCell<Option<Rc<crate::comp::Link>>>,
}

/// titan-powerkey's FIFO: "off" does what a short press does while the screen is on
fn screen_off_request() {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    match std::fs::OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open(POWERKEY_CTL) {
        Ok(mut f) => {
            let _ = f.write_all(b"off\n");
        }
        Err(e) => eprintln!("titan-shell: {POWERKEY_CTL}: {e}"),
    }
}

impl LockScreen {
    /// what runs as it starts locking
    pub fn set_on_lock(&self, f: impl Fn() + 'static) {
        self.on_lock.replace(Some(Box::new(f)));
    }

    /// locking or locked
    pub fn is_active(&self) -> bool {
        self.active.get()
    }

    /// what runs as it unlocks (before the compositor shows the desktop)
    pub fn set_on_unlock(&self, f: impl Fn(ImageSurface, [(f64, f64); 2], Geom) -> bool + 'static) {
        self.on_unlock.replace(Some(Box::new(f)));
    }

    /// lock (off: and the screen off once locked); locked already, only the screen off
    pub fn lock(self: &Rc<Self>, off: bool) {
        if self.active.get() {
            if off {
                if self.locked.get() {
                    screen_off_request();
                } else {
                    self.off_after.set(true);
                }
            }
            return;
        }
        self.active.set(true);
        self.off_after.set(off);
        if let Some(f) = self.on_lock.borrow().as_ref() {
            f();
        }
        if !self.lock.lock() {
            self.active.set(false); // ("failed" said why)
        }
    }

    /// a monitor to cover: the lock screen's window on it
    fn monitor(self: &Rc<Self>, monitor: &gdk::Monitor) {
        let win = gtk::Window::new();
        win.set_title(Some("titan-lock"));
        win.set_decorated(false);
        let view: LockView = glib::Object::new();
        view.set_hexpand(true);
        view.set_vexpand(true);
        view.imp().lock.replace(Some(Lock::new()));
        win.set_child(Some(&view));

        // the finger (or the pointer) on the bubble
        let drag = gtk::GestureDrag::new();
        let v = view.downgrade();
        let me = Rc::downgrade(self);
        drag.connect_drag_begin(move |_, x, y| {
            let (Some(v), Some(me)) = (v.upgrade(), me.upgrade()) else { return };
            v.with(|lk| lk.press(x, y));
            me.arm();
        });
        let v = view.downgrade();
        drag.connect_drag_update(move |g, dx, dy| {
            let Some(v) = v.upgrade() else { return };
            let Some((x0, y0)) = g.start_point() else { return };
            v.with(|lk| lk.motion(x0 + dx, y0 + dy));
        });
        let v = view.downgrade();
        let me = Rc::downgrade(self);
        drag.connect_drag_end(move |g, dx, dy| {
            let (Some(v), Some(me)) = (v.upgrade(), me.upgrade()) else { return };
            let (x0, y0) = g.start_point().unwrap_or((0.0, 0.0));
            v.with(|lk| lk.release(x0 + dx, y0 + dy));
            me.arm();
        });
        view.add_controller(drag);
        let keys = gtk::EventControllerKey::new();
        let v = view.downgrade();
        let me = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, keyval, _, _| {
            let (Some(v), Some(me)) = (v.upgrade(), me.upgrade()) else { return glib::Propagation::Proceed };
            if v.with(|lk| lk.key(keyval)) == Some(true) {
                me.arm();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        win.add_controller(keys);

        self.view.replace(Some(view));
        self.lock.assign(&win, monitor);
        self.arm();
    }

    fn locked(self: &Rc<Self>) {
        self.locked.set(true);
        if let Err(e) = std::fs::File::create(LOCKED_FLAG) {
            eprintln!("titan-shell: {LOCKED_FLAG}: {e}");
        }
        if self.off_after.take() {
            screen_off_request();
        }
    }

    fn unlocked(self: &Rc<Self>) {
        self.locked.set(false);
        self.active.set(false);
        self.off_after.set(false);
        let _ = std::fs::remove_file(LOCKED_FLAG);
        if let Some((id, _)) = self.timer.take() {
            id.remove();
        }
        self.view.replace(None); // its window is gone with the lock
    }

    /// the frame timer at the rate the lock screen wants now
    fn arm(self: &Rc<Self>) {
        let Some(ms) = self.view.borrow().as_ref().and_then(|v| v.with(|lk| lk.period_ms())) else { return };
        if self.timer.borrow().as_ref().is_some_and(|(_, m)| *m == ms) {
            return;
        }
        if let Some((id, _)) = self.timer.take() {
            id.remove();
        }
        let me = Rc::downgrade(self);
        let id = glib::timeout_add_local(Duration::from_millis(ms), move || {
            let Some(me) = me.upgrade() else { return glib::ControlFlow::Break };
            let Some(view) = me.view.borrow().clone() else {
                me.timer.replace(None);
                return glib::ControlFlow::Break;
            };
            let (unlock, draw) = view.with(|lk| {
                lk.tick();
                (lk.unlocked, lk.take_dirty())
            }).unzip();
            if draw != Some(false) {
                view.queue_draw();
            }
            if unlock == Some(true) {
                me.timer.replace(None);
                // Home (if it's what shows) takes the clock into its own; else titan-comp's fall
                if let (Some(hook), Some((back, from, geom))) = (me.on_unlock.borrow().as_ref(), view.with(|lk| lk.handoff()).flatten()) {
                    hook(back, from, geom);
                }
                me.lock.unlock();
                return glib::ControlFlow::Break;
            }
            // the rate it wants may have changed
            let want = view.with(|lk| lk.period_ms());
            if want.is_some_and(|w| Some(w) != me.timer.borrow().as_ref().map(|(_, m)| *m)) {
                // re-armed from idle, not inside this source
                let me2 = me.clone();
                glib::idle_add_local_once(move || {
                    if let Some((id, _)) = me2.timer.take() {
                        id.remove();
                    }
                    me2.arm();
                });
            }
            glib::ControlFlow::Continue
        });
        self.timer.replace(Some((id, ms)));
    }

    /// titan-powerkey's request: there now, or when it comes
    fn take_request(self: &Rc<Self>) {
        if std::fs::remove_file(LOCK_REQUEST).is_ok() {
            self.lock(false);
        }
    }
}

pub fn lock_screen(app: &gtk::Application) -> Option<Rc<LockScreen>> {
    if !SessionLock::supported() {
        eprintln!("titan-shell: the compositor has no session lock");
        return None;
    }
    // not locked (yet): a flag left from before isn't true
    let _ = std::fs::remove_file(LOCKED_FLAG);
    let ls = Rc::new(LockScreen {
        app: app.clone(),
        lock: SessionLock::new(),
        view: RefCell::new(None),
        timer: RefCell::new(None),
        active: Cell::new(false),
        locked: Cell::new(false),
        off_after: Cell::new(false),
        on_unlock: RefCell::new(None),
        on_lock: RefCell::new(None),
        _watch: RefCell::new(None),
        _watch_off: RefCell::new(None),
        _link: RefCell::new(None),
    });
    let _ = &ls.app;
    let me = Rc::downgrade(&ls);
    ls.lock.0.connect_local("monitor", false, move |args| {
        if let (Some(me), Ok(m)) = (me.upgrade(), args[1].get::<gdk::Monitor>()) {
            me.monitor(&m);
        }
        None
    });
    let me = Rc::downgrade(&ls);
    ls.lock.0.connect_local("locked", false, move |_| {
        if let Some(me) = me.upgrade() {
            me.locked();
        }
        None
    });
    let me = Rc::downgrade(&ls);
    ls.lock.0.connect_local("unlocked", false, move |_| {
        if let Some(me) = me.upgrade() {
            me.unlocked();
        }
        None
    });
    // refused (another client holds the lock): nothing of ours to undo, the flag isn't ours
    let me = Rc::downgrade(&ls);
    ls.lock.0.connect_local("failed", false, move |_| {
        eprintln!("titan-shell: lock refused");
        if let Some(me) = me.upgrade() {
            me.active.set(false);
            me.off_after.set(false);
            me.view.replace(None);
        }
        None
    });
    // titan-powerkey's request file
    let file = gio::File::for_path(LOCK_REQUEST);
    match file.monitor_file(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE) {
        Ok(m) => {
            let me = Rc::downgrade(&ls);
            m.connect_changed(move |_, _, _, ev| {
                if matches!(ev, gio::FileMonitorEvent::Created | gio::FileMonitorEvent::ChangesDoneHint)
                    && let Some(me) = me.upgrade()
                {
                    me.take_request();
                }
            });
            ls._watch.replace(Some(m));
        }
        Err(e) => eprintln!("titan-shell: {LOCK_REQUEST}: {e}"),
    }
    ls.take_request();
    // the screen went off without a request: locked, so the lock screen is there when it's on
    let off = gio::File::for_path(SCREEN_OFF);
    match off.monitor_file(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE) {
        Ok(m) => {
            let me = Rc::downgrade(&ls);
            m.connect_changed(move |_, _, _, ev| {
                if ev == gio::FileMonitorEvent::Created
                    && let Some(me) = me.upgrade()
                {
                    me.lock(false);
                }
            });
            ls._watch_off.replace(Some(m));
        }
        Err(e) => eprintln!("titan-shell: {SCREEN_OFF}: {e}"),
    }
    if screen_off() {
        ls.lock(false);
    }
    // titan-comp: idle (lock, then the screen off), or lock (locked, its lock screen gone)
    let me = Rc::downgrade(&ls);
    ls._link.replace(Some(crate::comp::Link::new(move |line| {
        let Some(me) = me.upgrade() else { return };
        match line {
            "idle" => me.lock(true),
            "lock" => me.lock(false),
            _ => {}
        }
    })));
    Some(ls)
}
