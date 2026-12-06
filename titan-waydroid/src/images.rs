//! The Android images: Waydroid's OTA (its helpers/images.py). Each channel answers JSON
//! `{"response": [{"datetime", "filename", "id" (the zip's SHA-256), "url", ...}]}`; a zip newer
//! than the one installed is downloaded, checked against its id, and its image (system.img,
//! vendor.img) unpacked into IMAGES. Each release names its LineageOS version (17.1, 18.1,
//! 20.0); the system and vendor images are taken of the same one, the newest unless one is named.

use std::{
    fs,
    io::{Read, Write},
    path::Path,
};

use sha2::{Digest, Sha256};

use crate::conf::{self, Conf};

#[derive(Debug, Clone, PartialEq)]
pub struct Release {
    pub datetime: u64,
    pub filename: String,
    pub sha256: String,
    pub url: String,
    pub size: u64,
    /// LineageOS's ("20.0"); "" when the channel doesn't say
    pub version: String,
}

/// the releases a channel's JSON lists
pub fn releases(json: &str) -> Result<Vec<Release>, String> {
    let v: serde_json::Value = serde_json::from_str(json).map_err(|e| format!("channel JSON: {e}"))?;
    let list = v["response"].as_array().ok_or("channel JSON: no response list")?;
    list.iter()
        .map(|r| {
            Ok(Release {
                datetime: r["datetime"].as_u64().ok_or("release without datetime")?,
                filename: r["filename"].as_str().ok_or("release without filename")?.to_string(),
                sha256: r["id"].as_str().ok_or("release without id")?.to_lowercase(),
                url: r["url"].as_str().ok_or("release without url")?.to_string(),
                size: r["size"].as_u64().unwrap_or(0),
                version: r["version"].as_str().unwrap_or("").to_string(),
            })
        })
        .collect()
}

pub fn system_ota(system_type: &str) -> String {
    format!("{}/lineage/waydroid_arm64/{system_type}.json", conf::SYSTEM_CHANNEL)
}

pub fn vendor_ota(vendor_type: &str) -> String {
    format!("{}/waydroid_arm64/{vendor_type}.json", conf::VENDOR_CHANNEL)
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new().user_agent("titan-waydroid").timeout_connect(std::time::Duration::from_secs(20)).build()
}

/// how a download reports: `progress(what, got, total)` (total 0: unknown), and `cancelled()`
/// polled between chunks (the Android settings app's Cancel, through the daemon)
pub trait Progress {
    fn progress(&self, what: &str, got: u64, total: u64);
    fn cancelled(&self) -> bool {
        false
    }
    /// bytes between reports
    fn step(&self) -> u64 {
        64 << 20
    }
}

/// `titan-waydroid init` from a terminal: every 64 MB on stderr
struct Stderr;

impl Progress for Stderr {
    fn progress(&self, what: &str, got: u64, total: u64) {
        if total > 0 {
            eprintln!("titan-waydroid: {what}: {} MB of {} MB", got >> 20, total >> 20);
        } else {
            eprintln!("titan-waydroid: {what}: {} MB", got >> 20);
        }
    }
}

/// download into `dest` (via a .part file), checking the SHA-256 as it comes
fn download(url: &str, dest: &Path, sha256: &str, size: u64, what: &str, p: &dyn Progress) -> Result<(), String> {
    let part = dest.with_extension("part");
    let resp = agent().get(url).call().map_err(|e| format!("{url}: {e}"))?;
    let mut body = resp.into_reader();
    let mut out = fs::File::create(&part).map_err(|e| format!("{}: {e}", part.display()))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let (mut got, mut shown) = (0u64, 0u64);
    p.progress(what, 0, size);
    loop {
        if p.cancelled() {
            drop(out);
            let _ = fs::remove_file(&part);
            return Err("cancelled".into());
        }
        let n = body.read(&mut buf).map_err(|e| format!("{url}: {e}"))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        out.write_all(&buf[..n]).map_err(|e| format!("{}: {e}", part.display()))?;
        got += n as u64;
        if got - shown >= p.step() {
            shown = got;
            p.progress(what, got, size);
        }
    }
    p.progress(what, got, size);
    out.sync_all().ok();
    let sum: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if sum != sha256 {
        let _ = fs::remove_file(&part);
        return Err(format!("{url}: SHA-256 {sum}, the channel says {sha256}"));
    }
    fs::rename(&part, dest).map_err(|e| format!("{}: {e}", dest.display()))
}

