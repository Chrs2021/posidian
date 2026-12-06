//! vCard 3.0 and 4.0 (RFC 2426, RFC 6350), and enough of 2.1 to read old exports. A card is kept
//! as its lines (group, name, parameters, the value as written), so whatever the phone doesn't
//! show or edit (photos, Apple's labels, social profiles, other apps' X- lines) goes back to the
//! server as it came. The helpers read and change the parts the phone shows: the name, numbers,
//! addresses for email, the company, the birthday and anniversary, the note.

use std::fmt::Write as _;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prop {
    /// "item1" in "item1.TEL" (Apple ties a custom label to its line so), else empty
    pub group: String,
    /// upper case
    pub name: String,
    /// (name upper case, value as written); a 2.1 bare parameter ("TEL;CELL") is a TYPE
    pub params: Vec<(String, String)>,
    /// as written: escaped, components still joined by ';'
    pub value: String,
}

impl Prop {
    pub fn new(name: &str, value: &str) -> Prop {
        Prop { group: String::new(), name: name.to_ascii_uppercase(), params: vec![], value: value.to_string() }
    }

    /// a text property, escaped
    pub fn text(name: &str, text: &str) -> Prop {
        Prop::new(name, &escape(text))
    }

    pub fn param(mut self, name: &str, value: &str) -> Prop {
        self.params.push((name.to_ascii_uppercase(), value.to_string()));
        self
    }

    /// the value as text (escapes undone)
    pub fn text_value(&self) -> String {
        unescape(&self.value)
    }

    /// the value's ';'-separated components, each unescaped
    pub fn components(&self) -> Vec<String> {
        split_unescaped(&self.value, ';').iter().map(|c| unescape(c)).collect()
    }

    /// every TYPE, lower case, however written (TYPE=a,b; TYPE=a;TYPE=b; "a,b" quoted; bare)
    pub fn types(&self) -> Vec<String> {
        let mut v = Vec::new();
        for (k, val) in &self.params {
            if k == "TYPE" {
                for t in val.trim_matches('"').split(',') {
                    let t = t.trim().to_ascii_lowercase();
                    if !t.is_empty() {
                        v.push(t);
                    }
                }
            }
        }
        v
    }

    pub fn has_type(&self, t: &str) -> bool {
        self.types().iter().any(|x| x.eq_ignore_ascii_case(t))
    }

    pub fn get_param(&self, name: &str) -> Option<&str> {
        self.params.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    /// the line as written, unfolded
    pub fn line(&self) -> String {
        let mut s = String::new();
        if !self.group.is_empty() {
            s.push_str(&self.group);
            s.push('.');
        }
        s.push_str(&self.name);
        for (k, v) in &self.params {
            let _ = write!(s, ";{k}={v}");
        }
        s.push(':');
        s.push_str(&self.value);
        s
    }
}

/// text into a vCard value: \ , ; and newlines escaped
pub fn escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => o.push_str("\\\\"),
            ',' => o.push_str("\\,"),
            ';' => o.push_str("\\;"),
            '\n' => o.push_str("\\n"),
            '\r' => {}
            c => o.push(c),
        }
    }
    o
}

pub fn unescape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some('n') | Some('N') => o.push('\n'),
                Some(x) => o.push(x),
                None => o.push('\\'),
            }
        } else {
            o.push(c);
        }
    }
    o
}

/// split on `sep` where it isn't escaped (the pieces stay escaped)
fn split_unescaped(s: &str, sep: char) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut esc = false;
    for c in s.chars() {
        if esc {
            out.last_mut().unwrap().push('\\');
            out.last_mut().unwrap().push(c);
            esc = false;
        } else if c == '\\' {
            esc = true;
        } else if c == sep {
            out.push(String::new());
        } else {
            out.last_mut().unwrap().push(c);
        }
    }
    if esc {
        out.last_mut().unwrap().push('\\');
    }
    out
}

