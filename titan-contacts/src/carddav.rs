//! CardDAV (RFC 6352) over titan-account's WebDAV client: finding the user's address books (the
//! start URL, else /.well-known/carddav; its current-user-principal; that one's
//! addressbook-home-set; the collections there), what's in one (RFC 6578's sync-collection where
//! the server keeps a sync token, as Google asks clients to after the first sync; else a PROPFIND
//! of the ETags), reading cards in batches (addressbook-multiget), and writing them: a change
//! with If-Match on the ETag, a new card with If-None-Match at a name of our own, or POSTed to the
//! collection where the server names it (Google, RFC 5995).

use titan_account::dav::{self, Client, Error, Node, parse_xml};

pub type Result<T> = std::result::Result<T, Error>;

pub const VCARD_TYPE: &str = "text/vcard; charset=utf-8";

const PRINCIPAL: &str = r#"<?xml version="1.0" encoding="utf-8"?><d:propfind xmlns:d="DAV:"><d:prop><d:current-user-principal/></d:prop></d:propfind>"#;
const HOME: &str = r#"<?xml version="1.0" encoding="utf-8"?><d:propfind xmlns:d="DAV:" xmlns:card="urn:ietf:params:xml:ns:carddav"><d:prop><card:addressbook-home-set/></d:prop></d:propfind>"#;
const BOOKS: &str = r#"<?xml version="1.0" encoding="utf-8"?><d:propfind xmlns:d="DAV:" xmlns:cs="http://calendarserver.org/ns/"><d:prop><d:resourcetype/><d:displayname/><d:current-user-privilege-set/><cs:getctag/><d:sync-token/></d:prop></d:propfind>"#;
const ETAGS: &str = r#"<?xml version="1.0" encoding="utf-8"?><d:propfind xmlns:d="DAV:"><d:prop><d:resourcetype/><d:getetag/><d:getcontenttype/></d:prop></d:propfind>"#;

/// an address book
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AddressBook {
    pub url: String,
    pub name: String,
    pub writable: bool,
    pub ctag: String,
    /// the server keeps sync tokens (its current one)
    pub sync_token: Option<String>,
}

/// a card's URL and ETag on the server
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub href: String,
    pub etag: String,
}

/// what changed in a collection
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Changes {
    /// everything is listed: what's not here is gone
    pub full: bool,
    pub changed: Vec<Item>,
    /// gone (sync-collection's 404s)
    pub removed: Vec<String>,
    /// the token for next time (empty: the server has none)
    pub token: String,
}

/// a response of a multistatus: its href, its status line (a 404 for a member gone), the
/// properties found (200)
struct Resp {
    href: String,
    status: String,
    props: Node,
}

fn responses(root: &Node) -> Vec<Resp> {
    root.all("response")
        .map(|r| {
            let href = r.kid("href").map(|h| h.text.trim().to_string()).unwrap_or_default();
            let status = r.kid("status").map(|s| s.text.trim().to_string()).unwrap_or_default();
            let mut props = Node { name: "prop".into(), ..Default::default() };
            for ps in r.all("propstat") {
                let ok = ps.kid("status").is_none_or(|s| s.text.contains(" 200"));
                if ok && let Some(p) = ps.kid("prop") {
                    props.kids.extend(p.kids.iter().cloned());
                }
            }
            Resp { href, status, props }
        })
        .collect()
}

fn xml(text: &str) -> Result<Node> {
    parse_xml(text).ok_or_else(|| Error::Other("the server's answer isn't XML".into()))
}

/// the path of a URL (what multiget's hrefs carry)
pub fn path_of(url: &str) -> &str {
    &url[dav::origin(url).len()..]
}

fn propfind(c: &Client, url: &str, depth: &str, body: &str) -> Result<(String, Vec<Resp>)> {
    let (u, _, _, text) = c.request("PROPFIND", url, &[("Depth", depth)], Some(body))?;
    Ok((u.clone(), responses(&xml(&text)?)))
}

fn principal_at(c: &Client, url: &str) -> Result<Option<String>> {
    let (u, rs) = propfind(c, url, "0", PRINCIPAL)?;
    Ok(rs.iter().find_map(|r| r.props.at(&["current-user-principal", "href"]).map(|h| dav::join(&u, &h.text))))
}

