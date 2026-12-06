//! Messages: reading them (mail-parser: MIME, charsets, encoded words; HTML made text) into a
//! summary for the list and a detail for the reader, and writing them (RFC 5322 headers, encoded
//! words for anything not ASCII, a text/plain UTF-8 body, quoted-printable where it must be).
//! Replies and forwards: who to, the subject, the quote, the thread's references.

use mail_parser::{Address, HeaderValue, Message, MessageParser, MimeHeaders, PartType};
use serde::{Deserialize, Serialize};

/// the headers fetched for the list
pub const SUMMARY_FIELDS: &str = "FROM TO CC SUBJECT DATE MESSAGE-ID CONTENT-TYPE";

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Summary {
    /// the message's key: its UID (IMAP), its unique id (POP)
    pub key: String,
    #[serde(default)]
    pub uid: u32,
    /// the sender's name, or address
    pub from: String,
    pub from_addr: String,
    pub to: String,
    pub subject: String,
    /// Unix seconds
    pub date: i64,
    pub seen: bool,
    #[serde(default)]
    pub flagged: bool,
    #[serde(default)]
    pub answered: bool,
    #[serde(default)]
    pub size: u64,
    /// multipart/mixed: likely has attachments
    #[serde(default)]
    pub attach: bool,
}

/// a person: a name (maybe empty) and an address
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Person {
    pub name: String,
    pub addr: String,
}

impl Person {
    pub fn new(name: &str, addr: &str) -> Person {
        Person { name: name.trim().to_string(), addr: addr.trim().to_string() }
    }

    /// as people read it: the name, else the address
    pub fn short(&self) -> &str {
        if self.name.is_empty() { &self.addr } else { &self.name }
    }

