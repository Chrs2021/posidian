//! Do not disturb (docs/desktop.md, "Do not disturb"): one state for the whole phone, and the
//! rules every program that buzzes, rings or wakes the screen asks.
//!
//! The state is `/var/lib/titan-dnd/state` (key=value lines: `on=1`, `until=` a Unix time or 0
//! for "until turned off"), kept across reboots and written whole (a rename). While it's on:
//! - notifications (texts, chats, mail...) make no vibration or sound and don't wake the
//!   screen; they still arrive and still show (Home's pills, the lock screen's counts);
//! - calls still show, silently, without lighting the screen, except a **repeated call**: the
//!   same number calling again within 15 minutes rings as usual (someone who really needs you);
//! - alarms ring, and the phone's own feedback (taps, volume keys) stays.
//!
//! Repeated calls are recognised from `/run/titan-dnd/calls` (tmpfs: gone at boot), which keeps
//! only a hash of each number and when it rang, for an hour.

use std::{
    fs,
    io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub const STATE: &str = "/var/lib/titan-dnd/state";
pub const RUN: &str = "/run/titan-dnd";
/// a second call from the same number within this long rings through
pub const REPEAT_SECS: i64 = 15 * 60;
/// how long a call let through keeps ringing through (the dialer's repeated rings)
const RING_THROUGH_SECS: i64 = 3 * 60;

fn state_path() -> PathBuf {
    std::env::var_os("TITAN_DND_STATE").map(PathBuf::from).unwrap_or_else(|| STATE.into())
}

fn run_dir() -> PathBuf {
    std::env::var_os("TITAN_DND_RUN").map(PathBuf::from).unwrap_or_else(|| RUN.into())
}

pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct State {
    pub on: bool,
    /// when it ends by itself (Unix seconds); 0: when it's turned off
    pub until: i64,
}

impl State {
    /// on now (an `until` that has passed counts as off)
    pub fn active_at(&self, t: i64) -> bool {
        self.on && (self.until == 0 || t < self.until)
    }
}

pub fn read() -> State {
    let text = fs::read_to_string(state_path()).unwrap_or_default();
    let mut s = State::default();
    for line in text.lines() {
        match line.split_once('=') {
            Some(("on", v)) => s.on = v.trim() == "1",
            Some(("until", v)) => s.until = v.trim().parse().unwrap_or(0),
            _ => {}
        }
    }
    s
}

pub fn active() -> bool {
    read().active_at(now())
}

fn write_atomic(p: &Path, data: &str) -> io::Result<()> {
    if let Some(d) = p.parent() {
        fs::create_dir_all(d)?;
    }
    let tmp = p.with_extension("tmp");
    fs::write(&tmp, data)?;
    fs::rename(&tmp, p)
}

/// turn it on (until a Unix time, or 0: until turned off) or off
pub fn set(on: bool, until: i64) -> io::Result<()> {
    write_atomic(&state_path(), &format!("on={}\nuntil={}\n", on as u8, if on { until } else { 0 }))
}

/// what a buzz, a ring or a lit screen is for
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum For {
    /// the phone's own feedback (a tap, a key): always
    Ui,
    /// a message arriving
    Notification,
    /// an incoming call ringing
    Call,
    /// an alarm: always
    Alarm,
}

impl For {
    pub fn parse(s: &str) -> Option<For> {
        Some(match s {
            "ui" => For::Ui,
            "notification" | "notify" => For::Notification,
            "call" => For::Call,
            "alarm" => For::Alarm,
            _ => return None,
        })
    }
}

/// whether it may buzz, ring or wake the screen now
pub fn allows(f: For) -> bool {
    match f {
        For::Ui | For::Alarm => true,
        For::Notification => !active(),
        For::Call => !active() || ring_through(now()),
    }
}

fn ring_through(t: i64) -> bool {
    fs::read_to_string(run_dir().join("ring-through")).ok().and_then(|s| s.trim().parse::<i64>().ok()).is_some_and(|at| t - at >= 0 && t - at < RING_THROUGH_SECS)
}

/// a number's hash (FNV-1a over its digits, so "+1 555..." and "1555..." match): the numbers
/// themselves are never kept
pub fn number_hash(number: &str) -> u64 {
    let digits: String = number.chars().filter(|c| c.is_ascii_digit()).collect();
    // the last 10 digits: with or without the country code
    let tail = &digits[digits.len().saturating_sub(10)..];
    tail.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3))
}

/// an incoming call starts ringing: remember it; whether it may ring (DND off, or the same
/// number rang within REPEAT_SECS). Unknown numbers (hidden) never count as repeated.
pub fn note_call(number: &str) -> bool {
    note_call_at(number, now())
}

