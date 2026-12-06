//! Calendars and events as Google Calendar API v3 has them (the fields this app uses; CalDAV's
//! are made the same, caldav.rs), and their times in the phone's time zone.

use jiff::{
    ToSpan, Zoned,
    civil::{Date, Time},
    tz::TimeZone,
};
use serde::{Deserialize, Serialize};

/// a calendar's id here: its account's and the server's
pub fn qid(account: &str, remote: &str) -> String {
    format!("{account}|{remote}")
}

/// (the account, the server's id) of a calendar's id here
pub fn split_qid(id: &str) -> (&str, &str) {
    id.split_once('|').unwrap_or(("", id))
}

/// a calendar list entry
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Calendar {
    pub id: String,
    #[serde(default)]
    pub summary: String,
    /// the user's own name for it
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary_override: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_color: Option<String>,
    /// owner, writer, reader or freeBusyReader
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary: Option<bool>,
}

impl Calendar {
    pub fn name(&self) -> &str {
        self.summary_override.as_deref().filter(|s| !s.is_empty()).unwrap_or(&self.summary)
    }

    pub fn writable(&self) -> bool {
        matches!(self.access_role.as_deref(), Some("owner" | "writer"))
    }

    /// its colour, 0-1 RGB (Google's blue without one)
    pub fn rgb(&self) -> (f64, f64, f64) {
        self.background_color.as_deref().and_then(parse_hex).unwrap_or((0.26, 0.52, 0.96))
    }
}

pub fn parse_hex(s: &str) -> Option<(f64, f64, f64)> {
    let h = s.strip_prefix('#')?;
    if h.len() != 6 {
        return None;
    }
    let v = u32::from_str_radix(h, 16).ok()?;
    Some((((v >> 16) & 0xff) as f64 / 255.0, ((v >> 8) & 0xff) as f64 / 255.0, (v & 0xff) as f64 / 255.0))
}

/// an event's start or end: a date (all day; the end is exclusive) or a moment
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct When {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date_time: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_zone: Option<String>,
}

impl When {
    pub fn day(d: Date) -> When {
        When { date: Some(d.to_string()), ..Default::default() }
    }

    /// a moment, written with its offset, and the zone's name (Google needs it for repeating
    /// events)
    pub fn at(z: &Zoned) -> When {
        When {
            date_time: Some(z.timestamp().display_with_offset(z.offset()).to_string()),
            time_zone: z.time_zone().iana_name().map(str::to_string),
            ..Default::default()
        }
    }

