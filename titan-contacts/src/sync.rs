//! Two-way contacts sync with each account that has Contacts turned on in the Accounts app:
//! Google (its CardDAV, signed in with the account's OAuth token; the carddav scope), iCloud
//! (contacts.icloud.com, the app-specific password) and any CardDAV server (Fastmail, Nextcloud,
//! Radicale: the account's CardDAV or CalDAV address and password). No second sign-in.
//!
//! One account at a time, for each of its address books:
//! 1. what changed on the server: the sync token's changes (or everything listed, compared by
//!    ETag), and the changed cards read;
//! 2. down: a card changed only on the server replaces the phone's; changed on both sides, the
//!    two are merged against the text they last agreed on (merge.rs) and the result goes back up;
//!    deleted on the server, it goes from the phone, unless the phone changed it (then it goes
//!    back up as new); changed on the server after the phone deleted it, it comes back;
//! 3. up: deletions (If-Match), changes (If-Match; a 412 means the server changed it meanwhile:
//!    read, merge, send again), new contacts (If-None-Match at a name from the UID, or POSTed).
//!
//! The phone keeps working meanwhile: the sync works on a copy and puts its result back with
//! `Book::commit`, which keeps what changed on the phone after the copy was taken. A lock
//! (`sync.lock`) lets one sync run at a time.

use crate::carddav::{self, AddressBook};
use crate::merge;
use crate::store::{Book, Collection, Entry, Lock, SyncState, now, now_ms};
use crate::vcard::{Card, Prop};
use std::path::Path;
use titan_account::{
    account::{Account, Accounts, Kind, Secrets, Service},
    dav::{self, Client, Error},
    google,
};

/// what a sync did, for the log line and the app
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Report {
    /// cards new or changed from the server
    pub down: usize,
    /// cards new or changed sent up
    pub up: usize,
    /// deleted on the phone because the server had, or on the server because the phone had
    pub deleted: usize,
    /// contacts changed on both sides and merged
    pub conflicts: u32,
}

/// how an account signs in to CardDAV
pub enum Auth {
    Basic(String, String),
    /// Google: the accounts' directory and the account's id (its token there)
    Google(std::path::PathBuf, String),
}

impl Auth {
    pub fn of(a: &Account, accounts_dir: &Path) -> Result<Auth, String> {
        if a.kind == Kind::Google {
            let t = google::Token::load(accounts_dir, &a.id).ok_or("not signed in to Google: sign in in Accounts")?;
            if !t.has(Service::Contacts) {
                return Err("signed in to Google without Contacts: sign in again in Accounts to allow them".into());
            }
            return Ok(Auth::Google(accounts_dir.to_path_buf(), a.id.clone()));
        }
        let pass = Secrets::load(accounts_dir).get(&a.id).map(str::to_string).ok_or("no password saved: add it in Accounts")?;
        Ok(Auth::Basic(a.carddav_user(), pass))
    }

    /// a client; `fresh`: Google's token refreshed even if it hasn't expired (it was refused)
    pub fn client(&self, fresh: bool) -> Result<Client, String> {
        match self {
            Auth::Basic(u, p) => Ok(Client::new(u, p)),
            Auth::Google(dir, id) => {
                let t = google::fresh_token(dir, id, google::TOKEN_URL, fresh).map_err(|e| e.to_string())?;
                Ok(Client::bearer(&t))
            }
        }
    }
}

fn mine(e: &Entry, book: &str, is_default: bool) -> bool {
    if e.book.is_empty() { is_default } else { dav::same(&e.book, book) }
}

/// an id for a card from the server: its UID, unless another contact has that id already (the
/// same person in two accounts)
fn fresh_id(uid: Option<String>, account: &str, taken: &dyn Fn(&str) -> bool) -> String {
    match uid {
        Some(u) if !taken(&u) => u,
        Some(u) if !taken(&format!("{u}#{account}")) => format!("{u}#{account}"),
        _ => crate::vcard::new_uid(),
    }
}

