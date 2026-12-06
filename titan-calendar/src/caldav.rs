//! CalDAV calendars (iCloud, Fastmail, Nextcloud, Radicale, ...) in this app's terms: the
//! server's calendar objects made the events the app shows (a repeating one as its
//! occurrences, expanded by ical.rs; an occurrence moved or changed is the series' exception;
//! occurrences a server sent expanded are taken as they come), and the app's changes made writes: a new event PUT
//! where there's none (If-None-Match), a change to one, or to one occurrence (an exception, a
//! RECURRENCE-ID), PUT back over what's there (If-Match its ETag), a deleted occurrence an
//! EXDATE. An event's id is its object's URL, "#" and the occurrence's start for an occurrence.

use crate::model::{Calendar, Event, When};
use jiff::{SignedDuration, Timestamp, tz::TimeZone};
use serde_json::Value;
use titan_account::{
    dav::{self, Object},
    ical::{self, Comp, Dt, Prop},
};

pub type Error = dav::Error;

/// a calendar from the server, as the app keeps it (`id` qualified by the caller)
pub fn calendar(c: &dav::Calendar, id: String) -> Calendar {
    Calendar {
        id,
        summary: c.name.clone(),
        background_color: c.color.clone(),
        access_role: Some(if c.writable { "owner" } else { "reader" }.into()),
        ..Default::default()
    }
}

fn when(dt: &Dt, tz: &TimeZone) -> Option<When> {
    match dt {
        Dt::Date(d) => Some(When::day(*d)),
        _ => dt.zoned(tz).map(|z| When::at(&z)),
    }
}

/// "PT1H30M", "P1D", "-PT15M"
pub fn duration(s: &str) -> Option<SignedDuration> {
    let (neg, s) = match s.trim().strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, s.trim().trim_start_matches('+')),
    };
    let s = s.strip_prefix('P')?;
    let (mut secs, mut n, mut time) = (0i64, 0i64, false);
    for c in s.chars() {
        match c {
            '0'..='9' => n = n * 10 + c.to_digit(10)? as i64,
            'T' => time = true,
            'W' => (secs, n) = (secs + n * 7 * 86400, 0),
            'D' => (secs, n) = (secs + n * 86400, 0),
            'H' if time => (secs, n) = (secs + n * 3600, 0),
            'M' if time => (secs, n) = (secs + n * 60, 0),
            'S' if time => (secs, n) = (secs + n, 0),
            _ => return None,
        }
    }
    Some(SignedDuration::from_secs(if neg { -secs } else { secs }))
}

/// an event's end: DTEND, else DTSTART + DURATION, else a day (a date) or the start
fn end_of(e: &Comp, start: &Dt) -> Dt {
    if let Some(d) = e.prop("DTEND").and_then(Dt::from_prop) {
        return d;
    }
    let dur = e.prop("DURATION").and_then(|p| duration(&p.value));
    match start {
        Dt::Date(d) => {
            let days = dur.map(|x| (x.as_secs() / 86400).max(1)).unwrap_or(1);
            Dt::Date(d.checked_add(jiff::Span::new().days(days)).unwrap_or(*d))
        }
        Dt::Utc(t) => Dt::Utc(t.checked_add(dur.unwrap_or_default()).unwrap_or(*t)),
        Dt::Zoned(dt, z) => Dt::Zoned(dt.checked_add(dur.unwrap_or_default()).unwrap_or(*dt), z.clone()),
        Dt::Floating(dt) => Dt::Floating(dt.checked_add(dur.unwrap_or_default()).unwrap_or(*dt)),
    }
}

fn event_of(e: &Comp, id: String, series: Option<String>, start: &Dt, end: &Dt, tz: &TimeZone) -> Option<Event> {
    let cancelled = e.prop("STATUS").is_some_and(|p| p.value.eq_ignore_ascii_case("CANCELLED"));
    Some(Event {
        id,
        status: Some(if cancelled { "cancelled" } else { "confirmed" }.into()),
        summary: e.text("SUMMARY"),
        location: e.text("LOCATION"),
        description: e.text("DESCRIPTION"),
        start: when(start, tz)?,
        end: when(end, tz)?,
        recurring_event_id: series,
        ..Default::default()
    })
}

