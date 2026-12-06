//! What the Android settings (titan-systems' Android page) asks the daemon, as root: the images'
//! state and their update (Waydroid's OTA, downloaded in a thread of the daemon's, with progress
//! the app polls), the space Android takes, removing the images or wiping Android's data, its
//! properties (`prop.NAME=VALUE` in the settings file) and the headless mode. Anything that
//! changes the images or the data is refused while the container runs.
//!
//!     info                  JSON: the container, the images, the settings, the download
//!     versions TYPE         JSON: the LineageOS versions there are, each's newest build
//!     check TYPE [VERSION]  JSON: the newest release of each channel past the one installed
//!     update TYPE [VERSION] start downloading (GAPPS or VANILLA; the newest version unless
//!                           named); `info` follows it. An older version than installed only
//!                           over empty data: an older Android can't read a newer one's
//!     cancel                stop the download
//!     sizes                 JSON: bytes in the images, Android's data and the system overlay
//!     remove-images         the images gone (Android can't start until `update`)
//!     wipe-data             Android's data and its overlay gone: a factory reset
//!     prop NAME [VALUE]     set an Android property for the next start (no VALUE: remove it)
//!     headless-mode MODE    stop-sf or sleep (daemon.rs)
//!     immersive on|off      total immersion: titan-comp leaves Android only for back or home
//!                           held (its android.rs reads `immersive=1` from the settings file)

use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::Path,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use crate::{
    conf::{self, Conf},
    images,
};

/// the download the app started
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Job {
    pub running: bool,
    pub what: String,
    pub got: u64,
    pub total: u64,
    pub error: String,
    /// when it ended (Unix seconds), 0 before
    pub finished: u64,
}

static JOB: Mutex<Job> = Mutex::new(Job { running: false, what: String::new(), got: 0, total: 0, error: String::new(), finished: 0 });
static CANCEL: AtomicBool = AtomicBool::new(false);

fn job() -> std::sync::MutexGuard<'static, Job> {
    JOB.lock().unwrap_or_else(|e| e.into_inner())
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

struct JobProgress;

impl images::Progress for JobProgress {
    fn progress(&self, what: &str, got: u64, total: u64) {
        let mut j = job();
        j.what = what.to_string();
        j.got = got;
        j.total = total;
    }
    fn cancelled(&self) -> bool {
        CANCEL.load(Ordering::Relaxed)
    }
    fn step(&self) -> u64 {
        1 << 20
    }
}

const BUSY: &str = "Android is running: stop it first";

fn check_type(t: &str) -> Result<&str, String> {
    match t {
        "GAPPS" | "VANILLA" => Ok(t),
        _ => Err(format!("{t:?}: GAPPS or VANILLA")),
    }
}

/// "TYPE [VERSION]"
fn type_and_version(rest: &str) -> Result<(String, Option<String>), String> {
    let mut it = rest.split_whitespace();
    let t = check_type(it.next().unwrap_or(""))?.to_string();
    let v = it.next().map(str::to_string);
    if let Some(v) = v.as_deref().filter(|v| !images::valid_version(v)) {
        return Err(format!("{v:?}: a version such as 20.0"));
    }
    Ok((t, v))
}

/// Android's data has something in it
fn data_in_use(c: &Conf) -> bool {
    data_dir(c).is_some_and(|(d, _)| fs::read_dir(d).is_ok_and(|mut rd| rd.next().is_some()))
}

/// `update TYPE [VERSION]`: the download in a thread of its own
pub fn update(rest: &str, busy: bool) -> Result<String, String> {
    let (t, version) = type_and_version(rest)?;
    if busy {
        return Err(BUSY.into());
    }
    let c = Conf::load();
    if let (Some(want), Some(have)) = (version.as_deref(), c.get("system_version"))
        && images::version_key(want) < images::version_key(have)
        && have_images()
        && data_in_use(&c)
    {
        return Err(format!("Android {have}'s data can't be used by an older Android: erase Android's data first (Storage)"));
    }
    let mut j = job();
    if j.running {
        return Err("already downloading".into());
    }
    *j = Job { running: true, what: "Looking for the newest release".into(), ..Job::default() };
    CANCEL.store(false, Ordering::Relaxed);
    std::thread::spawn(move || {
        let r = images::init_with(&t, version.as_deref(), &JobProgress);
        if let Err(e) = &r {
            eprintln!("titan-waydroid: update {t}: {e}");
        }
        let mut j = job();
        j.running = false;
        j.error = r.err().unwrap_or_default();
        j.finished = now();
    });
    Ok("started".into())
}

