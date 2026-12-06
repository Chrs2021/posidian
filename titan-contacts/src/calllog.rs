//! The call log: calls.json in the contacts' data directory, replaced whole under the same lock
//! as the contacts. titan-call-watch writes a call when it ends, from titan-ims's and
//! ModemManager's call events (so calls are logged whether or not the phone app is open); the
//! phone app reads it, marks missed calls seen and deletes. Numbers are kept as the network gave
//! them and matched to contacts when shown, so a contact added later names old calls too. Kept
//! to the newest MAX_CALLS. Never logged elsewhere, never published.
//!
//! settings.json beside it: the user's choice to copy calls to a calendar (opt-in, off by
//! default; Phone settings, Call settings), which titan-contacts-sync carries out.

use crate::store::{Lock, now, write_shared};
use serde::{Deserialize, Serialize};
use std::{io, path::Path};

pub const MAX_CALLS: usize = 2000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Dir {
    In,
    Out,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Call {
    /// unique: when it began and where it came from
    pub id: String,
    /// when it began ringing or was dialled (Unix seconds)
    pub start: i64,
    pub dir: Dir,
    /// as the network gave it (empty: withheld)
    #[serde(default)]
    pub number: String,
    /// picked up (by us, or by the other side for an outgoing call)
    #[serde(default)]
    pub answered: bool,
    /// an incoming call turned down here (the Decline button, the power key)
    #[serde(default)]
    pub declined: bool,
    /// seconds talking (from answer to hang-up)
    #[serde(default)]
    pub duration: u32,
    /// "volte" (titan-ims) or "cs" (ModemManager)
    #[serde(default)]
    pub via: String,
    /// a missed call looked at in Recents
    #[serde(default)]
    pub seen: bool,
    /// copied to the calendar (settings.json's opt-in)
    #[serde(default)]
    pub in_calendar: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Incoming,
    Outgoing,
    Missed,
    Declined,
    /// dialled, never picked up
    NoAnswer,
}

impl Call {
    pub fn kind(&self) -> Kind {
        match (self.dir, self.answered, self.declined) {
            (Dir::In, true, _) => Kind::Incoming,
            (Dir::In, false, true) => Kind::Declined,
            (Dir::In, false, false) => Kind::Missed,
            (Dir::Out, true, _) => Kind::Outgoing,
            (Dir::Out, false, _) => Kind::NoAnswer,
        }
    }

    pub fn kind_text(&self) -> &'static str {
        match self.kind() {
            Kind::Incoming => "Incoming",
            Kind::Outgoing => "Outgoing",
            Kind::Missed => "Missed",
            Kind::Declined => "Declined",
            Kind::NoAnswer => "No answer",
        }
    }
}

/// "4 min 05 s", "35 s"
pub fn duration_text(s: u32) -> String {
    match s {
        0 => String::new(),
        s if s < 60 => format!("{s} s"),
        s if s < 3600 => format!("{} min {:02} s", s / 60, s % 60),
        s => format!("{} h {:02} min", s / 3600, s / 60 % 60),
    }
}

fn path(dir: &Path) -> std::path::PathBuf {
    dir.join("calls.json")
}