/// the address book new contacts go to: Google's "default", iCloud's "card", one named
/// Contacts, else the first that can be written
fn pick_default(books: &[AddressBook]) -> Option<usize> {
    let w: Vec<usize> = (0..books.len()).filter(|i| books[*i].writable).collect();
    let named = |n: &[&str]| {
        w.iter().copied().find(|i| {
            let last = books[*i].url.trim_end_matches('/').rsplit('/').next().unwrap_or("").to_lowercase();
            n.contains(&last.as_str()) || n.contains(&books[*i].name.to_lowercase().as_str())
        })
    };
    named(&["default", "card", "contacts", "addressbook", "my contacts"]).or(w.first().copied())
}

/// a card's text as the server now has it, after a write that sent back no ETag
fn reread(c: &Client, href: &str) -> dav::Result<(String, String)> {
    carddav::get(c, href)
}

/// one address book: down, then up; `entries` are the account's, changed in place
pub fn sync_book(c: &Client, account: &str, ab: &AddressBook, prev: Option<&Collection>, is_default: bool, entries: &mut Vec<Entry>, rep: &mut Report) -> dav::Result<Collection> {
    let token = prev.map(|p| p.sync_token.as_str()).unwrap_or("");
    let pending = entries.iter().any(|e| mine(e, &ab.url, is_default) && (e.dirty || e.href.is_empty()));
    let mut col = Collection { account: account.into(), url: ab.url.clone(), name: ab.name.clone(), sync_token: token.into(), ctag: ab.ctag.clone(), default: is_default, writable: ab.writable };
    // nothing new on the server (its ctag, or its sync token, as last time) and nothing to send
    let unchanged = prev.is_some_and(|p| (!p.ctag.is_empty() && p.ctag == ab.ctag) || (!p.sync_token.is_empty() && ab.sync_token.as_deref() == Some(p.sync_token.as_str())));
    if unchanged && !pending {
        return Ok(col);
    }

    // ---- down ----
    let ch = carddav::changes(c, ab, token)?;
    col.sync_token = ch.token.clone();
    let known = |href: &str, entries: &Vec<Entry>| entries.iter().position(|e| mine(e, &ab.url, is_default) && !e.href.is_empty() && dav::same(&e.href, href));
    let mut need = Vec::new();
    for it in &ch.changed {
        match known(&it.href, entries) {
            Some(i) if !it.etag.is_empty() && entries[i].etag == it.etag => {}
            _ => need.push(it.href.clone()),
        }
    }
    let removed: Vec<String> = if ch.full {
        entries.iter().filter(|e| mine(e, &ab.url, is_default) && !e.href.is_empty() && !ch.changed.iter().any(|it| dav::same(&it.href, &e.href))).map(|e| e.href.clone()).collect()
    } else {
        ch.removed.clone()
    };
    for href in &removed {
        let Some(i) = known(href, entries) else { continue };
        let e = &mut entries[i];
        if e.dirty && !e.deleted {
            // changed here, deleted there: it goes back up as new
            e.href.clear();
            e.etag.clear();
            e.base.clear();
        } else {
            entries.remove(i);
            rep.deleted += 1;
        }
    }
    let fetched = carddav::fetch(c, &ab.url, &need)?;
    for (href, etag, data) in fetched {
        take_remote(account, &ab.url, is_default, entries, &href, &etag, &data, rep);
    }

    // ---- up ----
    if !ab.writable {
        return Ok(col);
    }
    let mut wrote = false;
    let mut unnamed: Vec<String> = Vec::new();
    let mut i = 0;
    while i < entries.len() {
        if !mine(&entries[i], &ab.url, is_default) {
            i += 1;
            continue;
        }
        let e = entries[i].clone();
        if e.deleted {
            if !e.href.is_empty() {
                match carddav::delete(c, &e.href, &e.etag) {
                    Ok(()) => rep.deleted += 1,
                    // changed on the server since: it comes back
                    Err(Error::Http(412, _)) => {
                        let (etag, data) = carddav::get(c, &e.href)?;
                        let x = &mut entries[i];
                        x.deleted = false;
                        x.dirty = false;
                        x.card = data.clone();
                        x.base = data;
                        x.etag = etag;
                        rep.down += 1;
                        i += 1;
                        continue;
                    }
                    Err(err) => return Err(err),
                }
                wrote = true;
            }
            entries.remove(i);
            continue;
        }
        if e.href.is_empty() {
            // new: its UID in the card (the server names it after that, or POSTs answer)
            let mut card = Card::parse(&e.card).unwrap_or_else(|| Card::new(&e.id));
            let uid = card.uid().unwrap_or_else(|| {
                let u = e.id.split('#').next().unwrap_or(&e.id).to_string();
                card.set(Some(Prop::new("UID", &u)));
                u
            });
            let text = card.write();
            let (href, etag) = carddav::create(c, &ab.url, &uid, &text)?;
            wrote = true;
            rep.up += 1;
            let x = &mut entries[i];
            x.card = text.clone();
            x.book = ab.url.clone();
            x.dirty = false;
            x.base = text;
            if href.is_empty() {
                unnamed.push(uid);
            } else {
                x.href = href.clone();
                x.etag = etag.clone();
                if etag.is_empty() {
                    let (etag, data) = reread(c, &href)?;
                    x.etag = etag;
                    x.card = data.clone();
                    x.base = data;
                }
            }
            i += 1;
            continue;
        }
        if e.dirty {
            let mut card_text = e.card.clone();
            let mut etag = e.etag.clone();
            for attempt in 0..2 {
                match carddav::update(c, &e.href, &card_text, &etag) {
                    Ok(t) => {
                        rep.up += 1;
                        let x = &mut entries[i];
                        x.dirty = false;
                        x.card = card_text.clone();
                        x.base = card_text.clone();
                        x.etag = t.clone();
                        if t.is_empty() {
                            let (t, data) = reread(c, &e.href)?;
                            x.etag = t;
                            x.card = data.clone();
                            x.base = data;
                        }
                        break;
                    }
                    // the server's changed it since we read it: read, merge, try once more
                    Err(Error::Http(412, _)) if attempt == 0 => {
                        let (t, data) = carddav::get(c, &e.href)?;
                        let (Some(local), Some(remote)) = (Card::parse(&card_text), Card::parse(&data)) else { break };
                        let m = merge::merge(Card::parse(&e.base).as_ref(), &local, &remote);
                        if !m.conflicts.is_empty() {
                            rep.conflicts += 1;
                        }
                        let x = &mut entries[i];
                        x.base = data.clone();
                        x.etag = t.clone();
                        if m.card == remote {
                            x.card = data;
                            x.dirty = false;
                            break;
                        }
                        card_text = m.card.write();
                        etag = t;
                    }
                    // gone from the server meanwhile: up again as new, next time
                    Err(Error::Http(404 | 410, _)) => {
                        let x = &mut entries[i];
                        x.href.clear();
                        x.etag.clear();
                        x.base.clear();
                        break;
                    }
                    Err(err) => return Err(err),
                }
            }
            wrote = true;
        }
        i += 1;
    }
    // cards POSTed with no Location in the answer: found by UID in a fresh listing
    if !unnamed.is_empty() {
        let items = carddav::list(c, &ab.url)?;
        let unknown: Vec<String> = items.iter().filter(|it| known(&it.href, entries).is_none()).map(|it| it.href.clone()).collect();
        for (href, etag, data) in carddav::fetch(c, &ab.url, &unknown)? {
            let uid = Card::parse(&data).and_then(|c| c.uid());
            if let Some(x) = entries.iter_mut().find(|x| x.href.is_empty() && uid.is_some() && Card::parse(&x.card).and_then(|c| c.uid()) == uid) {
                x.href = href;
                x.etag = etag;
                x.card = data.clone();
                x.base = data;
            }
        }
    }
    if wrote {
        // our own writes change the ctag: look again next time
        col.ctag.clear();
    }
    Ok(col)
}

