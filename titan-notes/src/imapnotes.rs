//! Notes as messages in an IMAP folder, the way Apple's Notes and other mail apps keep them:
//! one message a note (its text as plain text and as HTML), these headers marking it a note:
//!
//! ```text
//! X-Uniform-Type-Identifier: com.apple.mail-note
//! X-Universally-Unique-Identifier: <the note's id>
//! X-Mail-Created-Date: <when it was made>
//! ```
//!
//! An edit is a new message with the same identifier, the old one deleted (messages can't be
//! changed in place). The subject is the title. A message in the folder without the identifier
//! (a note made by an app that leaves it out) gets one from its Message-ID.

use crate::merge::{Backend, Fetched, Listed};
use crate::note::{title_of, Note, Remote};
use titan_mail::{
    account::Account,
    imap::{self, Session},
    mime,
    net::Auth,
};

pub struct ImapNotes {
    s: Session,
    folder: String,
    from: String,
    /// the folder's UIDVALIDITY
    pub validity: u32,
}

impl ImapNotes {
    /// sign in and open the account's notes folder, made if it isn't there
    pub fn open(acct: &Account, auth: &Auth) -> Result<ImapNotes, String> {
        let folder = if acct.notes_folder.trim().is_empty() { "Notes".to_string() } else { acct.notes_folder.trim().to_string() };
        let mut s = Session::connect(&acct.incoming.host, acct.incoming.port, acct.incoming.security, auth).map_err(|e| e.to_string())?;
        Self::with(s_open(&mut s, &folder)?, s, folder, &acct.email)
    }

    /// over a session already signed in (tests)
    pub fn with(validity: u32, s: Session, folder: String, from: &str) -> Result<ImapNotes, String> {
        Ok(ImapNotes { s, folder, from: from.into(), validity })
    }

    pub fn close(self) {
        self.s.logout();
    }
}

/// a folder name as a quoted IMAP string (modified UTF-7)
fn quoted(name: &str) -> String {
    let m = imap::encode_mutf7(name);
    format!("\"{}\"", m.replace('\\', "\\\\").replace('"', "\\\""))
}

fn s_open(s: &mut Session, folder: &str) -> Result<u32, String> {
    let name = imap::encode_mutf7(folder);
    match s.select(&name) {
        Ok(sel) => Ok(sel.uidvalidity),
        Err(_) => {
            s.command(&format!("CREATE {}", quoted(folder))).map_err(|e| format!("can't make the folder \u{201c}{folder}\u{201d}: {e}"))?;
            s.select(&name).map(|sel| sel.uidvalidity).map_err(|e| e.to_string())
        }
    }
}

impl Backend for ImapNotes {
    fn list(&mut self) -> Result<Vec<Listed>, String> {
        let sel = self.s.select(&imap::encode_mutf7(&self.folder)).map_err(|e| e.to_string())?;
        self.validity = sel.uidvalidity;
        let sums = self.s.summaries(1, sel.exists).map_err(|e| e.to_string())?;
        Ok(sums.iter().filter(|m| m.uid > 0).map(|m| Listed { key: m.uid.to_string(), version: m.uid.to_string() }).collect())
    }

    fn fetch(&mut self, key: &str) -> Result<Fetched, String> {
        let uid: u32 = key.parse().map_err(|_| "bad UID".to_string())?;
        let raw = self.s.message(&imap::encode_mutf7(&self.folder), uid).map_err(|e| e.to_string())?;
        Ok(read(&raw, uid))
    }

    fn push(&mut self, n: &Note, old: Option<&Remote>) -> Result<Remote, String> {
        let msg = write(n, &self.from);
        self.s.append(&imap::encode_mutf7(&self.folder), "\\Seen", &msg).map_err(|e| e.to_string())?;
        if let Some(o) = old {
            self.remove(o)?;
        }
        Ok(Remote { key: String::new(), version: String::new() })
    }

    fn remove(&mut self, old: &Remote) -> Result<(), String> {
        let Ok(uid) = old.key.parse::<u32>() else { return Ok(()) };
        self.s.delete(&imap::encode_mutf7(&self.folder), uid).map_err(|e| e.to_string())
    }
}

