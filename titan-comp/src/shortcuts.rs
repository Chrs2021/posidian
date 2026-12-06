//! titan-input's keyboard settings, as Weston's shell applied them (titan_input_load in
//! titan-weston.patch): /var/lib/titan-input/input.ini (TITAN_COMP_INPUT_CONFIG names another),
//!
//!     [keyboard]  repeat-rate=40  repeat-delay=400
//!     [shortcut]  key=20  modifiers=127  command=foot      (one section per shortcut)
//!     [touchpad]  scroll=true  speed=1.0  ...              (pad.rs: lean to scroll)
//!
//! Keys are evdev codes. A shortcut fires when its key goes down while exactly its modifiers are
//! held (raw keys, so Sym, Fn and Alt work as modifiers); that key never reaches the app, press
//! or release. The command runs in its own session (sh -c), with this compositor's
//! WAYLAND_DISPLAY. Without settings (or with values out of range) the repeat is weston.ini's
//! [keyboard] repeat-rate and repeat-delay, else Weston's 40/s after 400 ms. The file is watched
//! (inotify on its directory): titan-input's changes apply at once. No shortcuts run while the
//! screen is off.

use std::{
    collections::HashSet,
    io::Read,
    os::{
        fd::{FromRawFd, OwnedFd},
        unix::process::CommandExt,
    },
    path::PathBuf,
};

use smithay::reexports::calloop::{Interest, Mode, PostAction, generic::Generic};

use crate::Comp;

struct Shortcut {
    key: u32,
    mods: HashSet<u32>,
    command: String,
}

#[derive(Default)]
pub struct Shortcuts {
    list: Vec<Shortcut>,
    /// evdev codes down now (as this compositor saw them)
    held: HashSet<u32>,
    /// keys whose press ran a shortcut: their release is swallowed too
    swallowed: HashSet<u32>,
}

fn path() -> PathBuf {
    std::env::var("TITAN_COMP_INPUT_CONFIG").unwrap_or_else(|_| "/var/lib/titan-input/input.ini".into()).into()
}

/// (section, key, value) for each key=value line
fn ini(text: &str) -> Vec<(usize, String, String, String)> {
    let mut out = Vec::new();
    let (mut n, mut section) = (0, String::new());
    for line in text.lines().map(str::trim) {
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            n += 1;
            section = line[1..line.len() - 1].trim().to_string();
        } else if let Some((k, v)) = line.split_once('=') {
            out.push((n, section.clone(), k.trim().to_string(), v.trim().to_string()));
        }
    }
    out
}

fn keys(s: &str) -> Option<HashSet<u32>> {
    s.split([',', ' ']).filter(|x| !x.is_empty()).map(|x| x.parse::<u32>().ok().filter(|v| (1..=0x2ff).contains(v))).collect()
}

/// weston.ini's [keyboard] repeat, else Weston's defaults
fn base_repeat() -> (i32, i32) {
    let dir = std::env::var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".config"));
    let text = std::fs::read_to_string(dir.join("weston.ini"))
        .or_else(|_| std::fs::read_to_string("/etc/xdg/weston/weston.ini"))
        .unwrap_or_default();
    let (mut rate, mut delay) = (40, 400);
    for (_, sec, k, v) in ini(&text) {
        if sec == "keyboard" {
            match k.as_str() {
                "repeat-rate" => rate = v.parse().unwrap_or(rate),
                "repeat-delay" => delay = v.parse().unwrap_or(delay),
                _ => {}
            }
        }
    }
    (rate, delay)
}

impl Comp {
    /// read the settings (again) and apply them
    pub fn shortcuts_load(&mut self) {
        let text = std::fs::read_to_string(path()).unwrap_or_default();
        let entries = ini(&text);
        let (mut rate, mut delay) = base_repeat();
        let mut list = Vec::new();
        let sections: HashSet<usize> = entries.iter().filter(|e| e.1 == "shortcut").map(|e| e.0).collect();
        for n in sections {
            let get = |k: &str| entries.iter().find(|e| e.0 == n && e.2 == k).map(|e| e.3.clone());
            let (Some(key), Some(command)) = (get("key").and_then(|v| v.parse::<u32>().ok()), get("command")) else { continue };
            let Some(mods) = keys(&get("modifiers").unwrap_or_default()) else { continue };
            if !command.is_empty() {
                list.push(Shortcut { key, mods, command });
            }
        }
        let r = entries.iter().find(|e| e.1 == "keyboard" && e.2 == "repeat-rate").and_then(|e| e.3.parse::<i32>().ok());
        let d = entries.iter().find(|e| e.1 == "keyboard" && e.2 == "repeat-delay").and_then(|e| e.3.parse::<i32>().ok());
        if let (Some(rr), Some(dd)) = (r.or(Some(rate)), d.or(Some(delay)))
            && (0..=100).contains(&rr)
            && (50..=2000).contains(&dd)
        {
            (rate, delay) = (rr, dd);
        }
        if let Some(k) = self.seat.get_keyboard() {
            k.change_repeat_info(rate, delay);
        }
        self.pad.stick.settings = crate::pad::Settings::from_keys(entries.iter().filter(|e| e.1 == "touchpad").map(|e| (e.2.as_str(), e.3.as_str())));
        tracing::info!("input settings: repeat {rate}/s after {delay} ms, {} shortcuts, touchpad {:?}", list.len(), self.pad.stick.settings);
        self.shortcuts.list = list;
    }

    /// load, and follow the file (main.rs)
    pub fn shortcuts_init(&mut self) {
        self.shortcuts_load();
        let p = path();
        let Some(dir) = p.parent().map(|d| d.to_path_buf()) else { return };
        let _ = std::fs::create_dir_all(&dir);
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if fd < 0 {
            return;
        }
        let c = std::ffi::CString::new(dir.as_os_str().as_encoded_bytes()).unwrap();
        let mask = libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO | libc::IN_CREATE | libc::IN_DELETE;
        if unsafe { libc::inotify_add_watch(fd, c.as_ptr(), mask) } < 0 {
            tracing::warn!("inotify {}: {}", dir.display(), std::io::Error::last_os_error());
            unsafe { libc::close(fd) };
            return;
        }
        let file = std::fs::File::from(unsafe { OwnedFd::from_raw_fd(fd) });
        let _ = self.handle.insert_source(Generic::new(file, Interest::READ, Mode::Level), |_, f, state: &mut Comp| {
            let mut buf = [0u8; 4096];
            while matches!(unsafe { f.get_mut() }.read(&mut buf), Ok(n) if n > 0) {}
            state.shortcuts_load();
            Ok(PostAction::Continue)
        });
    }

    /// A key (evdev code) went down or up: whether it's a shortcut's (kept from the app). A
    /// press runs the shortcut whose key it is when exactly its modifiers are held.
    pub fn shortcut_key(&mut self, code: u32, pressed: bool) -> bool {
        let sc = &mut self.shortcuts;
        if !pressed {
            sc.held.remove(&code);
            return sc.swallowed.remove(&code);
        }
        let before = sc.held.clone();
        sc.held.insert(code);
        if self.screen.off {
            return false;
        }
        let Some(s) = sc.list.iter().find(|s| s.key == code && s.mods == before) else { return false };
        tracing::info!("shortcut: {}", s.command);
        let mut c = std::process::Command::new("/bin/sh");
        c.arg("-c").arg(&s.command).stdin(std::process::Stdio::null());
        unsafe {
            c.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        match c.spawn() {
            Ok(mut child) => {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
            }
            Err(e) => tracing::warn!("shortcut {}: {e}", s.command),
        }
        sc.swallowed.insert(code);
        true
    }
}
