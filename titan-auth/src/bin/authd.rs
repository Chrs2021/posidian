//! titan-authd: the screen lock's secret, as root (lib.rs has the design and the protocol).
//!
//! Every request reads the files again, so `titan-auth clear --force` over ssh works on a
//! running daemon. Requests are served one at a time (a verify is one PBKDF2, ~0.1 s), except
//! identify, which waits for a finger on its own thread.

use std::{
    io::{BufRead, BufReader, Write},
    os::unix::{fs::PermissionsExt, net::UnixListener},
    path::Path,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};
use titan_auth::*;

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// wrong answers in a row, and when the next try may come (unix seconds)
fn failures() -> (u32, u64) {
    let s = std::fs::read_to_string(FAILURES).unwrap_or_default();
    let mut f = s.split_whitespace().map(|x| x.parse::<u64>().unwrap_or(0));
    let n = f.next().unwrap_or(0) as u32;
    // a clock set back can't stretch a wait beyond its longest
    let next = f.next().unwrap_or(0).min(now() + MAX_WAIT_S);
    (n, next)
}

/// replaces `path` with `data` (written beside it, synced, renamed over it)
fn write_file(path: &str, data: &str, mode: u32) -> std::io::Result<()> {
    let tmp = format!("{path}.new");
    {
        let mut f = std::fs::File::create(&tmp)?;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))?;
        f.write_all(data.as_bytes())?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)
}

fn set_failures(n: u32, next: u64) {
    let r = if n == 0 { std::fs::remove_file(FAILURES).or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) }) } else { write_file(FAILURES, &format!("{n} {next}\n"), 0o600) };
    if let Err(e) = r {
        eprintln!("titan-authd: {FAILURES}: {e}");
    }
}

fn stored() -> Option<(Kind, Stored)> {
    let kind = kind()?;
    let s = Stored::parse(&std::fs::read_to_string(SECRET).ok()?)?;
    Some((kind, s))
}

/// checks `secret` against the stored one, counting wrong answers
fn check(secret: &str) -> Reply {
    let Some((_, st)) = stored() else { return Reply::NoSecret };
    let (fails, next) = failures();
    let t = now();
    if next > t {
        return Reply::Wait(next - t);
    }
    if st.matches(secret) {
        if fails > 0 {
            set_failures(0, 0);
        }
        Reply::Ok
    } else {
        let w = wait_after(fails + 1);
        set_failures(fails + 1, t + w);
        eprintln!("titan-authd: wrong secret ({} in a row)", fails + 1);
        Reply::Wrong(w)
    }
}

fn set_secret(kind: Kind, secret: &str) -> std::io::Result<()> {
    let mut salt = [0u8; 16];
    // SAFETY: fills the buffer it is given
    let n = unsafe { libc::getrandom(salt.as_mut_ptr().cast(), salt.len(), 0) };
    if n != salt.len() as isize {
        return Err(std::io::Error::last_os_error());
    }
    std::fs::create_dir_all(DIR)?;
    std::fs::set_permissions(DIR, std::fs::Permissions::from_mode(0o755))?;
    // the hash before the kind: a kind without its hash would be a lock nobody can open
    write_file(SECRET, &Stored::new(secret, salt).line(), 0o600)?;
    write_file(KIND, &format!("{}\n", kind.name()), 0o644)?;
    set_failures(0, 0);
    Ok(())
}

fn status() -> Status {
    let (fails, next) = failures();
    let kind = stored().map(|(k, _)| k);
    Status { kind, wait: next.saturating_sub(now()), fails, fp: fingerprint_state().into() }
}

/// the fingerprint sensor: no driver yet (docs/fingerprint.md: SPI to the Sunwave SW8201 goes
/// through the TEE, and fast transfers still hang it), so it is unavailable and identify says so
fn fingerprint_state() -> &'static str {
    "unavailable"
}

fn serve(line: &str, lock: &Mutex<()>) -> Reply {
    let f: Vec<&str> = line.split_whitespace().collect();
    let _g = lock.lock().unwrap_or_else(|e| e.into_inner());
    match f.as_slice() {
        ["verify", s] => match dec(s) {
            Some(s) => check(&s),
            None => Reply::Bad("not hex".into()),
        },
        ["set", kind, old, new] => {
            let (Some(kind), Some(new)) = (Kind::parse(kind), dec(new)) else { return Reply::Bad("bad request".into()) };
            if let Some(why) = kind.check(&new) {
                return Reply::Bad(why);
            }
            if stored().is_some() {
                let Some(old) = dec(old) else { return Reply::Bad("the current one is needed".into()) };
                match check(&old) {
                    Reply::Ok => {}
                    r => return r,
                }
            }
            match set_secret(kind, &new) {
                Ok(()) => {
                    eprintln!("titan-authd: {} set", kind.name());
                    Reply::Ok
                }
                Err(e) => Reply::Bad(e.to_string()),
            }
        }
        ["clear", old] => {
            let Some(old) = dec(old) else { return Reply::Bad("not hex".into()) };
            match check(&old) {
                Reply::Ok => match remove_secret() {
                    Ok(()) => {
                        eprintln!("titan-authd: secret removed");
                        Reply::Ok
                    }
                    Err(e) => Reply::Bad(e.to_string()),
                },
                r => r,
            }
        }
        _ => Reply::Bad("unknown request".into()),
    }
}

fn main() {
    let _ = std::fs::remove_file(SOCKET);
    let listener = match UnixListener::bind(SOCKET) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("titan-authd: {SOCKET}: {e}");
            std::process::exit(1);
        }
    };
    if let Err(e) = titan_session::share(SOCKET, 0o660, 0o600) {
        eprintln!("titan-authd: {SOCKET}: {e}");
    }
    if Path::new(DIR).exists() {
        let _ = std::fs::set_permissions(DIR, std::fs::Permissions::from_mode(0o755));
    }
    let lock = Arc::new(Mutex::new(()));
    eprintln!("titan-authd: {}", status().line());
    for conn in listener.incoming() {
        let Ok(conn) = conn else { continue };
        let lock = lock.clone();
        std::thread::spawn(move || {
            conn.set_read_timeout(Some(std::time::Duration::from_secs(5))).ok();
            let mut line = String::new();
            if BufReader::new(&conn).read_line(&mut line).is_err() {
                return;
            }
            let line = line.trim();
            let reply = match line {
                "status" => status().line(),
                // a finger: nothing to read it with yet
                "identify" => Reply::Unavailable.line(),
                _ => serve(line, &lock).line(),
            };
            let _ = (&conn).write_all(format!("{reply}\n").as_bytes());
        });
    }
}
