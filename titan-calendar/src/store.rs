//! The phone's copy of the calendars: what the last sync fetched from each account (Google's,
//! CalDAV's), with the changes made here since applied on top, and those changes queued (sent
//! in order, each account's, at the next sync, so the app works offline). A calendar's id is
//! its account's and the server's ("ACCOUNT|ID": model::qid). One JSON file, written whole (a
//! temporary file renamed over it).

use crate::model::{Calendar, Event, Span, qid, split_qid};
use jiff::{civil::Date, tz::TimeZone};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::{Path, PathBuf},
};

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| "/root".into())
}

/// store.json: TITAN_CALENDAR_DIR, else $XDG_DATA_HOME/titan-calendar, else
/// ~/.local/share/titan-calendar
pub fn data_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("TITAN_CALENDAR_DIR") {
        return d.into();
    }
    std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".local/share")).join("titan-calendar")
}

/// a file only its owner reads (the token, the calendars), written whole
pub fn write_private(path: &Path, data: &[u8]) -> io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = path.with_extension("tmp");
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)
}

/// a change for Google: Calendar API v3's events.insert, events.patch (the body's fields
/// replace the event's; null removes one) and events.delete
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum Op {
    /// id: the event's id here until Google gives it one
    Insert { cal: String, id: String, body: Value },
    Patch { cal: String, id: String, body: Value },
    Delete { cal: String, id: String },
}

impl Op {
    pub fn cal(&self) -> &str {
        match self {
            Op::Insert { cal, .. } | Op::Patch { cal, .. } | Op::Delete { cal, .. } => cal,
        }
    }

    pub fn id(&self) -> &str {
        match self {
            Op::Insert { id, .. } | Op::Patch { id, .. } | Op::Delete { id, .. } => id,
        }
    }
}

/// an id made here (not yet Google's)
pub fn is_local(id: &str) -> bool {
    id.starts_with("local-")
}

/// RFC 7386 JSON merge patch, Google's patch semantics: objects merge, null removes, the rest
/// replaces
pub fn merge(into: &mut Value, patch: &Value) {
    match (into, patch) {
        (Value::Object(a), Value::Object(b)) => {
            for (k, v) in b {
                if v.is_null() {
                    a.remove(k);
                } else {
                    merge(a.entry(k.clone()).or_insert(Value::Null), v);
                }
            }
        }
        (a, b) => *a = b.clone(),
    }
}

fn apply(events: &mut BTreeMap<String, Vec<Event>>, op: &Op) {
    let list = events.entry(op.cal().to_string()).or_default();
    match op {
        Op::Insert { id, body, .. } => {
            let mut e: Event = serde_json::from_value(body.clone()).unwrap_or_default();
            e.id = id.clone();
            list.retain(|x| x.id != *id);
            list.push(e);
        }
        Op::Patch { id, body, .. } => {
            if let Some(e) = list.iter_mut().find(|x| x.id == *id) {
                let mut v = serde_json::to_value(&*e).unwrap_or(Value::Null);
                merge(&mut v, body);
                if let Ok(mut n) = serde_json::from_value::<Event>(v) {
                    n.id = id.clone();
                    *e = n;
                }
            }
        }
        Op::Delete { id, .. } => list.retain(|x| x.id != *id),
    }
}

#[derive(Default, Serialize, Deserialize)]
pub struct Store {
    #[serde(default)]
    pub calendars: Vec<Calendar>,
    /// by calendar id
    #[serde(default)]
    pub events: BTreeMap<String, Vec<Event>>,
    /// calendars not shown here
    #[serde(default)]
    pub hidden: BTreeSet<String>,
    /// changes made here, not yet sent, oldest first
    #[serde(default)]
    pub pending: Vec<Op>,
    /// the last good sync (Unix seconds)
    #[serde(default)]
    pub synced_at: Option<i64>,
    #[serde(default)]
    pub next_local: u64,
    /// the first this many changes are being sent: a change made meanwhile doesn't fold into them
    #[serde(skip)]
    pub in_flight: usize,
    #[serde(skip)]
    path: Option<PathBuf>,
}

impl Store {
    pub fn path() -> PathBuf {
        data_dir().join("store.json")
    }

    pub fn load(path: &Path) -> Store {
        let mut s: Store = std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        s.path = Some(path.to_path_buf());
        s
    }

