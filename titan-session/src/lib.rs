//! The session's user, for the services that run as root (docs/desktop.md, "The session user").
//!
//! The desktop (titan-comp, the shell, the apps) runs as an ordinary user whose name is set per
//! device (`userspace/debian/devices/<device>.conf`, `pocket` on the Titan Pocket) and written
//! to `/etc/default/titan-session` (`TITAN_USER=...`). The services stay root; they use this
//! to find that user's runtime directory (PipeWire, the Wayland socket) and home (Pictures),
//! to start programs in the session as that user, and to open a socket or file to the `titan`
//! group, which the user is in.
//!
//! With no such file, or `TITAN_USER=root`, everything is as it was: root's session, `/root`,
//! `/run/user/0`.

use std::ffi::{CStr, CString};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

pub const CONFIG: &str = "/etc/default/titan-session";
/// the group that may use the services' sockets and the shared state (`/run/titan`, ...)
pub const GROUP: &str = "titan";
/// files the session writes for the services (flags, requests, its sockets)
pub const RUN: &str = "/run/titan";
/// the compositor's socket name in the runtime directory (titan-comp.service)
pub const WAYLAND_DISPLAY: &str = "wayland-1";

#[derive(Debug, Clone, PartialEq)]
pub struct User {
    pub name: String,
    pub uid: u32,
    pub gid: u32,
    pub home: PathBuf,
    /// its supplementary groups, the primary one included
    pub groups: Vec<u32>,
}

/// `TITAN_USER` from the config text: None for root or none given
fn parse(text: &str) -> Option<String> {
    let v = text.lines().map(str::trim).filter(|l| !l.starts_with('#')).find_map(|l| l.strip_prefix("TITAN_USER="))?;
    let v = v.trim().trim_matches(|c| c == '"' || c == '\'');
    (!v.is_empty() && v != "root").then(|| v.to_string())
}

fn lookup(name: &str) -> Option<User> {
    let c = CString::new(name).ok()?;
    let mut pw: libc::passwd = unsafe { std::mem::zeroed() };
    let mut buf = vec![0 as libc::c_char; 16384];
    let mut out: *mut libc::passwd = std::ptr::null_mut();
    let r = unsafe { libc::getpwnam_r(c.as_ptr(), &mut pw, buf.as_mut_ptr(), buf.len(), &mut out) };
    if r != 0 || out.is_null() {
        return None;
    }
    let home = PathBuf::from(unsafe { CStr::from_ptr(pw.pw_dir) }.to_string_lossy().into_owned());
    let mut n: libc::c_int = 64;
    let mut groups = vec![0 as libc::gid_t; n as usize];
    loop {
        let r = unsafe { libc::getgrouplist(c.as_ptr(), pw.pw_gid, groups.as_mut_ptr(), &mut n) };
        if r >= 0 {
            groups.truncate(n as usize);
            break;
        }
        groups.resize(n.max(groups.len() as i32 * 2) as usize, 0);
    }
    Some(User { name: name.to_string(), uid: pw.pw_uid, gid: pw.pw_gid, home, groups })
}

/// the session's user, looked up once; None means root's session
pub fn user() -> Option<&'static User> {
    static USER: OnceLock<Option<User>> = OnceLock::new();
    USER.get_or_init(|| parse(&std::fs::read_to_string(CONFIG).ok()?).and_then(|n| lookup(&n))).as_ref()
}

pub fn uid() -> u32 {
    user().map_or(0, |u| u.uid)
}

/// its runtime directory: PipeWire's and the compositor's sockets
pub fn runtime_dir() -> PathBuf {
    PathBuf::from(format!("/run/user/{}", uid()))
}

pub fn home() -> PathBuf {
    user().map_or_else(|| PathBuf::from("/root"), |u| u.home.clone())
}