/// the images are coming down: the container may not start meanwhile
pub fn downloading() -> bool {
    job().running
}

pub fn cancel() -> Result<String, String> {
    if !job().running {
        return Err("nothing is downloading".into());
    }
    CANCEL.store(true, Ordering::Relaxed);
    Ok(String::new())
}

fn release_json(r: &Option<images::Release>) -> serde_json::Value {
    match r {
        Some(r) => serde_json::json!({ "datetime": r.datetime, "filename": r.filename, "size": r.size, "version": r.version }),
        None => serde_json::Value::Null,
    }
}

/// `check TYPE [VERSION]`: what `update` would download (another type or version than
/// installed: all of it)
pub fn check(rest: &str) -> Result<String, String> {
    let (t, version) = type_and_version(rest)?;
    let c = Conf::load();
    let sys = images::system_ota(&t);
    let version = match version {
        Some(v) => v,
        None => images::versions(&sys)?.first().map(|r| r.version.clone()).unwrap_or_default(),
    };
    let same = |k: &str| c.get(k) == Some(version.as_str()) && have_images();
    let sd = if c.get("system_ota") == Some(sys.as_str()) && same("system_version") { c.get_or("system_datetime", "0").parse().unwrap_or(0) } else { 0 };
    let vd = if same("vendor_version") { c.get_or("vendor_datetime", "0").parse().unwrap_or(0) } else { 0 };
    let s = images::newest(&sys, sd, Some(&version))?;
    let v = images::newest(&images::vendor_ota("MAINLINE"), vd, Some(&version))?;
    Ok(serde_json::json!({ "system": release_json(&s), "vendor": release_json(&v) }).to_string())
}

/// `versions TYPE`
pub fn versions(rest: &str) -> Result<String, String> {
    let t = check_type(rest.trim())?;
    let list: Vec<serde_json::Value> = images::versions(&images::system_ota(t))?.into_iter().map(|r| release_json(&Some(r))).collect();
    Ok(serde_json::Value::from(list).to_string())
}

fn img_bytes(name: &str) -> u64 {
    fs::metadata(Path::new(conf::IMAGES).join(name)).map_or(0, |m| m.len())
}

fn have_images() -> bool {
    img_bytes("system.img") > 0 && img_bytes("vendor.img") > 0
}

/// the properties the settings file sets (`prop.NAME=VALUE`)
pub fn props(c: &Conf) -> serde_json::Map<String, serde_json::Value> {
    c.0.iter().filter_map(|(k, v)| k.strip_prefix("prop.").map(|n| (n.to_string(), serde_json::Value::from(v.clone())))).collect()
}

/// `info`: `state` is LXC's (STOPPED, RUNNING, FROZEN...), `running` whether a session has it
pub fn info(state: &str, running: bool) -> String {
    let c = Conf::load();
    let j = job().clone();
    serde_json::json!({
        "state": state,
        "running": running,
        "images_ready": have_images(),
        "system_type": images::system_type(c.get_or("system_ota", "")),
        "system_filename": c.get_or("system_filename", ""),
        "system_version": c.get_or("system_version", ""),
        "system_datetime": c.get_or("system_datetime", "0").parse::<u64>().unwrap_or(0),
        "vendor_filename": c.get_or("vendor_filename", ""),
        "vendor_datetime": c.get_or("vendor_datetime", "0").parse::<u64>().unwrap_or(0),
        "images": { "system": img_bytes("system.img"), "vendor": img_bytes("vendor.img") },
        "headless": c.get_or("headless", "sleep"),
        "immersive": c.get("immersive") == Some("1"),
        "props": props(&c),
        "job": { "running": j.running, "what": j.what, "got": j.got, "total": j.total, "error": j.error, "finished": j.finished },
    })
    .to_string()
}

