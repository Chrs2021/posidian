//! Google accounts: OAuth 2.0 for installed apps, the loopback redirect with PKCE (RFC 7636). One
//! sign-in per account covers the services it's used for: Mail (https://mail.google.com/, what
//! IMAP and SMTP take by XOAUTH2; Google has no narrower scope for them), Calendar (the Calendar
//! API: calendar.readonly and calendar.events) and Notes (Keep, whose API serves Google Workspace
//! accounts only) and Contacts (CardDAV); always "openid email", so the ID token names the address signed in. The token
//! keeps the scopes granted, so a service turned on later asks for a new sign-in.
//!
//! The OAuth client is the user's own ("Desktop app" in the Google Cloud console), client.json in
//! the accounts' directory (Calendar's or Mail's own, from before, are used when there's none).
//! The apps ship with no client. A token is kept per account (token-ID.json, 0600).

use crate::account::{Account, Service, write_private};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

pub const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
pub const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
pub const BASE_SCOPES: &str = "openid email";

/// what a service needs
pub fn scope(s: Service) -> &'static str {
    match s {
        Service::Mail => "https://mail.google.com/",
        Service::Calendar => "https://www.googleapis.com/auth/calendar.readonly https://www.googleapis.com/auth/calendar.events",
        Service::Notes => "https://www.googleapis.com/auth/keep",
        Service::Contacts => "https://www.googleapis.com/auth/carddav",
    }
}

/// what a service needs on this account: notes in Keep need Keep's scope; notes in Gmail's
/// "Notes" label need only the mail scope (asking for Keep's fails a personal account's whole
/// sign-in with invalid_scope: the Keep API serves Workspace accounts only)
pub fn scope_for(a: &Account, s: Service) -> &'static str {
    match (s, a.notes_in()) {
        (Service::Notes, Some(crate::account::NotesSource::Keep)) => scope(Service::Notes),
        (Service::Notes, _) => scope(Service::Mail),
        _ => scope(s),
    }
}

/// the scopes an account's services need, with openid and email
pub fn scopes_for(a: &Account) -> String {
    let mut v = vec![BASE_SCOPES];
    for s in [Service::Mail, Service::Calendar, Service::Notes, Service::Contacts] {
        if a.services.get(s) && !v.contains(&scope_for(a, s)) {
            v.push(scope_for(a, s));
        }
    }
    v.join(" ")
}

#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    /// no answer: try again later
    Offline(String),
    /// signed out, or Google refused the token: sign in again
    SignedOut(String),
    /// Google answered with an error
    Http(u16, String),
    Other(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Error::Offline(s) => write!(f, "No connection: {s}"),
            Error::SignedOut(s) => write!(f, "Signed out: {s}"),
            Error::Http(c, s) => write!(f, "Google said {c}: {s}"),
            Error::Other(s) => f.write_str(s),
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

pub fn enc(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => o.push(b as char),
            _ => o.push_str(&format!("%{b:02X}")),
        }
    }
    o
}

pub fn dec(s: &str) -> String {
    let b = s.as_bytes();
    let mut o = Vec::new();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => o.push(b' '),
            b'%' if i + 2 < b.len() => match u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16) {
                Ok(v) => {
                    o.push(v);
                    i += 2;
                }
                Err(_) => o.push(b'%'),
            },
            c => o.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&o).into_owned()
}

fn query(params: &[(&str, &str)]) -> String {
    params.iter().map(|(k, v)| format!("{k}={}", enc(v))).collect::<Vec<_>>().join("&")
}

/// the OAuth client: Google's downloaded JSON ({"installed": {...}}), or the two fields alone
#[derive(Clone, Debug)]
pub struct Client {
    pub id: String,
    pub secret: String,
}

impl Client {
    fn from_file(p: &Path) -> Option<Client> {
        let v: Value = serde_json::from_slice(&std::fs::read(p).ok()?).ok()?;
        let o = if v["installed"].is_object() {
            &v["installed"]
        } else if v["web"].is_object() {
            &v["web"]
        } else {
            &v
        };
        Some(Client { id: o["client_id"].as_str()?.to_string(), secret: o["client_secret"].as_str().unwrap_or("").to_string() })
    }

