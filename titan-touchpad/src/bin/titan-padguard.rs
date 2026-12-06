//! titan-padguard: watches the keyboard touchpad for phantom touches (guard.rs) and re-baselines
//! its controller when it has them, by rebinding its driver: the RMI4 probe resets the chip,
//! which takes a new baseline with nothing on it, and configures it again
//! (docs/drivers/touchpad.md, "Phantom touches"). The input device goes away and comes back as
//! the same event node; titan-comp's libinput follows it (udev) and turns tapping off again.
//!
//! It reads the device alongside everyone else (no grab), at most 6 rebinds in 10 minutes and
//! 30 s apart; each is logged with the ghost's spot. TITAN_TOUCHPAD names another device.

use std::{
    fs::{self, File},
    io::Read,
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};
use titan_touchpad::{
    guard::{Detector, Limiter},
    pad::{self, Tracker},
};

/// the event node's i2c device ("1-0020") and its driver's directory in sysfs
fn i2c_client(event: &Path) -> Option<(String, PathBuf)> {
    let node = event.file_name()?.to_str()?;
    let dev = fs::canonicalize(format!("/sys/class/input/{node}/device")).ok()?;
    let client = dev.ancestors().find(|a| {
        a.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
            n.split_once('-').is_some_and(|(bus, addr)| bus.parse::<u32>().is_ok() && addr.len() == 4 && u16::from_str_radix(addr, 16).is_ok())
        })
    })?;
    let driver = fs::canonicalize(client.join("driver")).ok()?;
    Some((client.file_name()?.to_str()?.to_string(), driver))
}

fn rebind(client: &str, driver: &Path) -> std::io::Result<()> {
    fs::write(driver.join("unbind"), client)?;
    thread::sleep(Duration::from_millis(500));
    fs::write(driver.join("bind"), client)
}

fn main() {
    let start = Instant::now();
    let mut limiter = Limiter::default();
    let mut held_back = false;
    loop {
        let Some((path, name)) = pad::find_device() else {
            thread::sleep(Duration::from_secs(5));
            continue;
        };
        let Some((client, driver)) = i2c_client(&path) else {
            eprintln!("titan-padguard: {}: not an i2c device", path.display());
            thread::sleep(Duration::from_secs(60));
            continue;
        };
        let mut f = match File::open(&path) {
            Ok(f) => f,
            Err(e) => {
                eprintln!("titan-padguard: {}: {e}", path.display());
                thread::sleep(Duration::from_secs(5));
                continue;
            }
        };
        let g = pad::geometry(f.as_raw_fd());
        eprintln!("titan-padguard: watching {name} ({}, {client})", path.display());
        let mut tracker = Tracker::new(g);
        let mut detector = Detector::default();
        let mut buf = [0u8; 24 * 64];
        let haunted = 'read: loop {
            let n = match f.read(&mut buf) {
                Ok(0) | Err(_) => break 'read None,
                Ok(n) => n,
            };
            for ev in buf[..n].chunks_exact(24) {
                let (time, kind, code, value) = pad::parse_event(ev);
                let Some(frame) = tracker.feed(time, kind, code, value) else { continue };
                if !detector.feed(&frame, &g) {
                    continue;
                }
                let now = start.elapsed().as_secs_f64();
                if limiter.allowed(now) {
                    held_back = false;
                    break 'read detector.spot();
                }
                if !held_back {
                    eprintln!("titan-padguard: phantom touch at {:?}, but re-baselined too often lately: waiting", detector.spot());
                    held_back = true;
                }
                detector.reset();
            }
        };
        drop(f);
        match haunted {
            Some(spot) => {
                limiter.record(start.elapsed().as_secs_f64());
                match rebind(&client, &driver) {
                    Ok(()) => eprintln!("titan-padguard: phantom touch at {spot:?}: re-baselined (driver rebound)"),
                    Err(e) => eprintln!("titan-padguard: rebinding {client}: {e}"),
                }
                thread::sleep(Duration::from_secs(2)); // the probe takes ~0.35 s; the node comes back
            }
            None => thread::sleep(Duration::from_secs(1)), // the device went away
        }
    }
}