/// one content line into a property (None: not one)
fn parse_line(line: &str) -> Option<Prop> {
    // the ':' that ends the name and parameters: the first outside double quotes
    let mut colon = None;
    let mut quoted = false;
    for (i, c) in line.char_indices() {
        match c {
            '"' => quoted = !quoted,
            ':' if !quoted => {
                colon = Some(i);
                break;
            }
            _ => {}
        }
    }
    let colon = colon?;
    let (head, value) = (&line[..colon], &line[colon + 1..]);
    // parameters split on ';' outside quotes
    let mut parts = Vec::new();
    let (mut cur, mut quoted) = (String::new(), false);
    for c in head.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                cur.push(c);
            }
            ';' if !quoted => parts.push(std::mem::take(&mut cur)),
            c => cur.push(c),
        }
    }
    parts.push(cur);
    let mut it = parts.into_iter();
    let full = it.next()?;
    let (group, name) = match full.rsplit_once('.') {
        Some((g, n)) => (g.to_string(), n.to_ascii_uppercase()),
        None => (String::new(), full.to_ascii_uppercase()),
    };
    if name.is_empty() {
        return None;
    }
    let params = it
        .filter(|p| !p.is_empty())
        .map(|p| match p.split_once('=') {
            Some((k, v)) => (k.trim().to_ascii_uppercase(), v.to_string()),
            None => ("TYPE".to_string(), p),
        })
        .collect();
    Some(Prop { group, name, params, value: value.to_string() })
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Card {
    /// every line between BEGIN and END, VERSION included
    pub props: Vec<Prop>,
}

/// a phone number on a card: the number as written, what kind, the line it came from
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tel {
    pub number: String,
    pub label: String,
}

/// a date on a card; a birthday may have no year
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Date {
    pub year: Option<i32>,
    pub month: u8,
    pub day: u8,
}

impl Date {
    /// "1990-05-17", "19900517", "--0517", "--05-17", with a time after a T ignored; Apple's
    /// year 1604 means none
    pub fn parse(s: &str) -> Option<Date> {
        let s = s.trim();
        let s = s.split('T').next().unwrap_or(s);
        let (year, rest) = if let Some(r) = s.strip_prefix("--") {
            (None, r.replace('-', ""))
        } else {
            let d = s.replace('-', "");
            if d.len() < 8 {
                return None;
            }
            (d[..4].parse::<i32>().ok(), d[4..].to_string())
        };
        if rest.len() < 4 || !rest[..4].bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let (month, day) = (rest[..2].parse::<u8>().ok()?, rest[2..4].parse::<u8>().ok()?);
        if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
            return None;
        }
        Some(Date { year: year.filter(|y| *y != 1604 && *y > 0), month, day })
    }

    /// as vCard 3.0 writes it (no year: Apple's 1604 with X-APPLE-OMIT-YEAR, which Google and
    /// Radicale keep too)
    pub fn value(&self) -> String {
        format!("{:04}-{:02}-{:02}", self.year.unwrap_or(1604), self.month, self.day)
    }

    /// "1990-05-17" or "--05-17"
    pub fn text(&self) -> String {
        match self.year {
            Some(y) => format!("{y:04}-{:02}-{:02}", self.month, self.day),
            None => format!("--{:02}-{:02}", self.month, self.day),
        }
    }
}

/// the label a TEL line's types and Apple's group label give it
fn tel_label(card: &Card, p: &Prop) -> String {
    if !p.group.is_empty()
        && let Some(l) = card.props.iter().find(|x| x.group == p.group && x.name == "X-ABLABEL")
    {
        let t = l.text_value();
        // Apple's own labels: _$!<Mobile>!$_
        let t = t.trim_start_matches("_$!<").trim_end_matches(">!$_").to_string();
        if !t.is_empty() {
            return t;
        }
    }
    let t = p.types();
    let has = |x: &str| t.iter().any(|y| y == x);
    if has("cell") || has("iphone") || has("mobile") {
        "Mobile".into()
    } else if has("fax") {
        "Fax".into()
    } else if has("pager") {
        "Pager".into()
    } else if has("main") {
        "Main".into()
    } else if has("home") {
        "Home".into()
    } else if has("work") {
        "Work".into()
    } else {
        "Phone".into()
    }
}

