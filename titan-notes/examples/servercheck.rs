//! titan-notes against real servers: the local test servers of out/.mail-server.sh (Dovecot
//! IMAP with its own CA, Radicale CalDAV), test users only. In the build VM:
//!   sh /workspace/out/.mail-server.sh
//!   TITAN_MAIL_CA=/tmp/mailtest/ssl/ca.pem cargo run --example servercheck
//! Each backend: notes written on the phone go up, an edit and a deletion follow, a note made
//! elsewhere comes down, and a second phone (an empty book) gets exactly what the first has.

use titan_mail::{
    account::{Account, Kind, NotesSource, Security},
    imap::{self, Session},
    net::Auth,
};
use titan_notes::{
    davnotes::DavNotes,
    imapnotes::ImapNotes,
    merge::{self, Backend},
    note::{Book, Note},
};

const USER: &str = "alice@localhost";
const PASS: &str = "alice-test-pw";

fn texts(b: &Book) -> Vec<String> {
    let mut v: Vec<String> = b.shown().iter().map(|n| n.text.clone()).collect();
    v.sort();
    v
}

fn scenario(name: &str, open: &dyn Fn() -> Box<dyn Backend>, elsewhere: &dyn Fn(&str)) {
    let mut a = Book::default();
    a.notes.push(Note::new("Shopping\nmilk\neggs"));
    a.notes.push(Note::new("Ideas & plans <draft>\n\nfirst one"));
    let rep = merge::sync(&mut a, open().as_mut()).unwrap();
    println!("{name}: first sync: {}", rep.text());
    merge::sync(&mut a, open().as_mut()).unwrap();
    assert!(a.notes.iter().all(|n| n.remote.as_ref().is_some_and(|r| !r.key.is_empty())), "{name}: every note named");

    let shop = a.notes.iter().find(|n| n.title() == "Shopping").unwrap().id.clone();
    a.get_mut(&shop).unwrap().edit("Shopping\nmilk\neggs\nbread");
    let ideas = a.notes.iter().find(|n| n.title().starts_with("Ideas")).unwrap().id.clone();
    a.delete(&ideas);
    let rep = merge::sync(&mut a, open().as_mut()).unwrap();
    println!("{name}: edit and delete: {}", rep.text());
    merge::sync(&mut a, open().as_mut()).unwrap();

    elsewhere("Written elsewhere\nby another app");
    let rep = merge::sync(&mut a, open().as_mut()).unwrap();
    println!("{name}: a note from elsewhere: {}", rep.text());

    let mut b = Book::default();
    let rep = merge::sync(&mut b, open().as_mut()).unwrap();
    println!("{name}: a second phone: {}", rep.text());
    assert_eq!(texts(&a), texts(&b), "{name}: both phones the same");
    assert_eq!(texts(&a), vec!["Shopping\nmilk\neggs\nbread".to_string(), "Written elsewhere\nby another app".to_string()]);
    println!("{name}: OK, {:?}", texts(&b));
}

fn main() {
    // IMAP (Dovecot, TLS on 1993)
    let mut acct = Account::preset(Kind::Imap, USER);
    acct.incoming.host = "127.0.0.1".into();
    acct.incoming.port = 1993;
    acct.incoming.security = Security::Tls;
    acct.incoming.user = USER.into();
    acct.notes_source = Some(NotesSource::ImapFolder);
    acct.notes_folder = "Notes".into();
    let auth = Auth::Password { user: USER.into(), pass: PASS.into() };
    let a1 = acct.clone();
    let au = auth.clone();
    scenario(
        "IMAP",
        &move || Box::new(ImapNotes::open(&a1, &au).unwrap()),
        &|text: &str| {
            // what Apple's Notes writes: HTML only, the title repeated as the first line
            let (title, body) = text.split_once('\n').unwrap();
            let msg = format!(
                "Subject: {title}\r\nX-Uniform-Type-Identifier: com.apple.mail-note\r\nX-Universally-Unique-Identifier: 0A1B2C3D-0000-4000-8000-00000000AAAA\r\nDate: Fri, 20 Nov 2026 10:00:00 -0500\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<html><head></head><body><div>{title}</div><div>{body}</div></body></html>\r\n"
            );
            let mut s = Session::connect("127.0.0.1", 1993, Security::Tls, &auth).unwrap();
            s.append(&imap::encode_mutf7("Notes"), "\\Seen", msg.as_bytes()).unwrap();
            s.logout();
        },
    );

    // CalDAV journal entries (Radicale)
    let open = || -> Box<dyn Backend> { Box::new(DavNotes::open("http://127.0.0.1:5232/", USER, PASS).unwrap()) };
    scenario("CalDAV", &open, &|text: &str| {
        let d = DavNotes::open("http://127.0.0.1:5232/", USER, PASS).unwrap();
        let (title, body) = text.split_once('\n').unwrap();
        let ics = format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//elsewhere//EN\r\nBEGIN:VJOURNAL\r\nUID:elsewhere-1\r\nDTSTAMP:20261120T150000Z\r\nSUMMARY:{title}\r\nDESCRIPTION:{body}\r\nEND:VJOURNAL\r\nEND:VCALENDAR\r\n");
        let c = titan_account::dav::Client::new(USER, PASS);
        c.put(&titan_account::dav::join(&d.cal, "elsewhere-1.ics"), &ics, None).unwrap();
    });
    println!("all OK");
}