/// the zip's `*.img` entries unpacked into `dir`
fn unpack(zip_path: &Path, dir: &Path) -> Result<Vec<String>, String> {
    let f = fs::File::open(zip_path).map_err(|e| format!("{}: {e}", zip_path.display()))?;
    let mut z = zip::ZipArchive::new(f).map_err(|e| format!("{}: {e}", zip_path.display()))?;
    let mut got = Vec::new();
    for i in 0..z.len() {
        let mut e = z.by_index(i).map_err(|e| format!("{}: {e}", zip_path.display()))?;
        let Some(name) = e.enclosed_name().and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string())) else {
            continue;
        };
        if !name.ends_with(".img") {
            continue;
        }
        let dest = dir.join(&name);
        let tmp = dir.join(format!("{name}.part"));
        let mut out = fs::File::create(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
        std::io::copy(&mut e, &mut out).map_err(|e| format!("{name}: {e}"))?;
        out.sync_all().ok();
        fs::rename(&tmp, &dest).map_err(|e| format!("{}: {e}", dest.display()))?;
        got.push(name);
    }
    Ok(got)
}

fn fetch(channel: &str) -> Result<Vec<Release>, String> {
    let json = agent().get(channel).call().map_err(|e| format!("{channel}: {e}"))?.into_string().map_err(|e| e.to_string())?;
    releases(&json)
}

/// a version as numbers, to order them ("20.0" > "18.1" > "17.1")
pub fn version_key(v: &str) -> Vec<u32> {
    v.split('.').map(|n| n.parse().unwrap_or(0)).collect()
}

/// the newest release of `version` (any, with None) in a list
fn pick(list: Vec<Release>, version: Option<&str>) -> Option<Release> {
    let v = version.map(str::to_string).or_else(|| list.iter().map(|r| r.version.clone()).max_by_key(|v| version_key(v)))?;
    list.into_iter().filter(|r| r.version == v).max_by_key(|r| r.datetime)
}

/// a channel's newest release of `version` (the newest version, with None) past `installed`
pub fn newest(channel: &str, installed: u64, version: Option<&str>) -> Result<Option<Release>, String> {
    Ok(pick(fetch(channel)?, version).filter(|r| r.datetime > installed))
}

/// the versions a channel has, each with its newest release, newest version first
pub fn versions(channel: &str) -> Result<Vec<Release>, String> {
    Ok(newest_per_version(fetch(channel)?))
}

fn newest_per_version(list: Vec<Release>) -> Vec<Release> {
    let mut vs: Vec<String> = list.iter().map(|r| r.version.clone()).filter(|v| !v.is_empty()).collect();
    vs.sort_by_key(|v| std::cmp::Reverse(version_key(v)));
    vs.dedup();
    vs.iter().filter_map(|v| pick(list.clone(), Some(v))).collect()
}

/// one channel: the newest release of `version` past `installed`, downloaded and unpacked; None
/// when nothing is newer
fn update(channel: &str, installed: u64, version: Option<&str>, what: &str, p: &dyn Progress) -> Result<Option<Release>, String> {
    let Some(r) = newest(channel, installed, version)? else {
        return Ok(None);
    };
    eprintln!("titan-waydroid: {} ({} MB)", r.filename, r.size >> 20);
    let dir = Path::new(conf::IMAGES);
    let zip = dir.join(&r.filename);
    download(&r.url, &zip, &r.sha256, r.size, what, p)?;
    p.progress(&format!("{what}: unpacking"), 0, 0);
    let imgs = unpack(&zip, dir);
    let _ = fs::remove_file(&zip);
    eprintln!("titan-waydroid: unpacked {:?}", imgs?);
    Ok(Some(r))
}

/// the system type a channel URL names (GAPPS, VANILLA), "" for none
pub fn system_type(ota: &str) -> String {
    ota.rsplit('/').next().and_then(|f| f.strip_suffix(".json")).unwrap_or("").to_string()
}

/// `titan-waydroid init [SYSTEM_TYPE]`: GAPPS (Google's services: apps' push) unless VANILLA is
/// named; the images, then the binder protocols for that Android
pub fn init(system_type: &str, version: Option<&str>) -> Result<(), String> {
    init_with(system_type, version, &Stderr)
}

/// a version as the channels write it
pub fn valid_version(v: &str) -> bool {
    !v.is_empty() && v.len() <= 8 && v.chars().all(|c| c.is_ascii_digit() || c == '.')
}

