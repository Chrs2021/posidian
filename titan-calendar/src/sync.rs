//! One sync, off the main thread, for every account Calendar uses: the changes made here are
//! sent first, in order (each account's in its own order: one that's offline or refuses the
//! sign-in keeps its changes and the others go on), then each account's calendars and their
//! events in a window around today are fetched whole, repeating events as their occurrences
//! (Google expands them; a CalDAV series is expanded here, caldav.rs). It runs when the app opens,
//! every 15 minutes while it's open, after a change, and on request.

use crate::{
    caldav,
    google::{Api, Error},
    model::{Calendar, Event, When, qid, split_qid},
    store::{Op, is_local},
};
use jiff::{ToSpan, Zoned, civil::Date, tz::TimeZone};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use titan_account::dav;

/// what went wrong with an account
#[derive(Debug, Clone, PartialEq)]
pub enum Trouble {
    /// no answer: try again later
    Offline(String),
    /// the sign-in was refused, or there's none: the Accounts app
    SignIn(String),
    Other(String),
}

impl From<Error> for Trouble {
    fn from(e: Error) -> Trouble {
        match e {
            Error::Offline(m) => Trouble::Offline(m),
            Error::SignedOut(m) => Trouble::SignIn(m),
            e => Trouble::Other(e.to_string()),
        }
    }
}

impl From<dav::Error> for Trouble {
    fn from(e: dav::Error) -> Trouble {
        match e {
            dav::Error::Offline(m) => Trouble::Offline(m),
            dav::Error::Auth(m) => Trouble::SignIn(m),
            e => Trouble::Other(e.to_string()),
        }
    }
}

/// where an account's calendars come from
pub enum Src {
    Google(Api),
    /// a CalDAV server: the client and where discovery starts
    Dav(dav::Client, String),
}

pub struct Source {
    pub account: String,
    pub src: Src,
}

pub struct Fetched {
    pub account: String,
    pub calendars: Vec<Calendar>,
    pub events: Vec<(String, Vec<Event>)>,
}

pub struct Outcome {
    /// the changes done (sent, or refused by the server), by their place in the queue
    pub done: Vec<usize>,
    /// events made here and their ids at the server: (calendar, ours, the server's)
    pub renamed: Vec<(String, String, String)>,
    /// each account whose fetch went through
    pub fetched: Vec<Fetched>,
    /// what stopped an account
    pub troubles: Vec<(String, Trouble)>,
    /// changes a server refused (dropped), and calendars it wouldn't list
    pub refused: Vec<String>,
    /// Unix seconds
    pub at: i64,
}

/// the days fetched: a year back, two years ahead
pub fn window(today: Date) -> (Date, Date) {
    let a = today.first_of_month().checked_sub(12.months()).unwrap_or(today);
    let b = today.first_of_month().checked_add(24.months()).unwrap_or(today);
    (a, b)
}

fn rfc3339(d: Date, tz: &TimeZone) -> String {
    d.to_zoned(tz.clone()).map(|z| z.timestamp().to_string()).unwrap_or_default()
}

fn what(op: &Op, body_title: Option<&str>) -> String {
    let t = body_title.map(|t| format!(" \u{201c}{t}\u{201d}")).unwrap_or_default();
    match op {
        Op::Insert { .. } => format!("adding{t}"),
        Op::Patch { .. } => format!("changing{t}"),
        Op::Delete { .. } => "deleting an event".into(),
    }
}

/// refused for good (dropped), not "try again"
fn refused_code(code: u16) -> bool {
    (400..500).contains(&code) && !matches!(code, 401 | 408 | 429)
}

