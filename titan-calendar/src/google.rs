//! Google Calendar API v3 over HTTPS (ureq, rustls with the Mozilla roots). The access token is
//! the shared accounts' (titan-account: the Accounts app signs in, with the calendar.readonly and
//! calendar.events scopes): a source gives it, refreshed when it has run out, and again when
//! Google refuses it.

use crate::model::{Calendar, Event};
use serde::Deserialize;
use serde_json::Value;
use std::time::Duration;

pub use titan_account::google::{Error, Result};

pub const API: &str = "https://www.googleapis.com/calendar/v3";

const EVENT_FIELDS: &str = "items(id,status,summary,location,description,start,end,recurringEventId,recurrence,htmlLink),nextPageToken";
const CALENDAR_FIELDS: &str = "items(id,summary,summaryOverride,backgroundColor,accessRole,primary),nextPageToken";

/// Google's message from an error body ({"error": {"message"}} or {"error_description"})
fn google_message(body: &str) -> String {
    let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    v["error"]["message"]
        .as_str()
        .or(v["error_description"].as_str())
        .or(v["error"].as_str())
        .map(str::to_string)
        .unwrap_or_else(|| body.chars().take(200).collect())
}

fn from_ureq(e: ureq::Error) -> Error {
    match e {
        ureq::Error::Status(code, r) => Error::Http(code, google_message(&r.into_string().unwrap_or_default())),
        ureq::Error::Transport(t) => Error::Offline(t.to_string()),
    }
}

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

fn query(params: &[(&str, &str)]) -> String {
    params.iter().map(|(k, v)| format!("{k}={}", enc(v))).collect::<Vec<_>>().join("&")
}

/// gives an access token; `true`: a new one (the last was refused)
pub type TokenSource = Box<dyn FnMut(bool) -> Result<String> + Send>;

// ---- the API ----

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(10)).timeout(Duration::from_secs(40)).user_agent("titan-calendar/0.1").build()
}

pub struct Api {
    pub base: String,
    source: TokenSource,
    access: String,
    agent: ureq::Agent,
}

impl Api {
    pub fn new(source: TokenSource) -> Api {
        Api { base: API.into(), source, access: String::new(), agent: agent() }
    }

    /// an account's, from the shared accounts' directory
    pub fn for_account(dir: std::path::PathBuf, id: String) -> Api {
        Api::new(Box::new(move |force| titan_account::google::fresh_token(&dir, &id, titan_account::google::TOKEN_URL, force)))
    }

    /// a call with the access token (a new one once, if Google refuses it: 401)
    fn call(&mut self, method: &str, path: &str, body: Option<&Value>) -> Result<Option<Value>> {
        if self.access.is_empty() {
            self.access = (self.source)(false)?;
        }
        let url = format!("{}{path}", self.base);
        for attempt in 0..2 {
            let req = self.agent.request(method, &url).set("Authorization", &format!("Bearer {}", self.access));
            let r = match body {
                Some(b) => req.send_json(b.clone()),
                None => req.call(),
            };
            match r {
                Ok(r) if r.status() == 204 => return Ok(None),
                Ok(r) => {
                    let text = r.into_string().map_err(|e| Error::Offline(e.to_string()))?;
                    return Ok(if text.trim().is_empty() { None } else { Some(serde_json::from_str(&text).map_err(|e| Error::Other(e.to_string()))?) });
                }
                Err(ureq::Error::Status(401, _)) if attempt == 0 => self.access = (self.source)(true)?,
                // refused again with a new token: the sign-in is no good
                Err(ureq::Error::Status(401, r)) => return Err(Error::SignedOut(google_message(&r.into_string().unwrap_or_default()))),
                Err(e) => return Err(from_ureq(e)),
            }
        }
        Err(Error::SignedOut("Google refused the sign-in".into()))
    }