pub fn note_call_at(number: &str, t: i64) -> bool {
    let dir = run_dir();
    let log = dir.join("calls");
    let known = number.chars().any(|c| c.is_ascii_digit());
    let h = number_hash(number);
    let mut lines: Vec<(i64, u64)> = fs::read_to_string(&log)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let (a, b) = l.split_once(' ')?;
            Some((a.parse().ok()?, u64::from_str_radix(b, 16).ok()?))
        })
        .filter(|(at, _)| t - at < 3600)
        .collect();
    // the same call noted twice (both of its sources) isn't a repeat: an earlier ring, 30 s apart
    let repeated = known && lines.iter().any(|(at, x)| *x == h && t - at >= 30 && t - at < REPEAT_SECS);
    if known && !lines.iter().any(|(at, x)| *x == h && t - at < 30) {
        lines.push((t, h));
    }
    let _ = fs::create_dir_all(&dir);
    let _ = write_atomic(&log, &lines.iter().map(|(a, b)| format!("{a} {b:x}\n")).collect::<String>());
    if repeated {
        let _ = write_atomic(&dir.join("ring-through"), &t.to_string());
    }
    !read().active_at(t) || repeated
}

// ---- local time, for "until 07:00" ----

#[repr(C)]
#[derive(Default)]
struct Tm {
    sec: i32,
    min: i32,
    hour: i32,
    mday: i32,
    mon: i32,
    year: i32,
    wday: i32,
    yday: i32,
    isdst: i32,
    gmtoff: i64,
    zone: usize,
}

unsafe extern "C" {
    fn localtime_r(t: *const i64, tm: *mut Tm) -> *mut Tm;
    fn mktime(tm: *mut Tm) -> i64;
}

/// the next time the clock reads HH:MM (today, or tomorrow if it's passed)
pub fn next_clock(hour: u32, minute: u32) -> i64 {
    let t = now();
    let mut tm = Tm::default();
    unsafe { localtime_r(&t, &mut tm) };
    tm.hour = hour as i32;
    tm.min = minute as i32;
    tm.sec = 0;
    tm.isdst = -1;
    let mut at = unsafe { mktime(&mut tm) };
    if at <= t {
        tm.mday += 1;
        tm.isdst = -1;
        at = unsafe { mktime(&mut tm) };
    }
    at
}

/// "until 07:00" or "" for a state
pub fn until_text(s: &State) -> String {
    if !s.active_at(now()) || s.until == 0 {
        return String::new();
    }
    let mut tm = Tm::default();
    unsafe { localtime_r(&s.until, &mut tm) };
    format!("until {:02}:{:02}", tm.hour, tm.min)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(name: &str) {
        let d = std::env::temp_dir().join(format!("titan-dnd-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        unsafe {
            std::env::set_var("TITAN_DND_STATE", d.join("state"));
            std::env::set_var("TITAN_DND_RUN", d.join("run"));
        }
    }

    #[test]
    fn rules() {
        setup("rules");
        assert!(allows(For::Notification) && allows(For::Call));
        set(true, 0).unwrap();
        assert!(active());
        assert!(!allows(For::Notification) && !allows(For::Call));
        assert!(allows(For::Alarm) && allows(For::Ui));
        // an until in the past is off
        set(true, now() - 5).unwrap();
        assert!(!active() && allows(For::Notification));
        set(true, now() + 60).unwrap();
        assert!(active());
        set(false, 0).unwrap();
        assert!(!active());

        // repeated calls (the env is per process: one test does it all)
        set(true, 0).unwrap();
        let t = 1_000_000;
        assert!(!note_call_at("+1 (555) 010-0100", t), "a first call stays silent");
        assert!(!note_call_at("5550100100", t + 10), "the same call from its other source isn't a repeat");
        assert!(!note_call_at("5550100999", t + 120), "another number isn't a repeat");
        assert!(note_call_at("15550100100", t + 300), "the same number again within 15 minutes rings");
        assert!(ring_through(t + 310));
        assert!(!ring_through(t + 300 + RING_THROUGH_SECS));
        assert!(!note_call_at("", t + 400) && !note_call_at("", t + 500), "hidden numbers never ring through");
        assert!(!note_call_at("5550100777", t), "");
        assert!(!note_call_at("5550100777", t + REPEAT_SECS + 60), "too long after");
        // nothing but hashes is kept
        let log = fs::read_to_string(run_dir().join("calls")).unwrap();
        assert!(!log.contains("555"), "{log}");
        set(false, 0).unwrap();
    }

    #[test]
    fn clock() {
        let a = next_clock(7, 0);
        assert!(a > now() && a - now() <= 24 * 3600 + 3600);
    }
}
