//! Accounts as QR codes, as WireGuard hands a tunnel to a phone: the account's settings (and its
//! password) in one code, made on a computer (`tools/account-qr.py` in this crate) and scanned in
//! Accounts ("Scan QR code") or the Camera app ("Add account"). The account opens in its form to
//! be looked over, and Save signs in to each server before it's kept.
//!
//! The code holds `titan-account:` and a JSON object (version 1):
//!
//! ```text
//! titan-account:{"v":1,"kind":"fastmail","email":"me@example.com","password":"app-password"}
//! ```
//!
//! - `kind`: google, icloud, fastmail, imap, pop, caldav (required).
//! - `email`, `name` (the sender's name), `password` (not for Google: it signs in).
//! - `incoming`, `smtp`: `{"host", "port", "security": "tls"|"starttls"|"none", "user"}`, each
//!   field optional; what's missing comes from the kind's preset for the address.
//! - `dav`: `{"url", "user"}`; `services`: a list of "mail", "calendar", "notes";
//!   `save_sent`, `notes`: "imap_folder"|"journal"|"keep", `notes_folder`.
//!
//! Anything left out is what Add account would fill in for that kind and address, so a provider's
//! code needs only the address and the app password.

use crate::account::{Account, Kind, NotesSource, Security, Service};
use serde_json::{Value as J, json};

pub const PREFIX: &str = "titan-account:";

/// whether a scanned text is an account code
pub fn is_account(text: &str) -> bool {
    text.trim_start().to_ascii_lowercase().starts_with(PREFIX)
}

fn kind_of(s: &str) -> Option<Kind> {
    Some(match s.to_ascii_lowercase().as_str() {
        "google" | "gmail" => Kind::Google,
        "icloud" => Kind::Icloud,
        "fastmail" => Kind::Fastmail,
        "imap" => Kind::Imap,
        "pop" | "pop3" => Kind::Pop,
        "caldav" => Kind::Caldav,
        _ => return None,
    })
}

fn kind_name(k: Kind) -> &'static str {
    match k {
        Kind::Google => "google",
        Kind::Icloud => "icloud",
        Kind::Fastmail => "fastmail",
        Kind::Imap => "imap",
        Kind::Pop => "pop",
        Kind::Caldav => "caldav",
    }
}

fn security_of(s: &str) -> Option<Security> {
    Some(match s.to_ascii_lowercase().as_str() {
        "tls" | "ssl" | "ssl/tls" => Security::Tls,
        "starttls" => Security::StartTls,
        "none" | "plain" => Security::None,
        _ => return None,
    })
}

fn security_name(s: Security) -> &'static str {
    match s {
        Security::Tls => "tls",
        Security::StartTls => "starttls",
        Security::None => "none",
    }
}

/// a code's account (a new id) and its password, if it has one
pub fn parse(text: &str) -> Result<(Account, Option<String>), String> {
    let t = text.trim();
    if !is_account(t) {
        return Err("This QR code isn't an account".into());
    }
    let v: J = serde_json::from_str(t[PREFIX.len()..].trim()).map_err(|e| format!("The account code can't be read: {e}"))?;
    if v.get("v").and_then(J::as_i64).unwrap_or(1) != 1 {
        return Err("This account code is from a newer version".into());
    }
    let s = |o: &J, k: &str| o.get(k).and_then(J::as_str).map(str::trim).map(str::to_string);
    let kind = s(&v, "kind").as_deref().and_then(kind_of).ok_or("The account code doesn't say what kind of account it is")?;
    let email = s(&v, "email").unwrap_or_default();
    let mut a = Account::preset(kind, &email);
    if let Some(n) = s(&v, "name") {
        a.name = n;
    }
    for (key, server) in [("incoming", &mut a.incoming), ("smtp", &mut a.smtp)] {
        let Some(o) = v.get(key).filter(|o| o.is_object()) else { continue };
        if let Some(h) = s(o, "host") {
            server.host = h;
        }
        if let Some(sec) = s(o, "security") {
            server.security = security_of(&sec).ok_or_else(|| format!("Unknown security \u{201c}{sec}\u{201d}"))?;
        }
        if let Some(p) = o.get("port").and_then(|p| p.as_u64().or_else(|| p.as_str().and_then(|s| s.parse().ok()))) {
            server.port = u16::try_from(p).map_err(|_| format!("Bad port {p}"))?;
        }
        if let Some(u) = s(o, "user") {
            server.user = u;
        }
    }
    if let Some(o) = v.get("dav").filter(|o| o.is_object()) {
        if let Some(u) = s(o, "url") {
            a.dav.url = u;
        }
        if let Some(u) = s(o, "user") {
            a.dav.user = u;
        }
    }
    if let Some(o) = v.get("carddav").filter(|o| o.is_object()) {
        if let Some(u) = s(o, "url") {
            a.carddav.url = u;
        }
        if let Some(u) = s(o, "user") {
            a.carddav.user = u;
        }
    }
    if let Some(list) = v.get("services").and_then(J::as_array) {
        for svc in [Service::Mail, Service::Calendar, Service::Notes, Service::Contacts] {
            let name = match svc {
                Service::Mail => "mail",
                Service::Calendar => "calendar",
                Service::Notes => "notes",
                Service::Contacts => "contacts",
            };
            a.services.set(svc, kind.offers(svc) && list.iter().any(|x| x.as_str() == Some(name)));
        }
    }
    if let Some(b) = v.get("save_sent").and_then(J::as_bool) {
        a.save_sent = b;
    }
    if let Some(n) = s(&v, "notes") {
        let src = match n.as_str() {
            "imap_folder" | "folder" => NotesSource::ImapFolder,
            "journal" => NotesSource::Journal,
            "keep" => NotesSource::Keep,
            _ => return Err(format!("Unknown notes source \u{201c}{n}\u{201d}")),
        };
        if kind.notes_sources().contains(&src) {
            a.notes_source = Some(src);
        }
    }
    if let Some(f) = s(&v, "notes_folder") {
        a.notes_folder = f;
    }
    let password = s(&v, "password").filter(|p| !p.is_empty() && kind.has_password());
    if kind != Kind::Google && kind != Kind::Caldav && a.email.is_empty() {
        return Err("The account code has no email address".into());
    }
    Ok((a, password))
}

