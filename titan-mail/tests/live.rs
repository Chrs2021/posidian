//! Against a real server: the local test server (out/.mail-server.sh: Dovecot and a test SMTP
//! server on 127.0.0.1, its own CA in TITAN_MAIL_CA). Runs only with TITAN_MAIL_LIVE=1; it signs in
//! over each kind of TLS (IMAPS, IMAP with STARTTLS, POP3S, POP3 with STLS, SMTP with STARTTLS),
//! refuses a wrong password, and sends a message that then arrives (and is kept in Sent).

use std::time::Duration;
use titan_mail::{
    account::{Account, AccountExt, Kind},
    imap, mime, pop3,
    net::{Auth, Error, Security},
    store::Cache,
    sync::{self, Creds, Done, Engine, Job},
};

fn live() -> bool {
    std::env::var("TITAN_MAIL_LIVE").is_ok_and(|v| v == "1")
}

fn pw(user: &str, pass: &str) -> Auth {
    Auth::Password { user: user.into(), pass: pass.into() }
}

fn account(kind: Kind, user: &str, port: u16, sec: Security) -> Account {
    let mut a = Account::preset(kind, &format!("{user}@localhost"));
    a.incoming.host = "localhost".into();
    a.incoming.port = port;
    a.incoming.security = sec;
    a.smtp.host = "localhost".into();
    a.smtp.port = 1587;
    a.smtp.security = Security::StartTls;
    a
}

#[test]
fn tls_sign_ins() {
    if !live() {
        return;
    }
    let alice = pw("alice@localhost", "alice-test-pw");
    let mut s = imap::Session::connect("localhost", 1993, Security::Tls, &alice).unwrap();
    let f = s.folders(10).unwrap();
    assert!(f.iter().any(|x| x.special == Some(imap::Special::Sent)));
    let sel = s.select("INBOX").unwrap();
    assert!(sel.exists > 0);
    s.logout();
    imap::Session::connect("localhost", 1143, Security::StartTls, &alice).unwrap().logout();
    let bob = pw("bob@localhost", "bob-test-pw");
    let mut p = pop3::Session::connect("localhost", 1995, Security::Tls, &bob).unwrap();
    assert!(!p.uidl().unwrap().is_empty());
    p.quit().unwrap();
    pop3::Session::connect("localhost", 1110, Security::StartTls, &bob).unwrap().quit().unwrap();
    // refused: a wrong password
    let e = imap::Session::connect("localhost", 1993, Security::Tls, &pw("alice@localhost", "wrong")).err().unwrap();
    assert!(matches!(e, Error::Auth(_)), "{e:?}");
    let e = pop3::Session::connect("localhost", 1995, Security::Tls, &pw("bob@localhost", "wrong")).err().unwrap();
    assert!(matches!(e, Error::Auth(_)), "{e:?}");
}

#[test]
fn check_send_and_receive() {
    if !live() {
        return;
    }
    let cache = Cache::new(std::env::temp_dir().join(format!("titan-mail-live-{}", std::process::id())));
    let a = account(Kind::Imap, "alice", 1993, Security::Tls);
    sync::check(&a, &Creds::Fixed(pw("", "alice-test-pw"))).unwrap();
    let e = sync::check(&a, &Creds::Fixed(pw("", "nope"))).err().unwrap();
    assert!(matches!(e, Error::Auth(_)), "{e:?}");
    let b = account(Kind::Pop, "bob", 1995, Security::Tls);
    sync::check(&b, &Creds::Fixed(pw("", "bob-test-pw"))).unwrap();

    // alice sends bob a message with a line that starts with a dot and some UTF-8
    let mut ea = Engine::new(a.clone(), Creds::Fixed(pw("", "alice-test-pw")), cache.clone());
    ea.run(&Job::Folders).unwrap();
    let subject = format!("Live test {}", std::process::id());
    let o = mime::Outgoing {
        from: a.me(),
        to: vec![mime::Person::new("Bob", "bob@localhost")],
        subject: subject.clone(),
        body: "Grüße.\n.a dot\nend".into(),
        ..Default::default()
    };
    let r = ea.run(&Job::Send { raw: mime::build_now(&o), from: a.email.clone(), rcpts: o.recipients() }).unwrap();
    assert_eq!(r, Done::Sent(Ok(())));
    std::thread::sleep(Duration::from_millis(500));
    let mut eb = Engine::new(b.clone(), Creds::Fixed(pw("", "bob-test-pw")), cache.clone());
    let Done::Listed(_, c) = eb.run(&Job::Refresh("INBOX".into())).unwrap() else { panic!() };
    let m = c.messages.iter().find(|m| m.subject == subject).expect("arrived");
    let Done::Opened { raw, .. } = eb.run(&Job::Open { folder: "INBOX".into(), key: m.key.clone() }).unwrap() else { panic!() };
    let d = mime::detail(&raw);
    assert_eq!(d.text, "Grüße.\n.a dot\nend");
    assert_eq!(d.from.addr, "alice@localhost");
    // and alice's copy is in Sent
    let sent = cache.folders(&a.id).into_iter().find(|f| f.special == Some(imap::Special::Sent)).unwrap();
    let Done::Listed(_, c) = ea.run(&Job::Refresh(sent.name.clone())).unwrap() else { panic!() };
    assert!(c.messages.iter().any(|m| m.subject == subject && m.seen));
    ea.close();
    let _ = std::fs::remove_dir_all(&cache.root);
}
