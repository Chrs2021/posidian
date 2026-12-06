//! Glance pills: how an app puts a line of status on Home ("2 new messages", "FM 99.5 ·
//! playing"), the shell's pills made an interface (docs/desktop.md, "Glance pills").
//!
//! The shell (titan-shell) listens on /run/titan/glance.sock (TITAN_GLANCE_SOCK overrides it),
//! a stream of JSON objects, one per line:
//!
//!     {"op":"post","id":"radio","text":"FM 99.5 · playing","app":"titan-radio-gui",
//!      "label":"Radio","priority":20,"ttl":0}
//!     {"op":"clear","id":"radio"}
//!
//! - `id` names the pill within its connection: posting the same id again replaces it.
//! - `text` is what it says (one line; no message contents, no names: Home is seen by anyone
//!   holding the phone). `app` is the app a tap opens, its command's file name (as Home's tiles
//!   know it); `label` is shown on the right (by default that app's tile name). `priority`:
//!   higher shows first (the built-in ones: unread texts 30, Muse 10; the radio posts at 20);
//!   `ttl`: seconds until it goes by itself (0: until cleared).
//! - A pill lives as long as the connection that posted it: an app that quits, or crashes, takes
//!   its pills with it. Home shows the first two.
//!
//! [`Client`] keeps the connection, and when the shell isn't there (yet), or went away and came
//! back, it connects again and posts its pills again on its next call or [`Client::tick`].

use std::{
    collections::BTreeMap,
    io::Write,
    os::unix::net::UnixStream,
    time::{Duration, Instant},
};

pub const SOCK: &str = "/run/titan/glance.sock";

pub fn sock_path() -> String {
    std::env::var("TITAN_GLANCE_SOCK").unwrap_or_else(|_| SOCK.to_string())
}

/// a pill as an app posts it
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pill {
    pub text: String,
    /// the app a tap opens (its command's file name)
    pub app: Option<String>,
    /// shown on the right (default: the app's tile name)
    pub label: Option<String>,
    /// higher first
    pub priority: i64,
    /// seconds until it goes by itself; 0 never
    pub ttl: u64,
}

impl Pill {
    pub fn new(text: &str) -> Pill {
        Pill { text: text.into(), ..Default::default() }
    }

    pub fn app(mut self, app: &str) -> Pill {
        self.app = Some(app.into());
        self
    }

    pub fn label(mut self, label: &str) -> Pill {
        self.label = Some(label.into());
        self
    }

    pub fn priority(mut self, p: i64) -> Pill {
        self.priority = p;
        self
    }

    pub fn ttl(mut self, secs: u64) -> Pill {
        self.ttl = secs;
        self
    }
}

/// one command, as the shell reads it
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    Post(String, Pill),
    Clear(String),
}

pub fn encode(c: &Command) -> String {
    use serde_json::{Value, json};
    let v = match c {
        Command::Post(id, p) => {
            let mut v = json!({"op": "post", "id": id, "text": p.text, "priority": p.priority, "ttl": p.ttl});
            if let Some(a) = &p.app {
                v["app"] = Value::from(a.as_str());
            }
            if let Some(l) = &p.label {
                v["label"] = Value::from(l.as_str());
            }
            v
        }
        Command::Clear(id) => json!({"op": "clear", "id": id}),
    };
    format!("{v}\n")
}

/// a line as the shell reads it; None when it isn't one (the shell logs and ignores it)
pub fn decode(line: &str) -> Option<Command> {
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    let id = v.get("id")?.as_str()?.to_string();
    if id.is_empty() || id.len() > 64 {
        return None;
    }
    match v.get("op")?.as_str()? {
        "post" => {
            let text: String = v.get("text")?.as_str()?.chars().filter(|c| !c.is_control()).take(80).collect();
            let s = |k: &str| v.get(k).and_then(|x| x.as_str()).filter(|x| !x.is_empty()).map(str::to_string);
            Some(Command::Post(
                id,
                Pill {
                    text,
                    app: s("app"),
                    label: s("label"),
                    priority: v.get("priority").and_then(|x| x.as_i64()).unwrap_or(0),
                    ttl: v.get("ttl").and_then(|x| x.as_u64()).unwrap_or(0),
                },
            ))
        }
        "clear" => Some(Command::Clear(id)),
        _ => None,
    }
}

