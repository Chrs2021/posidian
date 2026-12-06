//! An IMAP4rev1 client (RFC 3501), the part a phone's mail app needs: sign in (LOGIN, or
//! AUTHENTICATE XOAUTH2 for Google), STARTTLS, LIST with the special-use flags (RFC 6154),
//! STATUS, SELECT, FETCH of headers, flags and whole messages (BODY.PEEK, so reading marks
//! nothing by itself), STORE, MOVE (RFC 6851; COPY, \Deleted and EXPUNGE where there's none) and
//! APPEND. Responses are parsed into values (atoms, strings, literals, lists); literals are read
//! by their length, as the protocol says.

use crate::mime::{self, Summary};
use crate::net::{self, Auth, Conn, Error, Result, Security};
use serde::{Deserialize, Serialize};

// ---- values ----

#[derive(Debug, Clone, PartialEq)]
pub enum V {
    Atom(String),
    Str(Vec<u8>),
    List(Vec<V>),
    Nil,
}

impl V {
    pub fn atom(&self) -> Option<&str> {
        match self {
            V::Atom(a) => Some(a),
            _ => None,
        }
    }

    pub fn is(&self, a: &str) -> bool {
        self.atom().is_some_and(|x| x.eq_ignore_ascii_case(a))
    }

    pub fn num(&self) -> Option<u64> {
        self.atom()?.parse().ok()
    }

    /// a string's bytes (an atom's too: a name can be either)
    pub fn bytes(&self) -> Option<&[u8]> {
        match self {
            V::Str(b) => Some(b),
            V::Atom(a) => Some(a.as_bytes()),
            _ => None,
        }
    }

    pub fn text(&self) -> String {
        self.bytes().map(|b| String::from_utf8_lossy(b).into_owned()).unwrap_or_default()
    }

    pub fn list(&self) -> &[V] {
        match self {
            V::List(l) => l,
            _ => &[],
        }
    }
}

/// a response's values. Literals are inline as on the wire: "{N}\r\n" then N bytes. A '[' that
/// starts a token is a response code, read as a list; inside an atom (BODY[HEADER.FIELDS (A B)])
/// it's part of the atom, to its ']'.
pub fn parse(buf: &[u8]) -> Vec<V> {
    let mut p = 0;
    let mut out = Vec::new();
    while let Some(v) = value(buf, &mut p) {
        out.push(v);
    }
    out
}

fn skip_spaces(b: &[u8], p: &mut usize) {
    while *p < b.len() && b[*p] == b' ' {
        *p += 1;
    }
}

fn value(b: &[u8], p: &mut usize) -> Option<V> {
    skip_spaces(b, p);
    if *p >= b.len() {
        return None;
    }
    match b[*p] {
        b'(' | b'[' => {
            let close = if b[*p] == b'(' { b')' } else { b']' };
            *p += 1;
            let mut items = Vec::new();
            loop {
                skip_spaces(b, p);
                if *p >= b.len() {
                    break;
                }
                if b[*p] == close {
                    *p += 1;
                    break;
                }
                if b[*p] == b')' || b[*p] == b']' {
                    // the other closer: unbalanced, take it as the end
                    *p += 1;
                    break;
                }
                match value(b, p) {
                    Some(v) => items.push(v),
                    None => break,
                }
            }
            Some(V::List(items))
        }
        b')' | b']' => {
            *p += 1;
            value(b, p)
        }
        b'"' => {
            *p += 1;
            let mut s = Vec::new();
            while *p < b.len() && b[*p] != b'"' {
                if b[*p] == b'\\' && *p + 1 < b.len() {
                    *p += 1;
                }
                s.push(b[*p]);
                *p += 1;
            }
            *p += 1;
            Some(V::Str(s))
        }
        b'{' => {
            let start = *p;
            let mut q = *p + 1;
            let mut n: usize = 0;
            let mut digits = 0;
            while q < b.len() && b[q].is_ascii_digit() {
                n = n.saturating_mul(10).saturating_add((b[q] - b'0') as usize);
                q += 1;
                digits += 1;
            }
            if q < b.len() && b[q] == b'+' {
                q += 1;
            }
            if digits > 0 && b[q..].starts_with(b"}\r\n") {
                let s = q + 3;
                let e = (s + n).min(b.len());
                *p = e;
                return Some(V::Str(b[s..e].to_vec()));
            }
            *p = start + 1;
            Some(V::Atom("{".into()))
        }
        _ => {
            let start = *p;
            let mut depth = 0;
            while *p < b.len() {
                let c = b[*p];
                if c == b'[' {
                    depth += 1;
                } else if c == b']' && depth > 0 {
                    depth -= 1;
                } else if depth == 0 && (c == b' ' || c == b'(' || c == b')' || c == b']' || c == b'\r' || c == b'\n') {
                    break;
                }
                *p += 1;
            }
            if *p == start {
                *p += 1;
                return value(b, p);
            }
            let a = String::from_utf8_lossy(&b[start..*p]).into_owned();
            Some(if a.eq_ignore_ascii_case("NIL") { V::Nil } else { V::Atom(a) })
        }
    }
}