    pub fn save(&self) -> io::Result<()> {
        let Some(p) = &self.path else { return Ok(()) };
        write_private(p, &serde_json::to_vec(self).map_err(io::Error::other)?)
    }

    pub fn calendar(&self, id: &str) -> Option<&Calendar> {
        self.calendars.iter().find(|c| c.id == id)
    }

    pub fn event(&self, cal: &str, id: &str) -> Option<&Event> {
        self.events.get(cal)?.iter().find(|e| e.id == id)
    }

    pub fn new_local_id(&mut self) -> String {
        self.next_local += 1;
        format!("local-{}", self.next_local)
    }

    /// a change made here: applied to the copy now, queued for Google. A change to an event
    /// that was made here and not yet sent folds into its insert.
    pub fn queue(&mut self, op: Op) {
        if is_local(op.id()) && !matches!(op, Op::Insert { .. }) {
            let from = self.in_flight.min(self.pending.len());
            let at = self.pending[from..].iter().position(|p| matches!(p, Op::Insert { id, .. } if id == op.id())).map(|i| i + from);
            if let Some(i) = at {
                apply(&mut self.events, &op);
                match &op {
                    Op::Patch { body: patch, .. } => {
                        if let Op::Insert { body, .. } = &mut self.pending[i] {
                            merge(body, patch);
                        }
                    }
                    _ => {
                        self.pending.remove(i);
                    }
                }
                return;
            }
        }
        apply(&mut self.events, &op);
        self.pending.push(op);
    }

    /// a sync sent these changes (by their place in the queue; or the server refused them);
    /// events made here got the server's ids (`renamed`: calendar, ours, the server's), here and
    /// in the changes still waiting
    pub fn sent(&mut self, done: &[usize], renamed: &[(String, String, String)]) {
        let mut i = 0;
        self.pending.retain(|_| {
            let keep = !done.contains(&i);
            i += 1;
            keep
        });
        self.in_flight = 0;
        for (cal, from, to) in renamed {
            for e in self.events.get_mut(cal).into_iter().flatten() {
                if e.id == *from {
                    e.id = to.clone();
                }
            }
            for op in self.pending.iter_mut() {
                match op {
                    Op::Insert { cal: c, id, .. } | Op::Patch { cal: c, id, .. } | Op::Delete { cal: c, id } if c == cal && id == from => *id = to.clone(),
                    _ => {}
                }
            }
        }
    }

    /// a sync's fetch for one account: its calendars and their events are the server's now (a
    /// calendar not fetched keeps what it had), with the changes still waiting applied on top again
    pub fn fetched(&mut self, account: &str, calendars: Vec<Calendar>, events: Vec<(String, Vec<Event>)>, at: i64) {
        let mine = |id: &str| split_qid(id).0 == account;
        let ids: BTreeSet<String> = calendars.iter().map(|c| c.id.clone()).collect();
        self.events.retain(|k, _| !mine(k) || ids.contains(k));
        for (cal, list) in events {
            self.events.insert(cal, list.into_iter().filter(|e| !e.cancelled()).collect());
        }
        self.calendars.retain(|c| !mine(&c.id));
        self.calendars.extend(calendars);
        for op in self.pending.clone() {
            if mine(op.cal()) {
                apply(&mut self.events, &op);
            }
        }
        self.synced_at = Some(at);
    }

    /// only these accounts' calendars, events and changes are kept (an account removed, or its
    /// Calendar turned off, in the Accounts app); what was kept before accounts had ids (Calendar's
    /// own Google sign-in) becomes `old_google`'s, if there's one, or goes
    pub fn keep_accounts(&mut self, ids: &[String], old_google: Option<&str>) {
        let qualify = |id: &mut String| {
            if !id.contains('|')
                && let Some(g) = old_google
            {
                *id = qid(g, id);
            }
        };
        for c in self.calendars.iter_mut() {
            qualify(&mut c.id);
        }
        let events = std::mem::take(&mut self.events);
        for (mut k, v) in events {
            qualify(&mut k);
            self.events.insert(k, v);
        }
        for op in self.pending.iter_mut() {
            match op {
                Op::Insert { cal, .. } | Op::Patch { cal, .. } | Op::Delete { cal, .. } => qualify(cal),
            }
        }
        self.hidden = std::mem::take(&mut self.hidden).into_iter().map(|mut h| {
            qualify(&mut h);
            h
        }).collect();
        let keep = |id: &str| id.contains('|') && ids.iter().any(|a| a == split_qid(id).0);
        self.calendars.retain(|c| keep(&c.id));
        self.events.retain(|k, _| keep(k));
        self.pending.retain(|o| keep(o.cal()));
    }

