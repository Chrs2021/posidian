//! What the browser keeps: the settings, the open tabs (to come back to), the history the
//! address page suggests from, and the bookmarks. JSON files in ~/.local/share/titan-web; the
//! pages' own data (cookies, logins) is Chromium's profile, /var/lib/browser/.titan/web.

use serde_json::{Value, json};
use std::path::PathBuf;

pub const SEARCH: &str = "https://duckduckgo.com/?q=";
const HISTORY_MAX: usize = 400;

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub url: String,
    pub title: String,
}

pub struct Store {
    dir: PathBuf,
    pub history: Vec<Entry>,
    pub bookmarks: Vec<Entry>,
    /// sites asked for as on a phone (a mobile user agent): smaller pages, bigger text
    pub mobile: bool,
    /// the text size: Chromium's default zoom, 1.0, 1.25 or 1.5
    pub scale: f64,
    pub search: String,
}

fn entries(v: &Value) -> Vec<Entry> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| {
            Some(Entry { url: e.get("url")?.as_str()?.to_string(), title: e.get("title").and_then(Value::as_str).unwrap_or("").to_string() })
        })
        .collect()
}

fn to_json(l: &[Entry]) -> Value {
    Value::Array(l.iter().map(|e| json!({ "url": e.url, "title": e.title })).collect())
}

impl Store {
    pub fn open() -> Store {
        let home = std::env::var("HOME").unwrap_or_else(|_| "/root".into());
        Store::at(PathBuf::from(home).join(".local/share/titan-web"))
    }

    pub fn at(dir: PathBuf) -> Store {
        let read = |n: &str| std::fs::read(dir.join(n)).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).unwrap_or(Value::Null);
        let cfg = read("settings.json");
        Store {
            history: entries(&read("history.json")),
            bookmarks: entries(&read("bookmarks.json")),
            mobile: cfg.get("mobile").and_then(Value::as_bool).unwrap_or(true),
            scale: cfg.get("scale").and_then(Value::as_f64).filter(|s| (0.75..=2.0).contains(s)).unwrap_or(1.25),
            search: cfg.get("search").and_then(Value::as_str).unwrap_or(SEARCH).to_string(),
            dir,
        }
    }

    fn write(&self, name: &str, v: &Value) {
        let _ = std::fs::create_dir_all(&self.dir);
        let tmp = self.dir.join(format!("{name}.tmp"));
        if std::fs::write(&tmp, v.to_string()).is_ok() {
            let _ = std::fs::rename(&tmp, self.dir.join(name));
        }
    }

    pub fn save_settings(&self) {
        self.write("settings.json", &json!({ "mobile": self.mobile, "scale": self.scale, "search": self.search }));
    }

    /// the open tabs' addresses and which one is in front
    pub fn save_session(&self, urls: &[String], active: usize) {
        self.write("session.json", &json!({ "tabs": urls, "active": active }));
    }

    pub fn session(&self) -> (Vec<String>, usize) {
        let v = std::fs::read(self.dir.join("session.json")).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).unwrap_or(Value::Null);
        let urls: Vec<String> = v
            .get("tabs")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|u| u.as_str().map(str::to_string))
            .filter(|u| worth_keeping(u))
            .collect();
        let active = v.get("active").and_then(Value::as_u64).unwrap_or(0) as usize;
        let n = urls.len();
        (urls, active.min(n.saturating_sub(1)))
    }

    /// a page visited: to the front of the history
    pub fn visited(&mut self, url: &str, title: &str) {
        if !worth_keeping(url) {
            return;
        }
        self.history.retain(|e| e.url != url);
        self.history.insert(0, Entry { url: url.to_string(), title: title.to_string() });
        self.history.truncate(HISTORY_MAX);
        self.write("history.json", &to_json(&self.history));
    }

    pub fn is_bookmarked(&self, url: &str) -> bool {
        self.bookmarks.iter().any(|b| b.url == url)
    }

    /// bookmark a page, or take its bookmark away; whether it's bookmarked now
    pub fn toggle_bookmark(&mut self, url: &str, title: &str) -> bool {
        let on = if self.is_bookmarked(url) {
            self.bookmarks.retain(|b| b.url != url);
            false
        } else {
            self.bookmarks.insert(0, Entry { url: url.to_string(), title: title.to_string() });
            true
        };
        self.write("bookmarks.json", &to_json(&self.bookmarks));
        on
    }

    pub fn clear_history(&mut self) {
        self.history.clear();
        self.write("history.json", &to_json(&self.history));
    }

    /// what the address page offers for what's typed: bookmarks first, then the history;
    /// matched on every word, in the address or the title
    pub fn suggest(&self, typed: &str, max: usize) -> Vec<Entry> {
        let words: Vec<String> = typed.to_lowercase().split_whitespace().map(str::to_string).collect();
        let mut out: Vec<Entry> = Vec::new();
        for e in self.bookmarks.iter().chain(self.history.iter()) {
            if out.len() >= max {
                break;
            }
            let hay = format!("{} {}", e.url.to_lowercase(), e.title.to_lowercase());
            if words.iter().all(|w| hay.contains(w.as_str())) && !out.iter().any(|o| o.url == e.url) {
                out.push(e.clone());
            }
        }
        out
    }
}