/// the user's address-book home, from a start URL
pub fn home(c: &Client, start: &str) -> Result<String> {
    let start = if start.contains("://") { start.to_string() } else { format!("https://{start}") };
    let principal = match principal_at(c, &start) {
        Ok(Some(p)) => p,
        Err(Error::Auth(e)) => return Err(Error::Auth(e)),
        Err(Error::Offline(e)) => return Err(Error::Offline(e)),
        _ => {
            let wk = format!("{}/.well-known/carddav", dav::origin(&start));
            principal_at(c, &wk)?.ok_or_else(|| Error::Other("no CardDAV account found at this address".into()))?
        }
    };
    let (u, rs) = propfind(c, &principal, "0", HOME)?;
    rs.iter()
        .find_map(|r| r.props.at(&["addressbook-home-set", "href"]).map(|h| dav::join(&u, &h.text)))
        .ok_or_else(|| Error::Other("the server named no address book home".into()))
}

/// the address books in a home
pub fn books(c: &Client, home: &str) -> Result<Vec<AddressBook>> {
    let (u, rs) = propfind(c, home, "1", BOOKS)?;
    let mut out = Vec::new();
    for r in rs {
        if r.props.at(&["resourcetype", "addressbook"]).is_none() {
            continue;
        }
        let url = dav::join(&u, &r.href);
        let privs: Vec<&str> = r.props.find("current-user-privilege-set").map(|p| p.all("privilege").flat_map(|x| x.kids.iter().map(|k| k.name.as_str())).collect()).unwrap_or_default();
        let writable = privs.is_empty() || privs.iter().any(|p| matches!(*p, "write" | "write-content" | "all" | "bind"));
        let name = r.props.kid("displayname").map(|d| d.text.trim().to_string()).filter(|s| !s.is_empty()).unwrap_or_else(|| url.trim_end_matches('/').rsplit('/').next().unwrap_or("Contacts").to_string());
        out.push(AddressBook {
            url,
            name,
            writable,
            ctag: r.props.kid("getctag").map(|x| x.text.trim().to_string()).unwrap_or_default(),
            sync_token: r.props.kid("sync-token").map(|x| x.text.trim().to_string()),
        });
    }
    Ok(out)
}

/// sign in and list the address books (an account being set up, or each sync)
pub fn discover(c: &Client, start: &str) -> Result<Vec<AddressBook>> {
    let h = home(c, start)?;
    books(c, &h)
}

/// every card's URL and ETag (a full listing)
pub fn list(c: &Client, book: &str) -> Result<Vec<Item>> {
    let (u, rs) = propfind(c, book, "1", ETAGS)?;
    Ok(rs
        .into_iter()
        .filter(|r| r.props.at(&["resourcetype", "collection"]).is_none() && !dav::same(&dav::join(&u, &r.href), book))
        .filter(|r| r.props.kid("getcontenttype").is_none_or(|t| t.text.trim().is_empty() || t.text.to_ascii_lowercase().contains("vcard")))
        .map(|r| Item { href: dav::join(&u, &r.href), etag: r.props.kid("getetag").map(|e| e.text.trim().to_string()).unwrap_or_default() })
        .collect())
}