/// a card read from the server, into the account's entries
#[allow(clippy::too_many_arguments)]
fn take_remote(account: &str, book: &str, is_default: bool, entries: &mut Vec<Entry>, href: &str, etag: &str, data: &str, rep: &mut Report) {
    let Some(rc) = Card::parse(data) else { return };
    let uid = rc.uid();
    let at = entries.iter().position(|e| mine(e, book, is_default) && !e.href.is_empty() && dav::same(&e.href, href)).or_else(|| {
        // our own upload that the server put elsewhere (or a POST whose answer was lost)
        uid.as_ref().and_then(|u| entries.iter().position(|e| mine(e, book, is_default) && e.href.is_empty() && Card::parse(&e.card).and_then(|c| c.uid()).as_ref() == Some(u)))
    });
    match at {
        Some(i) => {
            let e = &mut entries[i];
            e.href = href.to_string();
            e.book = book.to_string();
            if e.deleted {
                // changed on the server after the phone deleted it: it comes back
                e.deleted = false;
                e.dirty = false;
                e.card = data.to_string();
            } else if e.dirty {
                let local = Card::parse(&e.card).unwrap_or_default();
                let m = merge::merge(Card::parse(&e.base).as_ref(), &local, &rc);
                if !m.conflicts.is_empty() {
                    rep.conflicts += 1;
                }
                e.dirty = m.card != rc;
                e.card = if e.dirty { m.card.write() } else { data.to_string() };
            } else {
                e.card = data.to_string();
            }
            e.base = data.to_string();
            e.etag = etag.to_string();
            rep.down += 1;
        }
        None => {
            let ids: Vec<String> = entries.iter().map(|e| e.id.clone()).collect();
            let id = fresh_id(uid, account, &|x| ids.iter().any(|i| i == x));
            entries.push(Entry { id, card: data.into(), account: account.into(), book: book.into(), href: href.into(), etag: etag.into(), base: data.into(), ..Default::default() });
            rep.down += 1;
        }
    }
}

