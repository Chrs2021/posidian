//! A note, and a source's notes as kept on the phone.
//!
//! A note is plain text; its first line is its title. Each source (the phone's own notes, or an
//! account's) is one JSON file in the data directory (TITAN_NOTES_DIR, else
//! ~/.local/share/titan-notes), written whole and atomically, mode 600 (notes are private).

use serde::{Deserialize, Serialize};
use std::{
    io,
    path::{Path, PathBuf},
};

/// the source id of the notes kept only on the phone
pub const PHONE: &str = "phone";

/// where a note is on the server. IMAP: key and version are the message's UID (an edit is a new
/// message); CalDAV: key the object's URL, version its ETag. An empty key: sent, and waiting
/// for the next listing to name it (an IMAP append), matched then by the note's id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Remote {
    pub key: String,
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Note {
    /// a UUID, the same on the server (IMAP X-Universally-Unique-Identifier, iCalendar UID)
    pub id: String,
    pub text: String,
    /// Unix seconds
    pub created: i64,
    pub modified: i64,
    /// changed on the phone since the last sync
    #[serde(default)]
    pub dirty: bool,
    /// deleted on the phone, still to be deleted on the server
    #[serde(default)]
    pub deleted: bool,
    #[serde(default)]
    pub remote: Option<Remote>,
}

pub fn now() -> i64 {
    jiff::Timestamp::now().as_second()
}

/// a new note id: an upper-case UUID, as Apple's Notes writes them
pub fn new_id() -> String {
    titan_account::ical::new_uid().trim_end_matches("@titan").to_ascii_uppercase()
}

impl Note {
    pub fn new(text: &str) -> Note {
        let t = now();
        Note { id: new_id(), text: text.into(), created: t, modified: t, dirty: true, deleted: false, remote: None }
    }

    /// the first line with any text, trimmed
    pub fn title(&self) -> String {
        title_of(&self.text)
    }

    /// the text after the title, on one line, shortened for the list
    pub fn snippet(&self, max: usize) -> String {
        let mut lines = self.text.lines().map(str::trim).skip_while(|l| l.is_empty());
        lines.next();
        let rest: Vec<&str> = lines.filter(|l| !l.is_empty()).collect();
        let s = rest.join(" ");
        if s.chars().count() > max {
            let cut: String = s.chars().take(max).collect();
            format!("{}\u{2026}", cut.trim_end())
        } else {
            s
        }
    }

    /// a change made on the phone
    pub fn edit(&mut self, text: &str) {
        if self.text != text {
            self.text = text.into();
            self.modified = now();
            self.dirty = true;
        }
    }
}

pub fn title_of(text: &str) -> String {
    text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("").to_string()
}

/// a source's notes
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Book {
    /// IMAP: the folder's UIDVALIDITY when the UIDs in `remote` were read
    #[serde(default)]
    pub validity: u32,
    #[serde(default)]
    pub notes: Vec<Note>,
}

impl Book {
    pub fn load(path: &Path) -> Book {
        std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        titan_account::account::write_private(path, &serde_json::to_vec(self).map_err(io::Error::other)?)
    }

    /// the notes to show, newest change first
    pub fn shown(&self) -> Vec<&Note> {
        let mut v: Vec<&Note> = self.notes.iter().filter(|n| !n.deleted).collect();
        v.sort_by(|a, b| b.modified.cmp(&a.modified).then(a.id.cmp(&b.id)));
        v
    }

    pub fn get(&self, id: &str) -> Option<&Note> {
        self.notes.iter().find(|n| n.id == id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut Note> {
        self.notes.iter_mut().find(|n| n.id == id)
    }

    /// delete on the phone: gone at once if the server never had it, else at the next sync
    pub fn delete(&mut self, id: &str) {
        if let Some(i) = self.notes.iter().position(|n| n.id == id) {
            if self.notes[i].remote.is_none() {
                self.notes.remove(i);
            } else {
                let n = &mut self.notes[i];
                n.deleted = true;
                n.modified = now();
            }
        }
    }

    /// anything waiting to go to the server
    pub fn pending(&self) -> bool {
        self.notes.iter().any(|n| n.dirty || n.deleted)
    }

    /// after a sync that started from a copy taken at `since`: what changed on the phone in the
    /// meantime (in `current`) is kept over the sync's result
    pub fn keep_newer(&mut self, current: &Book, since: i64) {
        for n in current.notes.iter().filter(|n| n.modified >= since && (n.dirty || n.deleted)) {
            match self.notes.iter_mut().find(|m| m.id == n.id) {
                Some(m) => {
                    let remote = m.remote.clone();
                    *m = n.clone();
                    // what the sync learnt about the server stays
                    if remote.is_some() {
                        m.remote = remote;
                    }
                }
                None => self.notes.push(n.clone()),
            }
        }
    }
}

pub fn data_dir() -> PathBuf {
    if let Ok(d) = std::env::var("TITAN_NOTES_DIR") {
        return PathBuf::from(d);
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/root".into());
    PathBuf::from(home).join(".local/share/titan-notes")
}

pub fn book_path(dir: &Path, source: &str) -> PathBuf {
    let safe: String = source.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    dir.join(format!("{safe}.json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_and_snippet() {
        let n = Note::new("\n  Shopping  \nmilk\n\neggs and a very long line that goes on");
        assert_eq!(n.title(), "Shopping");
        assert_eq!(n.snippet(14), "milk eggs and\u{2026}");
        assert_eq!(Note::new("").title(), "");
    }

    #[test]
    fn ids_look_like_apples() {
        let id = new_id();
        assert_eq!(id.len(), 36);
        assert!(id.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_lowercase() || c == '-'));
    }

    #[test]
    fn delete_and_keep_newer() {
        let mut b = Book::default();
        let local = Note::new("only here");
        let mut synced = Note::new("on the server");
        synced.remote = Some(Remote { key: "7".into(), version: "7".into() });
        synced.dirty = false;
        b.notes = vec![local.clone(), synced.clone()];
        b.delete(&local.id);
        b.delete(&synced.id);
        assert_eq!(b.notes.len(), 1);
        assert!(b.notes[0].deleted && b.pending());

        // a sync result, while the phone wrote a new note
        let since = now();
        let mut current = b.clone();
        let mut fresh = Note::new("written during the sync");
        fresh.modified = since + 1;
        current.notes.push(fresh.clone());
        let mut result = Book::default();
        result.keep_newer(&current, since);
        assert!(result.get(&fresh.id).is_some());
    }

    #[test]
    fn book_round_trip() {
        let dir = std::env::temp_dir().join(format!("titan-notes-test-{}", std::process::id()));
        let p = book_path(&dir, "a/b c");
        assert!(p.ends_with("a_b_c.json"));
        let mut b = Book::default();
        b.notes.push(Note::new("x"));
        b.save(&p).unwrap();
        assert_eq!(Book::load(&p), b);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
