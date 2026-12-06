//! A source's sync on its own thread: the window sends a copy of the notes, the worker signs in
//! (a password, or Mail's Google sign-in), syncs, and sends back what the notes are now. A sync
//! is one connection, closed at the end.

use crate::davnotes::DavNotes;
use crate::imapnotes::ImapNotes;
use crate::merge::{self, Report};
use crate::note::Book;
use std::{
    path::PathBuf,
    sync::mpsc::{self, Receiver, Sender},
};
use titan_account::account::{Account, Kind, NotesSource, Secrets};
use titan_mail::sync::Creds;

pub struct Job {
    pub book: Book,
    /// when the copy was taken (Unix seconds): changes on the phone since then win
    pub since: i64,
}

pub struct Done {
    pub source: String,
    pub since: i64,
    pub result: Result<(Book, Report), String>,
}

/// where an account keeps its notes
pub fn source_of(a: &Account) -> Option<NotesSource> {
    a.notes_in()
}

fn run(acct: &Account, dir: &PathBuf, mut book: Book) -> Result<(Book, Report), String> {
    match source_of(acct) {
        Some(NotesSource::ImapFolder) => {
            let auth = titan_mail::sync::auth(acct, &Creds::Config(dir.clone()), false).map_err(|e| e.to_string())?;
            let mut be = ImapNotes::open(acct, &auth)?;
            // a new UIDVALIDITY: the UIDs on the phone mean nothing now; notes match by id
            if book.validity != 0 && book.validity != be.validity {
                for n in &mut book.notes {
                    if let Some(r) = n.remote.as_mut() {
                        r.key.clear();
                        r.version.clear();
                    }
                }
            }
            let rep = merge::sync(&mut book, &mut be);
            book.validity = be.validity;
            be.close();
            rep.map(|r| (book, r))
        }
        Some(NotesSource::Journal) => {
            if acct.dav.url.trim().is_empty() {
                return Err("this account has no CalDAV address: add it in Accounts".into());
            }
            let secrets = Secrets::load(dir);
            let pass = secrets.get(&acct.id).ok_or("no password saved: add it in Accounts")?;
            let mut be = DavNotes::open(&acct.dav.url, &acct.dav_user(), pass)?;
            merge::sync(&mut book, &mut be).map(|r| (book, r))
        }
        Some(NotesSource::Keep) => Err(if acct.kind == Kind::Google {
            "Google Keep's API serves Google Workspace accounts only. In Accounts, choose this account's mail folder for notes instead (Gmail's \u{201c}Notes\u{201d} label).".into()
        } else {
            "Google Keep is for Google accounts".into()
        }),
        None => Err("this account can't keep notes".into()),
    }
}

/// a worker for one account; its answers go to `done`
pub fn spawn(acct: Account, dir: PathBuf, done: Sender<Done>) -> Sender<Job> {
    let (tx, rx): (Sender<Job>, Receiver<Job>) = mpsc::channel();
    std::thread::Builder::new()
        .name(format!("notes-{}", acct.id))
        .spawn(move || {
            for job in rx {
                let result = run(&acct, &dir, job.book);
                if done.send(Done { source: acct.id.clone(), since: job.since, result }).is_err() {
                    return;
                }
            }
        })
        .expect("a thread");
    tx
}
