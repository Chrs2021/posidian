//! iCalendar (RFC 5545), the part CalDAV calendars and notes need: reading a calendar object into
//! components and properties (lines unfolded, text unescaped), writing one back (escaped, folded
//! at 75 octets), the date and time forms (a date, UTC, a time in a named zone, floating), and
//! the occurrences of a repeating event (RRULE: FREQ DAILY to YEARLY, INTERVAL, COUNT, UNTIL,
//! BYDAY, BYMONTHDAY, BYMONTH; EXDATE) for servers that don't expand them.

use jiff::{
    ToSpan, Timestamp, Zoned,
    civil::{Date, DateTime, Weekday},
    tz::TimeZone,
};

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Prop {
    pub name: String,
    pub params: Vec<(String, String)>,
    pub value: String,
}

impl Prop {
    pub fn new(name: &str, value: &str) -> Prop {
        Prop { name: name.to_ascii_uppercase(), params: Vec::new(), value: value.to_string() }
    }

    pub fn param(&self, k: &str) -> Option<&str> {
        self.params.iter().find(|(a, _)| a.eq_ignore_ascii_case(k)).map(|(_, v)| v.as_str())
    }

    pub fn with_param(mut self, k: &str, v: &str) -> Prop {
        self.params.push((k.to_ascii_uppercase(), v.to_string()));
        self
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Comp {
    pub name: String,
    pub props: Vec<Prop>,
    pub subs: Vec<Comp>,
}

impl Comp {
    pub fn new(name: &str) -> Comp {
        Comp { name: name.to_ascii_uppercase(), ..Default::default() }
    }

    pub fn prop(&self, name: &str) -> Option<&Prop> {
        self.props.iter().find(|p| p.name.eq_ignore_ascii_case(name))
    }

    pub fn props_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Prop> {
        self.props.iter().filter(move |p| p.name.eq_ignore_ascii_case(name))
    }

    /// a TEXT property's value, unescaped
    pub fn text(&self, name: &str) -> Option<String> {
        self.prop(name).map(|p| unescape(&p.value))
    }

    /// set (replacing every one of that name), or remove with None
    pub fn set(&mut self, p: Option<Prop>, name: &str) {
        let at = self.props.iter().position(|x| x.name.eq_ignore_ascii_case(name));
        self.props.retain(|x| !x.name.eq_ignore_ascii_case(name));
        if let Some(p) = p {
            match at {
                Some(i) => self.props.insert(i.min(self.props.len()), p),
                None => self.props.push(p),
            }
        }
    }

    pub fn set_text(&mut self, name: &str, value: &str) {
        let v = value.trim();
        self.set(if v.is_empty() { None } else { Some(Prop::new(name, &escape(v))) }, name);
    }

    pub fn subs_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Comp> {
        self.subs.iter().filter(move |c| c.name.eq_ignore_ascii_case(name))
    }
}

pub fn unescape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some('n' | 'N') => o.push('\n'),
                Some(x) => o.push(x),
                None => o.push('\\'),
            }
        } else {
            o.push(c);
        }
    }
    o
}

pub fn escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.replace("\r\n", "\n").chars() {
        match c {
            '\\' => o.push_str("\\\\"),
            ';' => o.push_str("\\;"),
            ',' => o.push_str("\\,"),
            '\n' => o.push_str("\\n"),
            c => o.push(c),
        }
    }
    o
}

fn parse_line(line: &str) -> Option<Prop> {
    // NAME;P=V;P="V:x":VALUE (a colon inside quotes isn't the value's start)
    let mut quoted = false;
    let mut colon = None;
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
    let mut parts = Vec::new();
    let (mut cur, mut q) = (String::new(), false);
    for c in head.chars() {
        match c {
            '"' => q = !q,
            ';' if !q => parts.push(std::mem::take(&mut cur)),
            c => cur.push(c),
        }
    }
    parts.push(cur);
    let name = parts.first()?.trim().to_ascii_uppercase();
    let params = parts[1..].iter().filter_map(|p| p.split_once('=').map(|(k, v)| (k.trim().to_ascii_uppercase(), v.to_string()))).collect();
    Some(Prop { name, params, value: value.to_string() })
}

