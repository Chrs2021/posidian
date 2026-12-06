//! The lock screen's secret (titan-auth: a PIN or a password, held by the root daemon
//! titan-authd) and the fingerprint. Without a secret (titan-auth's kind file absent) nothing
//! here runs and the bubble unlocks as it always did.
//!
//! With one, popping the bubble brings the entry pane instead of the unlock: over a darker veil,
//! "Enter PIN" (or password), a dot per character, a line for what happened, and for a PIN a
//! big keypad (1-9, ⌫ 0 ✓; keys a shaky finger can hit). The keyboard works in both: digits or
//! text, Backspace, Enter, Escape (back to the bubble). Typing while the bubble shows starts the
//! entry at once. The check runs on a thread (one PBKDF2 in titan-authd, ~0.1 s); a wrong answer
//! shakes the dots and clears them, and after titan-auth's free tries the pane counts down the
//! wait it is told. If titan-authd can't be reached the pane says so and how to recover over ssh
//! (`titan-auth clear --force` as root): it stays locked rather than opening. Top right,
//! "Emergency" opens the emergency call pane (sos.rs) without the secret.
//!
//! The fingerprint: while the lock screen shows and the screen is lit, a thread asks titan-authd
//! to identify a finger (a request that waits); a match unlocks from anywhere, bubble or pane.
//! When the daemon says the sensor is unavailable or nothing is enrolled, it asks again after a
//! minute; the request's socket is shut when the lock screen goes or the screen goes off, which
//! ends the daemon's scan.

use gtk::cairo::Context;
use std::{
    f64::consts::PI,
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver},
    },
};
use titan_auth::{Kind, Reply};

use crate::draw::{FONT, baseline, font, rounded_rect, set_rgb_a, svg_icon, text_draw, text_width};

/// the keypad's two icons (the face has no ⌫ or ✓)
const ICON_BACK: &str = "M21 5H9l-7 7 7 7h12zM17 9l-6 6M11 9l6 6";
const ICON_OK: &str = "M5 12.5l4.5 4.5L19 7.5";

const ACCENT: u32 = 0xFFD24A;
pub(crate) const KEY_W: f64 = 150.0;
pub(crate) const KEY_H: f64 = 96.0;
pub(crate) const KEY_GAP: f64 = 14.0;
pub(crate) const PAD_Y: f64 = 262.0;
const SHAKE_MS: f64 = 420.0;
/// what the dots show at most; longer secrets add a count
const MAX_DOTS: usize = 16;
/// the fingerprint asked again after the sensor was unavailable
pub const FINGER_RETRY_MS: f64 = 60_000.0;

/// the kind of secret set, if any (titan-auth's kind file: no daemon needed to know)
pub fn secret_kind() -> Option<Kind> {
    if std::env::var("TITAN_SHELL_NO_AUTH").is_ok_and(|v| v == "1") {
        return None;
    }
    titan_auth::kind()
}

/// what a press on the pane does
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Act {
    None,
    Cancel,
    /// the emergency call pane (sos.rs): reachable without the secret
    Emergency,
}

pub struct Entry {
    pub kind: Kind,
    text: String,
    msg: String,
    /// the message is bad news (red)
    alarm: bool,
    busy: Option<Receiver<Reply>>,
    /// no tries before this (ms, now_ms's clock)
    wait_until: f64,
    shake_at: f64,
    /// the key under the finger, lit
    pressed: Option<usize>,
    /// the daemon's wait still to run, asked when the pane opens (a long wait outlasts the pane)
    asked: Option<Receiver<u64>>,
}