    fn shown(&self) -> impl Iterator<Item = (&Calendar, &Event)> {
        self.calendars
            .iter()
            .filter(|c| !self.hidden.contains(&c.id))
            .flat_map(move |c| self.events.get(&c.id).into_iter().flatten().map(move |e| (c, e)))
            .filter(|(_, e)| !e.cancelled())
    }

    /// a day's events from the calendars shown, all-day ones first, then by start
    pub fn day(&self, d: Date, tz: &TimeZone) -> Vec<(&Calendar, &Event, Span)> {
        let mut v: Vec<_> = self.shown().filter_map(|(c, e)| e.span(tz).filter(|s| s.on(d)).map(|s| (c, e, s))).collect();
        v.sort_by(|a, b| (!a.2.all_day, &a.2.start, a.1.title()).cmp(&(!b.2.all_day, &b.2.start, b.1.title())));
        v
    }

    /// for the month grid: each day from..=to with events, their calendars' colours (one an event)
    pub fn colours(&self, from: Date, to: Date, tz: &TimeZone) -> BTreeMap<Date, Vec<(f64, f64, f64)>> {
        let mut m: BTreeMap<Date, Vec<(Zoned, (f64, f64, f64))>> = BTreeMap::new();
        for (c, e) in self.shown() {
            let Some(s) = e.span(tz) else { continue };
            let (a, b) = s.days();
            let (mut d, b) = (a.max(from), b.min(to));
            while d <= b {
                m.entry(d).or_default().push((s.start.clone(), c.rgb()));
                let Ok(n) = d.tomorrow() else { break };
                d = n;
            }
        }
        m.into_iter()
            .map(|(d, mut v)| {
                v.sort_by(|a, b| a.0.cmp(&b.0));
                (d, v.into_iter().map(|x| x.1).collect())
            })
            .collect()
    }
}