/// what changed since a sync token (empty: everything, as a full listing)
pub fn sync_collection(c: &Client, book: &str, token: &str) -> Result<Changes> {
    let tok = if token.is_empty() { "<d:sync-token/>".to_string() } else { format!("<d:sync-token>{}</d:sync-token>", xml_escape(token)) };
    let body = format!(r#"<?xml version="1.0" encoding="utf-8"?><d:sync-collection xmlns:d="DAV:">{tok}<d:sync-level>1</d:sync-level><d:prop><d:getetag/><d:getcontenttype/></d:prop></d:sync-collection>"#);
    let (u, _, _, text) = c.request("REPORT", book, &[("Depth", "1")], Some(&body))?;
    let root = xml(&text)?;
    let mut ch = Changes { full: token.is_empty(), token: root.kid("sync-token").map(|t| t.text.trim().to_string()).unwrap_or_default(), ..Default::default() };
    for r in responses(&root) {
        let href = dav::join(&u, &r.href);
        if dav::same(&href, book) {
            continue;
        }
        if r.status.contains(" 404") {
            ch.removed.push(href);
            continue;
        }
        if r.props.kid("getcontenttype").is_some_and(|t| !t.text.trim().is_empty() && !t.text.to_ascii_lowercase().contains("vcard")) {
            continue;
        }
        ch.changed.push(Item { href, etag: r.props.kid("getetag").map(|e| e.text.trim().to_string()).unwrap_or_default() });
    }
    Ok(ch)
}

/// what changed: by sync token where the server has them (a token it no longer knows: a full
/// listing), else listed whole
pub fn changes(c: &Client, book: &AddressBook, token: &str) -> Result<Changes> {
    if book.sync_token.is_some() {
        match sync_collection(c, &book.url, token) {
            Ok(ch) => return Ok(ch),
            // RFC 6578 3.2: valid-sync-token (403 or 409), or a server that turned it down
            Err(Error::Http(400 | 403 | 409 | 412 | 501, _)) if !token.is_empty() => return sync_collection(c, &book.url, "").or_else(|_| full(c, book)),
            Err(Error::Http(_, _)) => return full(c, book),
            Err(e) => return Err(e),
        }
    }
    full(c, book)
}

fn full(c: &Client, book: &AddressBook) -> Result<Changes> {
    Ok(Changes { full: true, changed: list(c, &book.url)?, removed: vec![], token: String::new() })
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// cards by URL: (URL, ETag, text), in batches; a server without multiget is read one by one
pub fn fetch(c: &Client, book: &str, hrefs: &[String]) -> Result<Vec<(String, String, String)>> {
    let mut out = Vec::new();
    for chunk in hrefs.chunks(100) {
        let hs: String = chunk.iter().map(|h| format!("<d:href>{}</d:href>", xml_escape(path_of(h)))).collect();
        let body = format!(r#"<?xml version="1.0" encoding="utf-8"?><card:addressbook-multiget xmlns:d="DAV:" xmlns:card="urn:ietf:params:xml:ns:carddav"><d:prop><d:getetag/><card:address-data/></d:prop>{hs}</card:addressbook-multiget>"#);
        match c.request("REPORT", book, &[("Depth", "1")], Some(&body)) {
            Ok((u, _, _, text)) => {
                for r in responses(&xml(&text)?) {
                    let Some(data) = r.props.kid("address-data") else { continue };
                    out.push((dav::join(&u, &r.href), r.props.kid("getetag").map(|e| e.text.trim().to_string()).unwrap_or_default(), data.text.clone()));
                }
            }
            Err(Error::Http(_, _)) => {
                for h in chunk {
                    match c.request("GET", h, &[], None) {
                        Ok((u, _, etag, data)) => out.push((u, etag, data)),
                        Err(Error::Http(404 | 410, _)) => {}
                        Err(e) => return Err(e),
                    }
                }
            }
            Err(e) => return Err(e),
        }
    }
    Ok(out)
}

pub fn get(c: &Client, href: &str) -> Result<(String, String)> {
    let (_, _, etag, data) = c.request("GET", href, &[], None)?;
    Ok((etag, data))
}

/// a change to a card with that ETag; the new ETag (empty if the server sent none)
pub fn update(c: &Client, href: &str, data: &str, etag: &str) -> Result<String> {
    c.put_as(href, data, Some(etag), VCARD_TYPE)
}

/// a new card: PUT at a name made from its UID (only if nothing's there), else POSTed to the
/// collection for the server to name; its URL and ETag (empty: not sent)
pub fn create(c: &Client, book: &str, uid: &str, data: &str) -> Result<(String, String)> {
    let name: String = uid.chars().map(|ch| if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' { ch } else { '-' }).collect();
    let base = if book.ends_with('/') { book.to_string() } else { format!("{book}/") };
    let mut href = format!("{base}{name}.vcf");
    for attempt in 0..3 {
        match c.put_as(&href, data, None, VCARD_TYPE) {
            Ok(etag) => return Ok((href, etag)),
            // something's there by that name: another
            Err(Error::Http(412, _)) if attempt < 2 => href = format!("{base}{name}-{}.vcf", crate::vcard::new_uid()[..8].to_lowercase()),
            // no PUT to a name of ours: POST (RFC 5995)
            Err(Error::Http(400 | 403 | 404 | 405 | 409 | 501, _)) => {
                let r = c.request_full("POST", &base, &[("Content-Type", VCARD_TYPE)], Some(data))?;
                let loc = r.location.unwrap_or_default();
                return Ok((loc, r.etag));
            }
            Err(e) => return Err(e),
        }
    }
    Err(Error::Other("couldn't find a free name for a new contact".into()))
}

/// gone already counts as done
pub fn delete(c: &Client, href: &str, etag: &str) -> Result<()> {
    c.delete(href, etag)
}

/// make an address book (Radicale and others take an extended MKCOL; RFC 5689)
pub fn make_book(c: &Client, url: &str, name: &str) -> Result<()> {
    let body = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><d:mkcol xmlns:d="DAV:" xmlns:card="urn:ietf:params:xml:ns:carddav"><d:set><d:prop><d:resourcetype><d:collection/><card:addressbook/></d:resourcetype><d:displayname>{}</d:displayname></d:prop></d:set></d:mkcol>"#,
        xml_escape(name)
    );
    c.request("MKCOL", url, &[("Content-Type", "application/xml; charset=utf-8")], Some(&body)).map(|_| ())
}

#[cfg(test)]
pub(crate) mod mock {
    //! a small WebDAV server: answers by method and path from a closure, the requests kept
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        sync::{Arc, Mutex},
    };

    pub struct Req {
        pub method: String,
        pub path: String,
        pub headers: Vec<(String, String)>,
        pub body: String,
    }

    impl Req {
        pub fn header(&self, k: &str) -> Option<&str> {
            self.headers.iter().find(|(a, _)| a.eq_ignore_ascii_case(k)).map(|(_, v)| v.as_str())
        }
    }

    pub type Answer = (u16, Vec<(String, String)>, String);
    pub type Seen = Arc<Mutex<Vec<String>>>;

    pub fn serve(f: impl Fn(&Req) -> Answer + Send + 'static) -> (String, Seen) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        let seen: Seen = Arc::new(Mutex::new(Vec::new()));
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
                let (method, path) = (parts.next().unwrap_or("").to_string(), parts.next().unwrap_or("").to_string());
                let mut headers = Vec::new();
                let mut len = 0usize;
                loop {
                    let mut h = String::new();
                    if r.read_line(&mut h).is_err() || h.trim().is_empty() {
                        break;
                    }
                    if let Some((k, v)) = h.split_once(':') {
                        if k.eq_ignore_ascii_case("content-length") {
                            len = v.trim().parse().unwrap_or(0);
                        }
                        headers.push((k.trim().to_string(), v.trim().to_string()));
                    }
                }
                let mut body = vec![0u8; len];
                let _ = r.read_exact(&mut body);
                let req = Req { method, path, headers, body: String::from_utf8_lossy(&body).into_owned() };
                let auth = req.header("authorization").unwrap_or("").split(' ').next().unwrap_or("").to_string();
                s2.lock().unwrap().push(format!("{} {} {}", req.method, req.path, auth));
                let (code, hs, text) = f(&req);
                let mut extra = String::new();
                for (k, v) in hs {
                    extra.push_str(&format!("{k}: {v}\r\n"));
                }
                let _ = write!(st, "HTTP/1.1 {code} X\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{text}", text.len());
            }
        });
        (base, seen)
    }

    pub fn ms(inner: &str) -> String {
        format!(r#"<?xml version="1.0"?><d:multistatus xmlns:d="DAV:" xmlns:card="urn:ietf:params:xml:ns:carddav" xmlns:cs="http://calendarserver.org/ns/">{inner}</d:multistatus>"#)
    }

    pub fn resp(href: &str, props: &str) -> String {
        format!("<d:response><d:href>{href}</d:href><d:propstat><d:prop>{props}</d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>")
    }
}

