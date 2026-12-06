//! Against a real CardDAV and CalDAV server: the local Radicale (out/.mail-server.sh,
//! http://127.0.0.1:5232, test user alice; test data only). Runs only with TITAN_CONTACTS_LIVE=1.
//! The phone's side is a temporary data directory and accounts directory; "another client" is a
//! second WebDAV client writing to the same address book, as a computer's contacts app would.

use std::path::PathBuf;
use titan_account::{
    account::{Account, Accounts, Kind, Secrets},
    dav::{self, Client},
};
use titan_contacts::{
    callcal,
    calllog::{self, CallsCalendar, Dir, Live, Settings},
    carddav,
    store::Book,
    sync,
    vcard::{Card, Edit},
};

const SERVER: &str = "http://127.0.0.1:5232/";
const USER: &str = "alice@localhost";
const PASS: &str = "alice-test-pw";

fn live() -> bool {
    std::env::var("TITAN_CONTACTS_LIVE").is_ok_and(|v| v == "1")
}

fn dirs(name: &str) -> (PathBuf, PathBuf) {
    let root = std::env::temp_dir().join(format!("titan-contacts-live-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    (root.join("accounts"), root.join("data"))
}

fn account(adir: &std::path::Path) -> Account {
    let mut a = Account::preset(Kind::Caldav, "");
    a.id = "radicale".into();
    a.dav.url = SERVER.into();
    a.dav.user = USER.into();
    let mut all = Accounts::default();
    all.put(a.clone());
    all.save(adir).unwrap();
    let mut s = Secrets::default();
    s.set(&a.id, PASS);
    s.save(adir).unwrap();
    a
}

fn edit(given: &str, family: &str, tel: &str) -> Edit {
    Edit { given: given.into(), family: family.into(), tels: vec![(tel.into(), "Mobile".into())], ..Default::default() }
}

/// the other client: alice's address books emptied, and its view of what's there
fn other() -> Client {
    Client::new(USER, PASS)
}

fn cards_on_server(c: &Client, book: &str) -> Vec<(String, String, Card)> {
    let items = carddav::list(c, book).unwrap();
    let hrefs: Vec<String> = items.iter().map(|i| i.href.clone()).collect();
    carddav::fetch(c, book, &hrefs).unwrap().into_iter().map(|(h, e, d)| (h, e, Card::parse(&d).unwrap())).collect()
}

#[test]
fn contacts_two_way() {
    if !live() {
        return;
    }
    let o = other();
    // a clean start: alice's address books gone (sync makes one called Contacts)
    let home = carddav::home(&o, SERVER).unwrap();
    for b in carddav::books(&o, &home).unwrap() {
        o.request("DELETE", &b.url, &[], None).unwrap();
    }
    let (adir, ddir) = dirs("contacts");
    let a = account(&adir);
    assert_eq!(sync::accounts(&adir, &ddir).len(), 1);
    // a wrong password is refused, and said so
    let mut s = Secrets::load(&adir);
    s.set(&a.id, "wrong");
    s.save(&adir).unwrap();
    let e = sync::sync_account(&a, &adir, &ddir).unwrap_err();
    assert!(e.contains("Sign-in refused"), "{e}");
    assert!(!Book::load(&ddir).sync_state(&a.id).unwrap().error.is_empty());
    s.set(&a.id, PASS);
    s.save(&adir).unwrap();

    // up: two contacts made on the phone
    let ann = Book::update(&ddir, |b| b.add(&a.id, &edit("Ann", "Live", "+1 555 010 0001"))).unwrap();
    let bo = Book::update(&ddir, |b| b.add(&a.id, &edit("Bo", "Live", "5550100002"))).unwrap();
    let r = sync::sync_account(&a, &adir, &ddir).unwrap();
    assert_eq!((r.up, r.down), (2, 0), "{r:?}");
    let books = carddav::books(&o, &home).unwrap();
    assert_eq!(books.len(), 1);
    let book = books[0].url.clone();
    assert_eq!(books[0].name, "Contacts");
    let on = cards_on_server(&o, &book);
    assert_eq!(on.len(), 2);
    assert!(on.iter().any(|(_, _, c)| c.name() == "Ann Live" && c.tels()[0].number == "+1 555 010 0001"));
    let b = Book::load(&ddir);
    assert!(b.collections[0].default && !b.collections[0].sync_token.is_empty(), "Radicale keeps sync tokens");
    assert!(b.entries.iter().all(|e| !e.dirty && !e.etag.is_empty()));
    // again: nothing to do
    assert_eq!(sync::sync_account(&a, &adir, &ddir).unwrap(), sync::Report::default());

    // the other client: adds Cy, and a group; changes Ann's note
    let cy = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:live-cy\r\nFN:Cy Other\r\nN:Other;Cy;;;\r\nTEL;TYPE=WORK:555-010-0003\r\nBDAY:1990-03-04\r\nEND:VCARD\r\n";
    o.put_as(&format!("{book}live-cy.vcf"), cy, None, carddav::VCARD_TYPE).unwrap();
    let grp = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:live-grp\r\nFN:Friends\r\nX-ADDRESSBOOKSERVER-KIND:group\r\nEND:VCARD\r\n";
    o.put_as(&format!("{book}live-grp.vcf"), grp, None, carddav::VCARD_TYPE).unwrap();
    let (ah, ae, ac) = cards_on_server(&o, &book).into_iter().find(|(_, _, c)| c.name() == "Ann Live").unwrap();
    let mut ac2 = ac.clone();
    ac2.set(Some(titan_contacts::vcard::Prop::text("NOTE", "Note from the computer")));
    o.put_as(&ah, &ac2.write(), Some(&ae), carddav::VCARD_TYPE).unwrap();
    // meanwhile on the phone: Ann gets a work number
    Book::update(&ddir, |b| {
        let mut e = b.get(&ann).unwrap().parsed().unwrap().edit();
        e.tels.push(("555-010-0099".into(), "Work".into()));
        b.edit(&ann, &e);
    })
    .unwrap();
    let r = sync::sync_account(&a, &adir, &ddir).unwrap();
    assert_eq!(r.down, 3, "{r:?}"); // Cy, the group, Ann
    assert_eq!(r.up, 1, "{r:?}"); // Ann merged
    let b = Book::load(&ddir);
    let names: Vec<String> = b.contacts().iter().map(|c| c.name.clone()).collect();
    assert_eq!(names, ["Ann Live", "Bo Live", "Cy Other"]); // the group kept, not listed
    assert!(b.get("live-grp").is_some());
    let annc = b.get(&ann).unwrap().parsed().unwrap();
    assert_eq!(annc.tels().len(), 2);
    assert_eq!(annc.note().as_deref(), Some("Note from the computer"));
    let srv = cards_on_server(&o, &book).into_iter().find(|(_, _, c)| c.name() == "Ann Live").unwrap().2;
    assert_eq!(srv.tels().len(), 2);
    assert_eq!(srv.note().as_deref(), Some("Note from the computer"));
    assert_eq!(b.get("live-cy").unwrap().parsed().unwrap().bday().unwrap().text(), "1990-03-04");

    // the same field on both sides: the server's wins, the phone's is kept in the note
    let (ch, ce, cc) = cards_on_server(&o, &book).into_iter().find(|(_, _, c)| c.name() == "Cy Other").unwrap();
    let mut cc2 = cc.clone();
    cc2.set(Some(titan_contacts::vcard::Prop::text("ORG", "Computer Co")));
    o.put_as(&ch, &cc2.write(), Some(&ce), carddav::VCARD_TYPE).unwrap();
    Book::update(&ddir, |b| {
        let mut e = b.get("live-cy").unwrap().parsed().unwrap().edit();
        e.org = "Phone Co".into();
        b.edit("live-cy", &e);
    })
    .unwrap();
    let r = sync::sync_account(&a, &adir, &ddir).unwrap();
    assert_eq!(r.conflicts, 1, "{r:?}");
    let cyc = Book::load(&ddir).get("live-cy").unwrap().parsed().unwrap();
    assert_eq!(cyc.org().as_deref(), Some("Computer Co"));
    assert!(cyc.note().unwrap().contains("On this phone: Company: Phone Co"));

    // deletions both ways: the phone deletes Bo; the other client deletes Cy
    Book::update(&ddir, |b| b.delete(&bo)).unwrap();
    let (ch, ce, _) = cards_on_server(&o, &book).into_iter().find(|(_, _, c)| c.name() == "Cy Other").unwrap();
    o.delete(&ch, &ce).unwrap();
    let r = sync::sync_account(&a, &adir, &ddir).unwrap();
    assert_eq!(r.deleted, 2, "{r:?}");
    let b = Book::load(&ddir);
    assert_eq!(b.contacts().iter().map(|c| c.name.clone()).collect::<Vec<_>>(), ["Ann Live"]);
    assert!(b.entries.iter().all(|e| !e.deleted));
    let left: Vec<String> = cards_on_server(&o, &book).iter().map(|x| x.2.name()).collect();
    assert_eq!(left.len(), 2); // Ann and the group
    assert!(left.contains(&"Ann Live".to_string()));

    // the sync token went stale (the server forgot it): a full listing, nothing lost
    Book::update(&ddir, |b| b.collections[0].sync_token = "http://radicale.org/ns/sync/bogus".into()).unwrap();
    let r = sync::sync_account(&a, &adir, &ddir).unwrap();
    assert_eq!((r.up, r.deleted), (0, 0), "{r:?}");
    assert_eq!(Book::load(&ddir).contacts().len(), 1);

    // Contacts turned off for the account: its contacts leave the phone (the server keeps them)
    let mut all = Accounts::load(&adir);
    all.accounts[0].services.contacts = false;
    all.save(&adir).unwrap();
    assert!(sync::accounts(&adir, &ddir).is_empty());
    assert!(Book::load(&ddir).entries.is_empty());
    assert_eq!(cards_on_server(&o, &book).len(), 2);
}

#[test]
fn calls_to_calendar() {
    if !live() {
        return;
    }
    let (adir, ddir) = dirs("calls");
    let mut a = account(&adir);
    a.services.calendar = true;
    let mut all = Accounts::default();
    all.put(a.clone());
    all.save(&adir).unwrap();
    // the calendars it offers (alice's Work and Personal take events; Notes doesn't)
    let choices: Vec<_> = callcal::calendars(&adir).into_iter().map(|c| c.unwrap()).collect();
    let work = choices.iter().find(|c| c.name == "Work").expect("Work").clone();
    assert!(!choices.iter().any(|c| c.name == "Notes"));
    // a call before the opt-in stays out; two after go in, once
    let mut l = Live::new("ims:9", Dir::Out, "+15550100001", "volte");
    l.start = 1000;
    calllog::record(&ddir, l.ended(1100)).unwrap();
    assert_eq!(callcal::push(&adir, &ddir).unwrap(), 0); // off: nothing
    let since = titan_contacts::store::now() - 10;
    Settings { calls_calendar: Some(CallsCalendar { account: a.id.clone(), calendar: work.calendar.clone(), name: work.name.clone(), since }) }.save(&ddir).unwrap();
    Book::update(&ddir, |b| b.add("", &edit("Ann", "Caller", "5550100001"))).unwrap();
    let mut l = Live::new("ims:10", Dir::Out, "+15550100001", "volte");
    l.answered_at = Some(l.start + 5);
    let c1 = l.ended(l.start + 65);
    calllog::record(&ddir, c1.clone()).unwrap();
    let m = Live::new("ims:11", Dir::In, "5550100077", "volte").ended(titan_contacts::store::now());
    calllog::record(&ddir, m.clone()).unwrap();
    assert_eq!(callcal::push(&adir, &ddir).unwrap(), 2);
    assert_eq!(callcal::push(&adir, &ddir).unwrap(), 0);
    assert!(calllog::load(&ddir).iter().filter(|c| c.start >= since).all(|c| c.in_calendar));
    let o = other();
    let url = format!("{}{}.ics", work.calendar, callcal::event_uid(&c1).replace('@', "-"));
    let got = o.get(&url).unwrap();
    assert!(got.data.contains("SUMMARY:Call to Ann Caller"), "{}", got.data);
    let url2 = format!("{}{}.ics", work.calendar, callcal::event_uid(&m).replace('@', "-"));
    assert!(o.get(&url2).unwrap().data.contains("Missed call from (555) 010-0077"));
    // a second push of the same call is refused by the server and counts as done
    calllog::update(&ddir, |v| v.iter_mut().for_each(|c| c.in_calendar = false)).unwrap();
    assert_eq!(callcal::push(&adir, &ddir).unwrap(), 2);
    o.delete(&url, "").unwrap();
    o.delete(&url2, "").unwrap();
    let _ = dav::same(&url, &url2);
}
