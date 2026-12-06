//! CalDAV (RFC 4791) over WebDAV, with HTTP Basic sign-in (iCloud's and Fastmail's app passwords,
//! Nextcloud, Radicale): finding the user's calendars (the start URL, else /.well-known/caldav, its
//! current-user-principal, that one's calendar-home-set, then the collections there), listing
//! the events in a time window (as stored, for ical.rs to expand: Radicale 3.2.3's own
//! expansion gives every occurrence the series' first start), the journal entries (notes), and reading, writing (If-Match on the
//! ETag, If-None-Match for a new one) and deleting objects. WebDAV's methods aren't redirected
//! by the HTTP library, so 301-308 are followed here.

use crate::tls;
use quick_xml::events::Event as X;
use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    /// no answer: try again later
    Offline(String),
    /// the user name or password was refused (401)
    Auth(String),
    /// the server answered with an error
    Http(u16, String),
    Other(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Error::Offline(s) => write!(f, "No connection: {s}"),
            Error::Auth(s) => write!(f, "Sign-in refused: {s}"),
            Error::Http(c, s) => write!(f, "The server said {c}{}", if s.is_empty() { String::new() } else { format!(": {s}") }),
            Error::Other(s) => f.write_str(s),
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

// ---- XML ----

/// an element: its local name (namespaces dropped: DAV's, CalDAV's and Apple's names don't
/// clash where it matters here), its text, its children
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Node {
    pub name: String,
    pub text: String,
    pub kids: Vec<Node>,
}

impl Node {
    pub fn kid(&self, name: &str) -> Option<&Node> {
        self.kids.iter().find(|k| k.name == name)
    }

    /// the first at the end of a path of names
    pub fn at(&self, path: &[&str]) -> Option<&Node> {
        let mut n = self;
        for p in path {
            n = n.kid(p)?;
        }
        Some(n)
    }

    pub fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Node> {
        self.kids.iter().filter(move |k| k.name == name)
    }

    /// anywhere below
    pub fn find(&self, name: &str) -> Option<&Node> {
        self.kids.iter().find_map(|k| if k.name == name { Some(k) } else { k.find(name) })
    }
}

fn local(name: &[u8]) -> String {
    let n = String::from_utf8_lossy(name);
    n.rsplit(':').next().unwrap_or(&n).to_string()
}

pub fn parse_xml(text: &str) -> Option<Node> {
    let mut r = quick_xml::Reader::from_str(text);
    r.config_mut().trim_text(false);
    let mut stack: Vec<Node> = vec![Node::default()];
    loop {
        match r.read_event() {
            Ok(X::Start(e)) => stack.push(Node { name: local(e.name().as_ref()), ..Default::default() }),
            Ok(X::Empty(e)) => {
                let n = Node { name: local(e.name().as_ref()), ..Default::default() };
                stack.last_mut()?.kids.push(n);
            }
            Ok(X::End(_)) => {
                let n = stack.pop()?;
                stack.last_mut()?.kids.push(n);
            }
            Ok(X::Text(t)) => {
                let s = t.unescape().map(|c| c.into_owned()).unwrap_or_else(|_| String::from_utf8_lossy(&t).into_owned());
                stack.last_mut()?.text.push_str(&s);
            }
            Ok(X::CData(t)) => stack.last_mut()?.text.push_str(&String::from_utf8_lossy(&t)),
            Ok(X::Eof) => break,
            Err(_) => return None,
            _ => {}
        }
    }
    let mut root = stack.pop()?;
    if root.kids.len() == 1 { root.kids.pop() } else { Some(root) }
}

/// a multistatus response: (href, its properties found (200), the status line)
#[derive(Debug, Clone, PartialEq)]
pub struct Resp {
    pub href: String,
    pub props: Node,
}

fn responses(root: &Node) -> Vec<Resp> {
    root.all("response")
        .map(|r| {
            let href = r.kid("href").map(|h| h.text.trim().to_string()).unwrap_or_default();
            // the propstats that are 200 (missing properties come as 404)
            let mut props = Node { name: "prop".into(), ..Default::default() };
            for ps in r.all("propstat") {
                let ok = ps.kid("status").is_none_or(|s| s.text.contains(" 200"));
                if ok && let Some(p) = ps.kid("prop") {
                    props.kids.extend(p.kids.iter().cloned());
                }
            }
            Resp { href, props }
        })
        .collect()
}

// ---- URLs ----

/// scheme://host[:port]
pub fn origin(url: &str) -> &str {
    let after = url.find("://").map(|i| i + 3).unwrap_or(0);
    match url[after..].find('/') {
        Some(i) => &url[..after + i],
        None => url,
    }
}

/// an href against the URL it came from
pub fn join(base: &str, href: &str) -> String {
    let h = href.trim();
    if h.starts_with("http://") || h.starts_with("https://") {
        h.to_string()
    } else if h.starts_with('/') {
        format!("{}{h}", origin(base))
    } else {
        let dir = match base.rfind('/') {
            Some(i) if i >= origin(base).len() => &base[..=i],
            _ => base,
        };
        let sep = if dir.ends_with('/') { "" } else { "/" };
        format!("{dir}{sep}{h}")
    }
}

/// the same resource, however its path is written (percent-encoding, a trailing slash)
pub fn same(a: &str, b: &str) -> bool {
    let n = |s: &str| {
        let p = &s[origin(s).len()..];
        let p = p.replace("%40", "@").replace("%3A", ":").replace("%3a", ":");
        p.trim_end_matches('/').to_string()
    };
    n(a) == n(b)
}

// ---- the client ----

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Calendar {
    /// the collection's URL
    pub url: String,
    pub name: String,
    /// "#RRGGBB"
    pub color: Option<String>,
    /// VEVENT, VJOURNAL, VTODO (empty: the server didn't say: any)
    pub components: Vec<String>,
    pub writable: bool,
    /// changes whenever anything in it does
    pub ctag: Option<String>,
}

impl Calendar {
    pub fn has(&self, comp: &str) -> bool {
        self.components.is_empty() || self.components.iter().any(|c| c.eq_ignore_ascii_case(comp))
    }
}

/// a calendar object: its URL, ETag and text
#[derive(Debug, Clone, PartialEq)]
pub struct Object {
    pub url: String,
    pub etag: String,
    pub data: String,
}

pub struct Client {
    agent: ureq::Agent,
    auth: String,
}

/// an answer: the final URL (after redirects), status, ETag, Location, body
#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    pub url: String,
    pub code: u16,
    pub etag: String,
    pub location: Option<String>,
    pub text: String,
}

