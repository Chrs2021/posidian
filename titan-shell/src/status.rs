//! What the top bar shows, read where the Weston panel reads it (docs/desktop.md, "Top bar
//! indicators"): the cell's bars from /run/titan-signal (titan-signal; absent while the modem is
//! off), Wi-Fi from wpa_supplicant's control socket (STATUS, then SIGNAL_POLL's RSSI: -55, -66,
//! -77 dBm for 4, 3, 2 bars), a VPN from an interface that is up with DEVTYPE=wireguard, the
//! headphones from the jack's input switches (SW_HEADPHONE_INSERT or SW_LINEOUT_INSERT,
//! EVIOCGSW), the battery from the first power supply of type Battery with a real capacity
//! (charging while USB or AC is online), the volume from the shared level file, and Do not
//! disturb from titan-dnd's state.
//!
//! TITAN_SHELL_STATUS="cell=3,wifi=4,vpn=1,hp=1,bat=87,chg=1,dnd=1" holds them (screenshots; cell=off,
//! bat=none: missing).

use std::{
    fs,
    os::{fd::AsRawFd, unix::net::UnixDatagram},
    path::Path,
    time::Duration,
};

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Status {
    /// 0-4, None while the modem is off
    pub cell: Option<u8>,
    /// 0 not connected, 1-4 bars
    pub wifi: u8,
    pub vpn: bool,
    pub headphones: bool,
    /// percent, and whether it's charging; None without a battery
    pub battery: Option<(u8, bool)>,
    /// Do not disturb is on (titan-dnd)
    pub dnd: bool,
}

fn read(p: impl AsRef<Path>) -> Option<String> {
    fs::read_to_string(p).ok().map(|s| s.trim().to_string())
}

pub fn cell() -> Option<u8> {
    read("/run/titan-signal")?.parse().ok()
}

/// one request on wpa_supplicant's control socket
pub fn wpa(iface: &str, cmd: &str) -> String {
    let me = format!("/tmp/titan-shell-wpa-{}", std::process::id());
    let _ = fs::remove_file(&me);
    let answer = (|| {
        let s = UnixDatagram::bind(&me).ok()?;
        s.set_read_timeout(Some(Duration::from_millis(500))).ok()?;
        s.connect(format!("/run/wpa_supplicant/{iface}")).ok()?;
        s.send(cmd.as_bytes()).ok()?;
        let mut b = [0u8; 4096];
        let n = s.recv(&mut b).ok()?;
        Some(String::from_utf8_lossy(&b[..n]).to_string())
    })();
    let _ = fs::remove_file(&me);
    answer.unwrap_or_default()
}

pub fn wifi() -> u8 {
    if !wpa("wlan0", "STATUS").contains("wpa_state=COMPLETED") {
        return 0;
    }
    for line in wpa("wlan0", "SIGNAL_POLL").lines() {
        if let Some(rssi) = line.strip_prefix("RSSI=").and_then(|v| v.parse::<i32>().ok()) {
            return if rssi >= -55 {
                4
            } else if rssi >= -66 {
                3
            } else if rssi >= -77 {
                2
            } else {
                1
            };
        }
    }
    1
}

pub fn vpn() -> bool {
    let Ok(rd) = fs::read_dir("/sys/class/net") else { return false };
    rd.flatten().any(|e| {
        let d = e.path();
        read(d.join("uevent")).is_some_and(|u| u.contains("DEVTYPE=wireguard"))
            && read(d.join("flags")).and_then(|f| i64::from_str_radix(f.trim_start_matches("0x"), 16).ok()).is_some_and(|f| f & 1 != 0)
    })
}