    fn pages<T: for<'de> Deserialize<'de>>(&mut self, path: &str, params: &[(&str, &str)]) -> Result<Vec<T>> {
        let mut out = Vec::new();
        let mut page: Option<String> = None;
        loop {
            let mut p = params.to_vec();
            if let Some(t) = &page {
                p.push(("pageToken", t));
            }
            let v = self.call("GET", &format!("{path}?{}", query(&p)), None)?.unwrap_or(Value::Null);
            if let Some(items) = v["items"].as_array() {
                for it in items {
                    if let Ok(x) = serde_json::from_value(it.clone()) {
                        out.push(x);
                    }
                }
            }
            match v["nextPageToken"].as_str() {
                Some(t) => page = Some(t.to_string()),
                None => return Ok(out),
            }
        }
    }

    pub fn calendars(&mut self) -> Result<Vec<Calendar>> {
        self.pages("/users/me/calendarList", &[("maxResults", "250"), ("fields", CALENDAR_FIELDS)])
    }

    /// a calendar's events between two moments (RFC 3339), repeating ones as their occurrences
    pub fn events(&mut self, cal: &str, time_min: &str, time_max: &str) -> Result<Vec<Event>> {
        self.pages(
            &format!("/calendars/{}/events", enc(cal)),
            &[("singleEvents", "true"), ("timeMin", time_min), ("timeMax", time_max), ("maxResults", "2500"), ("fields", EVENT_FIELDS)],
        )
    }

    pub fn insert(&mut self, cal: &str, body: &Value) -> Result<Event> {
        let v = self.call("POST", &format!("/calendars/{}/events", enc(cal)), Some(body))?;
        serde_json::from_value(v.unwrap_or(Value::Null)).map_err(|e| Error::Other(e.to_string()))
    }

    pub fn patch(&mut self, cal: &str, id: &str, body: &Value) -> Result<Event> {
        let v = self.call("PATCH", &format!("/calendars/{}/events/{}", enc(cal), enc(id)), Some(body))?;
        serde_json::from_value(v.unwrap_or(Value::Null)).map_err(|e| Error::Other(e.to_string()))
    }

