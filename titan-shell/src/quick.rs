//! Quick settings (docs/desktop.md, "Quick settings"): tapping the top bar's right pill (the
//! signal and the battery) opens a pool of water under the top bar, on a menu's dark glass, with
//! seven switches (Wi-Fi, Bluetooth, Mobile data, Airplane mode, Torch, Do not disturb, Full screen) and two sliders
//! (brightness, volume) floating in it. Everything is the shell's water (water.rs, the droplet
//! buttons' material) drawn clear, titan-comp's frost being the lens: the pool; each switch a
//! round drop, clear while off and lit white water with a dark icon while on (easing between),
//! its skin denting under the finger and springing back; each slider a channel of water lit up
//! to the level, with a droplet riding there that the finger pushes down. A full-screen transparent
//! surface on the overlay layer ("titan-quick": titan-comp frosts what's behind it wherever it
//! has alpha, blur.rs), clear over the top bar, so the bar stays in view; the keyboard while
//! it's up.
//!
//! It grows out of the pill like a drop: from the pill's middle, small, to its place (OPEN_MS,
//! a little overshoot, stretched along its fall at first), and shrinks back into it when
//! dismissed (CLOSE_MS): a tap outside the card, the card swiped up, the pill tapped again,
//! Escape or Back; at once when the session locks.
//!
//! The switches, as the apps do them: Wi-Fi, Mobile data and Airplane mode through titan-net
//! (docs/modem.md, "Network switches"; its state file says what's on), Bluetooth by starting or
//! stopping titan-bt and bluetooth (as titan-net's airplane mode does), the torch by lighting
//! the rear flash's two LEDs (white and warm, LED class flash devices on Linux 6.12; both at
//! TORCH_MA, as the Camera app's torch; on while either is lit, so the Camera app's torch shows
//! too; without them it shows "None" and does nothing), Do not disturb through titan-dnd's state
//! (on until turned off; `titan-dnd on 60` or `on 07:00` from a shell sets an end, shown here). A switch shows its new state at once
//! and a bead of light running round it until the system agrees (PENDING_MAX at most). Held
//! (HOLD_MS), a switch opens its settings app instead. Brightness is titan-brightness's level,
//! volume the shared speaker level (/var/lib/titan-audio/volume, set as the Sound app's "All
//! apps" slider does; with headphones titan-speakerd applies it); both follow the finger's
//! travel, not where it lands, so a shaky touch moves them only as far as it moves. What's
//! shown is read when it opens and every 2 s while it's up, off the main thread.
//!
//! For shaky hands, as the power menu: a switch acts on release, the finger still within SLOP
//! px; touches are ignored for GUARD_MS after it opens.
//!
//! Keyboard: arrows and Tab move a ring over the nine controls, Return or Space switches,
//! Left/Right move a slider 5 %; W, B, M, A, T, D, F switch Wi-Fi, Bluetooth, Mobile data, Airplane
//! mode, Torch, Do not disturb, Full screen.
//!
//! Full screen is the app under the menu's: titan-comp puts it over the whole screen and hides
//! the top bar (its fullscreen.rs; a swipe down from the top brings the bar back a moment), and
//! says when the top app's state changes (comp.rs FULLSCREEN). Only for the apps where the whole
//! app makes sense full screen (titan-comp's list: the Maze game); the others go full screen by
//! themselves where it fits (the camera, Photos' viewer). "Not here" for them, and without
//! titan-comp; on for an app that asked, it turns it off.
//!
//! TITAN_SHELL_QUICK="wifi=1,ssid=Home,bt=0,cell=1,air=0,torch=0,dnd=0,full=0,bri=60,vol=50,hp=0" holds the
//! state and runs nothing (screenshots; a switch then changes after 600 ms).

use gtk::{
    cairo::{self, Context, Format, ImageSurface},
    gdk, glib, graphene,
    prelude::*,
    subclass::prelude::*,
};
use std::{
    cell::RefCell,
    f64::consts::PI,
    rc::Rc,
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, Sender},
    },
    time::Duration,
};

use crate::{
    draw::{FONT, baseline, font, rounded_rect, svg_icon, text_draw, text_width},
    layer::{self, Edge, Keyboard, Layer},
    panel::PANEL_H,
    status,
    water::Water,
};

const OPEN_MS: f64 = 380.0;
const CLOSE_MS: f64 = 240.0;
const GUARD_MS: f64 = 250.0;
const SLOP: f64 = 24.0;
const HOLD_MS: u64 = 550;
const PENDING_MAX: f64 = 20000.0;
const POLL_S: u32 = 2;

const CARD_X: f64 = 16.0;
const CARD_Y: f64 = PANEL_H as f64 + 12.0;
const CARD_R: f64 = 30.0;
const PAD: f64 = 22.0;
const BUBBLE: f64 = 84.0;
const SWITCH_H: f64 = BUBBLE + 56.0; // the bubble, its name and its state
const SLIDER_H: f64 = 56.0;
const GAP: f64 = 14.0;
const KNOB: f64 = 46.0; // a slider's droplet
const POOL_PAD: f64 = 44.0; // room round the pool for its shadow

const NET_STATE: &str = "/var/lib/titan-net/state.json";
const BRIGHTNESS: &str = "/var/lib/titan-display/brightness";
const VOL_CONTROL: &str = "Speaker Amp Volume";
const AMP_RANGE_DB: f64 = 42.0; // titan-powerkey's amp curve
const AMP_STEP_DB: f64 = 0.5;
/// the rear flash's LEDs (LED class flash devices on Linux 6.12, docs/camera.md)
const TORCH_LEDS: [&str; 2] = ["/sys/class/leds/white:flash", "/sys/class/leds/yellow:flash"];
/// each LED's torch current: the Camera app's torch level
const TORCH_MA: f64 = 175.0;

// 24-unit stroke icons
const ICON_WIFI: &str = "M2 9a15 15 0 0 1 20 0M5 12.5a10 10 0 0 1 14 0M8.5 16a5 5 0 0 1 7 0M12 19.5v.01";
const ICON_BT: &str = "M7 7l10 10-5 4V3l5 4L7 17";
const ICON_DATA: &str = "M8 20V5M4.5 8.5L8 5l3.5 3.5M16 4v15M12.5 15.5L16 19l3.5-3.5";
const ICON_AIR: &str = "M10.5 4.5a1.5 1.5 0 0 1 3 0V10l7.5 4.5v2l-7.5-2.5v4.5l2 1.5v1.5L12 20.5l-3.5 1V20l2-1.5V14l-7.5 2.5v-2l7.5-4.5z";
const ICON_SUN: &str = "M16 12a4 4 0 1 1-8 0a4 4 0 0 1 8 0zM12 2.5v2M12 19.5v2M2.5 12h2M19.5 12h2M5.3 5.3l1.4 1.4M17.3 17.3l1.4 1.4M5.3 18.7l1.4-1.4M17.3 6.7l1.4-1.4";
const ICON_SPEAKER: &str = "M4 9h4l5-4v14l-5-4H4zM17 9a4 4 0 0 1 0 6M19.5 6.5a8 8 0 0 1 0 11";
const ICON_FULL: &str = "M4 9V4h5M15 4h5v5M20 15v5h-5M9 20H4v-5";
const ICON_TORCH: &str = "M7 3h10v3l-2.5 4v10.5a1 1 0 0 1-1 1h-3a1 1 0 0 1-1-1V10L7 6zM7 6h10M12 13.5v2.5";
const ICON_MOON: &str = "M20 14.5A8.5 8.5 0 1 1 9.5 4A7 7 0 0 0 20 14.5z";
const ICON_HEADPHONES: &str = "M4 17v-5a8 8 0 0 1 16 0v5M4 15h3v5H4zM17 15h3v5h-3z";

