//! titan-brightness: screen brightness for the Titan Pocket.
//!
//!   titan-brightness              print the level (1-100 %)
//!   titan-brightness set N        set and remember the level
//!   titan-brightness up|down [N]  step it (default 10)
//!   titan-brightness apply        re-apply the saved level (boot, screen on)
//!
//! The level is kept in /var/lib/titan-display/brightness (the Display app
//! watches it). The screen is dimmed by the display PWM (DISP_PWM0, through
//! /sys/class/leds/lcd-backlight, 0-255 scaled to a 10-bit high time) feeding
//! the MT6370 backlight driver, and on this board the PWM is **inverted**:
//! a longer high time is darker, 255 is black. The bootloader leaves about
//! 12 % duty (lcd 31), the normal brightness. The level maps to luminance on
//! a perceptual curve with a floor, so 1 % is dim but never black.
//!
//! One write was seen not to reach the hardware, so the PWM register is read
//! back through /dev/mem and the write retried if needed.
//!
//! On Linux 6.12 there is no lcd-backlight LED: upstream pwm-backlight
//! (/sys/class/backlight/backlight, 0-1023) sets the same high time
//! directly, so the level is written there with the same mapping.

use std::fs::{self, OpenOptions};
use std::os::fd::AsRawFd;
use std::process::ExitCode;
use std::thread::sleep;
use std::time::Duration;

const STATE_DIR: &str = "/var/lib/titan-display";
const STATE: &str = "/var/lib/titan-display/brightness";
const LED: &str = "/sys/class/leds/lcd-backlight/brightness";
const BL: &str = "/sys/class/backlight/backlight/brightness"; // Linux 6.12
const DEFAULT: u32 = 93; // ~ the bootloader's level (lcd 31)
const STEP: u32 = 10;

// luminance = FLOOR + (1 - FLOOR) * (level/100)^GAMMA; duty = 1 - luminance
const FLOOR: f64 = 0.03;
const GAMMA: f64 = 1.8;
const LED_MIN: u32 = 1; // 0 would switch the PWM off
const LED_MAX: u32 = 250; // 255 is black

// DISP_PWM0 CON_1: period in [9:0], high time in [28:16]
const PWM_BASE: i64 = 0x1100_e000;
const PWM_CON_1: usize = 0x1c;

extern "C" {
    fn mmap(addr: *mut u8, len: usize, prot: i32, flags: i32, fd: i32, off: i64) -> *mut u8;
    fn munmap(addr: *mut u8, len: usize) -> i32;
}

fn read_level() -> u32 {
    fs::read_to_string(STATE)
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .map(|v: u32| v.clamp(1, 100))
        .unwrap_or(DEFAULT)
}

fn save_level(level: u32) -> Result<(), String> {
    fs::create_dir_all(STATE_DIR).map_err(|e| format!("{STATE_DIR}: {e}"))?;
    let tmp = format!("{STATE}.tmp");
    fs::write(&tmp, format!("{level}\n")).map_err(|e| format!("{tmp}: {e}"))?;
    fs::rename(&tmp, STATE).map_err(|e| format!("{STATE}: {e}"))
}

/// lcd-backlight value (inverted PWM) for a level in percent
fn led_value(level: u32) -> u32 {
    let lum = FLOOR + (1.0 - FLOOR) * (level as f64 / 100.0).powf(GAMMA);
    (((1.0 - lum) * 255.0).round() as u32).clamp(LED_MIN, LED_MAX)
}

/// the PWM high time the hardware has now (None: can't read /dev/mem)
fn pwm_high() -> Option<u32> {
    let f = OpenOptions::new().read(true).open("/dev/mem").ok()?;
    let p = unsafe { mmap(std::ptr::null_mut(), 4096, 1, 1, f.as_raw_fd(), PWM_BASE) };
    if p as isize == -1 {
        return None;
    }
    let v = unsafe { std::ptr::read_volatile(p.add(PWM_CON_1) as *const u32) };
    unsafe { munmap(p, 4096) };
    Some((v >> 16) & 0x1fff)
}

fn write_led(v: u32) -> Result<(), String> {
    fs::write(LED, format!("{v}\n")).map_err(|e| format!("{LED}: {e}"))
}

fn apply(level: u32) -> Result<(), String> {
    let v = led_value(level);
    let want = (1023 * v + 127) / 255; // what the LED driver programs
    if !std::path::Path::new(LED).exists() {
        return fs::write(BL, format!("{want}\n")).map_err(|e| format!("{BL}: {e}"));
    }
    for attempt in 0..3 {
        if attempt > 0 {
            // the LED driver skips a write equal to its cached value:
            // step away and back to force it through
            write_led(if v > LED_MIN { v - 1 } else { v + 1 })?;
            sleep(Duration::from_millis(30));
        }
        write_led(v)?;
        sleep(Duration::from_millis(50));
        match pwm_high() {
            Some(h) if h != want => continue,
            _ => return Ok(()),
        }
    }
    Err(format!("the backlight did not take value {v} (PWM high time {:?}, want {want})", pwm_high()))
}

fn run(args: &[String]) -> Result<(), String> {
    let arg = |i: usize, default: u32| -> Result<u32, String> {
        match args.get(i) {
            Some(s) => s.parse().map_err(|_| format!("not a number: {s}")),
            None => Ok(default),
        }
    };
    let set = |level: u32| -> Result<(), String> {
        let level = level.clamp(1, 100);
        apply(level)?;
        save_level(level)?;
        println!("{level}");
        Ok(())
    };
    match args.first().map(String::as_str).unwrap_or("get") {
        "get" => {
            println!("{}", read_level());
            Ok(())
        }
        "set" => set(args.get(1).ok_or("usage: titan-brightness set 1-100")?.parse()
            .map_err(|_| "usage: titan-brightness set 1-100".to_string())?),
        "up" => set(read_level().saturating_add(arg(1, STEP)?)),
        "down" => set(read_level().saturating_sub(arg(1, STEP)?).max(1)),
        "apply" => apply(read_level()),
        _ => Err("usage: titan-brightness [get|set N|up [N]|down [N]|apply]".into()),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("titan-brightness: {e}");
            ExitCode::FAILURE
        }
    }
}