/// the jack's switches: headphones or line out in
pub fn headphones() -> bool {
    const SW_BYTES: libc::c_ulong = 2;
    const EVIOCGSW: libc::c_ulong = (2 << 30) | (SW_BYTES << 16) | ((b'E' as libc::c_ulong) << 8) | 0x1b;
    let Ok(rd) = fs::read_dir("/sys/class/input") else { return false };
    let mut events: Vec<String> = rd.flatten().map(|e| e.file_name().to_string_lossy().to_string()).filter(|n| n.starts_with("event")).collect();
    events.sort();
    for e in events {
        let Some(name) = read(format!("/sys/class/input/{e}/device/name")) else { continue };
        if !name.contains("Jack") && !name.contains("ACCDET") {
            continue;
        }
        let Ok(f) = fs::OpenOptions::new().read(true).open(format!("/dev/input/{e}")) else { continue };
        let mut bits = [0u8; SW_BYTES as usize];
        if unsafe { libc::ioctl(f.as_raw_fd(), EVIOCGSW as _, bits.as_mut_ptr()) } < 0 {
            continue;
        }
        let v = u16::from_le_bytes(bits);
        return v & (1 << 2) != 0 || v & (1 << 6) != 0; // SW_HEADPHONE_INSERT, SW_LINEOUT_INSERT
    }
    false
}

pub fn battery() -> Option<(u8, bool)> {
    let mut level = None;
    let mut charging = false;
    let mut supplies: Vec<_> = fs::read_dir("/sys/class/power_supply").ok()?.flatten().map(|e| e.path()).collect();
    supplies.sort();
    for d in supplies {
        match read(d.join("type")).as_deref() {
            Some("Battery") => {
                if level.is_none()
                    && let Some(c) = read(d.join("capacity")).and_then(|c| c.parse::<i32>().ok())
                    && (0..=100).contains(&c)
                {
                    level = Some(c as u8);
                    charging |= read(d.join("status")).as_deref() == Some("Charging");
                }
            }
            Some("USB" | "Mains") => charging |= read(d.join("online")).as_deref() == Some("1"),
            _ => {}
        }
    }
    level.map(|l| (l, charging))
}

/// everything, or what TITAN_SHELL_STATUS holds (TITAN_SHELL_TEST_STATUS, the Python test
/// panel's, too)
pub fn read_status() -> Status {
    if let Ok(held) = std::env::var("TITAN_SHELL_STATUS").or_else(|_| std::env::var("TITAN_SHELL_TEST_STATUS")) {
        let kv: std::collections::HashMap<&str, &str> = held.split(',').filter_map(|p| p.split_once('=')).collect();
        let bat = kv.get("bat").and_then(|v| v.parse().ok());
        return Status {
            cell: kv.get("cell").and_then(|v| v.parse().ok()),
            wifi: kv.get("wifi").and_then(|v| v.parse().ok()).unwrap_or(0),
            vpn: kv.get("vpn") == Some(&"1"),
            headphones: kv.get("hp") == Some(&"1"),
            battery: bat.map(|b| (b, kv.get("chg") == Some(&"1"))),
            dnd: kv.get("dnd") == Some(&"1"),
        };
    }
    Status { cell: cell(), wifi: wifi(), vpn: vpn(), headphones: headphones(), battery: battery(), dnd: titan_dnd::active() }
}

/// The shared volume: the level file the volume keys, the Sound app and titan-speakerd keep
/// (/var/lib/titan-audio/volume, 0..224 = 100 %; 0 mutes) and whose output it is
/// (volume.output: "headphones", else the speaker)
/// (TITAN_SHELL_VOLUME_DIR overrides the directory, for tests)
pub fn volume_dir() -> String {
    std::env::var("TITAN_SHELL_VOLUME_DIR").unwrap_or_else(|_| "/var/lib/titan-audio".into())
}
pub const VOLUME_MAX: f64 = 224.0;

pub fn volume() -> Option<(f64, bool)> {
    let dir = volume_dir();
    let level: f64 = read(format!("{dir}/volume"))?.parse().ok()?;
    let headphones = read(format!("{dir}/volume.output")).as_deref() == Some("headphones");
    Some(((level / VOLUME_MAX * 100.0).clamp(0.0, 100.0), headphones))
}
