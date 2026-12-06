//! The accounts: one list for Mail, Calendar and Notes, kept by the Accounts app in the config
//! directory (TITAN_ACCOUNTS_DIR, else ~/.config/titan-accounts; made 0700, files 0600: on the
//! phone, root's). accounts.json has the servers and which services each account is used for;
//! secrets.json the passwords, by account; token-ID.json a Google account's OAuth token
//! (google.rs). The first time, accounts Mail and Calendar kept on their own are brought in.

use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Security {
    /// TLS from the first byte
    #[default]
    Tls,
    /// plain, then STARTTLS (STLS in POP3) before anything is sent
    StartTls,
    /// no TLS at all
    None,
}

impl Security {
    pub const ALL: [Security; 3] = [Security::Tls, Security::StartTls, Security::None];

    pub fn label(self) -> &'static str {
        match self {
            Security::Tls => "SSL/TLS",
            Security::StartTls => "STARTTLS",
            Security::None => "None",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// Gmail and Google Workspace: OAuth (XOAUTH2 for mail, the Calendar API, Keep)
    Google,
    /// iCloud: IMAP, SMTP and CalDAV with an app-specific password
    Icloud,
    /// Fastmail: IMAP, SMTP and CalDAV with an app password
    Fastmail,
    Imap,
    Pop,
    /// a CalDAV and CardDAV server alone (Nextcloud, Radicale, ...): calendars, notes, contacts
    Caldav,
}

impl Kind {
    pub const ALL: [Kind; 6] = [Kind::Google, Kind::Icloud, Kind::Fastmail, Kind::Imap, Kind::Pop, Kind::Caldav];

    pub fn label(self) -> &'static str {
        match self {
            Kind::Google => "Google",
            Kind::Icloud => "iCloud",
            Kind::Fastmail => "Fastmail",
            Kind::Imap => "IMAP",
            Kind::Pop => "POP3",
            Kind::Caldav => "CalDAV / CardDAV",
        }
    }

    /// the services it can carry
    pub fn offers(self, s: Service) -> bool {
        match (self, s) {
            (Kind::Caldav, Service::Mail) => false,
            (Kind::Pop, Service::Calendar | Service::Notes | Service::Contacts) => false,
            _ => true,
        }
    }