fn now_ms() -> f64 {
    glib::monotonic_time() as f64 / 1000.0
}

fn smooth(a: f64, b: f64, t: f64) -> f64 {
    let t = ((t - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// ease out with a little overshoot
fn back_out(t: f64) -> f64 {
    let c = 1.4;
    let u = t - 1.0;
    1.0 + (c + 1.0) * u * u * u + c * u * u
}

// ---- the system's side ----

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Radios {
    pub wifi: bool,
    /// the network Wi-Fi is on, once it's connected
    pub ssid: Option<String>,
    pub bt: bool,
    pub cell: bool,
    pub air: bool,
    /// the torch lit; None without the flash LEDs
    pub torch: Option<bool>,
    /// Do not disturb (titan-dnd), and "until 07:00" when it ends by itself
    pub dnd: bool,
    pub dnd_until: String,
    /// the top app in full screen; None without titan-comp
    pub full: Option<bool>,
    /// 1-100 %
    pub bri: f64,
    /// percent, and whether it's the headphones'
    pub vol: Option<(f64, bool)>,
}

fn held() -> Option<std::collections::HashMap<String, String>> {
    let v = std::env::var("TITAN_SHELL_QUICK").ok()?;
    Some(v.split(',').filter_map(|p| p.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect())
}

fn net_flag(text: &str, key: &str) -> Option<bool> {
    let at = text.find(&format!("\"{key}\""))?;
    let rest = text[at..].split_once(':')?.1.trim_start();
    Some(rest.starts_with("true"))
}

/// what's on now (blocking: wpa_supplicant and systemctl)
fn read_radios() -> Radios {
    if let Some(h) = held() {
        let on = |k: &str| h.get(k).is_some_and(|v| v == "1");
        return Radios {
            wifi: on("wifi"),
            ssid: h.get("ssid").filter(|_| on("wifi")).cloned(),
            bt: on("bt"),
            cell: on("cell"),
            air: on("air"),
            torch: Some(on("torch")),
            dnd: on("dnd"),
            dnd_until: String::new(),
            full: Some(on("full")),
            bri: h.get("bri").and_then(|v| v.parse().ok()).unwrap_or(60.0),
            vol: h.get("vol").and_then(|v| v.parse().ok()).map(|v| (v, on("hp"))),
        };
    }
    let net = std::fs::read_to_string(NET_STATE).unwrap_or_default();
    let air = net_flag(&net, "airplane").unwrap_or(false);
    let wifi = net_flag(&net, "wifi").unwrap_or(true) && !air;
    let st = status::wpa("wlan0", "STATUS");
    let ssid = st.contains("wpa_state=COMPLETED").then(|| st.lines().find_map(|l| l.strip_prefix("ssid=").map(str::to_string))).flatten();
    let bt = std::process::Command::new("systemctl")
        .args(["is-active", "--quiet", "bluetooth"])
        .status()
        .is_ok_and(|s| s.success());
    let bri = std::fs::read_to_string(BRIGHTNESS).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(93.0);
    let (dnd, dnd_until) = read_dnd();
    Radios { wifi, ssid, bt, cell: net_flag(&net, "cell").unwrap_or(false), air, torch: read_torch(), dnd, dnd_until, full: read_full(), bri, vol: status::volume() }
}

/// the top app's full screen, as titan-comp last said (comp.rs)
fn read_full() -> Option<bool> {
    match crate::comp::FULLSCREEN.load(std::sync::atomic::Ordering::Relaxed) {
        crate::comp::FULL_NONE => None,
        v => Some(v == 1),
    }
}

/// Do not disturb: on, and until when
fn read_dnd() -> (bool, String) {
    let s = titan_dnd::read();
    (s.active_at(titan_dnd::now()), titan_dnd::until_text(&s))
}

/// lit while either LED is (the Camera app's torch too); None without them
fn read_torch() -> Option<bool> {
    let mut lit = false;
    for led in TORCH_LEDS {
        let b = std::fs::read_to_string(format!("{led}/brightness")).ok()?;
        lit |= b.trim().parse::<u32>().is_ok_and(|b| b > 0);
    }
    Some(lit)
}

/// both LEDs at TORCH_MA, or off. The driver's torch brightness is 25 mA at 1, 12.5 mA a step;
/// it refuses (EBUSY) while the Camera app's strobe is lit.
fn apply_torch(on: bool) {
    let b = if on { ((TORCH_MA - 25.0) / 12.5).round() as u32 + 1 } else { 0 };
    for led in TORCH_LEDS {
        if let Err(e) = std::fs::write(format!("{led}/brightness"), b.to_string()) {
            log(&format!("{led}: {e}"));
        }
    }
}

fn log(msg: &str) {
    eprintln!("titan-shell: quick settings: {msg}");
}

/// a command, off the main thread; the state read again after it
fn run(cmd: &[&str], tx: &Sender<Radios>) {
    let cmd: Vec<String> = cmd.iter().map(|s| s.to_string()).collect();
    let tx = tx.clone();
    std::thread::spawn(move || {
        if held().is_some() {
            log(&format!("would run {}", cmd.join(" ")));
        } else {
            log(&cmd.join(" "));
            match std::process::Command::new(&cmd[0]).args(&cmd[1..]).stdin(std::process::Stdio::null()).output() {
                Ok(o) if !o.status.success() => log(&format!("{}: {}", cmd[0], String::from_utf8_lossy(&o.stderr).trim())),
                Err(e) => log(&format!("{}: {e}", cmd[0])),
                _ => {}
            }
        }
        let _ = tx.send(read_radios());
    });
}

/// an app, in its own session
fn open_app(cmd: &str) {
    use std::os::unix::process::CommandExt;
    if held().is_some() {
        log(&format!("would open {cmd}"));
        return;
    }
    let mut c = std::process::Command::new("/bin/sh");
    c.arg("-c").arg(format!("exec {cmd}")).stdin(std::process::Stdio::null());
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
        Err(e) => log(&format!("{cmd}: {e}")),
    }
}

/// a slider's value applied off the main thread, the newest only: a drag sends many, a slow
/// apply skips to the last
#[derive(Clone, Default)]
struct Applier {
    next: Arc<Mutex<(Option<f64>, bool)>>, // (the value to apply, a worker runs)
}

impl Applier {
    fn send(&self, v: f64, apply: fn(f64)) {
        let mut g = self.next.lock().unwrap();
        g.0 = Some(v);
        if g.1 {
            return;
        }
        g.1 = true;
        let next = self.next.clone();
        std::thread::spawn(move || {
            loop {
                let v = {
                    let mut g = next.lock().unwrap();
                    match g.0.take() {
                        Some(v) => v,
                        None => {
                            g.1 = false;
                            return;
                        }
                    }
                };
                apply(v);
            }
        });
    }
}

fn apply_brightness(pct: f64) {
    let n = (pct.round() as i32).clamp(1, 100).to_string();
    if held().is_some() {
        return;
    }
    let _ = std::process::Command::new("titan-brightness").args(["set", &n]).stdin(std::process::Stdio::null()).output();
}

/// the shared speaker level (0-224, 0 mutes), as titan-mixer's set_speaker_level
fn apply_volume(pct: f64) {
    if held().is_some() {
        return;
    }
    let level = (pct / 100.0 * status::VOLUME_MAX).round().clamp(0.0, status::VOLUME_MAX) as i32;
    let dir = status::volume_dir();
    let path = format!("{dir}/volume");
    let tmp = format!("{path}.tmp");
    if std::fs::write(&tmp, format!("{level}\n")).and_then(|_| std::fs::rename(&tmp, &path)).is_err() {
        log(&format!("{path}: can't write"));
        return;
    }
    let headphones = std::fs::read_to_string(format!("{dir}/volume.output")).is_ok_and(|s| s.trim() == "headphones");
    if !headphones {
        let amp = if level <= 0 {
            0
        } else {
            (status::VOLUME_MAX - AMP_RANGE_DB * (1.0 - level as f64 / status::VOLUME_MAX) / AMP_STEP_DB).round_ties_even() as i32
        };
        let _ = std::process::Command::new("tinymix").args(["-D", "0", "set", VOL_CONTROL, &amp.to_string()]).stdin(std::process::Stdio::null()).output();
    }
}

// ---- the card ----

#[derive(Clone, Copy, PartialEq, Debug)]
enum Ctl {
    Wifi,
    Bt,
    Cell,
    Air,
    Torch,
    Dnd,
    Full,
    Bri,
    Vol,
}

const CTLS: [Ctl; 9] = [Ctl::Wifi, Ctl::Bt, Ctl::Cell, Ctl::Air, Ctl::Torch, Ctl::Dnd, Ctl::Full, Ctl::Bri, Ctl::Vol];
const SWITCHES: [Ctl; 7] = [Ctl::Wifi, Ctl::Bt, Ctl::Cell, Ctl::Air, Ctl::Torch, Ctl::Dnd, Ctl::Full];
const NSW: usize = SWITCHES.len();

struct SwitchLook {
    name: &'static str,
    icon: &'static str,
    app: Option<&'static str>,
}

fn look(c: Ctl) -> SwitchLook {
    match c {
        Ctl::Wifi => SwitchLook { name: "Wi-Fi", icon: ICON_WIFI, app: Some("titan-wifi-gui") },
        Ctl::Bt => SwitchLook { name: "Bluetooth", icon: ICON_BT, app: None },
        Ctl::Cell => SwitchLook { name: "Mobile data", icon: ICON_DATA, app: Some("titan-phone-settings") },
        Ctl::Air => SwitchLook { name: "Airplane", icon: ICON_AIR, app: Some("titan-phone-settings") },
        Ctl::Torch => SwitchLook { name: "Torch", icon: ICON_TORCH, app: None },
        Ctl::Dnd => SwitchLook { name: "Do not disturb", icon: ICON_MOON, app: None },
        Ctl::Full => SwitchLook { name: "Full screen", icon: ICON_FULL, app: None },
        Ctl::Bri => SwitchLook { name: "Brightness", icon: ICON_SUN, app: Some("titan-wallpaper") },
        Ctl::Vol => SwitchLook { name: "Volume", icon: ICON_SPEAKER, app: Some("titan-mixer") },
    }
}

/// dark (on lit water) to white (on clear water) by lit
fn ink(cr: &Context, lit: f64, alpha: f64) {
    let a = 1.0 - lit;
    cr.set_source_rgba(0.08 + 0.92 * a, 0.10 + 0.90 * a, 0.16 + 0.84 * a, alpha);
}

#[derive(Clone, Copy, PartialEq)]
enum Motion {
    Hidden,
    Opening(f64),
    Shown,
    Closing(f64),
}

pub struct Quick {
    width: f64,
    height: f64,
    /// where it grows from: the pill's middle
    from: (f64, f64),
    motion: Motion,
    shown_at: f64,
    /// what the system says, and what's shown (a switch flipped shows its new state at once)
    read: Radios,
    shown: Radios,
    /// a switch waiting for the system: its new state and since when
    pending: [Option<(bool, f64)>; NSW],
    /// the touched control, whether the finger is still on it, where it began, and the slider's
    /// value then
    pressed: Option<Ctl>,
    armed: bool,
    start: (f64, f64),
    start_value: f64,
    /// a hold opened the app: the release does nothing
    held: bool,
    /// a press outside the card (a tap there closes it)
    outside: bool,
    focus: usize,
    ring: bool,
    /// a slider last moved then: a read meanwhile may predate its value
    slid_at: f64,
    /// the water: the card's pool, the switches' drops (and how lit each is, easing to its
    /// state), the sliders' channels and knobs
    pool: Water,
    pool_cache: Option<ImageSurface>,
    drops: [Water; NSW],
    lit: [f64; NSW],
    chans: [Water; 2],
    knobs: [Water; 2],
    last_step: f64,
}

impl Quick {
    fn new() -> Quick {
        let mut q = Quick {
            width: 720.0,
            height: 720.0,
            from: (620.0, 16.0),
            motion: Motion::Hidden,
            shown_at: 0.0,
            read: Radios::default(),
            shown: Radios::default(),
            pending: [None; NSW],
            pressed: None,
            armed: false,
            start: (0.0, 0.0),
            start_value: 0.0,
            held: false,
            outside: false,
            focus: 0,
            ring: false,
            slid_at: f64::NEG_INFINITY,
            pool: Water::default(),
            pool_cache: None,
            drops: Default::default(),
            lit: [0.0; NSW],
            chans: Default::default(),
            knobs: Default::default(),
            last_step: 0.0,
        };
        q.fit();
        q
    }

    /// the water's sizes for the screen's
    fn fit(&mut self) {
        let (cw, ch) = (self.card_w(), self.card_h());
        if self.pool.w != cw || self.pool.h != ch {
            self.pool_cache = None;
        }
        self.pool.fit(cw, ch, CARD_R);
        for d in self.drops.iter_mut() {
            d.fit(BUBBLE, BUBBLE, BUBBLE / 2.0);
        }
        let (_, _, sw, _) = self.rect(Ctl::Bri);
        for c in self.chans.iter_mut() {
            c.fit(sw, SLIDER_H, SLIDER_H / 2.0);
        }
        for k in self.knobs.iter_mut() {
            k.fit(KNOB, KNOB, KNOB / 2.0);
        }
    }

    fn card_w(&self) -> f64 {
        self.width - 2.0 * CARD_X
    }

    fn card_h(&self) -> f64 {
        PAD + SWITCH_H + 10.0 + SLIDER_H + GAP + SLIDER_H + 12.0 + 18.0 + PAD - 6.0
    }

    /// a control's box: (x, y, w, h)
    fn rect(&self, c: Ctl) -> (f64, f64, f64, f64) {
        let inner = self.card_w() - 2.0 * PAD;
        let col = inner / SWITCHES.len() as f64;
        let top = CARD_Y + PAD;
        let sx = |i: usize| CARD_X + PAD + col * i as f64;
        match c {
            Ctl::Wifi => (sx(0), top, col, SWITCH_H),
            Ctl::Bt => (sx(1), top, col, SWITCH_H),
            Ctl::Cell => (sx(2), top, col, SWITCH_H),
            Ctl::Air => (sx(3), top, col, SWITCH_H),
            Ctl::Torch => (sx(4), top, col, SWITCH_H),
            Ctl::Dnd => (sx(5), top, col, SWITCH_H),
            Ctl::Full => (sx(6), top, col, SWITCH_H),
            Ctl::Bri => (CARD_X + PAD, top + SWITCH_H + 10.0, inner, SLIDER_H),
            Ctl::Vol => (CARD_X + PAD, top + SWITCH_H + 10.0 + SLIDER_H + GAP, inner, SLIDER_H),
        }
    }

    /// a switch's drop: its top left
    fn drop_at(&self, c: Ctl) -> (f64, f64) {
        let (x, y, w, _) = self.rect(c);
        (x + (w - BUBBLE) / 2.0, y)
    }

    /// a slider's knob: its top left, at the value
    fn knob_at(&self, c: Ctl, v: f64) -> (f64, f64) {
        let (x, y, w, h) = self.rect(c);
        let kx = x + h / 2.0 + (w - h) * (v / 100.0).clamp(0.0, 1.0);
        (kx - KNOB / 2.0, y + (h - KNOB) / 2.0)
    }

    fn hit(&self, x: f64, y: f64, slop: f64) -> Option<Ctl> {
        CTLS.into_iter().find(|&c| {
            let (bx, by, bw, bh) = self.rect(c);
            x >= bx - slop && x < bx + bw + slop && y >= by - slop && y < by + bh + slop
        })
    }

    fn in_card(&self, x: f64, y: f64) -> bool {
        x >= CARD_X && x < CARD_X + self.card_w() && y >= CARD_Y && y < CARD_Y + self.card_h()
    }

    fn sw_index(c: Ctl) -> Option<usize> {
        match c {
            Ctl::Wifi => Some(0),
            Ctl::Bt => Some(1),
            Ctl::Cell => Some(2),
            Ctl::Air => Some(3),
            Ctl::Torch => Some(4),
            Ctl::Dnd => Some(5),
            Ctl::Full => Some(6),
            _ => None,
        }
    }

    fn get(r: &Radios, c: Ctl) -> bool {
        match c {
            Ctl::Wifi => r.wifi,
            Ctl::Bt => r.bt,
            Ctl::Cell => r.cell,
            Ctl::Air => r.air,
            Ctl::Torch => r.torch == Some(true),
            Ctl::Dnd => r.dnd,
            Ctl::Full => r.full == Some(true),
            _ => false,
        }
    }

    fn set(r: &mut Radios, c: Ctl, on: bool) {
        match c {
            Ctl::Wifi => r.wifi = on,
            Ctl::Bt => r.bt = on,
            Ctl::Cell => r.cell = on,
            Ctl::Air => r.air = on,
            Ctl::Torch => r.torch = r.torch.map(|_| on),
            Ctl::Full => r.full = r.full.map(|_| on),
            Ctl::Dnd => {
                r.dnd = on;
                if !on {
                    r.dnd_until.clear();
                }
            }
            _ => {}
        }
    }

    /// the system's word: what's shown follows it, but a switch waiting keeps its new state
    /// until the system agrees (or PENDING_MAX)
    fn took(&mut self, r: Radios) {
        let now = now_ms();
        let mut shown = r.clone();
        for c in SWITCHES {
            let i = Self::sw_index(c).unwrap();
            if let Some((want, since)) = self.pending[i] {
                if Self::get(&r, c) == want || now - since > PENDING_MAX {
                    self.pending[i] = None;
                } else {
                    Self::set(&mut shown, c, want);
                }
            }
        }
        // a slider under the finger, or just let go, keeps the finger's value (the read may
        // predate it: the level is applied off this thread)
        let fresh = now - self.slid_at < 1500.0;
        if fresh || matches!(self.pressed, Some(Ctl::Bri)) {
            shown.bri = self.shown.bri;
        }
        if fresh || matches!(self.pressed, Some(Ctl::Vol)) {
            shown.vol = self.shown.vol;
        }
        self.read = r;
        self.shown = shown;
    }

    /// the drops lit at once to their state (opening: no fade in)
    fn settle_lit(&mut self) {
        for c in SWITCHES {
            self.lit[Self::sw_index(c).unwrap()] = if Self::get(&self.shown, c) { 1.0 } else { 0.0 };
        }
    }

    /// the water's step: skins on their springs, the drops' light easing to their state;
    /// whether anything still moves
    fn step(&mut self, now: f64) -> bool {
        let dt = ((now - self.last_step) / 1000.0).clamp(0.0, 0.05);
        self.last_step = now;
        let mut moving = false;
        for w in self.drops.iter_mut().chain(self.chans.iter_mut()).chain(self.knobs.iter_mut()) {
            if !w.still() {
                // small steps: the spring is stiff
                let n = (dt / 0.004).ceil().max(1.0) as usize;
                for _ in 0..n {
                    w.step(dt / n as f64);
                }
                moving |= !w.still();
            }
        }
        for c in SWITCHES {
            let i = Self::sw_index(c).unwrap();
            let want = if Self::get(&self.shown, c) { 1.0 } else { 0.0 };
            let l = self.lit[i] + (want - self.lit[i]) * (1.0 - (-dt * 14.0).exp());
            self.lit[i] = if (l - want).abs() < 0.01 { want } else { l };
            moving |= self.lit[i] != want;
        }
        moving
    }

    /// (scale x, scale y, content alpha, glass alpha, moving)
    fn pose(&mut self, now: f64) -> (f64, f64, f64, f64, bool) {
        match self.motion {
            Motion::Hidden => (0.2, 0.2, 0.0, 0.0, false),
            Motion::Shown => (1.0, 1.0, 1.0, 1.0, false),
            Motion::Opening(t0) => {
                let t = (now - t0) / OPEN_MS;
                if t >= 1.0 {
                    self.motion = Motion::Shown;
                    self.shown_at = now;
                    return (1.0, 1.0, 1.0, 1.0, false);
                }
                let k = 0.15 + 0.85 * back_out(t);
                // a drop falling: longer than wide at first, settling round
                let stretch = 0.12 * (1.0 - t) * (PI * t).sin();
                (k * (1.0 - stretch), k * (1.0 + stretch), smooth(0.0, 0.5, t), smooth(0.0, 0.7, t), true)
            }
            Motion::Closing(t0) => {
                let t = (now - t0) / CLOSE_MS;
                if t >= 1.0 {
                    self.motion = Motion::Hidden;
                    return (0.2, 0.2, 0.0, 0.0, false);
                }
                let k = 1.0 - 0.85 * t * t;
                (k, k, 1.0 - smooth(0.3, 1.0, t), 1.0 - smooth(0.0, 1.0, t), true)
            }
        }
    }

    /// a switch: a drop of water, clear while off and lit white while on, its icon floating in
    /// it (drifting from a dent), its name and state under it
    fn draw_switch(&mut self, cr: &Context, c: Ctl, now: f64) {
        let (x, _, w, _) = self.rect(c);
        let (bx, by) = self.drop_at(c);
        let l = look(c);
        let on = Self::get(&self.shown, c);
        let i = Self::sw_index(c).unwrap();
        let lit = self.lit[i];
        self.drops[i].draw_clear(cr, bx, by, lit);
        let (dx, dy, sc) = self.drops[i].drift();
        let (cx, cy) = (bx + BUBBLE / 2.0 + dx, by + BUBBLE / 2.0 + dy);
        let _ = cr.save();
        cr.translate(cx, cy);
        cr.scale(sc, sc);
        ink(cr, lit, 0.95);
        svg_icon(cr, l.icon, -16.0, -16.0, 32.0, 2.2);
        let _ = cr.restore();
        let r = BUBBLE / 2.0;
        let (rx, ry) = (bx + r, by + r);
        // waiting for the system: a bead of light running round the rim
        if self.pending[i].is_some() {
            let a = (now / 1000.0 * 2.0 * PI * 0.9) % (2.0 * PI);
            cr.new_path();
            cr.arc(rx, ry, r + 5.0, a, a + PI * 0.6);
            cr.set_line_width(3.0);
            cr.set_line_cap(cairo::LineCap::Round);
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.85);
            let _ = cr.stroke();
        }
        if self.ring && CTLS[self.focus] == c {
            cr.new_path();
            cr.arc(rx, ry, r + 7.0, 0.0, 2.0 * PI);
            cr.set_line_width(3.0);
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.9);
            let _ = cr.stroke();
        }
        let mut size = 16.0;
        font(cr, FONT, true, size);
        while text_width(cr, l.name, 0.0) > w - 4.0 && size > 11.0 {
            size -= 0.5;
            font(cr, FONT, true, size);
        }
        let nw = text_width(cr, l.name, 0.0);
        text_draw(cr, l.name, x + (w - nw) / 2.0, by + BUBBLE + 26.0, 0.0, 0.97, 1.0, 2.0, 0.35);
        let state = match c {
            Ctl::Wifi if on => self.shown.ssid.clone().filter(|_| self.read.wifi).unwrap_or_else(|| "On".into()),
            Ctl::Torch if self.shown.torch.is_none() => "None".into(),
            Ctl::Full if self.shown.full.is_none() => "Not here".into(),
            Ctl::Dnd if on && !self.shown.dnd_until.is_empty() => {
                let u = &self.shown.dnd_until;
                let mut c = u.chars();
                c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
            }
            _ if on => "On".into(),
            _ => "Off".into(),
        };
        font(cr, FONT, false, 14.0);
        let mut s = state;
        while text_width(cr, &s, 0.0) > w - 8.0 && s.chars().count() > 2 {
            let mut v: Vec<char> = s.trim_end_matches('…').chars().collect();
            v.pop();
            s = v.into_iter().collect::<String>() + "…";
        }
        let sw = text_width(cr, &s, 0.0);
        text_draw(cr, &s, x + (w - sw) / 2.0, by + BUBBLE + 46.0, 0.0, 0.7, 1.0, 2.0, 0.3);
    }

    /// a slider: a channel of water, lit up to the level, a droplet riding at the level; the
    /// icon, the name and the value dark where they're on the lit water
    fn draw_slider(&mut self, cr: &Context, c: Ctl) {
        let (x, y, w, h) = self.rect(c);
        let k = if c == Ctl::Bri { 0 } else { 1 };
        let (value, icon) = match c {
            Ctl::Bri => (Some(self.shown.bri), ICON_SUN),
            _ => match self.shown.vol {
                Some((v, hp)) => (Some(v), if hp { ICON_HEADPHONES } else { ICON_SPEAKER }),
                None => (None, ICON_SPEAKER),
            },
        };
        self.chans[k].draw_clear(cr, x, y, 0.0);
        let v = value.unwrap_or(0.0);
        let (kx, ky) = self.knob_at(c, v);
        // the lit water, from the channel's start to under the droplet
        let fill = if value.is_some() { kx + KNOB / 2.0 - x } else { 0.0 };
        if fill > 0.0 {
            let _ = cr.save();
            self.chans[k].path(cr, x, y);
            cr.clip();
            cr.rectangle(x, y, fill, h);
            let g = cairo::LinearGradient::new(0.0, y, 0.0, y + h);
            g.add_color_stop_rgba(0.0, 1.0, 1.0, 1.0, 0.86);
            g.add_color_stop_rgba(1.0, 0.88, 0.93, 1.0, 0.7);
            let _ = cr.set_source(&g);
            let _ = cr.fill();
            let _ = cr.restore();
        }
        if self.ring && CTLS[self.focus] == c {
            rounded_rect(cr, x - 5.0, y - 5.0, w + 10.0, h + 10.0, h / 2.0 + 5.0);
            cr.set_line_width(3.0);
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.9);
            let _ = cr.stroke();
        }
        // the words, white, then dark again over the lit part
        let text = match value {
            Some(v) => format!("{:.0} %", v),
            None => "—".into(),
        };
        let name = look(c).name;
        let words = |cr: &Context, lit: f64| {
            ink(cr, lit, if lit > 0.5 { 0.85 } else { 0.95 });
            svg_icon(cr, icon, x + (h - 28.0) / 2.0, y + (h - 28.0) / 2.0, 28.0, 2.2);
            font(cr, FONT, true, 16.0);
            let base = baseline(cr, y, h);
            ink(cr, lit, if lit > 0.5 { 0.85 } else { 0.95 });
            cr.move_to(x + h + 4.0, base);
            let _ = cr.show_text(name);
            let tw = text_width(cr, &text, 0.0);
            cr.move_to(x + w - 22.0 - tw, base);
            let _ = cr.show_text(&text);
        };
        words(cr, 0.0);
        if fill > 0.0 {
            let _ = cr.save();
            cr.rectangle(x, y, fill, h);
            cr.clip();
            words(cr, 1.0);
            let _ = cr.restore();
        }
        if value.is_some() {
            self.knobs[k].draw_clear(cr, kx, ky, 0.0);
        }
    }

    /// the card's pool of water, drawn once
    fn draw_pool(&mut self, cr: &Context) {
        if self.pool_cache.is_none() {
            let (cw, ch) = (self.card_w(), self.card_h());
            let Ok(s) = ImageSurface::create(Format::ARgb32, (cw + 2.0 * POOL_PAD) as i32, (ch + 2.0 * POOL_PAD) as i32) else { return };
            {
                let c = Context::new(&s).unwrap();
                self.pool.draw_clear(&c, POOL_PAD, POOL_PAD, 0.0);
            }
            self.pool_cache = Some(s);
        }
        let _ = cr.set_source_surface(self.pool_cache.as_ref().unwrap(), CARD_X - POOL_PAD, CARD_Y - POOL_PAD);
        let _ = cr.paint();
    }

    pub fn redraw(&mut self, cr: &Context, w: f64, h: f64) {
        if w <= 0.0 {
            return;
        }
        if w != self.width || h != self.height {
            self.width = w;
            self.height = h;
            self.fit();
        }
        let now = now_ms();
        let (kx, ky, content, glass, _) = self.pose(now);
        cr.set_operator(cairo::Operator::Source);
        cr.set_source_rgba(0.0, 0.0, 0.0, 0.0);
        let _ = cr.paint();
        cr.set_operator(cairo::Operator::Over);
        if content <= 0.0 && glass <= 0.0 {
            return;
        }
        // dark glass under the top bar (a menu's, as the power menu's; titan-comp frosts what's
        // behind it), the bar left clear
        let top = PANEL_H as f64;
        let g = cairo::LinearGradient::new(0.0, top, 0.0, h);
        g.add_color_stop_rgba(0.0, 0.06, 0.07, 0.10, 0.56 * glass);
        g.add_color_stop_rgba(1.0, 0.02, 0.02, 0.04, 0.70 * glass);
        cr.rectangle(0.0, top, w, h - top);
        let _ = cr.set_source(&g);
        let _ = cr.fill();

        // the card, a pool of water grown out of the pill, the controls floating in it
        let (ax, ay) = self.from;
        cr.push_group();
        cr.translate(ax, ay);
        cr.scale(kx, ky);
        cr.translate(-ax, -ay);
        self.draw_pool(cr);
        for c in SWITCHES {
            self.draw_switch(cr, c, now);
        }
        self.draw_slider(cr, Ctl::Bri);
        self.draw_slider(cr, Ctl::Vol);
        let cw = self.card_w();
        font(cr, FONT, false, 13.0);
        let hint = "Hold a switch for its settings";
        let hw = text_width(cr, hint, 0.0);
        text_draw(cr, hint, CARD_X + (cw - hw) / 2.0, CARD_Y + self.card_h() - PAD + 2.0, 0.0, 0.55, 1.0, 2.0, 0.3);
        let _ = cr.pop_group_to_source();
        cr.identity_matrix();
        let _ = cr.paint_with_alpha(content);
    }

    fn still(&self) -> bool {
        self.motion == Motion::Shown
    }

    fn slider_value(&self, c: Ctl) -> f64 {
        match c {
            Ctl::Bri => self.shown.bri,
            _ => self.shown.vol.map_or(0.0, |v| v.0),
        }
    }

    /// the finger on a control's water: a switch's drop dents where it is (pushed down toward
    /// its middle), a slider's droplet is pushed down
    fn poke(&mut self, c: Ctl, x: f64, y: f64) {
        if let Some(i) = Self::sw_index(c) {
            let (bx, by) = self.drop_at(c);
            self.drops[i].poke(x - bx, y - by);
        } else {
            let k = if c == Ctl::Bri { 0 } else { 1 };
            self.knobs[k].poke(KNOB / 2.0, KNOB / 2.0);
        }
    }

    /// let go: the skins spring back
    fn unpoke(&mut self) {
        for w in self.drops.iter_mut().chain(self.knobs.iter_mut()) {
            w.poking = false;
        }
    }
}