use jiff::Zoned;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::When;
    use jiff::civil::date;
    use serde_json::json;

    fn cal(id: &str) -> Calendar {
        Calendar { id: id.into(), summary: id.into(), access_role: Some("owner".into()), ..Default::default() }
    }

    fn day(id: &str, d: Date) -> Event {
        Event { id: id.into(), summary: Some(id.into()), start: When::day(d), end: When::day(d.tomorrow().unwrap()), ..Default::default() }
    }

    #[test]
    fn merge_patch() {
        let mut a = json!({"summary": "a", "start": {"date": "2026-11-12"}, "location": "x"});
        merge(&mut a, &json!({"summary": "b", "start": {"date": null, "dateTime": "2026-11-12T09:00:00Z"}, "location": null}));
        assert_eq!(a, json!({"summary": "b", "start": {"dateTime": "2026-11-12T09:00:00Z"}}));
    }

    #[test]
    fn local_changes_fold_into_the_insert() {
        let mut s = Store::default();
        s.calendars = vec![cal("c")];
        let id = s.new_local_id();
        s.queue(Op::Insert { cal: "c".into(), id: id.clone(), body: json!({"summary": "one", "start": {"date": "2026-11-12"}, "end": {"date": "2026-11-13"}}) });
        s.queue(Op::Patch { cal: "c".into(), id: id.clone(), body: json!({"summary": "two"}) });
        assert_eq!(s.pending.len(), 1);
        assert_eq!(s.event("c", &id).unwrap().title(), "two");
        match &s.pending[0] {
            Op::Insert { body, .. } => assert_eq!(body["summary"], "two"),
            _ => panic!(),
        }
        s.queue(Op::Delete { cal: "c".into(), id: id.clone() });
        assert!(s.pending.is_empty());
        assert!(s.event("c", &id).is_none());
    }

    #[test]
    fn sync_keeps_what_is_still_waiting() {
        let tz = TimeZone::UTC;
        let d = date(2026, 11, 12);
        let mut s = Store::default();
        s.calendars = vec![cal("c")];
        s.events.insert("c".into(), vec![day("a", d), day("b", d)]);
        s.queue(Op::Delete { cal: "c".into(), id: "a".into() }); // sent during the sync
        s.queue(Op::Patch { cal: "c".into(), id: "b".into(), body: json!({"summary": "B!"}) }); // not yet
        // Google: a is gone, b unchanged, c new; a cancelled occurrence is dropped
        let mut gone = day("z", d);
        gone.status = Some("cancelled".into());
        s.sent(&[0], &[]);
        s.fetched("", vec![cal("c")], vec![("c".into(), vec![day("b", d), day("c", d), gone])], 100);
        assert_eq!(s.pending.len(), 1);
        let titles: Vec<_> = s.day(d, &tz).iter().map(|x| x.1.title().to_string()).collect();
        assert_eq!(titles, ["B!", "c"]);
        s.hidden.insert("c".into());
        assert!(s.day(d, &tz).is_empty());
    }

    #[test]
    fn changes_during_a_sync_wait_for_the_new_id() {
        let mut s = Store::default();
        s.calendars = vec![cal("c")];
        let id = s.new_local_id();
        s.queue(Op::Insert { cal: "c".into(), id: id.clone(), body: json!({"summary": "one", "start": {"date": "2026-11-12"}, "end": {"date": "2026-11-13"}}) });
        s.in_flight = 1; // a sync took it
        s.queue(Op::Patch { cal: "c".into(), id: id.clone(), body: json!({"summary": "two"}) });
        assert_eq!(s.pending.len(), 2);
        s.sent(&[0], &[("c".into(), id.clone(), "g1".into())]);
        assert_eq!(s.pending, [Op::Patch { cal: "c".into(), id: "g1".into(), body: json!({"summary": "two"}) }]);
        assert_eq!(s.event("c", "g1").unwrap().title(), "two");
    }

    #[test]
    fn accounts_side_by_side() {
        let d = date(2026, 11, 12);
        let mut s = Store::default();
        // from before accounts: Calendar's own Google calendars, a change waiting, one hidden
        s.calendars = vec![cal("me@gmail.com"), cal("holidays")];
        s.events.insert("me@gmail.com".into(), vec![day("a", d)]);
        s.hidden.insert("holidays".into());
        s.queue(Op::Patch { cal: "me@gmail.com".into(), id: "a".into(), body: json!({"summary": "A!"}) });
        s.keep_accounts(&["g1".into(), "d1".into()], Some("g1"));
        assert_eq!(s.calendars.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["g1|me@gmail.com", "g1|holidays"]);
        assert!(s.hidden.contains("g1|holidays") && s.pending[0].cal() == "g1|me@gmail.com");
        // a CalDAV account's fetch leaves Google's alone
        s.fetched("d1", vec![cal("d1|https://dav/cal/")], vec![("d1|https://dav/cal/".into(), vec![day("x", d)])], 1);
        assert_eq!(s.calendars.len(), 3);
        assert_eq!(s.day(d, &TimeZone::UTC).len(), 2);
        // Google's fetch: the change still waiting goes back on top
        s.fetched("g1", vec![cal("g1|me@gmail.com")], vec![("g1|me@gmail.com".into(), vec![day("a", d)])], 2);
        assert_eq!(s.calendars.len(), 2);
        assert_eq!(s.event("g1|me@gmail.com", "a").unwrap().title(), "A!");
        // the CalDAV account removed
        s.keep_accounts(&["g1".into()], None);
        assert_eq!(s.calendars.len(), 1);
        assert!(s.events.keys().all(|k| k.starts_with("g1|")));
    }

    #[test]
    fn colours_cover_each_day() {
        let tz = TimeZone::UTC;
        let mut s = Store::default();
        s.calendars = vec![cal("c")];
        let mut e = day("long", date(2026, 11, 30));
        e.end = When::day(date(2026, 12, 3));
        s.events.insert("c".into(), vec![e]);
        let m = s.colours(date(2026, 11, 1), date(2026, 12, 1), &tz);
        assert_eq!(m.keys().copied().collect::<Vec<_>>(), [date(2026, 11, 30), date(2026, 12, 1)]);
    }
}