/// an account's address books, and their contacts synced (on copies); the new entries and
/// collections
pub fn sync_entries(c: &Client, a: &Account, mut entries: Vec<Entry>, prev: &[Collection], rep: &mut Report) -> dav::Result<(Vec<Entry>, Vec<Collection>)> {
    let start = a.carddav_url();
    let home = carddav::home(c, &start)?;
    let mut books = carddav::books(c, &home)?;
    if books.is_empty() {
        // a server with none yet (a new Radicale user): one called Contacts
        let url = dav::join(&home, "contacts/");
        carddav::make_book(c, &url, "Contacts").map_err(|e| Error::Other(format!("this account has no address book and didn't let one be made: {e}")))?;
        books = carddav::books(c, &home)?;
    }
    let def = pick_default(&books);
    let mut cols = Vec::new();
    for (i, ab) in books.iter().enumerate() {
        let p = prev.iter().find(|p| dav::same(&p.url, &ab.url));
        cols.push(sync_book(c, &a.id, ab, p, Some(i) == def, &mut entries, rep)?);
    }
    // address books gone from the server: their contacts go, except changes not yet sent, which
    // go to the default one as new
    let def_url = def.map(|i| books[i].url.clone()).unwrap_or_default();
    entries.retain_mut(|e| {
        if e.book.is_empty() || books.iter().any(|b| dav::same(&b.url, &e.book)) {
            return true;
        }
        if e.dirty && !e.deleted && !def_url.is_empty() {
            e.book = def_url.clone();
            e.href.clear();
            e.etag.clear();
            e.base.clear();
            return true;
        }
        false
    });
    Ok((entries, cols))
}

