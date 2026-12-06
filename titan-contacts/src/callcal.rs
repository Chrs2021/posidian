//! Calls copied to a calendar: off unless the user turns it on (Phone settings, Call settings),
//! choosing one of the calendars of an account that has Calendar on. Each call that ended after
//! the opt-in becomes an event (who, which way, how long; the number in the description), once:
//! a CalDAV object at a name made from the call's id (If-None-Match), or a Google Calendar event
//! with an id made from it (a second insert is a 409). titan-call-watch starts
//! `titan-contacts-sync --calls` after each call; what can't be sent waits for the next run.

use crate::calllog::{self, Call, Dir, Kind, Settings};
use crate::store::{Book, Index};
use crate::vcard::{escape, utc_text};
use crate::phone;
use serde_json::{Value, json};
use std::path::Path;
use titan_account::{
    account::{Account, Accounts, Kind as AKind, Secrets, Service},
    dav::{self, Client, Error},
    google,
};

const GCAL: &str = "https://www.googleapis.com/calendar/v3";

/// a calendar calls can go to
#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    pub account: String,
    pub account_title: String,
    pub calendar: String,
    pub name: String,
}

fn google_client(dir: &Path, a: &Account) -> Result<Client, String> {
    let t = google::access_token(dir, &a.id, google::TOKEN_URL).map_err(|e| e.to_string())?;
    Ok(Client::bearer(&t))
}

/// the calendars of every account with Calendar on that can take events
pub fn calendars(accounts_dir: &Path) -> Vec<Result<Choice, String>> {
    let mut out = Vec::new();
    for a in Accounts::load(accounts_dir).using(Service::Calendar) {
        let r: Result<Vec<Choice>, String> = (|| {
            if a.kind == AKind::Google {
                let c = google_client(accounts_dir, &a)?;
                let (_, _, _, text) = c.request("GET", &format!("{GCAL}/users/me/calendarList?minAccessRole=writer"), &[], None).map_err(|e| e.to_string())?;
                let v: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
                Ok(v["items"].as_array().cloned().unwrap_or_default().iter().map(|i| Choice { account: a.id.clone(), account_title: a.title(), calendar: i["id"].as_str().unwrap_or("").into(), name: i["summary"].as_str().unwrap_or("Calendar").into() }).filter(|c| !c.calendar.is_empty()).collect())
            } else {
                let pass = Secrets::load(accounts_dir).get(&a.id).map(str::to_string).ok_or("no password saved")?;
                let cals = dav::check(&a.dav.url, &a.dav_user(), &pass).map_err(|e| e.to_string())?;
                Ok(cals.into_iter().filter(|c| c.writable && c.has("VEVENT")).map(|c| Choice { account: a.id.clone(), account_title: a.title(), calendar: c.url, name: c.name }).collect())
            }
        })();
        match r {
            Ok(v) => out.extend(v.into_iter().map(Ok)),
            Err(e) => out.push(Err(format!("{}: {e}", a.title()))),
        }
    }
    out
}

/// what the event says: (title, description)
pub fn describe(c: &Call, name: Option<&str>) -> (String, String) {
    let who = name.map(str::to_string).unwrap_or_else(|| if c.number.is_empty() { "a withheld number".into() } else { phone::pretty(&c.number) });
    let title = match c.kind() {
        Kind::Incoming => format!("Call from {who}"),
        Kind::Outgoing => format!("Call to {who}"),
        Kind::Missed => format!("Missed call from {who}"),
        Kind::Declined => format!("Declined call from {who}"),
        Kind::NoAnswer => format!("Call to {who} (no answer)"),
    };
    let mut d = format!("{} call", c.kind_text());
    if c.duration > 0 {
        d.push_str(&format!(", {}", calllog::duration_text(c.duration)));
    }
    if !c.number.is_empty() {
        d.push_str(&format!("\nNumber: {}", phone::pretty(&c.number)));
    }
    if c.via == "volte" {
        d.push_str("\nOver VoLTE");
    }
    (title, d)
}

fn end_of(c: &Call) -> i64 {
    c.start + (c.duration as i64).max(60)
}

/// an iCalendar object for a call
pub fn ics(c: &Call, name: Option<&str>) -> String {
    let (title, desc) = describe(c, name);
    let lines = [
        "BEGIN:VCALENDAR".to_string(),
        "VERSION:2.0".into(),
        "PRODID:-//pOSidian//titan-contacts//EN".into(),
        "BEGIN:VEVENT".into(),
        format!("UID:{}", event_uid(c)),
        format!("DTSTAMP:{}", utc_text(crate::store::now())),
        format!("DTSTART:{}", utc_text(c.start)),
        format!("DTEND:{}", utc_text(end_of(c))),
        format!("SUMMARY:{}", escape(&title)),
        format!("DESCRIPTION:{}", escape(&desc)),
        format!("CATEGORIES:{}", if c.dir == Dir::In { "Phone call,Incoming" } else { "Phone call,Outgoing" }),
        "TRANSP:TRANSPARENT".into(),
        "END:VEVENT".into(),
        "END:VCALENDAR".into(),
    ];
    let mut s = String::new();
    for l in lines {
        let mut width = 0;
        for ch in l.chars() {
            if width + ch.len_utf8() > 75 {
                s.push_str("\r\n ");
                width = 1;
            }
            s.push(ch);
            width += ch.len_utf8();
        }
        s.push_str("\r\n");
    }
    s
}