    /// client.json here, else Calendar's or Mail's own (the same user's client)
    pub fn load(dir: &Path) -> Option<Client> {
        Self::from_file(&dir.join("client.json"))
            .or_else(|| Self::from_file(&dir.parent()?.join("titan-calendar/client.json")))
            .or_else(|| Self::from_file(&dir.parent()?.join("titan-mail/client.json")))
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Token {
    pub access_token: String,
    pub refresh_token: String,
    /// Unix seconds
    pub expires_at: i64,
    /// the address signed in (from the ID token)
    #[serde(default)]
    pub email: String,
    /// the scopes granted, space-separated
    #[serde(default)]
    pub scopes: String,
}

impl Token {
    pub fn path(dir: &Path, id: &str) -> PathBuf {
        dir.join(format!("token-{id}.json"))
    }

    pub fn load(dir: &Path, id: &str) -> Option<Token> {
        serde_json::from_slice(&std::fs::read(Self::path(dir, id)).ok()?).ok()
    }

    pub fn save(&self, dir: &Path, id: &str) -> io::Result<()> {
        write_private(&Self::path(dir, id), &serde_json::to_vec(self).map_err(io::Error::other)?)
    }

    /// granted what a service needs
    pub fn has(&self, s: Service) -> bool {
        let granted: Vec<&str> = self.scopes.split_whitespace().collect();
        scope(s).split_whitespace().all(|x| granted.contains(&x))
    }

    /// granted what a service needs on this account
    pub fn allows(&self, a: &Account, s: Service) -> bool {
        let granted: Vec<&str> = self.scopes.split_whitespace().collect();
        scope_for(a, s).split_whitespace().all(|x| granted.contains(&x))
    }

    /// granted all an account's services need
    pub fn covers(&self, a: &Account) -> bool {
        [Service::Mail, Service::Calendar, Service::Notes, Service::Contacts].iter().all(|s| !a.services.get(*s) || self.allows(a, *s))
    }
}

fn now() -> i64 {
    jiff::Timestamp::now().as_second()
}

fn random_b64(n: usize) -> String {
    let mut b = vec![0u8; n];
    if std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).is_err() {
        let t = jiff::Timestamp::now().as_nanosecond() as u128;
        for (i, x) in b.iter_mut().enumerate() {
            *x = (t >> ((i % 16) * 8)) as u8 ^ (i as u8).wrapping_mul(151);
        }
    }
    URL_SAFE_NO_PAD.encode(b)
}

/// a sign-in under way: the page to open, and the listener Google's redirect comes back to
pub struct SignIn {
    pub url: String,
    listener: TcpListener,
    pub redirect: String,
    verifier: String,
    state: String,
}

/// start a sign-in for `scopes`: listen on a free loopback port, make the consent page's address
/// (`hint`: the address, if known, so Google offers that account)
pub fn begin_sign_in(client: &Client, auth_url: &str, hint: &str, scopes: &str) -> io::Result<SignIn> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let redirect = format!("http://127.0.0.1:{}", listener.local_addr()?.port());
    let verifier = random_b64(48);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let state = random_b64(16);
    let mut params = vec![
        ("client_id", client.id.as_str()),
        ("redirect_uri", redirect.as_str()),
        ("response_type", "code"),
        ("scope", scopes),
        ("code_challenge", challenge.as_str()),
        ("code_challenge_method", "S256"),
        ("state", state.as_str()),
        ("access_type", "offline"),
        ("prompt", "consent"),
    ];
    if !hint.is_empty() {
        params.push(("login_hint", hint));
    }
    let url = format!("{auth_url}?{}", query(&params));
    Ok(SignIn { url, listener, redirect, verifier, state })
}

fn reply(mut s: &TcpStream, ok: bool) {
    let msg = if ok { "Signed in. You can close this tab and go back to Accounts." } else { "Sign-in didn't finish. Go back to Accounts and try again." };
    let body = format!(
        "<!doctype html><meta charset=utf-8><meta name=viewport content=\"width=device-width\"><title>Accounts</title>\
         <body style=\"font:20px sans-serif;background:#123;color:#fff;padding:2em\"><p>{msg}</p></body>"
    );
    let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
}