pub fn run(sources: &mut [Source], ops: &[Op], today: Date, tz: &TimeZone) -> Outcome {
    let mut o = Outcome { done: vec![], renamed: vec![], fetched: vec![], troubles: vec![], refused: vec![], at: jiff::Timestamp::now().as_second() };
    // ours -> the server's, for changes to an event added earlier in this same run
    let mut ids: HashMap<(String, String), String> = HashMap::new();
    let mut stopped: HashSet<String> = HashSet::new();
    for (i, op) in ops.iter().enumerate() {
        let cal = op.cal().to_string();
        let (account, remote) = split_qid(&cal);
        if stopped.contains(account) {
            continue;
        }
        let Some(source) = sources.iter_mut().find(|s| s.account == account) else {
            // its account is gone
            o.done.push(i);
            continue;
        };
        let id = ids.get(&(cal.clone(), op.id().to_string())).cloned().unwrap_or_else(|| op.id().to_string());
        let title = match op {
            Op::Insert { body, .. } | Op::Patch { body, .. } => body["summary"].as_str().map(str::to_string),
            _ => None,
        };
        // an event made here that never reached the server: nothing to change there
        if !matches!(op, Op::Insert { .. }) && is_local(&id) {
            o.done.push(i);
            continue;
        }
        let r: Result<(), Trouble> = match &mut source.src {
            Src::Google(api) => {
                let r = match op {
                    Op::Insert { body, .. } => api.insert(remote, body).map(|e| {
                        ids.insert((cal.clone(), op.id().to_string()), e.id.clone());
                        o.renamed.push((cal.clone(), op.id().to_string(), e.id));
                    }),
                    Op::Patch { body, .. } => api.patch(remote, &id, body).map(|_| ()),
                    Op::Delete { .. } => api.delete(remote, &id),
                };
                match r {
                    Err(Error::Http(code, msg)) if refused_code(code) => {
                        o.refused.push(format!("Google refused {}: {msg}", what(op, title.as_deref())));
                        Ok(())
                    }
                    r => r.map_err(Trouble::from),
                }
            }
            Src::Dav(client, _) => {
                let r = caldav::send(client, remote, op, &id, tz).map(|url| {
                    if let Some(url) = url {
                        ids.insert((cal.clone(), op.id().to_string()), url.clone());
                        o.renamed.push((cal.clone(), op.id().to_string(), url));
                    }
                });
                match r {
                    Err(dav::Error::Http(code, msg)) if refused_code(code) => {
                        let why = if code == 412 { "it was changed on the server meanwhile".to_string() } else { format!("{code} {msg}") };
                        o.refused.push(format!("The server refused {}: {why}", what(op, title.as_deref())));
                        Ok(())
                    }
                    r => r.map_err(Trouble::from),
                }
            }
        };
        match r {
            Ok(()) => o.done.push(i),
            Err(t) => {
                stopped.insert(account.to_string());
                o.troubles.push((account.to_string(), t));
            }
        }
    }
    for s in sources.iter_mut() {
        if stopped.contains(&s.account) {
            continue;
        }
        match fetch(s, today, tz, &mut o.refused) {
            Ok(f) => o.fetched.push(f),
            Err(t) => o.troubles.push((s.account.clone(), t)),
        }
    }
    o
}

fn fetch(s: &mut Source, today: Date, tz: &TimeZone, refused: &mut Vec<String>) -> Result<Fetched, Trouble> {
    let (a, b) = window(today);
    let acct = s.account.clone();
    let mut out = Fetched { account: acct.clone(), calendars: vec![], events: vec![] };
    match &mut s.src {
        Src::Google(api) => {
            let (tmin, tmax) = (rfc3339(a, tz), rfc3339(b, tz));
            for c in api.calendars()? {
                let id = qid(&acct, &c.id);
                // free/busy only: no events to list
                if c.access_role.as_deref() != Some("freeBusyReader") {
                    match api.events(&c.id, &tmin, &tmax) {
                        Ok(v) => out.events.push((id.clone(), v)),
                        Err(Error::Http(code, msg)) => refused.push(format!("{}: Google said {code}: {msg}", c.name())),
                        Err(e) => return Err(e.into()),
                    }
                } else {
                    out.events.push((id.clone(), vec![]));
                }
                out.calendars.push(Calendar { id, ..c });
            }
        }
        Src::Dav(client, start) => {
            let home = client.home(start)?;
            let (from, to) = (a.to_zoned(tz.clone()).map(|z| z.timestamp()).unwrap_or_default(), b.to_zoned(tz.clone()).map(|z| z.timestamp()).unwrap_or_default());
            let f = |t: jiff::Timestamp| t.strftime("%Y%m%dT%H%M%SZ").to_string();
            for c in client.calendars(&home)? {
                if !c.has("VEVENT") {
                    continue;
                }
                // the series as stored, expanded here: servers' own expansion differs (Radicale
                // 3.2.3 gives every occurrence the series' first start, and drops a moved one)
                let objs = client.events(&c.url, &f(from), &f(to), false)?;
                let id = qid(&acct, &c.url);
                out.events.push((id.clone(), objs.iter().flat_map(|o| caldav::events_of(o, from, to, tz)).collect()));
                out.calendars.push(caldav::calendar(&c, id));
            }
        }
    }
    Ok(out)
}