impl Entry {
    pub fn new(kind: Kind) -> Entry {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            if let Ok(st) = titan_auth::status() {
                let _ = tx.send(st.wait);
            }
        });
        Entry { kind, text: String::new(), msg: String::new(), alarm: false, busy: None, wait_until: 0.0, shake_at: 0.0, pressed: None, asked: Some(rx) }
    }

    fn name(&self) -> &'static str {
        match self.kind {
            Kind::Pin => "PIN",
            Kind::Password => "password",
        }
    }

    /// moving: a check pending, the dots shaking, a countdown
    pub fn busy(&self, now: f64) -> bool {
        self.busy.is_some() || now - self.shake_at < SHAKE_MS || self.wait_until > now
    }

    pub fn type_char(&mut self, c: char, now: f64) {
        if self.busy.is_some() || self.wait_until > now || c.is_control() {
            return;
        }
        if self.kind == Kind::Pin && !c.is_ascii_digit() {
            return;
        }
        let max = if self.kind == Kind::Pin { titan_auth::PIN_LEN.1 } else { titan_auth::PASSWORD_LEN.1 };
        if self.text.chars().count() < max {
            self.text.push(c);
            if !self.alarm {
                self.msg.clear();
            }
        }
    }

    pub fn backspace(&mut self) {
        if self.busy.is_none() {
            self.text.pop();
        }
    }

    /// sends what was typed to titan-authd (on a thread)
    pub fn submit(&mut self, now: f64) {
        if self.busy.is_some() || self.text.is_empty() || self.wait_until > now {
            return;
        }
        let secret = std::mem::take(&mut self.text);
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(titan_auth::verify(&secret));
        });
        self.busy = Some(rx);
        self.msg = "Checking…".into();
        self.alarm = false;
    }

    /// the check's answer, once: true when it is right
    pub fn poll(&mut self, now: f64) -> bool {
        if let Some(w) = self.asked.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.asked = None;
            if w > 0 && self.busy.is_none() {
                self.wait_until = now + w as f64 * 1000.0;
                self.alarm = true;
            }
        }
        if self.wait_until > 0.0 && self.wait_until <= now {
            self.wait_until = 0.0;
            self.msg.clear();
            self.alarm = false;
        } else if self.wait_until > now {
            let s = ((self.wait_until - now) / 1000.0).ceil() as u64;
            self.msg = format!("Too many tries: wait {}", titan_auth::wait_text(s));
        }
        let Some(rx) = self.busy.as_ref() else { return false };
        let Ok(r) = rx.try_recv() else { return false };
        self.busy = None;
        self.alarm = true;
        match r {
            // (none: removed over ssh while locked; the pull alone opens now)
            Reply::Ok | Reply::NoSecret => return true,
            Reply::Wrong(w) => {
                self.shake_at = now;
                self.msg = format!("Wrong {}", self.name());
                if w > 0 {
                    self.wait_until = now + w as f64 * 1000.0;
                }
            }
            Reply::Wait(w) => self.wait_until = now + w as f64 * 1000.0,
            Reply::Down(_) => self.msg = "Lock service not running · ssh: titan-auth clear --force".into(),
            r => self.msg = r.line(),
        }
        false
    }

    /// the keypad's keys: (x, y, w, h) and label, 1-9, ⌫, 0, ✓
    fn keys(w: f64) -> Vec<((f64, f64, f64, f64), &'static str)> {
        const L: [&str; 12] = ["1", "2", "3", "4", "5", "6", "7", "8", "9", "⌫", "0", "✓"];
        let x0 = (w - 3.0 * KEY_W - 2.0 * KEY_GAP) / 2.0;
        (0..12).map(|i| ((x0 + (i % 3) as f64 * (KEY_W + KEY_GAP), PAD_Y + (i / 3) as f64 * (KEY_H + KEY_GAP), KEY_W, KEY_H), L[i])).collect()
    }

    fn cancel_rect() -> (f64, f64, f64, f64) {
        (20.0, 70.0, 130.0, 54.0)
    }

    /// top right, across from Cancel
    fn emergency_rect(w: f64) -> (f64, f64, f64, f64) {
        (w - 20.0 - 170.0, 70.0, 170.0, 54.0)
    }

    fn ok_rect(w: f64) -> (f64, f64, f64, f64) {
        ((w - 220.0) / 2.0, PAD_Y + 60.0, 220.0, 84.0)
    }

    fn hit(r: (f64, f64, f64, f64), x: f64, y: f64) -> bool {
        x >= r.0 - 6.0 && x <= r.0 + r.2 + 6.0 && y >= r.1 - 6.0 && y <= r.1 + r.3 + 6.0
    }

    /// a finger down on the pane: lights the key under it
    pub fn press(&mut self, w: f64, x: f64, y: f64) {
        self.pressed = if self.kind == Kind::Pin { Self::keys(w).iter().position(|(r, _)| Self::hit(*r, x, y)) } else { None };
    }

    /// the finger up: what the key does
    pub fn release(&mut self, w: f64, x: f64, y: f64, now: f64) -> Act {
        let was = self.pressed.take();
        if Self::hit(Self::cancel_rect(), x, y) {
            return Act::Cancel;
        }
        if Self::hit(Self::emergency_rect(w), x, y) {
            return Act::Emergency;
        }
        if self.kind == Kind::Password {
            if Self::hit(Self::ok_rect(w), x, y) {
                self.submit(now);
            }
            return Act::None;
        }
        let keys = Self::keys(w);
        let Some(i) = keys.iter().position(|(r, _)| Self::hit(*r, x, y)) else { return Act::None };
        if was.is_some_and(|p| p != i) {
            return Act::None; // slid off one key onto another: neither
        }
        match keys[i].1 {
            "⌫" => self.backspace(),
            "✓" => self.submit(now),
            d => self.type_char(d.chars().next().unwrap(), now),
        }
        Act::None
    }

    pub fn draw(&self, cr: &Context, w: f64, h: f64, now: f64) {
        cr.set_source_rgba(0.02, 0.03, 0.08, 0.8);
        cr.rectangle(0.0, 0.0, w, h);
        let _ = cr.fill();

        // cancel, top left
        let (cx, cy, cw, ch) = Self::cancel_rect();
        glass(cr, cx, cy, cw, ch, false);
        font(cr, FONT, true, 22.0);
        let t = "Cancel";
        text_draw(cr, t, cx + (cw - text_width(cr, t, 0.0)) / 2.0, baseline(cr, cy, ch), 0.0, 0.9, 1.0, 2.0, 0.3);
        // emergency calls, top right: always reachable from here
        let (ex, ey, ew, eh) = Self::emergency_rect(w);
        glass(cr, ex, ey, ew, eh, false);
        set_rgb_a(cr, 0xFF6B6B, 1.0);
        let t = "Emergency";
        cr.move_to(ex + (ew - text_width(cr, t, 0.0)) / 2.0, baseline(cr, ey, eh));
        let _ = cr.show_text(t);

        font(cr, FONT, true, 34.0);
        let title = format!("Enter {}", self.name());
        text_draw(cr, &title, (w - text_width(cr, &title, 0.0)) / 2.0, 168.0, 0.0, 1.0, 1.0, 3.0, 0.4);

        // the dots, shaken after a wrong answer
        let n = self.text.chars().count();
        let k = ((now - self.shake_at) / SHAKE_MS).clamp(0.0, 1.0);
        let dx = if k < 1.0 { 18.0 * (1.0 - k) * (k * 6.0 * PI).sin() } else { 0.0 };
        let shown = n.min(MAX_DOTS);
        let gap = 30.0;
        let x0 = (w - (MAX_DOTS.min(shown.max(4)) as f64 - 1.0) * gap) / 2.0 + dx;
        for i in 0..shown.max(4) {
            cr.arc(x0 + i as f64 * gap, 206.0, 9.0, 0.0, 2.0 * PI);
            if i < shown {
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.95);
                let _ = cr.fill();
            } else {
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.35);
                cr.set_line_width(2.0);
                let _ = cr.stroke();
            }
        }
        if n > MAX_DOTS {
            font(cr, FONT, false, 18.0);
            text_draw(cr, &format!("{n}"), x0 + MAX_DOTS as f64 * gap, 212.0, 0.0, 0.8, 1.0, 2.0, 0.3);
        }
        if !self.msg.is_empty() {
            font(cr, FONT, true, 19.0);
            let tw = text_width(cr, &self.msg, 0.0);
            if self.alarm {
                cr.set_source_rgba(1.0, 0.55, 0.5, 1.0);
                cr.move_to((w - tw) / 2.0, 246.0);
                let _ = cr.show_text(&self.msg);
            } else {
                text_draw(cr, &self.msg, (w - tw) / 2.0, 246.0, 0.0, 0.85, 1.0, 2.0, 0.3);
            }
        }

        let dim = self.busy.is_some() || self.wait_until > now;
        if self.kind == Kind::Pin {
            for (i, ((x, y, kw, kh), label)) in Self::keys(w).into_iter().enumerate() {
                glass(cr, x, y, kw, kh, self.pressed == Some(i));
                font(cr, FONT, true, 40.0);
                let a = if dim { 0.35 } else { 1.0 };
                if label == "✓" || label == "⌫" {
                    let sz = 44.0;
                    if label == "✓" {
                        set_rgb_a(cr, ACCENT, a);
                    } else {
                        cr.set_source_rgba(1.0, 1.0, 1.0, a);
                    }
                    svg_icon(cr, if label == "✓" { ICON_OK } else { ICON_BACK }, x + (kw - sz) / 2.0, y + (kh - sz) / 2.0, sz, 2.2);
                } else {
                    text_draw(cr, label, x + (kw - text_width(cr, label, 0.0)) / 2.0, baseline(cr, y, kh), 0.0, a, 1.0, 2.0, 0.3);
                }
            }
        } else {
            font(cr, FONT, false, 20.0);
            let hint = "Type it on the keyboard, then Enter";
            text_draw(cr, hint, (w - text_width(cr, hint, 0.0)) / 2.0, PAD_Y + 20.0, 0.0, 0.8, 1.0, 2.0, 0.3);
            let (x, y, bw, bh) = Self::ok_rect(w);
            glass(cr, x, y, bw, bh, false);
            font(cr, FONT, true, 30.0);
            set_rgb_a(cr, ACCENT, if dim { 0.35 } else { 1.0 });
            let t = "Unlock";
            cr.move_to(x + (bw - text_width(cr, t, 0.0)) / 2.0, baseline(cr, y, bh));
            let _ = cr.show_text(t);
        }
    }
}