    /// in `tz`: the moment (an all-day date's midnight) and whether it's a date
    pub fn resolve(&self, tz: &TimeZone) -> Option<(Zoned, bool)> {
        if let Some(dt) = &self.date_time {
            let ts: jiff::Timestamp = dt.parse().ok()?;
            return Some((ts.to_zoned(tz.clone()), false));
        }
        let d: Date = self.date.as_deref()?.parse().ok()?;
        Some((d.to_zoned(tz.clone()).ok()?, true))
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Event {
    #[serde(default)]
    pub id: String,
    /// confirmed, tentative or cancelled
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub start: When,
    #[serde(default)]
    pub end: When,
    /// an occurrence of a repeating event: the series' id
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recurring_event_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recurrence: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub html_link: Option<String>,
}

/// an event placed in the phone's time zone
#[derive(Clone, Debug)]
pub struct Span {
    pub start: Zoned,
    pub end: Zoned,
    pub all_day: bool,
}

impl Span {
    /// the days it covers, the first and the last (an end at midnight belongs to the day before)
    pub fn days(&self) -> (Date, Date) {
        let first = self.start.date();
        let mut last = self.end.date();
        if last > first && (self.all_day || self.end.time() == Time::midnight()) {
            last = last.yesterday().unwrap_or(last);
        }
        (first, last.max(first))
    }

    pub fn on(&self, d: Date) -> bool {
        let (a, b) = self.days();
        a <= d && d <= b
    }

    /// "All day", "09:00 – 10:30", or for a day in the middle of a longer event, its part
    pub fn label(&self, d: Date) -> String {
        if self.all_day {
            return "All day".into();
        }
        let (a, b) = self.days();
        let hm = |z: &Zoned| z.strftime("%H:%M").to_string();
        match (a == d, b == d) {
            (true, true) if self.start == self.end => hm(&self.start),
            (true, true) => format!("{} \u{2013} {}", hm(&self.start), hm(&self.end)),
            (true, false) => format!("From {}", hm(&self.start)),
            (false, true) => format!("Until {}", hm(&self.end)),
            (false, false) => "All day".into(),
        }
    }
}

impl Event {
    pub fn title(&self) -> &str {
        self.summary.as_deref().filter(|s| !s.trim().is_empty()).unwrap_or("(No title)")
    }

    pub fn cancelled(&self) -> bool {
        self.status.as_deref() == Some("cancelled")
    }

    pub fn span(&self, tz: &TimeZone) -> Option<Span> {
        let (start, all_day) = self.start.resolve(tz)?;
        let end = match self.end.resolve(tz) {
            Some((e, _)) if e >= start => e,
            _ if all_day => start.checked_add(1.day()).ok()?,
            _ => start.clone(),
        };
        Some(Span { start, end, all_day })
    }

    /// part of a repeating series (an occurrence, or the series itself)
    pub fn repeats(&self) -> bool {
        self.recurring_event_id.is_some() || self.recurrence.as_ref().is_some_and(|r| !r.is_empty())
    }
}

/// a month's grid: the Monday on or before the 1st, 6 weeks
pub fn grid_start(month: Date) -> Date {
    let first = month.first_of_month();
    let back = first.weekday().to_monday_zero_offset() as i64;
    first.checked_sub(back.days()).unwrap_or(first)
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::date;

    fn tz() -> TimeZone {
        TimeZone::get("America/Los_Angeles").unwrap()
    }

    fn ev(start: When, end: When) -> Event {
        Event { id: "x".into(), start, end, ..Default::default() }
    }

    #[test]
    fn timed_event_in_local_zone() {
        // 17:00 UTC is 09:00 in Los Angeles in November (PST)
        let e = ev(
            When { date_time: Some("2026-11-12T17:00:00Z".into()), ..Default::default() },
            When { date_time: Some("2026-11-12T18:30:00Z".into()), ..Default::default() },
        );
        let s = e.span(&tz()).unwrap();
        assert!(!s.all_day);
        assert_eq!(s.days(), (date(2026, 11, 12), date(2026, 11, 12)));
        assert_eq!(s.label(date(2026, 11, 12)), "09:00 \u{2013} 10:30");
    }

    #[test]
    fn all_day_end_is_exclusive() {
        let e = ev(When::day(date(2026, 11, 12)), When::day(date(2026, 11, 14)));
        let s = e.span(&tz()).unwrap();
        assert!(s.all_day);
        assert_eq!(s.days(), (date(2026, 11, 12), date(2026, 11, 13)));
        assert!(s.on(date(2026, 11, 13)) && !s.on(date(2026, 11, 14)));
    }

    #[test]
    fn overnight_and_midnight_ends() {
        let e = ev(
            When { date_time: Some("2026-11-12T22:00:00-08:00".into()), ..Default::default() },
            When { date_time: Some("2026-11-13T02:00:00-08:00".into()), ..Default::default() },
        );
        let s = e.span(&tz()).unwrap();
        assert_eq!(s.label(date(2026, 11, 12)), "From 22:00");
        assert_eq!(s.label(date(2026, 11, 13)), "Until 02:00");
        let e = ev(
            When { date_time: Some("2026-11-12T22:00:00-08:00".into()), ..Default::default() },
            When { date_time: Some("2026-11-13T00:00:00-08:00".into()), ..Default::default() },
        );
        assert_eq!(e.span(&tz()).unwrap().days(), (date(2026, 11, 12), date(2026, 11, 12)));
    }

    #[test]
    fn when_at_round_trips() {
        let z = date(2026, 7, 1).at(9, 30, 0, 0).to_zoned(tz()).unwrap();
        let w = When::at(&z);
        assert_eq!(w.date_time.as_deref(), Some("2026-07-01T09:30:00-07:00"));
        assert_eq!(w.time_zone.as_deref(), Some("America/Los_Angeles"));
        assert_eq!(w.resolve(&tz()).unwrap().0, z);
    }

    #[test]
    fn month_grid_starts_monday() {
        // 1 November 2026 is a Sunday
        assert_eq!(grid_start(date(2026, 11, 20)), date(2026, 10, 26));
        // 1 June 2026 is a Monday
        assert_eq!(grid_start(date(2026, 6, 3)), date(2026, 6, 1));
    }

    #[test]
    fn google_json() {
        let e: Event = serde_json::from_str(
            r#"{"kind":"calendar#event","id":"abc_20261112T170000Z","status":"confirmed","summary":"Standup",
                "start":{"dateTime":"2026-11-12T09:00:00-08:00","timeZone":"America/Los_Angeles"},
                "end":{"dateTime":"2026-11-12T09:15:00-08:00","timeZone":"America/Los_Angeles"},
                "recurringEventId":"abc","originalStartTime":{"dateTime":"2026-11-12T09:00:00-08:00"}}"#,
        )
        .unwrap();
        assert!(e.repeats());
        assert_eq!(e.title(), "Standup");
        let c: Calendar = serde_json::from_str(r##"{"id":"me@example.com","summary":"Me","backgroundColor":"#9fe1e7","accessRole":"owner","primary":true}"##).unwrap();
        assert!(c.writable());
        assert!((c.rgb().0 - 0x9f as f64 / 255.0).abs() < 1e-9);
    }
}