#[cfg(test)]
mod tests {
    use super::mock::{ms, resp, serve};
    use super::*;

    #[test]
    fn google_style_discovery_and_post() {
        let (base, seen) = serve(|r| {
            let p = r.path.as_str();
            match (r.method.as_str(), p) {
                // the well-known address redirects to the address book itself
                ("PROPFIND", "/.well-known/carddav") => (301, vec![("Location".into(), "/carddav/v1/principals/me@x.test/lists/default/".into())], String::new()),
                ("PROPFIND", "/carddav/v1/principals/me@x.test/lists/default/") if r.body.contains("current-user-principal") => (207, vec![], ms(&resp(p, "<d:current-user-principal><d:href>/carddav/v1/principals/me@x.test/</d:href></d:current-user-principal>"))),
                ("PROPFIND", "/carddav/v1/principals/me@x.test/") => (207, vec![], ms(&resp(p, "<card:addressbook-home-set><d:href>/carddav/v1/principals/me@x.test/lists/</d:href></card:addressbook-home-set>"))),
                ("PROPFIND", "/carddav/v1/principals/me@x.test/lists/") => (
                    207,
                    vec![],
                    ms(&format!(
                        "{}{}",
                        resp(p, "<d:resourcetype><d:collection/></d:resourcetype>"),
                        resp("/carddav/v1/principals/me@x.test/lists/default/", "<d:resourcetype><d:collection/><card:addressbook/></d:resourcetype><d:displayname>My Contacts</d:displayname><d:sync-token>tok1</d:sync-token>")
                    )),
                ),
                ("REPORT", "/carddav/v1/principals/me@x.test/lists/default/") if r.body.contains("sync-collection") => {
                    if r.body.contains("<d:sync-token>bad</d:sync-token>") {
                        return (403, vec![], "<d:error xmlns:d=\"DAV:\"><d:valid-sync-token/></d:error>".into());
                    }
                    (207, vec![], ms(&format!("{}<d:response><d:href>/carddav/v1/principals/me@x.test/lists/default/gone</d:href><d:status>HTTP/1.1 404 Not Found</d:status></d:response><d:sync-token>tok2</d:sync-token>", resp("/carddav/v1/principals/me@x.test/lists/default/c1", "<d:getetag>\"1\"</d:getetag>"))))
                }
                ("REPORT", _) => (207, vec![], ms(&resp("/carddav/v1/principals/me@x.test/lists/default/c1", "<d:getetag>\"1\"</d:getetag><card:address-data>BEGIN:VCARD\r\nVERSION:3.0\r\nFN:One\r\nEND:VCARD\r\n</card:address-data>"))),
                // no PUT to a name of ours: POST answers with the new card's place
                ("PUT", _) => (405, vec![], String::new()),
                ("POST", "/carddav/v1/principals/me@x.test/lists/default/") => (201, vec![("Location".into(), "/carddav/v1/principals/me@x.test/lists/default/new9".into()), ("ETag".into(), "\"9\"".into())], String::new()),
                _ => (404, vec![], String::new()),
            }
        });
        let c = Client::bearer("at");
        let b = discover(&c, &format!("{base}/.well-known/carddav")).unwrap();
        assert_eq!(b.len(), 1);
        assert_eq!((b[0].name.as_str(), b[0].sync_token.as_deref(), b[0].writable), ("My Contacts", Some("tok1"), true));
        let ch = changes(&c, &b[0], "bad").unwrap(); // an old token: everything again
        assert!(ch.full && ch.token == "tok2");
        assert_eq!(ch.changed.len(), 1);
        assert!(ch.removed[0].ends_with("/gone"));
        let got = fetch(&c, &b[0].url, &[ch.changed[0].href.clone()]).unwrap();
        assert!(got[0].2.contains("FN:One") && got[0].1 == "\"1\"");
        let (href, etag) = create(&c, &b[0].url, "U-1", "BEGIN:VCARD\r\nEND:VCARD\r\n").unwrap();
        assert!(href.ends_with("/lists/default/new9") && etag == "\"9\"");
        assert!(seen.lock().unwrap().iter().all(|l| l.ends_with("Bearer")));
    }

