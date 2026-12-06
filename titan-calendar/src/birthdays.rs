//! Birthdays: a calendar of its own, read-only, made from the contacts (titan-contacts' store,
//! the phone app's): each contact's birthday, and anniversary, as an all-day event every year
//! in the window Calendar keeps (a year back, two ahead). Made again whenever the contacts
//! change; nothing is sent anywhere. A 29 February falls on the 28th in other years.

use crate::model::{Calendar, Event, When, qid};
use crate::store::Store;
use jiff::civil::Date;
use std::time::SystemTime;
use titan_contacts::store::Book;

/// the calendars' "account" here
pub const ACCOUNT: &str = "birthdays";

/// the calendar and its events, from these contacts' dates
pub fn make(book: &Book, from: Date, to: Date) -> (Vec<Calendar>, Vec<(String, Vec<Event>)>) {
    let id = qid(ACCOUNT, "birthdays");
    let mut events = Vec::new();
    for c in book.contacts() {
        for (what, d) in [("birthday", c.card.bday()), ("anniversary", c.card.anniversary())] {
            let Some(d) = d else { continue };
            for year in from.year()..=to.year() {
                let day = Date::new(year, d.month as i8, d.day as i8).or_else(|_| Date::new(year, d.month as i8, 28));
                let Ok(day) = day else { continue };
                if day < from || day > to {
                    continue;
                }
                let age = d.year.map(|y| year as i32 - y).filter(|a| *a > 0);
                let summary = match (what, age) {
                    ("birthday", Some(a)) => format!("{}'s birthday ({a})", c.name),
                    ("birthday", None) => format!("{}'s birthday", c.name),
                    (_, Some(a)) => format!("{}'s anniversary ({a} years)", c.name),
                    (_, None) => format!("{}'s anniversary", c.name),
                };
                let end = day.tomorrow().unwrap_or(day);
                events.push(Event {
                    id: format!("{what}-{}-{year}", c.id),
                    summary: Some(summary),
                    start: When::day(day),
                    end: When::day(end),
                    ..Default::default()
                });
            }
        }
    }
    if events.is_empty() {
        return (vec![], vec![]);
    }
    let cal = Calendar { id: id.clone(), summary: "Birthdays".into(), background_color: Some("#F2A65A".into()), access_role: Some("reader".into()), ..Default::default() };
    (vec![cal], vec![(id, events)])
}

/// the store's Birthdays made again if the contacts changed since `stamp` (or `force`); whether
/// they were
pub fn apply(st: &mut Store, from: Date, to: Date, stamp: &mut Option<SystemTime>, force: bool) -> bool {
    let dir = titan_contacts::store::data_dir();
    let now = Book::stamp(&dir);
    if !force && now == *stamp {
        return false;
    }
    *stamp = now;
    let (cals, events) = make(&Book::load(&dir), from, to);
    // not a sync: the last sync's time stays
    let synced = st.synced_at;
    st.fetched(ACCOUNT, cals, events, 0);
    st.synced_at = synced;
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use titan_contacts::vcard::Edit;

    #[test]
    fn yearly_events() {
        let mut b = Book::default();
        b.import("", "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:a\r\nFN:Ann Lee\r\nBDAY:1990-05-17\r\nEND:VCARD\r\nBEGIN:VCARD\r\nVERSION:3.0\r\nUID:b\r\nFN:Bo\r\nBDAY;X-APPLE-OMIT-YEAR=1604:1604-02-29\r\nitem1.X-ABDATE:2010-06-12\r\nitem1.X-ABLabel:_$!<Anniversary>!$_\r\nEND:VCARD\r\nBEGIN:VCARD\r\nVERSION:3.0\r\nUID:c\r\nFN:No Dates\r\nEND:VCARD\r\n");
        let (from, to) = (Date::new(2025, 11, 1).unwrap(), Date::new(2028, 10, 31).unwrap());
        let (cals, ev) = make(&b, from, to);
        assert_eq!(cals.len(), 1);
        assert!(!cals[0].writable());
        let ev = &ev[0].1;
        let ann: Vec<&Event> = ev.iter().filter(|e| e.id.starts_with("birthday-a-")).collect();
        assert_eq!(ann.len(), 3); // 2026, 2027, 2028
        assert_eq!(ann[0].summary.as_deref(), Some("Ann Lee's birthday (36)"));
        assert_eq!(ann[0].start.date.as_deref(), Some("2026-05-17"));
        assert_eq!(ann[0].end.date.as_deref(), Some("2026-05-18"));
        let bo: Vec<String> = ev.iter().filter(|e| e.id.starts_with("birthday-b-")).map(|e| e.start.date.clone().unwrap()).collect();
        assert_eq!(bo, ["2026-02-28", "2027-02-28", "2028-02-29"]);
        assert!(ev.iter().any(|e| e.summary.as_deref() == Some("Bo's anniversary (16 years)")));
        // no dates: no calendar
        let mut empty = Book::default();
        empty.add("", &Edit { given: "X".into(), ..Default::default() });
        assert!(make(&empty, from, to).0.is_empty());
    }
}
