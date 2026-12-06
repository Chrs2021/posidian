//! A sync of one source's notes against its server (any Backend: imapnotes, davnotes, a test's).
//!
//! In order:
//! 1. List the server's notes (key and version only).
//! 2. A note whose version changed there, or that is new there, is fetched. A new one with the
//!    id of a note on the phone is that note (edited elsewhere: IMAP keeps an edit as a new
//!    message; or our own upload, now named). Changed on both sides: the server's version
//!    replaces the note, and the phone's is kept as a new note marked "(conflict)".
//! 3. A note gone from the server is deleted on the phone too, unless it changed on the phone
//!    (then it goes up again as new).
//! 4. Two server copies of one note (an upload whose old copy wasn't deleted): the newer stays.
//! 5. Up: deletions, then changes and new notes.
//!
//! An error stops the sync where it is; what was done stays done, and the next sync goes on.

use crate::note::{Book, Note, Remote};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub key: String,
    pub version: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Fetched {
    pub id: String,
    pub text: String,
    pub created: i64,
    pub modified: i64,
}

pub trait Backend {
    fn list(&mut self) -> Result<Vec<Listed>, String>;
    fn fetch(&mut self, key: &str) -> Result<Fetched, String>;
    /// write a note, replacing `old` (None: a new one); where it is now (an empty key when the
    /// server names it only at the next listing)
    fn push(&mut self, note: &Note, old: Option<&Remote>) -> Result<Remote, String>;
    fn remove(&mut self, old: &Remote) -> Result<(), String>;
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    pub down: usize,
    pub up: usize,
    pub deleted: usize,
    pub conflicts: usize,
}

impl Report {
    pub fn text(&self) -> String {
        let mut parts = Vec::new();
        if self.down > 0 {
            parts.push(format!("{} from the server", self.down));
        }
        if self.up > 0 {
            parts.push(format!("{} sent", self.up));
        }
        if self.deleted > 0 {
            parts.push(format!("{} deleted", self.deleted));
        }
        if self.conflicts > 0 {
            parts.push(format!("{} changed in both places, kept twice", self.conflicts));
        }
        if parts.is_empty() {
            "up to date".into()
        } else {
            parts.join(", ")
        }
    }
}

/// the phone's copy of a note changed on both sides, as a new note
fn conflict_copy(n: &Note) -> Note {
    let mut c = Note::new(&n.text);
    let title = n.title();
    if !title.is_empty() {
        c.text = n.text.replacen(&title, &format!("{title} (conflict)"), 1);
    } else {
        c.text = format!("(conflict)\n{}", n.text);
    }
    c
}

/// what the server has for note `i`
fn take(book: &mut Book, i: usize, at: Remote, f: Fetched, rep: &mut Report) {
    let n = &book.notes[i];
    if n.deleted {
        // deleted on the phone: the newest copy on the server goes
        book.notes[i].remote = Some(at);
        return;
    }
    if n.dirty && n.text != f.text {
        let copy = conflict_copy(n);
        book.notes.push(copy);
        rep.conflicts += 1;
    }
    let n = &mut book.notes[i];
    if n.text != f.text {
        rep.down += 1;
    }
    n.text = f.text;
    n.modified = f.modified;
    if f.created > 0 {
        n.created = f.created;
    }
    n.dirty = false;
    n.remote = Some(at);
}