/// A program to run in the session: as its user (when we're root and it isn't), with its
/// home, runtime directory and Wayland display, and nothing else of ours in the environment
/// but PATH and LANG.
pub fn command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut c = Command::new(program);
    c.env_clear();
    for k in ["PATH", "LANG", "TZ"] {
        if let Some(v) = std::env::var_os(k) {
            c.env(k, v);
        }
    }
    if std::env::var_os("PATH").is_none() {
        c.env("PATH", "/usr/local/bin:/usr/bin:/bin");
    }
    c.env("HOME", home()).env("XDG_RUNTIME_DIR", runtime_dir()).env("WAYLAND_DISPLAY", WAYLAND_DISPLAY);
    if let Some(u) = user() {
        c.env("USER", &u.name).env("LOGNAME", &u.name);
        if unsafe { libc::geteuid() } == 0 {
            let (uid, gid, groups) = (u.uid, u.gid, u.groups.clone());
            c.current_dir(&u.home);
            // groups, group, user, in that order, in the child (all async-signal-safe)
            unsafe {
                c.pre_exec(move || {
                    if libc::setgroups(groups.len(), groups.as_ptr()) != 0 || libc::setgid(gid) != 0 || libc::setuid(uid) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
    }
    c
}

/// Run this program again as root, through sudo, when we aren't root: the session's user may,
/// without a password, run the few programs in `/etc/sudoers.d/titan` (the radios, the
/// backlight, the SD card's USB sharing, AirDrop). Returns only if that couldn't be done; the
/// program then goes on and fails where it needs root.
pub fn elevate() {
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let Ok(exe) = std::env::current_exe() else { return };
    let err = Command::new("sudo").arg("-n").arg("--").arg(exe).args(std::env::args_os().skip(1)).exec();
    eprintln!("sudo: {err}");
}

/// A command that needs root, from the session: through `sudo -n` when we aren't root (it
/// must be in `/etc/sudoers.d/titan`)
pub fn as_root(program: &str) -> Command {
    if unsafe { libc::geteuid() } == 0 {
        Command::new(program)
    } else {
        let mut c = Command::new("sudo");
        c.arg("-n").arg("--").arg(program);
        c
    }
}

/// the titan group's id
pub fn group_id() -> Option<u32> {
    let c = CString::new(GROUP).ok()?;
    let mut gr: libc::group = unsafe { std::mem::zeroed() };
    let mut buf = vec![0 as libc::c_char; 16384];
    let mut out: *mut libc::group = std::ptr::null_mut();
    let r = unsafe { libc::getgrnam_r(c.as_ptr(), &mut gr, buf.as_mut_ptr(), buf.len(), &mut out) };
    (r == 0 && !out.is_null()).then_some(gr.gr_gid)
}

/// Open a socket, FIFO or file of ours to the titan group: group titan, `mode` (0o660 for
/// read and write). Without the group (root's session) it gets `fallback` instead, as before.
pub fn share(path: impl AsRef<Path>, mode: u32, fallback: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let path = path.as_ref();
    match group_id() {
        Some(g) => {
            std::os::unix::fs::chown(path, None, Some(g))?;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        }
        None => std::fs::set_permissions(path, std::fs::Permissions::from_mode(fallback)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config() {
        assert_eq!(parse("# the session\nTITAN_USER=pocket\n"), Some("pocket".into()));
        assert_eq!(parse("TITAN_USER=\"pocket\""), Some("pocket".into()));
        assert_eq!(parse("TITAN_USER=root"), None);
        assert_eq!(parse("TITAN_USER="), None);
        assert_eq!(parse("#TITAN_USER=pocket"), None);
        assert_eq!(parse(""), None);
    }

    #[test]
    fn root_lookup() {
        let u = lookup("root").unwrap();
        assert_eq!((u.uid, u.gid, u.home.as_path()), (0, 0, Path::new("/root")));
        assert!(u.groups.contains(&0));
        assert!(lookup("no-such-user-here").is_none());
    }
}
