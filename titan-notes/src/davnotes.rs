//! Notes as CalDAV journal entries (VJOURNAL, RFC 5545 3.6.3): one object a note, in the first
//! of the account's collections that takes journal entries (one called "Notes" is made if none
//! does). SUMMARY is the title, DESCRIPTION the rest; UID the note's id.

use crate::merge::{Backend, Fetched, Listed};
use crate::note::{title_of, Note, Remote};
use std::collections::HashMap;
use titan_account::{
    dav::{self, Calendar, Client, Object},
    ical::{self, Comp, Prop},
};

pub struct DavNotes {
    c: Client,
    /// the collection's URL
    pub cal: String,
    objs: HashMap<String, Object>,
}

fn takes_journals(c: &Calendar) -> bool {
    c.writable && c.components.iter().any(|x| x.eq_ignore_ascii_case("VJOURNAL"))
}

const MKCALENDAR: &str = r#"<?xml version="1.0" encoding="utf-8"?><c:mkcalendar xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:set><d:prop><d:displayname>Notes</d:displayname><c:supported-calendar-component-set><c:comp name="VJOURNAL"/></c:supported-calendar-component-set></d:prop></d:set></c:mkcalendar>"#;

impl DavNotes {
    /// find (or make) the account's journal collection
    pub fn open(url: &str, user: &str, pass: &str) -> Result<DavNotes, String> {
        let c = Client::new(user, pass);
        let home = c.home(url).map_err(|e| e.to_string())?;
        let cals = c.calendars(&home).map_err(|e| e.to_string())?;
        let cal = match cals.iter().find(|x| takes_journals(x)) {
            Some(x) => x.url.clone(),
            None => {
                let url = dav::join(&home, "titan-notes/");
                c.request("MKCALENDAR", &url, &[("Content-Type", "application/xml; charset=utf-8")], Some(MKCALENDAR))
                    .map_err(|e| format!("this server has no collection for notes (journal entries) and didn't let one be made: {e}"))?;
                url
            }
        };
        Ok(DavNotes { c, cal, objs: HashMap::new() })
    }
}

impl Backend for DavNotes {
    fn list(&mut self) -> Result<Vec<Listed>, String> {
        let objs = self.c.journals(&self.cal).map_err(|e| e.to_string())?;
        self.objs = objs.into_iter().map(|o| (o.url.clone(), o)).collect();
        Ok(self.objs.values().map(|o| Listed { key: o.url.clone(), version: o.etag.clone() }).collect())
    }

    fn fetch(&mut self, key: &str) -> Result<Fetched, String> {
        let data = match self.objs.get(key) {
            Some(o) if !o.data.is_empty() => o.data.clone(),
            _ => self.c.get(key).map_err(|e| e.to_string())?.data,
        };
        read(&data).ok_or_else(|| "not a journal entry".to_string())
    }

    fn push(&mut self, n: &Note, old: Option<&Remote>) -> Result<Remote, String> {
        let data = write(n);
        let url = match old {
            Some(o) => o.key.clone(),
            None => {
                let name: String = n.id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect();
                dav::join(&self.cal, &format!("{name}.ics"))
            }
        };
        let etag = old.map(|o| o.version.as_str()).filter(|v| !v.is_empty());
        let new = self.c.put(&url, &data, etag).map_err(|e| e.to_string())?;
        Ok(Remote { key: url, version: new })
    }

    fn remove(&mut self, old: &Remote) -> Result<(), String> {
        self.c.delete(&old.key, &old.version).map_err(|e| e.to_string())
    }
}

fn utc(ts: i64) -> String {
    jiff::Timestamp::from_second(ts).map(|t| t.strftime("%Y%m%dT%H%M%SZ").to_string()).unwrap_or_default()
}

fn when(c: &Comp, name: &str) -> Option<i64> {
    let p = c.prop(name)?;
    let dt = ical::Dt::from_prop(p)?;
    dt.zoned(&jiff::tz::TimeZone::UTC).map(|z| z.timestamp().as_second())
}

/// a note from a calendar object
pub fn read(text: &str) -> Option<Fetched> {
    let cal = ical::parse(text)?;
    let j = cal.subs_named("VJOURNAL").next()?;
    let id = j.text("UID")?;
    let summary = j.text("SUMMARY").unwrap_or_default();
    let desc = j.text("DESCRIPTION").unwrap_or_default().replace("\r\n", "\n");
    let text = match (summary.is_empty(), desc.is_empty()) {
        (true, _) => desc,
        (false, true) => summary,
        (false, false) => format!("{summary}\n{desc}"),
    };
    let modified = when(j, "LAST-MODIFIED").or_else(|| when(j, "DTSTAMP")).unwrap_or(0);
    let created = when(j, "CREATED").unwrap_or(modified);
    Some(Fetched { id, text, created, modified })
}

/// a note as a calendar object
pub fn write(n: &Note) -> String {
    let title = title_of(&n.text);
    // DESCRIPTION: everything after the title's line
    let mut lines = n.text.split('\n');
    for l in lines.by_ref() {
        if !l.trim().is_empty() {
            break;
        }
    }
    let rest: Vec<&str> = lines.collect();
    let mut j = Comp::new("VJOURNAL");
    j.props.push(Prop::new("UID", &n.id));
    j.props.push(ical::stamp());
    j.props.push(Prop::new("CREATED", &utc(n.created)));
    j.props.push(Prop::new("LAST-MODIFIED", &utc(n.modified)));
    j.set_text("SUMMARY", &title);
    j.set_text("DESCRIPTION", &rest.join("\n"));
    ical::write(&ical::calendar(vec![j]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let mut n = Note::new("Trip, packing\nsocks; shoes\n\npassport\\visa");
        n.created = 1_700_000_000;
        n.modified = 1_700_000_900;
        let f = read(&write(&n)).unwrap();
        assert_eq!(f.id, n.id);
        assert_eq!(f.text, n.text);
        assert_eq!((f.created, f.modified), (n.created, n.modified));
    }

    #[test]
    fn someone_elses_journal() {
        let t = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VJOURNAL\r\nUID:x1\r\nDTSTAMP:20261119T120000Z\r\nDESCRIPTION:just a body\r\nEND:VJOURNAL\r\nEND:VCALENDAR\r\n";
        let f = read(t).unwrap();
        assert_eq!((f.id.as_str(), f.text.as_str()), ("x1", "just a body"));
        assert!(f.modified > 0);
        assert!(read("BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:e\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n").is_none());
    }
}