/// the TYPE a label the phone offers is written with
pub fn tel_type(label: &str) -> Option<&'static str> {
    match label {
        "Mobile" => Some("CELL"),
        "Home" => Some("HOME"),
        "Work" => Some("WORK"),
        "Main" => Some("MAIN"),
        "Fax" => Some("FAX"),
        "Pager" => Some("PAGER"),
        _ => None,
    }
}

pub const TEL_LABELS: [&str; 4] = ["Mobile", "Home", "Work", "Other"];

impl Card {
    /// a new card: vCard 3.0 (what Google takes, and iCloud and every CardDAV server), a UID
    pub fn new(uid: &str) -> Card {
        Card { props: vec![Prop::new("VERSION", "3.0"), Prop::new("PRODID", "-//pOSidian//titan-contacts//EN"), Prop::new("UID", uid)] }
    }

    /// every card in a text (a .vcf may hold many)
    pub fn parse_all(text: &str) -> Vec<Card> {
        let mut out = Vec::new();
        let mut cur: Option<Card> = None;
        let mut depth = 0;
        for line in unfold(text) {
            let Some(p) = parse_line(&line) else { continue };
            if p.name == "BEGIN" && p.value.eq_ignore_ascii_case("VCARD") {
                depth += 1;
                if depth == 1 {
                    cur = Some(Card::default());
                }
                continue;
            }
            if p.name == "END" && p.value.eq_ignore_ascii_case("VCARD") {
                depth -= 1;
                if depth == 0
                    && let Some(c) = cur.take()
                {
                    out.push(c);
                }
                continue;
            }
            if depth == 1
                && let Some(c) = cur.as_mut()
            {
                c.props.push(p);
            }
        }
        out
    }

    pub fn parse(text: &str) -> Option<Card> {
        Card::parse_all(text).into_iter().next()
    }

    /// the card as text: CRLF lines folded at 75 octets (RFC 6350 3.2)
    pub fn write(&self) -> String {
        let mut s = String::from("BEGIN:VCARD\r\n");
        for p in &self.props {
            fold_into(&mut s, &p.line());
        }
        s.push_str("END:VCARD\r\n");
        s
    }

    pub fn get(&self, name: &str) -> Option<&Prop> {
        self.props.iter().find(|p| p.name == name)
    }

    pub fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Prop> {
        self.props.iter().filter(move |p| p.name == name)
    }

    pub fn text(&self, name: &str) -> Option<String> {
        self.get(name).map(|p| p.text_value()).filter(|s| !s.trim().is_empty())
    }

    pub fn version(&self) -> String {
        self.get("VERSION").map(|p| p.value.trim().to_string()).unwrap_or_else(|| "3.0".into())
    }

    pub fn uid(&self) -> Option<String> {
        self.get("UID").map(|p| p.value.trim().to_string()).filter(|s| !s.is_empty())
    }

    /// replace every line of a name with one (or none)
    pub fn set(&mut self, p: Option<Prop>) -> &mut Self {
        let name = match &p {
            Some(p) => p.name.clone(),
            None => return self,
        };
        self.set_all(&name, p.into_iter().collect())
    }

    /// replace every line of a name with these, where the first of them was (else at the end);
    /// Apple's label lines of groups no longer used go too
    pub fn set_all(&mut self, name: &str, new: Vec<Prop>) -> &mut Self {
        let at = self.props.iter().position(|p| p.name == name).unwrap_or(self.props.len());
        let gone: Vec<String> = self.props.iter().filter(|p| p.name == name && !p.group.is_empty()).map(|p| p.group.clone()).filter(|g| !new.iter().any(|n| &n.group == g)).collect();
        let before = self.props[..at].iter().filter(|p| p.name != name).count();
        self.props.retain(|p| p.name != name && !(gone.contains(&p.group) && p.name.starts_with("X-AB")));
        let at = before.min(self.props.len());
        for (i, p) in new.into_iter().enumerate() {
            self.props.insert(at + i, p);
        }
        self
    }