/// sync one account: copy, talk to the server, put the result back
pub fn sync_account(a: &Account, accounts_dir: &Path, data_dir: &Path) -> Result<Report, String> {
    let auth = Auth::of(a, accounts_dir)?;
    let (since, entries, prev) = {
        let _l = Lock::take(data_dir, "lock").map_err(|e| e.to_string())?;
        let b = Book::load(data_dir);
        let since = now_ms();
        (since, b.entries.iter().filter(|e| e.account == a.id).cloned().collect::<Vec<_>>(), b.collections.iter().filter(|c| c.account == a.id).cloned().collect::<Vec<_>>())
    };
    let copied: Vec<String> = entries.iter().map(|e| e.id.clone()).collect();
    let mut rep = Report::default();
    let mut r = auth.client(false).and_then(|c| sync_entries(&c, a, entries.clone(), &prev, &mut rep).map_err(|e| e.to_string()));
    // Google refused the token: refreshed, once more
    if matches!(&r, Err(e) if e.starts_with("Sign-in refused")) && matches!(auth, Auth::Google(..)) {
        rep = Report::default();
        r = auth.client(true).and_then(|c| sync_entries(&c, a, entries, &prev, &mut rep).map_err(|e| e.to_string()));
    }
    match r {
        Ok((synced, cols)) => {
            let state = SyncState { account: a.id.clone(), ok_at: now(), error: String::new(), conflicts: rep.conflicts };
            Book::update(data_dir, |b| b.commit(&a.id, synced, &copied, cols, state, since)).map_err(|e| e.to_string())?;
            Ok(rep)
        }
        Err(e) => {
            let _ = Book::update(data_dir, |b| {
                let ok_at = b.sync_state(&a.id).map(|s| s.ok_at).unwrap_or(0);
                b.syncs.retain(|s| s.account != a.id);
                b.syncs.push(SyncState { account: a.id.clone(), ok_at, error: e.clone(), conflicts: 0 });
            });
            Err(e)
        }
    }
}

