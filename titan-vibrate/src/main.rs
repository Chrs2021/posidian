//! titan-vibrate: the vibration motor of the Titan Pocket.
//!
//!   titan-vibrate                 a short tick
//!   titan-vibrate MS              one pulse of MS milliseconds
//!   titan-vibrate ON,OFF,ON,...   a pattern: pulse, pause, pulse, ... (ms)
//!   titan-vibrate NAME            tick, click, double, heartbeat, notify, long
//!   titan-vibrate stop            stop a pulse in progress
//!   titan-vibrate --for KIND ...  what it's for (ui, notification, call, alarm): Do not disturb
//!                                 (titan-dnd) silences notification and call buzzes; without
//!                                 --for it's the phone's own feedback and always buzzes
//!
//! The motor hangs off the MT6358 PMIC's VIBR LDO, driven by MediaTek's
//! vibrator driver through the LED class (/sys/class/leds/vibrator):
//! `duration` takes milliseconds, writing 1 to `activate` starts a pulse
//! that a kernel timer ends, and `activate` reads 1 while it runs. The
//! driver stretches pulses shorter than the device tree's vib_timer (25 ms)
//! to 25 ms and caps them at 15 s. The strength (vib_vol, the LDO voltage)
//! is fixed by the device tree. Patterns are timed here; the command
//! returns when the pattern is done.
//!
//! On Linux 6.12 the LDO is upstream's regulator-haptic, an input device
//! with force feedback ("regulator-haptic", FF_RUMBLE): a pulse is a rumble
//! effect of that length, uploaded (EVIOCSFF) and played (an EV_FF event).
//! An effect lives as long as the file that uploaded it, so the command
//! holds the device until its pattern ends, and `stop` ends the other
//! titan-vibrate processes.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::process::ExitCode;
use std::thread::sleep;
use std::time::Duration;

const DIR: &str = "/sys/class/leds/vibrator";
const MAX_MS: u64 = 15000;
const FF_NAME: &str = "regulator-haptic";
const FF_RUMBLE: u16 = 0x50;
const EV_FF: u16 = 0x15;
const EVIOCSFF: u64 = 0x4030_4580; // _IOW('E', 0x80, struct ff_effect), 48 bytes on arm64
const SIGTERM: i32 = 15;

extern "C" {
    fn ioctl(fd: i32, request: u64, ...) -> i32;
    fn kill(pid: i32, sig: i32) -> i32;
    fn getpid() -> i32;
}

fn write(attr: &str, value: &str) -> Result<(), String> {
    fs::write(format!("{DIR}/{attr}"), value).map_err(|e| format!("{DIR}/{attr}: {e}"))
}

/// /dev/input/eventN of the force-feedback motor (Linux 6.12)
fn ff_device() -> Option<String> {
    for e in fs::read_dir("/sys/class/input").ok()?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with("event")
            && fs::read_to_string(e.path().join("device/name")).is_ok_and(|n| n.trim() == FF_NAME)
        {
            return Some(format!("/dev/input/{name}"));
        }
    }
    None
}

enum Motor {
    Led,
    Ff { dev: File, id: i16 },
}

impl Motor {
    fn open() -> Result<Motor, String> {
        if fs::metadata(DIR).is_ok() {
            return Ok(Motor::Led);
        }
        let path = ff_device().ok_or("no vibration motor (LED or force feedback)")?;
        let dev = OpenOptions::new().read(true).write(true).open(&path).map_err(|e| format!("{path}: {e}"))?;
        Ok(Motor::Ff { dev, id: -1 })
    }

