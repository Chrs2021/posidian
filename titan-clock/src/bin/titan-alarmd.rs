//! titan-alarmd: rings the alarms (titan-alarmd.service; docs/desktop.md, "Clock").
//!
//! The next alarm is held on a timerfd on CLOCK_REALTIME_ALARM: the kernel's alarm timers
//! program the RTC (the MT6358's) before the phone suspends, so the alarm wakes it from deep
//! sleep, and the timer fires as it resumes. The timer is absolute and cancelled when the
//! clock is set (TFD_TIMER_CANCEL_ON_SET), and inotify follows the alarms' file (the app's
//! edits) and /etc/localtime (a new time zone): either way the next alarm is worked out again.
//!
//! Ringing:
//! - a userspace wakelock ("titan-alarm"), so titan-powerkey doesn't put the phone back to sleep
//!   (it checks them before suspending), and "on" into its FIFO, which lights the screen (it
//!   waits WAKE_WINDOW_S after a wake for that or the power key);
//! - RINGING (/run/titan-alarm) for the lock screen (titan-shell), which shows Snooze and Stop;
//!   the app (titan-clock) shows them too, and is started when the session isn't locked;
//! - the chime (chime.rs) made at start into SOUND and played with pw-play phrase after
//!   phrase, from quiet up to full over RAMP_S; a vibration with each phrase;
//! - it stops by itself after RING_MAX_S.
//!
//! Commands on CTL (/run/titan-alarm.sock, root only), a line each: `snooze`, `stop`, and
//! `test` (rings now, "Test alarm", without touching the alarms). A snooze is kept in STATE
//! until it rings. A one-time alarm turns itself off in ALARMS when it rings. An alarm the
//! phone woke for more than LATE_MAX_S late (it was off) is skipped.

use jiff::{Timestamp, Zoned, tz::TimeZone};
use std::{
    io::{Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            fs::{OpenOptionsExt, PermissionsExt},
            net::UnixListener,
        },
    },
    path::Path,
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};
use titan_clock::{
    alarms::{self, ALARMS, Alarm, CTL, DIR, RINGING, STATE, Snoozed},
    chime,
};

const FIFO: &str = "/run/titan-powerkey.ctl";
const LOCKED: &str = "/run/titan/locked";
const WAKE_LOCK: &str = "/sys/power/wake_lock";
const WAKE_UNLOCK: &str = "/sys/power/wake_unlock";
const LOCK_NAME: &str = "titan-alarm";
const SOUND: &str = "/run/titan-alarm.wav";
const APP: &str = "/usr/local/bin/titan-clock";
const RING_MAX_S: u64 = 10 * 60;
const LATE_MAX_S: i64 = 30 * 60;
/// the chime's volume (pw-play's) goes from RAMP_FROM to 1 over this long
const RAMP_S: f64 = 60.0;
const RAMP_FROM: f64 = 0.12;
/// with each phrase: on, off, on (ms)
const BUZZ: &str = "350,250,350";

fn log(msg: &str) {
    eprintln!("titan-alarmd: {msg}");
}

/// the phone's zone now: /etc/localtime's link (titan-timezone changes it), read each time
fn local_tz() -> TimeZone {
    if let Ok(p) = std::fs::read_link("/etc/localtime")
        && let Some(name) = p.to_str().and_then(|s| s.split("zoneinfo/").nth(1))
        && let Ok(tz) = TimeZone::get(name)
    {
        return tz;
    }
    TimeZone::system()
}

fn now() -> Zoned {
    Timestamp::now().to_zoned(local_tz())
}

// ---- the kernel's interfaces ----

struct TimerFd {
    fd: i32,
    alarm: bool,
}

impl TimerFd {
    /// CLOCK_REALTIME_ALARM (wakes the phone), else CLOCK_REALTIME (it doesn't)
    fn new() -> TimerFd {
        let fd = unsafe { libc::timerfd_create(libc::CLOCK_REALTIME_ALARM, libc::TFD_CLOEXEC | libc::TFD_NONBLOCK) };
        if fd >= 0 {
            return TimerFd { fd, alarm: true };
        }
        log(&format!("CLOCK_REALTIME_ALARM: {}: alarms won't wake the phone", std::io::Error::last_os_error()));
        let fd = unsafe { libc::timerfd_create(libc::CLOCK_REALTIME, libc::TFD_CLOEXEC | libc::TFD_NONBLOCK) };
        assert!(fd >= 0, "timerfd_create");
        TimerFd { fd, alarm: false }
    }

