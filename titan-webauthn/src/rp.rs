//! Who is asking: the page's origin (always from the web view, never from the page) and the
//! relying party ID it may claim (WebAuthn §5.1.3/§5.1.4, the HTML "registrable domain suffix"
//! rule): the page's own host, or a parent domain of it that isn't a public suffix.

use std::collections::HashSet;

/// Debian's publicsuffix package (in the slim image's package list)
pub const PSL_FILE: &str = "/usr/share/publicsuffix/public_suffix_list.dat";

#[derive(Debug, Clone, PartialEq)]
pub struct Origin {
    pub scheme: String,
    pub host: String,
    pub port: Option<u16>,
}

impl Origin {
    /// the origin of a page's URI (scheme://host[:port]/...), lower-cased; None for anything
    /// but http(s) with a host
    pub fn of(uri: &str) -> Option<Origin> {
        let (scheme, rest) = uri.split_once("://")?;
        let scheme = scheme.to_ascii_lowercase();
        if scheme != "https" && scheme != "http" {
            return None;
        }
        let auth = rest.split(['/', '?', '#']).next()?;
        if auth.contains('@') {
            return None; // credentials in the URI: refuse rather than parse
        }
        let (host, port) = if let Some(v6) = auth.strip_prefix('[') {
            let (h, after) = v6.split_once(']')?;
            (format!("[{h}]"), after.strip_prefix(':').map(|p| p.parse::<u16>()).transpose().ok()?)
        } else {
            match auth.rsplit_once(':') {
                Some((h, p)) => (h.to_string(), Some(p.parse::<u16>().ok()?)),
                None => (auth.to_string(), None),
            }
        };
        let host = host.to_ascii_lowercase().trim_end_matches('.').to_string();
        if host.is_empty() {
            return None;
        }
        let default = if scheme == "https" { 443 } else { 80 };
        Some(Origin { scheme, host, port: port.filter(|p| *p != default) })
    }

    /// the serialisation clientDataJSON carries
    pub fn serialize(&self) -> String {
        match self.port {
            Some(p) => format!("{}://{}:{p}", self.scheme, self.host),
            None => format!("{}://{}", self.scheme, self.host),
        }
    }

    /// WebAuthn only runs in a secure context: https, or http on this machine
    pub fn secure(&self) -> bool {
        self.scheme == "https" || matches!(self.host.as_str(), "localhost" | "127.0.0.1" | "[::1]") || self.host.ends_with(".localhost")
    }

    fn is_ip(&self) -> bool {
        self.host.starts_with('[') || self.host.parse::<std::net::Ipv4Addr>().is_ok()
    }
}

/// the public suffix list: normal, wildcard ("*.ck") and exception ("!www.ck") rules
#[derive(Default)]
pub struct Psl {
    rules: HashSet<String>,
    wild: HashSet<String>,
    except: HashSet<String>,
    pub loaded: bool,
}

impl Psl {
    pub fn parse(text: &str) -> Psl {
        let mut p = Psl { loaded: true, ..Default::default() };
        for line in text.lines() {
            let r = line.split_whitespace().next().unwrap_or("");
            if r.is_empty() || r.starts_with("//") {
                continue;
            }
            let r = r.to_ascii_lowercase();
            if let Some(e) = r.strip_prefix('!') {
                p.except.insert(e.to_string());
            } else if let Some(w) = r.strip_prefix("*.") {
                p.wild.insert(w.to_string());
            } else {
                p.rules.insert(r);
            }
        }
        p
    }

    /// the list from disk; empty (and not loaded) without it: then only the page's own host
    /// passes as an RP ID
    pub fn load() -> Psl {
        std::fs::read_to_string(PSL_FILE).map(|t| Psl::parse(&t)).unwrap_or_default()
    }