/// wait for Google's redirect (until `timeout`, or `cancel`), then trade the code for a token
pub fn finish_sign_in(s: SignIn, client: &Client, token_url: &str, timeout: Duration, cancel: &AtomicBool) -> Result<Token> {
    s.listener.set_nonblocking(true).map_err(|e| Error::Other(e.to_string()))?;
    let end = Instant::now() + timeout;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Other("cancelled".into()));
        }
        if Instant::now() > end {
            return Err(Error::Other("no answer from the browser".into()));
        }
        let stream = match s.listener.accept() {
            Ok((st, _)) => st,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
            Err(e) => return Err(Error::Other(e.to_string())),
        };
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let mut line = String::new();
        if BufReader::new(&stream).read_line(&mut line).is_err() {
            continue;
        }
        // "GET /?state=...&code=... HTTP/1.1"; anything else (a favicon) is answered and ignored
        let target = line.split_whitespace().nth(1).unwrap_or("");
        let q = target.split_once('?').map(|x| x.1).unwrap_or("");
        let get = |k: &str| q.split('&').filter_map(|p| p.split_once('=')).find(|(a, _)| *a == k).map(|(_, v)| dec(v));
        if get("state").is_none() {
            reply(&stream, false);
            continue;
        }
        if get("state").as_deref() != Some(s.state.as_str()) {
            reply(&stream, false);
            return Err(Error::Other("the browser's answer didn't match this sign-in".into()));
        }
        if let Some(e) = get("error") {
            reply(&stream, false);
            return Err(Error::SignedOut(if e == "access_denied" { "access was denied".into() } else { e }));
        }
        let Some(code) = get("code") else {
            reply(&stream, false);
            return Err(Error::Other("no code in Google's answer".into()));
        };
        let t = exchange(
            token_url,
            &[
                ("code", &code),
                ("client_id", &client.id),
                ("client_secret", &client.secret),
                ("redirect_uri", &s.redirect),
                ("grant_type", "authorization_code"),
                ("code_verifier", &s.verifier),
            ],
            None,
        );
        reply(&stream, t.is_ok());
        return t;
    }
}

fn agent() -> ureq::Agent {
    crate::tls::agent("titan-accounts")
}

fn message(body: &str) -> String {
    let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    v["error_description"].as_str().or(v["error"]["message"].as_str()).or(v["error"].as_str()).map(str::to_string).unwrap_or_else(|| body.chars().take(200).collect())
}

/// the address in an ID token's claims (a JWT straight from Google's token endpoint, over TLS:
/// read, not verified)
pub fn id_token_email(jwt: &str) -> Option<String> {
    let claims = URL_SAFE_NO_PAD.decode(jwt.split('.').nth(1)?.trim_end_matches('=')).ok()?;
    let v: Value = serde_json::from_slice(&claims).ok()?;
    v["email"].as_str().map(str::to_string)
}

/// a token request; `keep` the refresh token and address when Google sends none back (a refresh)
fn exchange(token_url: &str, form: &[(&str, &str)], keep: Option<&Token>) -> Result<Token> {
    let v: Value = match agent().post(token_url).send_form(form) {
        Ok(r) => r.into_json().map_err(|e| Error::Other(e.to_string()))?,
        Err(ureq::Error::Status(code, r)) => {
            let body = r.into_string().unwrap_or_default();
            let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
            if v["error"] == "invalid_grant" {
                return Err(Error::SignedOut(format!("Google signed this account out ({}): sign in again", message(&body))));
            }
            return Err(Error::Http(code, message(&body)));
        }
        Err(ureq::Error::Transport(t)) => return Err(Error::Offline(t.to_string())),
    };
    let access = v["access_token"].as_str().ok_or_else(|| Error::Other("no access token in Google's answer".into()))?;
    let refresh = v["refresh_token"].as_str().map(str::to_string).or(keep.map(|k| k.refresh_token.clone())).ok_or_else(|| Error::Other("no refresh token in Google's answer".into()))?;
    let email = v["id_token"].as_str().and_then(id_token_email).or(keep.map(|k| k.email.clone())).unwrap_or_default();
    let scopes = v["scope"].as_str().map(str::to_string).or(keep.map(|k| k.scopes.clone())).unwrap_or_default();
    Ok(Token { access_token: access.into(), refresh_token: refresh, expires_at: now() + v["expires_in"].as_i64().unwrap_or(3600), email, scopes })
}