// ---- the widget and the window ----

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct QuickView {
        pub quick: RefCell<Option<super::Quick>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for QuickView {
        const NAME: &'static str = "TitanQuickView";
        type Type = super::QuickView;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for QuickView {}

    impl WidgetImpl for QuickView {
        fn snapshot(&self, s: &gtk::Snapshot) {
            let obj = self.obj();
            let (w, h) = (obj.width() as f64, obj.height() as f64);
            let cr = s.append_cairo(&graphene::Rect::new(0.0, 0.0, w as f32, h as f32));
            if let Some(q) = self.quick.borrow_mut().as_mut() {
                q.redraw(&cr, w, h);
            }
        }
    }
}

glib::wrapper! {
    pub struct QuickView(ObjectSubclass<imp::QuickView>) @extends gtk::Widget;
}

pub struct QuickMenu {
    win: gtk::ApplicationWindow,
    view: QuickView,
    anim: RefCell<Option<glib::SourceId>>,
    poll: RefCell<Option<glib::SourceId>>,
    hold: RefCell<Option<glib::SourceId>>,
    tx: Sender<Radios>,
    rx: Receiver<Radios>,
    bri: Applier,
    vol: Applier,
    /// the session is locked: no menu then
    locked: Rc<dyn Fn() -> bool>,
}

impl QuickMenu {
    fn with<R>(&self, f: impl FnOnce(&mut Quick) -> R) -> R {
        f(self.view.imp().quick.borrow_mut().as_mut().unwrap())
    }

    pub fn shown(&self) -> bool {
        self.win.is_visible() && self.with(|q| matches!(q.motion, Motion::Opening(_) | Motion::Shown))
    }

    /// frames while it moves, its water moves or a switch waits
    fn animate(self: &Rc<Self>) {
        self.view.queue_draw();
        if self.anim.borrow().is_some() {
            return;
        }
        self.with(|q| q.last_step = now_ms());
        let me = Rc::downgrade(self);
        let id = glib::timeout_add_local(Duration::from_millis(16), move || {
            let Some(qm) = me.upgrade() else { return glib::ControlFlow::Break };
            qm.view.queue_draw();
            let (m, waiting) = qm.with(|q| {
                let now = now_ms();
                q.pose(now);
                let moving = q.step(now);
                (q.motion, moving || q.pending.iter().any(|p| p.is_some()))
            });
            match m {
                Motion::Opening(_) | Motion::Closing(_) => glib::ControlFlow::Continue,
                Motion::Hidden => {
                    qm.win.set_visible(false);
                    qm.anim.replace(None);
                    glib::ControlFlow::Break
                }
                Motion::Shown if waiting => glib::ControlFlow::Continue,
                Motion::Shown => {
                    qm.anim.replace(None);
                    glib::ControlFlow::Break
                }
            }
        });
        self.anim.replace(Some(id));
    }

    /// the system's answers, and a fresh read every POLL_S while it's up
    fn start_polling(self: &Rc<Self>) {
        if self.poll.borrow().is_some() {
            return;
        }
        let me = Rc::downgrade(self);
        let mut ticks = 0u32;
        let id = glib::timeout_add_local(Duration::from_millis(100), move || {
            let Some(qm) = me.upgrade() else { return glib::ControlFlow::Break };
            let mut got = None;
            while let Ok(r) = qm.rx.try_recv() {
                got = Some(r);
            }
            if let Some(r) = got {
                qm.with(|q| q.took(r));
                qm.animate();
            }
            if !qm.win.is_visible() {
                qm.poll.replace(None);
                return glib::ControlFlow::Break;
            }
            ticks += 1;
            if ticks % (POLL_S * 10) == 0 {
                let tx = qm.tx.clone();
                std::thread::spawn(move || {
                    let _ = tx.send(read_radios());
                });
            }
            glib::ControlFlow::Continue
        });
        self.poll.replace(Some(id));
    }

    /// the pill was tapped: open from it, or close
    pub fn toggle(self: &Rc<Self>, from: (f64, f64)) {
        if self.shown() {
            self.dismiss();
            return;
        }
        if (self.locked)() {
            return;
        }
        // what's on: read now (quick ones), the slow ones follow
        let first = read_radios_fast();
        self.with(|q| {
            let keep = (q.read.clone(), q.pending);
            *q = Quick::new();
            q.from = from;
            q.read = keep.0;
            q.pending = keep.1;
            q.took(first);
            q.settle_lit();
            q.motion = Motion::Opening(now_ms());
        });
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(read_radios());
        });
        self.win.set_visible(true);
        self.animate();
        self.start_polling();
    }

    pub fn dismiss(self: &Rc<Self>) {
        if !self.win.is_visible() {
            return;
        }
        self.cancel_hold();
        self.with(|q| {
            if !matches!(q.motion, Motion::Closing(_) | Motion::Hidden) {
                q.motion = Motion::Closing(now_ms());
                q.pressed = None;
            }
        });
        self.animate();
    }

    /// at once (the session locks)
    pub fn close_now(&self) {
        if let Some(id) = self.anim.take() {
            id.remove();
        }
        if let Some(id) = self.hold.take() {
            id.remove();
        }
        self.with(|q| q.motion = Motion::Hidden);
        self.win.set_visible(false);
    }

    fn cancel_hold(&self) {
        if let Some(id) = self.hold.take() {
            id.remove();
        }
    }

    fn flip(self: &Rc<Self>, c: Ctl) {
        let Some(i) = Quick::sw_index(c) else { return };
        if c == Ctl::Torch && self.with(|q| q.shown.torch.is_none()) {
            return;
        }
        if c == Ctl::Full && self.with(|q| q.shown.full.is_none()) {
            return;
        }
        let on = !self.with(|q| Quick::get(&q.shown, c));
        self.with(|q| {
            q.pending[i] = Some((on, now_ms()));
            Quick::set(&mut q.shown, c, on);
        });
        let word = if on { "on" } else { "off" };
        match c {
            Ctl::Wifi => run(&["titan-net", "wifi", word], &self.tx),
            Ctl::Cell => run(&["titan-net", "cell", word], &self.tx),
            Ctl::Air => run(&["titan-net", "airplane", word], &self.tx),
            Ctl::Bt if on => run(&["systemctl", "start", "titan-bt", "bluetooth"], &self.tx),
            Ctl::Bt => run(&["systemctl", "stop", "bluetooth", "titan-bt"], &self.tx),
            Ctl::Dnd if held().is_none() => {
                // a file written at once (until turned off), then the state read again
                if let Err(e) = titan_dnd::set(on, 0) {
                    log(&format!("do not disturb: {e}"));
                }
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let _ = tx.send(read_radios());
                });
            }
            Ctl::Full if held().is_none() => {
                // titan-comp's answer (`fullscreen 0|1`) comes back on Home's link
                crate::comp::send(&format!("fullscreen {word}"));
                let tx = self.tx.clone();
                glib::timeout_add_local_once(Duration::from_millis(150), move || {
                    std::thread::spawn(move || {
                        let _ = tx.send(read_radios());
                    });
                });
            }
            Ctl::Torch if held().is_none() => {
                // a sysfs write: at once, then the state read again
                apply_torch(on);
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let _ = tx.send(read_radios());
                });
            }
            _ => {}
        }
        // a key's flip: the drop jumps, as a tapped one
        if self.with(|q| q.pressed.is_none()) {
            self.with(|q| q.drops[i].splash(0.6));
        }
        if held().is_some() {
            // the test state: the system "agrees" after a moment
            let tx = self.tx.clone();
            let mut r = self.with(|q| q.read.clone());
            Quick::set(&mut r, c, on);
            glib::timeout_add_local_once(Duration::from_millis(600), move || {
                let _ = tx.send(r);
            });
        }
        self.animate();
    }

    fn slide(self: &Rc<Self>, c: Ctl, v: f64) {
        let v = v.clamp(if c == Ctl::Bri { 1.0 } else { 0.0 }, 100.0);
        self.with(|q| q.slid_at = now_ms());
        match c {
            Ctl::Bri => {
                self.with(|q| q.shown.bri = v);
                self.bri.send(v, apply_brightness);
            }
            Ctl::Vol => {
                let hp = self.with(|q| q.shown.vol.map(|x| x.1));
                let Some(hp) = hp else { return };
                self.with(|q| q.shown.vol = Some((v, hp)));
                self.vol.send(v, apply_volume);
            }
            _ => {}
        }
        self.view.queue_draw();
    }

    fn open_settings(self: &Rc<Self>, c: Ctl) {
        if let Some(app) = look(c).app {
            open_app(app);
            self.dismiss();
        }
    }

    fn down(self: &Rc<Self>, x: f64, y: f64) {
        let ok = self.with(|q| q.still() && now_ms() - q.shown_at >= GUARD_MS);
        if !ok {
            return;
        }
        let c = self.with(|q| {
            q.ring = false;
            q.held = false;
            q.start = (x, y);
            q.outside = !q.in_card(x, y);
            q.pressed = q.hit(x, y, 4.0);
            q.armed = q.pressed.is_some();
            if let Some(c) = q.pressed {
                q.start_value = q.slider_value(c);
                q.poke(c, x, y);
            }
            q.pressed
        });
        self.animate();
        // held still on a switch: its settings
        if let Some(c) = c.filter(|c| Quick::sw_index(*c).is_some() && look(*c).app.is_some()) {
            self.cancel_hold();
            let me = Rc::downgrade(self);
            let id = glib::timeout_add_local_once(Duration::from_millis(HOLD_MS), move || {
                let Some(qm) = me.upgrade() else { return };
                qm.hold.replace(None);
                let still = qm.with(|q| q.pressed == Some(c) && q.armed);
                if still {
                    qm.with(|q| {
                        q.held = true;
                        q.pressed = None;
                        q.unpoke();
                    });
                    qm.open_settings(c);
                }
            });
            self.hold.replace(Some(id));
        }
    }

    fn moved(self: &Rc<Self>, x: f64, y: f64) {
        let (pressed, start, sv) = self.with(|q| (q.pressed, q.start, q.start_value));
        match pressed {
            Some(c @ (Ctl::Bri | Ctl::Vol)) => {
                // the finger's travel, not where it is
                let (_, _, w, h) = self.with(|q| q.rect(c));
                let v = sv + (x - start.0) / (w - h) * 100.0;
                self.cancel_hold();
                self.slide(c, v);
            }
            Some(c) => {
                // the dent follows the finger while it's on the drop; off it, the skin lets go
                let on = self.with(|q| {
                    q.armed = q.hit(x, y, SLOP) == Some(c);
                    if q.armed {
                        q.poke(c, x, y);
                    } else {
                        q.unpoke();
                    }
                    q.armed
                });
                if !on {
                    self.cancel_hold();
                }
                self.animate();
            }
            None => {}
        }
    }

    fn up(self: &Rc<Self>, x: f64, y: f64) {
        self.cancel_hold();
        let (pressed, armed, held, outside, start, in_card) = self.with(|q| {
            let r = (q.pressed.take(), std::mem::take(&mut q.armed), q.held, q.outside, q.start, q.in_card(x, y));
            q.outside = false;
            q.unpoke();
            r
        });
        self.animate();
        if held {
            return;
        }
        match pressed {
            Some(c) if armed && Quick::sw_index(c).is_some() => self.flip(c),
            Some(_) => {}
            None if outside && !in_card && (x - start.0).hypot(y - start.1) < 40.0 => self.dismiss(),
            None if !outside && start.1 - y > 60.0 => self.dismiss(), // swiped up off the card
            None => {}
        }
    }

    fn key(self: &Rc<Self>, keyval: gdk::Key, code: u32) -> bool {
        if !self.shown() {
            return false;
        }
        const KEY_BACK: u32 = 158 + 8;
        let name = keyval.name().map(|n| n.to_string()).unwrap_or_default();
        let focused = self.with(|q| CTLS[q.focus]);
        let slider = matches!(focused, Ctl::Bri | Ctl::Vol);
        match name.as_str() {
            "Left" | "Right" if slider && self.with(|q| q.ring) => {
                let v = self.with(|q| q.slider_value(focused)) + if name == "Left" { -5.0 } else { 5.0 };
                self.slide(focused, v);
            }
            "Up" | "Left" | "ISO_Left_Tab" | "Down" | "Right" | "Tab" => {
                let back = matches!(name.as_str(), "Up" | "Left" | "ISO_Left_Tab");
                self.with(|q| {
                    if q.ring {
                        let n = CTLS.len();
                        q.focus = if back { (q.focus + n - 1) % n } else { (q.focus + 1) % n };
                    }
                    q.ring = true;
                });
                self.view.queue_draw();
            }
            "Return" | "KP_Enter" | "space" => {
                if !slider {
                    self.flip(focused);
                }
            }
            "Escape" => self.dismiss(),
            _ if code == KEY_BACK => self.dismiss(),
            _ => match keyval.to_unicode().map(|c| c.to_ascii_lowercase()) {
                Some('w') => self.flip(Ctl::Wifi),
                Some('b') => self.flip(Ctl::Bt),
                Some('m') => self.flip(Ctl::Cell),
                Some('a') => self.flip(Ctl::Air),
                Some('t') => self.flip(Ctl::Torch),
                Some('d') => self.flip(Ctl::Dnd),
                Some('f') => self.flip(Ctl::Full),
                _ => return false,
            },
        }
        true
    }
}

