//! titan-files' library: listing folders, and the operations the app runs on a worker thread
//! (copy, move, delete to the trash, restore, delete for good, rename, new folder), with
//! progress and cancelling. Names never collide: a name that's taken becomes "name (2).ext".
//!
//! The trash follows the freedesktop spec: the home's is `~/.local/share/Trash`; on another
//! file system (the SD card) it's `<mount>/.Trash-<uid>`; each item has a `.trashinfo` with its
//! original path and when it was deleted.

use std::{
    fs,
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::SystemTime,
};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Folder,
    File,
    Link,
    Other,
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    pub kind: Kind,
    /// a link's target is a folder
    pub to_folder: bool,
    pub size: u64,
    pub modified: i64,
    pub hidden: bool,
}

impl Entry {
    pub fn is_folder(&self) -> bool {
        self.kind == Kind::Folder || (self.kind == Kind::Link && self.to_folder)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Sort {
    Name,
    Newest,
    Largest,
}

/// a folder's entries, folders first, then by `sort`
pub fn list(dir: &Path, show_hidden: bool, sort: Sort) -> io::Result<Vec<Entry>> {
    let mut v = Vec::new();
    for e in fs::read_dir(dir)? {
        let Ok(e) = e else { continue };
        let name = e.file_name().to_string_lossy().into_owned();
        let hidden = name.starts_with('.');
        if hidden && !show_hidden {
            continue;
        }
        let path = e.path();
        let Ok(lm) = fs::symlink_metadata(&path) else { continue };
        let ft = lm.file_type();
        let (kind, to_folder, size, modified) = if ft.is_symlink() {
            let m = fs::metadata(&path).ok();
            (Kind::Link, m.as_ref().is_some_and(|m| m.is_dir()), m.as_ref().map(|m| m.len()).unwrap_or(0), lm.mtime())
        } else if ft.is_dir() {
            (Kind::Folder, true, 0, lm.mtime())
        } else if ft.is_file() {
            (Kind::File, false, lm.len(), lm.mtime())
        } else {
            (Kind::Other, false, 0, lm.mtime())
        };
        v.push(Entry { name, path, kind, to_folder, size, modified, hidden });
    }
    v.sort_by(|a, b| {
        b.is_folder().cmp(&a.is_folder()).then_with(|| match sort {
            Sort::Name => natural(&a.name, &b.name),
            Sort::Newest => b.modified.cmp(&a.modified).then_with(|| natural(&a.name, &b.name)),
            Sort::Largest => b.size.cmp(&a.size).then_with(|| natural(&a.name, &b.name)),
        })
    });
    Ok(v)
}

/// "file2" before "file10", case ignored
pub fn natural(a: &str, b: &str) -> std::cmp::Ordering {
    let (mut x, mut y) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (x.peek().copied(), y.peek().copied()) {
            (None, None) => return a.cmp(b),
            (None, _) => return std::cmp::Ordering::Less,
            (_, None) => return std::cmp::Ordering::Greater,
            (Some(c), Some(d)) if c.is_ascii_digit() && d.is_ascii_digit() => {
                let n: String = std::iter::from_fn(|| x.next_if(|c| c.is_ascii_digit())).collect();
                let m: String = std::iter::from_fn(|| y.next_if(|c| c.is_ascii_digit())).collect();
                let (n1, m1) = (n.trim_start_matches('0'), m.trim_start_matches('0'));
                let o = n1.len().cmp(&m1.len()).then_with(|| n1.cmp(m1));
                if o != std::cmp::Ordering::Equal {
                    return o;
                }
            }
            (Some(c), Some(d)) => {
                let o = c.to_lowercase().cmp(d.to_lowercase());
                if o != std::cmp::Ordering::Equal {
                    return o;
                }
                x.next();
                y.next();
            }
        }
    }
}

/// a free name in `dir` for `name`: itself, else "stem (2).ext", "stem (3).ext"...
pub fn free_name(dir: &Path, name: &str) -> PathBuf {
    let p = dir.join(name);
    if fs::symlink_metadata(&p).is_err() {
        return p;
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    // "photo (2)" goes on to "photo (3)", not "photo (2) (2)"
    let base = match stem.rfind(" (") {
        Some(i) if stem.ends_with(')') && stem[i + 2..stem.len() - 1].parse::<u32>().is_ok() => &stem[..i],
        _ => stem,
    };
    for n in 2.. {
        let p = dir.join(format!("{base} ({n}){ext}"));
        if fs::symlink_metadata(&p).is_err() {
            return p;
        }
    }
    unreachable!()
}

pub fn human_size(n: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if n < 1024 {
        return format!("{n} B");
    }
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if v < 10.0 { format!("{v:.1} {}", U[i]) } else { format!("{v:.0} {}", U[i]) }
}

/// whether `inner` is `outer` or inside it (copying a folder into itself)
pub fn is_within(inner: &Path, outer: &Path) -> bool {
    let (i, o) = (fs::canonicalize(inner).unwrap_or_else(|_| inner.into()), fs::canonicalize(outer).unwrap_or_else(|_| outer.into()));
    i.starts_with(&o)
}

/// files and bytes under these paths (links counted, not followed)
pub fn measure(paths: &[PathBuf]) -> (u64, u64) {
    let (mut files, mut bytes) = (0, 0);
    let mut stack: Vec<PathBuf> = paths.to_vec();
    while let Some(p) = stack.pop() {
        let Ok(m) = fs::symlink_metadata(&p) else { continue };
        if m.is_dir() {
            if let Ok(rd) = fs::read_dir(&p) {
                stack.extend(rd.flatten().map(|e| e.path()));
            }
        } else {
            files += 1;
            bytes += m.len();
        }
    }
    (files, bytes)
}

/// progress shared with the app: done/total bytes, the item at hand, cancel
#[derive(Default)]
pub struct Progress {
    pub done: AtomicU64,
    pub total: AtomicU64,
    pub cancel: AtomicBool,
    pub current: std::sync::Mutex<String>,
}

impl Progress {
    fn cancelled(&self) -> io::Result<()> {
        if self.cancel.load(Ordering::Relaxed) { Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled")) } else { Ok(()) }
    }
    fn at(&self, p: &Path) {
        *self.current.lock().unwrap() = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    }
}

fn copy_file(src: &Path, dst: &Path, m: &fs::Metadata, pr: &Progress) -> io::Result<()> {
    let mut i = fs::File::open(src)?;
    // write to a dot file, then rename: a cancelled or failed copy leaves no half file
    let tmp = dst.with_file_name(format!(".{}.part", dst.file_name().unwrap_or_default().to_string_lossy()));
    let r = (|| {
        let mut o = fs::File::create(&tmp)?;
        let mut buf = vec![0u8; 1 << 20];
        loop {
            pr.cancelled()?;
            let n = i.read(&mut buf)?;
            if n == 0 {
                break;
            }
            o.write_all(&buf[..n])?;
            pr.done.fetch_add(n as u64, Ordering::Relaxed);
        }
        o.sync_all()?;
        drop(o);
        // FAT has no permission bits: best effort
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(m.mode() & 0o7777));
        let _ = set_mtime(&tmp, m.mtime());
        fs::rename(&tmp, dst)
    })();
    if r.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    r
}

fn set_mtime(p: &Path, secs: i64) -> io::Result<()> {
    let f = fs::OpenOptions::new().write(true).open(p)?;
    f.set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(secs.max(0) as u64))
}

/// copy `src` (file, link or folder) to exactly `dst`
fn copy_tree(src: &Path, dst: &Path, pr: &Progress) -> io::Result<()> {
    pr.cancelled()?;
    pr.at(src);
    let m = fs::symlink_metadata(src)?;
    if m.file_type().is_symlink() {
        let t = fs::read_link(src)?;
        return std::os::unix::fs::symlink(t, dst).or_else(|_| {
            // FAT can't hold links: copy what it points at
            let tm = fs::metadata(src)?;
            if tm.is_dir() { copy_tree(&fs::canonicalize(src)?, dst, pr) } else { copy_file(src, dst, &tm, pr) }
        });
    }
    if m.is_dir() {
        fs::create_dir(dst)?;
        for e in fs::read_dir(src)? {
            let e = e?;
            copy_tree(&e.path(), &dst.join(e.file_name()), pr)?;
        }
        let _ = fs::set_permissions(dst, fs::Permissions::from_mode(m.mode() & 0o7777));
        return Ok(());
    }
    if m.is_file() {
        return copy_file(src, dst, &m, pr);
    }
    Err(io::Error::other(format!("{} is a device or socket", src.display())))
}

/// copy these into `dir`; the new paths
pub fn copy(paths: &[PathBuf], dir: &Path, pr: &Progress) -> io::Result<Vec<PathBuf>> {
    pr.total.store(measure(paths).1, Ordering::Relaxed);
    let mut out = Vec::new();
    for p in paths {
        if fs::symlink_metadata(p)?.is_dir() && is_within(dir, p) {
            return Err(io::Error::other(format!("can't copy {} into itself", name_of(p))));
        }
        let dst = free_name(dir, &name_of(p));
        if let Err(e) = copy_tree(p, &dst, pr) {
            // what was made of this item goes
            let _ = remove_tree(&dst);
            return Err(e);
        }
        out.push(dst);
    }
    Ok(out)
}

/// move these into `dir` (rename, or copy then delete across file systems); the new paths
pub fn move_to(paths: &[PathBuf], dir: &Path, pr: &Progress) -> io::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let mut slow = Vec::new();
    for p in paths {
        if p.parent() == Some(dir) {
            out.push(p.clone()); // already there
            continue;
        }
        if fs::symlink_metadata(p)?.is_dir() && is_within(dir, p) {
            return Err(io::Error::other(format!("can't move {} into itself", name_of(p))));
        }
        let dst = free_name(dir, &name_of(p));
        match rename_real(p, &dst) {
            Ok(()) => out.push(dst),
            Err(e) if e.raw_os_error() == Some(libc::EXDEV) => slow.push((p.clone(), dst)),
            Err(e) => return Err(e),
        }
    }
    pr.total.store(measure(&slow.iter().map(|s| s.0.clone()).collect::<Vec<_>>()).1, Ordering::Relaxed);
    for (p, dst) in slow {
        if let Err(e) = copy_tree(&p, &dst, pr) {
            let _ = remove_tree(&dst);
            return Err(e);
        }
        remove_tree(&p)?;
        out.push(dst);
    }
    Ok(out)
}