    /// gone already (404, 410) counts as done
    pub fn delete(&mut self, cal: &str, id: &str) -> Result<()> {
        match self.call("DELETE", &format!("/calendars/{}/events/{}", enc(cal), enc(id)), None) {
            Ok(_) | Err(Error::Http(404 | 410, _)) => Ok(()),
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
pub mod mock {
    //! a small HTTP server for the tests: canned answers by method and a piece of the target (the
    //! first route that matches), the requests it saw kept
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        sync::{Arc, Mutex},
    };

    #[derive(Clone, Debug)]
    pub struct Seen {
        pub method: String,
        pub target: String,
        pub auth: String,
        pub body: String,
    }

    pub type Route = (&'static str, &'static str, u16, String);

    pub fn serve(routes: Vec<Route>) -> (String, Arc<Mutex<Vec<Seen>>>) {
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
                let (mut len, mut auth) = (0usize, String::new());
                loop {
                    let mut h = String::new();
                    if r.read_line(&mut h).is_err() || h.trim().is_empty() {
                        break;
                    }
                    let (k, v) = h.split_once(':').unwrap_or(("", ""));
                    match k.to_ascii_lowercase().as_str() {
                        "content-length" => len = v.trim().parse().unwrap_or(0),
                        "authorization" => auth = v.trim().to_string(),
                        _ => {}
                    }
                }
                let mut body = vec![0u8; len];
                let _ = r.read_exact(&mut body);
                let body = String::from_utf8_lossy(&body).into_owned();
                s2.lock().unwrap().push(Seen { method: method.clone(), target: target.clone(), auth: auth.clone(), body });
                let (code, text) = routes
                    .iter()
                    .find(|(m, p, _, _)| *m == method && target.contains(p))
                    .map(|(_, _, c, t)| (*c, t.clone()))
                    .unwrap_or((404, r#"{"error":{"message":"no route"}}"#.into()));
                let _ = write!(st, "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}", text.len());
            }
        });
        (base, seen)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    /// a token source counting its calls: (call, forced)
    fn source(log: Arc<Mutex<Vec<bool>>>) -> TokenSource {
        Box::new(move |force| {
            log.lock().unwrap().push(force);
            Ok(if force { "fresh".into() } else { "old".into() })
        })
    }

    #[test]
    fn percent_coding() {
        assert_eq!(enc("a@b.com#x y"), "a%40b.com%23x%20y");
    }

    #[test]
    fn api_pages_refresh_and_writes() {
        let page1 = json!({"items": [{"id": "a", "summary": "A", "start": {"date": "2026-11-12"}, "end": {"date": "2026-11-13"}}], "nextPageToken": "p2"});
        let page2 = json!({"items": [{"id": "b", "status": "cancelled"}]});
        let (base, seen) = mock::serve(vec![
            ("GET", "/users/me/calendarList", 200, r##"{"items":[{"id":"me@x.com","summary":"Me","accessRole":"owner","backgroundColor":"#123456"}]}"##.into()),
            ("POST", "/calendars/me%40x.com/events", 200, r#"{"id":"new1","summary":"N","start":{"date":"2026-11-12"},"end":{"date":"2026-11-13"}}"#.into()),
            ("DELETE", "/calendars/me%40x.com/events/gone", 410, r#"{"error":{"message":"Resource has been deleted"}}"#.into()),
            ("PATCH", "/calendars/me%40x.com/events/a", 403, r#"{"error":{"message":"Forbidden"}}"#.into()),
        ]);
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut api = Api::new(source(log.clone()));
        api.base = base.clone();
        let cals = api.calendars().unwrap();
        assert_eq!(cals[0].name(), "Me");
        assert_eq!(seen.lock().unwrap()[0].auth, "Bearer old");
        let e = api.insert("me@x.com", &json!({"summary": "N"})).unwrap();
        assert_eq!(e.id, "new1");
        api.delete("me@x.com", "gone").unwrap();
        match api.patch("me@x.com", "a", &json!({"summary": "x"})) {
            Err(Error::Http(403, m)) => assert_eq!(m, "Forbidden"),
            r => panic!("{r:?}"),
        }
        // asked once for all of those
        assert_eq!(*log.lock().unwrap(), [false]);
        // pagination: the second page asked for by its token
        let (pbase, pseen) = mock::serve(vec![("GET", "pageToken=p2", 200, page2.to_string()), ("GET", "/calendars/c/events?singleEvents=true&timeMin=t0", 200, page1.to_string())]);
        api.base = pbase;
        let ev = api.events("c", "t0", "t1").unwrap();
        assert_eq!(ev.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), ["a", "b"]);
        assert_eq!(pseen.lock().unwrap().len(), 2);
    }

    #[test]
    fn refused_token_asks_for_a_new_one_once() {
        let (base, seen) = mock::serve(vec![("GET", "/users/me/calendarList", 401, r#"{"error":{"message":"Invalid Credentials"}}"#.into())]);
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut api = Api::new(source(log.clone()));
        api.base = base;
        assert!(matches!(api.calendars(), Err(Error::SignedOut(_))));
        assert_eq!(*log.lock().unwrap(), [false, true]);
        let s = seen.lock().unwrap();
        assert_eq!((s[0].auth.as_str(), s[1].auth.as_str()), ("Bearer old", "Bearer fresh"));
        assert!(s.iter().all(|x| x.method == "GET" && x.body.is_empty()));
        // a source that can't give one: signed out
        let mut api = Api::new(Box::new(|_| Err(Error::SignedOut("not signed in".into()))));
        assert!(matches!(api.calendars(), Err(Error::SignedOut(_))));
    }

    #[test]
    fn offline_is_offline() {
        let mut api = Api::new(Box::new(|_| Ok("a".into())));
        api.base = "http://127.0.0.1:1".into();
        assert!(matches!(api.calendars(), Err(Error::Offline(_))));
    }
}
