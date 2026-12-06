//! Input settings shared by the Input panel (titan-input), the compositor
//! (repeat rate, shortcuts) and this daemon (backlight):
//!
//!   /var/lib/titan-input/input.ini
//!     [backlight]
//!     enabled=true
//!     brightness=10     ; 1 dimmest .. 16 brightest
//!     timeout=5         ; seconds after the last key press; 0 = on while the screen is on

use std::fs;
use std::io;
use std::path::Path;

pub const DIR: &str = "/var/lib/titan-input";
pub const FILE: &str = "input.ini";

pub fn path() -> String {
    format!("{DIR}/{FILE}")
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Backlight {
    pub enabled: bool,
    pub brightness: u8,
    pub timeout_s: u32,
}

impl Default for Backlight {
    fn default() -> Self {
        Backlight { enabled: true, brightness: 10, timeout_s: 5 }
    }
}

/// value of `key` in `[section]` (last one wins), comments stripped
fn get(text: &str, section: &str, key: &str) -> Option<String> {
    let mut cur = String::new();
    let mut found = None;
    for line in text.lines() {
        let line = line.split(['#', ';']).next().unwrap_or("").trim();
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            cur = name.trim().to_string();
        } else if cur == section {
            if let Some((k, v)) = line.split_once('=') {
                if k.trim() == key {
                    found = Some(v.trim().to_string());
                }
            }
        }
    }
    found
}

pub fn load() -> Backlight {
    let mut b = Backlight::default();
    let Ok(text) = fs::read_to_string(path()) else { return b };
    if let Some(v) = get(&text, "backlight", "enabled") {
        b.enabled = matches!(v.as_str(), "true" | "1" | "yes" | "on");
    }
    if let Some(v) = get(&text, "backlight", "brightness").and_then(|v| v.parse::<u8>().ok()) {
        b.brightness = v.clamp(1, crate::backlight::LEVELS);
    }
    if let Some(v) = get(&text, "backlight", "timeout").and_then(|v| v.parse::<u32>().ok()) {
        b.timeout_s = v.min(3600);
    }
    b
}

/// set `key=value` in `[section]`, adding the section or key if missing;
/// written atomically so readers never see a partial file
pub fn set(section: &str, key: &str, value: &str) -> io::Result<()> {
    let text = fs::read_to_string(path()).unwrap_or_default();
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut seen_section = false;
    let mut done = false;
    for line in text.lines() {
        let bare = line.trim();
        if let Some(name) = bare.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            if cur == section && !done {
                out.push(format!("{key}={value}"));
                done = true;
            }
            cur = name.trim().to_string();
            seen_section |= cur == section;
        } else if cur == section && !done {
            if let Some((k, _)) = bare.split_once('=') {
                if k.trim() == key {
                    out.push(format!("{key}={value}"));
                    done = true;
                    continue;
                }
            }
        }
        out.push(line.to_string());
    }
    if !done {
        if !seen_section {
            if out.last().is_some_and(|l| !l.trim().is_empty()) {
                out.push(String::new());
            }
            out.push(format!("[{section}]"));
        }
        out.push(format!("{key}={value}"));
    }
    fs::create_dir_all(Path::new(DIR))?;
    let tmp = format!("{}.tmp", path());
    fs::write(&tmp, out.join("\n") + "\n")?;
    fs::rename(&tmp, path())
}