/// the literal a line ends with ("{123}" or "{123+}"), if any
fn literal_len(line: &[u8]) -> Option<usize> {
    let l = line.strip_suffix(b"}")?;
    let open = l.iter().rposition(|&c| c == b'{')?;
    let d = &l[open + 1..];
    let d = d.strip_suffix(b"+").unwrap_or(d);
    if d.is_empty() || !d.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(d).ok()?.parse().ok()
}

/// one response, its literals read and kept inline
pub fn read_raw(c: &mut Conn) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let line = c.read_line()?;
        let lit = literal_len(&line);
        out.extend_from_slice(&line);
        match lit {
            Some(n) => {
                if n > 200 << 20 {
                    return Err(Error::Protocol("literal too large".into()));
                }
                out.extend_from_slice(b"\r\n");
                out.extend(c.read_exact(n)?);
            }
            None => return Ok(out),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Resp {
    /// "*", "+" or the command's tag
    pub tag: String,
    pub vals: Vec<V>,
    /// the line as text (a human-readable reason after OK/NO/BAD)
    pub text: String,
}

impl Resp {
    pub fn from_raw(raw: &[u8]) -> Resp {
        let text = String::from_utf8_lossy(&raw[..raw.iter().position(|&c| c == b'\r').unwrap_or(raw.len())]).into_owned();
        let sp = raw.iter().position(|&c| c == b' ').unwrap_or(raw.len());
        let tag = String::from_utf8_lossy(&raw[..sp]).into_owned();
        let vals = if sp < raw.len() { parse(&raw[sp + 1..]) } else { Vec::new() };
        Resp { tag, vals, text }
    }

    /// the words after the status (OK/NO/BAD) and any [code]
    pub fn reason(&self) -> String {
        let mut words = self.text.splitn(3, ' ').nth(2).unwrap_or("").trim().to_string();
        if words.starts_with('[')
            && let Some(i) = words.find(']')
        {
            words = words[i + 1..].trim().to_string();
        }
        if words.is_empty() { self.text.clone() } else { words }
    }

    /// "* 12 EXISTS" -> (12, "EXISTS")
    pub fn numbered(&self) -> Option<(u64, String)> {
        Some((self.vals.first()?.num()?, self.vals.get(1)?.atom()?.to_ascii_uppercase()))
    }

    /// "* OK [CODE value]": (CODE, value)
    pub fn code(&self) -> Option<(String, &V)> {
        let l = self.vals.get(1)?.list();
        Some((l.first()?.atom()?.to_ascii_uppercase(), l.get(1).unwrap_or(&V::Nil)))
    }
}

// ---- strings sent ----

/// an argument: a quoted string where it can be, else a literal (sent after the server's go-ahead)
enum Arg<'a> {
    Raw(&'a str),
    Str(&'a [u8]),
}

fn quotable(s: &[u8]) -> bool {
    s.len() < 1000 && s.iter().all(|&c| (0x20..0x7f).contains(&c))
}

fn quote(s: &[u8]) -> String {
    let mut o = String::from("\"");
    for &c in s {
        if c == b'"' || c == b'\\' {
            o.push('\\');
        }
        o.push(c as char);
    }
    o.push('"');
    o
}

// ---- modified UTF-7 (RFC 3501 5.1.3), for folder names ----

pub fn decode_mutf7(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let Some(j) = after.find('-') else {
            out.push_str(&rest[i..]);
            return out;
        };
        let enc = &after[..j];
        if enc.is_empty() {
            out.push('&');
        } else {
            use base64::{Engine, engine::general_purpose::STANDARD_NO_PAD};
            let b = STANDARD_NO_PAD.decode(enc.replace(',', "/")).unwrap_or_default();
            let units: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
            out.push_str(&String::from_utf16_lossy(&units));
        }
        rest = &after[j + 1..];
    }
    out.push_str(rest);
    out
}

pub fn encode_mutf7(s: &str) -> String {
    use base64::{Engine, engine::general_purpose::STANDARD_NO_PAD};
    let mut out = String::new();
    let mut pending: Vec<u16> = Vec::new();
    let flush = |out: &mut String, pending: &mut Vec<u16>| {
        if !pending.is_empty() {
            let bytes: Vec<u8> = pending.iter().flat_map(|u| u.to_be_bytes()).collect();
            out.push('&');
            out.push_str(&STANDARD_NO_PAD.encode(bytes).replace('/', ","));
            out.push('-');
            pending.clear();
        }
    };
    for ch in s.chars() {
        if (' '..='~').contains(&ch) {
            flush(&mut out, &mut pending);
            if ch == '&' {
                out.push_str("&-");
            } else {
                out.push(ch);
            }
        } else {
            let mut buf = [0u16; 2];
            pending.extend_from_slice(ch.encode_utf16(&mut buf));
        }
    }
    flush(&mut out, &mut pending);
    out
}

// ---- folders ----

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Special {
    Inbox,
    Sent,
    Drafts,
    Trash,
    Junk,
    Archive,
    All,
    Flagged,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Folder {
    /// the server's name (modified UTF-7), as sent back to it
    pub name: String,
    /// for people: decoded, the path shown with " / ", Gmail's "[Gmail]/" left off
    pub display: String,
    pub special: Option<Special>,
    /// can't be opened (a level of the tree only)
    pub noselect: bool,
    pub total: Option<u32>,
    pub unseen: Option<u32>,
}

/// the special-use flags (RFC 6154), else the usual names
pub fn special_of(name: &str, flags: &[String]) -> Option<Special> {
    let has = |f: &str| flags.iter().any(|x| x.eq_ignore_ascii_case(f));
    if name.eq_ignore_ascii_case("INBOX") {
        return Some(Special::Inbox);
    }
    for (f, s) in [("\\Sent", Special::Sent), ("\\Drafts", Special::Drafts), ("\\Trash", Special::Trash), ("\\Junk", Special::Junk), ("\\Archive", Special::Archive), ("\\All", Special::All), ("\\Flagged", Special::Flagged)] {
        if has(f) {
            return Some(s);
        }
    }
    let last = name.rsplit(['/', '.']).next().unwrap_or(name).to_ascii_lowercase();
    match last.as_str() {
        "sent" | "sent mail" | "sent items" | "sent messages" => Some(Special::Sent),
        "drafts" | "draft" => Some(Special::Drafts),
        "trash" | "deleted" | "deleted items" | "deleted messages" | "bin" => Some(Special::Trash),
        "junk" | "spam" | "junk e-mail" | "bulk mail" => Some(Special::Junk),
        "archive" | "archives" => Some(Special::Archive),
        _ => None,
    }
}

fn display_name(name: &str, delim: Option<char>) -> String {
    let d = decode_mutf7(name);
    if d.eq_ignore_ascii_case("INBOX") {
        return "Inbox".into();
    }
    let d = d.strip_prefix("[Gmail]/").or(d.strip_prefix("[Google Mail]/")).unwrap_or(&d).to_string();
    match delim {
        Some(c) => d.split(c).collect::<Vec<_>>().join(" / "),
        None => d,
    }
}

/// a LIST response's folder
pub fn folder_of(r: &Resp) -> Option<Folder> {
    if !r.vals.first()?.is("LIST") {
        return None;
    }
    let flags: Vec<String> = r.vals.get(1)?.list().iter().filter_map(|v| v.atom().map(str::to_string)).collect();
    let delim = r.vals.get(2).and_then(|v| v.text().chars().next());
    let name = r.vals.get(3)?.text();
    let noselect = flags.iter().any(|f| f.eq_ignore_ascii_case("\\Noselect") || f.eq_ignore_ascii_case("\\NonExistent"));
    Some(Folder { display: display_name(&name, delim), special: special_of(&name, &flags), noselect, name, total: None, unseen: None })
}

/// folders in the order people look for them: Inbox, the special ones, then the rest by name
pub fn sort_folders(f: &mut [Folder]) {
    let rank = |s: Option<Special>| match s {
        Some(Special::Inbox) => 0,
        Some(Special::Drafts) => 1,
        Some(Special::Sent) => 2,
        Some(Special::Archive) => 3,
        Some(Special::All) => 4,
        Some(Special::Flagged) => 5,
        Some(Special::Junk) => 6,
        Some(Special::Trash) => 7,
        None => 8,
    };
    f.sort_by(|a, b| rank(a.special).cmp(&rank(b.special)).then_with(|| a.display.to_lowercase().cmp(&b.display.to_lowercase())));
}

// ---- the session ----

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Selected {
    pub name: String,
    pub exists: u32,
    pub uidvalidity: u32,
    pub uidnext: u32,
}

pub struct Session {
    conn: Conn,
    tag: u32,
    pub caps: Vec<String>,
    pub selected: Option<Selected>,
}

impl Session {
    pub fn connect(host: &str, port: u16, sec: Security, auth: &Auth) -> Result<Session> {
        let conn = Conn::connect(host, port, sec == Security::Tls, net::CONNECT)?;
        Self::start(conn, host, sec, auth)
    }

    /// over a connection made (tests: plain TCP)
    pub fn start(conn: Conn, host: &str, sec: Security, auth: &Auth) -> Result<Session> {
        let mut s = Session { conn, tag: 0, caps: Vec::new(), selected: None };
        let greet = Resp::from_raw(&read_raw(&mut s.conn)?);
        if greet.tag != "*" || !(greet.vals.first().is_some_and(|v| v.is("OK") || v.is("PREAUTH"))) {
            return Err(Error::Protocol(format!("greeting: {}", greet.text)));
        }
        let preauth = greet.vals[0].is("PREAUTH");
        s.capability()?;
        if sec == Security::StartTls {
            if !s.has("STARTTLS") {
                return Err(Error::Server("this server offers no STARTTLS".into()));
            }
            s.command("STARTTLS")?;
            s.conn.start_tls(host)?;
            s.capability()?;
        }
        if !preauth {
            s.login(auth)?;
            s.capability()?;
        }
        Ok(s)
    }

    pub fn has(&self, cap: &str) -> bool {
        self.caps.iter().any(|c| c.eq_ignore_ascii_case(cap))
    }

    fn capability(&mut self) -> Result<()> {
        let rs = self.command("CAPABILITY")?;
        self.caps = rs
            .iter()
            .filter(|r| r.vals.first().is_some_and(|v| v.is("CAPABILITY")))
            .flat_map(|r| r.vals[1..].iter().filter_map(|v| v.atom().map(str::to_string)))
            .collect();
        Ok(())
    }

    fn next_tag(&mut self) -> String {
        self.tag += 1;
        format!("T{}", self.tag)
    }

    /// send a command, its literals after each go-ahead; the untagged responses
    fn command_args(&mut self, args: &[Arg]) -> Result<Vec<Resp>> {
        let tag = self.next_tag();
        let mut line = format!("{tag}");
        for a in args {
            line.push(' ');
            match a {
                Arg::Raw(s) => line.push_str(s),
                Arg::Str(b) if quotable(b) => line.push_str(&quote(b)),
                Arg::Str(b) => {
                    line.push_str(&format!("{{{}}}", b.len()));
                    self.conn.send_line(&line)?;
                    self.go_ahead()?;
                    self.conn.write_all(b)?;
                    line.clear();
                }
            }
        }
        self.conn.send_line(&line)?;
        self.finish(&tag)
    }

    fn go_ahead(&mut self) -> Result<()> {
        loop {
            let r = Resp::from_raw(&read_raw(&mut self.conn)?);
            match r.tag.as_str() {
                "+" => return Ok(()),
                "*" => continue,
                _ => return Err(Error::Server(r.reason())),
            }
        }
    }

    /// read to the tagged answer: the untagged ones, or the error
    fn finish(&mut self, tag: &str) -> Result<Vec<Resp>> {
        let mut out = Vec::new();
        loop {
            let raw = read_raw(&mut self.conn)?;
            let r = Resp::from_raw(&raw);
            if r.tag == tag {
                return match r.vals.first() {
                    Some(v) if v.is("OK") => Ok(out),
                    _ => Err(Error::Server(r.reason())),
                };
            }
            if r.tag == "*" && r.vals.first().is_some_and(|v| v.is("BYE")) {
                // the server is closing: the answer won't come
                return Err(Error::Offline(r.reason()));
            }
            out.push(r);
        }
    }

    pub fn command(&mut self, cmd: &str) -> Result<Vec<Resp>> {
        self.command_args(&[Arg::Raw(cmd)])
    }

    fn login(&mut self, auth: &Auth) -> Result<()> {
        let as_auth = |e: Error| match e {
            Error::Server(m) => Error::Auth(m),
            e => e,
        };
        match auth {
            Auth::Password { user, pass } => {
                if self.has("LOGINDISABLED") {
                    return Err(Error::Auth("the server takes no password without TLS".into()));
                }
                self.command_args(&[Arg::Raw("LOGIN"), Arg::Str(user.as_bytes()), Arg::Str(pass.as_bytes())]).map_err(as_auth)?;
            }
            Auth::OAuth { user, token } => {
                let ir = net::xoauth2(user, token);
                let tag = self.next_tag();
                if self.has("SASL-IR") {
                    self.conn.send_line(&format!("{tag} AUTHENTICATE XOAUTH2 {ir}"))?;
                } else {
                    self.conn.send_line(&format!("{tag} AUTHENTICATE XOAUTH2"))?;
                    self.go_ahead()?;
                    self.conn.send_line(&ir)?;
                }
                // a refusal comes as a challenge holding the reason (JSON): answer it empty
                let mut why = String::new();
                loop {
                    let r = Resp::from_raw(&read_raw(&mut self.conn)?);
                    if r.tag == "+" {
                        let j = net::unb64(r.text.trim_start_matches('+').trim());
                        let v: serde_json::Value = serde_json::from_slice(&j).unwrap_or_default();
                        why = v["status"].as_str().map(|s| format!("token refused ({s})")).unwrap_or_default();
                        self.conn.send_line("")?;
                        continue;
                    }
                    if r.tag == tag {
                        if r.vals.first().is_some_and(|v| v.is("OK")) {
                            break;
                        }
                        return Err(Error::Auth(if why.is_empty() { r.reason() } else { why }));
                    }
                }
            }
        }
        Ok(())
    }

    pub fn logout(mut self) {
        let _ = self.command("LOGOUT");
    }

    pub fn noop(&mut self) -> Result<()> {
        self.command("NOOP").map(|_| ())
    }

    /// every folder; with counts (STATUS) for those that can be opened, `status` at most
    pub fn folders(&mut self, status: usize) -> Result<Vec<Folder>> {
        let rs = self.command("LIST \"\" \"*\"")?;
        let mut f: Vec<Folder> = rs.iter().filter_map(folder_of).collect();
        sort_folders(&mut f);
        for x in f.iter_mut().filter(|x| !x.noselect).take(status) {
            if let Ok(rs) = self.command_args(&[Arg::Raw("STATUS"), Arg::Str(x.name.as_bytes()), Arg::Raw("(MESSAGES UNSEEN)")]) {
                for r in rs.iter().filter(|r| r.vals.first().is_some_and(|v| v.is("STATUS"))) {
                    let l = r.vals.get(2).map(V::list).unwrap_or(&[]);
                    for kv in l.chunks(2) {
                        let n = kv.get(1).and_then(V::num).map(|n| n as u32);
                        if kv[0].is("MESSAGES") {
                            x.total = n;
                        } else if kv[0].is("UNSEEN") {
                            x.unseen = n;
                        }
                    }
                }
            }
        }
        Ok(f)
    }

    pub fn select(&mut self, name: &str) -> Result<Selected> {
        self.selected = None;
        let rs = self.command_args(&[Arg::Raw("SELECT"), Arg::Str(name.as_bytes())])?;
        let mut s = Selected { name: name.into(), ..Default::default() };
        for r in &rs {
            if let Some((n, what)) = r.numbered()
                && what == "EXISTS"
            {
                s.exists = n as u32;
            }
            if let Some((code, v)) = r.code() {
                match code.as_str() {
                    "UIDVALIDITY" => s.uidvalidity = v.num().unwrap_or(0) as u32,
                    "UIDNEXT" => s.uidnext = v.num().unwrap_or(0) as u32,
                    _ => {}
                }
            }
        }
        self.selected = Some(s.clone());
        Ok(s)
    }

    fn ensure(&mut self, folder: &str) -> Result<()> {
        if self.selected.as_ref().is_some_and(|s| s.name == folder) {
            return Ok(());
        }
        self.select(folder).map(|_| ())
    }

    /// the summaries of messages by sequence numbers lo..=hi, newest first
    pub fn summaries(&mut self, lo: u32, hi: u32) -> Result<Vec<Summary>> {
        if hi == 0 || lo > hi {
            return Ok(Vec::new());
        }
        let rs = self.command(&format!("FETCH {lo}:{hi} (UID FLAGS RFC822.SIZE INTERNALDATE BODY.PEEK[HEADER.FIELDS ({})])", mime::SUMMARY_FIELDS))?;
        let mut out: Vec<Summary> = rs.iter().filter_map(summary_of).collect();
        out.sort_by(|a, b| b.uid.cmp(&a.uid));
        out.dedup_by_key(|s| s.uid);
        Ok(out)
    }

    /// a whole message (RFC 822 bytes), not marking it read
    pub fn message(&mut self, folder: &str, uid: u32) -> Result<Vec<u8>> {
        self.ensure(folder)?;
        let rs = self.command(&format!("UID FETCH {uid} (UID BODY.PEEK[])"))?;
        for r in &rs {
            if let Some(items) = fetch_items(r) {
                for kv in items.chunks(2) {
                    if kv[0].is("BODY[]")
                        && let Some(b) = kv.get(1).and_then(V::bytes)
                    {
                        return Ok(b.to_vec());
                    }
                }
            }
        }
        Err(Error::Server("the message is gone".into()))
    }

    /// add or take away a flag (\Seen, \Flagged, \Answered)
    pub fn flag(&mut self, folder: &str, uid: u32, flag: &str, on: bool) -> Result<()> {
        self.ensure(folder)?;
        self.command(&format!("UID STORE {uid} {}FLAGS.SILENT ({flag})", if on { "+" } else { "-" })).map(|_| ())
    }

    pub fn move_to(&mut self, folder: &str, uid: u32, to: &str) -> Result<()> {
        self.ensure(folder)?;
        if self.has("MOVE") {
            return self.command_args(&[Arg::Raw(&format!("UID MOVE {uid}")), Arg::Str(to.as_bytes())]).map(|_| ());
        }
        self.command_args(&[Arg::Raw(&format!("UID COPY {uid}")), Arg::Str(to.as_bytes())])?;
        self.expunge(uid)
    }

    /// gone for good: \Deleted, then expunged (UID EXPUNGE where it's offered: only this one)
    pub fn expunge(&mut self, uid: u32) -> Result<()> {
        self.command(&format!("UID STORE {uid} +FLAGS.SILENT (\\Deleted)"))?;
        if self.has("UIDPLUS") {
            self.command(&format!("UID EXPUNGE {uid}"))?;
        } else {
            self.command("EXPUNGE")?;
        }
        Ok(())
    }

    pub fn delete(&mut self, folder: &str, uid: u32) -> Result<()> {
        self.ensure(folder)?;
        self.expunge(uid)
    }

    /// keep a message in a folder (a copy of what was sent, in Sent)
    pub fn append(&mut self, folder: &str, flags: &str, msg: &[u8]) -> Result<()> {
        let tag = self.next_tag();
        let name = if quotable(folder.as_bytes()) { quote(folder.as_bytes()) } else { return Err(Error::Other("folder name".into())) };
        self.conn.send_line(&format!("{tag} APPEND {name} ({flags}) {{{}}}", msg.len()))?;
        self.go_ahead()?;
        self.conn.write_all(msg)?;
        self.conn.write_all(b"\r\n")?;
        self.finish(&tag).map(|_| ())
    }
}

/// a FETCH response's items: [key, value, key, value, ...]
fn fetch_items(r: &Resp) -> Option<&[V]> {
    if r.tag != "*" || !r.vals.get(1)?.is("FETCH") {
        return None;
    }
    Some(r.vals.get(2)?.list())
}

/// a summary from "* n FETCH (UID .. FLAGS (..) RFC822.SIZE .. INTERNALDATE ".." BODY[...] {..})"
pub fn summary_of(r: &Resp) -> Option<Summary> {
    let items = fetch_items(r)?;
    let mut uid = None;
    let mut flags = Vec::new();
    let mut size = 0;
    let mut internal = String::new();
    let mut header: &[u8] = &[];
    for kv in items.chunks(2) {
        let (k, v) = (&kv[0], kv.get(1).unwrap_or(&V::Nil));
        let key = k.atom().unwrap_or("").to_ascii_uppercase();
        if key == "UID" {
            uid = v.num();
        } else if key == "FLAGS" {
            flags = v.list().iter().filter_map(|f| f.atom().map(str::to_string)).collect();
        } else if key == "RFC822.SIZE" {
            size = v.num().unwrap_or(0);
        } else if key == "INTERNALDATE" {
            internal = v.text();
        } else if key.starts_with("BODY[HEADER") {
            header = v.bytes().unwrap_or(&[]);
        }
    }
    let mut s = mime::summary(header);
    s.uid = uid? as u32;
    s.key = s.uid.to_string();
    s.size = size;
    if s.date == 0 {
        s.date = mime::parse_internaldate(&internal).unwrap_or(0);
    }
    let has = |f: &str| flags.iter().any(|x| x.eq_ignore_ascii_case(f));
    s.seen = has("\\Seen");
    s.flagged = has("\\Flagged");
    s.answered = has("\\Answered");
    Some(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::testing::{conn, serve};

    #[test]
    fn values() {
        let v = parse(b"LIST (\\HasNoChildren \\Sent) \"/\" \"[Gmail]/Sent Mail\"");
        assert_eq!(v[0], V::Atom("LIST".into()));
        assert_eq!(v[1].list().len(), 2);
        assert_eq!(v[2].text(), "/");
        assert_eq!(v[3].text(), "[Gmail]/Sent Mail");
        let v = parse(b"12 FETCH (UID 40 BODY[HEADER.FIELDS (FROM SUBJECT)] {9}\r\nSubject:x FLAGS (\\Seen))");
        let items = v[2].list();
        assert_eq!(items[0], V::Atom("UID".into()));
        assert_eq!(items[2], V::Atom("BODY[HEADER.FIELDS (FROM SUBJECT)]".into()));
        assert_eq!(items[3], V::Str(b"Subject:x".to_vec()));
        assert_eq!(items[5].list()[0], V::Atom("\\Seen".into()));
        let v = parse(b"OK [UIDVALIDITY 3857529045] UIDs valid");
        assert_eq!(v[1].list()[1].num(), Some(3857529045));
        let v = parse(b"(\"a \\\"q\\\" b\" NIL {0}\r\n)");
        assert_eq!(v[0].list(), &[V::Str(b"a \"q\" b".to_vec()), V::Nil, V::Str(vec![])]);
        assert_eq!(literal_len(b"* 1 FETCH (BODY[] {123}"), Some(123));
        assert_eq!(literal_len(b"A APPEND x {5+}"), Some(5));
        assert_eq!(literal_len(b"* OK {abc}"), None);
    }

    #[test]
    fn mutf7() {
        assert_eq!(decode_mutf7("Entw&APw-rfe"), "Entwürfe");
        assert_eq!(decode_mutf7("&ZeVnLIqe-"), "日本語");
        assert_eq!(decode_mutf7("A&-B"), "A&B");
        for s in ["Entwürfe", "日本語/メール", "Tom & Jerry", "plain"] {
            assert_eq!(decode_mutf7(&encode_mutf7(s)), s);
        }
        assert_eq!(encode_mutf7("Entwürfe"), "Entw&APw-rfe");
    }

    #[test]
    fn folder_names_and_order() {
        let r = Resp::from_raw(b"* LIST (\\HasNoChildren \\Trash) \"/\" \"[Gmail]/Bin\"");
        let f = folder_of(&r).unwrap();
        assert_eq!((f.display.as_str(), f.special), ("Bin", Some(Special::Trash)));
        let r = Resp::from_raw(b"* LIST (\\Noselect \\HasChildren) \"/\" \"[Gmail]\"");
        assert!(folder_of(&r).unwrap().noselect);
        let r = Resp::from_raw(b"* LIST () \".\" INBOX.Work.2026");
        assert_eq!(folder_of(&r).unwrap().display, "INBOX / Work / 2026");
        let r = Resp::from_raw(b"* LIST () \"/\" {12}\r\nSent Message");
        let f = folder_of(&r).unwrap();
        assert_eq!(f.name, "Sent Message");
        let mut v: Vec<Folder> = ["Zeta", "Trash", "INBOX", "Sent", "Alpha"]
            .iter()
            .map(|n| Folder { name: n.to_string(), display: display_name(n, Some('/')), special: special_of(n, &[]), noselect: false, total: None, unseen: None })
            .collect();
        sort_folders(&mut v);
        assert_eq!(v.iter().map(|f| f.display.as_str()).collect::<Vec<_>>(), ["Inbox", "Sent", "Trash", "Alpha", "Zeta"]);
    }

    fn s(x: &str) -> String {
        x.to_string()
    }

    #[test]
    fn session_with_password() {
        let hdr = "From: Ann <ann@example.com>\r\nSubject: Hello\r\nDate: Mon, 16 Nov 2026 09:30:00 +0000\r\n\r\n";
        let (port, h) = serve(vec![
            ("S", s("* OK IMAP ready\r\n")),
            ("C", s("T1 CAPABILITY")),
            ("S", s("* CAPABILITY IMAP4rev1 AUTH=PLAIN\r\nT1 OK done\r\n")),
            // a password with a quote goes quoted and escaped
            ("C", s("T2 LOGIN \"me@example.com\" \"pa\\\"ss\"")),
            ("S", s("T2 OK [CAPABILITY IMAP4rev1 MOVE UIDPLUS] Logged in\r\n")),
            ("C", s("T3 CAPABILITY")),
            ("S", s("* CAPABILITY IMAP4rev1 MOVE UIDPLUS\r\nT3 OK done\r\n")),
            ("C", s("T4 SELECT \"INBOX\"")),
            ("S", s("* FLAGS (\\Seen)\r\n* 2 EXISTS\r\n* OK [UIDVALIDITY 77] ok\r\n* OK [UIDNEXT 9] ok\r\nT4 OK [READ-WRITE] done\r\n")),
            ("C", s("T5 FETCH 1:2 (UID FLAGS RFC822.SIZE INTERNALDATE BODY.PEEK[HEADER.FIELDS (")),
            (
                "S",
                format!(
                    "* 1 FETCH (UID 5 FLAGS (\\Seen) RFC822.SIZE 100 INTERNALDATE \"16-Nov-2026 09:30:00 +0000\" BODY[HEADER.FIELDS (FROM SUBJECT DATE)] {{{}}}\r\n{hdr})\r\n\
                     * 2 FETCH (UID 8 FLAGS () RFC822.SIZE 200 INTERNALDATE \"16-Nov-2026 10:00:00 +0000\" BODY[HEADER.FIELDS (FROM SUBJECT DATE)] {{4}}\r\n\r\n\r\n)\r\nT5 OK done\r\n",
                    hdr.len()
                ),
            ),
            ("C", s("T6 UID FETCH 8 (UID BODY.PEEK[])")),
            ("S", s("* 2 FETCH (UID 8 BODY[] {11}\r\nSubject: x\n)\r\nT6 OK done\r\n")),
            ("C", s("T7 UID STORE 8 +FLAGS.SILENT (\\Seen)")),
            ("S", s("T7 OK done\r\n")),
            ("C", s("T8 UID MOVE 8 \"Trash\"")),
            ("S", s("* 2 EXPUNGE\r\nT8 OK done\r\n")),
            ("C", s("T9 APPEND \"Sent\" (\\Seen) {5}")),
            ("S", s("+ go ahead\r\n")),
            ("C", s("hello")),
            ("S", s("T9 OK [APPENDUID 1 2] done\r\n")),
            ("C", s("T10 LOGOUT")),
            ("S", s("* BYE\r\nT10 OK\r\n")),
        ]);
        let auth = Auth::Password { user: "me@example.com".into(), pass: "pa\"ss".into() };
        let mut ses = Session::start(conn(port), "127.0.0.1", Security::None, &auth).unwrap();
        assert!(ses.has("MOVE"));
        let sel = ses.select("INBOX").unwrap();
        assert_eq!((sel.exists, sel.uidvalidity, sel.uidnext), (2, 77, 9));
        let list = ses.summaries(1, 2).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].uid, 8); // newest first
        assert!(!list[0].seen);
        assert_eq!(list[0].date, 1_794_823_200); // INTERNALDATE when there's no Date:
        assert_eq!((list[1].from.as_str(), list[1].subject.as_str(), list[1].seen, list[1].size), ("Ann", "Hello", true, 100));
        assert_eq!(list[1].date, 1_794_821_400);
        assert_eq!(ses.message("INBOX", 8).unwrap(), b"Subject: x\n");
        ses.flag("INBOX", 8, "\\Seen", true).unwrap();
        ses.move_to("INBOX", 8, "Trash").unwrap();
        ses.append("Sent", "\\Seen", b"hello").unwrap();
        ses.logout();
        h.join().unwrap().unwrap();
    }

    #[test]
    fn xoauth2_refused() {
        let (port, h) = serve(vec![
            ("S", s("* OK Gimap ready\r\n")),
            ("C", s("T1 CAPABILITY")),
            ("S", s("* CAPABILITY IMAP4rev1 SASL-IR AUTH=XOAUTH2\r\nT1 OK\r\n")),
            ("C", s(&format!("T2 AUTHENTICATE XOAUTH2 {}", net::xoauth2("me@gmail.com", "tok")))),
            ("S", format!("+ {}\r\n", net::b64(b"{\"status\":\"401\",\"schemes\":\"Bearer\"}"))),
            ("C", s("")),
            ("S", s("T2 NO [AUTHENTICATIONFAILED] Invalid credentials (Failure)\r\n")),
        ]);
        let auth = Auth::OAuth { user: "me@gmail.com".into(), token: "tok".into() };
        let e = Session::start(conn(port), "127.0.0.1", Security::None, &auth).err().unwrap();
        assert_eq!(e, Error::Auth("token refused (401)".into()));
        h.join().unwrap().unwrap();
    }

    #[test]
    fn folders_with_counts_and_literal_login() {
        let (port, h) = serve(vec![
            ("S", s("* OK ready\r\n")),
            ("C", s("T1 CAPABILITY")),
            ("S", s("* CAPABILITY IMAP4rev1\r\nT1 OK\r\n")),
            // a password that isn't plain ASCII goes as a literal
            ("C", s("T2 LOGIN \"me\" {5}")),
            ("S", s("+ ok\r\n")),
            ("C", s("päss")), // the literal, then the rest of the command (nothing) and its CRLF
            ("S", s("T2 OK\r\n")),
            ("C", s("T3 CAPABILITY")),
            ("S", s("* CAPABILITY IMAP4rev1\r\nT3 OK\r\n")),
            ("C", s("T4 LIST \"\" \"*\"")),
            ("S", s("* LIST (\\HasNoChildren) \"/\" INBOX\r\n* LIST (\\Noselect) \"/\" \"[Gmail]\"\r\n* LIST (\\Sent) \"/\" \"[Gmail]/Sent Mail\"\r\nT4 OK\r\n")),
            ("C", s("T5 STATUS \"INBOX\" (MESSAGES UNSEEN)")),
            ("S", s("* STATUS INBOX (MESSAGES 12 UNSEEN 3)\r\nT5 OK\r\n")),
            ("C", s("T6 STATUS \"[Gmail]/Sent Mail\" (MESSAGES UNSEEN)")),
            ("S", s("* STATUS \"[Gmail]/Sent Mail\" (MESSAGES 4 UNSEEN 0)\r\nT6 OK\r\n")),
        ]);
        let auth = Auth::Password { user: "me".into(), pass: "päss".into() };
        let mut ses = Session::start(conn(port), "127.0.0.1", Security::None, &auth).unwrap();
        let f = ses.folders(10).unwrap();
        assert_eq!(f.len(), 3);
        assert_eq!((f[0].display.as_str(), f[0].total, f[0].unseen), ("Inbox", Some(12), Some(3)));
        assert_eq!((f[1].display.as_str(), f[1].special, f[1].unseen), ("Sent Mail", Some(Special::Sent), Some(0)));
        assert!(f[2].noselect);
        h.join().unwrap().unwrap();
    }
}