    /// where its notes can be kept
    pub fn notes_sources(self) -> &'static [NotesSource] {
        match self {
            // Gmail keeps IMAP notes under a "Notes" label; Keep's API serves Workspace only
            Kind::Google => &[NotesSource::ImapFolder, NotesSource::Keep],
            Kind::Icloud => &[NotesSource::ImapFolder],
            Kind::Fastmail | Kind::Imap => &[NotesSource::ImapFolder, NotesSource::Journal],
            Kind::Pop => &[],
            Kind::Caldav => &[NotesSource::Journal],
        }
    }

    /// a password (not OAuth)
    pub fn has_password(self) -> bool {
        self != Kind::Google
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Service {
    Mail,
    Calendar,
    Notes,
    Contacts,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NotesSource {
    /// notes as messages in an IMAP folder ("Notes"), as many mail apps keep them
    ImapFolder,
    /// CalDAV journal entries (VJOURNAL)
    Journal,
    /// Google Keep (its API serves Google Workspace accounts only)
    Keep,
}

impl NotesSource {
    pub fn label(self) -> &'static str {
        match self {
            NotesSource::ImapFolder => "Mail folder",
            NotesSource::Journal => "CalDAV journal",
            NotesSource::Keep => "Google Keep",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Server {
    pub host: String,
    pub port: u16,
    pub security: Security,
    /// the user name (most servers: the address)
    pub user: String,
}

/// a CalDAV server: where discovery starts, and the user name
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Dav {
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub user: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Services {
    #[serde(default)]
    pub mail: bool,
    #[serde(default)]
    pub calendar: bool,
    #[serde(default)]
    pub notes: bool,
    #[serde(default)]
    pub contacts: bool,
}

impl Services {
    pub fn get(&self, s: Service) -> bool {
        match s {
            Service::Mail => self.mail,
            Service::Calendar => self.calendar,
            Service::Notes => self.notes,
            Service::Contacts => self.contacts,
        }
    }

    pub fn set(&mut self, s: Service, on: bool) {
        match s {
            Service::Mail => self.mail = on,
            Service::Calendar => self.calendar = on,
            Service::Notes => self.notes = on,
            Service::Contacts => self.contacts = on,
        }
    }
}

fn default_services() -> Services {
    // accounts from before there were services (Mail's own) carried mail
    Services { mail: true, calendar: false, notes: false, contacts: false }
}

fn notes_folder() -> String {
    "Notes".into()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Account {
    pub id: String,
    pub kind: Kind,
    /// the sender's name on mail sent
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub email: String,
    /// IMAP, or POP3 for Kind::Pop
    #[serde(default)]
    pub incoming: Server,
    #[serde(default)]
    pub smtp: Server,
    /// a copy of what's sent goes to the Sent folder (Gmail keeps its own)
    #[serde(default)]
    pub save_sent: bool,
    #[serde(default = "default_services")]
    pub services: Services,
    /// CalDAV (iCloud, Fastmail, CalDAV; an IMAP account's, if it has one)
    #[serde(default)]
    pub dav: Dav,
    /// CardDAV (iCloud's and Fastmail's own; empty: the CalDAV server's, found through
    /// /.well-known/carddav; Google's is fixed)
    #[serde(default)]
    pub carddav: Dav,
    #[serde(default)]
    pub notes_source: Option<NotesSource>,
    /// the IMAP folder notes are kept in
    #[serde(default = "notes_folder")]
    pub notes_folder: String,
}

pub fn default_port(pop: bool, sec: Security) -> u16 {
    match (pop, sec) {
        (false, Security::Tls) => 993,
        (false, _) => 143,
        (true, Security::Tls) => 995,
        (true, _) => 110,
    }
}

pub fn default_smtp_port(sec: Security) -> u16 {
    match sec {
        Security::Tls => 465,
        Security::StartTls => 587,
        Security::None => 25,
    }
}

impl Account {
    /// a new account of a kind, its servers filled in as far as they can be from the address
    pub fn preset(kind: Kind, email: &str) -> Account {
        let domain = email.rsplit_once('@').map(|x| x.1.to_ascii_lowercase()).unwrap_or_default();
        let srv = |host: String, port, security| Server { host, port, security, user: email.to_string() };
        let none = Server::default();
        let carddav = match kind {
            Kind::Icloud => Dav { url: "https://contacts.icloud.com/".into(), user: email.into() },
            Kind::Fastmail => Dav { url: "https://carddav.fastmail.com/".into(), user: email.into() },
            _ => Dav::default(),
        };
        let (incoming, smtp, save_sent, dav) = match kind {
            Kind::Google => (srv("imap.gmail.com".into(), 993, Security::Tls), srv("smtp.gmail.com".into(), 465, Security::Tls), false, Dav::default()),
            Kind::Icloud => (
                srv("imap.mail.me.com".into(), 993, Security::Tls),
                srv("smtp.mail.me.com".into(), 587, Security::StartTls),
                true,
                Dav { url: "https://caldav.icloud.com/".into(), user: email.into() },
            ),
            Kind::Fastmail => (
                srv("imap.fastmail.com".into(), 993, Security::Tls),
                srv("smtp.fastmail.com".into(), 465, Security::Tls),
                true,
                Dav { url: "https://caldav.fastmail.com/".into(), user: email.into() },
            ),
            Kind::Imap => (srv(format!("imap.{domain}"), 993, Security::Tls), srv(format!("smtp.{domain}"), 587, Security::StartTls), true, Dav::default()),
            Kind::Pop => (srv(format!("pop.{domain}"), 995, Security::Tls), srv(format!("smtp.{domain}"), 587, Security::StartTls), false, Dav::default()),
            Kind::Caldav => (none.clone(), none, false, Dav { url: String::new(), user: email.into() }),
        };
        let services = Services {
            mail: kind.offers(Service::Mail),
            calendar: matches!(kind, Kind::Google | Kind::Icloud | Kind::Fastmail | Kind::Caldav),
            notes: false,
            contacts: matches!(kind, Kind::Google | Kind::Icloud | Kind::Fastmail | Kind::Caldav),
        };
        Account {
            id: new_id(),
            kind,
            name: String::new(),
            email: email.to_string(),
            incoming,
            smtp,
            save_sent,
            services,
            dav,
            carddav,
            notes_source: kind.notes_sources().first().copied(),
            notes_folder: notes_folder(),
        }
    }

    pub fn is_pop(&self) -> bool {
        self.kind == Kind::Pop
    }

    /// used for a service (and able to carry it)
    pub fn uses(&self, s: Service) -> bool {
        self.services.get(s)
            && self.kind.offers(s)
            && match s {
                Service::Calendar => self.kind == Kind::Google || !self.dav.url.is_empty(),
                Service::Contacts => self.kind == Kind::Google || !self.carddav_url().is_empty(),
                _ => true,
            }
    }

    /// where CardDAV discovery starts: its own address, else the CalDAV server's (the same
    /// server on Nextcloud, Radicale and most others)
    pub fn carddav_url(&self) -> String {
        if self.kind == Kind::Google {
            return "https://www.googleapis.com/.well-known/carddav".into();
        }
        if !self.carddav.url.trim().is_empty() {
            return self.carddav.url.trim().to_string();
        }
        // accounts saved before contacts existed: the provider's own CardDAV server
        match self.kind {
            Kind::Icloud => "https://contacts.icloud.com/".into(),
            Kind::Fastmail => "https://carddav.fastmail.com/".into(),
            _ => self.dav.url.trim().to_string(),
        }
    }

    /// a personal Google account (gmail.com): Google's Keep API serves Workspace accounts only
    pub fn is_personal_google(&self) -> bool {
        let e = self.email.trim().to_ascii_lowercase();
        self.kind == Kind::Google && (e.ends_with("@gmail.com") || e.ends_with("@googlemail.com"))
    }

    /// where this account can keep notes: its kind's places, without Keep for a personal Google
    /// account
    pub fn notes_sources(&self) -> Vec<NotesSource> {
        self.kind.notes_sources().iter().copied().filter(|s| !(*s == NotesSource::Keep && self.is_personal_google())).collect()
    }

    /// where its notes are kept: the choice saved, if the account can use it, else the first place
    /// it can (an old personal Google account set to Keep: Gmail's "Notes" label)
    pub fn notes_in(&self) -> Option<NotesSource> {
        let srcs = self.notes_sources();
        self.notes_source.filter(|s| srcs.contains(s)).or(srcs.first().copied())
    }

    pub fn carddav_user(&self) -> String {
        if !self.carddav.user.is_empty() { self.carddav.user.clone() } else { self.dav_user() }
    }

    /// what's shown for it: the address, or what it is
    pub fn title(&self) -> String {
        if !self.email.is_empty() {
            self.email.clone()
        } else if !self.dav.user.is_empty() {
            self.dav.user.clone()
        } else {
            self.kind.label().to_string()
        }
    }

    /// "Mail, Calendar"
    pub fn services_text(&self) -> String {
        let mut v = Vec::new();
        for (s, n) in [(Service::Mail, "Mail"), (Service::Calendar, "Calendar"), (Service::Notes, "Notes"), (Service::Contacts, "Contacts")] {
            if self.uses(s) {
                v.push(n);
            }
        }
        if v.is_empty() { "Not used".into() } else { v.join(", ") }
    }

    pub fn dav_user(&self) -> String {
        if self.dav.user.is_empty() { self.email.clone() } else { self.dav.user.clone() }
    }
}

pub fn new_id() -> String {
    let t = jiff::Timestamp::now();
    format!("a{:x}{:04x}", t.as_second(), t.subsec_nanosecond() as u32 & 0xffff)
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/root".into()))
}

/// the accounts' directory
pub fn config_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("TITAN_ACCOUNTS_DIR") {
        return PathBuf::from(d);
    }
    home().join(".config/titan-accounts")
}

/// write a file only its owner can read, whole (a rename), its directory made 0700
pub fn write_private(path: &Path, data: &[u8]) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    if let Some(d) = path.parent() {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(d)?;
    }
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Accounts {
    pub accounts: Vec<Account>,
}

impl Accounts {
    pub fn path(dir: &Path) -> PathBuf {
        dir.join("accounts.json")
    }

    pub fn load(dir: &Path) -> Accounts {
        std::fs::read(Self::path(dir)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    /// the accounts; the first time (no accounts.json), those Mail and Calendar kept on their own
    /// are brought in (`old`: their config directories' parent, ~/.config)
    pub fn load_or_import(dir: &Path, old: &Path) -> Accounts {
        if Self::path(dir).exists() {
            return Self::load(dir);
        }
        let a = import(dir, old);
        if !a.accounts.is_empty()
            && let Err(e) = a.save(dir)
        {
            eprintln!("titan-account: saving the accounts brought in: {e}");
        }
        a
    }

    pub fn save(&self, dir: &Path) -> io::Result<()> {
        write_private(&Self::path(dir), &serde_json::to_vec_pretty(self).map_err(io::Error::other)?)
    }

    pub fn get(&self, id: &str) -> Option<&Account> {
        self.accounts.iter().find(|a| a.id == id)
    }

    /// put an account in (replacing the one with its id)
    pub fn put(&mut self, a: Account) {
        match self.accounts.iter_mut().find(|x| x.id == a.id) {
            Some(x) => *x = a,
            None => self.accounts.push(a),
        }
    }

    pub fn remove(&mut self, id: &str) {
        self.accounts.retain(|a| a.id != id);
    }

    /// those used for a service
    pub fn using(&self, s: Service) -> Vec<Account> {
        self.accounts.iter().filter(|a| a.uses(s)).cloned().collect()
    }

    /// when the file last changed (to notice another app's change)
    pub fn stamp(dir: &Path) -> Option<std::time::SystemTime> {
        std::fs::metadata(Self::path(dir)).and_then(|m| m.modified()).ok()
    }
}

/// the passwords, by account id: never logged, never shown
#[derive(Default, Serialize, Deserialize)]
pub struct Secrets(BTreeMap<String, String>);

impl Secrets {
    pub fn load(dir: &Path) -> Secrets {
        std::fs::read(dir.join("secrets.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self, dir: &Path) -> io::Result<()> {
        write_private(&dir.join("secrets.json"), &serde_json::to_vec(self).map_err(io::Error::other)?)
    }

    pub fn get(&self, id: &str) -> Option<&str> {
        self.0.get(id).map(String::as_str)
    }

    pub fn set(&mut self, id: &str, pass: &str) {
        self.0.insert(id.to_string(), pass.to_string());
    }

    pub fn remove(&mut self, id: &str) {
        self.0.remove(id);
    }
}

/// Mail's accounts (titan-mail's accounts.json, secrets and Google tokens) and Calendar's Google
/// sign-in (titan-calendar's token.json), as accounts here; their files are copied, not moved
fn import(dir: &Path, old: &Path) -> Accounts {
    let mut out = Accounts::default();
    let mail = old.join("titan-mail");
    if let Ok(b) = std::fs::read(mail.join("accounts.json"))
        && let Ok(v) = serde_json::from_slice::<serde_json::Value>(&b)
    {
        let secrets: BTreeMap<String, String> = std::fs::read(mail.join("secrets.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let mut mine = Secrets::load(dir);
        for a in v["accounts"].as_array().cloned().unwrap_or_default() {
            let Ok(mut acc) = serde_json::from_value::<Account>(a) else { continue };
            acc.services = Services { mail: true, calendar: false, notes: false, contacts: false };
            if let Some(p) = secrets.get(&acc.id) {
                mine.set(&acc.id, p);
            }
            let tok = mail.join(format!("token-{}.json", acc.id));
            if let Ok(t) = std::fs::read(&tok) {
                // Mail's Google sign-in: mail only
                let mut t: serde_json::Value = serde_json::from_slice(&t).unwrap_or_default();
                if t["scopes"].is_null() {
                    t["scopes"] = serde_json::json!(crate::google::scope(crate::account::Service::Mail));
                }
                let _ = write_private(&dir.join(format!("token-{}.json", acc.id)), &serde_json::to_vec(&t).unwrap_or_default());
            }
            out.accounts.push(acc);
        }
        let _ = mine.save(dir);
    }
    let cal = old.join("titan-calendar");
    if let Ok(b) = std::fs::read(cal.join("token.json"))
        && let Ok(mut t) = serde_json::from_slice::<serde_json::Value>(&b)
    {
        let mut a = Account::preset(Kind::Google, "");
        a.services = Services { mail: false, calendar: true, notes: false, contacts: false };
        t["scopes"] = serde_json::json!(crate::google::scope(Service::Calendar));
        let _ = write_private(&dir.join(format!("token-{}.json", a.id)), &serde_json::to_vec(&t).unwrap_or_default());
        out.accounts.push(a);
    }
    for c in [mail.join("client.json"), cal.join("client.json")] {
        if !dir.join("client.json").exists()
            && let Ok(b) = std::fs::read(&c)
        {
            let _ = write_private(&dir.join("client.json"), &b);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn tmpdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("titan-account-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn presets_and_services() {
        let g = Account::preset(Kind::Google, "me@gmail.com");
        assert_eq!((g.incoming.host.as_str(), g.save_sent), ("imap.gmail.com", false));
        assert!(g.uses(Service::Mail) && g.uses(Service::Calendar) && !g.uses(Service::Notes));
        assert_eq!(g.notes_source, Some(NotesSource::ImapFolder)); // Gmail's Notes label; Keep is Workspace-only
        // a personal account saved with Keep keeps its notes in Gmail; a Workspace one may use Keep
        let mut k = g.clone();
        k.notes_source = Some(NotesSource::Keep);
        assert_eq!(k.notes_in(), Some(NotesSource::ImapFolder));
        assert_eq!(k.notes_sources(), [NotesSource::ImapFolder]);
        k.email = "me@example.org".into();
        assert_eq!(k.notes_in(), Some(NotesSource::Keep));
        let i = Account::preset(Kind::Icloud, "me@icloud.com");
        assert_eq!((i.smtp.host.as_str(), i.smtp.port, i.smtp.security), ("smtp.mail.me.com", 587, Security::StartTls));
        assert_eq!(i.dav.url, "https://caldav.icloud.com/");
        assert_eq!(i.services_text(), "Mail, Calendar, Contacts");
        assert_eq!(i.carddav_url(), "https://contacts.icloud.com/");
        assert!(g.uses(Service::Contacts) && g.carddav_url().contains("googleapis.com/.well-known/carddav"));
        let p = Account::preset(Kind::Pop, "me@Example.org");
        assert_eq!((p.incoming.host.as_str(), p.incoming.port), ("pop.example.org", 995));
        assert!(!p.kind.offers(Service::Calendar) && p.kind.notes_sources().is_empty());
        let mut m = Account::preset(Kind::Imap, "me@example.org");
        m.services.calendar = true;
        assert!(!m.uses(Service::Calendar)); // no CalDAV server given
        m.dav.url = "https://dav.example.org/".into();
        assert!(m.uses(Service::Calendar));
        let mut c = Account::preset(Kind::Caldav, "me");
        assert!(!c.uses(Service::Mail) && c.notes_source == Some(NotesSource::Journal));
        assert!(!c.uses(Service::Contacts)); // no server yet
        c.dav.url = "https://dav.example.org/".into();
        assert!(c.uses(Service::Contacts) && c.carddav_url() == "https://dav.example.org/");
        assert!(!p.kind.offers(Service::Contacts));
        // an account saved before contacts existed reads with them off
        let old: Account = serde_json::from_str(r#"{"id":"x","kind":"icloud","services":{"mail":true,"calendar":true}}"#).unwrap();
        assert!(!old.services.contacts && old.carddav.url.is_empty());
        assert_eq!(default_port(false, Security::StartTls), 143);
        assert_eq!(default_smtp_port(Security::Tls), 465);
    }

    #[test]
    fn kept_private() {
        let d = tmpdir("acc");
        let mut a = Accounts::default();
        let x = Account::preset(Kind::Imap, "a@b.c");
        a.put(x.clone());
        a.save(&d).unwrap();
        let mut s = Secrets::default();
        s.set(&x.id, "pw");
        s.save(&d).unwrap();
        assert_eq!(Accounts::load(&d), a);
        assert_eq!(Secrets::load(&d).get(&x.id), Some("pw"));
        for f in ["accounts.json", "secrets.json"] {
            assert_eq!(std::fs::metadata(d.join(f)).unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert_eq!(std::fs::metadata(&d).unwrap().permissions().mode() & 0o777, 0o700);
        assert!(!String::from_utf8(std::fs::read(d.join("accounts.json")).unwrap()).unwrap().contains("pw\""));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn brings_in_mail_and_calendar() {
        let root = tmpdir("import");
        let (old, dir) = (root.join("config"), root.join("config/titan-accounts"));
        std::fs::create_dir_all(old.join("titan-mail")).unwrap();
        std::fs::create_dir_all(old.join("titan-calendar")).unwrap();
        // Mail's file, as titan-mail wrote it before (no services)
        std::fs::write(
            old.join("titan-mail/accounts.json"),
            r#"{"accounts":[{"id":"m1","kind":"imap","name":"A","email":"a@x.org","incoming":{"host":"imap.x.org","port":993,"security":"tls","user":"a@x.org"},"smtp":{"host":"smtp.x.org","port":587,"security":"starttls","user":"a@x.org"},"save_sent":true}]}"#,
        )
        .unwrap();
        std::fs::write(old.join("titan-mail/secrets.json"), r#"{"m1":"pw1"}"#).unwrap();
        std::fs::write(old.join("titan-calendar/token.json"), r#"{"access_token":"a","refresh_token":"r","expires_at":1}"#).unwrap();
        std::fs::write(old.join("titan-calendar/client.json"), r#"{"installed":{"client_id":"c"}}"#).unwrap();
        let a = Accounts::load_or_import(&dir, &old);
        assert_eq!(a.accounts.len(), 2);
        assert!(a.accounts[0].uses(Service::Mail) && a.accounts[0].incoming.host == "imap.x.org");
        assert_eq!(Secrets::load(&dir).get("m1"), Some("pw1"));
        let g = &a.accounts[1];
        assert!(g.kind == Kind::Google && g.uses(Service::Calendar) && !g.uses(Service::Mail));
        let t = crate::google::Token::load(&dir, &g.id).unwrap();
        assert_eq!(t.refresh_token, "r");
        assert!(t.has(Service::Calendar) && !t.has(Service::Mail));
        assert!(dir.join("client.json").exists());
        // the second time it's read as it is
        std::fs::remove_dir_all(old.join("titan-mail")).unwrap();
        assert_eq!(Accounts::load_or_import(&dir, &old), a);
        let _ = std::fs::remove_dir_all(&root);
    }
}
