//! titan-kbd: keyboard backlight for the Titan Pocket.
//!
//!   titan-kbd daemon     light the keys while typing (titan-kbd.service)
//!   titan-kbd toggle     switch the backlight feature on/off
//!   titan-kbd on|off     same, explicitly
//!   titan-kbd status     print the settings
//!   titan-kbd level N    light at level N (1-16) for 3 s (daemon stopped)
//!
//! The daemon owns GPIO 159 (see backlight.rs). It reads key presses from
//! every keyboard (any input device with letter keys), lights the backlight
//! at the configured brightness and switches it off `timeout` seconds after
//! the last key (timeout 0: on whenever the screen is on). While the screen
//! is off (titan-powerkey creates /run/titan/screen.off) it stays dark.
//! Settings live in /var/lib/titan-input/input.ini ([backlight]); a change
//! is picked up at once (inotify) and shown by lighting the keys.

mod backlight;
mod config;

use backlight::Backlight;
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd};
use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, Instant};

const SCREEN_OFF_FLAG: &str = "/run/titan/screen.off";
const KEY_A: u16 = 30;
const EV_KEY: u16 = 1;
const EVENT_SIZE: usize = 24; // struct input_event on 64-bit

// inotify / poll / scheduling, from libc
const IN_CLOSE_WRITE: u32 = 0x08;
const IN_MOVED_TO: u32 = 0x80;
const IN_CREATE: u32 = 0x100;
const IN_DELETE: u32 = 0x200;
const IN_MOVED_FROM: u32 = 0x40;
const IN_NONBLOCK: i32 = 0o4000;
const POLLIN: i16 = 1;
const SCHED_FIFO: i64 = 1;
// musl's sched_setscheduler() always fails with ENOSYS; use the syscall
const SYS_SCHED_SETSCHEDULER: i64 = 119; // aarch64

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}

extern "C" {
    fn inotify_init1(flags: i32) -> i32;
    fn inotify_add_watch(fd: i32, path: *const u8, mask: u32) -> i32;
    fn poll(fds: *mut PollFd, n: u64, timeout_ms: i32) -> i32;
    fn syscall(number: i64, ...) -> i64;
}

/// /dev/input/eventN devices that have letter keys (the keyboard)
fn keyboards() -> Vec<File> {
    let mut found = Vec::new();
    let Ok(dir) = fs::read_dir("/sys/class/input") else { return found };
    let mut names: Vec<String> = dir
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("event"))
        .collect();
    names.sort();
    for name in names {
        let caps = fs::read_to_string(format!("/sys/class/input/{name}/device/capabilities/key"))
            .unwrap_or_default();
        // bitmap of 64-bit words, most significant first
        let words: Vec<u64> = caps
            .split_whitespace()
            .rev()
            .filter_map(|w| u64::from_str_radix(w, 16).ok())
            .collect();
        let (idx, bit) = ((KEY_A / 64) as usize, KEY_A % 64);
        if words.get(idx).is_some_and(|w| w >> bit & 1 == 1) {
            match File::open(format!("/dev/input/{name}")) {
                Ok(f) => {
                    let dev = fs::read_to_string(format!("/sys/class/input/{name}/device/name"))
                        .unwrap_or_default();
                    eprintln!("titan-kbd: keyboard /dev/input/{name} ({})", dev.trim());
                    found.push(f);
                }
                Err(e) => eprintln!("titan-kbd: /dev/input/{name}: {e}"),
            }
        }
    }
    found
}

fn watch(fd: i32, dir: &str, mask: u32) {
    let _ = fs::create_dir_all(dir);
    let path = format!("{dir}\0");
    if unsafe { inotify_add_watch(fd, path.as_ptr(), mask) } < 0 {
        eprintln!("titan-kbd: cannot watch {dir}: {}", io::Error::last_os_error());
    }
}