pub fn remove_tree(p: &Path) -> io::Result<()> {
    let m = fs::symlink_metadata(p)?;
    if m.is_dir() { fs::remove_dir_all(p) } else { fs::remove_file(p) }
}

pub fn name_of(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.display().to_string())
}

pub fn rename(p: &Path, new_name: &str) -> io::Result<PathBuf> {
    let new_name = new_name.trim();
    if new_name.is_empty() || new_name.contains('/') || new_name == "." || new_name == ".." {
        return Err(io::Error::other("that name can't be used"));
    }
    let dst = p.with_file_name(new_name);
    if dst == p {
        return Ok(dst);
    }
    if fs::symlink_metadata(&dst).is_ok() {
        return Err(io::Error::other(format!("{new_name} already exists here")));
    }
    fs::rename(p, &dst)?;
    Ok(dst)
}

pub fn new_folder(dir: &Path, name: &str) -> io::Result<PathBuf> {
    let name = name.trim();
    if name.is_empty() || name.contains('/') {
        return Err(io::Error::other("that name can't be used"));
    }
    let p = free_name(dir, name);
    fs::create_dir(&p)?;
    Ok(p)
}

// ---- the trash ----

pub fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/root".into()))
}

/// the home's trash
pub fn home_trash() -> PathBuf {
    std::env::var("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|_| home().join(".local/share")).join("Trash")
}

/// the top of the file system `p` is on (walk up while the device stays the same)
fn mount_top(p: &Path) -> PathBuf {
    let dev = |q: &Path| fs::metadata(q).map(|m| m.dev()).ok();
    let mut cur = fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let d = dev(&cur);
    while let Some(up) = cur.parent() {
        if dev(up) != d {
            break;
        }
        cur = up.to_path_buf();
    }
    cur
}

/// where the SD card is mounted; ~/Pictures and ~/Documents are its folders, bound there
pub const CARD: &str = "/media/sdcard";
const CARD_BINDS: [&str; 2] = ["Pictures", "Documents"];

/// the same file through the card's own mount, when it's reached through a bind (~/Pictures/x
/// is /media/sdcard/Pictures/x): renames across the bind fail, through the mount they don't
pub fn real_path(p: &Path) -> PathBuf {
    let card = Path::new(CARD);
    let same_dev = |a: &Path, b: &Path| match (fs::symlink_metadata(a), fs::metadata(b)) {
        (Ok(x), Ok(y)) => x.dev() == y.dev(),
        _ => false,
    };
    let h = home();
    for sub in CARD_BINDS {
        if let Ok(rest) = p.strip_prefix(h.join(sub))
            && same_dev(&h.join(sub), card)
        {
            return card.join(sub).join(rest);
        }
    }
    p.to_path_buf()
}

/// rename, going through the card's mount for paths reached through its binds
fn rename_real(from: &Path, to: &Path) -> io::Result<()> {
    match fs::rename(from, to) {
        Err(e) if e.raw_os_error() == Some(libc::EXDEV) => fs::rename(real_path(from), real_path(to)),
        r => r,
    }
}

/// the trash for an item: the home's when it's on the home's file system, else the mount's
pub fn trash_for(p: &Path) -> PathBuf {
    let real = real_path(p);
    if real.starts_with(CARD) && real != p {
        return Path::new(CARD).join(format!(".Trash-{}", unsafe { libc::getuid() }));
    }
    let dev = |q: &Path| fs::symlink_metadata(q).map(|m| m.dev()).ok();
    let home_dev = dev(&home());
    // the item itself may be a mount's bind (~/Pictures): its parent decides only for links
    if dev(p) == home_dev {
        return home_trash();
    }
    mount_top(p).join(format!(".Trash-{}", unsafe { libc::getuid() }))
}

fn encode_path(p: &Path) -> String {
    let mut o = String::new();
    for b in p.as_os_str().as_encoded_bytes() {
        match *b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => o.push(*b as char),
            _ => o.push_str(&format!("%{b:02X}")),
        }
    }
    o
}