/// the space a tree takes (its blocks), links not followed
pub fn du(path: &Path) -> u64 {
    let Ok(m) = fs::symlink_metadata(path) else { return 0 };
    let mut n = m.blocks() * 512;
    if m.is_dir() {
        if let Ok(rd) = fs::read_dir(path) {
            for e in rd.flatten() {
                n += du(&e.path());
            }
        }
    }
    n
}

/// Android's data: the last session's (the daemon notes it at each start), and whose it is
fn data_dir(c: &Conf) -> Option<(String, u32)> {
    let d = c.get("data_dir")?.to_string();
    let uid = c.get("data_uid")?.parse().ok()?;
    // only ever a session's ~/.local/share/waydroid/data (lxc.rs checked it was the user's)
    (d.starts_with('/') && d.ends_with("/waydroid/data") && !d.contains("/../")).then_some((d, uid))
}

/// noted when a session starts the container (daemon.rs)
pub fn note_data_dir(dir: &str, uid: u32) {
    let mut c = Conf::load();
    if c.get("data_dir") != Some(dir) || c.get("data_uid") != Some(uid.to_string().as_str()) {
        c.set("data_dir", dir);
        c.set("data_uid", &uid.to_string());
        let _ = c.save();
    }
}

/// `sizes`
pub fn sizes() -> String {
    let c = Conf::load();
    let data = data_dir(&c).map_or(0, |(d, _)| du(Path::new(&d)));
    serde_json::json!({
        "images": du(Path::new(conf::IMAGES)),
        "data": data,
        "overlay": du(Path::new(conf::OVERLAY_RW)),
    })
    .to_string()
}

/// `remove-images`
pub fn remove_images(busy: bool) -> Result<String, String> {
    if busy {
        return Err(BUSY.into());
    }
    if job().running {
        return Err("a download is running: cancel it first".into());
    }
    if let Ok(rd) = fs::read_dir(conf::IMAGES) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if n.ends_with(".img") || n.ends_with(".zip") || n.ends_with(".part") {
                fs::remove_file(e.path()).map_err(|err| format!("{n}: {err}"))?;
            }
        }
    }
    let mut c = Conf::load();
    for k in ["system_datetime", "vendor_datetime"] {
        c.set(k, "0");
    }
    for k in ["system_filename", "vendor_filename", "system_version", "vendor_version"] {
        c.set(k, "");
    }
    c.save().map_err(|e| format!("{}: {e}", conf::CONF))?;
    Ok(String::new())
}

/// `wipe-data`: Android's /data and the overlay over its system and vendor images, as a factory
/// reset; by the data's owner (or root)
pub fn wipe_data(busy: bool, uid: u32) -> Result<String, String> {
    if busy {
        return Err(BUSY.into());
    }
    let c = Conf::load();
    if let Some((d, owner)) = data_dir(&c) {
        if uid != 0 && uid != owner {
            return Err("not your Android".into());
        }
        if Path::new(&d).exists() {
            fs::remove_dir_all(&d).map_err(|e| format!("{d}: {e}"))?;
            // empty again, the user's (the next session binds it as /data)
            fs::create_dir_all(&d).map_err(|e| format!("{d}: {e}"))?;
            let cd = std::ffi::CString::new(d.clone()).map_err(|e| e.to_string())?;
            unsafe { libc::chown(cd.as_ptr(), owner, u32::MAX) };
            let _ = fs::set_permissions(&d, fs::Permissions::from_mode(0o755));
        }
    }
    if Path::new(conf::OVERLAY_RW).exists() {
        fs::remove_dir_all(conf::OVERLAY_RW).map_err(|e| format!("{}: {e}", conf::OVERLAY_RW))?;
    }
    // a reset Android gets a serial number and radio identities of its own at its next start
    // (conf::android_serial, conf::android_ril_ids)
    let mut c = Conf::load();
    let mut dropped = false;
    for k in ["serialno", "ril_imei", "ril_iccid", "ril_msin"] {
        dropped |= c.0.remove(k).is_some();
    }
    if dropped {
        c.save().map_err(|e| format!("{}: {e}", conf::CONF))?;
    }
    Ok(String::new())
}

