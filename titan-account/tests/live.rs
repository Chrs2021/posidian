//! Against a real CalDAV server: the local Radicale (out/.mail-server.sh, http://127.0.0.1:5232,
//! test user alice). Runs only with TITAN_MAIL_LIVE=1: discovery, the calendars and what they
//! hold, events in a window (expanded by the server, or by ical.rs where it doesn't), notes,
//! and an event written, changed (If-Match) and deleted.

use titan_account::{dav, ical};

fn live() -> bool {
    std::env::var("TITAN_MAIL_LIVE").is_ok_and(|v| v == "1")
}

#[test]
fn caldav() {
    if !live() {
        return;
    }
    let c = dav::Client::new("alice@localhost", "alice-test-pw");
    assert!(matches!(dav::Client::new("alice@localhost", "wrong").home("http://127.0.0.1:5232/"), Err(dav::Error::Auth(_))));
    let home = c.home("http://127.0.0.1:5232/").unwrap();
    assert!(dav::same(&home, "http://127.0.0.1:5232/alice@localhost/"), "{home}");
    let mut cals = c.calendars(&home).unwrap();
    cals.sort_by(|a, b| a.name.cmp(&b.name));
    let names: Vec<&str> = cals.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["Notes", "Personal", "Work"]);
    let notes = &cals[0];
    assert!(notes.has("VJOURNAL") && !notes.has("VEVENT"));
    assert_eq!(cals[2].color.as_deref(), Some("#FFAD46"));
    assert!(cals.iter().all(|c| c.writable && c.ctag.is_some()));
    let work = cals[2].clone();
    let now = jiff::Timestamp::now();
    let from = now.checked_sub(jiff::SignedDuration::from_hours(24 * 30)).unwrap();
    let to = now.checked_add(jiff::SignedDuration::from_hours(24 * 30)).unwrap();
    let f = |t: jiff::Timestamp| t.strftime("%Y%m%dT%H%M%SZ").to_string();
    let ex = c.events(&work.url, &f(from), &f(to), true).unwrap();
    let plain = c.events(&work.url, &f(from), &f(to), false).unwrap();
    // Radicale expands, but every occurrence keeps the series' first start (so apps expand)
    assert!(ex.iter().any(|o| o.data.contains("RECURRENCE-ID") && !o.data.contains("RRULE")));
    // the standup series as stored: its rule, the exception and the moved one
    let standup = plain.iter().find(|o| o.data.contains("UID:standup@test")).unwrap();
    let cal = ical::parse(&standup.data).unwrap();
    assert_eq!(cal.subs_named("VEVENT").count(), 2);
    // journals
    let js = c.journals(&notes.url).unwrap();
    assert_eq!(js.len(), 1);
    let j = ical::parse(&js[0].data).unwrap();
    assert_eq!(j.subs[0].text("DESCRIPTION").unwrap(), "Milk\nBread");
    // write, change, delete
    let uid = ical::new_uid();
    let url = format!("{}{}.ics", work.url, uid.replace('@', "-"));
    let mut ev = ical::Comp::new("VEVENT");
    ev.props.push(ical::Prop::new("UID", &uid));
    ev.props.push(ical::stamp());
    ev.set_text("SUMMARY", "Live test, with a comma");
    ev.props.push(ical::Dt::Utc(now).to_prop("DTSTART"));
    let e1 = c.put(&url, &ical::write(&ical::calendar(vec![ev.clone()])), None).unwrap();
    // a second "new" one at the same place is refused
    assert!(matches!(c.put(&url, &ical::write(&ical::calendar(vec![ev.clone()])), None), Err(dav::Error::Http(412, _))));
    let got = c.get(&url).unwrap();
    assert_eq!(ical::parse(&got.data).unwrap().subs[0].text("SUMMARY").unwrap(), "Live test, with a comma");
    let etag = if e1.is_empty() { got.etag.clone() } else { e1 };
    ev.set_text("SUMMARY", "Changed");
    let e2 = c.put(&url, &ical::write(&ical::calendar(vec![ev.clone()])), Some(&etag)).unwrap();
    // a stale ETag is refused
    assert!(matches!(c.put(&url, &ical::write(&ical::calendar(vec![ev])), Some(&etag)), Err(dav::Error::Http(412, _))));
    let e2 = if e2.is_empty() { c.get(&url).unwrap().etag } else { e2 };
    c.delete(&url, &e2).unwrap();
    assert!(matches!(c.get(&url), Err(dav::Error::Http(404, _))));
}