    /// at a Unix time (s); None disarms
    fn set(&self, at: Option<i64>) {
        let mut its: libc::itimerspec = unsafe { std::mem::zeroed() };
        if let Some(t) = at {
            its.it_value.tv_sec = t.max(1) as libc::time_t;
        }
        let r = unsafe { libc::timerfd_settime(self.fd, libc::TFD_TIMER_ABSTIME | libc::TFD_TIMER_CANCEL_ON_SET, &its, std::ptr::null_mut()) };
        if r != 0 {
            log(&format!("timerfd_settime: {}", std::io::Error::last_os_error()));
        }
    }

    /// Some(true) fired, Some(false) the clock was set (ECANCELED), None nothing
    fn read(&self) -> Option<bool> {
        let mut n = 0u64;
        let r = unsafe { libc::read(self.fd, &mut n as *mut u64 as *mut libc::c_void, 8) };
        if r == 8 {
            return Some(true);
        }
        match std::io::Error::last_os_error().raw_os_error() {
            Some(libc::ECANCELED) => Some(false),
            _ => None,
        }
    }
}

struct Inotify {
    fd: i32,
}

impl Inotify {
    fn new() -> Inotify {
        let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
        let i = Inotify { fd };
        i.watch(DIR, libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO | libc::IN_DELETE);
        i.watch("/etc", libc::IN_CREATE | libc::IN_MOVED_TO | libc::IN_DELETE | libc::IN_CLOSE_WRITE);
        i
    }

    fn watch(&self, path: &str, mask: u32) {
        let c = std::ffi::CString::new(path).unwrap();
        if unsafe { libc::inotify_add_watch(self.fd, c.as_ptr(), mask) } < 0 {
            log(&format!("inotify {path}: {}", std::io::Error::last_os_error()));
        }
    }