/// what can be read without waiting (titan-net's file, the levels): the card opens with it
fn read_radios_fast() -> Radios {
    if held().is_some() {
        return read_radios();
    }
    let net = std::fs::read_to_string(NET_STATE).unwrap_or_default();
    let air = net_flag(&net, "airplane").unwrap_or(false);
    Radios {
        wifi: net_flag(&net, "wifi").unwrap_or(true) && !air,
        ssid: None,
        bt: false,
        cell: net_flag(&net, "cell").unwrap_or(false),
        air,
        torch: read_torch(),
        dnd: read_dnd().0,
        dnd_until: read_dnd().1,
        full: read_full(),
        bri: std::fs::read_to_string(BRIGHTNESS).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(93.0),
        vol: status::volume(),
    }
}

pub fn quick_menu(app: &gtk::Application, locked: impl Fn() -> bool + 'static) -> Rc<QuickMenu> {
    let win = gtk::ApplicationWindow::new(app);
    win.set_title(Some("titan-quick"));
    layer::init(&win, Layer::Overlay, "titan-quick", &[Edge::Top, Edge::Bottom, Edge::Left, Edge::Right], -1, Keyboard::Exclusive);
    win.set_default_size(720, 720);
    win.add_css_class("titan-quick");
    let css = gtk::CssProvider::new();
    css.load_from_data("window.titan-quick { background: transparent; }");
    gtk::style_context_add_provider_for_display(&WidgetExt::display(&win), &css, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    let view: QuickView = glib::Object::new();
    view.set_hexpand(true);
    view.set_vexpand(true);
    view.imp().quick.replace(Some(Quick::new()));
    win.set_child(Some(&view));
    let (tx, rx) = mpsc::channel();
    let qm = Rc::new(QuickMenu {
        win: win.clone(),
        view: view.clone(),
        anim: RefCell::new(None),
        poll: RefCell::new(None),
        hold: RefCell::new(None),
        tx,
        rx,
        bri: Applier::default(),
        vol: Applier::default(),
        locked: Rc::new(locked),
    });

    let drag = gtk::GestureDrag::new();
    let me = Rc::downgrade(&qm);
    drag.connect_drag_begin(move |_, x, y| {
        if let Some(qm) = me.upgrade() {
            qm.down(x, y);
        }
    });
    let me = Rc::downgrade(&qm);
    drag.connect_drag_update(move |g, dx, dy| {
        let Some(qm) = me.upgrade() else { return };
        let Some((x0, y0)) = g.start_point() else { return };
        qm.moved(x0 + dx, y0 + dy);
    });
    let me = Rc::downgrade(&qm);
    drag.connect_drag_end(move |g, dx, dy| {
        let Some(qm) = me.upgrade() else { return };
        let Some((x0, y0)) = g.start_point() else { return };
        qm.moved(x0 + dx, y0 + dy);
        qm.up(x0 + dx, y0 + dy);
    });
    let me = Rc::downgrade(&qm);
    drag.connect_cancel(move |_, _| {
        if let Some(qm) = me.upgrade() {
            qm.cancel_hold();
            qm.with(|q| {
                q.pressed = None;
                q.armed = false;
                q.unpoke();
            });
            qm.animate();
        }
    });
    view.add_controller(drag);
    let keys = gtk::EventControllerKey::new();
    let me = Rc::downgrade(&qm);
    keys.connect_key_pressed(move |_, keyval, code, _| {
        let Some(qm) = me.upgrade() else { return glib::Propagation::Proceed };
        if qm.key(keyval, code) { glib::Propagation::Stop } else { glib::Propagation::Proceed }
    });
    win.add_controller(keys);
    qm
}