// ---- the message ----

/// a header's value from the raw message (unfolded), case-insensitive
fn header(raw: &[u8], name: &str) -> Option<String> {
    let head_end = raw.windows(4).position(|w| w == b"\r\n\r\n").or_else(|| raw.windows(2).position(|w| w == b"\n\n")).unwrap_or(raw.len());
    let head = String::from_utf8_lossy(&raw[..head_end]);
    let mut out: Option<String> = None;
    for line in head.split('\n') {
        let line = line.trim_end_matches('\r');
        if line.starts_with(' ') || line.starts_with('\t') {
            if let Some(v) = out.as_mut() {
                v.push(' ');
                v.push_str(line.trim());
            }
            continue;
        }
        if out.is_some() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case(name) {
                out = Some(v.trim().to_string());
            }
        }
    }
    out.map(|v| v.trim().to_string())
}

fn rfc2822(ts: i64) -> String {
    jiff::Timestamp::from_second(ts)
        .map(|t| t.to_zoned(jiff::tz::TimeZone::system()).strftime("%a, %d %b %Y %H:%M:%S %z").to_string())
        .unwrap_or_default()
}

fn parse_date(s: &str) -> Option<i64> {
    jiff::fmt::rfc2822::parse(s.trim()).ok().map(|z| z.timestamp().as_second())
}

/// a note from a message
pub fn read(raw: &[u8], uid: u32) -> Fetched {
    let d = mime::detail(raw);
    let id = header(raw, "X-Universally-Unique-Identifier")
        .filter(|v| !v.is_empty())
        .or_else(|| (!d.message_id.is_empty()).then(|| d.message_id.trim_matches(|c| c == '<' || c == '>').to_string()))
        .unwrap_or_else(|| format!("imap-{uid}"));
    let modified = if d.date > 0 { d.date } else { header(raw, "Date").and_then(|v| parse_date(&v)).unwrap_or(0) };
    let created = header(raw, "X-Mail-Created-Date").and_then(|v| parse_date(&v)).unwrap_or(modified);
    let body = note_text(raw).unwrap_or(d.text);
    let body = body.replace("\r\n", "\n");
    let body = body.trim_matches(|c| c == '\n' || c == '\r').to_string();
    let subject = d.subject.trim();
    // Apple's notes repeat the title as the first line; a note written elsewhere may not
    let text = if subject.is_empty() || title_of(&body) == subject { body } else if body.is_empty() { subject.to_string() } else { format!("{subject}\n{body}") };
    Fetched { id, text, created, modified }
}

/// the note's text: its plain part as written, or its HTML read the way Apple's Notes writes it
/// (one <div> a line, <div><br></div> an empty one). Mail's reader tidies text for reading
/// (blank lines run together), which would change a note.
fn note_text(raw: &[u8]) -> Option<String> {
    use mail_parser::{MessageParser, PartType};
    let m = MessageParser::default().parse(raw)?;
    match m.text_part(0).map(|p| &p.body) {
        Some(PartType::Text(t)) => Some(t.to_string()),
        Some(PartType::Html(h)) => Some(html_lines(h)),
        _ => m.body_html(0).map(|h| html_lines(&h)),
    }
}