    pub fn remove(&mut self, name: &str) -> &mut Self {
        self.set_all(name, vec![])
    }

    /// N's components: family, given, additional, prefixes, suffixes
    pub fn n(&self) -> [String; 5] {
        let mut out: [String; 5] = Default::default();
        if let Some(p) = self.get("N") {
            for (i, c) in p.components().into_iter().take(5).enumerate() {
                out[i] = c.trim().to_string();
            }
        }
        out
    }

    /// what the card is called: FN, else N put together, else the company, else a number or address
    pub fn name(&self) -> String {
        if let Some(f) = self.text("FN") {
            return f.trim().to_string();
        }
        let n = self.n();
        let s: Vec<&str> = [&n[3], &n[1], &n[2], &n[0], &n[4]].iter().map(|x| x.as_str()).filter(|x| !x.is_empty()).collect();
        if !s.is_empty() {
            return s.join(" ");
        }
        if let Some(o) = self.org() {
            return o;
        }
        if let Some(t) = self.tels().first() {
            return t.number.clone();
        }
        self.emails().first().cloned().unwrap_or_default()
    }

    /// for sorting: family then given name, else the name
    pub fn sort_key(&self) -> String {
        let n = self.n();
        let k = if !n[0].is_empty() || !n[1].is_empty() { format!("{} {}", n[1], n[0]) } else { self.name() };
        k.trim().to_lowercase()
    }

    pub fn org(&self) -> Option<String> {
        self.get("ORG").map(|p| p.components().into_iter().filter(|c| !c.trim().is_empty()).collect::<Vec<_>>().join(", ")).filter(|s| !s.is_empty())
    }

    pub fn tels(&self) -> Vec<Tel> {
        self.all("TEL")
            .map(|p| Tel { number: p.text_value().trim().trim_start_matches("tel:").to_string(), label: tel_label(self, p) })
            .filter(|t| !t.number.is_empty())
            .collect()
    }

    pub fn emails(&self) -> Vec<String> {
        self.all("EMAIL").map(|p| p.text_value().trim().to_string()).filter(|e| !e.is_empty()).collect()
    }

    pub fn note(&self) -> Option<String> {
        self.text("NOTE")
    }

    pub fn bday(&self) -> Option<Date> {
        self.get("BDAY").and_then(|p| Date::parse(&p.value))
    }

    /// vCard 4's ANNIVERSARY, or Apple's X-ABDATE labelled as one
    pub fn anniversary(&self) -> Option<Date> {
        if let Some(d) = self.get("ANNIVERSARY").and_then(|p| Date::parse(&p.value)) {
            return Some(d);
        }
        self.all("X-ABDATE")
            .find(|p| !p.group.is_empty() && self.props.iter().any(|l| l.group == p.group && l.name == "X-ABLABEL" && l.text_value().to_lowercase().contains("anniversary")))
            .and_then(|p| Date::parse(&p.value))
    }

    /// a contact group (iCloud's and vCard 4's), not a person
    pub fn is_group(&self) -> bool {
        self.all("KIND").chain(self.all("X-ADDRESSBOOKSERVER-KIND")).any(|p| p.value.trim().eq_ignore_ascii_case("group"))
    }

    pub fn has_photo(&self) -> bool {
        self.get("PHOTO").is_some()
    }