pub fn event_uid(c: &Call) -> String {
    format!("call-{}@titan-pocket", c.id.replace([':', '/'], "-"))
}

/// Google's event id: base32hex characters (a-v, 0-9), so the call's id in hex
pub fn google_id(c: &Call) -> String {
    format!("tc{}", c.id.bytes().map(|b| format!("{b:02x}")).collect::<String>())
}

fn rfc3339(t: i64) -> String {
    let s = utc_text(t);
    format!("{}-{}-{}T{}:{}:{}Z", &s[0..4], &s[4..6], &s[6..8], &s[9..11], &s[11..13], &s[13..15])
}

fn push_one(c: &Client, a: &Account, calendar: &str, call: &Call, name: Option<&str>) -> Result<(), Error> {
    if a.kind == AKind::Google {
        let (title, desc) = describe(call, name);
        let body = json!({
            "id": google_id(call),
            "summary": title,
            "description": desc,
            "start": {"dateTime": rfc3339(call.start)},
            "end": {"dateTime": rfc3339(end_of(call))},
            "transparency": "transparent",
        });
        let url = format!("{GCAL}/calendars/{}/events", google::enc(calendar));
        return match c.request("POST", &url, &[("Content-Type", "application/json")], Some(&body.to_string())) {
            Ok(_) | Err(Error::Http(409, _)) => Ok(()),
            Err(e) => Err(e),
        };
    }
    let base = if calendar.ends_with('/') { calendar.to_string() } else { format!("{calendar}/") };
    let url = format!("{base}{}.ics", event_uid(call).replace('@', "-"));
    match c.put(&url, &ics(call, name), None) {
        Ok(_) | Err(Error::Http(412, _)) => Ok(()),
        Err(e) => Err(e),
    }
}

/// the calls not yet in the calendar sent there; how many (0 when it's off)
pub fn push(accounts_dir: &Path, data_dir: &Path) -> Result<usize, String> {
    let Some(cc) = Settings::load(data_dir).calls_calendar else { return Ok(0) };
    let todo: Vec<Call> = calllog::load(data_dir).into_iter().filter(|c| !c.in_calendar && c.start >= cc.since).collect();
    if todo.is_empty() {
        return Ok(0);
    }
    let a = Accounts::load(accounts_dir).get(&cc.account).cloned().ok_or("the calendar's account is gone: choose another in Call settings")?;
    let client = if a.kind == AKind::Google {
        google_client(accounts_dir, &a)?
    } else {
        let pass = Secrets::load(accounts_dir).get(&a.id).map(str::to_string).ok_or("no password saved for the calendar's account")?;
        Client::new(&a.dav_user(), &pass)
    };
    let idx = Index::of(&Book::load(data_dir));
    let mut done = Vec::new();
    let mut err = None;
    for call in &todo {
        let name = idx.lookup(&call.number).map(|m| m.name);
        match push_one(&client, &a, &cc.calendar, call, name.as_deref()) {
            Ok(()) => done.push(call.id.clone()),
            Err(e) => {
                err = Some(e.to_string());
                break;
            }
        }
    }
    if !done.is_empty() {
        calllog::update(data_dir, |v| {
            for c in v.iter_mut() {
                if done.contains(&c.id) {
                    c.in_calendar = true;
                }
            }
        })
        .map_err(|e| e.to_string())?;
    }
    match err {
        Some(e) if done.is_empty() => Err(e),
        _ => Ok(done.len()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calllog::Live;

    #[test]
    fn events() {
        let mut l = Live::new("ims:4", Dir::Out, "+15550100001", "volte");
        l.start = 1795000000;
        l.answered_at = Some(1795000010);
        let c = l.ended(1795000130);
        let (t, d) = describe(&c, Some("Ann Lee"));
        assert_eq!(t, "Call to Ann Lee");
        assert_eq!(d, "Outgoing call, 2 min 00 s\nNumber: +1 (555) 010-0001\nOver VoLTE");
        let x = ics(&c, None);
        assert!(x.contains("SUMMARY:Call to +1 (555) 010-0001\r\n"));
        assert!(x.contains("DTSTART:20261118T110640Z\r\nDTEND:20261118T110840Z"));
        assert!(x.contains("UID:call-1795000000-ims-4@titan-pocket"));
        assert!(x.lines().all(|l| l.len() <= 76));
        let g = google_id(&c);
        assert!(g.len() >= 5 && g.chars().all(|ch| ch.is_ascii_digit() || ('a'..='v').contains(&ch)));
        assert_eq!(rfc3339(1795000000), "2026-11-18T11:06:40Z");
        let mut m = Live::new("mm:1", Dir::In, "", "cs");
        m.start = 5;
        assert_eq!(describe(&m.ended(9), None).0, "Missed call from a withheld number");
    }
}