    /// as it's typed in a field: "Name <addr>", or the address
    pub fn full(&self) -> String {
        if self.name.is_empty() { self.addr.clone() } else { format!("{} <{}>", self.name, self.addr) }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Detail {
    pub from: Person,
    pub reply_to: Vec<Person>,
    pub to: Vec<Person>,
    pub cc: Vec<Person>,
    pub subject: String,
    pub date: i64,
    pub message_id: String,
    pub references: Vec<String>,
    /// the text to read: text/plain, or the HTML made text
    pub text: String,
    /// (file name, size in bytes)
    pub attachments: Vec<(String, usize)>,
    /// the mail's own HTML part, when it has one (shown by the reader's web view: main.rs html)
    pub html: Option<String>,
    /// parts the HTML shows inline (`cid:` URLs): (Content-ID, MIME type, bytes)
    pub inline: Vec<(String, String, Vec<u8>)>,
}

/// at most this much inline content kept for the HTML view (a message's own images)
const INLINE_MAX: usize = 24 << 20;

fn people(a: Option<&Address>) -> Vec<Person> {
    let Some(a) = a else { return Vec::new() };
    a.iter().filter_map(|x| x.address().map(|addr| Person::new(x.name().unwrap_or(""), addr))).collect()
}

fn ids(v: &HeaderValue) -> Vec<String> {
    match v {
        HeaderValue::Text(t) => vec![t.to_string()],
        HeaderValue::TextList(l) => l.iter().map(|t| t.to_string()).collect(),
        _ => Vec::new(),
    }
}

fn is_mixed(m: &Message) -> bool {
    m.content_type().is_some_and(|c| c.ctype().eq_ignore_ascii_case("multipart") && c.subtype().is_some_and(|s| s.eq_ignore_ascii_case("mixed")))
}

/// a summary from the headers (the list's)
pub fn summary(header: &[u8]) -> Summary {
    let mut s = Summary::default();
    let Some(m) = MessageParser::default().parse_headers(header) else { return s };
    if let Some(p) = people(m.from()).into_iter().next() {
        s.from = p.short().to_string();
        s.from_addr = p.addr;
    }
    s.to = people(m.to()).iter().chain(people(m.cc()).iter()).map(|p| p.short().to_string()).collect::<Vec<_>>().join(", ");
    s.subject = m.subject().unwrap_or("").trim().to_string();
    s.date = m.date().map(|d| d.to_timestamp()).unwrap_or(0);
    s.attach = is_mixed(&m);
    s
}

/// a whole message, read
pub fn detail(raw: &[u8]) -> Detail {
    let Some(m) = MessageParser::default().parse(raw) else {
        return Detail { text: String::from_utf8_lossy(raw).into_owned(), ..Default::default() };
    };
    let mut d = Detail {
        from: people(m.from()).into_iter().next().unwrap_or_default(),
        reply_to: people(m.reply_to()),
        to: people(m.to()),
        cc: people(m.cc()),
        subject: m.subject().unwrap_or("").trim().to_string(),
        date: m.date().map(|x| x.to_timestamp()).unwrap_or(0),
        message_id: m.message_id().unwrap_or("").to_string(),
        references: ids(m.references()),
        ..Default::default()
    };
    if d.references.is_empty() {
        d.references = ids(m.in_reply_to());
    }
    // HTML-only mail made text here: mail-parser's own runs block elements together
    d.text = match m.text_part(0).map(|p| &p.body) {
        Some(PartType::Html(h)) => tidy(&html_to_text(h)),
        Some(_) => m.body_text(0).map(|t| tidy(&t)).unwrap_or_default(),
        None => m.body_html(0).map(|h| tidy(&html_to_text(&h))).unwrap_or_default(),
    };
    // the HTML part itself (mail-parser makes HTML of a text part when there is none: not that)
    d.html = m.html_part(0).and_then(|p| match &p.body {
        PartType::Html(h) if !h.trim().is_empty() => Some(h.to_string()),
        _ => None,
    });
    if d.html.is_some() {
        let mut kept = 0usize;
        for p in &m.parts {
            let Some(id) = p.content_id() else { continue };
            let data = p.contents();
            if data.is_empty() || kept + data.len() > INLINE_MAX {
                continue;
            }
            let mime = p
                .content_type()
                .map(|c| format!("{}/{}", c.ctype(), c.subtype().unwrap_or("octet-stream")).to_lowercase())
                .unwrap_or_else(|| "application/octet-stream".into());
            kept += data.len();
            d.inline.push((id.trim_matches(|c| c == '<' || c == '>').to_string(), mime, data.to_vec()));
        }
    }
    for a in m.attachments() {
        let name = a.attachment_name().map(str::to_string).unwrap_or_else(|| {
            a.content_type().map(|c| format!("{}/{}", c.ctype(), c.subtype().unwrap_or("?"))).unwrap_or_else(|| "attachment".into())
        });
        d.attachments.push((name, a.len()));
    }
    d
}

/// line ends made \n, runs of blank lines (HTML mail's) cut to one, trailing space gone
pub fn tidy(t: &str) -> String {
    let mut out = String::with_capacity(t.len());
    let mut blank = 0;
    for line in t.replace("\r\n", "\n").replace('\r', "\n").split('\n') {
        let l = line.trim_end();
        if l.trim().is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
            out.push('\n');
            continue;
        }
        blank = 0;
        out.push_str(l);
        out.push('\n');
    }
    out.trim().to_string()
}

/// HTML as plain text, for a message with no text part (mail-parser does this too; this one is
/// for the cases it leaves)
pub fn html_to_text(h: &str) -> String {
    let mut out = String::new();
    let mut rest = h;
    let mut skip: Option<&str> = None;
    while let Some(i) = rest.find('<') {
        if skip.is_none() {
            out.push_str(&entities(&rest[..i]));
        }
        let Some(j) = rest[i..].find('>') else { break };
        let tag = rest[i + 1..i + j].trim().to_ascii_lowercase();
        let name: String = tag.trim_start_matches('/').chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
        if let Some(s) = skip {
            if tag.starts_with('/') && name == s {
                skip = None;
            }
        } else if (name == "style" || name == "script" || name == "head") && !tag.starts_with('/') {
            skip = Some(if name == "style" { "style" } else if name == "script" { "script" } else { "head" });
        } else {
            match name.as_str() {
                "br" => out.push('\n'),
                "p" | "div" | "tr" | "h1" | "h2" | "h3" | "h4" | "blockquote" | "table" | "ul" | "ol" => out.push('\n'),
                "li" if !tag.starts_with('/') => out.push_str("\n• "),
                "td" if !tag.starts_with('/') => out.push(' '),
                _ => {}
            }
        }
        rest = &rest[i + j + 1..];
    }
    if skip.is_none() {
        out.push_str(&entities(rest));
    }
    // HTML's spaces: runs fold to one within a line
    out.lines().map(|l| l.split_whitespace().collect::<Vec<_>>().join(" ")).collect::<Vec<_>>().join("\n")
}

fn entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let end = after.find(';').filter(|&e| e <= 10);
        let decoded = end.and_then(|e| {
            let name = &after[..e];
            let c = match name {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" | "#39" => Some('\''),
                "nbsp" => Some(' '),
                "mdash" => Some('—'),
                "ndash" => Some('–'),
                "hellip" => Some('…'),
                "rsquo" => Some('’'),
                "lsquo" => Some('‘'),
                "rdquo" => Some('”'),
                "ldquo" => Some('“'),
                "copy" => Some('©'),
                _ => name
                    .strip_prefix("#x")
                    .or(name.strip_prefix("#X"))
                    .and_then(|h| u32::from_str_radix(h, 16).ok())
                    .or_else(|| name.strip_prefix('#').and_then(|d| d.parse().ok()))
                    .and_then(char::from_u32),
            };
            c.map(|c| (c, e))
        });
        match decoded {
            Some((c, e)) => {
                out.push(c);
                rest = &after[e + 1..];
            }
            None => {
                out.push('&');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// IMAP's INTERNALDATE ("16-Nov-2026 09:30:00 +0000")
pub fn parse_internaldate(s: &str) -> Option<i64> {
    let t = jiff::fmt::strtime::parse("%d-%b-%Y %H:%M:%S %z", s.trim()).ok()?;
    Some(t.to_timestamp().ok()?.as_second())
}

// ---- addresses typed ----

/// "Ann <ann@x>, bob@y; \"Lee, C\" <c@z>" -> people; Err(the part that isn't an address)
pub fn parse_people(s: &str) -> Result<Vec<Person>, String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let (mut quoted, mut angle) = (false, false);
    for c in s.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                cur.push(c);
            }
            '<' if !quoted => {
                angle = true;
                cur.push(c);
            }
            '>' if !quoted => {
                angle = false;
                cur.push(c);
            }
            ',' | ';' | '\n' if !quoted && !angle => parts.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    parts.push(cur);
    let mut out = Vec::new();
    for p in parts.iter().map(|p| p.trim()).filter(|p| !p.is_empty()) {
        let (name, addr) = match (p.rfind('<'), p.rfind('>')) {
            (Some(a), Some(b)) if a < b => (p[..a].trim().trim_matches('"').trim(), p[a + 1..b].trim()),
            _ => ("", p),
        };
        if !valid_addr(addr) {
            return Err(p.to_string());
        }
        out.push(Person::new(name, addr));
    }
    Ok(out)
}

pub fn valid_addr(a: &str) -> bool {
    let Some((local, domain)) = a.rsplit_once('@') else { return false };
    !local.is_empty() && !domain.is_empty() && !a.chars().any(|c| c.is_whitespace() || c == '<' || c == '>' || c == ',' || c.is_control())
}

// ---- writing ----

/// a header's text: as it is when it's plain ASCII, else RFC 2047 encoded words (UTF-8, base64),
/// none longer than 75 characters, folded
pub fn encode_word(s: &str) -> String {
    if s.chars().all(|c| (' '..='~').contains(&c)) && !s.contains("=?") {
        return s.to_string();
    }
    let mut words = Vec::new();
    let mut chunk = String::new();
    for c in s.chars() {
        if chunk.len() + c.len_utf8() > 45 {
            words.push(std::mem::take(&mut chunk));
        }
        chunk.push(c);
    }
    if !chunk.is_empty() {
        words.push(chunk);
    }
    words.iter().map(|w| format!("=?UTF-8?B?{}?=", crate::net::b64(w.as_bytes()))).collect::<Vec<_>>().join("\r\n ")
}

/// a person in a header: an encoded or quoted name, the address
pub fn header_person(p: &Person) -> String {
    if p.name.is_empty() {
        return p.addr.clone();
    }
    let name = if !p.name.is_ascii() {
        encode_word(&p.name)
    } else if p.name.chars().all(|c| c.is_ascii_alphanumeric() || " !#$%&'*+-/=?^_`{|}~".contains(c)) {
        p.name.clone()
    } else {
        format!("\"{}\"", p.name.replace('\\', "\\\\").replace('"', "\\\""))
    };
    format!("{name} <{}>", p.addr)
}

/// quoted-printable (RFC 2045), lines CRLF, at most 76 characters
pub fn quoted_printable(text: &str) -> String {
    let mut out = String::new();
    let lines: Vec<&str> = text.split('\n').collect();
    for (n, line) in lines.iter().enumerate() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let bytes = line.as_bytes();
        let mut col = 0;
        for (i, &b) in bytes.iter().enumerate() {
            let last = i + 1 == bytes.len();
            let enc = if b == b'=' || b >= 0x7f || (b < 0x20 && b != b'\t') || ((b == b' ' || b == b'\t') && last) {
                format!("={b:02X}")
            } else {
                (b as char).to_string()
            };
            if col + enc.len() > 75 {
                out.push_str("=\r\n");
                col = 0;
            }
            out.push_str(&enc);
            col += enc.len();
        }
        if n + 1 < lines.len() {
            out.push_str("\r\n");
        }
    }
    out
}