fn decode_path(s: &str) -> PathBuf {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    PathBuf::from(String::from_utf8_lossy(&out).into_owned())
}

/// move these to their trashes; (trashed name in its trash's files, original) for undo
pub fn trash(paths: &[PathBuf], pr: &Progress) -> io::Result<Vec<(PathBuf, PathBuf)>> {
    let mut out = Vec::new();
    for p in paths {
        pr.cancelled()?;
        pr.at(p);
        let t = trash_for(p);
        fs::create_dir_all(t.join("files"))?;
        fs::create_dir_all(t.join("info"))?;
        let _ = fs::set_permissions(&t, fs::Permissions::from_mode(0o700));
        let dst = free_name(&t.join("files"), &name_of(p));
        let tname = name_of(&dst);
        let abs = fs::canonicalize(p.parent().unwrap_or(Path::new("/"))).unwrap_or_default().join(name_of(p));
        let when = jiff::Zoned::now().strftime("%Y-%m-%dT%H:%M:%S").to_string();
        fs::write(t.join("info").join(format!("{tname}.trashinfo")), format!("[Trash Info]\nPath={}\nDeletionDate={when}\n", encode_path(&abs)))?;
        let moved = match rename_real(p, &dst) {
            Ok(()) => Ok(()),
            // a bind (~/Pictures on the card) or another file system: copy, then remove
            Err(e) if matches!(e.raw_os_error(), Some(libc::EXDEV) | Some(libc::EBUSY)) => copy_tree(p, &dst, pr).and_then(|_| remove_tree(p)),
            Err(e) => Err(e),
        };
        if let Err(e) = moved {
            let _ = fs::remove_file(t.join("info").join(format!("{tname}.trashinfo")));
            return Err(e);
        }
        out.push((dst, abs));
    }
    Ok(out)
}