/// a calendar object's text: its top component (VCALENDAR)
pub fn parse(text: &str) -> Option<Comp> {
    let mut lines: Vec<String> = Vec::new();
    for raw in text.split('\n') {
        let l = raw.strip_suffix('\r').unwrap_or(raw);
        if (l.starts_with(' ') || l.starts_with('\t')) && !lines.is_empty() {
            lines.last_mut().unwrap().push_str(&l[1..]);
        } else if !l.is_empty() {
            lines.push(l.to_string());
        }
    }
    let mut stack: Vec<Comp> = Vec::new();
    let mut top = None;
    for l in lines {
        let Some(p) = parse_line(&l) else { continue };
        if p.name == "BEGIN" {
            stack.push(Comp::new(&p.value));
        } else if p.name == "END" {
            let c = stack.pop()?;
            match stack.last_mut() {
                Some(parent) => parent.subs.push(c),
                None => {
                    top = Some(c);
                    break;
                }
            }
        } else if let Some(c) = stack.last_mut() {
            c.props.push(p);
        }
    }
    top
}

fn fold(line: &str, out: &mut String) {
    let b = line.as_bytes();
    let mut start = 0;
    let mut first = true;
    while start < b.len() {
        let room = if first { 75 } else { 74 };
        let mut end = (start + room).min(b.len());
        while end < b.len() && !line.is_char_boundary(end) {
            end -= 1;
        }
        if !first {
            out.push(' ');
        }
        out.push_str(&line[start..end]);
        out.push_str("\r\n");
        start = end;
        first = false;
    }
    if b.is_empty() {
        out.push_str("\r\n");
    }
}

fn write_comp(c: &Comp, out: &mut String) {
    fold(&format!("BEGIN:{}", c.name), out);
    for p in &c.props {
        let mut l = p.name.clone();
        for (k, v) in &p.params {
            let q = v.contains([':', ';', ',']);
            l.push_str(&format!(";{k}={}", if q { format!("\"{v}\"") } else { v.clone() }));
        }
        l.push(':');
        l.push_str(&p.value);
        fold(&l, out);
    }
    for s in &c.subs {
        write_comp(s, out);
    }
    fold(&format!("END:{}", c.name), out);
}

pub fn write(c: &Comp) -> String {
    let mut out = String::new();
    write_comp(c, &mut out);
    out
}

/// a VCALENDAR around components
pub fn calendar(subs: Vec<Comp>) -> Comp {
    let mut c = Comp::new("VCALENDAR");
    c.props.push(Prop::new("VERSION", "2.0"));
    c.props.push(Prop::new("PRODID", "-//Titan Pocket//titan-account//EN"));
    c.subs = subs;
    c
}

// ---- dates and times ----

#[derive(Debug, Clone, PartialEq)]
pub enum Dt {
    /// all day
    Date(Date),
    Utc(Timestamp),
    /// a wall time in a named zone (TZID)
    Zoned(DateTime, String),
    /// a wall time wherever the phone is
    Floating(DateTime),
}

fn parse_date(s: &str) -> Option<Date> {
    if s.len() != 8 {
        return None;
    }
    Date::new(s[..4].parse().ok()?, s[4..6].parse().ok()?, s[6..8].parse().ok()?).ok()
}

fn parse_datetime(s: &str) -> Option<DateTime> {
    let (d, t) = s.split_once('T')?;
    let t = t.trim_end_matches('Z');
    if t.len() < 6 {
        return None;
    }
    Some(parse_date(d)?.at(t[..2].parse().ok()?, t[2..4].parse().ok()?, t[4..6].parse().ok()?, 0))
}

/// a zone by an iCalendar TZID: an IANA name, or one with a vendor's prefix ("/Europe/Berlin",
/// "/mozilla.org/20050126_1/Europe/Berlin")
pub fn zone(tzid: &str) -> Option<TimeZone> {
    let t = tzid.trim_matches('"');
    if let Ok(z) = TimeZone::get(t) {
        return Some(z);
    }
    let parts: Vec<&str> = t.split('/').filter(|p| !p.is_empty()).collect();
    (0..parts.len()).find_map(|i| TimeZone::get(&parts[i..].join("/")).ok())
}