/// An app's side: its pills, posted again whenever it connects anew. Calls never block for long
/// and never fail: without the shell the pills wait for it.
pub struct Client {
    stream: Option<UnixStream>,
    pills: BTreeMap<String, (Pill, Instant)>,
    last_try: Option<Instant>,
}

impl Default for Client {
    fn default() -> Self {
        Self::new()
    }
}

impl Client {
    pub fn new() -> Client {
        Client { stream: None, pills: BTreeMap::new(), last_try: None }
    }

    fn connect(&mut self) -> bool {
        if self.stream.is_some() {
            return true;
        }
        // not more often than every 2 s
        if self.last_try.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) {
            return false;
        }
        self.last_try = Some(Instant::now());
        let Ok(s) = UnixStream::connect(sock_path()) else { return false };
        let _ = s.set_write_timeout(Some(Duration::from_millis(500)));
        self.stream = Some(s);
        // what it had posted: again, with what's left of each ttl
        let all: Vec<(String, Pill)> = self
            .pills
            .iter()
            .filter_map(|(id, (p, at))| {
                let mut p = p.clone();
                if p.ttl > 0 {
                    let left = p.ttl.saturating_sub(at.elapsed().as_secs());
                    if left == 0 {
                        return None;
                    }
                    p.ttl = left;
                }
                Some((id.clone(), p))
            })
            .collect();
        for (id, p) in all {
            if !self.write(&Command::Post(id, p)) {
                return false;
            }
        }
        true
    }

    fn write(&mut self, c: &Command) -> bool {
        let ok = self.stream.as_mut().is_some_and(|s| s.write_all(encode(c).as_bytes()).is_ok());
        if !ok {
            self.stream = None;
        }
        ok
    }

    /// post (or replace) the pill `id`
    pub fn post(&mut self, id: &str, pill: Pill) {
        self.pills.insert(id.into(), (pill.clone(), Instant::now()));
        if self.connect() {
            self.write(&Command::Post(id.into(), pill));
        }
    }

    pub fn clear(&mut self, id: &str) {
        self.pills.remove(id);
        if self.connect() {
            self.write(&Command::Clear(id.into()));
        }
    }

    /// call now and then (a few seconds): connects again if the shell came (back)
    pub fn tick(&mut self) {
        if self.stream.is_some() {
            // the shell never writes: a read that finds the end means it went away
            if self.stream.as_ref().is_some_and(peer_closed) {
                self.stream = None;
            }
        }
        if !self.pills.is_empty() {
            self.connect();
        }
    }

    pub fn connected(&self) -> bool {
        self.stream.is_some()
    }
}

/// whether the other end closed the connection (the shell never writes to it)
fn peer_closed(s: &UnixStream) -> bool {
    use std::io::Read;
    let mut b = [0u8; 1];
    let _ = s.set_nonblocking(true);
    let r = (&*s).read(&mut b);
    let _ = s.set_nonblocking(false);
    matches!(r, Ok(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let c = Command::Post("radio".into(), Pill::new("FM 99.5 · playing").app("titan-radio-gui").label("Radio").priority(20));
        assert_eq!(decode(encode(&c).trim()), Some(c));
        let c = Command::Clear("radio".into());
        assert_eq!(decode(encode(&c).trim()), Some(c));
    }

    #[test]
    fn hostile_lines() {
        assert_eq!(decode("nope"), None);
        assert_eq!(decode(r#"{"op":"post","id":"","text":"x"}"#), None);
        // control characters stripped, long text cut
        let long = "a".repeat(200);
        let Some(Command::Post(_, p)) = decode(&format!(r#"{{"op":"post","id":"x","text":"a\nb{long}"}}"#)) else { panic!() };
        assert!(!p.text.contains('\n') && p.text.chars().count() == 80);
    }
}