const PRINCIPAL: &str = r#"<?xml version="1.0" encoding="utf-8"?><d:propfind xmlns:d="DAV:"><d:prop><d:current-user-principal/></d:prop></d:propfind>"#;
const HOME: &str = r#"<?xml version="1.0" encoding="utf-8"?><d:propfind xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:prop><c:calendar-home-set/></d:prop></d:propfind>"#;
const CALENDARS: &str = r#"<?xml version="1.0" encoding="utf-8"?><d:propfind xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav" xmlns:cs="http://calendarserver.org/ns/" xmlns:a="http://apple.com/ns/ical/"><d:prop><d:resourcetype/><d:displayname/><a:calendar-color/><c:supported-calendar-component-set/><d:current-user-privilege-set/><cs:getctag/></d:prop></d:propfind>"#;

impl Client {
    pub fn new(user: &str, pass: &str) -> Client {
        use base64::{Engine, engine::general_purpose::STANDARD};
        Client { agent: tls::agent("titan-accounts"), auth: format!("Basic {}", STANDARD.encode(format!("{user}:{pass}"))) }
    }

    /// signed in with an OAuth access token (Google's CardDAV)
    pub fn bearer(token: &str) -> Client {
        Client { agent: tls::agent("titan-accounts"), auth: format!("Bearer {token}") }
    }

    /// a request; WebDAV methods' redirects followed; the final URL, the status, ETag, body
    pub fn request(&self, method: &str, url: &str, headers: &[(&str, &str)], body: Option<&str>) -> Result<(String, u16, String, String)> {
        let r = self.request_full(method, url, headers, body)?;
        Ok((r.url, r.code, r.etag, r.text))
    }

