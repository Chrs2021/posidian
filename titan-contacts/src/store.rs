//! The contacts on the phone: one file, contacts.json, in the data directory (TITAN_CONTACTS_DIR,
//! else /var/lib/titan-contacts; the directory and files the titan group's, 0770 and 0660). Each contact is its vCard text
//! and what sync needs to know of it: the account and address book it belongs to (none: kept on
//! this phone only), its URL and ETag there, the text last agreed with the server (for a three-way
//! merge), whether it changed here since, and a tombstone when deleted here until the server
//! hears of it.
//!
//! Readers never wait: the file is replaced whole by a rename, so a reader sees one version or
//! the next, never half. Writers (the phone app, Messages, sync, titan-call-watch's call log)
//! take an exclusive flock on `lock` around read-change-write, so no change is lost. Sync holds
//! the lock only to read its copy and to put its result back (`Book::commit` keeps what changed
//! on the phone while it was talking to the server).

use crate::phone;
use crate::vcard::{Card, Edit};
use serde::{Deserialize, Serialize};
use std::{
    io::{self, Write},
    os::fd::AsRawFd,
    path::{Path, PathBuf},
};

pub const DEFAULT_DIR: &str = "/var/lib/titan-contacts";

pub fn data_dir() -> PathBuf {
    std::env::var_os("TITAN_CONTACTS_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(DEFAULT_DIR))
}

pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// milliseconds: when contacts changed (a sync's copy and an edit in the same second told apart)
pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// the data directory's mode and its files': the session's apps (the phone app, Messages) and
/// the root services (titan-call-watch, sync) share them through the titan group, which owns
/// /var/lib/titan-contacts (setgid, so its files are the group's); nobody else may read them
const DIR_MODE: u32 = 0o770;
const FILE_MODE: u32 = 0o660;

/// write a file whole: a temporary file beside it (0660, the titan group's), synced, renamed
/// over it
pub fn write_shared(path: &Path, data: &[u8]) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
    if let Some(d) = path.parent() {
        std::fs::DirBuilder::new().recursive(true).mode(DIR_MODE).create(d)?;
    }
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    {
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(FILE_MODE).open(&tmp)?;
        f.set_permissions(std::fs::Permissions::from_mode(FILE_MODE))?; // whatever the umask
        f.write_all(data)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)
}

/// an exclusive lock on the directory's lock file, held until dropped
pub struct Lock(std::fs::File);

impl Lock {
    pub fn take(dir: &Path, name: &str) -> io::Result<Lock> {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        std::fs::DirBuilder::new().recursive(true).mode(DIR_MODE).create(dir)?;
        let f = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).mode(FILE_MODE).open(dir.join(name))?;
        if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Lock(f))
    }

    /// the lock if it's free now, else None (another sync is running)
    pub fn try_take(dir: &Path, name: &str) -> io::Result<Option<Lock>> {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        std::fs::DirBuilder::new().recursive(true).mode(DIR_MODE).create(dir)?;
        let f = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).mode(FILE_MODE).open(dir.join(name))?;
        if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            let e = io::Error::last_os_error();
            return if e.kind() == io::ErrorKind::WouldBlock { Ok(None) } else { Err(e) };
        }
        Ok(Some(Lock(f)))
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// the phone's id for it (the card's UID when it has one)
    pub id: String,
    /// the vCard, as it is now on the phone
    pub card: String,
    /// the account (titan-account's id); empty: on this phone only
    #[serde(default)]
    pub account: String,
    /// the address book's URL on the server
    #[serde(default)]
    pub book: String,
    /// its URL there (empty: not uploaded yet)
    #[serde(default)]
    pub href: String,
    #[serde(default)]
    pub etag: String,
    /// the text last agreed with the server
    #[serde(default)]
    pub base: String,
    /// changed on the phone since
    #[serde(default)]
    pub dirty: bool,
    /// deleted on the phone; gone once the server deletes it too
    #[serde(default)]
    pub deleted: bool,
    /// when it last changed on the phone (Unix milliseconds)
    #[serde(default)]
    pub changed: i64,
}

impl Entry {
    pub fn parsed(&self) -> Option<Card> {
        Card::parse(&self.card)
    }
}