#[derive(Clone, Debug)]
pub struct Trashed {
    /// where it is now (in a trash's files)
    pub path: PathBuf,
    pub original: PathBuf,
    pub deleted: String,
    pub size: u64,
    pub folder: bool,
}

/// the trashes there are: the home's and the mounted card's
pub fn trashes() -> Vec<PathBuf> {
    let mut v = vec![home_trash()];
    let uid = unsafe { libc::getuid() };
    for top in [CARD] {
        let t = Path::new(top).join(format!(".Trash-{uid}"));
        if t.is_dir() {
            v.push(t);
        }
    }
    v
}

/// what's in the trashes, newest first
pub fn trashed() -> Vec<Trashed> {
    let mut v = Vec::new();
    for t in trashes() {
        let Ok(rd) = fs::read_dir(t.join("files")) else { continue };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let info = fs::read_to_string(t.join("info").join(format!("{name}.trashinfo"))).unwrap_or_default();
            let field = |k: &str| info.lines().find_map(|l| l.strip_prefix(k)).unwrap_or("").to_string();
            let original = if info.is_empty() { PathBuf::from(&name) } else { decode_path(&field("Path=")) };
            let m = fs::symlink_metadata(e.path()).ok();
            let folder = m.as_ref().is_some_and(|m| m.is_dir());
            let size = if folder { measure(&[e.path()]).1 } else { m.map(|m| m.len()).unwrap_or(0) };
            v.push(Trashed { path: e.path(), original, deleted: field("DeletionDate="), size, folder });
        }
    }
    v.sort_by(|a, b| b.deleted.cmp(&a.deleted));
    v
}