    /// the parts the phone edits, set from a form; everything else is kept
    pub fn apply(&mut self, e: &Edit) {
        let given = e.given.trim();
        let family = e.family.trim();
        let org = e.org.trim();
        let mut n = self.n();
        n[0] = family.to_string();
        n[1] = given.to_string();
        let fn_ = {
            let mut parts: Vec<&str> = vec![];
            if !n[3].is_empty() {
                parts.push(&n[3]);
            }
            parts.extend([given, n[2].as_str(), family].iter().filter(|x| !x.is_empty()));
            if !n[4].is_empty() {
                parts.push(&n[4]);
            }
            let s = parts.join(" ");
            if s.is_empty() { org.to_string() } else { s }
        };
        let nv = n.iter().map(|c| escape(c)).collect::<Vec<_>>().join(";");
        self.set(Some(Prop::new("N", &nv)));
        self.set(Some(Prop::text("FN", &fn_)));
        if org.is_empty() {
            self.remove("ORG");
        } else {
            // the department and the rest kept
            let mut comps = self.get("ORG").map(|p| p.components()).unwrap_or_default();
            if comps.is_empty() {
                comps.push(String::new());
            }
            if comps.iter().filter(|c| !c.is_empty()).cloned().collect::<Vec<_>>().join(", ") != org {
                comps = vec![org.to_string()];
            }
            self.set(Some(Prop::new("ORG", &comps.iter().map(|c| escape(c)).collect::<Vec<_>>().join(";"))));
        }
        // numbers: a line the same as before keeps its parameters and group (Apple's labels)
        let old: Vec<Prop> = self.all("TEL").cloned().collect();
        let mut tels = Vec::new();
        for (num, label) in e.tels.iter().filter(|(n, _)| !n.trim().is_empty()) {
            let num = num.trim();
            if let Some(p) = old.iter().find(|p| p.text_value().trim() == num && tel_label(self, p) == *label) {
                tels.push(p.clone());
                continue;
            }
            let mut p = Prop::text("TEL", num);
            if let Some(t) = tel_type(label) {
                p = p.param("TYPE", t);
            }
            p = p.param("TYPE", "VOICE");
            tels.push(p);
        }
        self.set_all("TEL", tels);
        let old: Vec<Prop> = self.all("EMAIL").cloned().collect();
        let mails = e
            .emails
            .iter()
            .map(|m| m.trim())
            .filter(|m| !m.is_empty())
            .map(|m| old.iter().find(|p| p.text_value().trim() == m).cloned().unwrap_or_else(|| Prop::text("EMAIL", m).param("TYPE", "INTERNET")))
            .collect();
        self.set_all("EMAIL", mails);
        match &e.bday {
            Some(d) => {
                let mut p = Prop::new("BDAY", &d.value());
                if d.year.is_none() {
                    p = p.param("X-APPLE-OMIT-YEAR", "1604");
                }
                if self.bday() != Some(*d) {
                    self.set(Some(p));
                }
            }
            None => {
                self.remove("BDAY");
            }
        }
        if e.note.trim().is_empty() {
            self.remove("NOTE");
        } else if self.note().as_deref() != Some(e.note.trim()) {
            self.set(Some(Prop::text("NOTE", e.note.trim())));
        }
        self.touch();
    }

    /// REV: when it last changed (UTC)
    pub fn touch(&mut self) {
        let t = now_utc_text();
        self.set(Some(Prop::new("REV", &t)));
    }

    /// the form's view of the card
    pub fn edit(&self) -> Edit {
        let n = self.n();
        let (given, family) = if n[0].is_empty() && n[1].is_empty() {
            // a card with only FN: its last word the family name
            let f = self.text("FN").unwrap_or_default();
            match f.trim().rsplit_once(' ') {
                Some((g, fam)) => (g.to_string(), fam.to_string()),
                None => (f.trim().to_string(), String::new()),
            }
        } else {
            (n[1].clone(), n[0].clone())
        };
        Edit {
            given,
            family,
            org: self.org().unwrap_or_default(),
            tels: self.tels().into_iter().map(|t| (t.number, t.label)).collect(),
            emails: self.emails(),
            bday: self.bday(),
            note: self.note().unwrap_or_default(),
        }
    }
}

/// what the phone's form edits
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Edit {
    pub given: String,
    pub family: String,
    pub org: String,
    /// (number, label: one of TEL_LABELS or the card's own)
    pub tels: Vec<(String, String)>,
    pub emails: Vec<String>,
    pub bday: Option<Date>,
    pub note: String,
}

/// "20261121T101500Z"
pub fn now_utc_text() -> String {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    utc_text(t)
}