/// an address book on a server, as last seen
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Collection {
    pub account: String,
    pub url: String,
    #[serde(default)]
    pub name: String,
    /// RFC 6578's sync token (empty: list it all)
    #[serde(default)]
    pub sync_token: String,
    #[serde(default)]
    pub ctag: String,
    /// new contacts of this account go here
    #[serde(default)]
    pub default: bool,
    #[serde(default)]
    pub writable: bool,
}

/// an account's last sync, for the app to show
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SyncState {
    pub account: String,
    /// Unix seconds of the last sync that finished
    #[serde(default)]
    pub ok_at: i64,
    /// what went wrong the last time, if it did
    #[serde(default)]
    pub error: String,
    /// conflicts the last sync merged
    #[serde(default)]
    pub conflicts: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Book {
    /// counts every write
    #[serde(default)]
    pub rev: u64,
    #[serde(default)]
    pub entries: Vec<Entry>,
    #[serde(default)]
    pub collections: Vec<Collection>,
    #[serde(default)]
    pub syncs: Vec<SyncState>,
}

/// a contact as the apps list it
#[derive(Debug, Clone, PartialEq)]
pub struct Contact {
    pub id: String,
    pub account: String,
    pub card: Card,
    pub name: String,
    pub sort: String,
}

impl Book {
    pub fn path(dir: &Path) -> PathBuf {
        dir.join("contacts.json")
    }

    /// the latest version (empty if there's none yet, or it can't be read)
    pub fn load(dir: &Path) -> Book {
        std::fs::read(Self::path(dir)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    /// when it last changed, to notice another app's write
    pub fn stamp(dir: &Path) -> Option<std::time::SystemTime> {
        std::fs::metadata(Self::path(dir)).and_then(|m| m.modified()).ok()
    }

    fn save(&mut self, dir: &Path) -> io::Result<()> {
        self.rev += 1;
        write_shared(&Self::path(dir), &serde_json::to_vec(self).map_err(io::Error::other)?)
    }

    /// read, change and write back under the lock; the closure's answer comes back
    pub fn update<R>(dir: &Path, f: impl FnOnce(&mut Book) -> R) -> io::Result<R> {
        let _l = Lock::take(dir, "lock")?;
        let mut b = Book::load(dir);
        let r = f(&mut b);
        b.save(dir)?;
        Ok(r)
    }

    pub fn get(&self, id: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.id == id)
    }

    /// the people (not groups, not deleted), by name
    pub fn contacts(&self) -> Vec<Contact> {
        let mut v: Vec<Contact> = self
            .entries
            .iter()
            .filter(|e| !e.deleted)
            .filter_map(|e| {
                let card = e.parsed()?;
                if card.is_group() {
                    return None;
                }
                let name = card.name();
                let sort = card.sort_key();
                Some(Contact { id: e.id.clone(), account: e.account.clone(), card, name, sort })
            })
            .collect();
        v.sort_by(|a, b| a.sort.cmp(&b.sort).then(a.id.cmp(&b.id)));
        v
    }

    /// a new contact (in an account's address book, or on this phone: ""); its id
    pub fn add(&mut self, account: &str, e: &Edit) -> String {
        let uid = crate::vcard::new_uid();
        let mut c = Card::new(&uid);
        c.apply(e);
        let book = self.collections.iter().find(|x| x.account == account && x.default).map(|x| x.url.clone()).unwrap_or_default();
        self.entries.push(Entry { id: uid.clone(), card: c.write(), account: account.into(), book, dirty: !account.is_empty(), changed: now_ms(), ..Default::default() });
        uid
    }

    /// a contact's card replaced by the form's; false if it's gone
    pub fn edit(&mut self, id: &str, e: &Edit) -> bool {
        let Some(x) = self.entries.iter_mut().find(|x| x.id == id && !x.deleted) else { return false };
        let mut c = x.parsed().unwrap_or_else(|| Card::new(id));
        c.apply(e);
        x.card = c.write();
        x.dirty = !x.account.is_empty();
        x.changed = now_ms();
        true
    }

    /// deleted: kept as a tombstone until the server hears of it (gone at once if it never had it)
    pub fn delete(&mut self, id: &str) {
        let t = now_ms();
        self.entries.retain_mut(|x| {
            if x.id != id {
                return true;
            }
            if x.account.is_empty() || x.href.is_empty() {
                return false;
            }
            x.deleted = true;
            x.dirty = true;
            x.changed = t;
            true
        });
    }

    /// a contact moved to another account (or to the phone): deleted where it was, new there
    pub fn move_to(&mut self, id: &str, account: &str) -> Option<String> {
        let card = self.get(id).filter(|x| !x.deleted)?.card.clone();
        if self.get(id)?.account == account {
            return Some(id.to_string());
        }
        self.delete(id);
        let mut c = Card::parse(&card)?;
        let uid = crate::vcard::new_uid();
        c.set(Some(crate::vcard::Prop::new("UID", &uid)));
        let book = self.collections.iter().find(|x| x.account == account && x.default).map(|x| x.url.clone()).unwrap_or_default();
        self.entries.push(Entry { id: uid.clone(), card: c.write(), account: account.into(), book, dirty: !account.is_empty(), changed: now_ms(), ..Default::default() });
        Some(uid)
    }

    /// cards read from a .vcf (an export), onto this phone or into an account; how many
    pub fn import(&mut self, account: &str, text: &str) -> usize {
        let book = self.collections.iter().find(|x| x.account == account && x.default).map(|x| x.url.clone()).unwrap_or_default();
        let mut n = 0;
        for mut c in Card::parse_all(text) {
            let uid = c.uid().filter(|u| self.get(u).is_none()).unwrap_or_else(crate::vcard::new_uid);
            c.set(Some(crate::vcard::Prop::new("UID", &uid)));
            self.entries.push(Entry { id: uid, card: c.write(), account: account.into(), book: book.clone(), dirty: !account.is_empty(), changed: now_ms(), ..Default::default() });
            n += 1;
        }
        n
    }

    /// every contact as one .vcf text
    pub fn export(&self) -> String {
        self.entries.iter().filter(|e| !e.deleted).map(|e| e.card.as_str()).collect()
    }

    /// an account removed from the phone: its contacts go (the server keeps them)
    pub fn forget_account(&mut self, account: &str) {
        self.entries.retain(|e| e.account != account);
        self.collections.retain(|c| c.account != account);
        self.syncs.retain(|s| s.account != account);
    }

    pub fn sync_state(&self, account: &str) -> Option<&SyncState> {
        self.syncs.iter().find(|s| s.account == account)
    }

    /// a sync's result put back: an account's entries and collections as the sync left them,
    /// except what changed on the phone after `since` (when the sync took its copy, whose ids
    /// are `copied`), which is kept, its server side (URL, ETag, base) taken from the sync, to go
    /// up next time
    pub fn commit(&mut self, account: &str, synced: Vec<Entry>, copied: &[String], collections: Vec<Collection>, state: SyncState, since: i64) {
        let mut out: Vec<Entry> = self.entries.iter().filter(|e| e.account != account).cloned().collect();
        let mine: Vec<Entry> = self.entries.iter().filter(|e| e.account == account).cloned().collect();
        for s in &synced {
            match mine.iter().find(|m| m.id == s.id) {
                Some(m) if m.changed > since => {
                    let mut k = m.clone();
                    k.href = s.href.clone();
                    k.etag = s.etag.clone();
                    k.base = s.base.clone();
                    k.book = s.book.clone();
                    k.dirty = true;
                    out.push(k);
                }
                Some(_) => out.push(s.clone()),
                // in the sync's copy, gone now: deleted on the phone while the sync ran (before
                // it had a URL); if the sync has just uploaded it, the server's copy goes next time
                None if copied.contains(&s.id) => {
                    if !s.href.is_empty() {
                        let mut k = s.clone();
                        k.deleted = true;
                        k.dirty = true;
                        k.changed = now_ms();
                        out.push(k);
                    }
                }
                // new from the server
                None => out.push(s.clone()),
            }
        }
        // changed or added here while it ran, and not in the sync's result (new; or the server
        // deleted it while it was being edited here: it goes up again as new)
        for m in mine {
            if m.changed > since && !synced.iter().any(|s| s.id == m.id) {
                let mut k = m.clone();
                if !k.deleted && !k.href.is_empty() {
                    k.href.clear();
                    k.etag.clear();
                    k.base.clear();
                    k.dirty = true;
                }
                if !(k.deleted && k.href.is_empty()) {
                    out.push(k);
                }
            }
        }
        self.entries = out;
        self.collections.retain(|c| c.account != account);
        self.collections.extend(collections);
        self.syncs.retain(|s| s.account != account);
        self.syncs.push(state);
    }
}

/// numbers to names, built once from the book
#[derive(Debug, Clone, Default)]
pub struct Index {
    /// (key, number as written, contact id, name, label)
    rows: Vec<(String, String, String, String, String)>,
}

/// who a number belongs to
#[derive(Debug, Clone, PartialEq)]
pub struct Match {
    pub id: String,
    pub name: String,
    /// the number's kind on the card (Mobile, Home, ...)
    pub label: String,
}

impl Index {
    pub fn new(contacts: &[Contact]) -> Index {
        let mut rows = Vec::new();
        for c in contacts {
            for t in c.card.tels() {
                rows.push((phone::key(&t.number), t.number.clone(), c.id.clone(), c.name.clone(), t.label.clone()));
            }
        }
        rows.sort();
        Index { rows }
    }

    pub fn of(book: &Book) -> Index {
        Index::new(&book.contacts())
    }

    pub fn lookup(&self, number: &str) -> Option<Match> {
        let k = phone::key(number);
        if k.is_empty() {
            return None;
        }
        let start = self.rows.partition_point(|r| r.0 < k);
        self.rows[start..].iter().take_while(|r| r.0 == k).find(|r| phone::same(&r.1, number)).map(|r| Match { id: r.2.clone(), name: r.3.clone(), label: r.4.clone() })
    }
}

/// contacts whose name, company, number or address holds every word typed (any order)
pub fn search<'a>(contacts: &'a [Contact], query: &str) -> Vec<&'a Contact> {
    let words: Vec<String> = query.split_whitespace().map(|w| w.to_lowercase()).collect();
    if words.is_empty() {
        return contacts.iter().collect();
    }
    contacts
        .iter()
        .filter(|c| {
            let mut hay = format!("{} {}", c.name.to_lowercase(), c.card.org().unwrap_or_default().to_lowercase());
            for e in c.card.emails() {
                hay.push(' ');
                hay.push_str(&e.to_lowercase());
            }
            let nums: Vec<String> = c.card.tels().iter().map(|t| phone::digits(&t.number)).collect();
            words.iter().all(|w| {
                let wd = phone::digits(w);
                let wd = wd.trim_start_matches('+');
                hay.split_whitespace().any(|h| h.starts_with(w.as_str())) || hay.contains(&format!(" {w}")) || (wd.len() >= 3 && wd.len() == w.trim_start_matches('+').len() && nums.iter().any(|n| n.contains(wd)))
            })
        })
        .collect()
}

