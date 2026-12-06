//! The vibration motor for apps (titan_vibrator.py's, in Rust; titan-vibrate is the command).
//!
//! pulse(ms) starts one pulse and returns at once. On 4.14 that is MediaTek's vibrator LED
//! (/sys/class/leds/vibrator: duration, then activate). On Linux 6.12 it is upstream's
//! regulator-haptic, an input device with force feedback: a rumble effect of that length is
//! uploaded (EVIOCSFF) and played (an EV_FF event). An effect lives as long as the file that
//! uploaded it, so the device stays open for the life of the program, with one effect reused.

use std::{cell::RefCell, fs, io::Write, os::fd::AsRawFd};

const LED: &str = "/sys/class/leds/vibrator/";
const FF_NAME: &str = "regulator-haptic";
const FF_RUMBLE: u16 = 0x50;
const EV_FF: u16 = 0x15;
const EVIOCSFF: libc::c_ulong = 0x4030_4580; // _IOW('E', 0x80, struct ff_effect), 48 bytes on arm64

thread_local! {
    static DEV: RefCell<Option<(fs::File, i16)>> = const { RefCell::new(None) };
}

fn ff_device() -> Option<String> {
    let mut names: Vec<String> = fs::read_dir("/sys/class/input").ok()?.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names.into_iter().find_map(|n| {
        let name = fs::read_to_string(format!("/sys/class/input/{n}/device/name")).ok()?;
        (n.starts_with("event") && name.trim() == FF_NAME).then(|| format!("/dev/input/{n}"))
    })
}

/// one pulse of ms milliseconds (at most 15 s); errors are ignored
pub fn pulse(ms: u32) {
    let ms = ms.clamp(1, 15000);
    if std::path::Path::new(LED).is_dir() {
        let _ = fs::write(format!("{LED}duration"), ms.to_string());
        let _ = fs::write(format!("{LED}activate"), "1");
        return;
    }
    DEV.with(|d| {
        let mut d = d.borrow_mut();
        if d.is_none() {
            let Some(dev) = ff_device() else { return };
            let Ok(f) = fs::OpenOptions::new().read(true).write(true).open(dev) else { return };
            *d = Some((f, -1));
        }
        let Some((f, id)) = d.as_mut() else { return };
        // struct ff_effect: type, id, direction, trigger (2 x u16), replay (length, delay),
        // padding, the rumble magnitudes (strong, weak), the union's rest
        let mut eff = [0u8; 48];
        eff[0..2].copy_from_slice(&FF_RUMBLE.to_le_bytes());
        eff[2..4].copy_from_slice(&id.to_le_bytes());
        eff[10..12].copy_from_slice(&(ms as u16).to_le_bytes());
        eff[16..18].copy_from_slice(&0xffffu16.to_le_bytes());
        eff[18..20].copy_from_slice(&0xffffu16.to_le_bytes());
        if unsafe { libc::ioctl(f.as_raw_fd(), EVIOCSFF, eff.as_mut_ptr()) } < 0 {
            return;
        }
        *id = i16::from_le_bytes([eff[2], eff[3]]);
        // struct input_event: timeval (2 x 8), type, code, value
        let mut ev = [0u8; 24];
        ev[16..18].copy_from_slice(&EV_FF.to_le_bytes());
        ev[18..20].copy_from_slice(&(*id as u16).to_le_bytes());
        ev[20..24].copy_from_slice(&1i32.to_le_bytes());
        let _ = f.write_all(&ev);
    });
}