    /// whether an event named a file that matters (alarms.json, state.json, localtime)
    fn drain(&self) -> bool {
        let mut buf = [0u8; 4096];
        let mut hit = false;
        loop {
            let n = unsafe { libc::read(self.fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
            if n <= 0 {
                return hit;
            }
            let mut off = 0usize;
            let hdr = std::mem::size_of::<libc::inotify_event>();
            while off + hdr <= n as usize {
                let ev = unsafe { &*(buf.as_ptr().add(off) as *const libc::inotify_event) };
                let name_bytes = &buf[off + hdr..off + hdr + ev.len as usize];
                let name = String::from_utf8_lossy(name_bytes.split(|b| *b == 0).next().unwrap_or(&[]));
                if matches!(name.as_ref(), "alarms.json" | "state.json" | "localtime") {
                    hit = true;
                }
                off += hdr + ev.len as usize;
            }
        }
    }
}

fn poll(fds: &[i32], timeout_ms: i32) -> Vec<i32> {
    let mut p: Vec<libc::pollfd> = fds.iter().map(|&fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 }).collect();
    let r = unsafe { libc::poll(p.as_mut_ptr(), p.len() as libc::nfds_t, timeout_ms) };
    if r <= 0 {
        return Vec::new();
    }
    p.iter().filter(|x| x.revents != 0).map(|x| x.fd).collect()
}

fn wakelock(on: bool) {
    let _ = std::fs::write(if on { WAKE_LOCK } else { WAKE_UNLOCK }, LOCK_NAME);
}

/// titan-powerkey's FIFO: "on" lights the screen (only if it's there and someone reads it)
fn screen_on() {
    match std::fs::OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open(FIFO) {
        Ok(mut f) => {
            let _ = f.write_all(b"on\n");
        }
        Err(e) => log(&format!("{FIFO}: {e}")),
    }
}

fn spawn_quiet(c: &mut Command) -> Option<Child> {
    c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().ok()
}

// ---- ringing ----

struct Ring {
    alarm: Alarm,
    test: bool,
    since: Instant,
    stop: Arc<AtomicBool>,
    sound: Option<JoinHandle<()>>,
}

/// the chime, phrase after phrase, louder each time, until told to stop
fn sound_loop(stop: Arc<AtomicBool>) {
    let t0 = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        let v = (RAMP_FROM + (1.0 - RAMP_FROM) * t0.elapsed().as_secs_f64() / RAMP_S).min(1.0);
        let _ = spawn_quiet(Command::new("/usr/local/bin/titan-vibrate").arg(BUZZ));
        let child = spawn_quiet(titan_session::command("/usr/bin/pw-play").arg(format!("--volume={v:.3}")).arg(SOUND));
        let end = Instant::now() + Duration::from_secs_f64(chime::PHRASE_S + 0.3);
        let mut child = child;
        while Instant::now() < end && !stop.load(Ordering::Relaxed) {
            if let Some(c) = child.as_mut()
                && c.try_wait().ok().flatten().is_some()
            {
                child = None;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        if let Some(mut c) = child {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
    let _ = spawn_quiet(Command::new("/usr/local/bin/titan-vibrate").arg("stop"));
}

fn ringing_text(a: &Alarm) -> String {
    let clean = |s: &str| s.chars().filter(|c| !c.is_control()).take(60).collect::<String>();
    format!("ringing=1\nid={}\nlabel={}\ntime={}\nsnooze={}\nctl={CTL}\n", a.id, clean(&a.title()), a.time_text(), a.snooze)
}

struct Daemon {
    timer: TimerFd,
    ring: Option<Ring>,
    /// what the timer is set for: the alarm, when, whether it's a snooze
    planned: Option<(Alarm, i64, bool)>,
}

impl Daemon {
    /// work out the next alarm and set the timer for it
    fn plan(&mut self) {
        let list = alarms::load(Path::new(ALARMS));
        let st = alarms::load_state(Path::new(STATE));
        let now = now();
        let next = alarms::next_of(&list, st.snoozed.as_ref(), &now);
        let planned = next.map(|(a, z)| {
            let at = z.timestamp().as_second();
            let snooze = st.snoozed.as_ref().is_some_and(|s| s.id == a.id && s.at == at);
            (a, at, snooze)
        });
        if planned.as_ref().map(|p| (p.0.id, p.1)) != self.planned.as_ref().map(|p| (p.0.id, p.1)) {
            match &planned {
                Some((a, at, snooze)) => log(&format!(
                    "next: alarm {} at {}{}",
                    a.id,
                    Timestamp::from_second(*at).map(|t| t.to_zoned(now.time_zone().clone()).strftime("%a %H:%M %Z").to_string()).unwrap_or_default(),
                    if *snooze { " (snoozed)" } else { "" }
                )),
                None => log("no alarm set"),
            }
        }
        self.timer.set(planned.as_ref().map(|p| p.1));
        self.planned = planned;
    }

    /// the timer went off: ring what was planned, unless it's far too late
    fn fired(&mut self) {
        let Some((a, at, snooze)) = self.planned.take() else { return };
        let late = Timestamp::now().as_second() - at;
        if snooze {
            let mut st = alarms::load_state(Path::new(STATE));
            st.snoozed = None;
            let _ = alarms::save_state(Path::new(STATE), &st);
        } else if a.days.is_empty() {
            // once: it turns itself off
            let mut list = alarms::load(Path::new(ALARMS));
            if let Some(x) = list.iter_mut().find(|x| x.id == a.id) {
                x.enabled = false;
            }
            if let Err(e) = alarms::save(Path::new(ALARMS), &list) {
                log(&format!("{ALARMS}: {e}"));
            }
        }
        if late > LATE_MAX_S {
            log(&format!("alarm {} missed by {} min: not ringing", a.id, late / 60));
        } else {
            log(&format!("ringing alarm {}{}", a.id, if late > 5 { format!(" ({late} s late)") } else { String::new() }));
            self.start(a, false);
        }
        self.plan();
    }

    fn start(&mut self, a: Alarm, test: bool) {
        self.finish();
        wakelock(true);
        screen_on();
        if let Err(e) = std::fs::write(RINGING, ringing_text(&a)) {
            log(&format!("{RINGING}: {e}"));
        }
        // unlocked: the app shows Snooze and Stop (locked: the lock screen does)
        if !Path::new(LOCKED).exists() && Path::new(APP).exists() {
            // (when it's open already, this copy quits at once and the open one shows the
            // alarm); waited for, so it doesn't linger as a zombie
            if let Some(mut c) = spawn_quiet(
                titan_session::command(APP).arg("--ringing").env("TITAN_EDGE_TOP", "45"),
            ) {
                std::thread::spawn(move || {
                    let _ = c.wait();
                });
            }
        }
        let stop = Arc::new(AtomicBool::new(false));
        let s = stop.clone();
        let sound = std::thread::Builder::new().name("chime".into()).spawn(move || sound_loop(s)).ok();
        self.ring = Some(Ring { alarm: a, test, since: Instant::now(), stop, sound });
    }

    /// stop ringing (if it does)
    fn finish(&mut self) -> Option<Ring> {
        let mut r = self.ring.take()?;
        r.stop.store(true, Ordering::Relaxed);
        if let Some(h) = r.sound.take() {
            let _ = h.join();
        }
        let _ = std::fs::remove_file(RINGING);
        wakelock(false);
        Some(r)
    }

    fn command(&mut self, cmd: &str) {
        match cmd {
            "stop" => {
                if let Some(r) = self.finish() {
                    log(&format!("alarm {} stopped", r.alarm.id));
                }
            }
            "snooze" => {
                if let Some(r) = self.finish() {
                    let min = if r.alarm.snooze == 0 { alarms::SNOOZE_MIN } else { r.alarm.snooze };
                    if !r.test {
                        let mut st = alarms::load_state(Path::new(STATE));
                        st.snoozed = Some(Snoozed { id: r.alarm.id, at: Timestamp::now().as_second() + min as i64 * 60 });
                        if let Err(e) = alarms::save_state(Path::new(STATE), &st) {
                            log(&format!("{STATE}: {e}"));
                        }
                    }
                    log(&format!("alarm {} snoozed {min} min", r.alarm.id));
                    self.plan();
                }
            }
            "test" => {
                let mut a = Alarm::new(0, 0, 0);
                let now = now();
                a.hour = now.hour() as u8;
                a.minute = now.minute() as u8;
                a.label = "Test alarm".into();
                log("ringing a test alarm");
                self.start(a, true);
            }
            _ => {}
        }
    }
}

fn main() {
    let _ = std::fs::create_dir_all(DIR);
    if let Err(e) = std::fs::write(SOUND, chime::wav(&chime::phrase(0.9))) {
        log(&format!("{SOUND}: {e}"));
    }
    let _ = std::fs::remove_file(RINGING);
    wakelock(false);
    let _ = std::fs::remove_file(CTL);
    let listener = UnixListener::bind(CTL).expect("control socket");
    // the clock app and the lock screen, in the session (the titan group)
    let _ = titan_session::share(CTL, 0o660, 0o600);
    listener.set_nonblocking(true).expect("nonblocking");
    let ino = Inotify::new();
    let mut d = Daemon { timer: TimerFd::new(), ring: None, planned: None };
    log(&format!("started ({})", if d.timer.alarm { "wakes the phone" } else { "no wake alarms" }));
    d.plan();
    loop {
        let timeout = match &d.ring {
            Some(r) => (RING_MAX_S * 1000).saturating_sub(r.since.elapsed().as_millis() as u64).max(1) as i32,
            None => -1,
        };
        let ready = poll(&[d.timer.fd, ino.fd, listener.as_raw_fd()], timeout);
        if d.ring.as_ref().is_some_and(|r| r.since.elapsed().as_secs() >= RING_MAX_S) {
            log("rang long enough: stopping");
            d.finish();
        }
        if ready.contains(&d.timer.fd) {
            match d.timer.read() {
                Some(true) => d.fired(),
                Some(false) => {
                    log("the clock was set");
                    d.plan();
                }
                None => {}
            }
        }
        if ready.contains(&ino.fd) && ino.drain() {
            d.plan();
        }
        if ready.contains(&listener.as_raw_fd()) {
            while let Ok((mut c, _)) = listener.accept() {
                let _ = c.set_nonblocking(false);
                let _ = c.set_read_timeout(Some(Duration::from_secs(1)));
                let mut buf = [0u8; 128];
                let n = c.read(&mut buf).unwrap_or(0);
                for line in String::from_utf8_lossy(&buf[..n]).lines() {
                    d.command(line.trim());
                }
            }
        }
    }
}