/// Unix seconds as "YYYYMMDDTHHMMSSZ" (civil from days, Howard Hinnant's algorithm)
pub fn utc_text(t: i64) -> String {
    let (days, secs) = (t.div_euclid(86400), t.rem_euclid(86400));
    let (y, m, d) = civil(days);
    format!("{y:04}{m:02}{d:02}T{:02}{:02}{:02}Z", secs / 3600, secs / 60 % 60, secs % 60)
}

pub fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + if m <= 2 { 1 } else { 0 }, m, d)
}

/// lines unfolded (a line starting with a space or tab goes on the one before); CRLF or LF
fn unfold(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in text.split('\n') {
        let l = raw.strip_suffix('\r').unwrap_or(raw);
        if (l.starts_with(' ') || l.starts_with('\t')) && !out.is_empty() {
            out.last_mut().unwrap().push_str(&l[1..]);
        } else if !l.is_empty() {
            out.push(l.to_string());
        }
    }
    out
}

/// a line into `s`, folded at 75 octets, never inside a character
fn fold_into(s: &mut String, line: &str) {
    let mut width = 0;
    for c in line.chars() {
        let n = c.len_utf8();
        if width + n > 75 {
            s.push_str("\r\n ");
            width = 1;
        }
        s.push(c);
        width += n;
    }
    s.push_str("\r\n");
}

