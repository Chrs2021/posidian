//! Artwork: the services' images (Apple's a URL template with {w}x{h}, YouTube Music's made one
//! by ytm::template, Spotify's of fixed sizes) fetched over HTTPS by two
//! worker threads and kept on disk in cache_dir(), so a list seen before draws without the network.

use std::{
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
    io::Read,
    path::PathBuf,
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};

/// ~/.cache/titan-music/art
pub fn cache_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| "/root".into())).join(".cache/titan-music/art")
}
/// at most this many bytes for one image
const MAX_IMAGE: u64 = 4 << 20;
/// the cache is trimmed to this many files at start, oldest first
const CACHE_FILES: usize = 1500;

/// the URL for an image `px` pixels square from Apple's template
pub fn sized(template: &str, px: u32) -> String {
    template.replace("{w}", &px.to_string()).replace("{h}", &px.to_string()).replace("{f}", "jpg")
}

pub fn cache_path(url: &str) -> PathBuf {
    let mut h = DefaultHasher::new();
    url.hash(&mut h);
    cache_dir().join(format!("{:016x}.jpg", h.finish()))
}

/// Apple's (mzstatic.com), Spotify's (scdn.co, spotifycdn.com), YouTube Music's (Google's)
fn image_host(h: &str) -> bool {
    [".mzstatic.com", ".scdn.co", ".spotifycdn.com", ".googleusercontent.com", ".ggpht.com", ".ytimg.com"].iter().any(|d| h.ends_with(d))
}

fn fetch(agent: &ureq::Agent, url: &str) -> Option<Vec<u8>> {
    let p = cache_path(url);
    if let Ok(b) = std::fs::read(&p) {
        return Some(b);
    }
    // only the services' image servers
    if !url.starts_with("https://") || !url.split('/').nth(2).is_some_and(image_host) {
        return None;
    }
    let r = agent.get(url).call().ok()?;
    let mut b = Vec::new();
    r.into_reader().take(MAX_IMAGE).read_to_end(&mut b).ok()?;
    let _ = std::fs::create_dir_all(cache_dir());
    let tmp = p.with_extension("part");
    if std::fs::write(&tmp, &b).is_ok() {
        let _ = std::fs::rename(&tmp, &p);
    }
    Some(b)
}

fn trim_cache() {
    let Ok(rd) = std::fs::read_dir(cache_dir()) else { return };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> =
        rd.flatten().filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path()))).collect();
    if files.len() <= CACHE_FILES {
        return;
    }
    files.sort();
    for (_, p) in &files[..files.len() - CACHE_FILES] {
        let _ = std::fs::remove_file(p);
    }
}

/// a fetcher: get(url) returns at once; done(url, bytes) is called on a worker thread
#[derive(Clone)]
pub struct Art {
    tx: mpsc::Sender<String>,
}

impl Art {
    pub fn new<F: Fn(String, Vec<u8>) + Send + Sync + 'static>(done: F) -> Art {
        let (tx, rx) = mpsc::channel::<String>();
        let rx = Arc::new(Mutex::new(rx));
        let done = Arc::new(done);
        let agent = ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(10)).timeout(Duration::from_secs(30)).user_agent("titan-music/0.1").build();
        std::thread::spawn(trim_cache);
        for i in 0..2 {
            let (rx, done, agent) = (rx.clone(), done.clone(), agent.clone());
            let _ = std::thread::Builder::new().name(format!("art{i}")).spawn(move || {
                loop {
                    let url = match rx.lock().unwrap().recv() {
                        Ok(u) => u,
                        Err(_) => return,
                    };
                    if let Some(b) = fetch(&agent, &url) {
                        done(url, b);
                    }
                }
            });
        }
        Art { tx }
    }

    pub fn get(&self, url: &str) {
        let _ = self.tx.send(url.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_template() {
        assert_eq!(sized("https://is1-ssl.mzstatic.com/image/thumb/x/{w}x{h}bb.{f}", 120), "https://is1-ssl.mzstatic.com/image/thumb/x/120x120bb.jpg");
    }

    #[test]
    fn refuses_other_hosts() {
        let agent = ureq::AgentBuilder::new().build();
        assert!(fetch(&agent, "https://example.com/a.jpg").is_none());
        assert!(fetch(&agent, "http://is1-ssl.mzstatic.com/a.jpg").is_none());
        assert!(fetch(&agent, "https://evil.example/x.scdn.co.jpg").is_none());
        assert!(image_host("i.scdn.co") && image_host("lh3.googleusercontent.com") && !image_host("scdn.co.evil.com"));
    }
}