    /// the same, with the Location header too
    pub fn request_full(&self, method: &str, url: &str, headers: &[(&str, &str)], body: Option<&str>) -> Result<Reply> {
        let mut url = url.to_string();
        for _ in 0..6 {
            let mut req = self.agent.request(method, &url).set("Authorization", &self.auth);
            for (k, v) in headers {
                req = req.set(k, v);
            }
            if body.is_some() && !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("Content-Type")) {
                req = req.set("Content-Type", "application/xml; charset=utf-8");
            }
            let r = match body {
                Some(b) => req.send_string(b),
                None => req.call(),
            };
            let resp = match r {
                Ok(r) => r,
                Err(ureq::Error::Status(code, r)) => {
                    if (301..=308).contains(&code)
                        && let Some(loc) = r.header("Location")
                    {
                        url = join(&url, loc);
                        continue;
                    }
                    let text: String = r.into_string().unwrap_or_default().chars().take(300).collect();
                    let text = parse_xml(&text).and_then(|n| n.find("message").or(n.find("responsedescription")).map(|m| m.text.trim().to_string())).unwrap_or_default();
                    return Err(if code == 401 { Error::Auth("the user name or password".into()) } else { Error::Http(code, text) });
                }
                Err(ureq::Error::Transport(t)) => return Err(Error::Offline(t.to_string())),
            };
            let code = resp.status();
            if (301..=308).contains(&code)
                && let Some(loc) = resp.header("Location")
            {
                url = join(&url, loc);
                continue;
            }
            let etag = resp.header("ETag").unwrap_or("").to_string();
            let location = resp.header("Location").map(|l| join(&url, l));
            let text = resp.into_string().map_err(|e| Error::Offline(e.to_string()))?;
            return Ok(Reply { url, code, etag, location, text });
        }
        Err(Error::Other("too many redirects".into()))
    }

    fn multistatus(&self, method: &str, url: &str, depth: &str, body: &str) -> Result<(String, Vec<Resp>)> {
        let (url, _, _, text) = self.request(method, url, &[("Depth", depth)], Some(body))?;
        let root = parse_xml(&text).ok_or_else(|| Error::Other("the server's answer isn't XML".into()))?;
        Ok((url, responses(&root)))
    }

    fn principal_at(&self, url: &str) -> Result<Option<String>> {
        let (final_url, rs) = self.multistatus("PROPFIND", url, "0", PRINCIPAL)?;
        Ok(rs.iter().find_map(|r| r.props.at(&["current-user-principal", "href"]).map(|h| join(&final_url, &h.text))))
    }

    /// the user's calendar home, from a start URL (the server's, or a calendar's)
    pub fn home(&self, start: &str) -> Result<String> {
        let start = if start.contains("://") { start.to_string() } else { format!("https://{start}") };
        let principal = match self.principal_at(&start) {
            Ok(Some(p)) => p,
            Err(Error::Auth(e)) => return Err(Error::Auth(e)),
            Err(Error::Offline(e)) => return Err(Error::Offline(e)),
            _ => {
                let wk = format!("{}/.well-known/caldav", origin(&start));
                self.principal_at(&wk)?.ok_or_else(|| Error::Other("no CalDAV account found at this address".into()))?
            }
        };
        let (url, rs) = self.multistatus("PROPFIND", &principal, "0", HOME)?;
        rs.iter()
            .find_map(|r| r.props.at(&["calendar-home-set", "href"]).map(|h| join(&url, &h.text)))
            .ok_or_else(|| Error::Other("the server named no calendar home".into()))
    }

    /// the calendars in a home
    pub fn calendars(&self, home: &str) -> Result<Vec<Calendar>> {
        let (url, _, _, text) = self.request("PROPFIND", home, &[("Depth", "1")], Some(CALENDARS))?;
        let root = parse_xml(&text).ok_or_else(|| Error::Other("the server's answer isn't XML".into()))?;
        // the component set's <comp name="VEVENT"/> carries the name as an attribute
        let sets = component_sets(&text);
        let mut out = Vec::new();
        for r in responses(&root) {
            if r.props.at(&["resourcetype", "calendar"]).is_none() {
                continue;
            }
            let full = join(&url, &r.href);
            let privs: Vec<&str> = r.props.find("current-user-privilege-set").map(|p| p.all("privilege").flat_map(|x| x.kids.iter().map(|k| k.name.as_str())).collect()).unwrap_or_default();
            let writable = privs.is_empty() || privs.iter().any(|p| matches!(*p, "write" | "write-content" | "all" | "bind"));
            let name = r.props.kid("displayname").map(|d| d.text.trim().to_string()).filter(|s| !s.is_empty()).unwrap_or_else(|| {
                full.trim_end_matches('/').rsplit('/').next().unwrap_or("Calendar").to_string()
            });
            let color = r.props.kid("calendar-color").map(|c| c.text.trim().to_string()).filter(|c| c.starts_with('#') && c.len() >= 7).map(|c| c[..7].to_string());
            let components = sets.iter().find(|(h, _)| *h == r.href).map(|x| x.1.clone()).unwrap_or_default();
            out.push(Calendar { url: full, name, color, components, writable, ctag: r.props.kid("getctag").map(|c| c.text.trim().to_string()) });
        }
        Ok(out)
    }

    fn report(&self, cal: &str, body: &str) -> Result<Vec<Object>> {
        let (url, rs) = self.multistatus("REPORT", cal, "1", body)?;
        Ok(rs
            .into_iter()
            .filter_map(|r| {
                let data = r.props.kid("calendar-data")?.text.clone();
                Some(Object { url: join(&url, &r.href), etag: r.props.kid("getetag").map(|e| e.text.trim().to_string()).unwrap_or_default(), data })
            })
            .collect())
    }

    /// the events starting before `to` and ending after `from` (UTC, "20261101T000000Z"); with
    /// `expand`, the server sends each occurrence (RFC 4791 9.6.5)
    pub fn events(&self, cal: &str, from: &str, to: &str, expand: bool) -> Result<Vec<Object>> {
        let data = if expand { format!(r#"<c:calendar-data><c:expand start="{from}" end="{to}"/></c:calendar-data>"#) } else { "<c:calendar-data/>".into() };
        let body = format!(
            r#"<?xml version="1.0" encoding="utf-8"?><c:calendar-query xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:prop><d:getetag/>{data}</d:prop><c:filter><c:comp-filter name="VCALENDAR"><c:comp-filter name="VEVENT"><c:time-range start="{from}" end="{to}"/></c:comp-filter></c:comp-filter></c:filter></c:calendar-query>"#
        );
        self.report(cal, &body)
    }

    /// every journal entry (notes)
    pub fn journals(&self, cal: &str) -> Result<Vec<Object>> {
        let body = r#"<?xml version="1.0" encoding="utf-8"?><c:calendar-query xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:prop><d:getetag/><c:calendar-data/></d:prop><c:filter><c:comp-filter name="VCALENDAR"><c:comp-filter name="VJOURNAL"/></c:comp-filter></c:filter></c:calendar-query>"#;
        self.report(cal, body)
    }

    pub fn get(&self, url: &str) -> Result<Object> {
        let (u, _, etag, data) = self.request("GET", url, &[], None)?;
        Ok(Object { url: u, etag, data })
    }

    /// write an object: a new one (`etag` None: only if there's none there) or a change to the
    /// one with that ETag; the new ETag (empty if the server sent none)
    pub fn put(&self, url: &str, data: &str, etag: Option<&str>) -> Result<String> {
        self.put_as(url, data, etag, "text/calendar; charset=utf-8")
    }

    /// the same, of a content type (vCards: "text/vcard; charset=utf-8")
    pub fn put_as(&self, url: &str, data: &str, etag: Option<&str>, content_type: &str) -> Result<String> {
        let mut h = vec![("Content-Type", content_type)];
        match etag {
            Some(e) if !e.is_empty() => h.push(("If-Match", e)),
            Some(_) => {}
            None => h.push(("If-None-Match", "*")),
        }
        let (_, _, etag, _) = self.request("PUT", url, &h, Some(data))?;
        Ok(etag)
    }

    /// gone already (404) counts as done
    pub fn delete(&self, url: &str, etag: &str) -> Result<()> {
        let h: Vec<(&str, &str)> = if etag.is_empty() { vec![] } else { vec![("If-Match", etag)] };
        match self.request("DELETE", url, &h, None) {
            Ok(_) | Err(Error::Http(404 | 410, _)) => Ok(()),
            Err(e) => Err(e),
        }
    }
}

/// each response's <comp name="..."/> names, from a PROPFIND's raw XML (attributes)
fn component_sets(text: &str) -> Vec<(String, Vec<String>)> {
    let mut r = quick_xml::Reader::from_str(text);
    let mut out = Vec::new();
    let (mut href, mut comps, mut in_href, mut in_set) = (String::new(), Vec::new(), false, false);
    let push_comp = |e: &quick_xml::events::BytesStart, comps: &mut Vec<String>| {
        if local(e.name().as_ref()) == "comp"
            && let Some(a) = e.attributes().flatten().find(|a| local(a.key.as_ref()) == "name")
        {
            comps.push(String::from_utf8_lossy(&a.value).to_ascii_uppercase());
        }
    };
    loop {
        match r.read_event() {
            Ok(X::Start(e)) => match local(e.name().as_ref()).as_str() {
                "response" => {
                    href.clear();
                    comps.clear();
                }
                "href" => in_href = true,
                "supported-calendar-component-set" => in_set = true,
                _ if in_set => push_comp(&e, &mut comps),
                _ => {}
            },
            Ok(X::Empty(e)) if in_set => push_comp(&e, &mut comps),
            Ok(X::Text(t)) if in_href && href.is_empty() => href = t.unescape().map(|c| c.trim().to_string()).unwrap_or_default(),
            Ok(X::End(e)) => match local(e.name().as_ref()).as_str() {
                "href" => in_href = false,
                "supported-calendar-component-set" => in_set = false,
                "response" => out.push((href.clone(), comps.clone())),
                _ => {}
            },
            Ok(X::Eof) | Err(_) => break,
            _ => {}
        }
    }
    out
}

/// sign in and list the calendars (an account being set up)
pub fn check(start: &str, user: &str, pass: &str) -> Result<Vec<Calendar>> {
    let c = Client::new(user, pass);
    let home = c.home(start)?;
    c.calendars(&home)
}

/// the server's ETag for each object (an unchanged object needn't be read again)
pub fn etags(objs: &[Object]) -> HashMap<String, String> {
    objs.iter().map(|o| (o.url.clone(), o.etag.clone())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: &str = r#"<?xml version="1.0"?>
<d:multistatus xmlns:d="DAV:" xmlns:cal="urn:ietf:params:xml:ns:caldav" xmlns:cs="http://calendarserver.org/ns/" xmlns:ic="http://apple.com/ns/ical/">
 <d:response><d:href>/dav/calendars/me/</d:href>
  <d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>
 <d:response><d:href>/dav/calendars/me/work%40x/</d:href>
  <d:propstat><d:prop><d:resourcetype><d:collection/><cal:calendar/></d:resourcetype><d:displayname>Work &amp; play</d:displayname>
   <ic:calendar-color>#FF2968FF</ic:calendar-color><cal:supported-calendar-component-set><cal:comp name="VEVENT"/><cal:comp name="VJOURNAL"/></cal:supported-calendar-component-set>
   <d:current-user-privilege-set><d:privilege><d:read/></d:privilege><d:privilege><d:write/></d:privilege></d:current-user-privilege-set><cs:getctag>c1</cs:getctag></d:prop>
   <d:status>HTTP/1.1 200 OK</d:status></d:propstat>
  <d:propstat><d:prop><d:sync-token/></d:prop><d:status>HTTP/1.1 404 Not Found</d:status></d:propstat></d:response>
</d:multistatus>"#;

    #[test]
    fn multistatus() {
        let root = parse_xml(MS).unwrap();
        let rs = responses(&root);
        assert_eq!(rs.len(), 2);
        assert_eq!(rs[1].props.kid("displayname").unwrap().text, "Work & play");
        assert!(rs[1].props.kid("sync-token").is_none());
        let sets = component_sets(MS);
        assert_eq!(sets[1], ("/dav/calendars/me/work%40x/".to_string(), vec!["VEVENT".to_string(), "VJOURNAL".to_string()]));
    }

    #[test]
    fn urls() {
        assert_eq!(origin("https://p01-caldav.icloud.com:443/123/calendars/"), "https://p01-caldav.icloud.com:443");
        assert_eq!(join("https://a.b/x/y/", "/z/"), "https://a.b/z/");
        assert_eq!(join("https://a.b/x/y/", "e.ics"), "https://a.b/x/y/e.ics");
        assert_eq!(join("https://a.b/x/y/", "https://c.d/q"), "https://c.d/q");
        assert_eq!(join("https://a.b", "e.ics"), "https://a.b/e.ics");
        assert!(same("https://a.b/me%40x/", "http://c.d/me@x"));
    }

    /// a one-request-at-a-time HTTP server for the client: canned (status, headers, body) by
    /// method and path, the requests kept
    fn serve(routes: Vec<(&'static str, &'static str, u16, &'static str, String)>) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use std::io::{BufRead, BufReader, Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let s2 = seen.clone();
        std::thread::spawn(move || {
            for st in l.incoming() {
                let Ok(mut st) = st else { continue };
                let mut r = BufReader::new(st.try_clone().unwrap());
                let mut line = String::new();
                if r.read_line(&mut line).is_err() {
                    continue;
                }
                let mut parts = line.split_whitespace();
                let (m, path) = (parts.next().unwrap_or("").to_string(), parts.next().unwrap_or("").to_string());
                let mut len = 0;
                let mut hdrs = String::new();
                loop {
                    let mut h = String::new();
                    if r.read_line(&mut h).is_err() || h.trim().is_empty() {
                        break;
                    }
                    if let Some((k, v)) = h.split_once(':') {
                        if k.eq_ignore_ascii_case("content-length") {
                            len = v.trim().parse().unwrap_or(0);
                        }
                        if ["depth", "if-match", "if-none-match", "authorization"].contains(&k.to_ascii_lowercase().as_str()) {
                            hdrs.push_str(&format!(" {}={}", k.to_ascii_lowercase(), v.trim()));
                        }
                    }
                }
                let mut body = vec![0u8; len];
                let _ = r.read_exact(&mut body);
                s2.lock().unwrap().push(format!("{m} {path}{hdrs}"));
                let (code, extra, text) = routes.iter().find(|x| x.0 == m && x.1 == path).map(|x| (x.2, x.3, x.4.clone())).unwrap_or((404, "", String::new()));
                let _ = write!(st, "HTTP/1.1 {code} X\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{text}", text.len());
            }
        });
        (base, seen)
    }

    #[test]
    fn discovery_through_well_known() {
        let ms = |href: &str, prop: &str| format!(r#"<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:response><d:href>{href}</d:href><d:propstat><d:prop>{prop}</d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"#);
        let (base, seen) = serve(vec![
            // the start URL doesn't know the principal; the well-known one redirects
            ("PROPFIND", "/", 404, "", String::new()),
            ("PROPFIND", "/.well-known/caldav", 301, "Location: /dav/\r\n", String::new()),
            ("PROPFIND", "/dav/", 207, "", ms("/dav/", "<d:current-user-principal><d:href>/dav/principals/me/</d:href></d:current-user-principal>")),
            ("PROPFIND", "/dav/principals/me/", 207, "", ms("/dav/principals/me/", "<c:calendar-home-set><d:href>/dav/calendars/me/</d:href></c:calendar-home-set>")),
            ("PROPFIND", "/dav/calendars/me/", 207, "", MS.into()),
            ("PUT", "/dav/calendars/me/work%40x/n.ics", 201, "ETag: \"e1\"\r\n", String::new()),
            ("DELETE", "/dav/calendars/me/work%40x/gone.ics", 404, "", String::new()),
            ("DELETE", "/dav/calendars/me/work%40x/locked.ics", 412, "", String::new()),
        ]);
        let c = Client::new("me", "pw");
        let home = c.home(&format!("{base}/")).unwrap();
        assert_eq!(home, format!("{base}/dav/calendars/me/"));
        let cals = c.calendars(&home).unwrap();
        assert_eq!(cals.len(), 1);
        let w = &cals[0];
        assert_eq!((w.name.as_str(), w.color.as_deref(), w.writable, w.ctag.as_deref()), ("Work & play", Some("#FF2968"), true, Some("c1")));
        assert!(w.has("VJOURNAL") && w.has("VEVENT") && !w.has("VTODO"));
        assert_eq!(c.put(&format!("{}n.ics", w.url), "BEGIN:VCALENDAR", None).unwrap(), "\"e1\"");
        c.delete(&format!("{}gone.ics", w.url), "\"e0\"").unwrap();
        assert!(matches!(c.delete(&format!("{}locked.ics", w.url), "\"e0\""), Err(Error::Http(412, _))));
        let s = seen.lock().unwrap();
        assert!(s[0].contains("authorization=Basic bWU6cHc=") && s[0].contains("depth=0"));
        assert!(s.iter().any(|x| x.starts_with("PUT") && x.contains("if-none-match=*")));
        assert!(s.iter().any(|x| x.starts_with("DELETE /dav/calendars/me/work%40x/gone.ics") && x.contains("if-match=\"e0\"")));
    }

    #[test]
    fn refused_and_offline() {
        let (base, _) = serve(vec![("PROPFIND", "/", 401, "WWW-Authenticate: Basic realm=\"x\"\r\n", String::new())]);
        assert!(matches!(Client::new("me", "bad").home(&base), Err(Error::Auth(_))));
        assert!(matches!(Client::new("me", "pw").home("http://127.0.0.1:1/"), Err(Error::Offline(_))));
    }
}