/// demo calendars and events around `today` (TITAN_CALENDAR_FAKE: screenshots, tests; nothing
/// leaves the phone)
pub fn demo(today: Date, tz: &TimeZone) -> (Vec<Calendar>, Vec<(String, Vec<Event>)>) {
    let cal = |id: &str, name: &str, colour: &str, role: &str| Calendar {
        id: id.into(),
        summary: name.into(),
        background_color: Some(colour.into()),
        access_role: Some(role.into()),
        primary: Some(id == "me"),
        ..Default::default()
    };
    let cals = vec![cal("me", "Personal", "#9a9cff", "owner"), cal("work", "Work", "#ffad46", "writer"), cal("holidays", "Holidays", "#7bd148", "reader")];
    let at = |d: Date, h: i8, m: i8| When::at(&d.at(h, m, 0, 0).to_zoned(tz.clone()).unwrap());
    let ev = |id: &str, title: &str, start: When, end: When| Event { id: id.into(), status: Some("confirmed".into()), summary: Some(title.into()), start, end, ..Default::default() };
    let day = |n: i64| today.checked_add(n.days()).unwrap();
    let mut me = vec![
        Event { location: Some("Riverside Caf\u{e9}".into()), ..ev("lunch", "Lunch with Sam", at(today, 12, 30), at(today, 13, 30)) },
        ev("dentist", "Dentist", at(day(1), 15, 0), at(day(1), 15, 45)),
        Event { description: Some("Bring the tent".into()), ..ev("trip", "Camping trip", When::day(day(4)), When::day(day(7))) },
        ev("film", "Film night", at(day(-3), 20, 0), at(day(-3), 22, 30)),
        ev("run", "Long run", at(day(9), 7, 0), at(day(9), 8, 30)),
    ];
    me.push(ev("late", "Night train", at(day(12), 22, 40), at(day(13), 6, 15)));
    let mut work = vec![ev("review", "Design review", at(today, 15, 0), at(today, 16, 0)), ev("offsite", "Team offsite", When::day(day(16)), When::day(day(17)))];
    // a repeating standup, as Google lists it: its weekday occurrences
    let mut d = today.first_of_month();
    while d < day(60) {
        if d.weekday().to_monday_zero_offset() < 5 {
            let mut e = ev(&format!("standup_{}", d.strftime("%Y%m%d")), "Standup", at(d, 9, 30), at(d, 9, 45));
            e.recurring_event_id = Some("standup".into());
            work.push(e);
        }
        d = d.tomorrow().unwrap();
    }
    let holidays = vec![ev("h1", "Public holiday", When::day(day(14)), When::day(day(15)))];
    (cals, vec![("me".into(), me), ("work".into(), work), ("holidays".into(), holidays)])
}

/// the body of a new event or a change: title, place, notes, times (a date for all day, the end
/// exclusive), and how it repeats ("RRULE:FREQ=WEEKLY"; new events only)
pub fn body(title: &str, location: &str, notes: &str, start: When, end: When, rrule: Option<&str>, patch: bool) -> Value {
    let text = |s: &str| if s.trim().is_empty() { Value::Null } else { json!(s.trim()) };
    // a change sets the other form to null, so Google drops it (all day <-> a time)
    let when = |w: When| {
        let mut v = serde_json::to_value(&w).unwrap_or(json!({}));
        if patch {
            for k in ["date", "dateTime", "timeZone"] {
                if v.get(k).is_none() {
                    v[k] = Value::Null;
                }
            }
        }
        v
    };
    let mut b = json!({"summary": title.trim(), "start": when(start), "end": when(end)});
    for (k, v) in [("location", text(location)), ("description", text(notes))] {
        if patch || !v.is_null() {
            b[k] = v;
        }
    }
    if let Some(r) = rrule {
        b["recurrence"] = json!([r]);
    }
    b
}