impl Dt {
    pub fn from_prop(p: &Prop) -> Option<Dt> {
        let v = p.value.trim();
        if p.param("VALUE").is_some_and(|x| x.eq_ignore_ascii_case("DATE")) || (v.len() == 8 && !v.contains('T')) {
            return parse_date(v).map(Dt::Date);
        }
        let dt = parse_datetime(v)?;
        if v.ends_with('Z') {
            return dt.to_zoned(TimeZone::UTC).ok().map(|z| Dt::Utc(z.timestamp()));
        }
        match p.param("TZID") {
            Some(t) => Some(Dt::Zoned(dt, t.trim_matches('"').to_string())),
            None => Some(Dt::Floating(dt)),
        }
    }

    pub fn is_date(&self) -> bool {
        matches!(self, Dt::Date(_))
    }

    /// in `local` (the phone's zone): a date's midnight, a zoned time in its own zone first
    pub fn zoned(&self, local: &TimeZone) -> Option<Zoned> {
        match self {
            Dt::Date(d) => d.to_zoned(local.clone()).ok(),
            Dt::Utc(t) => Some(t.to_zoned(local.clone())),
            Dt::Zoned(dt, z) => dt.to_zoned(zone(z).unwrap_or_else(|| local.clone())).ok().map(|x| x.with_time_zone(local.clone())),
            Dt::Floating(dt) => dt.to_zoned(local.clone()).ok(),
        }
    }

    /// as a property
    pub fn to_prop(&self, name: &str) -> Prop {
        match self {
            Dt::Date(d) => Prop::new(name, &d.strftime("%Y%m%d").to_string()).with_param("VALUE", "DATE"),
            Dt::Utc(t) => Prop::new(name, &t.strftime("%Y%m%dT%H%M%SZ").to_string()),
            Dt::Zoned(dt, z) => Prop::new(name, &dt.strftime("%Y%m%dT%H%M%S").to_string()).with_param("TZID", z),
            Dt::Floating(dt) => Prop::new(name, &dt.strftime("%Y%m%dT%H%M%S").to_string()),
        }
    }

    /// a key for comparing occurrences: the date, or the UTC moment
    pub fn key(&self, local: &TimeZone) -> String {
        match self {
            Dt::Date(d) => d.strftime("%Y%m%d").to_string(),
            _ => self.zoned(local).map(|z| z.timestamp().strftime("%Y%m%dT%H%M%SZ").to_string()).unwrap_or_default(),
        }
    }

    /// the same kind of value, `by` later (days for a date, else wall-clock time in its zone)
    fn shifted(&self, d: Date, t: Option<jiff::civil::Time>) -> Dt {
        match self {
            Dt::Date(_) => Dt::Date(d),
            Dt::Utc(ts) => {
                let tt = t.unwrap_or_else(|| ts.to_zoned(TimeZone::UTC).time());
                Dt::Utc(d.to_datetime(tt).to_zoned(TimeZone::UTC).map(|z| z.timestamp()).unwrap_or(*ts))
            }
            Dt::Zoned(dt, z) => Dt::Zoned(d.to_datetime(t.unwrap_or(dt.time())), z.clone()),
            Dt::Floating(dt) => Dt::Floating(d.to_datetime(t.unwrap_or(dt.time()))),
        }
    }

    /// its date in its own terms (the zone it's written in)
    fn own_date(&self) -> Date {
        match self {
            Dt::Date(d) => *d,
            Dt::Utc(t) => t.to_zoned(TimeZone::UTC).date(),
            Dt::Zoned(dt, _) | Dt::Floating(dt) => dt.date(),
        }
    }
}

// ---- repeating ----

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Rule {
    pub freq: String,
    pub interval: i64,
    pub count: Option<usize>,
    pub until: Option<Dt>,
    /// (nth: 0 = every, weekday)
    pub byday: Vec<(i8, Weekday)>,
    pub bymonthday: Vec<i8>,
    pub bymonth: Vec<i8>,
}

fn weekday(s: &str) -> Option<Weekday> {
    Some(match s {
        "MO" => Weekday::Monday,
        "TU" => Weekday::Tuesday,
        "WE" => Weekday::Wednesday,
        "TH" => Weekday::Thursday,
        "FR" => Weekday::Friday,
        "SA" => Weekday::Saturday,
        "SU" => Weekday::Sunday,
        _ => return None,
    })
}

