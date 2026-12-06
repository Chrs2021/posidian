//! The lock screen's emergency call (the PIN or password pane's "Emergency" button): a keypad
//! that calls only emergency numbers (911, 112 and the network's list), then the call's state
//! with Speaker and Hang up, all without unlocking. Nothing else of the phone is reachable from
//! here.
//!
//! Placing the call goes the dialer's way (docs/modem.md, "Emergency calls"):
//! 1. `titan-net emergency on`: the radio on whatever airplane mode says, and with no SIM; the
//!    call waits for it (at most RADIO_WAIT).
//! 2. titan-ims's service, when its socket answers: `dial`, and it runs the emergency procedure
//!    (its emergency instance, then its normal registration); its events say how it goes, and
//!    an `error` with `fallback: modem` hands over to step 4.
//! 3. Without the service: titan-ims's emergency instance directly (`titan-ims --emergency N`,
//!    through sudo), its own socket for events; ending without a call hands over to step 4.
//! 4. The modem's own call through ModemManager (`mmcli`: create, start, watch, hang up), its
//!    sound by titan-call-audio.
//!
//! Untested on a network, like the rest of emergency calling (never test it by calling).

use gtk::cairo::Context;
use std::{
    io::{Read, Write},
    os::unix::net::UnixStream,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver},
    },
};

use crate::auth::{KEY_GAP, KEY_H, KEY_W, PAD_Y, glass};
use crate::draw::{FONT, baseline, font, rounded_rect, set_rgb_a, svg_icon, text_draw, text_width};

const IMS: &str = "/run/titan-ims.sock";
const IMS_SOS: &str = "/run/titan-ims-sos.sock";
const TITAN_IMS: &str = "/usr/local/sbin/titan-ims";
const TITAN_NET: &str = "/usr/local/bin/titan-net";
const CALL_AUDIO: &str = "/usr/local/bin/titan-call-audio";
/// the network's emergency numbers (titan-ims keeps them): "number category" a line
const LIST: &str = "/var/lib/titan-modem/emergency-numbers";
const RADIO_WAIT: f64 = 30_000.0;
/// a call ended: its line stays this long, then the keypad again
const ENDED_MS: f64 = 2500.0;
const RED: u32 = 0xE5484D;
const GREEN: u32 = 0x3FB950;
const ICON_BACK: &str = "M21 5H9l-7 7 7 7h12zM17 9l-6 6M11 9l6 6";
const ICON_PHONE: &str = "M5 4H9L11 9L8.5 10.5C9.6 12.8 11.2 14.4 13.5 15.5L15 13L20 15V19C20 20.1 19.1 21 18 21C9.7 21 3 14.3 3 6C3 4.9 3.9 4 5 4";

/// an emergency number: 911, 112, or one the network listed (the dialer's rule)
pub fn is_emergency(n: &str) -> bool {
    is_emergency_in(n, &std::fs::read_to_string(LIST).unwrap_or_default())
}

