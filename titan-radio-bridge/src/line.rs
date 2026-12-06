//! The radio line protocol's plumbing (docs/worlds.md, "The radio line protocol"): one line per
//! command on the world's control socket, answered with one line; values in `key=value&...`
//! lines `%XX`-escaped; events as `key=value key=value`.

use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    path::Path,
    time::Duration,
};

/// one command and its one-line answer
pub fn request(sock: &Path, line: &str) -> std::io::Result<String> {
    let mut s = UnixStream::connect(sock)?;
    s.set_read_timeout(Some(Duration::from_secs(3)))?;
    writeln!(s, "{line}")?;
    let mut answer = String::new();
    BufReader::new(s).read_line(&mut answer)?;
    Ok(answer.trim_end().to_string())
}

/// `%XX` escapes for a value in a `key=value&...` line
pub fn escape(v: &str) -> String {
    let mut out = String::new();
    for b in v.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn unescape(v: &str) -> String {
    let b = v.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(x) = u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or(""), 16) {
                out.push(x);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `key=value&...` (GET's answer without its `OK `), or an event's `key=value key=value`
pub fn fields(line: &str, sep: char) -> std::collections::HashMap<String, String> {
    line.split(sep)
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| (k.to_string(), if sep == '&' { unescape(v) } else { v.to_string() }))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes() {
        assert_eq!(escape("T-Mobile US"), "T-Mobile%20US");
        assert_eq!(unescape("T-Mobile%20US"), "T-Mobile US");
        assert_eq!(unescape("100%"), "100%");
        assert_eq!(unescape(&escape("a&b=c ✓")), "a&b=c ✓");
    }

    #[test]
    fn state_line() {
        let f = fields("registration=registered&operator=Test%20Net&call=idle", '&');
        assert_eq!(f["operator"], "Test Net");
        let e = fields("call id=1 status=1 cause=0 dir=out number=5551234", ' ');
        assert_eq!(e["number"], "5551234");
        assert_eq!(e["dir"], "out");
    }
}