impl Rule {
    pub fn parse(s: &str) -> Option<Rule> {
        let s = s.trim().trim_start_matches("RRULE:");
        let mut r = Rule { interval: 1, ..Default::default() };
        for kv in s.split(';') {
            let Some((k, v)) = kv.split_once('=') else { continue };
            match k.to_ascii_uppercase().as_str() {
                "FREQ" => r.freq = v.to_ascii_uppercase(),
                "INTERVAL" => r.interval = v.parse().ok().filter(|n| *n > 0).unwrap_or(1),
                "COUNT" => r.count = v.parse().ok(),
                "UNTIL" => r.until = Dt::from_prop(&Prop::new("UNTIL", v)),
                "BYDAY" => {
                    for d in v.split(',') {
                        let d = d.trim().to_ascii_uppercase();
                        let (n, w) = d.split_at(d.len().saturating_sub(2));
                        r.byday.push((n.parse().unwrap_or(0), weekday(w)?));
                    }
                }
                "BYMONTHDAY" => r.bymonthday = v.split(',').filter_map(|x| x.trim().parse().ok()).collect(),
                "BYMONTH" => r.bymonth = v.split(',').filter_map(|x| x.trim().parse().ok()).collect(),
                _ => {}
            }
        }
        matches!(r.freq.as_str(), "DAILY" | "WEEKLY" | "MONTHLY" | "YEARLY").then_some(r)
    }
}

/// the nth (1-based; negative from the end) weekday w in d's month
fn nth_weekday(d: Date, n: i8, w: Weekday) -> Option<Date> {
    let first = d.first_of_month();
    let last = d.last_of_month();
    if n > 0 {
        let off = (w.to_monday_zero_offset() as i64 - first.weekday().to_monday_zero_offset() as i64).rem_euclid(7);
        let x = first.checked_add((off + 7 * (n as i64 - 1)).days()).ok()?;
        (x.month() == d.month()).then_some(x)
    } else {
        let off = (last.weekday().to_monday_zero_offset() as i64 - w.to_monday_zero_offset() as i64).rem_euclid(7);
        let x = last.checked_sub((off + 7 * (-n as i64 - 1)).days()).ok()?;
        (x.month() == d.month()).then_some(x)
    }
}

/// the dates in a period (a day, the week from `d`'s week start, a month, a year) the rule picks
fn dates_in(r: &Rule, start: Date, period: Date) -> Vec<Date> {
    let mut v = match r.freq.as_str() {
        "DAILY" => vec![period],
        "WEEKLY" => {
            if r.byday.is_empty() {
                vec![period]
            } else {
                // the week (Monday first) holding `period`
                let monday = period.checked_sub((period.weekday().to_monday_zero_offset() as i64).days()).unwrap_or(period);
                (0..7).filter_map(|i| monday.checked_add(i.days()).ok()).filter(|d| r.byday.iter().any(|(_, w)| *w == d.weekday())).collect()
            }
        }
        "MONTHLY" => {
            if !r.byday.is_empty() {
                let mut x: Vec<Date> = Vec::new();
                for (n, w) in &r.byday {
                    if *n == 0 {
                        let mut d = nth_weekday(period, 1, *w);
                        while let Some(dd) = d {
                            x.push(dd);
                            d = dd.checked_add(7.days()).ok().filter(|n| n.month() == period.month());
                        }
                    } else if let Some(d) = nth_weekday(period, *n, *w) {
                        x.push(d);
                    }
                }
                x
            } else {
                let days = if r.bymonthday.is_empty() { vec![start.day()] } else { r.bymonthday.clone() };
                days.iter()
                    .filter_map(|&n| {
                        let last = period.last_of_month().day();
                        let day = if n < 0 { last + 1 + n } else { n };
                        (1..=last).contains(&day).then(|| period.first_of_month().with().day(day).build().ok()).flatten()
                    })
                    .collect()
            }
        }
        _ => {
            // YEARLY: on the start's month and day (or BYMONTH's months)
            let months = if r.bymonth.is_empty() { vec![start.month()] } else { r.bymonth.clone() };
            months.iter().filter_map(|&m| Date::new(period.year(), m, start.day()).ok()).collect()
        }
    };
    if !r.bymonth.is_empty() && r.freq != "YEARLY" {
        v.retain(|d| r.bymonth.contains(&d.month()));
    }
    v.sort();
    v.dedup();
    v
}