    fn pulse(&mut self, ms: u64) -> Result<(), String> {
        let ms = ms.min(MAX_MS);
        match self {
            Motor::Led => {
                write("duration", &ms.to_string())?;
                write("activate", "1")
            }
            Motor::Ff { dev, id } => {
                // struct ff_effect: type, id, direction, trigger (2 x u16),
                // replay (length, delay), padding, then the union (rumble:
                // strong, weak magnitude) padded to 32 bytes
                let mut eff = [0u8; 48];
                eff[0..2].copy_from_slice(&FF_RUMBLE.to_ne_bytes());
                eff[2..4].copy_from_slice(&id.to_ne_bytes());
                eff[10..12].copy_from_slice(&(ms as u16).to_ne_bytes());
                eff[16..18].copy_from_slice(&0xffffu16.to_ne_bytes());
                eff[18..20].copy_from_slice(&0xffffu16.to_ne_bytes());
                // SAFETY: the kernel reads 48 bytes and writes the id back
                if unsafe { ioctl(dev.as_raw_fd(), EVIOCSFF, eff.as_mut_ptr()) } < 0 {
                    return Err(format!("upload effect: {}", std::io::Error::last_os_error()));
                }
                *id = i16::from_ne_bytes([eff[2], eff[3]]);
                // struct input_event: timeval (2 x 64 bits), type, code, value
                let mut ev = [0u8; 24];
                ev[16..18].copy_from_slice(&EV_FF.to_ne_bytes());
                ev[18..20].copy_from_slice(&(*id as u16).to_ne_bytes());
                ev[20..24].copy_from_slice(&1i32.to_ne_bytes());
                dev.write_all(&ev).map_err(|e| format!("play effect: {e}"))
            }
        }
    }
}

/// on, off, on, ... in ms
fn play(pattern: &[u64]) -> Result<(), String> {
    let mut motor = Motor::open()?;
    for (i, &ms) in pattern.iter().enumerate() {
        if i % 2 == 0 {
            if ms > 0 {
                motor.pulse(ms)?;
            }
        }
        sleep(Duration::from_millis(ms.min(MAX_MS)));
    }
    Ok(())
}

/// the LED's pulse, or (force feedback) the other titan-vibrate processes
fn stop() -> Result<(), String> {
    if fs::metadata(DIR).is_ok() {
        return write("activate", "0");
    }
    // SAFETY: plain system calls
    let me = unsafe { getpid() };
    for e in fs::read_dir("/proc").map_err(|e| format!("/proc: {e}"))?.flatten() {
        let Ok(pid) = e.file_name().to_string_lossy().parse::<i32>() else { continue };
        if pid != me && fs::read_to_string(e.path().join("comm")).is_ok_and(|c| c.trim() == "titan-vibrate") {
            unsafe { kill(pid, SIGTERM) };
        }
    }
    Ok(())
}

fn named(name: &str) -> Option<&'static [u64]> {
    Some(match name {
        "tick" => &[25],
        "click" => &[40],
        "double" => &[60, 120, 60],
        "heartbeat" => &[80, 120, 120, 600, 80, 120, 120],
        "notify" => &[150, 150, 150],
        "long" => &[1000],
        _ => return None,
    })
}

fn usage() -> ExitCode {
    eprintln!("usage: titan-vibrate [--for ui|notification|call|alarm] [MS | ON,OFF,ON,... | tick|click|double|heartbeat|notify|long | stop]");
    ExitCode::from(2)
}

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--for") {
        let Some(kind) = args.get(1).and_then(|k| titan_dnd::For::parse(k)) else { return usage() };
        args.drain(..2);
        if !titan_dnd::allows(kind) {
            return ExitCode::SUCCESS; // Do not disturb: quietly nothing
        }
    }
    let arg = args.first().map(String::as_str).unwrap_or("tick");
    if args.len() > 1 || arg == "-h" || arg == "--help" {
        return usage();
    }
    let result = if arg == "stop" {
        stop()
    } else if let Some(p) = named(arg) {
        play(p)
    } else {
        match arg.split(',').map(|s| s.trim().parse::<u64>()).collect::<Result<Vec<_>, _>>() {
            Ok(p) if !p.is_empty() => play(&p),
            _ => return usage(),
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("titan-vibrate: {e}");
            ExitCode::FAILURE
        }
    }
}
