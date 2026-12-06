//! titan-auth: the screen lock's secret (a PIN or a password) and, later, the fingerprint.
//!
//! One root daemon, titan-authd, holds the secret's hash and answers on SOCKET (root:titan,
//! 0660), so the session (user pocket: titan-shell's lock screen, the Screen lock settings) can
//! ask without being able to read the hash. The hash is PBKDF2-HMAC-SHA256 (ITERATIONS rounds,
//! a 16-byte random salt) in SECRET (root, 0600). Whether a secret is set, and which kind, is in
//! KIND (0644): the lock screen reads it itself, so a stopped daemon can't turn the lock off
//! (it stays locked and says how to recover).
//!
//! Typos are cheap and lockouts never permanent: the first FREE_TRIES wrong answers in a row
//! cost nothing, then each one makes the next try wait, exponentially: 30 s, doubling with
//! every further wrong answer (1, 2, 4, 8, 16, 32 min, 1 h 04, ... 4 d 13 h, ...) up to
//! MAX_WAIT_S, 6 years (the user's choice, 2026-11-27), reached at the 28th wrong answer in a
//! row. Guessing a 4-digit PIN on the phone is then out of reach, where a 5-minute ceiling
//! allowed it in a month. Emergency calls stay reachable from the lock screen whatever the wait;
//! `titan-auth reset-tries` over ssh (as root) ends one.
//! The count lives in FAILURES so restarting the daemon doesn't reset it. Recovery over ssh, as
//! root: `titan-auth clear --force` removes the secret (the lock screen then unlocks with a
//! pull again), `titan-auth reset-tries` forgets the wrong answers.
//!
//! The protocol: one request line, one reply line. Secrets travel hex-encoded.
//!   status                     kind none|pin|password wait <s> fails <n> fp <state>
//!   verify <hex>               ok | wrong <wait s> | wait <s> | none
//!   set pin|password <old|-> <new>   ok | wrong <wait> | wait <s> | bad <why>
//!   clear <old>                ok | wrong <wait> | wait <s> | none
//!   identify                   (blocks) ok | nomatch | unavailable
//! fp state: unavailable (no sensor driver), none (nothing enrolled), enrolled.

use hmac::Hmac;
use sha2::Sha256;
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    path::Path,
    time::Duration,
};

pub const SOCKET: &str = "/run/titan-auth.sock";
pub const DIR: &str = "/var/lib/titan-auth";
pub const KIND: &str = "/var/lib/titan-auth/kind";
pub const SECRET: &str = "/var/lib/titan-auth/secret";
pub const FAILURES: &str = "/var/lib/titan-auth/failures";
pub const ITERATIONS: u32 = 100_000;
pub const FREE_TRIES: u32 = 5;
/// the longest wait between tries: 6 years of 365.25 days (reached at the 28th wrong answer
/// in a row)
pub const MAX_WAIT_S: u64 = 6 * 36525 * 24 * 36;
/// the first wait, after FREE_TRIES wrong answers
pub const FIRST_WAIT_S: u64 = 30;
pub const PIN_LEN: (usize, usize) = (4, 16);
pub const PASSWORD_LEN: (usize, usize) = (4, 64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Pin,
    Password,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Pin => "pin",
            Kind::Password => "password",
        }
    }
    pub fn parse(s: &str) -> Option<Kind> {
        match s.trim() {
            "pin" => Some(Kind::Pin),
            "password" => Some(Kind::Password),
            _ => None,
        }
    }
    /// why `secret` can't be this kind's, or None
    pub fn check(self, secret: &str) -> Option<String> {
        let n = secret.chars().count();
        match self {
            Kind::Pin if !secret.chars().all(|c| c.is_ascii_digit()) => Some("a PIN is digits only".into()),
            Kind::Pin if n < PIN_LEN.0 || n > PIN_LEN.1 => Some(format!("a PIN has {} to {} digits", PIN_LEN.0, PIN_LEN.1)),
            Kind::Password if n < PASSWORD_LEN.0 || n > PASSWORD_LEN.1 => {
                Some(format!("a password has {} to {} characters", PASSWORD_LEN.0, PASSWORD_LEN.1))
            }
            Kind::Password if secret.chars().any(|c| c.is_control()) => Some("no control characters".into()),
            _ => None,
        }
    }
}