/// the occurrences of an event starting at `start` that repeats by `rule`, starting in
/// [from, to) (the phone's zone `local` for floating and all-day ones), less `exdates`;
/// at most `max`
pub fn occurrences(start: &Dt, rule: &str, exdates: &[Dt], from: Timestamp, to: Timestamp, local: &TimeZone, max: usize) -> Vec<Dt> {
    let Some(r) = Rule::parse(rule) else { return vec![start.clone()] };
    let ex: Vec<String> = exdates.iter().map(|d| d.key(local)).collect();
    let until = r.until.as_ref().and_then(|u| u.zoned(local)).map(|z| z.timestamp());
    let d0 = start.own_date();
    let mut out = Vec::new();
    let mut n = 0usize;
    let mut period = d0;
    for step in 0..5000 {
        let mut stop = false;
        for d in dates_in(&r, d0, period) {
            if d < d0 {
                continue;
            }
            let occ = start.shifted(d, None);
            let Some(at) = occ.zoned(local).map(|z| z.timestamp()) else { continue };
            if until.is_some_and(|u| at > u) || at >= to {
                stop = true;
                break;
            }
            n += 1;
            if r.count.is_some_and(|c| n > c) {
                stop = true;
                break;
            }
            if at >= from && !ex.contains(&occ.key(local)) {
                out.push(occ);
                if out.len() >= max {
                    return out;
                }
            }
        }
        if stop {
            break;
        }
        let k = (step as i64 + 1) * r.interval;
        let next = match r.freq.as_str() {
            "DAILY" => d0.checked_add(k.days()),
            "WEEKLY" => d0.checked_add((7 * k).days()),
            "MONTHLY" => d0.first_of_month().checked_add(k.months()),
            _ => d0.first_of_month().with().month(1).build().map_err(|e| e).and_then(|d| d.checked_add(k.years())),
        };
        match next {
            Ok(p) => period = p,
            Err(_) => break,
        }
    }
    out
}

/// a new unique id
pub fn new_uid() -> String {
    use std::io::Read;
    let mut b = [0u8; 16];
    if std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).is_err() {
        let t = Timestamp::now().as_nanosecond() as u128;
        for (i, x) in b.iter_mut().enumerate() {
            *x = (t >> ((i % 16) * 8)) as u8;
        }
    }
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}@titan", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

