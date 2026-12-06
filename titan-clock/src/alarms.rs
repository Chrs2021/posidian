//! The alarms: what they are, their file, and when each rings next.
//!
//! ALARMS (`/var/lib/titan-clock/alarms.json`) is written by the app, and by titan-alarmd when
//! a one-time alarm has rung (it turns itself off). Both write it whole (a rename), and both
//! follow it: the app with a file monitor, the daemon with inotify. STATE holds the daemon's
//! own: a snoozed alarm's new time, so a restart doesn't lose it.
//!
//! Times are wall-clock in the phone's time zone (jiff, the system tzdb): an alarm set for
//! 7:00 rings at 7:00 wherever the phone is, across DST changes. A time that doesn't exist
//! that day (the spring-forward gap) rings as the clock reads it shifted by the gap (2:30 at
//! 3:30), and one that happens twice (fall back) rings the first time: jiff's "compatible".

use jiff::{Span, Timestamp, Zoned, civil::Date, tz::TimeZone};
use serde::{Deserialize, Serialize};
use std::path::Path;

pub const DIR: &str = "/var/lib/titan-clock";
pub const ALARMS: &str = "/var/lib/titan-clock/alarms.json";
pub const STATE: &str = "/var/lib/titan-clock/state.json";
/// while an alarm rings: key=value lines for the lock screen (titan-shell, alarm.rs)
pub const RINGING: &str = "/run/titan-alarm";
/// titan-alarmd's commands: `snooze`, `stop`, a line each
pub const CTL: &str = "/run/titan-alarm.sock";
pub const SNOOZE_MIN: u32 = 9;

fn default_true() -> bool {
    true
}