/// the events in an object between two moments
pub fn events_of(o: &Object, from: Timestamp, to: Timestamp, tz: &TimeZone) -> Vec<Event> {
    let Some(cal) = ical::parse(&o.data) else { return vec![] };
    let vevents: Vec<&Comp> = cal.subs_named("VEVENT").collect();
    let rid_of = |e: &Comp| e.prop("RECURRENCE-ID").and_then(Dt::from_prop);
    let overrides: Vec<(String, &Comp)> = vevents.iter().filter_map(|e| rid_of(e).map(|r| (r.key(tz), *e))).collect();
    let master = vevents.iter().find(|e| e.prop("RECURRENCE-ID").is_none());
    let occ_id = |key: &str| format!("{}#{key}", o.url);
    let mut out = Vec::new();
    let mut used = Vec::new();
    if let Some(m) = master
        && let Some(start) = m.prop("DTSTART").and_then(Dt::from_prop)
    {
        let end = end_of(m, &start);
        let len = start.zoned(tz).zip(end.zoned(tz)).map(|(a, b)| b.timestamp().duration_since(a.timestamp())).unwrap_or_default();
        match m.prop("RRULE") {
            None => {
                if let Some(e) = event_of(m, o.url.clone(), None, &start, &end, tz) {
                    out.push(e);
                }
            }
            Some(rule) => {
                let ex: Vec<Dt> = m.props_named("EXDATE").flat_map(|p| p.value.split(',').filter_map(|v| Dt::from_prop(&Prop { value: v.to_string(), ..p.clone() })).collect::<Vec<_>>()).collect();
                // from a little before the window: an occurrence may start before it and end in it
                let early = from.checked_sub(len).unwrap_or(from);
                for occ in ical::occurrences(&start, &rule.value, &ex, early, to, tz, 2000) {
                    let key = occ.key(tz);
                    if let Some((_, ov)) = overrides.iter().find(|(k, _)| *k == key) {
                        used.push(key.clone());
                        if let Some(s) = ov.prop("DTSTART").and_then(Dt::from_prop) {
                            let e = end_of(ov, &s);
                            out.extend(event_of(ov, occ_id(&key), Some(o.url.clone()), &s, &e, tz));
                        }
                        continue;
                    }
                    let oend = match (&occ, &end) {
                        (Dt::Date(d), Dt::Date(_)) => {
                            let days = (len.as_secs() / 86400).max(1);
                            Dt::Date(d.checked_add(jiff::Span::new().days(days)).unwrap_or(*d))
                        }
                        _ => occ.zoned(tz).and_then(|z| z.timestamp().checked_add(len).ok()).map(Dt::Utc).unwrap_or(occ.clone()),
                    };
                    out.extend(event_of(m, occ_id(&key), Some(o.url.clone()), &occ, &oend, tz));
                }
            }
        }
    }
    // occurrences on their own: the server expanded the series, or one was moved into the window
    for (key, ov) in &overrides {
        if used.contains(key) {
            continue;
        }
        if let Some(s) = ov.prop("DTSTART").and_then(Dt::from_prop) {
            let e = end_of(ov, &s);
            out.extend(event_of(ov, occ_id(key), Some(o.url.clone()), &s, &e, tz));
        }
    }
    out
}

// ---- the app's changes ----

/// a Google-style start or end ({"date"} or {"dateTime", "timeZone"}): `zoned` keeps a time in
/// its zone (a repeating event, so its wall time holds across clock changes), else UTC
fn dt_of(v: &Value, zoned: bool) -> Option<Dt> {
    if let Some(d) = v["date"].as_str() {
        return d.parse().ok().map(Dt::Date);
    }
    let t: Timestamp = v["dateTime"].as_str()?.parse().ok()?;
    match v["timeZone"].as_str().filter(|_| zoned).and_then(|z| TimeZone::get(z).ok().map(|tz| (z, tz))) {
        Some((name, tz)) => Some(Dt::Zoned(t.to_zoned(tz).datetime(), name.to_string())),
        None => Some(Dt::Utc(t)),
    }
}

/// the body's fields onto an event (null or "" removes a text; start and end replaced when given)
fn apply_body(e: &mut Comp, body: &Value) {
    for (k, name) in [("summary", "SUMMARY"), ("location", "LOCATION"), ("description", "DESCRIPTION")] {
        if let Some(v) = body.get(k) {
            e.set_text(name, v.as_str().unwrap_or(""));
        }
    }
    let zoned = e.prop("RRULE").is_some() || body.get("recurrence").is_some();
    for (k, name) in [("start", "DTSTART"), ("end", "DTEND")] {
        if let Some(d) = body.get(k).and_then(|v| dt_of(v, zoned)) {
            e.set(Some(d.to_prop(name)), name);
        }
    }
    if body.get("end").is_some() {
        e.set(None, "DURATION");
    }
    e.set(Some(ical::stamp()), "DTSTAMP");
    let seq = e.prop("SEQUENCE").and_then(|p| p.value.trim().parse::<i64>().ok()).unwrap_or(0);
    e.set(Some(Prop::new("SEQUENCE", &(seq + 1).to_string())), "SEQUENCE");
}