    /// the public suffix of a domain (the longest matching rule; an exception rule's parent;
    /// by default its last label)
    pub fn public_suffix<'a>(&self, domain: &'a str) -> &'a str {
        let starts: Vec<usize> = std::iter::once(0).chain(domain.match_indices('.').map(|(i, _)| i + 1)).collect();
        for (k, &i) in starts.iter().enumerate() {
            let cand = &domain[i..];
            if self.except.contains(cand) {
                return starts.get(k + 1).map_or(cand, |&j| &domain[j..]);
            }
            if self.rules.contains(cand) {
                return cand;
            }
            if let Some(&j) = starts.get(k + 1) {
                if self.wild.contains(&domain[j..]) {
                    return cand;
                }
            }
        }
        &domain[*starts.last().unwrap()..]
    }

    pub fn is_public_suffix(&self, domain: &str) -> bool {
        self.public_suffix(domain) == domain
    }
}

/// May a page of `origin` use `rp_id`? Its host itself, or (a domain, not an IP address) a
/// parent domain that isn't a public suffix. Without the suffix list, only the host itself.
pub fn rp_id_allowed(rp_id: &str, origin: &Origin, psl: &Psl) -> bool {
    let rp = rp_id.to_ascii_lowercase();
    if rp == origin.host {
        return true;
    }
    if origin.is_ip() || !psl.loaded || rp.is_empty() || rp.starts_with('.') {
        return false;
    }
    origin.host.ends_with(&format!(".{rp}")) && !psl.is_public_suffix(&rp)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = "// test\ncom\nuk\nco.uk\n*.ck\n!www.ck\ngithub.io\n";

    #[test]
    fn origins() {
        let o = Origin::of("https://Login.Example.com/path?x#y").unwrap();
        assert_eq!(o.serialize(), "https://login.example.com");
        assert!(o.secure());
        assert_eq!(Origin::of("https://example.com:443/").unwrap().port, None);
        assert_eq!(Origin::of("http://localhost:8080/").unwrap().serialize(), "http://localhost:8080");
        assert!(Origin::of("http://localhost:8080/").unwrap().secure());
        assert!(!Origin::of("http://example.com/").unwrap().secure());
        assert!(Origin::of("https://user@example.com/").is_none());
        assert!(Origin::of("file:///tmp/x.html").is_none());
        assert!(Origin::of("about:blank").is_none());
        assert_eq!(Origin::of("https://[::1]:8443/").unwrap().serialize(), "https://[::1]:8443");
    }

    #[test]
    fn rp_ids() {
        let psl = Psl::parse(LIST);
        let o = Origin::of("https://login.example.co.uk").unwrap();
        assert!(rp_id_allowed("login.example.co.uk", &o, &psl));
        assert!(rp_id_allowed("example.co.uk", &o, &psl));
        assert!(!rp_id_allowed("co.uk", &o, &psl));
        assert!(!rp_id_allowed("uk", &o, &psl));
        assert!(!rp_id_allowed("other.co.uk", &o, &psl));
        assert!(!rp_id_allowed("ample.co.uk", &o, &psl));
        let gh = Origin::of("https://me.github.io").unwrap();
        assert!(!rp_id_allowed("github.io", &gh, &psl));
        let ck = Origin::of("https://a.b.foo.ck").unwrap();
        assert!(!rp_id_allowed("foo.ck", &ck, &psl)); // *.ck: foo.ck is a suffix
        assert!(rp_id_allowed("b.foo.ck", &ck, &psl));
        assert_eq!(psl.public_suffix("www.ck"), "ck"); // the exception
        // without the list: only the host itself
        assert!(!rp_id_allowed("example.co.uk", &o, &Psl::default()));
        assert!(rp_id_allowed("login.example.co.uk", &o, &Psl::default()));
        // IP addresses: only themselves
        let ip = Origin::of("https://127.0.0.1").unwrap();
        assert!(rp_id_allowed("127.0.0.1", &ip, &psl));
        assert!(!rp_id_allowed("0.0.1", &ip, &psl));
    }
}