pub fn refresh(client: &Client, token: &Token, token_url: &str) -> Result<Token> {
    exchange(
        token_url,
        &[("client_id", &client.id), ("client_secret", &client.secret), ("refresh_token", &token.refresh_token), ("grant_type", "refresh_token")],
        Some(token),
    )
}

/// an account's access token, refreshed (and kept) when it has a minute or less left
pub fn access_token(dir: &Path, id: &str, token_url: &str) -> Result<String> {
    fresh_token(dir, id, token_url, false)
}

/// the same, refreshed even if it hasn't expired (`force`: the API refused it)
pub fn fresh_token(dir: &Path, id: &str, token_url: &str, force: bool) -> Result<String> {
    if force {
        let t = Token::load(dir, id).ok_or_else(|| Error::SignedOut("not signed in to Google".into()))?;
        let c = Client::load(dir).ok_or_else(|| Error::SignedOut("no OAuth client (client.json)".into()))?;
        let n = refresh(&c, &t, token_url)?;
        let _ = n.save(dir, id);
        return Ok(n.access_token);
    }
    let t = Token::load(dir, id).ok_or_else(|| Error::SignedOut("not signed in to Google".into()))?;
    if t.expires_at - 60 > now() {
        return Ok(t.access_token);
    }
    let c = Client::load(dir).ok_or_else(|| Error::SignedOut("no OAuth client (client.json)".into()))?;
    let n = refresh(&c, &t, token_url)?;
    let _ = n.save(dir, id);
    Ok(n.access_token)
}