/// `version`: LineageOS's (17.1, 18.1, 20.0); None: the newest there is
pub fn init_with(system_type: &str, version: Option<&str>, p: &dyn Progress) -> Result<(), String> {
    if !matches!(system_type, "GAPPS" | "VANILLA") {
        return Err(format!("{system_type:?}: GAPPS or VANILLA"));
    }
    if let Some(v) = version.filter(|v| !valid_version(v)) {
        return Err(format!("{v:?}: a version such as 20.0"));
    }
    fs::create_dir_all(conf::IMAGES).map_err(|e| format!("{}: {e}", conf::IMAGES))?;
    let mut c = Conf::load();
    let (sys, ven) = (system_ota(system_type), vendor_ota("MAINLINE"));
    // the version: the one named, else the newest (both images the same one)
    let version = match version {
        Some(v) => v.to_string(),
        None => versions(&sys)?.first().map(|r| r.version.clone()).ok_or("the update server lists no Android")?,
    };
    // a different channel or version than before: from scratch
    if c.get("system_ota") != Some(sys.as_str()) || c.get("system_version") != Some(version.as_str()) {
        c.set("system_datetime", "0");
    }
    if c.get("vendor_version") != Some(version.as_str()) {
        c.set("vendor_datetime", "0");
    }
    let sd = c.get_or("system_datetime", "0").parse().unwrap_or(0);
    let vd = c.get_or("vendor_datetime", "0").parse().unwrap_or(0);
    // each channel's settings saved as soon as its image is in, so a failure in the second
    // doesn't make the first come down again
    if let Some(r) = update(&sys, sd, Some(&version), "Android system", p)? {
        c.set("system_datetime", &r.datetime.to_string());
        c.set("system_filename", &r.filename);
        c.set("system_version", &version);
    } else if sd == 0 {
        return Err(format!("no Android {version} on the update server"));
    }
    c.set("system_ota", &sys);
    c.save().map_err(|e| format!("{}: {e}", conf::CONF))?;
    if let Some(r) = update(&ven, vd, Some(&version), "Android vendor", p)? {
        c.set("vendor_datetime", &r.datetime.to_string());
        c.set("vendor_filename", &r.filename);
        c.set("vendor_version", &version);
    } else if vd == 0 {
        return Err(format!("no vendor image for Android {version} on the update server"));
    }
    c.set("vendor_ota", &ven);
    c.save().map_err(|e| format!("{}: {e}", conf::CONF))?;
    for img in ["system.img", "vendor.img"] {
        if !Path::new(conf::IMAGES).join(img).exists() {
            return Err(format!("no {img} in {}", conf::IMAGES));
        }
    }
    eprintln!("titan-waydroid: images ready in {}", conf::IMAGES);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_channel() {
        let j = r#"{"response":[{"datetime":1700000000,"filename":"lineage-20.0-20231111-VANILLA-waydroid_arm64-system.zip","id":"ABCDEF","romtype":"VANILLA","size":812345678,"url":"https://example.invalid/x.zip","version":"20.0"}]}"#;
        let r = releases(j).unwrap();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].datetime, 1700000000);
        assert_eq!(r[0].sha256, "abcdef");
        assert_eq!(r[0].size, 812345678);
        assert!(releases(r#"{"nope":1}"#).is_err());
        assert!(releases(r#"{"response":[{"filename":"x"}]}"#).is_err());
    }

    #[test]
    fn versions_picked() {
        let r = |v: &str, d: u64| Release { datetime: d, filename: format!("lineage-{v}-{d}"), sha256: String::new(), url: String::new(), size: 1, version: v.into() };
        let list = vec![r("18.1", 5), r("20.0", 3), r("20.0", 9), r("17.1", 7), r("18.1", 6)];
        assert_eq!(pick(list.clone(), None).unwrap().datetime, 9);
        assert_eq!(pick(list.clone(), Some("18.1")).unwrap().datetime, 6);
        assert_eq!(pick(list.clone(), Some("21.0")), None);
        let per: Vec<(String, u64)> = newest_per_version(list).into_iter().map(|r| (r.version, r.datetime)).collect();
        assert_eq!(per, vec![("20.0".into(), 9), ("18.1".into(), 6), ("17.1".into(), 7)]);
        assert!(version_key("20.0") > version_key("18.1"));
        assert!(valid_version("18.1") && !valid_version("") && !valid_version("x"));
    }

    #[test]
    fn channel_urls() {
        assert_eq!(system_ota("GAPPS"), "https://ota.waydro.id/system/lineage/waydroid_arm64/GAPPS.json");
        assert_eq!(vendor_ota("MAINLINE"), "https://ota.waydro.id/vendor/waydroid_arm64/MAINLINE.json");
        assert_eq!(system_type(&system_ota("VANILLA")), "VANILLA");
        assert_eq!(system_type(""), "");
        assert!(init_with("OTHER", None, &Stderr).is_err());
        assert!(init_with("GAPPS", Some("20;rm"), &Stderr).is_err());
    }

    #[test]
    fn unpacks_only_images() {
        let dir = std::env::temp_dir().join(format!("tw-unpack-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let zp = dir.join("t.zip");
        {
            let mut w = zip::ZipWriter::new(fs::File::create(&zp).unwrap());
            let o = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
            w.start_file("system.img", o).unwrap();
            w.write_all(&[7u8; 5000]).unwrap();
            w.start_file("../evil.img", o).unwrap();
            w.write_all(b"x").unwrap();
            w.start_file("readme.txt", o).unwrap();
            w.write_all(b"hi").unwrap();
            w.finish().unwrap();
        }
        let got = unpack(&zp, &dir).unwrap();
        assert_eq!(got, vec!["system.img".to_string()]);
        assert_eq!(fs::read(dir.join("system.img")).unwrap(), vec![7u8; 5000]);
        assert!(!dir.join("readme.txt").exists());
        fs::remove_dir_all(&dir).unwrap();
    }
}