/// newest first
pub fn load(dir: &Path) -> Vec<Call> {
    let mut v: Vec<Call> = std::fs::read(path(dir)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    v.sort_by(|a, b| b.start.cmp(&a.start).then(b.id.cmp(&a.id)));
    v
}

pub fn stamp(dir: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(path(dir)).and_then(|m| m.modified()).ok()
}

/// change the log under the lock
pub fn update<R>(dir: &Path, f: impl FnOnce(&mut Vec<Call>) -> R) -> io::Result<R> {
    let _l = Lock::take(dir, "lock")?;
    let mut v = load(dir);
    let r = f(&mut v);
    v.sort_by(|a, b| b.start.cmp(&a.start).then(b.id.cmp(&a.id)));
    v.truncate(MAX_CALLS);
    write_shared(&path(dir), &serde_json::to_vec(&v).map_err(io::Error::other)?)?;
    Ok(r)
}

/// a call that ended (the same id twice is one call: the newer wins)
pub fn record(dir: &Path, c: Call) -> io::Result<()> {
    update(dir, |v| {
        v.retain(|x| x.id != c.id);
        v.push(c);
    })
}

/// every missed call marked seen; whether any was new
pub fn mark_seen(dir: &Path) -> io::Result<bool> {
    if !load(dir).iter().any(|c| c.kind() == Kind::Missed && !c.seen) {
        return Ok(false);
    }
    update(dir, |v| {
        for c in v.iter_mut() {
            c.seen = true;
        }
        true
    })
}

pub fn unseen_missed(dir: &Path) -> usize {
    load(dir).iter().filter(|c| c.kind() == Kind::Missed && !c.seen).count()
}

pub fn delete(dir: &Path, ids: &[String]) -> io::Result<()> {
    update(dir, |v| v.retain(|c| !ids.contains(&c.id)))
}

pub fn clear(dir: &Path) -> io::Result<()> {
    update(dir, |v| v.clear())
}

/// a call under way, as titan-call-watch follows it
#[derive(Debug, Clone, PartialEq)]
pub struct Live {
    pub key: String,
    pub dir: Dir,
    pub number: String,
    pub start: i64,
    pub answered_at: Option<i64>,
    pub declined: bool,
    pub via: &'static str,
}

impl Live {
    pub fn new(key: &str, dir: Dir, number: &str, via: &'static str) -> Live {
        Live { key: key.into(), dir, number: number.into(), start: now(), answered_at: None, declined: false, via }
    }

    /// what's logged when it ends
    pub fn ended(&self, at: i64) -> Call {
        Call {
            id: format!("{}-{}", self.start, self.key),
            start: self.start,
            dir: self.dir,
            number: self.number.clone(),
            answered: self.answered_at.is_some(),
            declined: self.declined,
            duration: self.answered_at.map(|a| (at - a).max(0) as u32).unwrap_or(0),
            via: self.via.into(),
            seen: false,
            in_calendar: false,
        }
    }
}

/// the user's choice to keep calls in a calendar too
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CallsCalendar {
    /// the account (titan-account's id)
    pub account: String,
    /// the calendar: a CalDAV collection's URL, or a Google calendar's id
    pub calendar: String,
    /// its name, to show
    #[serde(default)]
    pub name: String,
    /// calls from this time on are copied (none from before the opt-in)
    pub since: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub calls_calendar: Option<CallsCalendar>,
}

impl Settings {
    pub fn load(dir: &Path) -> Settings {
        std::fs::read(dir.join("settings.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self, dir: &Path) -> io::Result<()> {
        let _l = Lock::take(dir, "lock")?;
        write_shared(&dir.join("settings.json"), &serde_json::to_vec_pretty(self).map_err(io::Error::other)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_kinds_and_seen() {
        let d = crate::store::tmpdir("calls");
        let mut live = Live::new("ims:3", Dir::In, "+15550100001", "volte");
        live.start = 1000;
        record(&d, live.ended(1030)).unwrap();
        live.start = 2000;
        live.answered_at = Some(2010);
        record(&d, live.ended(2135)).unwrap();
        let mut out = Live::new("mm:/x/1", Dir::Out, "611", "cs");
        out.start = 3000;
        record(&d, out.ended(3020)).unwrap();
        let v = load(&d);
        assert_eq!(v.iter().map(|c| c.kind()).collect::<Vec<_>>(), [Kind::NoAnswer, Kind::Incoming, Kind::Missed]);
        assert_eq!(v[1].duration, 125);
        assert_eq!(duration_text(125), "2 min 05 s");
        assert_eq!(unseen_missed(&d), 1);
        assert!(mark_seen(&d).unwrap());
        assert!(!mark_seen(&d).unwrap());
        assert_eq!(unseen_missed(&d), 0);
        delete(&d, &[v[0].id.clone()]).unwrap();
        assert_eq!(load(&d).len(), 2);
        // the same call recorded again replaces it
        live.declined = true;
        live.answered_at = None;
        record(&d, live.ended(2100)).unwrap();
        assert_eq!(load(&d).len(), 2);
        assert_eq!(load(&d)[0].kind(), Kind::Declined);
        update(&d, |v| {
            for i in 0..(MAX_CALLS + 5) {
                v.push(Call { id: format!("x{i}"), start: 5000 + i as i64, ..load(&d)[0].clone() });
            }
        })
        .unwrap();
        assert_eq!(load(&d).len(), MAX_CALLS);
        clear(&d).unwrap();
        assert!(load(&d).is_empty());
        let s = Settings { calls_calendar: Some(CallsCalendar { account: "a".into(), calendar: "u".into(), name: "C".into(), since: 1 }) };
        s.save(&d).unwrap();
        assert_eq!(Settings::load(&d), s);
        let _ = std::fs::remove_dir_all(&d);
    }
}