#[derive(Debug, Clone, Default)]
pub struct Outgoing {
    pub from: Person,
    pub to: Vec<Person>,
    pub cc: Vec<Person>,
    pub bcc: Vec<Person>,
    pub subject: String,
    pub body: String,
    pub in_reply_to: String,
    pub references: Vec<String>,
}

impl Outgoing {
    /// every address it goes to (Bcc included)
    pub fn recipients(&self) -> Vec<String> {
        let mut v: Vec<String> = self.to.iter().chain(&self.cc).chain(&self.bcc).map(|p| p.addr.clone()).collect();
        v.dedup();
        v
    }
}

fn random_hex(n: usize) -> String {
    use std::io::Read;
    let mut b = vec![0u8; n];
    if std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).is_err() {
        let t = jiff::Timestamp::now().as_nanosecond() as u128;
        for (i, x) in b.iter_mut().enumerate() {
            *x = (t >> ((i % 16) * 8)) as u8;
        }
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// the message's bytes; `date` the RFC 5322 date, `id` its Message-ID (with <>)
pub fn build(m: &Outgoing, date: &str, id: &str) -> Vec<u8> {
    let mut h = String::new();
    let list = |v: &[Person]| v.iter().map(header_person).collect::<Vec<_>>().join(",\r\n ");
    h.push_str(&format!("From: {}\r\n", header_person(&m.from)));
    if !m.to.is_empty() {
        h.push_str(&format!("To: {}\r\n", list(&m.to)));
    }
    if !m.cc.is_empty() {
        h.push_str(&format!("Cc: {}\r\n", list(&m.cc)));
    }
    h.push_str(&format!("Subject: {}\r\n", encode_word(&m.subject)));
    h.push_str(&format!("Date: {date}\r\n"));
    h.push_str(&format!("Message-ID: {id}\r\n"));
    if !m.in_reply_to.is_empty() {
        h.push_str(&format!("In-Reply-To: {}\r\n", m.in_reply_to));
    }
    if !m.references.is_empty() {
        h.push_str(&format!("References: {}\r\n", m.references.join("\r\n ")));
    }
    h.push_str("MIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n");
    let body = m.body.replace("\r\n", "\n");
    let plain = body.is_ascii() && body.lines().all(|l| l.len() <= 900) && !body.chars().any(|c| c.is_control() && c != '\n' && c != '\t');
    let encoded = if plain {
        h.push_str("Content-Transfer-Encoding: 7bit\r\n");
        body.replace('\n', "\r\n")
    } else {
        h.push_str("Content-Transfer-Encoding: quoted-printable\r\n");
        quoted_printable(&body)
    };
    let mut out = h.into_bytes();
    out.extend_from_slice(b"\r\n");
    out.extend_from_slice(encoded.as_bytes());
    if !out.ends_with(b"\r\n") {
        out.extend_from_slice(b"\r\n");
    }
    out
}

/// build with now's date and a new Message-ID at the sender's domain
pub fn build_now(m: &Outgoing) -> Vec<u8> {
    let date = jiff::Zoned::now().strftime("%a, %d %b %Y %H:%M:%S %z").to_string();
    let domain = m.from.addr.rsplit_once('@').map(|x| x.1).unwrap_or("titan.local");
    build(m, &date, &format!("<{}@{domain}>", random_hex(12)))
}

// ---- replies and forwards ----

fn prefixed(subject: &str, prefix: &str) -> String {
    let lower = subject.to_ascii_lowercase();
    let p = prefix.to_ascii_lowercase();
    if lower.starts_with(&format!("{p}:")) || (p == "fwd" && lower.starts_with("fw:")) {
        subject.to_string()
    } else {
        format!("{prefix}: {subject}")
    }
}

pub fn date_text(ts: i64) -> String {
    jiff::Timestamp::from_second(ts)
        .map(|t| t.to_zoned(jiff::tz::TimeZone::system()).strftime("%a %-d %b %Y, %H:%M").to_string())
        .unwrap_or_default()
}

/// a reply to d from `me` (my address): to its Reply-To or sender; `all`: and everyone else
/// on it but me
pub fn reply(d: &Detail, me: &Person, all: bool) -> Outgoing {
    let mut to = if d.reply_to.is_empty() { vec![d.from.clone()] } else { d.reply_to.clone() };
    let mut cc = Vec::new();
    let mine = |p: &Person| p.addr.eq_ignore_ascii_case(&me.addr);
    if all {
        for p in d.to.iter().chain(&d.cc) {
            if !mine(p) && !to.iter().chain(&cc).any(|q: &Person| q.addr.eq_ignore_ascii_case(&p.addr)) {
                cc.push(p.clone());
            }
        }
    }
    if to.iter().all(mine) && all && !cc.is_empty() {
        // a reply to my own message: to the people it went to
        to = std::mem::take(&mut cc);
    }
    let mut references = d.references.clone();
    if !d.message_id.is_empty() {
        references.push(format!("<{}>", d.message_id.trim_matches(|c| c == '<' || c == '>')));
    }
    references = references.into_iter().map(|r| if r.starts_with('<') { r } else { format!("<{r}>") }).collect();
    let quoted: String = d.text.lines().map(|l| if l.starts_with('>') { format!(">{l}\n") } else { format!("> {l}\n") }).collect();
    Outgoing {
        from: me.clone(),
        to,
        cc,
        subject: prefixed(&d.subject, "Re"),
        body: format!("\n\nOn {}, {} wrote:\n{quoted}", date_text(d.date), d.from.short()),
        in_reply_to: references.last().cloned().unwrap_or_default(),
        references,
        ..Default::default()
    }
}

pub fn forward(d: &Detail, me: &Person) -> Outgoing {
    let people = |v: &[Person]| v.iter().map(Person::full).collect::<Vec<_>>().join(", ");
    let mut body = format!(
        "\n\n---------- Forwarded message ----------\nFrom: {}\nDate: {}\nSubject: {}\nTo: {}\n",
        d.from.full(),
        date_text(d.date),
        d.subject,
        people(&d.to)
    );
    if !d.cc.is_empty() {
        body.push_str(&format!("Cc: {}\n", people(&d.cc)));
    }
    body.push('\n');
    body.push_str(&d.text);
    Outgoing { from: me.clone(), subject: prefixed(&d.subject, "Fwd"), body, ..Default::default() }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MSG: &[u8] = b"From: =?UTF-8?B?SsO8cmdlbg==?= <j@example.de>\r\n\
To: me@example.com, \"Lee, C\" <c@example.com>\r\n\
Cc: d@example.com\r\n\
Reply-To: list@example.org\r\n\
Subject: =?ISO-8859-1?Q?Gr=FC=DFe?=\r\n\
Date: Mon, 16 Nov 2026 09:30:00 +0000\r\n\
Message-ID: <abc@example.de>\r\n\
References: <r1@x> <r2@x>\r\n\
MIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=\"b\"\r\n\
\r\n\
--b\r\n\
Content-Type: text/plain; charset=iso-8859-1\r\n\
Content-Transfer-Encoding: quoted-printable\r\n\
\r\n\
Hallo, sch=F6n.\r\n\
\r\n\
\r\n\
\r\n\
Zweite Zeile\r\n\
--b\r\n\
Content-Type: application/pdf; name=\"plan.pdf\"\r\n\
Content-Disposition: attachment; filename=\"plan.pdf\"\r\n\
Content-Transfer-Encoding: base64\r\n\
\r\n\
JVBERi0xLjQK\r\n\
--b--\r\n";

    #[test]
    fn reads_a_message() {
        let s = summary(MSG);
        assert_eq!((s.from.as_str(), s.from_addr.as_str(), s.subject.as_str()), ("Jürgen", "j@example.de", "Grüße"));
        assert_eq!(s.to, "me@example.com, Lee, C, d@example.com");
        assert_eq!(s.date, 1_794_821_400);
        assert!(s.attach);
        let d = detail(MSG);
        assert_eq!(d.text, "Hallo, schön.\n\nZweite Zeile");
        assert_eq!(d.attachments, vec![("plan.pdf".to_string(), 9)]);
        assert_eq!(d.message_id, "abc@example.de");
        assert_eq!(d.references, vec!["r1@x", "r2@x"]);
        assert_eq!(d.reply_to, vec![Person::new("", "list@example.org")]);
    }

    #[test]
    fn html_part_and_inline_images() {
        let raw = b"From: a@x\r\nSubject: h\r\nMIME-Version: 1.0\r\nContent-Type: multipart/related; boundary=B\r\n\r\n--B\r\nContent-Type: multipart/alternative; boundary=A\r\n\r\n--A\r\nContent-Type: text/plain\r\n\r\nplain words\r\n--A\r\nContent-Type: text/html\r\n\r\n<p>rich <img src=\"cid:logo@x\"></p>\r\n--A--\r\n--B\r\nContent-Type: image/png\r\nContent-ID: <logo@x>\r\nContent-Transfer-Encoding: base64\r\n\r\niVBORw0KGgo=\r\n--B--\r\n";
        let d = detail(raw);
        assert_eq!(d.text, "plain words");
        assert!(d.html.as_deref().unwrap().contains("cid:logo@x"));
        assert_eq!(d.inline.len(), 1);
        assert_eq!(d.inline[0].0, "logo@x");
        assert_eq!(d.inline[0].1, "image/png");
        assert_eq!(d.inline[0].2, b"\x89PNG\r\n\x1a\n");
        // plain text only: no HTML made up for it
        let d = detail(b"From: a@x\r\nSubject: t\r\n\r\njust text\r\n");
        assert_eq!(d.html, None);
        assert!(d.inline.is_empty());
    }

    #[test]
    fn html_only() {
        let raw = b"From: a@x\r\nSubject: h\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<html><head><style>p{color:red}</style></head><body><p>One&nbsp;&amp; two</p><ul><li>three</li></ul>caf&#233; &#x2713;</body></html>\r\n";
        let d = detail(raw);
        assert_eq!(d.text, "One & two\n\n• three\ncafé ✓");
        assert_eq!(tidy(&html_to_text("<p>One&nbsp;&amp; two</p><ul><li>three</li></ul>caf&#233; &#x2713; &bogus")), "One & two\n\n• three\ncafé ✓ &bogus");
    }

    #[test]
    fn people_typed() {
        let p = parse_people("Ann <ann@x.com>, bob@y.org; \"Lee, C\" <c@z.net>").unwrap();
        assert_eq!(p, vec![Person::new("Ann", "ann@x.com"), Person::new("", "bob@y.org"), Person::new("Lee, C", "c@z.net")]);
        assert_eq!(parse_people("ann@x.com, not an address"), Err("not an address".into()));
        assert_eq!(parse_people("  ").unwrap(), vec![]);
        assert!(!valid_addr("a b@c"));
    }

    #[test]
    fn writes_a_message() {
        let m = Outgoing {
            from: Person::new("Jürgen Ö", "j@example.de"),
            to: vec![Person::new("Lee, C", "c@x.com")],
            cc: vec![Person::new("", "d@x.com")],
            bcc: vec![Person::new("", "e@x.com")],
            subject: "Grüße aus Köln".into(),
            body: "Hallo = schön\n.\nline with trailing space \n".into(),
            in_reply_to: "<abc@x>".into(),
            references: vec!["<r1@x>".into(), "<abc@x>".into()],
        };
        let raw = build(&m, "Mon, 16 Nov 2026 09:30:00 +0000", "<id1@example.de>");
        let text = String::from_utf8(raw.clone()).unwrap();
        assert!(text.contains("From: =?UTF-8?B?"));
        assert!(text.contains("To: \"Lee, C\" <c@x.com>\r\n"));
        assert!(!text.contains("e@x.com")); // Bcc isn't in the headers
        assert!(text.contains("Content-Transfer-Encoding: quoted-printable"));
        assert!(text.contains("Hallo =3D sch=C3=B6n\r\n.\r\nline with trailing space=20\r\n"));
        assert_eq!(m.recipients(), vec!["c@x.com", "d@x.com", "e@x.com"]);
        // and it reads back
        let d = detail(&raw);
        assert_eq!(d.from, Person::new("Jürgen Ö", "j@example.de"));
        assert_eq!(d.subject, "Grüße aus Köln");
        assert_eq!(d.text, "Hallo = schön\n.\nline with trailing space");
        assert_eq!(d.message_id, "id1@example.de");
        let s = summary(&raw);
        assert_eq!(s.date, 1_794_821_400);
        // plain ASCII stays 7bit
        let raw = build(&Outgoing { from: Person::new("", "a@b"), subject: "Hi".into(), body: "plain\n".into(), ..Default::default() }, "x", "<y>");
        assert!(String::from_utf8(raw).unwrap().ends_with("Content-Transfer-Encoding: 7bit\r\n\r\nplain\r\n"));
    }

    #[test]
    fn long_lines_fold() {
        let qp = quoted_printable(&"é".repeat(40));
        assert!(qp.lines().all(|l| l.len() <= 76), "{qp}");
        let w = encode_word(&"ü".repeat(60));
        assert!(w.split("\r\n ").all(|x| x.len() <= 75));
    }

    #[test]
    fn replies() {
        let d = detail(MSG);
        let me = Person::new("Me", "me@example.com");
        let r = reply(&d, &me, false);
        assert_eq!(r.to, vec![Person::new("", "list@example.org")]);
        assert_eq!(r.subject, "Re: Grüße");
        assert_eq!(r.in_reply_to, "<abc@example.de>");
        assert_eq!(r.references, vec!["<r1@x>", "<r2@x>", "<abc@example.de>"]);
        assert!(r.body.contains("Jürgen wrote:\n> Hallo, schön.\n> \n> Zweite Zeile\n"));
        let r = reply(&d, &me, true);
        assert_eq!(r.cc.iter().map(|p| p.addr.as_str()).collect::<Vec<_>>(), ["c@example.com", "d@example.com"]);
        let f = forward(&d, &me);
        assert_eq!(f.subject, "Fwd: Grüße");
        assert!(f.to.is_empty() && f.body.contains("From: Jürgen <j@example.de>"));
        assert_eq!(prefixed("RE: x", "Re"), "RE: x");
        assert_eq!(prefixed("Fw: x", "Fwd"), "Fw: x");
    }

    #[test]
    fn internaldate() {
        assert_eq!(parse_internaldate("16-Nov-2026 09:30:00 +0000"), Some(1_794_821_400));
        assert_eq!(parse_internaldate(" 6-Nov-2026 09:30:00 +0100"), Some(1_794_821_400 - 10 * 86400 - 3600));
    }
}