fn info_of(trashed: &Path) -> PathBuf {
    let t = trashed.parent().and_then(Path::parent).unwrap_or(Path::new("/"));
    t.join("info").join(format!("{}.trashinfo", name_of(trashed)))
}

/// put trashed items back (a taken name gets " (n)"; a gone folder is made again); where they went
pub fn restore(items: &[(PathBuf, PathBuf)], pr: &Progress) -> io::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for (t, orig) in items {
        let dir = orig.parent().unwrap_or(Path::new("/"));
        fs::create_dir_all(dir)?;
        let dst = free_name(dir, &name_of(orig));
        match rename_real(t, &dst) {
            Ok(()) => {}
            Err(e) if matches!(e.raw_os_error(), Some(libc::EXDEV) | Some(libc::EBUSY)) => {
                copy_tree(t, &dst, pr)?;
                remove_tree(t)?;
            }
            Err(e) => return Err(e),
        }
        let _ = fs::remove_file(info_of(t));
        out.push(dst);
    }
    Ok(out)
}

/// delete trashed items for good
pub fn purge(items: &[PathBuf]) -> io::Result<()> {
    for t in items {
        remove_tree(t)?;
        let _ = fs::remove_file(info_of(t));
    }
    Ok(())
}

/// the operations, run on a worker
#[derive(Clone, Debug)]
pub enum Op {
    Copy(Vec<PathBuf>, PathBuf),
    Move(Vec<PathBuf>, PathBuf),
    Trash(Vec<PathBuf>),
    Restore(Vec<(PathBuf, PathBuf)>),
    Purge(Vec<PathBuf>),
}

#[derive(Debug)]
pub enum Done {
    Copied(Vec<PathBuf>),
    Moved(Vec<PathBuf>),
    Trashed(Vec<(PathBuf, PathBuf)>),
    Restored(Vec<PathBuf>),
    Purged(usize),
    Failed(String),
}

pub fn run(op: Op, pr: &Arc<Progress>) -> Done {
    let r = match op {
        Op::Copy(p, d) => copy(&p, &d, pr).map(Done::Copied),
        Op::Move(p, d) => move_to(&p, &d, pr).map(Done::Moved),
        Op::Trash(p) => trash(&p, pr).map(Done::Trashed),
        Op::Restore(i) => restore(&i, pr).map(Done::Restored),
        Op::Purge(i) => purge(&i).map(|_| Done::Purged(i.len())),
    };
    r.unwrap_or_else(|e| Done::Failed(if e.kind() == io::ErrorKind::Interrupted { "Cancelled".into() } else { e.to_string() }))
}

/// what a file is, for viewing: text, image, or neither
#[derive(Debug, PartialEq)]
pub enum Look {
    Image,
    Text,
    Audio,
    Video,
    Other,
}