/// a new event's object: its UID, the calendar object's text
pub fn new_object(body: &Value) -> (String, String) {
    let uid = ical::new_uid();
    let mut e = Comp::new("VEVENT");
    e.props.push(Prop::new("UID", &uid));
    if let Some(r) = body["recurrence"].as_array().and_then(|a| a.first()).and_then(Value::as_str) {
        e.props.push(Prop::new("RRULE", r.trim_start_matches("RRULE:")));
    }
    apply_body(&mut e, body);
    e.set(None, "SEQUENCE");
    (uid, ical::write(&ical::calendar(vec![e])))
}

/// a new event's URL in a calendar
pub fn object_url(cal_url: &str, uid: &str) -> String {
    let name: String = uid.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' }).collect();
    format!("{}{}{name}.ics", cal_url, if cal_url.ends_with('/') { "" } else { "/" })
}

/// (the object's URL, the occurrence's key) from an event's id
pub fn split_id(id: &str) -> (&str, Option<&str>) {
    match id.split_once('#') {
        Some((u, k)) => (u, Some(k)),
        None => (id, None),
    }
}

/// a Dt from an occurrence's key, in the form the series' start has (a date, or UTC)
fn rid_dt(key: &str) -> Option<Dt> {
    Dt::from_prop(&Prop::new("RECURRENCE-ID", key))
}

/// a change to an object's text: one occurrence (`key`) becomes an exception, or the event itself
pub fn patched(data: &str, key: Option<&str>, body: &Value, tz: &TimeZone) -> Option<String> {
    let mut cal = ical::parse(data)?;
    match key {
        None => {
            let e = cal.subs.iter_mut().find(|c| c.name == "VEVENT" && c.prop("RECURRENCE-ID").is_none())?;
            apply_body(e, body);
        }
        Some(k) => {
            let at = cal.subs.iter().position(|c| c.name == "VEVENT" && c.prop("RECURRENCE-ID").and_then(Dt::from_prop).is_some_and(|r| r.key(tz) == k));
            match at {
                Some(i) => apply_body(&mut cal.subs[i], body),
                None => {
                    // a new exception: the series' fields, at that occurrence, without the rule
                    let m = cal.subs.iter().find(|c| c.name == "VEVENT" && c.prop("RECURRENCE-ID").is_none())?.clone();
                    let start = m.prop("DTSTART").and_then(Dt::from_prop)?;
                    let end = end_of(&m, &start);
                    let rid = rid_dt(k)?;
                    let mut ov = m;
                    for p in ["RRULE", "RDATE", "EXDATE", "DURATION"] {
                        ov.set(None, p);
                    }
                    // the occurrence's own start and end before the change
                    let len = start.zoned(tz).zip(end.zoned(tz)).map(|(a, b)| b.timestamp().duration_since(a.timestamp())).unwrap_or_default();
                    let ostart = rid.clone();
                    let oend = match &ostart {
                        Dt::Date(d) => Dt::Date(d.checked_add(jiff::Span::new().days((len.as_secs() / 86400).max(1))).unwrap_or(*d)),
                        _ => ostart.zoned(tz).and_then(|z| z.timestamp().checked_add(len).ok()).map(Dt::Utc).unwrap_or(ostart.clone()),
                    };
                    ov.set(Some(ostart.to_prop("DTSTART")), "DTSTART");
                    ov.set(Some(oend.to_prop("DTEND")), "DTEND");
                    ov.set(Some(rid.to_prop("RECURRENCE-ID")), "RECURRENCE-ID");
                    apply_body(&mut ov, body);
                    cal.subs.push(ov);
                }
            }
        }
    }
    Some(ical::write(&cal))
}

/// one occurrence taken out of a series: its exception gone, an EXDATE on the series
pub fn without(data: &str, key: &str, tz: &TimeZone) -> Option<String> {
    let mut cal = ical::parse(data)?;
    cal.subs.retain(|c| !(c.name == "VEVENT" && c.prop("RECURRENCE-ID").and_then(Dt::from_prop).is_some_and(|r| r.key(tz) == key)));
    let m = cal.subs.iter_mut().find(|c| c.name == "VEVENT" && c.prop("RECURRENCE-ID").is_none())?;
    let rid = rid_dt(key)?;
    m.props.push(rid.to_prop("EXDATE"));
    m.set(Some(ical::stamp()), "DTSTAMP");
    Some(ical::write(&cal))
}