/// a property name Android takes (and that can't break the settings file)
pub fn valid_prop_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 92 && n.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)) && !n.starts_with('.')
}

/// `prop NAME [VALUE]`
pub fn set_prop(rest: &str) -> Result<String, String> {
    let (name, value) = rest.trim().split_once(' ').map_or((rest.trim(), ""), |(n, v)| (n, v.trim()));
    if !valid_prop_name(name) {
        return Err(format!("{name:?}: letters, digits and ._- only"));
    }
    if value.len() > 91 || value.contains(['\n', '\r']) {
        return Err("the value: one line, up to 91 characters".into());
    }
    let mut c = Conf::load();
    let k = format!("prop.{name}");
    if value.is_empty() {
        c.0.remove(&k);
    } else {
        c.set(&k, value);
    }
    c.save().map_err(|e| format!("{}: {e}", conf::CONF))?;
    Ok(String::new())
}

/// `headless-mode stop-sf|sleep`
pub fn set_headless(mode: &str) -> Result<String, String> {
    let m = mode.trim();
    if !matches!(m, "stop-sf" | "sleep") {
        return Err(format!("{m:?}: stop-sf or sleep"));
    }
    let mut c = Conf::load();
    c.set("headless", m);
    c.save().map_err(|e| format!("{}: {e}", conf::CONF))?;
    Ok(String::new())
}

/// `immersive on|off`
pub fn set_immersive(on: &str) -> Result<String, String> {
    let v = match on.trim() {
        "on" => "1",
        "off" => "0",
        o => return Err(format!("{o:?}: on or off")),
    };
    let mut c = Conf::load();
    c.set("immersive", v);
    c.save().map_err(|e| format!("{}: {e}", conf::CONF))?;
    Ok(String::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prop_names() {
        assert!(valid_prop_name("ro.sf.lcd_density"));
        assert!(valid_prop_name("persist.waydroid.multi_windows"));
        assert!(!valid_prop_name(""));
        assert!(!valid_prop_name("a=b"));
        assert!(!valid_prop_name("a b"));
        assert!(!valid_prop_name(".x"));
        assert!(!valid_prop_name(&"a".repeat(93)));
    }

    #[test]
    fn data_dir_only_a_sessions() {
        let mut c = Conf::default();
        assert_eq!(data_dir(&c), None);
        c.set("data_dir", "/home/pocket/.local/share/waydroid/data");
        c.set("data_uid", "1000");
        assert_eq!(data_dir(&c), Some(("/home/pocket/.local/share/waydroid/data".into(), 1000)));
        c.set("data_dir", "/");
        assert_eq!(data_dir(&c), None);
        c.set("data_dir", "/home/pocket/../../etc/waydroid/data");
        assert_eq!(data_dir(&c), None);
        c.set("data_dir", "relative/waydroid/data");
        assert_eq!(data_dir(&c), None);
    }

    #[test]
    fn refusals() {
        assert!(update("GAPPS", true).unwrap_err().contains("running"));
        assert!(update("OTHER", false).is_err());
        assert!(update("GAPPS 20;x", false).is_err());
        assert_eq!(type_and_version("VANILLA 18.1"), Ok(("VANILLA".into(), Some("18.1".into()))));
        assert_eq!(type_and_version("GAPPS"), Ok(("GAPPS".into(), None)));
        assert!(remove_images(true).is_err());
        assert!(wipe_data(true, 1000).is_err());
        assert!(set_headless("never").is_err());
        assert!(cancel().is_err());
    }

    #[test]
    fn du_counts_blocks() {
        let d = std::env::temp_dir().join(format!("tw-du-{}", std::process::id()));
        fs::create_dir_all(d.join("a")).unwrap();
        fs::write(d.join("a/f"), vec![1u8; 10000]).unwrap();
        std::os::unix::fs::symlink("/usr", d.join("link")).unwrap();
        let n = du(&d);
        assert!(n >= 10000 && n < 1 << 20, "{n}");
        fs::remove_dir_all(&d).unwrap();
    }
}