pub fn look(p: &Path) -> Look {
    let ext = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "tif" | "tiff" | "ico" => return Look::Image,
        "mp3" | "flac" | "ogg" | "opus" | "wav" | "m4a" | "aac" => return Look::Audio,
        "mp4" | "mkv" | "webm" | "mov" | "avi" | "m4v" => return Look::Video,
        _ => {}
    }
    // text: the first 64 KB is UTF-8 without NULs
    let mut b = vec![0u8; 65536];
    let n = fs::File::open(p).and_then(|mut f| f.read(&mut b)).unwrap_or(0);
    let head = &b[..n];
    if n == 0 {
        return Look::Text;
    }
    if !head.contains(&0) {
        // a cut in the middle of a character at the end is fine
        match std::str::from_utf8(head) {
            Ok(_) => return Look::Text,
            Err(e) if e.error_len().is_none() => return Look::Text,
            Err(_) => {}
        }
    }
    Look::Other
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("titan-files-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn names_and_sizes() {
        let d = tmp("names");
        fs::write(d.join("a.txt"), "x").unwrap();
        assert_eq!(free_name(&d, "b.txt"), d.join("b.txt"));
        assert_eq!(free_name(&d, "a.txt"), d.join("a (2).txt"));
        fs::write(d.join("a (2).txt"), "x").unwrap();
        assert_eq!(free_name(&d, "a (2).txt"), d.join("a (3).txt"));
        fs::create_dir(d.join(".cfg")).unwrap();
        assert_eq!(free_name(&d, ".cfg"), d.join(".cfg (2)"));
        assert_eq!(human_size(1536), "1.5 KB");
        assert_eq!(human_size(5), "5 B");
        let mut v = vec!["file10", "File2", "file1"];
        v.sort_by(|a, b| natural(a, b));
        assert_eq!(v, ["file1", "File2", "file10"]);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn copy_move_trash_restore() {
        let d = tmp("ops");
        let src = d.join("src");
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("sub/f.txt"), "hello").unwrap();
        std::os::unix::fs::symlink("sub/f.txt", src.join("link")).unwrap();
        let out = d.join("out");
        fs::create_dir(&out).unwrap();
        let pr = Arc::new(Progress::default());
        let copied = copy(&[src.clone()], &out, &pr).unwrap();
        assert_eq!(fs::read_to_string(copied[0].join("sub/f.txt")).unwrap(), "hello");
        assert_eq!(fs::read_link(copied[0].join("link")).unwrap(), PathBuf::from("sub/f.txt"));
        assert_eq!(pr.done.load(Ordering::Relaxed), 5);
        // again: a second copy beside the first
        let again = copy(&[src.clone()], &out, &pr).unwrap();
        assert_eq!(again[0], out.join("src (2)"));
        // into itself: refused
        assert!(copy(&[src.clone()], &src.join("sub"), &pr).is_err());
        let moved = move_to(&[out.join("src (2)")], &d, &pr).unwrap();
        assert_eq!(moved[0], d.join("src (2)"));
        assert!(!out.join("src (2)").exists());
        // the trash (in a test home)
        let home = d.join("home");
        fs::create_dir(&home).unwrap();
        unsafe { std::env::set_var("XDG_DATA_HOME", home.join("share")) };
        let f = d.join("gone.txt");
        fs::write(&f, "bye").unwrap();
        // same file system as the test home: the home's trash
        let t = trash(std::slice::from_ref(&f), &pr).unwrap();
        assert!(!f.exists());
        let info = fs::read_to_string(home.join("share/Trash/info/gone.txt.trashinfo")).unwrap();
        assert!(info.contains("Path=/") && info.contains("gone.txt"), "{info}");
        let back = restore(&t, &pr).unwrap();
        assert_eq!(fs::read_to_string(&back[0]).unwrap(), "bye");
        let t2 = trash(&[back[0].clone()], &pr).unwrap();
        purge(&[t2[0].0.clone()]).unwrap();
        assert!(!t2[0].0.exists());
        let _ = fs::remove_dir_all(&d);
    }

    /// on the phone (TITAN_FILES_LIVE=1): a file in ~/Documents, which is the card's folder bound
    /// into the home, goes to the card's trash by a rename and comes back
    #[test]
    fn card_bind_trash_live() {
        if std::env::var_os("TITAN_FILES_LIVE").is_none() {
            return;
        }
        let f = home().join("Documents/.titan-files-selftest");
        fs::write(&f, "x").unwrap();
        assert_eq!(real_path(&f), Path::new(CARD).join("Documents/.titan-files-selftest"));
        assert_eq!(trash_for(&f), Path::new(CARD).join(format!(".Trash-{}", unsafe { libc::getuid() })));
        let pr = Arc::new(Progress::default());
        let t = trash(std::slice::from_ref(&f), &pr).unwrap();
        assert!(t[0].0.starts_with(CARD), "{:?}", t[0].0);
        assert_eq!(pr.done.load(Ordering::Relaxed), 0, "a rename, not a copy");
        assert!(trashed().iter().any(|x| x.path == t[0].0));
        let back = restore(&t, &pr).unwrap();
        assert_eq!(back[0], f);
        assert_eq!(pr.done.load(Ordering::Relaxed), 0, "restored by a rename too");
        fs::remove_file(&f).unwrap();
    }

    #[test]
    fn looks() {
        let d = tmp("look");
        fs::write(d.join("a.conf"), "key = välue\n").unwrap();
        fs::write(d.join("b.bin"), [0u8, 1, 2, 255]).unwrap();
        assert_eq!(look(&d.join("a.conf")), Look::Text);
        assert_eq!(look(&d.join("b.bin")), Look::Other);
        assert_eq!(look(Path::new("x.JPG")), Look::Image);
        assert_eq!(decode_path(&encode_path(Path::new("/r/a b%c.txt"))), PathBuf::from("/r/a b%c.txt"));
        let _ = fs::remove_dir_all(&d);
    }
}
