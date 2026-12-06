//! An account's worker: a thread that takes jobs (list the folders, refresh a folder, fetch older
//! messages, open, flag, move, delete, send) one at a time and answers each, keeping the copy on
//! the phone (store.rs) up to date as it goes. An IMAP account keeps its session open between
//! jobs and opens it again once if it has dropped; POP3 gets a session per job (a POP3 server
//! locks the mailbox while one is open, and shows new mail only to a new one); SMTP a session per
//! message sent.

use crate::account::{Account, Kind, Secrets};
use crate::imap::{self, Folder, Special};
use crate::mime;
use crate::net::{Auth, Error, Result};
use crate::store::{Cache, FolderCache};
use crate::{google, pop3, smtp};
use std::{path::PathBuf, sync::mpsc};

/// messages fetched at a time
pub const PAGE: u32 = 50;
/// a folder's copy keeps at most this many summaries
pub const KEEP: usize = 1000;
/// folders whose counts are asked for (STATUS) each time the list is fetched
pub const STATUS_FOLDERS: usize = 40;

#[derive(Debug, Clone, PartialEq)]
pub enum Job {
    Folders,
    Refresh(String),
    Older(String),
    Open { folder: String, key: String },
    Flag { folder: String, key: String, flag: &'static str, on: bool },
    Move { folder: String, key: String, to: String },
    Delete { folder: String, key: String },
    Send { raw: Vec<u8>, from: String, rcpts: Vec<String> },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Done {
    Folders(Vec<Folder>),
    Listed(String, FolderCache),
    Opened { folder: String, key: String, raw: Vec<u8> },
    Changed,
    /// sent; kept in Sent (or why not)
    Sent(std::result::Result<(), String>),
}

#[derive(Debug)]
pub struct Reply {
    pub account: String,
    pub job: Job,
    pub result: Result<Done>,
}

/// where the secret comes from: the config directory (a password in secrets.json, a Google
/// token), or given (checking an account before it's saved; tests)
#[derive(Clone)]
pub enum Creds {
    Config(PathBuf),
    Fixed(Auth),
}

pub fn auth(acct: &Account, creds: &Creds, smtp: bool) -> Result<Auth> {
    let user = if smtp { &acct.smtp.user } else { &acct.incoming.user };
    let user = if user.is_empty() { acct.email.clone() } else { user.clone() };
    match creds {
        Creds::Fixed(Auth::Password { pass, .. }) => Ok(Auth::Password { user, pass: pass.clone() }),
        Creds::Fixed(Auth::OAuth { token, .. }) => Ok(Auth::OAuth { user, token: token.clone() }),
        Creds::Config(dir) => {
            if acct.kind == Kind::Google {
                if google::Token::load(dir, &acct.id).is_some_and(|t| !t.has(crate::account::Service::Mail)) {
                    return Err(Error::Auth("this Google sign-in doesn't allow mail: sign in again in Accounts".into()));
                }
                let token = google::access_token(dir, &acct.id, google::TOKEN_URL).map_err(|e| match e {
                    google::Error::Offline(m) => Error::Offline(m),
                    google::Error::SignedOut(m) => Error::Auth(m),
                    google::Error::Http(c, m) => Error::Server(format!("Google said {c}: {m}")),
                    google::Error::Other(m) => Error::Other(m),
                })?;
                Ok(Auth::OAuth { user, token })
            } else {
                let s = Secrets::load(dir);
                let pass = s.get(&acct.id).ok_or_else(|| Error::Auth("no password saved".into()))?;
                Ok(Auth::Password { user, pass: pass.to_string() })
            }
        }
    }
}

fn now() -> i64 {
    jiff::Timestamp::now().as_second()
}

fn uid_of(key: &str) -> Result<u32> {
    key.parse().map_err(|_| Error::Other(format!("not a message id: {key}")))
}

pub struct Engine {
    pub acct: Account,
    creds: Creds,
    cache: Cache,
    imap: Option<imap::Session>,
}

impl Engine {
    pub fn new(acct: Account, creds: Creds, cache: Cache) -> Engine {
        Engine { acct, creds, cache, imap: None }
    }

    fn id(&self) -> String {
        self.acct.id.clone()
    }

    fn imap(&mut self) -> Result<&mut imap::Session> {
        if self.imap.is_none() {
            let a = auth(&self.acct, &self.creds, false)?;
            let s = &self.acct.incoming;
            self.imap = Some(imap::Session::connect(&s.host, s.port, s.security, &a)?);
        }
        Ok(self.imap.as_mut().unwrap())
    }

    fn pop(&self) -> Result<pop3::Session> {
        let a = auth(&self.acct, &self.creds, false)?;
        let s = &self.acct.incoming;
        pop3::Session::connect(&s.host, s.port, s.security, &a)
    }

    /// do a job; an IMAP session that had dropped is opened again once
    pub fn run(&mut self, job: &Job) -> Result<Done> {
        let had = self.imap.is_some();
        let r = self.try_run(job);
        match r {
            Err(Error::Offline(_)) if had && !self.acct.is_pop() && !matches!(job, Job::Send { .. }) => {
                self.imap = None;
                let r = self.try_run(job);
                if r.is_err() {
                    self.imap = None;
                }
                r
            }
            Err(e @ (Error::Offline(_) | Error::Auth(_) | Error::Protocol(_))) => {
                self.imap = None;
                Err(e)
            }
            r => r,
        }
    }

    pub fn close(&mut self) {
        if let Some(s) = self.imap.take() {
            s.logout();
        }
    }

    fn try_run(&mut self, job: &Job) -> Result<Done> {
        if let Job::Send { raw, from, rcpts } = job {
            return self.send(raw, from, rcpts);
        }
        if self.acct.is_pop() { self.run_pop(job) } else { self.run_imap(job) }
    }

    fn run_imap(&mut self, job: &Job) -> Result<Done> {
        let id = self.id();
        let cache = self.cache.clone();
        match job {
            Job::Folders => {
                let f = self.imap()?.folders(STATUS_FOLDERS)?;
                cache.save_folders(&id, &f);
                Ok(Done::Folders(f))
            }
            Job::Refresh(folder) => {
                let s = self.imap()?;
                let sel = s.select(folder)?;
                let mut c = cache.folder(&id, folder);
                if c.uidvalidity != sel.uidvalidity {
                    c = FolderCache { uidvalidity: sel.uidvalidity, ..Default::default() };
                }
                let lo = sel.exists.saturating_sub(PAGE - 1).max(1);
                let fetched = s.summaries(lo, sel.exists)?;
                c.merge_newest(fetched);
                c.messages.truncate(KEEP);
                c.exists = sel.exists;
                c.updated = now();
                cache.save_folder(&id, folder, &c);
                Ok(Done::Listed(folder.clone(), c))
            }
            Job::Older(folder) => {
                let s = self.imap()?;
                let sel = s.select(folder)?;
                let mut c = cache.folder(&id, folder);
                let hi = sel.exists.saturating_sub(c.messages.len() as u32);
                let lo = hi.saturating_sub(PAGE - 1).max(1);
                let fetched = s.summaries(lo, hi)?;
                c.merge_older(fetched);
                c.exists = sel.exists;
                cache.save_folder(&id, folder, &c);
                Ok(Done::Listed(folder.clone(), c))
            }
            Job::Open { folder, key } => {
                let raw = self.imap()?.message(folder, uid_of(key)?)?;
                cache.save_body(&id, folder, key, &raw);
                Ok(Done::Opened { folder: folder.clone(), key: key.clone(), raw })
            }
            Job::Flag { folder, key, flag, on } => {
                self.imap()?.flag(folder, uid_of(key)?, flag, *on)?;
                cache.update_folder(&id, folder, |c| {
                    if let Some(m) = c.find_mut(key) {
                        set_flag(m, flag, *on);
                    }
                });
                Ok(Done::Changed)
            }
            Job::Move { folder, key, to } => {
                self.imap()?.move_to(folder, uid_of(key)?, to)?;
                self.forget(folder, key);
                Ok(Done::Changed)
            }
            Job::Delete { folder, key } => {
                self.imap()?.delete(folder, uid_of(key)?)?;
                self.forget(folder, key);
                Ok(Done::Changed)
            }
            Job::Send { .. } => unreachable!(),
        }
    }

    fn forget(&self, folder: &str, key: &str) {
        let id = self.id();
        self.cache.update_folder(&id, folder, |c| {
            c.messages.retain(|m| m.key != key);
            c.exists = c.exists.saturating_sub(1);
        });
        self.cache.drop_body(&id, folder, key);
    }

    fn run_pop(&mut self, job: &Job) -> Result<Done> {
        let id = self.id();
        let cache = self.cache.clone();
        match job {
            Job::Folders => {
                let c = cache.folder(&id, "INBOX");
                let f = vec![Folder {
                    name: "INBOX".into(),
                    display: "Inbox".into(),
                    special: Some(Special::Inbox),
                    noselect: false,
                    total: Some(c.exists),
                    unseen: Some(c.unseen() as u32),
                }];
                cache.save_folders(&id, &f);
                Ok(Done::Folders(f))
            }
            Job::Refresh(folder) | Job::Older(folder) => {
                let older = matches!(job, Job::Older(_));
                let mut p = self.pop()?;
                let ids = p.uidl()?;
                let mut c = cache.folder(&id, folder);
                // gone from the server: gone here; the rest numbered as the server numbers them now
                let num: std::collections::HashMap<&str, u32> = ids.iter().map(|(n, u)| (u.as_str(), *n)).collect();
                c.messages.retain(|m| num.contains_key(m.key.as_str()));
                for m in c.messages.iter_mut() {
                    m.uid = num[m.key.as_str()];
                }
                let have: std::collections::HashSet<String> = c.messages.iter().map(|m| m.key.clone()).collect();
                // new ones (newest first), or, for older, those below the oldest here
                let oldest = c.messages.iter().map(|m| m.uid).min().unwrap_or(u32::MAX);
                let want: Vec<(u32, String)> = ids
                    .iter()
                    .rev()
                    .filter(|(n, u)| !have.contains(u) && (!older || *n < oldest))
                    .take(PAGE as usize)
                    .cloned()
                    .collect();
                let sizes: std::collections::HashMap<u32, u64> = p.list()?.into_iter().collect();
                for (n, u) in want {
                    let mut s = mime::summary(&p.top(n)?);
                    s.key = u;
                    s.uid = n;
                    s.size = sizes.get(&n).copied().unwrap_or(0);
                    c.messages.push(s);
                }
                let _ = p.quit();
                c.messages.sort_by(|a, b| b.uid.cmp(&a.uid));
                c.messages.truncate(KEEP);
                c.exists = ids.len() as u32;
                c.updated = now();
                cache.save_folder(&id, folder, &c);
                Ok(Done::Listed(folder.clone(), c))
            }
            Job::Open { folder, key } => {
                let mut p = self.pop()?;
                let n = p.uidl()?.into_iter().find(|(_, u)| u == key).map(|x| x.0).ok_or_else(|| Error::Server("the message is gone from the server".into()))?;
                let raw = p.retr(n)?;
                let _ = p.quit();
                cache.save_body(&id, folder, key, &raw);
                Ok(Done::Opened { folder: folder.clone(), key: key.clone(), raw })
            }
            Job::Flag { folder, key, flag, on } => {
                // POP3 keeps no flags: they're the phone's
                cache.update_folder(&id, folder, |c| {
                    if let Some(m) = c.find_mut(key) {
                        set_flag(m, flag, *on);
                    }
                });
                Ok(Done::Changed)
            }
            Job::Delete { folder, key } => {
                let mut p = self.pop()?;
                if let Some((n, _)) = p.uidl()?.into_iter().find(|(_, u)| u == key) {
                    p.dele(n)?;
                }
                p.quit()?;
                self.forget(folder, key);
                Ok(Done::Changed)
            }
            Job::Move { .. } => Err(Error::Other("POP3 has no folders to move to".into())),
            Job::Send { .. } => unreachable!(),
        }
    }

    fn send(&mut self, raw: &[u8], from: &str, rcpts: &[String]) -> Result<Done> {
        let a = auth(&self.acct, &self.creds, true)?;
        let s = &self.acct.smtp;
        let mut ses = smtp::Session::connect(&s.host, s.port, s.security, &a)?;
        ses.send(from, rcpts, raw)?;
        ses.quit();
        if !self.acct.save_sent || self.acct.is_pop() {
            return Ok(Done::Sent(Ok(())));
        }
        let sent = self.cache.folders(&self.acct.id).into_iter().find(|f| f.special == Some(Special::Sent)).map(|f| f.name);
        let kept = match sent {
            None => Err("no Sent folder".to_string()),
            Some(name) => {
                let r = self.imap().and_then(|s| s.append(&name, "\\Seen", raw));
                if matches!(r, Err(Error::Offline(_))) {
                    self.imap = None;
                }
                r.map_err(|e| e.to_string())
            }
        };
        Ok(Done::Sent(kept))
    }
}

pub fn set_flag(m: &mut mime::Summary, flag: &str, on: bool) {
    match flag {
        "\\Seen" => m.seen = on,
        "\\Flagged" => m.flagged = on,
        "\\Answered" => m.answered = on,
        _ => {}
    }
}

/// sign in to both servers (an account being set up): nothing is fetched or sent
pub fn check(acct: &Account, creds: &Creds) -> Result<()> {
    let a = auth(acct, creds, false)?;
    let s = &acct.incoming;
    if acct.is_pop() {
        pop3::Session::connect(&s.host, s.port, s.security, &a)?.quit()?;
    } else {
        imap::Session::connect(&s.host, s.port, s.security, &a)?.logout();
    }
    let a = auth(acct, creds, true)?;
    let s = &acct.smtp;
    smtp::Session::connect(&s.host, s.port, s.security, &a).map_err(|e| match e {
        Error::Offline(m) => Error::Offline(format!("sending server: {m}")),
        Error::Auth(m) => Error::Auth(format!("sending server: {m}")),
        e => e,
    })?.quit();
    Ok(())
}

/// an account's worker thread: jobs in, replies out; it ends when the job sender is dropped
pub fn spawn(acct: Account, creds: Creds, cache: Cache, out: mpsc::Sender<Reply>) -> mpsc::Sender<Job> {
    let (tx, rx) = mpsc::channel::<Job>();
    std::thread::Builder::new()
        .name(format!("mail-{}", acct.id))
        .spawn(move || {
            let mut e = Engine::new(acct, creds, cache);
            while let Ok(job) = rx.recv() {
                let result = e.run(&job);
                if out.send(Reply { account: e.acct.id.clone(), job, result }).is_err() {
                    break;
                }
            }
            e.close();
        })
        .expect("thread");
    tx
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::{Security, testing::serve};

    fn s(x: &str) -> String {
        x.to_string()
    }

    fn cache(name: &str) -> Cache {
        let d = std::env::temp_dir().join(format!("titan-mail-sync-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        Cache::new(d)
    }

    fn account(kind: Kind, port: u16) -> Account {
        let mut a = Account::preset(kind, "me@example.com");
        a.incoming.host = "127.0.0.1".into();
        a.incoming.port = port;
        a.incoming.security = Security::None;
        a
    }

    #[test]
    fn pop_refresh_keeps_new_and_drops_gone() {
        let c = cache("pop");
        let a = account(Kind::Pop, 0);
        // the phone has "old" (gone from the server now) and "b"
        c.save_folder(&a.id, "INBOX", &FolderCache { messages: vec![mime::Summary { key: s("b"), uid: 2, seen: true, ..Default::default() }, mime::Summary { key: s("old"), uid: 1, ..Default::default() }], ..Default::default() });
        let (port, h) = serve(vec![
            ("S", s("+OK\r\n")),
            ("C", s("USER me@example.com")),
            ("S", s("+OK\r\n")),
            ("C", s("PASS pw")),
            ("S", s("+OK\r\n")),
            ("C", s("UIDL")),
            ("S", s("+OK\r\n1 b\r\n2 c\r\n.\r\n")),
            ("C", s("LIST")),
            ("S", s("+OK\r\n1 10\r\n2 20\r\n.\r\n")),
            ("C", s("TOP 2 0")),
            ("S", s("+OK\r\nFrom: C <c@x>\r\nSubject: new\r\n\r\n.\r\n")),
            ("C", s("QUIT")),
            ("S", s("+OK\r\n")),
        ]);
        let mut a = a;
        a.incoming.port = port;
        let mut e = Engine::new(a.clone(), Creds::Fixed(Auth::Password { user: String::new(), pass: s("pw") }), c.clone());
        let Done::Listed(_, fc) = e.run(&Job::Refresh(s("INBOX"))).unwrap() else { panic!() };
        h.join().unwrap().unwrap();
        assert_eq!(fc.messages.iter().map(|m| (m.key.as_str(), m.uid, m.seen)).collect::<Vec<_>>(), [("c", 2, false), ("b", 1, true)]);
        assert_eq!((fc.messages[0].subject.as_str(), fc.messages[0].size, fc.exists), ("new", 20, 2));
        assert_eq!(c.folder(&a.id, "INBOX"), fc);
        // a flag is the phone's own
        e.run(&Job::Flag { folder: s("INBOX"), key: s("c"), flag: "\\Seen", on: true }).unwrap();
        assert!(c.folder(&a.id, "INBOX").messages[0].seen);
        let _ = std::fs::remove_dir_all(&c.root);
    }

    #[test]
    fn imap_session_reopened_after_a_drop() {
        let c = cache("imap");
        // first server: signs in, lists, then drops the connection on the next command
        let (port, h) = serve(vec![
            ("S", s("* OK\r\n")),
            ("C", s("T1 CAPABILITY")),
            ("S", s("* CAPABILITY IMAP4rev1\r\nT1 OK\r\n")),
            ("C", s("T2 LOGIN")),
            ("S", s("T2 OK\r\n")),
            ("C", s("T3 CAPABILITY")),
            ("S", s("* CAPABILITY IMAP4rev1\r\nT3 OK\r\n")),
            ("C", s("T4 LIST")),
            ("S", s("* LIST () \"/\" INBOX\r\n* LIST (\\Sent) \"/\" Sent\r\nT4 OK\r\n")),
            ("C", s("T5 STATUS \"INBOX\"")),
            ("S", s("* STATUS INBOX (MESSAGES 0 UNSEEN 0)\r\nT5 OK\r\n")),
            ("C", s("T6 STATUS \"Sent\"")),
            ("S", s("* STATUS Sent (MESSAGES 0 UNSEEN 0)\r\nT6 OK\r\n")),
        ]);
        let mut a = account(Kind::Imap, port);
        let mut e = Engine::new(a.clone(), Creds::Fixed(Auth::Password { user: String::new(), pass: s("pw") }), c.clone());
        let Done::Folders(f) = e.run(&Job::Folders).unwrap() else { panic!() };
        assert_eq!(f.len(), 2);
        h.join().unwrap().unwrap();
        // the server's gone; a second one answers on another port
        let (port2, h2) = serve(vec![
            ("S", s("* OK\r\n")),
            ("C", s("T1 CAPABILITY")),
            ("S", s("* CAPABILITY IMAP4rev1\r\nT1 OK\r\n")),
            ("C", s("T2 LOGIN")),
            ("S", s("T2 OK\r\n")),
            ("C", s("T3 CAPABILITY")),
            ("S", s("* CAPABILITY IMAP4rev1\r\nT3 OK\r\n")),
            ("C", s("T4 SELECT \"INBOX\"")),
            ("S", s("* 0 EXISTS\r\n* OK [UIDVALIDITY 5] x\r\nT4 OK\r\n")),
        ]);
        a.incoming.port = port2;
        e.acct = a.clone();
        let Done::Listed(_, fc) = e.run(&Job::Refresh(s("INBOX"))).unwrap() else { panic!() };
        assert_eq!((fc.uidvalidity, fc.exists, fc.messages.len()), (5, 0, 0));
        h2.join().unwrap().unwrap();
        let _ = std::fs::remove_dir_all(&c.root);
    }

    #[test]
    fn send_keeps_a_copy_in_sent() {
        let c = cache("send");
        let (iport, ih) = serve(vec![
            ("S", s("* OK\r\n")),
            ("C", s("T1 CAPABILITY")),
            ("S", s("* CAPABILITY IMAP4rev1\r\nT1 OK\r\n")),
            ("C", s("T2 LOGIN")),
            ("S", s("T2 OK\r\n")),
            ("C", s("T3 CAPABILITY")),
            ("S", s("* CAPABILITY IMAP4rev1\r\nT3 OK\r\n")),
            ("C", s("T4 APPEND \"Sent Items\" (\\Seen) {15}")),
            ("S", s("+ ok\r\n")),
            ("C", s("Subject: hi")),
            ("C", s("")),
            ("S", s("T4 OK\r\n")),
        ]);
        let (sport, sh) = serve(vec![
            ("S", s("220 hi\r\n")),
            ("C", s("EHLO")),
            ("S", s("250 hi\r\n")),
            ("C", s("MAIL FROM:<me@example.com>")),
            ("S", s("250 ok\r\n")),
            ("C", s("RCPT TO:<you@example.com>")),
            ("S", s("250 ok\r\n")),
            ("C", s("DATA")),
            ("S", s("354 go\r\n")),
            ("C", s("Subject: hi")),
            ("C", s("")),
            ("C", s(".")),
            ("S", s("250 ok\r\n")),
            ("C", s("QUIT")),
            ("S", s("221 bye\r\n")),
        ]);
        let mut a = account(Kind::Imap, iport);
        a.smtp.host = "127.0.0.1".into();
        a.smtp.port = sport;
        a.smtp.security = Security::None;
        c.save_folders(&a.id, &[Folder { name: s("Sent Items"), display: s("Sent Items"), special: Some(Special::Sent), noselect: false, total: None, unseen: None }]);
        let mut e = Engine::new(a, Creds::Fixed(Auth::Password { user: String::new(), pass: s("pw") }), c.clone());
        let r = e.run(&Job::Send { raw: b"Subject: hi\r\n\r\n".to_vec(), from: s("me@example.com"), rcpts: vec![s("you@example.com")] }).unwrap();
        assert_eq!(r, Done::Sent(Ok(())));
        sh.join().unwrap().unwrap();
        ih.join().unwrap().unwrap();
        let _ = std::fs::remove_dir_all(&c.root);
    }

    #[test]
    fn worker_thread_answers() {
        let c = cache("worker");
        let (port, h) = serve(vec![("S", s("+OK\r\n")), ("C", s("USER")), ("S", s("-ERR no\r\n"))]);
        let a = account(Kind::Pop, port);
        let (otx, orx) = mpsc::channel();
        let jobs = spawn(a.clone(), Creds::Fixed(Auth::Password { user: String::new(), pass: s("pw") }), c.clone(), otx);
        jobs.send(Job::Refresh(s("INBOX"))).unwrap();
        let r = orx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        assert_eq!((r.account.as_str(), &r.job), (a.id.as_str(), &Job::Refresh(s("INBOX"))));
        assert_eq!(r.result.unwrap_err(), Error::Auth("no".into()));
        h.join().unwrap().unwrap();
        let _ = std::fs::remove_dir_all(&c.root);
    }
}