/// an account as a code (the password included when given)
pub fn encode(a: &Account, password: Option<&str>) -> String {
    let server = |s: &crate::account::Server| json!({"host": s.host, "port": s.port, "security": security_name(s.security), "user": s.user});
    let mut services = Vec::new();
    for (svc, n) in [(Service::Mail, "mail"), (Service::Calendar, "calendar"), (Service::Notes, "notes"), (Service::Contacts, "contacts")] {
        if a.services.get(svc) {
            services.push(n);
        }
    }
    let mut v = json!({"v": 1, "kind": kind_name(a.kind), "email": a.email, "services": services});
    if !a.name.is_empty() {
        v["name"] = json!(a.name);
    }
    if a.kind != Kind::Caldav && a.kind != Kind::Google {
        v["incoming"] = server(&a.incoming);
        v["smtp"] = server(&a.smtp);
        v["save_sent"] = json!(a.save_sent);
    }
    if !a.dav.url.is_empty() {
        v["dav"] = json!({"url": a.dav.url, "user": a.dav.user});
    }
    if !a.carddav.url.is_empty() {
        v["carddav"] = json!({"url": a.carddav.url, "user": a.carddav.user});
    }
    if let Some(p) = password.filter(|p| !p.is_empty()) {
        v["password"] = json!(p);
    }
    format!("{PREFIX}{v}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_provider_code_needs_little() {
        let (a, p) = parse(r#"titan-account:{"v":1,"kind":"fastmail","email":"me@example.com","password":"abcd efgh"}"#).unwrap();
        assert_eq!(a.kind, Kind::Fastmail);
        assert_eq!(a.incoming.host, "imap.fastmail.com");
        assert_eq!(a.dav.url, "https://caldav.fastmail.com/");
        assert_eq!(p.as_deref(), Some("abcd efgh"));
        assert!(a.services.mail && a.services.calendar);
    }

    #[test]
    fn own_servers_and_round_trip() {
        let text = r#"TITAN-ACCOUNT: {"kind":"imap","email":"me@example.org","name":"Me","password":"pw",
            "incoming":{"host":"mail.example.org","port":"143","security":"starttls"},
            "smtp":{"port":465,"security":"tls","user":"me"},"services":["mail","notes"],"notes":"imap_folder"}"#;
        let (a, p) = parse(text).unwrap();
        assert_eq!((a.incoming.host.as_str(), a.incoming.port, a.incoming.security), ("mail.example.org", 143, Security::StartTls));
        assert_eq!(a.incoming.user, "me@example.org", "unset fields keep the preset's");
        assert_eq!((a.smtp.host.as_str(), a.smtp.port, a.smtp.user.as_str()), ("smtp.example.org", 465, "me"));
        assert!(a.services.mail && a.services.notes && !a.services.calendar);
        let (b, q) = parse(&encode(&a, p.as_deref())).unwrap();
        assert_eq!((b.incoming, b.smtp, b.services, b.name, q), (a.incoming, a.smtp, a.services, a.name, p));
    }

    #[test]
    fn refuses_what_it_cant_use() {
        assert!(parse("WIFI:S:x;;").is_err());
        assert!(parse("titan-account:{\"kind\":\"exchange\",\"email\":\"a@b\"}").is_err());
        assert!(parse("titan-account:{\"kind\":\"imap\"}").is_err(), "no address");
        assert!(parse("titan-account:{\"v\":2,\"kind\":\"imap\",\"email\":\"a@b\"}").is_err());
        // Google signs in: a password in its code is dropped
        let (g, p) = parse("titan-account:{\"kind\":\"google\",\"email\":\"a@gmail.com\",\"password\":\"x\"}").unwrap();
        assert_eq!((g.kind, p), (Kind::Google, None));
    }
}