/// a glass key: dark, a light rim; lit while pressed
pub(crate) fn glass(cr: &Context, x: f64, y: f64, w: f64, h: f64, lit: bool) {
    rounded_rect(cr, x, y, w, h, 22.0);
    if lit {
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.28);
    } else {
        cr.set_source_rgba(0.06, 0.09, 0.2, 0.55);
    }
    let _ = cr.fill_preserve();
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.24);
    cr.set_line_width(1.2);
    let _ = cr.stroke();
}

/// the fingerprint watcher: one identify request on a thread
pub struct Finger {
    rx: Receiver<Reply>,
    conn: Arc<Mutex<Option<UnixStream>>>,
}

impl Finger {
    pub fn start() -> Finger {
        let (tx, rx) = mpsc::channel();
        let conn: Arc<Mutex<Option<UnixStream>>> = Arc::new(Mutex::new(None));
        let c = conn.clone();
        std::thread::spawn(move || {
            let down = |e: std::io::Error| Reply::Down(e.to_string());
            let r = (|| -> Result<Reply, Reply> {
                match titan_auth::status() {
                    Ok(st) if st.fp == "enrolled" => {}
                    Ok(_) => return Ok(Reply::Unavailable),
                    Err(e) => return Err(Reply::Down(e)),
                }
                let mut s = UnixStream::connect(titan_auth::SOCKET).map_err(down)?;
                *c.lock().unwrap() = s.try_clone().ok();
                s.write_all(b"identify\n").map_err(down)?;
                let mut line = String::new();
                BufReader::new(s).read_line(&mut line).map_err(down)?;
                Ok(Reply::parse(&line))
            })();
            let r = match r {
                Ok(r) | Err(r) => r,
            };
            let _ = tx.send(r);
        });
        Finger { rx, conn }
    }

    /// the answer, once it came
    pub fn poll(&self) -> Option<Reply> {
        self.rx.try_recv().ok()
    }
}

impl Drop for Finger {
    fn drop(&mut self) {
        // ends the daemon's scan
        if let Some(s) = self.conn.lock().unwrap().take() {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
    }
}