/// whether an address is one to remember (not a blank or internal page)
pub fn worth_keeping(url: &str) -> bool {
    !(url.is_empty() || url.starts_with("about:") || url.starts_with("chrome") || url.starts_with("devtools:") || url.starts_with("data:"))
}

/// What was typed into the address page: an address as it is, a host made an https address, or
/// otherwise a search
pub fn to_url(typed: &str, search: &str) -> String {
    let t = typed.trim();
    let lower = t.to_lowercase();
    if ["http://", "https://", "file://", "about:", "chrome://", "data:"].iter().any(|s| lower.starts_with(s)) {
        return t.to_string();
    }
    let host = t.split('/').next().unwrap_or("");
    let hostlike = !t.contains(' ')
        && (host.eq_ignore_ascii_case("localhost") || host.starts_with("localhost:")
            || (host.contains('.') && !host.starts_with('.') && !host.ends_with('.') && host.chars().all(|c| c.is_ascii_alphanumeric() || ".-:".contains(c))));
    if hostlike {
        return format!("https://{t}");
    }
    let q: String = t
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            b' ' => "+".to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect();
    format!("{search}{q}")
}

/// an address's site, for the address pill: the host without "www."
pub fn site(url: &str) -> String {
    let rest = url.split("://").nth(1).unwrap_or(url);
    let host = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let host = host.rsplit('@').next().unwrap_or(host);
    host.strip_prefix("www.").unwrap_or(host).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_addresses() {
        assert_eq!(to_url("example.com", SEARCH), "https://example.com");
        assert_eq!(to_url(" en.wikipedia.org/wiki/Mali ", SEARCH), "https://en.wikipedia.org/wiki/Mali");
        assert_eq!(to_url("http://10.0.0.1:8080/x", SEARCH), "http://10.0.0.1:8080/x");
        assert_eq!(to_url("localhost:3000", SEARCH), "https://localhost:3000");
        assert_eq!(to_url("titan pocket", SEARCH), "https://duckduckgo.com/?q=titan+pocket");
        assert_eq!(to_url("c++ & rust", SEARCH), "https://duckduckgo.com/?q=c%2B%2B+%26+rust");
        assert_eq!(to_url("v1.2", SEARCH), "https://v1.2"); // ambiguous: taken as a host
        assert_eq!(to_url("rust", SEARCH), "https://duckduckgo.com/?q=rust");
    }

    #[test]
    fn sites() {
        assert_eq!(site("https://www.example.com/a?b"), "example.com");
        assert_eq!(site("https://user@host.org:8080/"), "host.org:8080");
        assert_eq!(site("about:blank"), "about:blank");
    }

    #[test]
    fn history_and_bookmarks() {
        let dir = std::env::temp_dir().join(format!("titan-web-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut s = Store::at(dir.clone());
        s.visited("https://a.org/", "Alpha news");
        s.visited("https://b.org/", "Beta");
        s.visited("about:blank", "");
        s.visited("https://a.org/", "Alpha news");
        assert_eq!(s.history.len(), 2);
        assert_eq!(s.history[0].url, "https://a.org/");
        assert!(s.toggle_bookmark("https://b.org/", "Beta"));
        assert_eq!(s.suggest("beta", 5).len(), 1);
        assert_eq!(s.suggest("alpha news", 5)[0].url, "https://a.org/");
        assert_eq!(s.suggest("org", 5)[0].url, "https://b.org/"); // bookmarks first
        s.save_session(&["https://a.org/".into(), "about:blank".into()], 1);
        let t = Store::at(dir.clone());
        assert_eq!(t.history.len(), 2);
        assert!(t.is_bookmarked("https://b.org/"));
        assert_eq!(t.session(), (vec!["https://a.org/".to_string()], 0));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