/// the kind of secret set, from KIND (anyone may read it); None: no secret
pub fn kind() -> Option<Kind> {
    kind_at(Path::new(KIND))
}

pub fn kind_at(path: &Path) -> Option<Kind> {
    std::fs::read_to_string(path).ok().and_then(|s| Kind::parse(&s))
}

/// removes the secret (the kind first, so the lock screen stops asking at once) and the
/// count of wrong answers; as root
pub fn remove_secret() -> std::io::Result<()> {
    for p in [KIND, SECRET, FAILURES] {
        match std::fs::remove_file(p) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    Ok(())
}

/// how long the next try waits after `fails` wrong answers in a row
pub fn wait_after(fails: u32) -> u64 {
    if fails < FREE_TRIES {
        0
    } else {
        (FIRST_WAIT_S << (fails - FREE_TRIES).min(40)).min(MAX_WAIT_S)
    }
}

/// a wait for people: "45 s", "4 min 16 s", "2 h 08 min", "4 d 13 h", "2 y 156 d"
pub fn wait_text(s: u64) -> String {
    const DAY: u64 = 86_400;
    const YEAR: u64 = 36525 * 864; // 365.25 days
    match s {
        0..=59 => format!("{s} s"),
        60..=3599 if s % 60 == 0 => format!("{} min", s / 60),
        60..=3599 => format!("{} min {:02} s", s / 60, s % 60),
        3600..=86_399 => format!("{} h {:02} min", s / 3600, (s % 3600).div_ceil(60).min(59)),
        _ if s < YEAR => format!("{} d {:02} h", s / DAY, (s % DAY).div_ceil(3600).min(23)),
        _ if s % YEAR < DAY => format!("{} y", s / YEAR),
        _ => format!("{} y {} d", s / YEAR, (s % YEAR) / DAY),
    }
}

pub fn pbkdf2(secret: &str, salt: &[u8], iterations: u32) -> [u8; 32] {
    let mut out = [0u8; 32];
    pbkdf2::pbkdf2::<Hmac<Sha256>>(secret.as_bytes(), salt, iterations, &mut out).expect("hmac takes any key");
    out
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

/// a secret as it travels: hex of its UTF-8
pub fn enc(secret: &str) -> String {
    hex(secret.as_bytes())
}

pub fn dec(s: &str) -> Option<String> {
    String::from_utf8(unhex(s)?).ok()
}

/// constant-time equality
pub fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

/// the stored hash: "pbkdf2-sha256 <iterations> <salt hex> <hash hex>"
#[derive(Clone, Debug, PartialEq)]
pub struct Stored {
    pub iterations: u32,
    pub salt: Vec<u8>,
    pub hash: Vec<u8>,
}

impl Stored {
    pub fn new(secret: &str, salt: [u8; 16]) -> Stored {
        Stored { iterations: ITERATIONS, salt: salt.to_vec(), hash: pbkdf2(secret, &salt, ITERATIONS).to_vec() }
    }
    pub fn parse(s: &str) -> Option<Stored> {
        let f: Vec<&str> = s.split_whitespace().collect();
        if f.len() != 4 || f[0] != "pbkdf2-sha256" {
            return None;
        }
        Some(Stored { iterations: f[1].parse().ok()?, salt: unhex(f[2])?, hash: unhex(f[3])? })
    }
    pub fn line(&self) -> String {
        format!("pbkdf2-sha256 {} {} {}\n", self.iterations, hex(&self.salt), hex(&self.hash))
    }
    pub fn matches(&self, secret: &str) -> bool {
        same(&pbkdf2(secret, &self.salt, self.iterations), &self.hash)
    }
}

/// a daemon's answer
#[derive(Clone, Debug, PartialEq)]
pub enum Reply {
    Ok,
    /// wrong; the next try waits this many seconds
    Wrong(u64),
    /// not now: try again in this many seconds
    Wait(u64),
    /// no secret is set
    NoSecret,
    NoMatch,
    Unavailable,
    Bad(String),
    /// the daemon couldn't be asked
    Down(String),
}

impl Reply {
    pub fn parse(line: &str) -> Reply {
        let mut w = line.split_whitespace();
        let n = |w: &mut std::str::SplitWhitespace| w.next().and_then(|x| x.parse().ok()).unwrap_or(0);
        match w.next() {
            Some("ok") => Reply::Ok,
            Some("wrong") => Reply::Wrong(n(&mut w)),
            Some("wait") => Reply::Wait(n(&mut w)),
            Some("none") => Reply::NoSecret,
            Some("nomatch") => Reply::NoMatch,
            Some("unavailable") => Reply::Unavailable,
            Some("bad") => Reply::Bad(line.trim_start_matches("bad").trim().to_string()),
            _ => Reply::Down(format!("unexpected reply {line:?}")),
        }
    }
    pub fn line(&self) -> String {
        match self {
            Reply::Ok => "ok".into(),
            Reply::Wrong(s) => format!("wrong {s}"),
            Reply::Wait(s) => format!("wait {s}"),
            Reply::NoSecret => "none".into(),
            Reply::NoMatch => "nomatch".into(),
            Reply::Unavailable => "unavailable".into(),
            Reply::Bad(why) => format!("bad {why}"),
            Reply::Down(why) => format!("bad {why}"),
        }
    }
}

/// one request to the daemon; `timeout` None waits as long as it takes (identify)
pub fn request(line: &str, timeout: Option<Duration>) -> Result<String, String> {
    let mut s = UnixStream::connect(SOCKET).map_err(|e| format!("{SOCKET}: {e}"))?;
    s.set_read_timeout(timeout).ok();
    s.set_write_timeout(Some(Duration::from_secs(2))).ok();
    s.write_all(format!("{line}\n").as_bytes()).map_err(|e| e.to_string())?;
    let mut out = String::new();
    BufReader::new(s).read_line(&mut out).map_err(|e| e.to_string())?;
    if out.is_empty() {
        return Err("no answer".into());
    }
    Ok(out.trim_end().to_string())
}

fn ask(line: &str) -> Reply {
    // PBKDF2 takes a moment on the phone; a wrong answer is never slower than this
    match request(line, Some(Duration::from_secs(10))) {
        Ok(r) => Reply::parse(&r),
        Err(e) => Reply::Down(e),
    }
}

pub fn verify(secret: &str) -> Reply {
    ask(&format!("verify {}", enc(secret)))
}

pub fn set(kind: Kind, old: Option<&str>, new: &str) -> Reply {
    ask(&format!("set {} {} {}", kind.name(), old.map(enc).unwrap_or_else(|| "-".into()), enc(new)))
}

pub fn clear(old: &str) -> Reply {
    ask(&format!("clear {}", enc(old)))
}

/// waits for a finger: Ok, NoMatch, Unavailable (no sensor or nothing enrolled)
pub fn identify() -> Reply {
    match request("identify", None) {
        Ok(r) => Reply::parse(&r),
        Err(e) => Reply::Down(e),
    }
}

/// the daemon's status line, parsed
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    pub kind: Option<Kind>,
    pub wait: u64,
    pub fails: u32,
    pub fp: String,
}

impl Status {
    pub fn parse(line: &str) -> Status {
        let mut st = Status { fp: "unavailable".into(), ..Default::default() };
        let f: Vec<&str> = line.split_whitespace().collect();
        for p in f.chunks(2) {
            if let [k, v] = p {
                match *k {
                    "kind" => st.kind = Kind::parse(v),
                    "wait" => st.wait = v.parse().unwrap_or(0),
                    "fails" => st.fails = v.parse().unwrap_or(0),
                    "fp" => st.fp = v.to_string(),
                    _ => {}
                }
            }
        }
        st
    }
    pub fn line(&self) -> String {
        format!("kind {} wait {} fails {} fp {}", self.kind.map(Kind::name).unwrap_or("none"), self.wait, self.fails, self.fp)
    }
}

pub fn status() -> Result<Status, String> {
    request("status", Some(Duration::from_secs(3))).map(|l| Status::parse(&l))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        assert_eq!(Kind::Pin.check("1234"), None);
        assert!(Kind::Pin.check("12a4").is_some());
        assert!(Kind::Pin.check("123").is_some());
        assert_eq!(Kind::Password.check("hunter2 ok"), None);
        assert!(Kind::Password.check("abc").is_some());
        assert!(Kind::Password.check("ab\tcd").is_some());
        assert_eq!(Kind::parse("pin\n"), Some(Kind::Pin));
        assert_eq!(Kind::parse("nope"), None);
    }

    #[test]
    fn waits() {
        assert_eq!((0..5).map(wait_after).sum::<u64>(), 0);
        assert_eq!(wait_after(5), 30);
        assert_eq!(wait_after(6), 60);
        assert_eq!(wait_after(8), 240);
        // doubling on past the old 5-minute ceiling
        assert_eq!(wait_after(9), 480);
        assert_eq!(wait_after(12), 3840);
        assert_eq!(wait_after(16), 61_440);
        assert_eq!(wait_after(17), 122_880);
        assert_eq!(wait_after(27), 125_829_120); // just under 4 years
        assert_eq!(wait_after(28), MAX_WAIT_S);
        assert_eq!(MAX_WAIT_S, 189_345_600);
        assert_eq!(wait_after(1000), MAX_WAIT_S);
        // each wait at least the one before
        assert!((5..40).all(|n| wait_after(n + 1) >= wait_after(n)));
        // a 4-digit PIN: the waits for 10 000 guesses add up to years
        let total: u64 = (0..10_000).map(wait_after).sum();
        assert!(total > 20 * 365 * 24 * 3600, "{total}");
    }

    #[test]
    fn wait_texts() {
        assert_eq!(wait_text(45), "45 s");
        assert_eq!(wait_text(120), "2 min");
        assert_eq!(wait_text(256), "4 min 16 s");
        assert_eq!(wait_text(3840), "1 h 04 min");
        assert_eq!(wait_text(86_399), "23 h 59 min");
        assert_eq!(wait_text(122_880), "1 d 11 h");
        assert_eq!(wait_text(125_829_120), "3 y 360 d");
        assert_eq!(wait_text(MAX_WAIT_S), "6 y");
    }

    #[test]
    fn hashing() {
        // RFC 7914 section 11's PBKDF2-HMAC-SHA256 vector ("passwd", "salt", 1 round)
        assert_eq!(&hex(&pbkdf2("passwd", b"salt", 1))[..32], "55ac046e56e3089fec1691c22544b605");
        let s = Stored::new("2468", [7; 16]);
        assert!(s.matches("2468"));
        assert!(!s.matches("2469"));
        assert_eq!(Stored::parse(&s.line()), Some(s));
        assert_eq!(Stored::parse("md5 1 00 00"), None);
    }

    #[test]
    fn wire() {
        assert_eq!(dec(&enc("pässwörd 1")), Some("pässwörd 1".into()));
        assert_eq!(unhex("0g"), None);
        for r in [Reply::Ok, Reply::Wrong(30), Reply::Wait(12), Reply::NoSecret, Reply::NoMatch, Reply::Unavailable, Reply::Bad("a PIN is digits only".into())] {
            assert_eq!(Reply::parse(&r.line()), r);
        }
        let st = Status { kind: Some(Kind::Password), wait: 30, fails: 6, fp: "none".into() };
        assert_eq!(Status::parse(&st.line()), st);
        assert!(same(b"abc", b"abc") && !same(b"abc", b"abd") && !same(b"ab", b"abc"));
    }
}