    #[test]
    fn plain_listing_and_new_names() {
        let (base, _seen) = serve(|r| match (r.method.as_str(), r.path.as_str()) {
            ("PROPFIND", "/ab/") => (
                207,
                vec![],
                ms(&format!(
                    "{}{}{}",
                    resp("/ab/", "<d:resourcetype><d:collection/><card:addressbook/></d:resourcetype>"),
                    resp("/ab/a.vcf", "<d:getetag>\"a\"</d:getetag><d:getcontenttype>text/vcard</d:getcontenttype>"),
                    resp("/ab/x.ics", "<d:getetag>\"x\"</d:getetag><d:getcontenttype>text/calendar</d:getcontenttype>")
                )),
            ),
            ("PUT", "/ab/U-2.vcf") if r.header("if-none-match") == Some("*") => (412, vec![], String::new()),
            ("PUT", p) if p.starts_with("/ab/U-2-") => (201, vec![("ETag".into(), "\"n\"".into())], String::new()),
            _ => (404, vec![], String::new()),
        });
        let c = Client::new("u", "p");
        let book = AddressBook { url: format!("{base}/ab/"), ..Default::default() };
        let ch = changes(&c, &book, "").unwrap();
        assert!(ch.full);
        assert_eq!(ch.changed, [Item { href: format!("{base}/ab/a.vcf"), etag: "\"a\"".into() }]);
        let (href, etag) = create(&c, &book.url, "U-2", "x").unwrap();
        assert!(href.starts_with(&format!("{base}/ab/U-2-")) && etag == "\"n\"");
    }
}
