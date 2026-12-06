//! The copy on the phone (TITAN_MAIL_CACHE, else ~/.cache/titan-mail; 0700, files 0600): per
//! account, its folders, each folder's newest messages (summaries), and the messages opened (the
//! whole RFC 822 bytes; at most KEEP_BODIES an account, the oldest dropped). The app shows it at
//! once, then the server's answer replaces it. POP3 accounts keep everything here: the server
//! has no folders or flags.

use crate::account::write_private;
use crate::imap::Folder;
use crate::mime::Summary;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const KEEP_BODIES: usize = 400;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FolderCache {
    pub uidvalidity: u32,
    /// messages in the folder on the server
    pub exists: u32,
    /// newest first
    pub messages: Vec<Summary>,
    /// Unix seconds, of the last answer from the server
    pub updated: i64,
}

impl FolderCache {
    pub fn unseen(&self) -> usize {
        self.messages.iter().filter(|m| !m.seen).count()
    }

    pub fn find_mut(&mut self, key: &str) -> Option<&mut Summary> {
        self.messages.iter_mut().find(|m| m.key == key)
    }

    /// what's here for older messages than the newest page fetched: kept below it
    pub fn merge_newest(&mut self, fetched: Vec<Summary>) {
        let lowest = fetched.iter().map(|m| m.uid).min().unwrap_or(u32::MAX);
        let older: Vec<Summary> = self.messages.drain(..).filter(|m| m.uid < lowest).collect();
        self.messages = fetched;
        self.messages.extend(older);
    }

    /// an older page, under what's here
    pub fn merge_older(&mut self, fetched: Vec<Summary>) {
        let lowest = self.messages.iter().map(|m| m.uid).min().unwrap_or(u32::MAX);
        self.messages.extend(fetched.into_iter().filter(|m| m.uid < lowest));
    }
}

fn hex(s: &str) -> String {
    s.bytes().map(|b| format!("{b:02x}")).collect()
}

#[derive(Debug, Clone)]
pub struct Cache {
    pub root: PathBuf,
}

impl Cache {
    pub fn new(root: PathBuf) -> Cache {
        Cache { root }
    }

    pub fn default_root() -> PathBuf {
        if let Some(d) = std::env::var_os("TITAN_MAIL_CACHE") {
            return PathBuf::from(d);
        }
        let home = std::env::var("HOME").unwrap_or_else(|_| "/root".into());
        Path::new(&home).join(".cache/titan-mail")
    }

    fn dir(&self, acct: &str) -> PathBuf {
        self.root.join(acct)
    }

    fn read<T: for<'de> Deserialize<'de> + Default>(p: &Path) -> T {
        std::fs::read(p).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    fn write<T: Serialize>(p: &Path, v: &T) {
        if let Ok(b) = serde_json::to_vec(v)
            && let Err(e) = write_private(p, &b)
        {
            eprintln!("titan-mail: {}: {e}", p.display());
        }
    }

    pub fn folders(&self, acct: &str) -> Vec<Folder> {
        Self::read(&self.dir(acct).join("folders.json"))
    }

    pub fn save_folders(&self, acct: &str, f: &[Folder]) {
        Self::write(&self.dir(acct).join("folders.json"), &f);
    }

    pub fn folder(&self, acct: &str, folder: &str) -> FolderCache {
        Self::read(&self.dir(acct).join(format!("f-{}.json", hex(folder))))
    }

    pub fn save_folder(&self, acct: &str, folder: &str, c: &FolderCache) {
        Self::write(&self.dir(acct).join(format!("f-{}.json", hex(folder))), c);
    }

    /// change a folder's copy in place
    pub fn update_folder<F: FnOnce(&mut FolderCache)>(&self, acct: &str, folder: &str, f: F) -> FolderCache {
        let mut c = self.folder(acct, folder);
        f(&mut c);
        self.save_folder(acct, folder, &c);
        c
    }

    fn body_path(&self, acct: &str, folder: &str, key: &str) -> PathBuf {
        self.dir(acct).join("m").join(format!("{}-{}.eml", hex(folder), hex(key)))
    }

    pub fn body(&self, acct: &str, folder: &str, key: &str) -> Option<Vec<u8>> {
        std::fs::read(self.body_path(acct, folder, key)).ok()
    }

    pub fn save_body(&self, acct: &str, folder: &str, key: &str, raw: &[u8]) {
        let p = self.body_path(acct, folder, key);
        if let Err(e) = write_private(&p, raw) {
            eprintln!("titan-mail: {}: {e}", p.display());
        }
        self.trim(acct);
    }

    pub fn drop_body(&self, acct: &str, folder: &str, key: &str) {
        let _ = std::fs::remove_file(self.body_path(acct, folder, key));
    }

    /// at most KEEP_BODIES messages kept, the least recently written dropped
    fn trim(&self, acct: &str) {
        let Ok(rd) = std::fs::read_dir(self.dir(acct).join("m")) else { return };
        let mut files: Vec<(std::time::SystemTime, PathBuf)> = rd.flatten().filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path()))).collect();
        if files.len() <= KEEP_BODIES {
            return;
        }
        files.sort();
        for (_, p) in &files[..files.len() - KEEP_BODIES] {
            let _ = std::fs::remove_file(p);
        }
    }

    pub fn remove_account(&self, acct: &str) {
        let _ = std::fs::remove_dir_all(self.dir(acct));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(uid: u32) -> Summary {
        Summary { key: uid.to_string(), uid, ..Default::default() }
    }

    #[test]
    fn merging() {
        let mut c = FolderCache { messages: vec![m(9), m(8), m(5), m(3)], ..Default::default() };
        // the newest page now: 10, 9 (8 was deleted), then what was below it
        c.merge_newest(vec![m(10), m(9), m(7)]);
        assert_eq!(c.messages.iter().map(|x| x.uid).collect::<Vec<_>>(), [10, 9, 7, 5, 3]);
        c.merge_older(vec![m(4), m(3), m(2)]);
        assert_eq!(c.messages.iter().map(|x| x.uid).collect::<Vec<_>>(), [10, 9, 7, 5, 3, 2]);
    }

    #[test]
    fn files() {
        let d = std::env::temp_dir().join(format!("titan-mail-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let c = Cache::new(d.clone());
        let fc = FolderCache { exists: 2, messages: vec![m(2), m(1)], ..Default::default() };
        c.save_folder("a1", "[Gmail]/Sent Mail", &fc);
        assert_eq!(c.folder("a1", "[Gmail]/Sent Mail"), fc);
        assert_eq!(c.folder("a1", "INBOX"), FolderCache::default());
        c.update_folder("a1", "[Gmail]/Sent Mail", |f| f.find_mut("2").unwrap().seen = true);
        assert!(c.folder("a1", "[Gmail]/Sent Mail").messages[0].seen);
        c.save_body("a1", "INBOX", "a/b", b"x");
        assert_eq!(c.body("a1", "INBOX", "a/b").unwrap(), b"x");
        c.drop_body("a1", "INBOX", "a/b");
        assert!(c.body("a1", "INBOX", "a/b").is_none());
        c.remove_account("a1");
        assert!(!d.join("a1").exists());
        let _ = std::fs::remove_dir_all(&d);
    }
}