fn daemon() -> Result<(), String> {
    // short pulses must not be stretched by preemption (see backlight.rs)
    let prio: i32 = 20;
    if unsafe { syscall(SYS_SCHED_SETSCHEDULER, 0i64, SCHED_FIFO, &prio as *const i32) } < 0 {
        eprintln!("titan-kbd: SCHED_FIFO: {}", io::Error::last_os_error());
    }
    let mut light = Backlight::open().map_err(|e| format!("GPIO 159: {e}"))?;
    let mut kbds = keyboards();
    if kbds.is_empty() {
        return Err("no keyboard found".into());
    }
    let ino = unsafe { inotify_init1(IN_NONBLOCK) };
    if ino < 0 {
        return Err(format!("inotify: {}", io::Error::last_os_error()));
    }
    watch(ino, config::DIR, IN_CLOSE_WRITE | IN_MOVED_TO);
    watch(ino, "/run/titan", IN_CREATE | IN_DELETE | IN_MOVED_TO | IN_MOVED_FROM);
    let mut ino_file = unsafe { File::from_raw_fd(ino) };

    let mut cfg = config::load();
    let mut screen_on = !Path::new(SCREEN_OFF_FLAG).exists();
    let mut last_key = Instant::now();
    let mut buf = [0u8; EVENT_SIZE * 64];
    // light up once at start, as a sign of life (and to show the level)
    let mut want_on = cfg.enabled && screen_on;
    eprintln!(
        "titan-kbd: enabled={} brightness={} timeout={}s",
        cfg.enabled, cfg.brightness, cfg.timeout_s
    );

    loop {
        // apply the wanted state
        if want_on {
            light.set(cfg.brightness).map_err(|e| format!("GPIO: {e}"))?;
        } else {
            light.off().map_err(|e| format!("GPIO: {e}"))?;
        }

        // sleep until a key, a file change, or the timeout
        let timeout_ms = if light.level() != 0 && cfg.timeout_s > 0 {
            let end = last_key + Duration::from_secs(cfg.timeout_s as u64);
            end.saturating_duration_since(Instant::now()).as_millis().min(i32::MAX as u128) as i32
        } else {
            -1
        };
        let mut fds: Vec<PollFd> = std::iter::once(ino)
            .chain(kbds.iter().map(|k| k.as_raw_fd()))
            .map(|fd| PollFd { fd, events: POLLIN, revents: 0 })
            .collect();
        let n = unsafe { poll(fds.as_mut_ptr(), fds.len() as u64, timeout_ms) };
        if n < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(format!("poll: {e}"));
        }

        if n == 0 {
            // timed out: idle long enough
            want_on = false;
            continue;
        }

        // settings or screen state changed
        if fds[0].revents & POLLIN != 0 {
            let mut ibuf = [0u8; 4096];
            let _ = ino_file.read(&mut ibuf);
            let new = config::load();
            let new_screen = !Path::new(SCREEN_OFF_FLAG).exists();
            if new != cfg {
                eprintln!(
                    "titan-kbd: enabled={} brightness={} timeout={}s",
                    new.enabled, new.brightness, new.timeout_s
                );
                cfg = new;
                // show the new setting
                last_key = Instant::now();
                want_on = cfg.enabled && new_screen;
            }
            if new_screen != screen_on {
                screen_on = new_screen;
                last_key = Instant::now();
                want_on = cfg.enabled && screen_on && cfg.timeout_s == 0;
            }
        }

        // key presses
        let mut lost = false;
        for (i, k) in kbds.iter_mut().enumerate() {
            if fds[i + 1].revents == 0 {
                continue;
            }
            match k.read(&mut buf) {
                Ok(len) => {
                    let pressed = buf[..len].chunks_exact(EVENT_SIZE).any(|ev| {
                        let typ = u16::from_ne_bytes([ev[16], ev[17]]);
                        let value = i32::from_ne_bytes([ev[20], ev[21], ev[22], ev[23]]);
                        typ == EV_KEY && (value == 1 || value == 2)
                    });
                    if pressed {
                        last_key = Instant::now();
                        want_on = cfg.enabled && screen_on;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(_) => lost = true,
            }
        }
        if lost {
            eprintln!("titan-kbd: keyboard went away, rescanning");
            std::thread::sleep(Duration::from_secs(1));
            kbds = keyboards();
            if kbds.is_empty() {
                return Err("no keyboard found".into());
            }
        }
        if cfg.timeout_s == 0 {
            want_on = cfg.enabled && screen_on;
        }
    }
}

fn set_enabled(on: bool) -> Result<(), String> {
    config::set("backlight", "enabled", if on { "true" } else { "false" })
        .map_err(|e| format!("{}: {e}", config::path()))
}

fn run(args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str).unwrap_or("") {
        "daemon" => daemon(),
        "toggle" => set_enabled(!config::load().enabled),
        "on" => set_enabled(true),
        "off" => set_enabled(false),
        "status" => {
            let c = config::load();
            println!("enabled    {}", c.enabled);
            println!("brightness {} of {}", c.brightness, backlight::LEVELS);
            println!("timeout    {} s{}", c.timeout_s, if c.timeout_s == 0 { " (on while the screen is on)" } else { "" });
            Ok(())
        }
        "level" => {
            let n: u8 = args.get(1).and_then(|v| v.parse().ok()).ok_or("level 1-16")?;
            let mut light = Backlight::open().map_err(|e| format!("GPIO 159 (is the daemon running?): {e}"))?;
            light.set(n).map_err(|e| e.to_string())?;
            std::thread::sleep(Duration::from_secs(3));
            light.off().map_err(|e| e.to_string())
        }
        _ => Err("usage: titan-kbd daemon|toggle|on|off|status|level N".into()),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("titan-kbd: {e}");
            ExitCode::FAILURE
        }
    }
}