/// a change, sent: the new object's URL for an insert
pub fn send(c: &dav::Client, cal_url: &str, op: &crate::store::Op, id: &str, tz: &TimeZone) -> Result<Option<String>, Error> {
    use crate::store::Op;
    match op {
        Op::Insert { body, .. } => {
            let (uid, data) = new_object(body);
            let url = object_url(cal_url, &uid);
            c.put(&url, &data, None)?;
            Ok(Some(url))
        }
        Op::Patch { body, .. } => {
            let (url, key) = split_id(id);
            let o = c.get(url)?;
            let data = patched(&o.data, key, body, tz).ok_or_else(|| Error::Other("the event on the server can't be read".into()))?;
            c.put(url, &data, Some(&o.etag))?;
            Ok(None)
        }
        Op::Delete { .. } => {
            let (url, key) = split_id(id);
            match key {
                None => c.delete(url, "")?,
                Some(k) => {
                    let o = c.get(url)?;
                    let data = without(&o.data, k, tz).ok_or_else(|| Error::Other("the event on the server can't be read".into()))?;
                    c.put(url, &data, Some(&o.etag))?;
                }
            }
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::date;
    use serde_json::json;

    fn obj(data: &str) -> Object {
        Object { url: "https://dav.example/cal/a.ics".into(), etag: "\"1\"".into(), data: data.into() }
    }

    fn ts(y: i16, m: i8, d: i8) -> Timestamp {
        date(y, m, d).to_zoned(TimeZone::UTC).unwrap().timestamp()
    }

    const SERIES: &str = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:s\r\nSUMMARY:Standup\r\nDTSTART;TZID=America/New_York:20261102T093000\r\nDURATION:PT15M\r\nRRULE:FREQ=WEEKLY;BYDAY=MO,WE;COUNT=4\r\nEXDATE;TZID=America/New_York:20261104T093000\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:s\r\nRECURRENCE-ID;TZID=America/New_York:20261109T093000\r\nSUMMARY:Standup (late)\r\nDTSTART;TZID=America/New_York:20261109T110000\r\nDTEND;TZID=America/New_York:20261109T111500\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

    #[test]
    fn a_series_expanded_here() {
        let ny = TimeZone::get("America/New_York").unwrap();
        let ev = events_of(&obj(SERIES), ts(2026, 10, 1), ts(2027, 1, 1), &ny);
        // Mon 2, (Wed 4 taken out), Mon 9 moved to 11:00, Wed 11
        let got: Vec<(String, String, String)> = ev
            .iter()
            .map(|e| {
                let s = e.span(&ny).unwrap();
                (s.start.strftime("%d %H:%M").to_string(), s.end.strftime("%H:%M").to_string(), e.title().to_string())
            })
            .collect();
        assert_eq!(got, [("02 09:30".into(), "09:45".into(), "Standup".into()), ("09 11:00".into(), "11:15".into(), "Standup (late)".into()), ("11 09:30".into(), "09:45".into(), "Standup".into())]);
        assert!(ev.iter().all(|e| e.recurring_event_id.as_deref() == Some("https://dav.example/cal/a.ics")));
        assert_eq!(ev[0].id, "https://dav.example/cal/a.ics#20261102T143000Z");
    }

    #[test]
    fn expanded_by_the_server_and_single() {
        let tz = TimeZone::UTC;
        let exp = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:s\r\nRECURRENCE-ID:20261102T143000Z\r\nSUMMARY:A\r\nDTSTART:20261102T143000Z\r\nDTEND:20261102T144500Z\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:s\r\nRECURRENCE-ID:20261109T143000Z\r\nSUMMARY:A\r\nDTSTART:20261109T143000Z\r\nDTEND:20261109T144500Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let ev = events_of(&obj(exp), ts(2026, 10, 1), ts(2027, 1, 1), &tz);
        assert_eq!(ev.len(), 2);
        assert_eq!(ev[1].id, "https://dav.example/cal/a.ics#20261109T143000Z");
        let one = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:x\r\nSUMMARY:Trip\\, long\r\nDTSTART;VALUE=DATE:20261112\r\nDTEND;VALUE=DATE:20261115\r\nSTATUS:CANCELLED\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let ev = events_of(&obj(one), ts(2026, 10, 1), ts(2027, 1, 1), &tz);
        assert_eq!((ev[0].id.as_str(), ev[0].title(), ev[0].cancelled()), ("https://dav.example/cal/a.ics", "Trip, long", true));
        assert_eq!(ev[0].span(&tz).unwrap().days(), (date(2026, 11, 12), date(2026, 11, 14)));
        assert_eq!(duration("PT1H30M"), Some(SignedDuration::from_mins(90)));
        assert_eq!(duration("P1W"), Some(SignedDuration::from_hours(168)));
        assert_eq!(duration("-PT15M"), Some(SignedDuration::from_mins(-15)));
    }

    #[test]
    fn writes() {
        let ny = TimeZone::get("America/New_York").unwrap();
        // a new weekly event keeps its zone; a one-off goes as UTC
        let body = json!({"summary": "Walk, then tea", "start": {"dateTime": "2026-11-12T09:00:00-05:00", "timeZone": "America/New_York"}, "end": {"dateTime": "2026-11-12T10:00:00-05:00", "timeZone": "America/New_York"}, "recurrence": ["RRULE:FREQ=WEEKLY"]});
        let (uid, data) = new_object(&body);
        let c = ical::parse(&data).unwrap();
        let e = &c.subs[0];
        assert_eq!(e.prop("UID").unwrap().value, uid);
        assert_eq!(e.text("SUMMARY").unwrap(), "Walk, then tea");
        assert_eq!(e.prop("DTSTART").unwrap().param("TZID"), Some("America/New_York"));
        assert_eq!(e.prop("DTSTART").unwrap().value, "20261112T090000");
        assert_eq!(e.prop("RRULE").unwrap().value, "FREQ=WEEKLY");
        let (_, data) = new_object(&json!({"summary": "x", "start": {"date": "2026-11-12"}, "end": {"date": "2026-11-13"}}));
        assert!(data.contains("DTSTART;VALUE=DATE:20261112"));
        assert!(object_url("https://h/cal/", &uid).starts_with("https://h/cal/") && object_url("https://h/cal/", &uid).ends_with("-titan.ics"));
        // one occurrence changed: an exception at it, the series as it was
        let p = patched(SERIES, Some("20261111T143000Z"), &json!({"summary": "Standup (moved)", "location": "Room 2"}), &ny).unwrap();
        let back = events_of(&obj(&p), ts(2026, 10, 1), ts(2027, 1, 1), &ny);
        let moved = back.iter().find(|e| e.id.ends_with("#20261111T143000Z")).unwrap();
        assert_eq!((moved.title(), moved.location.as_deref()), ("Standup (moved)", Some("Room 2")));
        assert_eq!(moved.span(&ny).unwrap().start.strftime("%H:%M").to_string(), "09:30");
        assert_eq!(back.iter().filter(|e| e.title() == "Standup").count(), 1);
        // the existing exception changed in place
        let p2 = patched(&p, Some("20261109T143000Z"), &json!({"summary": "Standup (later)"}), &ny).unwrap();
        assert_eq!(ical::parse(&p2).unwrap().subs.len(), 3);
        // one occurrence deleted: the exception gone, an EXDATE
        let d = without(SERIES, "20261109T143000Z", &ny).unwrap();
        let left = events_of(&obj(&d), ts(2026, 10, 1), ts(2027, 1, 1), &ny);
        assert_eq!(left.len(), 2);
        assert!(left.iter().all(|e| e.title() == "Standup"));
        // a single event's change; the text cleared
        let one = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:x\r\nSUMMARY:A\r\nLOCATION:Here\r\nDTSTART:20261112T170000Z\r\nDURATION:PT1H\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let p = patched(one, None, &json!({"summary": "B", "location": null, "start": {"dateTime": "2026-11-12T18:00:00Z"}, "end": {"dateTime": "2026-11-12T18:30:00Z"}}), &ny).unwrap();
        let c = ical::parse(&p).unwrap();
        let e = &c.subs[0];
        assert_eq!((e.text("SUMMARY").as_deref(), e.prop("LOCATION").is_none(), e.prop("DURATION").is_none()), (Some("B"), true, true));
        assert_eq!(e.prop("DTSTART").unwrap().value, "20261112T180000Z");
        assert_eq!(e.prop("SEQUENCE").unwrap().value, "1");
        assert_eq!(split_id("u#k"), ("u", Some("k")));
    }
}
