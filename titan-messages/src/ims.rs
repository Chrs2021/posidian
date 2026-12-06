//! titan-ims's control socket: JSON lines. Small enough not to need a JSON crate.
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;

pub const SOCKET: &str = "/run/titan-ims.sock";

pub fn quote(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

/// A string field of a flat JSON object
pub fn field(line: &str, key: &str) -> Option<String> {
    let at = line.find(&format!("\"{key}\""))? + key.len() + 2;
    let rest = line[at..].trim_start().strip_prefix(':')?.trim_start().strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'r' => out.push('\r'),
                'u' => {
                    let hex: String = chars.by_ref().take(4).collect();
                    out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?).unwrap_or('\u{fffd}'));
                }
                e => out.push(e),
            },
            c => out.push(c),
        }
    }
    None
}

pub fn registered(line: &str) -> Option<bool> {
    let l: String = line.chars().filter(|c| !c.is_whitespace()).collect();
    if l.contains("\"registered\":true") || (l.contains("\"ev\":\"registered\"") && l.contains("\"on\":true")) {
        Some(true)
    } else if l.contains("\"registered\":false") || (l.contains("\"ev\":\"registered\"") && l.contains("\"on\":false")) {
        Some(false)
    } else {
        None
    }
}

pub struct Client {
    pub stream: UnixStream,
    buf: Vec<u8>,
}

impl Client {
    pub fn connect() -> std::io::Result<Client> {
        let stream = UnixStream::connect(SOCKET)?;
        stream.set_nonblocking(true)?;
        let mut c = Client { stream, buf: Vec::new() };
        c.send("{\"cmd\":\"status\"}");
        Ok(c)
    }

    pub fn send(&mut self, line: &str) -> bool {
        self.stream.write_all(format!("{line}\n").as_bytes()).is_ok()
    }

    pub fn send_sms(&mut self, to: &str, text: &str, class: Option<u8>) -> bool {
        let extra = class.map(|c| format!(",\"class\":{c}")).unwrap_or_default();
        self.send(&format!("{{\"cmd\":\"sms\",\"to\":{},\"text\":{}{}}}", quote(to), quote(text), extra))
    }

    /// An MMS (titan-ims): text and files to one or more numbers
    pub fn send_mms(&mut self, to: &[String], text: &str, files: &[String]) -> bool {
        let list = |v: &[String]| format!("[{}]", v.iter().map(|s| quote(s)).collect::<Vec<_>>().join(","));
        self.send(&format!("{{\"cmd\":\"mms\",\"to\":{},\"text\":{},\"files\":{}}}", list(to), quote(text), list(files)))
    }

    /// Whole lines waiting; None when the socket has closed
    pub fn read(&mut self) -> Option<Vec<String>> {
        let mut chunk = [0u8; 4096];
        loop {
            match self.stream.read(&mut chunk) {
                Ok(0) => return None,
                Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(_) => return None,
            }
        }
        let mut out = Vec::new();
        while let Some(i) = self.buf.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=i).collect();
            out.push(String::from_utf8_lossy(&line).trim().to_string());
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strings_round_trip() {
        let t = "say \"hi\"\\ and\nthen 日本語 😀\t!";
        let line = format!("{{\"text\":{}}}", quote(t));
        assert_eq!(field(&line, "text").as_deref(), Some(t));
    }

    #[test]
    fn events_from_python() {
        assert_eq!(field(r#"{"ev": "sms-state", "id": 3, "state": "sent"}"#, "state").as_deref(), Some("sent"));
        assert_eq!(field(r#"{"ev": "sms", "id": 3}"#, "ev").as_deref(), Some("sms"));
        assert_eq!(field(r#"{"ev": "error", "text": "café"}"#, "text").as_deref(), Some("café"));
        assert_eq!(field(r#"{"id": 3}"#, "ev"), None);
        assert_eq!(registered(r#"{"ev": "registered", "on": true}"#), Some(true));
        assert_eq!(registered(r#"{"ev": "status", "registered": false, "calls": []}"#), Some(false));
        assert_eq!(registered(r#"{"ev": "sms", "id": 3}"#), None);
    }
}
