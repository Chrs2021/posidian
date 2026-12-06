//! titan-setup-ssh: the first-boot setup's developer step, as root (sudoers.d/titan lets the
//! session's user run it without a password; private/titan-setup.md).
//!
//!     titan-setup-ssh status   {"active", "enabled", "keys", "open"} as JSON
//!     titan-setup-ssh add      the public keys on stdin into root's authorized_keys (and the
//!                              session user's, if it has none), then SSH on (enabled, started)
//!     titan-setup-ssh off      SSH off: stopped and disabled
//!
//! A passwordless way to add a root key is a way to root, so `add` and `off` work once, on a
//! fresh phone only: not after titan-migrate, not once root has a key, not once either has run
//! (SSH_CLOSED, which only root can write or remove). After that SSH is the owner's business,
//! as root over SSH.

use std::io::Read;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::process::{Command, Stdio};
use titan_setup::{MIGRATED, ROOT_KEYS, SSH_CLOSED, at, count_keys, now_secs, parse_keys};

const UNIT: &str = "ssh.service";

fn systemctl(args: &[&str]) -> bool {
    Command::new("systemctl").args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
}

fn root_keys(root: &Path) -> usize {
    count_keys(&std::fs::read_to_string(at(root, ROOT_KEYS)).unwrap_or_default())
}

/// whether the step may still be taken here
fn open(root: &Path) -> Result<(), String> {
    if at(root, SSH_CLOSED).exists() {
        return Err("the developer step was already taken".into());
    }
    if at(root, MIGRATED).exists() {
        return Err("this phone came over from the classic root".into());
    }
    if root_keys(root) > 0 {
        return Err("root already has SSH keys".into());
    }
    Ok(())
}

fn close(root: &Path, what: &str) -> std::io::Result<()> {
    std::fs::write(at(root, SSH_CLOSED), format!("{what} {}\n", now_secs()))
}

/// a file of keys, 0600, owned by uid:gid, in a 0700 .ssh of the same owner
fn write_keys(path: &Path, keys: &[String], owner: Option<(u32, u32)>) -> std::io::Result<()> {
    let dir = path.parent().unwrap();
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let tmp = path.with_extension("new");
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
        for k in keys {
            writeln!(f, "{k}")?;
        }
    }
    if let Some((uid, gid)) = owner {
        std::os::unix::fs::chown(dir, Some(uid), Some(gid))?;
        std::os::unix::fs::chown(&tmp, Some(uid), Some(gid))?;
    }
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    std::fs::rename(&tmp, path)
}

/// add the keys; the session user's copy only where it has none (as setup-session-user.sh does)
fn add(root: &Path, text: &str, user: Option<(&Path, u32, u32)>) -> Result<usize, String> {
    open(root)?;
    let keys = parse_keys(text);
    if keys.is_empty() {
        return Err("no public key found".into());
    }
    write_keys(&at(root, ROOT_KEYS), &keys, None).map_err(|e| format!("root's keys: {e}"))?;
    if let Some((home, uid, gid)) = user {
        let p = home.join(".ssh/authorized_keys");
        if !p.exists() {
            write_keys(&p, &keys, Some((uid, gid))).map_err(|e| format!("{}: {e}", p.display()))?;
        }
    }
    close(root, &format!("added {}", keys.len())).map_err(|e| e.to_string())?;
    Ok(keys.len())
}

fn main() {
    let root = Path::new("/");
    let arg = std::env::args().nth(1).unwrap_or_default();
    let result = match arg.as_str() {
        "status" => {
            println!(
                "{{\"active\": {}, \"enabled\": {}, \"keys\": {}, \"open\": {}}}",
                systemctl(&["is-active", "--quiet", UNIT]),
                systemctl(&["is-enabled", "--quiet", UNIT]),
                root_keys(root),
                open(root).is_ok()
            );
            Ok(())
        }
        "add" => {
            let mut text = String::new();
            let _ = std::io::stdin().take(64 * 1024).read_to_string(&mut text);
            let user = titan_session::user().map(|u| (u.home.as_path(), u.uid, u.gid));
            add(root, &text, user).and_then(|n| {
                if systemctl(&["enable", "--now", UNIT]) {
                    println!("{n} key{} added; SSH is on", if n == 1 { "" } else { "s" });
                    Ok(())
                } else {
                    Err(format!("{n} key(s) added, but SSH didn't start (systemctl enable --now {UNIT})"))
                }
            })
        }
        "off" => open(root).and_then(|_| {
            let stopped = systemctl(&["disable", "--now", UNIT]);
            // a socket-activated sshd, where the image has one
            let _ = systemctl(&["disable", "--now", "ssh.socket"]);
            close(root, "off").map_err(|e| e.to_string())?;
            if stopped { Ok(println!("SSH is off")) } else { Err(format!("couldn't stop {UNIT}")) }
        }),
        _ => Err("usage: titan-setup-ssh status|add|off".into()),
    };
    if let Err(e) = result {
        eprintln!("titan-setup-ssh: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8g test@example";

    #[test]
    fn once_on_a_fresh_phone() {
        let r = std::env::temp_dir().join(format!("titan-setup-ssh-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&r);
        std::fs::create_dir_all(r.join("var/lib")).unwrap();
        let home = r.join("home/pocket");
        std::fs::create_dir_all(&home).unwrap();
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        assert!(add(&r, "nothing", None).unwrap_err().contains("no public key"));
        assert_eq!(add(&r, &format!("{KEY}\n"), Some((&home, uid, gid))), Ok(1));
        assert_eq!(std::fs::read_to_string(at(&r, ROOT_KEYS)).unwrap(), format!("{KEY}\n"));
        assert_eq!(std::fs::read_to_string(home.join(".ssh/authorized_keys")).unwrap(), format!("{KEY}\n"));
        let mode = std::fs::metadata(at(&r, ROOT_KEYS)).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        // closed now: neither again
        assert!(add(&r, KEY, None).unwrap_err().contains("already taken"));
        std::fs::remove_file(at(&r, SSH_CLOSED)).unwrap();
        assert!(open(&r).unwrap_err().contains("already has SSH keys"));
        std::fs::remove_file(at(&r, ROOT_KEYS)).unwrap();
        std::fs::write(at(&r, MIGRATED), "x").unwrap();
        assert!(open(&r).unwrap_err().contains("classic root"));
        let _ = std::fs::remove_dir_all(&r);
    }
}