pub fn sync(book: &mut Book, be: &mut dyn Backend) -> Result<Report, String> {
    let mut rep = Report::default();
    let listed = be.list()?;
    let on_server: HashMap<String, String> = listed.iter().map(|l| (l.key.clone(), l.version.clone())).collect();

    // 2a. changed on the server
    let changed: Vec<(usize, Listed)> = book
        .notes
        .iter()
        .enumerate()
        .filter_map(|(i, n)| {
            let r = n.remote.as_ref().filter(|r| !r.key.is_empty())?;
            let v = on_server.get(&r.key)?;
            (*v != r.version).then(|| (i, Listed { key: r.key.clone(), version: v.clone() }))
        })
        .collect();
    for (i, l) in changed {
        let f = be.fetch(&l.key)?;
        take(book, i, Remote { key: l.key, version: l.version }, f, &mut rep);
    }

    // 2b. new on the server; a note's id seen twice: the newer copy stays (4)
    let known: HashSet<String> = book.notes.iter().filter_map(|n| n.remote.as_ref().map(|r| r.key.clone())).collect();
    let mut claimed: HashMap<String, (Listed, i64)> = HashMap::new();
    for l in listed.iter().filter(|l| !known.contains(&l.key)) {
        let f = be.fetch(&l.key)?;
        if let Some((prev, prev_mod)) = claimed.get(&f.id).cloned() {
            let (keep, drop) = if (f.modified, &l.key) > (prev_mod, &prev.key) { (l.clone(), prev) } else { (prev, l.clone()) };
            be.remove(&Remote { key: drop.key.clone(), version: drop.version.clone() })?;
            if keep.key != l.key {
                continue;
            }
        }
        claimed.insert(f.id.clone(), (l.clone(), f.modified));
        let at = Remote { key: l.key.clone(), version: l.version.clone() };
        match book.notes.iter().position(|n| n.id == f.id) {
            Some(i) => take(book, i, at, f, &mut rep),
            None => {
                book.notes.push(Note { id: f.id, text: f.text, created: f.created, modified: f.modified, dirty: false, deleted: false, remote: Some(at) });
                rep.down += 1;
            }
        }
    }

    // 3. gone from the server (not an upload still waiting for its name)
    let on_server: HashSet<&String> = listed.iter().map(|l| &l.key).collect();
    let mut keep = Vec::with_capacity(book.notes.len());
    for mut n in std::mem::take(&mut book.notes) {
        let gone = n.remote.as_ref().is_some_and(|r| !r.key.is_empty() && !on_server.contains(&r.key));
        if gone {
            if n.dirty && !n.deleted {
                n.remote = None; // goes up again as new
            } else {
                rep.deleted += !n.deleted as usize;
                continue;
            }
        }
        keep.push(n);
    }
    book.notes = keep;

    // 5. up: deletions first
    let mut i = 0;
    while i < book.notes.len() {
        if book.notes[i].deleted {
            if let Some(r) = book.notes[i].remote.clone().filter(|r| !r.key.is_empty()) {
                be.remove(&r)?;
            }
            book.notes.remove(i);
            continue;
        }
        i += 1;
    }
    for i in 0..book.notes.len() {
        if !book.notes[i].dirty {
            continue;
        }
        let old = book.notes[i].remote.clone().filter(|r| !r.key.is_empty());
        let at = be.push(&book.notes[i], old.as_ref())?;
        let n = &mut book.notes[i];
        n.remote = Some(at);
        n.dirty = false;
        rep.up += 1;
    }
    Ok(rep)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// an IMAP-like server: every write is a new key (a UID), named at the next listing
    #[derive(Default)]
    struct Fake {
        next: u32,
        items: Vec<(String, Fetched)>,
        imap: bool,
    }

    impl Fake {
        fn add(&mut self, id: &str, text: &str, modified: i64) -> String {
            self.next += 1;
            let key = self.next.to_string();
            self.items.push((key.clone(), Fetched { id: id.into(), text: text.into(), created: 1, modified }));
            key
        }
    }

    impl Backend for Fake {
        fn list(&mut self) -> Result<Vec<Listed>, String> {
            // IMAP: the version is the key; a DAV-like fake versions by text
            Ok(self.items.iter().map(|(k, f)| Listed { key: k.clone(), version: if self.imap { k.clone() } else { format!("{}:{}", k, f.text) } }).collect())
        }
        fn fetch(&mut self, key: &str) -> Result<Fetched, String> {
            self.items.iter().find(|(k, _)| k == key).map(|(_, f)| f.clone()).ok_or("gone".into())
        }
        fn push(&mut self, n: &Note, old: Option<&Remote>) -> Result<Remote, String> {
            if self.imap {
                self.add(&n.id, &n.text, n.modified);
                if let Some(o) = old {
                    self.items.retain(|(k, _)| *k != o.key);
                }
                Ok(Remote { key: String::new(), version: String::new() })
            } else {
                let key = match old {
                    Some(o) => {
                        let it = self.items.iter_mut().find(|(k, _)| *k == o.key).ok_or("gone")?;
                        it.1.text = n.text.clone();
                        o.key.clone()
                    }
                    None => self.add(&n.id, &n.text, n.modified),
                };
                Ok(Remote { version: format!("{}:{}", key, n.text), key })
            }
        }
        fn remove(&mut self, old: &Remote) -> Result<(), String> {
            self.items.retain(|(k, _)| *k != old.key);
            Ok(())
        }
    }

    fn texts(b: &Book) -> Vec<String> {
        let mut v: Vec<String> = b.notes.iter().filter(|n| !n.deleted).map(|n| n.text.clone()).collect();
        v.sort();
        v
    }

    fn server_texts(f: &Fake) -> Vec<String> {
        let mut v: Vec<String> = f.items.iter().map(|(_, x)| x.text.clone()).collect();
        v.sort();
        v
    }

    fn both(imap: bool) {
        let mut srv = Fake { imap, ..Default::default() };
        srv.add("A", "Alpha\nfrom the server", 10);
        let mut b = Book::default();
        b.notes.push(Note::new("Beta\nwritten on the phone"));

        let r = sync(&mut b, &mut srv).unwrap();
        assert_eq!((r.down, r.up), (1, 1));
        assert_eq!(server_texts(&srv), texts(&b));
        // an IMAP upload is named at the next listing
        sync(&mut b, &mut srv).unwrap();
        assert!(b.notes.iter().all(|n| n.remote.as_ref().is_some_and(|r| !r.key.is_empty())));
        assert_eq!(server_texts(&srv), texts(&b));

        // edited on the phone
        let beta = b.notes.iter().find(|n| n.title() == "Beta").unwrap().id.clone();
        b.get_mut(&beta).unwrap().edit("Beta\nchanged");
        sync(&mut b, &mut srv).unwrap();
        sync(&mut b, &mut srv).unwrap();
        assert_eq!(server_texts(&srv), texts(&b));
        assert_eq!(srv.items.len(), 2);

        // edited elsewhere (IMAP: a new message with the same id, the old one gone)
        let alpha_key = srv.items.iter().find(|(_, f)| f.id == "A").unwrap().0.clone();
        if imap {
            srv.items.retain(|(k, _)| *k != alpha_key);
            srv.add("A", "Alpha\nedited elsewhere", 20);
        } else {
            srv.items.iter_mut().find(|(k, _)| *k == alpha_key).unwrap().1.text = "Alpha\nedited elsewhere".into();
        }
        let r = sync(&mut b, &mut srv).unwrap();
        assert_eq!(r.down, 1);
        assert_eq!(b.get("A").unwrap().text, "Alpha\nedited elsewhere");

        // changed in both places: both kept
        b.get_mut("A").unwrap().edit("Alpha\nphone version");
        let alpha_key = srv.items.iter().find(|(_, f)| f.id == "A").unwrap().0.clone();
        if imap {
            srv.items.retain(|(k, _)| *k != alpha_key);
            srv.add("A", "Alpha\nserver version", 30);
        } else {
            srv.items.iter_mut().find(|(k, _)| *k == alpha_key).unwrap().1.text = "Alpha\nserver version".into();
        }
        let r = sync(&mut b, &mut srv).unwrap();
        assert_eq!(r.conflicts, 1);
        sync(&mut b, &mut srv).unwrap();
        assert_eq!(b.get("A").unwrap().text, "Alpha\nserver version");
        assert!(texts(&b).contains(&"Alpha (conflict)\nphone version".to_string()));
        assert_eq!(server_texts(&srv), texts(&b));

        // deleted on the phone, and deleted elsewhere
        b.delete(&beta);
        sync(&mut b, &mut srv).unwrap();
        assert!(srv.items.iter().all(|(_, f)| f.id != beta));
        srv.items.retain(|(_, f)| f.id != "A");
        let r = sync(&mut b, &mut srv).unwrap();
        assert_eq!(r.deleted, 1);
        assert_eq!(server_texts(&srv), texts(&b));
    }

    #[test]
    fn imap_like() {
        both(true);
    }

    #[test]
    fn dav_like() {
        both(false);
    }

    #[test]
    fn duplicate_upload_keeps_the_newer() {
        let mut srv = Fake { imap: true, ..Default::default() };
        srv.add("N", "Note\nold copy", 10);
        srv.add("N", "Note\nnew copy", 20);
        let mut b = Book::default();
        sync(&mut b, &mut srv).unwrap();
        assert_eq!(texts(&b), vec!["Note\nnew copy".to_string()]);
        assert_eq!(server_texts(&srv), texts(&b));
    }

    #[test]
    fn gone_but_edited_goes_up_again() {
        let mut srv = Fake { imap: false, ..Default::default() };
        let mut b = Book::default();
        b.notes.push(Note::new("Keep\nme"));
        sync(&mut b, &mut srv).unwrap();
        let id = b.notes[0].id.clone();
        b.get_mut(&id).unwrap().edit("Keep\nme, edited");
        srv.items.clear();
        sync(&mut b, &mut srv).unwrap();
        assert_eq!(server_texts(&srv), vec!["Keep\nme, edited".to_string()]);
    }
}