fn is_emergency_in(n: &str, list: &str) -> bool {
    let digits: String = n.chars().filter(|c| c.is_ascii_digit()).collect();
    digits == "911" || digits == "112" || list.lines().filter(|l| !l.starts_with('#')).filter_map(|l| l.split_whitespace().next()).any(|e| e == digits)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Act {
    None,
    /// back to the PIN pane
    Back,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    Pad,
    /// the radio coming on (titan-net), since
    Radio(f64),
    Calling,
    Active(f64),
    Ended(f64),
}

/// the modem's own call (step 4), from its watching thread
enum Mm {
    State(String),
    Failed(String),
}

pub struct Sos {
    number: String,
    phase: Phase,
    msg: String,
    alarm: bool,
    pressed: Option<usize>,
    radio: Option<Child>,
    /// titan-ims: the service's socket or the emergency instance's, and our call's id there
    ims: Option<UnixStream>,
    buf: Vec<u8>,
    instance: Option<Child>,
    call_id: Option<i64>,
    /// the modem's own call: its D-Bus path (for hang-up), its states, its sound
    mm_path: Arc<Mutex<Option<String>>>,
    mm: Option<Receiver<Mm>>,
    audio: Option<Child>,
    speaker: bool,
}

impl Sos {
    pub fn new() -> Sos {
        Sos {
            number: String::new(),
            phase: Phase::Pad,
            msg: "Emergency numbers only".into(),
            alarm: false,
            pressed: None,
            radio: None,
            ims: None,
            buf: vec![],
            instance: None,
            call_id: None,
            mm_path: Arc::new(Mutex::new(None)),
            mm: None,
            audio: None,
            speaker: false,
        }
    }

    /// a call is being placed or is up: the pane stays (no Back, no unlock by finger)
    pub fn in_call(&self) -> bool {
        matches!(self.phase, Phase::Radio(_) | Phase::Calling | Phase::Active(_))
    }

    /// moving: the call's clock or a press
    pub fn busy(&self) -> bool {
        self.in_call() || self.pressed.is_some() || matches!(self.phase, Phase::Ended(_))
    }

    pub fn type_char(&mut self, c: char) {
        if self.phase == Phase::Pad && c.is_ascii_digit() && self.number.len() < 8 {
            self.number.push(c);
            self.alarm = false;
            self.msg = "Emergency numbers only".into();
        }
    }

    pub fn backspace(&mut self) {
        if self.phase == Phase::Pad {
            self.number.pop();
        }
    }

    /// Call: only an emergency number
    pub fn submit(&mut self, now: f64) {
        if self.phase != Phase::Pad || self.number.is_empty() {
            return;
        }
        if !is_emergency(&self.number) {
            self.msg = "Only emergency numbers from the lock screen".into();
            self.alarm = true;
            return;
        }
        self.alarm = false;
        self.msg = "Turning the radio on…".into();
        self.radio = Command::new(TITAN_NET).args(["emergency", "on"]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().ok();
        self.phase = Phase::Radio(now);
    }

    /// Steps 2 and 3: titan-ims's service, else its emergency instance
    fn place(&mut self) {
        self.phase = Phase::Calling;
        self.msg = "Calling…".into();
        if let Ok(mut s) = UnixStream::connect(IMS) {
            let line = format!("{{\"cmd\": \"dial\", \"number\": \"{}\"}}\n", self.number);
            if s.write_all(line.as_bytes()).is_ok() {
                let _ = s.set_nonblocking(true);
                self.ims = Some(s);
                return;
            }
        }
        match Command::new(TITAN_IMS).args(["--emergency", &self.number]).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
            Ok(c) => self.instance = Some(c),
            Err(_) => self.modem(),
        }
    }

    /// Step 4: the modem's own emergency call, through ModemManager, on a thread
    fn modem(&mut self) {
        self.ims = None;
        self.instance = None;
        self.call_id = None;
        self.msg = "Trying the modem's emergency call…".into();
        let (tx, rx) = mpsc::channel();
        let number = self.number.clone();
        let path = self.mm_path.clone();
        std::thread::spawn(move || {
            let out = |args: &[&str]| Command::new("mmcli").args(args).output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
            let created = out(&["-m", "any", &format!("--voice-create-call=number={number}")]);
            let Some(p) = created.split_whitespace().find(|w| w.contains("/Call/")).map(|w| w.trim_matches(|c: char| c == '\'' || c == ',').to_string()) else {
                let _ = tx.send(Mm::Failed("the modem took no call".into()));
                return;
            };
            *path.lock().unwrap() = Some(p.clone());
            out(&["-o", &p, "--start"]);
            let mut last = String::new();
            loop {
                let k = out(&["-o", &p, "-K"]);
                let st = k.lines().find(|l| l.starts_with("call.properties.state ")).and_then(|l| l.split_once(':')).map(|(_, v)| v.trim().to_string());
                let Some(st) = st else {
                    let _ = tx.send(Mm::State("terminated".into()));
                    return;
                };
                if st != last {
                    last = st.clone();
                    if tx.send(Mm::State(st.clone())).is_err() {
                        return;
                    }
                }
                if st == "terminated" {
                    out(&["-m", "any", &format!("--voice-delete-call={p}")]);
                    return;
                }
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
        });
        self.mm = Some(rx);
    }

    fn ims_send(&mut self, line: String) {
        if let Some(s) = self.ims.as_mut() {
            let _ = s.write_all(format!("{line}\n").as_bytes());
        }
    }

    pub fn hang_up(&mut self, now: f64) {
        match self.phase {
            Phase::Radio(_) => self.end(now, "Cancelled"),
            Phase::Calling | Phase::Active(_) => {
                if let Some(id) = self.call_id {
                    self.ims_send(format!("{{\"cmd\": \"hangup\", \"id\": {id}}}"));
                }
                if let Some(p) = self.mm_path.lock().unwrap().clone() {
                    let _ = Command::new("mmcli").args(["-o", &p, "--hangup"]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map(|mut c| {
                        std::thread::spawn(move || c.wait());
                    });
                }
                if self.call_id.is_none() && self.mm_path.lock().unwrap().is_none() {
                    // nothing placed yet (the instance still setting up): stop it
                    if let Some(mut c) = self.instance.take() {
                        let _ = c.kill();
                        std::thread::spawn(move || c.wait());
                    }
                    self.end(now, "Cancelled");
                }
            }
            _ => {}
        }
    }

    fn toggle_speaker(&mut self) {
        self.speaker = !self.speaker;
        let dev = if self.speaker { "speaker" } else { "earpiece" };
        if self.mm_path.lock().unwrap().is_some() {
            self.audio_start();
        } else {
            self.ims_send(format!("{{\"cmd\": \"route\", \"device\": \"{dev}\"}}"));
        }
    }

    /// the modem's own call's sound (titan-call-audio, as the dialer runs it)
    fn audio_start(&mut self) {
        self.audio_stop();
        let dev = if self.speaker { "speaker" } else { "earpiece" };
        self.audio = Command::new(CALL_AUDIO).args(["run", dev]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().ok();
    }

    fn audio_stop(&mut self) {
        if let Some(mut c) = self.audio.take() {
            unsafe {
                libc::kill(c.id() as i32, libc::SIGTERM);
            }
            std::thread::spawn(move || c.wait());
        }
    }

    fn end(&mut self, now: f64, why: &str) {
        self.audio_stop();
        self.ims = None;
        self.buf.clear();
        self.call_id = None;
        self.mm = None;
        *self.mm_path.lock().unwrap() = None;
        self.speaker = false;
        self.msg = why.into();
        self.alarm = false;
        self.phase = Phase::Ended(now);
    }

    fn call_state(&mut self, state: &str, now: f64) {
        match state {
            "dialing" => self.msg = "Calling…".into(),
            "ringing" | "ringing-out" => self.msg = "Ringing…".into(),
            "active" => {
                if !matches!(self.phase, Phase::Active(_)) {
                    self.phase = Phase::Active(now);
                }
            }
            "ended" | "terminated" => self.end(now, "Call ended"),
            _ => {}
        }
    }

    /// what happened since the last frame
    pub fn poll(&mut self, now: f64) {
        match self.phase {
            Phase::Radio(t) => {
                let done = self.radio.as_mut().is_none_or(|c| c.try_wait().ok().flatten().is_some());
                if done || now - t > RADIO_WAIT {
                    if let Some(c) = self.radio.take() {
                        std::thread::spawn(move || {
                            let mut c = c;
                            c.wait()
                        });
                    }
                    self.place();
                }
                return;
            }
            Phase::Ended(t) => {
                if now - t > ENDED_MS {
                    self.phase = Phase::Pad;
                    self.msg = "Emergency numbers only".into();
                }
                return;
            }
            Phase::Pad => return,
            _ => {}
        }
        // the emergency instance: its socket once it's up; its end without a call -> the modem
        if self.ims.is_none() && self.instance.is_some() {
            if let Ok(s) = UnixStream::connect(IMS_SOS) {
                let _ = s.set_nonblocking(true);
                self.ims = Some(s);
            }
        }
        if let Some(c) = self.instance.as_mut() {
            if let Ok(Some(st)) = c.try_wait() {
                self.instance = None;
                if !st.success() && !matches!(self.phase, Phase::Active(_)) {
                    self.modem();
                } else if self.call_id.is_none() {
                    self.end(now, "Call ended");
                }
            }
        }
        // titan-ims's events
        let mut gone = false;
        if let Some(s) = self.ims.as_mut() {
            let mut b = [0u8; 4096];
            loop {
                match s.read(&mut b) {
                    Ok(0) => {
                        gone = true;
                        break;
                    }
                    Ok(n) => self.buf.extend_from_slice(&b[..n]),
                    Err(_) => break,
                }
            }
        }
        while let Some(i) = self.buf.iter().position(|&c| c == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=i).collect();
            self.ims_event(&String::from_utf8_lossy(&line), now);
        }
        if gone && self.ims.is_some() && self.instance.is_none() {
            // the service went away mid-call
            self.ims = None;
            if !matches!(self.phase, Phase::Active(_) | Phase::Ended(_)) && self.mm.is_none() {
                self.modem();
            } else if matches!(self.phase, Phase::Active(_)) {
                self.end(now, "Call ended");
            }
        }
        // the modem's own call
        let mut states = vec![];
        if let Some(rx) = self.mm.as_ref() {
            while let Ok(m) = rx.try_recv() {
                states.push(m);
            }
        }
        for m in states {
            match m {
                Mm::State(s) => {
                    if s == "active" && self.audio.is_none() {
                        self.audio_start();
                    }
                    self.call_state(&s, now);
                }
                Mm::Failed(why) => {
                    self.end(now, &format!("Emergency call failed: {why}"));
                    self.alarm = true;
                }
            }
        }
    }

    fn ims_event(&mut self, line: &str, now: f64) {
        let field = |k: &str| -> Option<String> {
            let at = line.find(&format!("\"{k}\""))? + k.len() + 2;
            let rest = line[at..].trim_start().strip_prefix(':')?.trim_start();
            if let Some(r) = rest.strip_prefix('"') {
                Some(r[..r.find('"')?].to_string())
            } else {
                Some(rest.chars().take_while(|c| c.is_ascii_digit() || *c == '-' || *c == '.').collect())
            }
        };
        match field("ev").as_deref() {
            Some("call") => {
                let id = field("id").and_then(|v| v.parse::<f64>().ok()).map(|v| v as i64);
                let out = field("dir").as_deref() == Some("out");
                if self.call_id.is_none() && out {
                    self.call_id = id;
                }
                if id.is_some() && id == self.call_id {
                    self.call_state(&field("state").unwrap_or_default(), now);
                }
            }
            Some("emergency") => self.msg = "Connecting to emergency services…".into(),
            Some("error") if field("fallback").as_deref() == Some("modem") => self.modem(),
            _ => {}
        }
    }

    // ---- touch ----

    fn keys(w: f64) -> Vec<((f64, f64, f64, f64), &'static str)> {
        const L: [&str; 12] = ["1", "2", "3", "4", "5", "6", "7", "8", "9", "⌫", "0", "call"];
        let x0 = (w - 3.0 * KEY_W - 2.0 * KEY_GAP) / 2.0;
        (0..12).map(|i| ((x0 + (i % 3) as f64 * (KEY_W + KEY_GAP), PAD_Y + (i / 3) as f64 * (KEY_H + KEY_GAP), KEY_W, KEY_H), L[i])).collect()
    }

    /// in a call: Speaker and Hang up, side by side
    fn call_keys(w: f64) -> [((f64, f64, f64, f64), &'static str); 2] {
        let (bw, bh, gap) = (220.0, 110.0, 24.0);
        let x0 = (w - 2.0 * bw - gap) / 2.0;
        let y = PAD_Y + 150.0;
        [((x0, y, bw, bh), "speaker"), ((x0 + bw + gap, y, bw, bh), "hangup")]
    }

    fn back_rect() -> (f64, f64, f64, f64) {
        (20.0, 70.0, 130.0, 54.0)
    }

    fn hit(r: (f64, f64, f64, f64), x: f64, y: f64) -> bool {
        x >= r.0 - 6.0 && x <= r.0 + r.2 + 6.0 && y >= r.1 - 6.0 && y <= r.1 + r.3 + 6.0
    }

    pub fn press(&mut self, w: f64, x: f64, y: f64) {
        self.pressed = if self.phase == Phase::Pad {
            Self::keys(w).iter().position(|(r, _)| Self::hit(*r, x, y))
        } else if self.in_call() {
            Self::call_keys(w).iter().position(|(r, _)| Self::hit(*r, x, y)).map(|i| 100 + i)
        } else {
            None
        };
    }

    pub fn release(&mut self, w: f64, x: f64, y: f64, now: f64) -> Act {
        let was = self.pressed.take();
        if self.in_call() {
            let keys = Self::call_keys(w);
            if let Some(i) = keys.iter().position(|(r, _)| Self::hit(*r, x, y)) {
                if was == Some(100 + i) {
                    match keys[i].1 {
                        "speaker" => self.toggle_speaker(),
                        _ => self.hang_up(now),
                    }
                }
            }
            return Act::None;
        }
        if Self::hit(Self::back_rect(), x, y) {
            return Act::Back;
        }
        if self.phase != Phase::Pad {
            return Act::None;
        }
        let keys = Self::keys(w);
        let Some(i) = keys.iter().position(|(r, _)| Self::hit(*r, x, y)) else { return Act::None };
        if was.is_some_and(|p| p != i) {
            return Act::None;
        }
        match keys[i].1 {
            "⌫" => self.backspace(),
            "call" => self.submit(now),
            d => self.type_char(d.chars().next().unwrap()),
        }
        Act::None
    }

    // ---- drawing ----

    pub fn draw(&self, cr: &Context, w: f64, h: f64, now: f64) {
        cr.set_source_rgb(0.03, 0.02, 0.05); // opaque: the PIN pane under it stays out of sight
        cr.rectangle(0.0, 0.0, w, h);
        let _ = cr.fill();

        if !self.in_call() {
            let (bx, by, bw, bh) = Self::back_rect();
            glass(cr, bx, by, bw, bh, false);
            font(cr, FONT, true, 22.0);
            text_draw(cr, "Back", bx + (bw - text_width(cr, "Back", 0.0)) / 2.0, baseline(cr, by, bh), 0.0, 0.9, 1.0, 2.0, 0.3);
        }
        font(cr, FONT, true, 26.0);
        set_rgb_a(cr, RED, 1.0);
        let title = "Emergency call";
        cr.move_to((w - text_width(cr, title, 0.0)) / 2.0, 108.0);
        let _ = cr.show_text(title);

        // the number, big
        font(cr, FONT, true, 54.0);
        let n = if self.number.is_empty() { " " } else { &self.number };
        text_draw(cr, n, (w - text_width(cr, n, 2.0)) / 2.0, 190.0, 2.0, 1.0, 1.0, 3.0, 0.4);

        // what's happening: the message, or the call's time
        let line = match self.phase {
            Phase::Active(t) => {
                let s = ((now - t) / 1000.0) as u64;
                format!("Connected {:02}:{:02}", s / 60, s % 60)
            }
            _ => self.msg.clone(),
        };
        font(cr, FONT, true, 20.0);
        let tw = text_width(cr, &line, 0.0);
        if self.alarm {
            cr.set_source_rgba(1.0, 0.55, 0.5, 1.0);
            cr.move_to((w - tw) / 2.0, 236.0);
            let _ = cr.show_text(&line);
        } else {
            text_draw(cr, &line, (w - tw) / 2.0, 236.0, 0.0, 0.85, 1.0, 2.0, 0.3);
        }

        if self.in_call() {
            for (i, ((x, y, bw, bh), what)) in Self::call_keys(w).into_iter().enumerate() {
                let lit = self.pressed == Some(100 + i) || (what == "speaker" && self.speaker);
                if what == "hangup" {
                    rounded_rect(cr, x, y, bw, bh, 26.0);
                    set_rgb_a(cr, RED, if lit { 0.75 } else { 1.0 });
                    let _ = cr.fill();
                } else {
                    glass(cr, x, y, bw, bh, lit);
                }
                font(cr, FONT, true, 30.0);
                let t = if what == "hangup" { "Hang up" } else { "Speaker" };
                text_draw(cr, t, x + (bw - text_width(cr, t, 0.0)) / 2.0, baseline(cr, y, bh), 0.0, 1.0, 1.0, 2.0, 0.3);
            }
            return;
        }
        let dim = self.phase != Phase::Pad;
        for (i, ((x, y, kw, kh), label)) in Self::keys(w).into_iter().enumerate() {
            let a = if dim { 0.35 } else { 1.0 };
            if label == "call" {
                rounded_rect(cr, x, y, kw, kh, 22.0);
                set_rgb_a(cr, GREEN, if self.pressed == Some(i) { 0.7 } else { a });
                let _ = cr.fill();
                cr.set_source_rgba(1.0, 1.0, 1.0, a);
                let sz = 44.0;
                svg_icon(cr, ICON_PHONE, x + (kw - sz) / 2.0, y + (kh - sz) / 2.0, sz, 2.2);
                continue;
            }
            glass(cr, x, y, kw, kh, self.pressed == Some(i));
            if label == "⌫" {
                cr.set_source_rgba(1.0, 1.0, 1.0, a);
                let sz = 44.0;
                svg_icon(cr, ICON_BACK, x + (kw - sz) / 2.0, y + (kh - sz) / 2.0, sz, 2.2);
            } else {
                font(cr, FONT, true, 40.0);
                text_draw(cr, label, x + (kw - text_width(cr, label, 0.0)) / 2.0, baseline(cr, y, kh), 0.0, a, 1.0, 2.0, 0.3);
            }
        }
    }
}

impl Drop for Sos {
    fn drop(&mut self) {
        self.audio_stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers() {
        assert!(is_emergency_in("911", ""));
        assert!(is_emergency_in("112", ""));
        assert!(!is_emergency_in("9110", ""));
        assert!(!is_emergency_in("411", ""));
        assert!(is_emergency_in("933", "933 0\n"));
        assert!(!is_emergency_in("933", "# 933\n"));
    }

    #[test]
    fn only_emergency_numbers_call() {
        let mut s = Sos::new();
        for c in "5551234".chars() {
            s.type_char(c);
        }
        s.submit(0.0);
        assert_eq!(s.phase, Phase::Pad);
        assert!(s.alarm);
        let mut s = Sos::new();
        for c in "12345678901".chars() {
            s.type_char(c);
        }
        assert_eq!(s.number.len(), 8);
    }

    #[test]
    fn events() {
        let mut s = Sos::new();
        s.phase = Phase::Calling;
        s.ims_event(r#"{"ev": "emergency", "state": "connecting"}"#, 0.0);
        assert!(s.msg.starts_with("Connecting"));
        s.ims_event(r#"{"ev": "call", "id": 1001, "state": "dialing", "dir": "out", "number": "911"}"#, 0.0);
        assert_eq!(s.call_id, Some(1001));
        // another call's events don't move ours
        s.ims_event(r#"{"ev": "call", "id": 3, "state": "ended", "dir": "in", "number": "5550100"}"#, 0.0);
        assert_eq!(s.phase, Phase::Calling);
        s.ims_event(r#"{"ev": "call", "id": 1001, "state": "active", "dir": "out", "number": "911"}"#, 5.0);
        assert_eq!(s.phase, Phase::Active(5.0));
        assert!(s.in_call());
        s.ims_event(r#"{"ev": "call", "id": 1001, "state": "ended", "dir": "out", "number": "911", "reason": "hung up"}"#, 9.0);
        assert_eq!(s.phase, Phase::Ended(9.0));
        s.poll(9.0 + ENDED_MS + 1.0);
        assert_eq!(s.phase, Phase::Pad);
    }
}