/// Apple-style note HTML as lines
pub fn html_lines(h: &str) -> String {
    let body = match (h.find("<body"), h.rfind("</body>")) {
        (Some(a), Some(b)) if a < b => &h[h[a..].find('>').map_or(a, |i| a + i + 1)..b],
        _ => h,
    };
    let mut out = String::new();
    let mut rest = body;
    while let Some(i) = rest.find('<') {
        out.push_str(&rest[..i]);
        let Some(j) = rest[i..].find('>') else {
            rest = "";
            break;
        };
        let tag = rest[i + 1..i + j].trim().to_ascii_lowercase();
        let name = tag.trim_start_matches('/').split(|c: char| c.is_whitespace() || c == '/').next().unwrap_or("");
        match (tag.starts_with('/'), name) {
            // an empty line is <div><br></div>: the <br> alone makes it
            (false, "br") => out.push('\n'),
            (true, "div") | (true, "p") | (true, "li") | (true, "h1") | (true, "h2") | (true, "h3") => {
                if !out.ends_with('\n') {
                    out.push('\n');
                }
            }
            _ => {}
        }
        rest = &rest[i + j + 1..];
    }
    out.push_str(rest);
    out.replace("&nbsp;", " ").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&amp;", "&")
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// a note as a message
pub fn write(n: &Note, from: &str) -> Vec<u8> {
    let body: String = n
        .text
        .split('\n')
        .map(|l| if l.trim().is_empty() { "<div><br></div>".to_string() } else { format!("<div>{}</div>", html_escape(l)) })
        .collect();
    let html = format!("<html><head></head><body>{body}</body></html>");
    let title = n.title();
    let mut m = String::new();
    if !from.is_empty() {
        m.push_str(&format!("From: <{from}>\r\n"));
    }
    m.push_str(&format!("Date: {}\r\n", rfc2822(n.modified)));
    m.push_str(&format!("Subject: {}\r\n", mime::encode_word(if title.is_empty() { "New note" } else { &title })));
    m.push_str("X-Uniform-Type-Identifier: com.apple.mail-note\r\n");
    m.push_str(&format!("X-Universally-Unique-Identifier: {}\r\n", n.id));
    m.push_str(&format!("X-Mail-Created-Date: {}\r\n", rfc2822(n.created)));
    // the text as typed (what this app reads back), and HTML (what Apple's Notes shows)
    let boundary = format!("titan-note-{}", n.id);
    m.push_str("Mime-Version: 1.0\r\n");
    m.push_str(&format!("Content-Type: multipart/alternative; boundary=\"{boundary}\"\r\n\r\n"));
    for (ctype, part) in [("text/plain", n.text.as_str()), ("text/html", html.as_str())] {
        m.push_str(&format!("--{boundary}\r\nContent-Type: {ctype}; charset=utf-8\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n"));
        m.push_str(&mime::quoted_printable(part));
        m.push_str("\r\n");
    }
    m.push_str(&format!("--{boundary}--\r\n"));
    m.into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let mut n = Note::new("Groceries & such\nmilk <2%>\n\neggs, caf\u{e9}");
        n.created = 1_700_000_000;
        n.modified = 1_700_000_600;
        let raw = write(&n, "me@example.com");
        let f = read(&raw, 9);
        assert_eq!(f.id, n.id);
        assert_eq!(f.text, n.text);
        assert_eq!(f.created, n.created);
        assert_eq!(f.modified, n.modified);
    }

    #[test]
    fn apples_note() {
        let raw = b"Subject: Ideas\r\nX-Uniform-Type-Identifier: com.apple.mail-note\r\nX-Universally-Unique-Identifier:\r\n 5B6E3F7A-0000-4000-8000-0123456789AB\r\nDate: Thu, 19 Nov 2026 22:00:00 -0500\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<html><body><div>Ideas</div><div>one</div><div><br></div><div>two</div></body></html>\r\n";
        let f = read(raw, 3);
        assert_eq!(f.id, "5B6E3F7A-0000-4000-8000-0123456789AB");
        assert_eq!(title_of(&f.text), "Ideas");
        assert!(f.text.contains("one") && f.text.contains("two"));
        assert!(f.modified > 0);
    }

    #[test]
    fn apple_lines() {
        assert_eq!(html_lines("<html><body><div>Ideas</div><div>one &amp; two</div><div><br></div><div>three</div></body></html>"), "Ideas\none & two\n\nthree\n");
        let raw = b"Subject: Ideas\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<html><body><div>Ideas</div><div>one</div><div><br></div><div>two</div></body></html>\r\n";
        assert_eq!(read(raw, 1).text, "Ideas\none\n\ntwo");
    }

    #[test]
    fn plain_note_without_identifier() {
        let raw = b"Subject: From elsewhere\r\nMessage-ID: <abc@host>\r\nContent-Type: text/plain\r\n\r\nthe body\r\n";
        let f = read(raw, 4);
        assert_eq!(f.id, "abc@host");
        assert_eq!(f.text, "From elsewhere\nthe body");
    }
}