/// today in the phone's zone (TITAN_CALENDAR_TODAY=YYYY-MM-DD for screenshots)
pub fn today(tz: &TimeZone) -> Date {
    std::env::var("TITAN_CALENDAR_TODAY").ok().and_then(|s| s.parse().ok()).unwrap_or_else(|| Zoned::now().with_time_zone(tz.clone()).date())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::google::{TokenSource, mock};
    use jiff::civil::date;

    fn api(base: &str) -> Api {
        let src: TokenSource = Box::new(|_| Ok("a".into()));
        let mut a = Api::new(src);
        a.base = base.into();
        a
    }

    #[test]
    fn sends_in_order_then_fetches() {
        let (base, seen) = mock::serve(vec![
            ("POST", "/calendars/me/events", 200, r#"{"id":"g1","summary":"New","start":{"date":"2026-11-12"},"end":{"date":"2026-11-13"}}"#.into()),
            ("PATCH", "/calendars/me/events/g1", 200, r#"{"id":"g1"}"#.into()),
            ("PATCH", "/calendars/me/events/old", 400, r#"{"error":{"message":"Invalid start time."}}"#.into()),
            ("GET", "/users/me/calendarList", 200, r##"{"items":[{"id":"me","summary":"Me","accessRole":"owner"},{"id":"fb","summary":"Boss","accessRole":"freeBusyReader"}]}"##.into()),
            ("GET", "/calendars/me/events", 200, r#"{"items":[{"id":"g1","summary":"New","start":{"date":"2026-11-12"},"end":{"date":"2026-11-13"}}]}"#.into()),
        ]);
        let ops = vec![
            Op::Insert { cal: "g|me".into(), id: "local-1".into(), body: json!({"summary": "New"}) },
            Op::Patch { cal: "g|me".into(), id: "local-1".into(), body: json!({"summary": "Newer"}) },
            Op::Patch { cal: "g|me".into(), id: "old".into(), body: json!({"summary": "Bad"}) },
            // an account that's offline: its change waits, the others go on
            Op::Delete { cal: "d|https://x/cal/".into(), id: "https://x/cal/e.ics".into() },
        ];
        let mut src = vec![
            Source { account: "g".into(), src: Src::Google(api(&base)) },
            Source { account: "d".into(), src: Src::Dav(dav::Client::new("u", "p"), "http://127.0.0.1:1/".into()) },
        ];
        let o = run(&mut src, &ops, date(2026, 11, 12), &TimeZone::UTC);
        assert_eq!(o.done, [0, 1, 2]);
        assert_eq!(o.renamed, [("g|me".into(), "local-1".into(), "g1".into())]);
        assert_eq!(o.refused.len(), 1);
        assert!(o.refused[0].contains("Invalid start time"));
        assert!(matches!(o.troubles[..], [(ref a, Trouble::Offline(_))] if a == "d"));
        let f = &o.fetched[0];
        assert_eq!(f.calendars.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["g|me", "g|fb"]);
        assert_eq!(f.events[0].1[0].id, "g1");
        assert!(f.events[1].1.is_empty()); // free/busy: not asked
        let s = seen.lock().unwrap();
        // the patch went to Google's id; the window is a year back, two years ahead
        assert_eq!(s[1].target, "/calendars/me/events/g1");
        let list = s.iter().find(|x| x.target.starts_with("/calendars/me/events?")).unwrap();
        assert!(list.target.contains("timeMin=2025-11-01T00%3A00%3A00Z") && list.target.contains("timeMax=2028-11-01T00%3A00%3A00Z"));
    }

    #[test]
    fn a_removed_account_drops_its_changes() {
        let ops = vec![Op::Delete { cal: "gone|me".into(), id: "x".into() }];
        let o = run(&mut [], &ops, date(2026, 11, 12), &TimeZone::UTC);
        assert_eq!(o.done, [0]);
        assert!(o.fetched.is_empty() && o.troubles.is_empty());
    }

    #[test]
    fn bodies() {
        let tz = TimeZone::get("Europe/Lisbon").unwrap();
        let s = When::at(&date(2026, 11, 12).at(9, 0, 0, 0).to_zoned(tz.clone()).unwrap());
        let e = When::at(&date(2026, 11, 12).at(10, 0, 0, 0).to_zoned(tz).unwrap());
        let b = body(" Walk ", "", "", s.clone(), e.clone(), Some("RRULE:FREQ=WEEKLY"), false);
        assert_eq!(b, json!({"summary": "Walk", "start": {"dateTime": "2026-11-12T09:00:00+00:00", "timeZone": "Europe/Lisbon"}, "end": {"dateTime": "2026-11-12T10:00:00+00:00", "timeZone": "Europe/Lisbon"}, "recurrence": ["RRULE:FREQ=WEEKLY"]}));
        let p = body("Walk", "Park", "", When::day(date(2026, 11, 12)), When::day(date(2026, 11, 13)), None, true);
        assert_eq!(p["start"], json!({"date": "2026-11-12", "dateTime": null, "timeZone": null}));
        assert_eq!((p["location"].clone(), p["description"].clone()), (json!("Park"), Value::Null));
        assert!(p.as_object().unwrap().contains_key("description"));
    }

    #[test]
    fn demo_is_sane() {
        let (cals, evs) = demo(date(2026, 11, 12), &TimeZone::UTC);
        assert_eq!(cals.len(), evs.len());
        assert!(evs.iter().flat_map(|x| &x.1).all(|e| e.span(&TimeZone::UTC).is_some()));
    }
}