/// the accounts with Contacts on; contacts of accounts removed or turned off go from the phone
pub fn accounts(accounts_dir: &Path, data_dir: &Path) -> Vec<Account> {
    let all = Accounts::load(accounts_dir);
    let using = all.using(Service::Contacts);
    let b = Book::load(data_dir);
    let gone: Vec<String> = b.entries.iter().map(|e| e.account.clone()).chain(b.collections.iter().map(|c| c.account.clone())).filter(|a| !a.is_empty() && !using.iter().any(|u| &u.id == a)).collect();
    if !gone.is_empty() {
        let _ = Book::update(data_dir, |b| {
            for g in &gone {
                b.forget_account(g);
            }
        });
    }
    using
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::carddav::mock::{ms, resp, serve};
    use crate::vcard::Edit;
    use std::sync::{Arc, Mutex};

    /// a tiny CardDAV server holding cards in memory, with ETags: enough for the whole cycle
    fn server() -> (String, Arc<Mutex<Vec<(String, String, u32)>>>) {
        let cards: Arc<Mutex<Vec<(String, String, u32)>>> = Arc::new(Mutex::new(Vec::new()));
        let c2 = cards.clone();
        let (base, _) = serve(move |r| {
            let mut cards = c2.lock().unwrap();
            let p = r.path.clone();
            match r.method.as_str() {
                "PROPFIND" if p == "/" => (207, vec![], ms(&resp("/", "<d:current-user-principal><d:href>/u/</d:href></d:current-user-principal>"))),
                "PROPFIND" if p == "/u/" && r.body.contains("addressbook-home-set") => (207, vec![], ms(&resp("/u/", "<card:addressbook-home-set><d:href>/u/</d:href></card:addressbook-home-set>"))),
                "PROPFIND" if p == "/u/" => (207, vec![], ms(&format!("{}{}", resp("/u/", "<d:resourcetype><d:collection/></d:resourcetype>"), resp("/u/ab/", "<d:resourcetype><d:collection/><card:addressbook/></d:resourcetype><d:displayname>Contacts</d:displayname>")))),
                "PROPFIND" if p == "/u/ab/" => {
                    let mut x = resp("/u/ab/", "<d:resourcetype><d:collection/><card:addressbook/></d:resourcetype>");
                    for (h, _, v) in cards.iter() {
                        x.push_str(&resp(h, &format!("<d:getetag>\"{v}\"</d:getetag>")));
                    }
                    (207, vec![], ms(&x))
                }
                "REPORT" => {
                    let mut x = String::new();
                    for (h, d, v) in cards.iter().filter(|(h, _, _)| r.body.contains(&format!("<d:href>{h}</d:href>"))) {
                        x.push_str(&resp(h, &format!("<d:getetag>\"{v}\"</d:getetag><card:address-data>{d}</card:address-data>")));
                    }
                    (207, vec![], ms(&x))
                }
                "PUT" => {
                    let at = cards.iter().position(|(h, _, _)| *h == p);
                    match (at, r.header("if-none-match"), r.header("if-match")) {
                        (Some(_), Some(_), _) => (412, vec![], String::new()),
                        (None, _, Some(_)) => (404, vec![], String::new()),
                        (Some(i), _, Some(m)) if m != format!("\"{}\"", cards[i].2) => (412, vec![], String::new()),
                        (Some(i), _, _) => {
                            cards[i].1 = r.body.clone();
                            cards[i].2 += 1;
                            (204, vec![("ETag".into(), format!("\"{}\"", cards[i].2))], String::new())
                        }
                        (None, _, _) => {
                            cards.push((p.clone(), r.body.clone(), 1));
                            (201, vec![("ETag".into(), "\"1\"".into())], String::new())
                        }
                    }
                }
                "GET" => match cards.iter().find(|(h, _, _)| *h == p) {
                    Some((_, d, v)) => (200, vec![("ETag".into(), format!("\"{v}\""))], d.clone()),
                    None => (404, vec![], String::new()),
                },
                "DELETE" => {
                    let at = cards.iter().position(|(h, _, _)| *h == p);
                    match at {
                        Some(i) if r.header("if-match").is_some_and(|m| m != format!("\"{}\"", cards[i].2)) => (412, vec![], String::new()),
                        Some(i) => {
                            cards.remove(i);
                            (204, vec![], String::new())
                        }
                        None => (404, vec![], String::new()),
                    }
                }
                _ => (404, vec![], String::new()),
            }
        });
        (base, cards)
    }

    fn acct(base: &str) -> Account {
        let mut a = Account::preset(Kind::Caldav, "u");
        a.id = "acc".into();
        a.dav.url = format!("{base}/");
        a
    }

    fn edit(given: &str, tel: &str) -> Edit {
        Edit { given: given.into(), family: "Test".into(), tels: vec![(tel.into(), "Mobile".into())], ..Default::default() }
    }

    fn run(c: &Client, a: &Account, b: &mut Book) -> Report {
        let mut rep = Report::default();
        let since = now_ms();
        let entries: Vec<Entry> = b.entries.iter().filter(|e| e.account == a.id).cloned().collect();
        let copied: Vec<String> = entries.iter().map(|e| e.id.clone()).collect();
        let prev: Vec<Collection> = b.collections.clone();
        let (synced, cols) = sync_entries(c, a, entries, &prev, &mut rep).unwrap();
        b.commit(&a.id, synced, &copied, cols, SyncState::default(), since);
        rep
    }

    #[test]
    fn full_cycle() {
        let (base, cards) = server();
        let a = acct(&base);
        let c = Client::new("u", "p");
        let mut b = Book::default();
        // up: two new contacts
        let ann = b.add("acc", &edit("Ann", "5550100001"));
        let bo = b.add("acc", &edit("Bo", "5550100002"));
        let r = run(&c, &a, &mut b);
        assert_eq!(r.up, 2);
        assert_eq!(cards.lock().unwrap().len(), 2);
        assert!(b.entries.iter().all(|e| !e.dirty && e.href.starts_with(&base) && e.etag == "\"1\""));
        // nothing changed: nothing sent
        assert_eq!(run(&c, &a, &mut b), Report::default());
        // down: another client adds one and changes Bo
        {
            let mut cs = cards.lock().unwrap();
            cs.push(("/u/ab/new.vcf".into(), "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:NEW\r\nFN:Cy Other\r\nTEL:5550100003\r\nEND:VCARD\r\n".into(), 1));
            let i = cs.iter().position(|(_, d, _)| d.contains("FN:Bo Test")).unwrap();
            cs[i].1 = cs[i].1.replace("FN:Bo Test", "FN:Bo Renamed");
            cs[i].2 += 1;
        }
        let r = run(&c, &a, &mut b);
        assert_eq!(r.down, 2);
        let names: Vec<String> = b.contacts().iter().map(|c| c.name.clone()).collect();
        assert_eq!(names, ["Ann Test", "Bo Renamed", "Cy Other"]);
        assert!(b.get("NEW").is_some());
        // both sides: the phone adds a number to Ann, the server changes her note
        let mut e = b.get(&ann).unwrap().parsed().unwrap().edit();
        e.tels.push(("5550100009".into(), "Work".into()));
        b.edit(&ann, &e);
        {
            let mut cs = cards.lock().unwrap();
            let i = cs.iter().position(|(_, d, _)| d.contains("FN:Ann Test")).unwrap();
            cs[i].1 = cs[i].1.replace("END:VCARD", "NOTE:from the server\r\nEND:VCARD");
            cs[i].2 += 1;
        }
        let r = run(&c, &a, &mut b);
        assert_eq!((r.down, r.up), (1, 1));
        let annc = b.get(&ann).unwrap().parsed().unwrap();
        assert_eq!(annc.tels().len(), 2);
        assert_eq!(annc.note().as_deref(), Some("from the server"));
        assert!(cards.lock().unwrap().iter().any(|(_, d, _)| d.contains("5550100009") && d.contains("from the server")));
        // delete both ways: the phone deletes Bo; the server deletes Cy
        b.delete(&bo);
        cards.lock().unwrap().retain(|(h, _, _)| h != "/u/ab/new.vcf");
        let r = run(&c, &a, &mut b);
        assert_eq!(r.deleted, 2);
        assert_eq!(b.contacts().iter().map(|c| c.name.clone()).collect::<Vec<_>>(), ["Ann Test"]);
        assert_eq!(cards.lock().unwrap().len(), 1);
        assert!(b.entries.len() == 1);
    }

    #[test]
    fn deleted_there_edited_here_comes_back() {
        let (base, cards) = server();
        let a = acct(&base);
        let c = Client::new("u", "p");
        let mut b = Book::default();
        let d = b.add("acc", &edit("Di", "5550100004"));
        run(&c, &a, &mut b);
        cards.lock().unwrap().clear();
        let mut e = b.get(&d).unwrap().parsed().unwrap().edit();
        e.note = "kept".into();
        b.edit(&d, &e);
        run(&c, &a, &mut b);
        assert_eq!(cards.lock().unwrap().len(), 1);
        assert!(cards.lock().unwrap()[0].1.contains("NOTE:kept"));
        // and the other way: deleted here, changed there: it comes back
        b.delete(&d);
        {
            let mut cs = cards.lock().unwrap();
            cs[0].1 = cs[0].1.replace("NOTE:kept", "NOTE:changed there");
            cs[0].2 += 1;
        }
        run(&c, &a, &mut b);
        assert_eq!(b.contacts().len(), 1);
        assert_eq!(b.contacts()[0].card.note().as_deref(), Some("changed there"));
    }

    #[test]
    fn defaults_and_ids() {
        let ab = |u: &str, n: &str, w: bool| AddressBook { url: u.into(), name: n.into(), writable: w, ..Default::default() };
        assert_eq!(pick_default(&[ab("https://x/ro/", "Shared", false), ab("https://x/card/", "card", true)]), Some(1));
        assert_eq!(pick_default(&[ab("https://x/a/", "A", true), ab("https://x/b/", "Contacts", true)]), Some(1));
        assert_eq!(pick_default(&[ab("https://x/a/", "A", false)]), None);
        assert_eq!(fresh_id(Some("U".into()), "acc", &|x| x == "U"), "U#acc");
        assert_eq!(fresh_id(Some("U".into()), "acc", &|_| false), "U");
    }
}