/// a new UID: random, as a UUID
pub fn new_uid() -> String {
    let mut b = [0u8; 16];
    let ok = std::fs::File::open("/dev/urandom").and_then(|mut f| std::io::Read::read_exact(&mut f, &mut b)).is_ok();
    if !ok {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        for (i, x) in b.iter_mut().enumerate() {
            *x = (t >> ((i % 16) * 8)) as u8 ^ (std::process::id() as u8).wrapping_mul(i as u8 + 7);
        }
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..]).to_uppercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    const APPLE: &str = "BEGIN:VCARD\r\nVERSION:3.0\r\nPRODID:-//Apple Inc.//iPhone OS 17.0//EN\r\nN:Appleseed;Jo;;Dr.;\r\nFN:Dr. Jo Appleseed\r\nORG:Example Co;Sales;\r\nitem1.TEL;type=pref:+1 (555) 010-0001\r\nitem1.X-ABLabel:_$!<Mobile>!$_\r\nTEL;type=HOME;type=VOICE:555-0102\r\nitem2.TEL:555-0103\r\nitem2.X-ABLabel:Boat\r\nEMAIL;type=INTERNET;type=HOME:jo@example.org\r\nBDAY;X-APPLE-OMIT-YEAR=1604:1604-05-17\r\nitem3.X-ABDATE:2010-06-12\r\nitem3.X-ABLabel:_$!<Anniversary>!$_\r\nNOTE:Line one\\nline two\\, with comma\r\nPHOTO;ENCODING=b;TYPE=JPEG:/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAgGBgcGBQgHBwcJCQgKDBQNDAsLDBkSEw8UHRofHh0aHBwgJC4nICIsIxwcKDcpLDAxNDQ0Hyc5PTgyPC4zNDL/\r\n wAALCAABAAEBAREA\r\nUID:ABC-1\r\nX-SOCIALPROFILE;type=twitter:x-apple:jo\r\nEND:VCARD\r\n";

    #[test]
    fn reads_apple_card() {
        let c = Card::parse(APPLE).unwrap();
        assert_eq!(c.name(), "Dr. Jo Appleseed");
        assert_eq!(c.n()[0], "Appleseed");
        assert_eq!(c.org().as_deref(), Some("Example Co, Sales"));
        let t = c.tels();
        assert_eq!(t.len(), 3);
        assert_eq!((t[0].number.as_str(), t[0].label.as_str()), ("+1 (555) 010-0001", "Mobile"));
        assert_eq!(t[1].label, "Home");
        assert_eq!(t[2].label, "Boat");
        assert_eq!(c.emails(), ["jo@example.org"]);
        assert_eq!(c.bday(), Some(Date { year: None, month: 5, day: 17 }));
        assert_eq!(c.anniversary(), Some(Date { year: Some(2010), month: 6, day: 12 }));
        assert_eq!(c.note().unwrap(), "Line one\nline two, with comma");
        assert!(c.get("PHOTO").unwrap().value.ends_with("wAALCAABAAEBAREA"));
        assert!(!c.is_group());
        assert_eq!(c.uid().as_deref(), Some("ABC-1"));
    }

    #[test]
    fn round_trips_and_folds() {
        let c = Card::parse(APPLE).unwrap();
        let w = c.write();
        assert!(w.lines().all(|l| l.len() <= 75));
        assert_eq!(Card::parse(&w).unwrap(), c);
        // folding never splits a character
        let mut d = Card::new("u");
        d.set(Some(Prop::text("NOTE", &"é".repeat(100))));
        let w = d.write();
        assert!(w.split("\r\n").all(|l| l.len() <= 75));
        assert_eq!(Card::parse(&w).unwrap().note().unwrap(), "é".repeat(100));
    }

    #[test]
    fn edits_keep_the_rest() {
        let mut c = Card::parse(APPLE).unwrap();
        let mut e = c.edit();
        assert_eq!((e.given.as_str(), e.family.as_str()), ("Jo", "Appleseed"));
        e.tels.retain(|(_, l)| l != "Home");
        e.tels.push(("555-0199".into(), "Work".into()));
        e.family = "Seed; Apple".into();
        e.note = "new".into();
        c.apply(&e);
        assert_eq!(c.name(), "Dr. Jo Seed; Apple");
        assert_eq!(c.n()[0], "Seed; Apple");
        let t = c.tels();
        assert_eq!(t.iter().map(|t| t.label.as_str()).collect::<Vec<_>>(), ["Mobile", "Boat", "Work"]);
        // Apple's label line for the kept number stays, the photo and profile too
        assert!(c.props.iter().any(|p| p.group == "item1" && p.name == "X-ABLABEL"));
        assert!(c.has_photo() && c.get("X-SOCIALPROFILE").is_some());
        assert_eq!(c.get("ORG").unwrap().value, "Example Co;Sales;");
        assert!(c.get("REV").is_some());
        // a number removed takes its label line with it
        let mut e = c.edit();
        e.tels.retain(|(_, l)| l != "Boat");
        c.apply(&e);
        assert!(!c.props.iter().any(|p| p.group == "item2"));
        assert_eq!(Card::parse(&c.write()).unwrap(), c);
    }

    #[test]
    fn dates_and_old_cards() {
        assert_eq!(Date::parse("19900517"), Some(Date { year: Some(1990), month: 5, day: 17 }));
        assert_eq!(Date::parse("--0517"), Some(Date { year: None, month: 5, day: 17 }));
        assert_eq!(Date::parse("1990-05-17T00:00:00Z").unwrap().text(), "1990-05-17");
        assert_eq!(Date::parse("x"), None);
        assert_eq!(Date { year: None, month: 2, day: 9 }.value(), "1604-02-09");
        // 2.1 bare types, LF lines, two cards
        let cs = Card::parse_all("BEGIN:VCARD\nVERSION:2.1\nN:Doe;Ann\nTEL;CELL:123\nEND:VCARD\nBEGIN:VCARD\nVERSION:4.0\nKIND:group\nFN:Friends\nEND:VCARD\n");
        assert_eq!(cs.len(), 2);
        assert_eq!(cs[0].name(), "Ann Doe");
        assert_eq!(cs[0].tels()[0].label, "Mobile");
        assert!(cs[1].is_group());
        // quoted parameter with a colon in it
        let c = Card::parse("BEGIN:VCARD\r\nTEL;TYPE=\"cell,voice\";X-A=\"a:b\":+15550100\r\nEND:VCARD\r\n").unwrap();
        assert_eq!(c.tels()[0].number, "+15550100");
        assert_eq!(c.tels()[0].label, "Mobile");
    }

    #[test]
    fn utc() {
        assert_eq!(utc_text(0), "19700101T000000Z");
        assert_eq!(utc_text(1795000000), "20261118T110640Z");
        assert_eq!(new_uid().len(), 36);
    }
}