#[cfg(test)]
pub(crate) fn tmpdir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("titan-contacts-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn edit(given: &str, family: &str, tel: &str) -> Edit {
        Edit { given: given.into(), family: family.into(), tels: vec![(tel.into(), "Mobile".into())], ..Default::default() }
    }

    #[test]
    fn add_edit_delete_and_private() {
        let d = tmpdir("store");
        let id = Book::update(&d, |b| b.add("", &edit("Ann", "Lee", "+1 555 010 0001"))).unwrap();
        let acc = Book::update(&d, |b| b.add("a1", &edit("Bo", "Ng", "5550100002"))).unwrap();
        let b = Book::load(&d);
        let cs = b.contacts();
        assert_eq!(cs.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["Ann Lee", "Bo Ng"]);
        assert!(!b.get(&id).unwrap().dirty && b.get(&acc).unwrap().dirty);
        assert_eq!(std::fs::metadata(Book::path(&d)).unwrap().permissions().mode() & 0o777, 0o660);
        let idx = Index::of(&b);
        assert_eq!(idx.lookup("(555) 010-0001").unwrap().name, "Ann Lee");
        assert_eq!(idx.lookup("+15550100002").unwrap().label, "Mobile");
        assert!(idx.lookup("5550100003").is_none());
        Book::update(&d, |b| assert!(b.edit(&id, &edit("Ann", "Leigh", "555")))).unwrap();
        assert_eq!(Book::load(&d).get(&id).unwrap().parsed().unwrap().name(), "Ann Leigh");
        // never uploaded: deleted at once; uploaded: a tombstone
        Book::update(&d, |b| {
            b.delete(&id);
            b.entries.iter_mut().find(|e| e.id == acc).unwrap().href = "http://x/1.vcf".into();
            b.delete(&acc);
        })
        .unwrap();
        let b = Book::load(&d);
        assert!(b.get(&id).is_none());
        assert!(b.get(&acc).unwrap().deleted && b.contacts().is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn writers_dont_lose_changes() {
        let d = tmpdir("concurrent");
        let hs: Vec<_> = (0..8)
            .map(|i| {
                let d = d.clone();
                std::thread::spawn(move || {
                    for j in 0..10 {
                        Book::update(&d, |b| b.add("", &edit(&format!("P{i}"), &format!("{j}"), "1"))).unwrap();
                        // a reader in between always sees a whole file
                        let _ = Book::load(&d).contacts();
                    }
                })
            })
            .collect();
        for h in hs {
            h.join().unwrap();
        }
        let b = Book::load(&d);
        assert_eq!(b.entries.len(), 80);
        assert_eq!(b.rev, 80);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn commit_keeps_phone_changes_made_during_sync() {
        let mut b = Book::default();
        let a = b.add("acc", &edit("A", "One", "1111111"));
        let c = b.add("acc", &edit("C", "Three", "3333333"));
        let since = now_ms();
        // the sync's result: A uploaded, C uploaded, and D new from the server
        let mut synced = b.entries.clone();
        for (i, e) in synced.iter_mut().enumerate() {
            e.href = format!("http://s/{i}.vcf");
            e.etag = format!("\"e{i}\"");
            e.base = e.card.clone();
            e.dirty = false;
        }
        synced.push(Entry { id: "D".into(), card: Card::new("D").write(), account: "acc".into(), href: "http://s/d.vcf".into(), ..Default::default() });
        // meanwhile on the phone: A edited, a new one added, C deleted
        b.entries.iter_mut().find(|e| e.id == a).unwrap().changed = since + 5;
        b.edit(&a, &edit("A", "Changed", "1111111"));
        b.entries.iter_mut().find(|e| e.id == a).unwrap().changed = since + 5;
        let n = b.add("acc", &edit("N", "New", "5555555"));
        b.entries.iter_mut().find(|e| e.id == n).unwrap().changed = since + 5;
        b.entries.retain(|e| e.id != c); // deleted before it had a URL here
        let copied = vec![a.clone(), c.clone()];
        b.commit("acc", synced, &copied, vec![], SyncState { account: "acc".into(), ok_at: since / 1000, ..Default::default() }, since);
        let ae = b.get(&a).unwrap();
        assert!(ae.dirty && ae.href == "http://s/0.vcf" && ae.parsed().unwrap().name() == "A Changed");
        assert!(b.get(&n).is_some() && b.get("D").is_some());
        // C was uploaded by the sync as it was deleted here: a tombstone, to go next time
        assert!(b.get(&c).unwrap().deleted && b.contacts().iter().all(|x| x.id != c));
        assert_eq!(b.sync_state("acc").unwrap().ok_at, since / 1000);
    }

    #[test]
    fn search_and_import() {
        let mut b = Book::default();
        let n = b.import("", "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Zed Alpha\r\nORG:Acme\r\nTEL:+1 555 010 0042\r\nEMAIL:z@acme.test\r\nEND:VCARD\r\nBEGIN:VCARD\r\nVERSION:3.0\r\nFN:Amy Beta\r\nEND:VCARD\r\n");
        assert_eq!(n, 2);
        let cs = b.contacts();
        let names = |q: &str| search(&cs, q).iter().map(|c| c.name.clone()).collect::<Vec<_>>();
        assert_eq!(names("ze"), ["Zed Alpha"]);
        assert_eq!(names("acme"), ["Zed Alpha"]);
        assert_eq!(names("0042"), ["Zed Alpha"]);
        assert_eq!(names("beta amy"), ["Amy Beta"]);
        assert_eq!(names("").len(), 2);
        assert!(names("q").is_empty());
        assert_eq!(Card::parse_all(&b.export()).len(), 2);
        let id = cs[0].id.clone();
        let moved = b.move_to(&id, "acc").unwrap();
        assert!(b.get(&id).is_none() && b.get(&moved).unwrap().dirty);
    }
}