/// now as a DTSTAMP
pub fn stamp() -> Prop {
    Prop::new("DTSTAMP", &Timestamp::now().strftime("%Y%m%dT%H%M%SZ").to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::date;

    const EV: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:abc\r\nSUMMARY:Lunch\\, then a walk\r\nDESCRIPTION:Line one\\nline t\r\n wo\r\nDTSTART;TZID=\"/mozilla.org/x/Europe/Berlin\":20261112T120000\r\nDTEND;TZID=Europe/Berlin:20261112T130000\r\nRRULE:FREQ=WEEKLY;COUNT=3\r\nEXDATE;TZID=Europe/Berlin:20261119T120000\r\nX-THING;A=\"b:c\";D=e:v:w\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

    #[test]
    fn reads_and_writes() {
        let c = parse(EV).unwrap();
        let e = c.subs_named("VEVENT").next().unwrap();
        assert_eq!(e.text("SUMMARY").unwrap(), "Lunch, then a walk");
        assert_eq!(e.text("DESCRIPTION").unwrap(), "Line one\nline two");
        let x = e.prop("X-THING").unwrap();
        assert_eq!((x.param("A"), x.value.as_str()), (Some("b:c"), "v:w"));
        let s = Dt::from_prop(e.prop("DTSTART").unwrap()).unwrap();
        assert_eq!(s, Dt::Zoned(date(2026, 11, 12).at(12, 0, 0, 0), "/mozilla.org/x/Europe/Berlin".into()));
        // 12:00 in Berlin is 11:00 UTC
        assert_eq!(s.zoned(&TimeZone::UTC).unwrap().hour(), 11);
        // round trip
        let again = parse(&write(&c)).unwrap();
        assert_eq!(again, c);
        // long lines fold at 75 octets, on a character's edge
        let mut l = Comp::new("VEVENT");
        l.set_text("SUMMARY", &"é".repeat(60));
        let w = write(&l);
        assert!(w.split("\r\n").all(|x| x.len() <= 75), "{w}");
        assert_eq!(parse(&format!("BEGIN:VCALENDAR\r\n{w}END:VCALENDAR\r\n")).unwrap().subs[0].text("SUMMARY").unwrap(), "é".repeat(60));
    }

    #[test]
    fn date_forms() {
        let d = Dt::from_prop(&Prop::new("DTSTART", "20261112").with_param("VALUE", "DATE")).unwrap();
        assert_eq!(d, Dt::Date(date(2026, 11, 12)));
        assert_eq!(d.to_prop("DTSTART").value, "20261112");
        let u = Dt::from_prop(&Prop::new("DTSTART", "20261112T170000Z")).unwrap();
        assert_eq!(u.to_prop("DTSTART").value, "20261112T170000Z");
        let la = TimeZone::get("America/Los_Angeles").unwrap();
        assert_eq!(u.zoned(&la).unwrap().hour(), 9);
        let f = Dt::from_prop(&Prop::new("DTSTART", "20261112T090000")).unwrap();
        assert_eq!(f.zoned(&la).unwrap().hour(), 9);
    }

    fn keys(v: &[Dt]) -> Vec<String> {
        v.iter().map(|d| d.key(&TimeZone::UTC)).collect()
    }

    fn ts(y: i16, m: i8, d: i8) -> Timestamp {
        date(y, m, d).to_zoned(TimeZone::UTC).unwrap().timestamp()
    }

    #[test]
    fn repeats() {
        let berlin = TimeZone::get("Europe/Berlin").unwrap();
        let c = parse(EV).unwrap();
        let e = &c.subs[0];
        let s = Dt::from_prop(e.prop("DTSTART").unwrap()).unwrap();
        let ex = vec![Dt::from_prop(e.prop("EXDATE").unwrap()).unwrap()];
        let o = occurrences(&s, &e.prop("RRULE").unwrap().value, &ex, ts(2026, 1, 1), ts(2027, 1, 1), &berlin, 100);
        // three weeks, the second taken out
        assert_eq!(keys(&o), ["20261112T110000Z", "20261126T110000Z"]);
        // the wall time holds across a DST change: 09:00 New York, weekly over the March change
        let ny = Dt::Zoned(date(2027, 3, 7).at(9, 0, 0, 0), "America/New_York".into());
        let o = occurrences(&ny, "FREQ=WEEKLY;COUNT=2", &[], ts(2027, 1, 1), ts(2028, 1, 1), &TimeZone::UTC, 10);
        assert_eq!(keys(&o), ["20270307T140000Z", "20270314T130000Z"]);
        // weekdays, every second week, until a day
        let d = Dt::Date(date(2026, 11, 2)); // a Monday
        let o = occurrences(&d, "FREQ=WEEKLY;INTERVAL=2;BYDAY=MO,WE;UNTIL=20261119", &[], ts(2026, 1, 1), ts(2027, 1, 1), &TimeZone::UTC, 10);
        assert_eq!(keys(&o), ["20261102", "20261104", "20261116", "20261118"]);
        // the last Friday of the month, and the 31st (months without one skipped)
        let o = occurrences(&Dt::Date(date(2026, 10, 30)), "FREQ=MONTHLY;BYDAY=-1FR;COUNT=3", &[], ts(2026, 1, 1), ts(2028, 1, 1), &TimeZone::UTC, 10);
        assert_eq!(keys(&o), ["20261030", "20261127", "20261225"]);
        let o = occurrences(&Dt::Date(date(2026, 10, 31)), "FREQ=MONTHLY;COUNT=3", &[], ts(2026, 1, 1), ts(2028, 1, 1), &TimeZone::UTC, 10);
        assert_eq!(keys(&o), ["20261031", "20261231", "20270131"]);
        // yearly, only those in the window counted in, but COUNT counts from the start
        let o = occurrences(&Dt::Date(date(2020, 2, 3)), "FREQ=YEARLY;COUNT=8", &[], ts(2026, 1, 1), ts(2030, 1, 1), &TimeZone::UTC, 10);
        assert_eq!(keys(&o), ["20260203", "20270203"]);
        // daily without an end: the window ends it
        let o = occurrences(&Dt::Date(date(2026, 12, 30)), "FREQ=DAILY", &[], ts(2026, 1, 1), ts(2027, 1, 2), &TimeZone::UTC, 10);
        assert_eq!(o.len(), 3);
        // an unknown rule: the event itself
        assert_eq!(occurrences(&d, "FREQ=SECONDLY", &[], ts(2026, 1, 1), ts(2027, 1, 1), &TimeZone::UTC, 10), vec![d.clone()]);
    }
}