#[cfg(test)]
pub mod mock {
    //! a small HTTP server: canned answers by method and a piece of the target, requests kept
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        sync::{Arc, Mutex},
    };

    pub type Route = (&'static str, &'static str, u16, String);

    pub fn serve(routes: Vec<Route>) -> (String, Arc<Mutex<Vec<String>>>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s2 = seen.clone();
        std::thread::spawn(move || {
            for st in l.incoming() {
                let Ok(mut st) = st else { continue };
                let mut r = BufReader::new(st.try_clone().unwrap());
                let mut line = String::new();
                if r.read_line(&mut line).is_err() || line.is_empty() {
                    continue;
                }
                let mut parts = line.split_whitespace();
                let (method, target) = (parts.next().unwrap_or("").to_string(), parts.next().unwrap_or("").to_string());
                let mut len = 0usize;
                loop {
                    let mut h = String::new();
                    if r.read_line(&mut h).is_err() || h.trim().is_empty() {
                        break;
                    }
                    if let Some((k, v)) = h.split_once(':')
                        && k.eq_ignore_ascii_case("content-length")
                    {
                        len = v.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0u8; len];
                let _ = r.read_exact(&mut body);
                s2.lock().unwrap().push(String::from_utf8_lossy(&body).into_owned());
                let (code, text) = routes.iter().find(|(m, p, _, _)| *m == method && target.contains(p)).map(|(_, _, c, t)| (*c, t.clone())).unwrap_or((404, "{}".into()));
                let _ = write!(st, "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}", text.len());
            }
        });
        (base, seen)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scopes_follow_services() {
        let mut a = crate::account::Account::preset(crate::account::Kind::Google, "me@gmail.com");
        assert_eq!(scopes_for(&a), format!("openid email https://mail.google.com/ {} {}", scope(Service::Calendar), scope(Service::Contacts)));
        let t = Token { scopes: scopes_for(&a), ..Default::default() };
        assert!(t.covers(&a));
        // notes in Gmail's label: the mail scope does; no Keep asked for
        a.services.notes = true;
        assert!(t.covers(&a));
        assert!(!scopes_for(&a).contains("keep"));
        // a personal account saved with Keep: still no Keep (Google refuses it: invalid_scope)
        a.notes_source = Some(crate::account::NotesSource::Keep);
        assert!(!scopes_for(&a).contains("keep") && t.covers(&a));
        // a Workspace account with Keep: Keep asked for
        a.email = "me@example.org".into();
        assert!(scopes_for(&a).contains("/auth/keep") && !t.covers(&a));
    }

    fn client() -> Client {
        Client { id: "cid.apps.googleusercontent.com".into(), secret: "sec".into() }
    }

    fn jwt(email: &str) -> String {
        format!("e30.{}.sig", URL_SAFE_NO_PAD.encode(format!("{{\"email\":\"{email}\",\"email_verified\":true}}")))
    }

    #[test]
    fn sign_in_loopback_with_pkce() {
        let answer = format!("{{\"access_token\":\"at1\",\"refresh_token\":\"rt1\",\"expires_in\":3599,\"scope\":\"openid https://mail.google.com/ email\",\"id_token\":\"{}\"}}", jwt("me@gmail.com"));
        let (base, seen) = mock::serve(vec![("POST", "/token", 200, answer)]);
        let s = begin_sign_in(&client(), "https://accounts.example/auth", "me@gmail.com", "https://mail.google.com/ openid email").unwrap();
        let state = s.url.split("state=").nth(1).unwrap().split('&').next().unwrap().to_string();
        let redirect = s.redirect.clone();
        assert!(s.url.contains("code_challenge_method=S256") && s.url.contains("scope=https%3A%2F%2Fmail.google.com%2F%20openid%20email"));
        assert!(s.url.contains("login_hint=me%40gmail.com"));
        let browser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            let _ = ureq::get(&format!("{redirect}/favicon.ico")).call();
            ureq::get(&format!("{redirect}/?state={state}&code=4%2Fcode")).call().unwrap().into_string().unwrap()
        });
        let t = finish_sign_in(s, &client(), &format!("{base}/token"), Duration::from_secs(5), &AtomicBool::new(false)).unwrap();
        assert!(browser.join().unwrap().contains("Signed in"));
        assert_eq!((t.access_token.as_str(), t.refresh_token.as_str(), t.email.as_str()), ("at1", "rt1", "me@gmail.com"));
        assert!(t.has(Service::Mail) && !t.has(Service::Calendar));
        let form = seen.lock().unwrap()[0].clone();
        assert!(form.contains("code=4%2Fcode") && form.contains("code_verifier="));
    }

    #[test]
    fn state_mismatch_fails() {
        let s = begin_sign_in(&client(), "https://accounts.example/auth", "", BASE_SCOPES).unwrap();
        let redirect = s.redirect.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            let _ = ureq::get(&format!("{redirect}/?state=forged&code=x")).call();
        });
        assert!(finish_sign_in(s, &client(), "http://127.0.0.1:1/token", Duration::from_secs(5), &AtomicBool::new(false)).is_err());
    }

    #[test]
    fn access_token_refreshes_and_keeps() {
        let d = std::env::temp_dir().join(format!("titan-mail-google-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("client.json"), r#"{"installed":{"client_id":"x.apps","client_secret":"s"}}"#).unwrap();
        Token { access_token: "old".into(), refresh_token: "rt".into(), expires_at: 0, email: "me@gmail.com".into(), scopes: "s1".into() }.save(&d, "a1").unwrap();
        let (base, seen) = mock::serve(vec![("POST", "/token", 200, r#"{"access_token":"fresh","expires_in":3600}"#.into())]);
        assert_eq!(access_token(&d, "a1", &format!("{base}/token")).unwrap(), "fresh");
        assert!(seen.lock().unwrap()[0].contains("grant_type=refresh_token"));
        let t = Token::load(&d, "a1").unwrap();
        assert_eq!((t.refresh_token.as_str(), t.email.as_str(), t.scopes.as_str()), ("rt", "me@gmail.com", "s1"));
        // a fresh one is used as it is
        assert_eq!(access_token(&d, "a1", "http://127.0.0.1:1/token").unwrap(), "fresh");
        // Google refusing the refresh token signs the account out
        Token { access_token: "x".into(), refresh_token: "rt".into(), expires_at: 0, email: String::new(), scopes: String::new() }.save(&d, "a2").unwrap();
        let (base, _) = mock::serve(vec![("POST", "/token", 400, r#"{"error":"invalid_grant","error_description":"Token has been expired or revoked."}"#.into())]);
        assert!(matches!(access_token(&d, "a2", &format!("{base}/token")), Err(Error::SignedOut(_))));
        assert!(matches!(access_token(&d, "none", "x"), Err(Error::SignedOut(_))));
        let _ = std::fs::remove_dir_all(&d);
    }
}