fn default_snooze() -> u32 {
    SNOOZE_MIN
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Alarm {
    pub id: u64,
    pub hour: u8,
    pub minute: u8,
    /// the days it repeats, 1 Monday .. 7 Sunday; none: once, then it turns itself off
    #[serde(default)]
    pub days: Vec<u8>,
    #[serde(default)]
    pub label: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// minutes a snooze lasts; 0: no snooze
    #[serde(default = "default_snooze")]
    pub snooze: u32,
}

impl Alarm {
    pub fn new(id: u64, hour: u8, minute: u8) -> Alarm {
        Alarm { id, hour, minute, days: Vec::new(), label: String::new(), enabled: true, snooze: SNOOZE_MIN }
    }

    pub fn time_text(&self) -> String {
        format!("{}:{:02}", self.hour, self.minute)
    }

    pub fn title(&self) -> String {
        if self.label.trim().is_empty() { "Alarm".into() } else { self.label.trim().to_string() }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Snoozed {
    pub id: u64,
    /// Unix time, s
    pub at: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    #[serde(default)]
    pub snoozed: Option<Snoozed>,
}

#[derive(Serialize, Deserialize, Default)]
struct File {
    #[serde(default)]
    alarms: Vec<Alarm>,
}

pub fn load(path: &Path) -> Vec<Alarm> {
    std::fs::read_to_string(path).ok().and_then(|s| serde_json::from_str::<File>(&s).ok()).map(|f| f.alarms).unwrap_or_default()
}

/// write a file whole: a temporary next to it, then a rename
pub fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = path.with_extension("part");
    std::fs::write(&tmp, data)?;
    std::fs::rename(&tmp, path)
}

pub fn save(path: &Path, alarms: &[Alarm]) -> std::io::Result<()> {
    let f = File { alarms: alarms.to_vec() };
    write_atomic(path, serde_json::to_string_pretty(&f).unwrap_or_default().as_bytes())
}

pub fn load_state(path: &Path) -> State {
    std::fs::read_to_string(path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

pub fn save_state(path: &Path, st: &State) -> std::io::Result<()> {
    write_atomic(path, serde_json::to_string(st).unwrap_or_default().as_bytes())
}

/// a free id
pub fn new_id(alarms: &[Alarm]) -> u64 {
    alarms.iter().map(|a| a.id).max().unwrap_or(0) + 1
}

/// the wall-clock time on a day in a zone (shifted by the gap if it's skipped)
fn at(date: Date, hour: u8, minute: u8, tz: &TimeZone) -> Option<Zoned> {
    date.at(hour as i8, minute as i8, 0, 0).to_zoned(tz.clone()).ok()
}

/// when an alarm rings next, strictly after `now`; None if it's off
pub fn next_fire(a: &Alarm, now: &Zoned) -> Option<Zoned> {
    if !a.enabled || a.hour > 23 || a.minute > 59 {
        return None;
    }
    let tz = now.time_zone();
    let mut date = now.date();
    for _ in 0..8 {
        let wd = date.weekday().to_monday_one_offset() as u8;
        if (a.days.is_empty() || a.days.contains(&wd))
            && let Some(z) = at(date, a.hour, a.minute, tz)
            && z.timestamp() > now.timestamp()
        {
            return Some(z);
        }
        date = date.checked_add(Span::new().days(1)).ok()?;
    }
    None
}

/// the alarm that rings first after `now`, and when (a snooze counts, as its alarm)
pub fn next_of(alarms: &[Alarm], snoozed: Option<&Snoozed>, now: &Zoned) -> Option<(Alarm, Zoned)> {
    let mut best: Option<(Alarm, Zoned)> = None;
    let mut consider = |a: &Alarm, z: Zoned| {
        if best.as_ref().is_none_or(|(_, b)| z.timestamp() < b.timestamp()) {
            best = Some((a.clone(), z));
        }
    };
    for a in alarms {
        if let Some(z) = next_fire(a, now) {
            consider(a, z);
        }
    }
    if let Some(s) = snoozed
        && let Some(a) = alarms.iter().find(|a| a.id == s.id)
        && let Ok(ts) = Timestamp::from_second(s.at)
    {
        consider(a, ts.to_zoned(now.time_zone().clone()));
    }
    best
}

/// "Every day", "Weekdays", "Weekends", "Mon, Wed, Fri", "Once"
pub fn days_text(days: &[u8]) -> String {
    let mut d: Vec<u8> = days.iter().copied().filter(|d| (1..=7).contains(d)).collect();
    d.sort();
    d.dedup();
    match d.as_slice() {
        [] => "Once".into(),
        [1, 2, 3, 4, 5, 6, 7] => "Every day".into(),
        [1, 2, 3, 4, 5] => "Weekdays".into(),
        [6, 7] => "Weekends".into(),
        _ => d.iter().map(|x| DAY_SHORT[*x as usize - 1]).collect::<Vec<_>>().join(", "),
    }
}

pub const DAY_SHORT: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
pub const DAY_LETTER: [&str; 7] = ["M", "T", "W", "T", "F", "S", "S"];

/// "in 7 h 12 min", "in 3 min", "in less than a minute"
pub fn until_text(secs: i64) -> String {
    let m = (secs + 59) / 60;
    if secs < 60 {
        "in less than a minute".into()
    } else if m < 60 {
        format!("in {m} min")
    } else if m < 24 * 60 {
        let (h, mm) = (m / 60, m % 60);
        if mm == 0 { format!("in {h} h") } else { format!("in {h} h {mm} min") }
    } else {
        let (d, h) = (m / (24 * 60), (m % (24 * 60)) / 60);
        if h == 0 { format!("in {d} d") } else { format!("in {d} d {h} h") }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zoned(s: &str) -> Zoned {
        s.parse().unwrap()
    }

    #[test]
    fn next_today_or_tomorrow() {
        let now = zoned("2026-11-16T06:30:00-05:00[America/New_York]"); // a Monday
        let a = Alarm::new(1, 7, 0);
        assert_eq!(next_fire(&a, &now).unwrap().to_string(), "2026-11-16T07:00:00-05:00[America/New_York]");
        let b = Alarm::new(2, 6, 0);
        assert_eq!(next_fire(&b, &now).unwrap().to_string(), "2026-11-17T06:00:00-05:00[America/New_York]");
        // exactly now: the next one
        let c = Alarm::new(3, 6, 30);
        assert_eq!(next_fire(&c, &now).unwrap().date().to_string(), "2026-11-17");
    }

    #[test]
    fn repeating_days() {
        let now = zoned("2026-11-20T08:00:00-05:00[America/New_York]"); // a Friday, after 7:00
        let mut a = Alarm::new(1, 7, 0);
        a.days = vec![1, 2, 3, 4, 5];
        assert_eq!(next_fire(&a, &now).unwrap().date().to_string(), "2026-11-23"); // Monday
        a.days = vec![6];
        assert_eq!(next_fire(&a, &now).unwrap().date().to_string(), "2026-11-21");
        a.enabled = false;
        assert!(next_fire(&a, &now).is_none());
    }

    #[test]
    fn dst_gap_and_overlap() {
        // 2027-03-14: 2:00-3:00 doesn't exist in New York; a 2:30 alarm rings at 3:30 EDT
        let now = zoned("2027-03-14T01:00:00-05:00[America/New_York]");
        let a = Alarm::new(1, 2, 30);
        let z = next_fire(&a, &now).unwrap();
        assert_eq!(z.timestamp().as_second() - now.timestamp().as_second(), 90 * 60);
        // 2026-11-01: 1:30 happens twice; the first one
        let now = zoned("2026-11-01T00:00:00-04:00[America/New_York]");
        let b = Alarm::new(2, 1, 30);
        assert_eq!(next_fire(&b, &now).unwrap().offset().seconds(), -4 * 3600);
    }

    #[test]
    fn soonest_and_snooze() {
        let now = zoned("2026-11-16T06:30:00-05:00[America/New_York]");
        let alarms = vec![Alarm::new(1, 7, 0), Alarm::new(2, 6, 45)];
        let (a, _) = next_of(&alarms, None, &now).unwrap();
        assert_eq!(a.id, 2);
        let s = Snoozed { id: 1, at: now.timestamp().as_second() + 5 * 60 };
        let (a, z) = next_of(&alarms, Some(&s), &now).unwrap();
        assert_eq!((a.id, z.timestamp().as_second()), (1, s.at));
    }

    #[test]
    fn texts() {
        assert_eq!(days_text(&[]), "Once");
        assert_eq!(days_text(&[5, 4, 3, 2, 1]), "Weekdays");
        assert_eq!(days_text(&[1, 2, 3, 4, 5, 6, 7]), "Every day");
        assert_eq!(days_text(&[7, 6]), "Weekends");
        assert_eq!(days_text(&[1, 3]), "Mon, Wed");
        assert_eq!(until_text(30), "in less than a minute");
        assert_eq!(until_text(3 * 60), "in 3 min");
        assert_eq!(until_text(7 * 3600 + 12 * 60), "in 7 h 12 min");
        assert_eq!(until_text(2 * 86400 + 3600), "in 2 d 1 h");
    }

    #[test]
    fn file_round_trip() {
        let p = std::env::temp_dir().join(format!("titan-clock-test-{}.json", std::process::id()));
        let mut a = Alarm::new(1, 7, 5);
        a.days = vec![1, 2];
        a.label = "Work".into();
        save(&p, &[a.clone()]).unwrap();
        assert_eq!(load(&p), vec![a]);
        // older or hand-written files: defaults fill in
        std::fs::write(&p, r#"{"alarms":[{"id":4,"hour":6,"minute":0}]}"#).unwrap();
        let l = load(&p);
        assert!(l[0].enabled && l[0].days.is_empty() && l[0].snooze == SNOOZE_MIN);
        std::fs::remove_file(&p).unwrap();
    }
}
