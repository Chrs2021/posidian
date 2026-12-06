//! titan-setup's logic, without GTK (private/titan-setup.md): whether the first-boot setup is
//! wanted, its done marker, the time zone guess from the network's or the SIM's country code,
//! and the checks on SSH keys that the root helper (titan-setup-ssh) makes.
//!
//! Every path is under a root directory, `/` on the phone; the tests use a temporary one.

use std::path::{Path, PathBuf};

/// written when the setup is finished or skipped (the session's user writes it: tmpfiles makes
/// the directory the titan group's, titan-session.conf)
pub const DONE: &str = "var/lib/titan-setup/done";
/// titan-migrate's marker: the phone came over from the classic root, with its state
pub const MIGRATED: &str = "var/lib/titan-migrated";
/// root's own marker that the developer step was taken (titan-setup-ssh): in /var/lib, which
/// only root may write, so the session's user can't open the step again
pub const SSH_CLOSED: &str = "var/lib/titan-setup-ssh";
pub const ROOT_KEYS: &str = "root/.ssh/authorized_keys";
pub const WPA_CONF: &str = "etc/wpa_supplicant/wpa_supplicant-wlan0.conf";
pub const ZONE_TAB: &str = "usr/share/zoneinfo/zone.tab";
pub const ISO3166_TAB: &str = "usr/share/zoneinfo/iso3166.tab";
pub const PROVIDERS: &str = "usr/share/mobile-broadband-provider-info/serviceproviders.xml";
/// titan-cellloc's cell report (no positions): the serving cell's country code
pub const CELLS: &str = "run/titan-cells.json";
/// titan-cellloc's estimate (only with its tower database, or BeaconDB when that's on)
pub const CELL_FIX: &str = "run/titan-cellloc.json";

pub fn at(root: &Path, rel: &str) -> PathBuf {
    root.join(rel)
}

/// Why the setup isn't wanted on this phone, or None on a fresh one. Run as the session's user,
/// so only what it may read counts (root's SSH keys and the Wi-Fi networks are root's: the
/// user's copy of the keys and a readable networks file stand in).
pub fn not_wanted(root: &Path, home: &Path) -> Option<String> {
    if at(root, DONE).exists() {
        return Some("already done".into());
    }
    if at(root, MIGRATED).exists() {
        return Some("migrated from the classic root".into());
    }
    let state = existing_state(root, home);
    (!state.is_empty()).then(|| format!("the phone has state: {}", state.join(", ")))
}

/// What a fresh phone wouldn't have: a screen lock, accounts, SSH keys, saved Wi-Fi networks
pub fn existing_state(root: &Path, home: &Path) -> Vec<&'static str> {
    let mut found = Vec::new();
    let auth_kind = Path::new(titan_auth::KIND).strip_prefix("/").unwrap_or(Path::new(titan_auth::KIND));
    if titan_auth::kind_at(&root.join(auth_kind)).is_some() {
        found.push("a screen lock");
    }
    // any account at all, even one this build's titan_account can't read whole
    let accounts = std::fs::read(titan_account::account::Accounts::path(&accounts_dir(home)))
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .and_then(|v| v.get("accounts").and_then(|a| a.as_array()).map(Vec::len))
        .unwrap_or(0);
    if accounts > 0 {
        found.push("accounts");
    }
    if [at(root, ROOT_KEYS), home.join(".ssh/authorized_keys")].iter().any(|p| count_keys(&std::fs::read_to_string(p).unwrap_or_default()) > 0) {
        found.push("SSH keys");
    }
    if std::fs::read_to_string(at(root, WPA_CONF)).is_ok_and(|t| t.lines().any(|l| l.trim_start().starts_with("network={"))) {
        found.push("Wi-Fi networks");
    }
    found
}

/// the Accounts app's directory for a home (titan_account's, TITAN_ACCOUNTS_DIR wins)
pub fn accounts_dir(home: &Path) -> PathBuf {
    match std::env::var_os("TITAN_ACCOUNTS_DIR") {
        Some(d) => PathBuf::from(d),
        None => home.join(".config/titan-accounts"),
    }
}

/// the done marker: when, and what was set (no secrets: names of steps and their outcome)
pub fn mark_done(root: &Path, summary: &[(String, String)]) -> std::io::Result<()> {
    let p = at(root, DONE);
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d)?;
    }
    let mut text = format!("done {}\n", now_secs());
    for (k, v) in summary {
        text += &format!("{k}: {}\n", v.replace('\n', " "));
    }
    let tmp = p.with_extension("new");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, &p)
}

pub fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

// ---- the time zone guess ----

/// The country of a mobile country code, from mobile-broadband-provider-info's database: the
/// country that lists the most networks with it (310 is the US's, though a few of its networks
/// are filed under its territories). ISO 3166 code, upper case.
pub fn mcc_country(providers_xml: &str, mcc: u16) -> Option<String> {
    let want = format!("mcc=\"{mcc:03}\"");
    let mut counts: Vec<(String, usize)> = Vec::new();
    let mut country = String::new();
    for part in providers_xml.split('<') {
        if let Some(rest) = part.strip_prefix("country ") {
            country = attr(rest, "code").unwrap_or_default().to_uppercase();
        } else if part.starts_with("network-id ") && part.contains(&want) && !country.is_empty() {
            match counts.iter_mut().find(|(c, _)| *c == country) {
                Some((_, n)) => *n += 1,
                None => counts.push((country.clone(), 1)),
            }
        }
    }
    counts.into_iter().max_by_key(|(_, n)| *n).map(|(c, _)| c)
}

fn attr(tag: &str, name: &str) -> Option<String> {
    let at = tag.find(&format!("{name}=\""))? + name.len() + 2;
    let end = tag[at..].find('"')?;
    Some(tag[at..at + end].to_string())
}

/// a country's name from tzdata's iso3166.tab
pub fn country_name(iso3166_tab: &str, cc: &str) -> Option<String> {
    iso3166_tab.lines().filter(|l| !l.starts_with('#')).find_map(|l| {
        let (c, name) = l.split_once('\t')?;
        (c == cc).then(|| name.trim().to_string())
    })
}

/// A country's zones from tzdata's zone.tab, in its order (the most populous region first),
/// with each zone's principal place (latitude, longitude in degrees)
pub fn country_zones(zone_tab: &str, cc: &str) -> Vec<(String, Option<(f64, f64)>)> {
    zone_tab
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            (f.len() >= 3 && f[0] == cc).then(|| (f[2].to_string(), iso6709(f[1])))
        })
        .collect()
}

/// "+4043-07400" or "+404251-0740023": ISO 6709 degrees and minutes (and seconds)
pub fn iso6709(s: &str) -> Option<(f64, f64)> {
    let split = s[1..].find(['+', '-'])? + 1;
    let part = |p: &str, deg_digits: usize| -> Option<f64> {
        let sign = if p.starts_with('-') { -1.0 } else { 1.0 };
        let d = &p[1..];
        let deg: f64 = d.get(..deg_digits)?.parse().ok()?;
        let min: f64 = d.get(deg_digits..deg_digits + 2)?.parse().ok()?;
        let sec: f64 = d.get(deg_digits + 2..deg_digits + 4).and_then(|x| x.parse().ok()).unwrap_or(0.0);
        Some(sign * (deg + min / 60.0 + sec / 3600.0))
    };
    Some((part(&s[..split], 2)?, part(&s[split..], 3)?))
}

/// great-circle distance in km
pub fn distance_km(a: (f64, f64), b: (f64, f64)) -> f64 {
    let (la1, lo1, la2, lo2) = (a.0.to_radians(), a.1.to_radians(), b.0.to_radians(), b.1.to_radians());
    let h = ((la2 - la1) / 2.0).sin().powi(2) + la1.cos() * la2.cos() * ((lo2 - lo1) / 2.0).sin().powi(2);
    2.0 * 6371.0 * h.sqrt().asin()
}

/// the serving cell's country code from titan-cellloc's report (any cell's, if none is marked)
pub fn serving_mcc(cells_json: &str) -> Option<u16> {
    let v: serde_json::Value = serde_json::from_str(cells_json).ok()?;
    let cells = v.get("cells")?.as_array()?;
    let mcc = |c: &serde_json::Value| c.get("mcc").and_then(|m| m.as_u64()).filter(|m| (1..1000).contains(m)).map(|m| m as u16);
    cells.iter().find(|c| c.get("serving").and_then(|s| s.as_bool()) == Some(true)).and_then(mcc).or_else(|| cells.iter().find_map(mcc))
}

/// the SIM's home network's country code, from a titan-ims status event's "mccmnc"
pub fn sim_mcc(status_json: &str) -> Option<u16> {
    let v: serde_json::Value = serde_json::from_str(status_json).ok()?;
    let code = v.get("mccmnc")?.as_str()?;
    code.get(..3)?.parse().ok().filter(|m| (1..1000).contains(m))
}

/// a position from titan-cellloc's estimate (never shown or logged: it only orders the zones)
pub fn cell_fix(json: &str) -> Option<(f64, f64)> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    Some((v.get("lat")?.as_f64()?, v.get("lon")?.as_f64()?))
}

#[derive(Debug, Clone, PartialEq)]
pub struct Guess {
    /// "the network" (where the phone is) or "the SIM" (its home network)
    pub source: &'static str,
    pub country: String,
    pub name: String,
    /// the likeliest first
    pub zones: Vec<String>,
}

/// The guess: the country from the serving cell (else the SIM), its zones, nearest the cell
/// estimate first when there is one
pub fn guess(root: &Path, sim_status: Option<&str>) -> Option<Guess> {
    let read = |rel: &str| std::fs::read_to_string(at(root, rel)).ok();
    let (source, mcc) = match read(CELLS).as_deref().and_then(serving_mcc) {
        Some(m) => ("the network", m),
        None => ("the SIM", sim_status.and_then(sim_mcc)?),
    };
    let cc = mcc_country(&read(PROVIDERS)?, mcc)?;
    let mut zones = country_zones(&read(ZONE_TAB)?, &cc);
    if zones.is_empty() {
        return None;
    }
    if let Some(pos) = read(CELL_FIX).as_deref().and_then(cell_fix) {
        zones.sort_by(|a, b| {
            let d = |z: &(String, Option<(f64, f64)>)| z.1.map_or(f64::MAX, |p| distance_km(p, pos));
            d(a).total_cmp(&d(b))
        });
    }
    let name = read(ISO3166_TAB).and_then(|t| country_name(&t, &cc)).unwrap_or_else(|| cc.clone());
    Some(Guess { source, country: cc, name, zones: zones.into_iter().map(|z| z.0).collect() })
}

/// One zone for each different clock: zones whose offsets (as `offsets` gives them, say in
/// January and July) match a zone before them are left out, so a country's list is its time
/// zones (New York, Chicago, Denver, Phoenix...) rather than zone.tab's regions of one of them
/// (New York, Detroit, Louisville...)
pub fn distinct_clocks<K: PartialEq>(zones: &[String], offsets: impl Fn(&str) -> K) -> Vec<String> {
    let mut seen: Vec<K> = Vec::new();
    let mut out = Vec::new();
    for z in zones {
        let k = offsets(z);
        if !seen.contains(&k) {
            seen.push(k);
            out.push(z.clone());
        }
    }
    out
}

/// the zone /etc/localtime points at (as titan-timezone reads it)
pub fn current_zone(root: &Path) -> String {
    match std::fs::read_link(at(root, "etc/localtime")) {
        Ok(t) => {
            let t = t.to_string_lossy().into_owned();
            t.split_once("zoneinfo/").map_or(t.clone(), |(_, z)| z.to_string())
        }
        Err(_) => "Etc/UTC".into(),
    }
}

// ---- SSH keys ----

/// the key types sshd takes in authorized_keys (OpenSSH 9)
pub const KEY_TYPES: [&str; 8] = [
    "ssh-ed25519",
    "ssh-rsa",
    "ecdsa-sha2-nistp256",
    "ecdsa-sha2-nistp384",
    "ecdsa-sha2-nistp521",
    "sk-ssh-ed25519@openssh.com",
    "sk-ecdsa-sha2-nistp256@openssh.com",
    "ssh-dss",
];

/// The public keys in some text (pasted, a GitHub .keys answer, a .pub file): each line that is
/// `TYPE BASE64 [COMMENT]` with a known type and a body that decodes to that same type. Lines
/// with options (`command=...`) or anything else are left out; a key given twice counts once.
pub fn parse_keys(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let mut f = line.split_whitespace();
        let (Some(kind), Some(body)) = (f.next(), f.next()) else { continue };
        if !KEY_TYPES.contains(&kind) || body.len() > 16384 {
            continue;
        }
        // the blob starts with its own type as an SSH string
        let Some(blob) = b64(body) else { continue };
        if blob.len() < 4 + kind.len() {
            continue;
        }
        let n = u32::from_be_bytes([blob[0], blob[1], blob[2], blob[3]]) as usize;
        if n != kind.len() || &blob[4..4 + n] != kind.as_bytes() {
            continue;
        }
        let comment: Vec<&str> = f.collect();
        let comment = comment.join(" ").chars().filter(|c| !c.is_control()).collect::<String>();
        let key = if comment.is_empty() { format!("{kind} {body}") } else { format!("{kind} {body} {comment}") };
        if !out.iter().any(|k| k.split_whitespace().nth(1) == Some(body)) {
            out.push(key);
        }
    }
    out
}

pub fn count_keys(text: &str) -> usize {
    parse_keys(text).len()
}

fn b64(s: &str) -> Option<Vec<u8>> {
    let val = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    };
    let s = s.trim_end_matches('=').as_bytes();
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    for chunk in s.chunks(4) {
        let mut acc = 0u32;
        for (i, &c) in chunk.iter().enumerate() {
            acc |= val(c)? << (18 - 6 * i);
        }
        let n = match chunk.len() {
            4 => 3,
            3 => 2,
            2 => 1,
            _ => return None,
        };
        out.extend_from_slice(&acc.to_be_bytes()[1..1 + n]);
    }
    Some(out)
}

/// a key as the page lists it: its type and comment, the body shortened
pub fn key_label(key: &str) -> String {
    let f: Vec<&str> = key.split_whitespace().collect();
    let kind = f.first().map(|k| k.trim_start_matches("ssh-").trim_end_matches("@openssh.com")).unwrap_or("");
    let body = f.get(1).copied().unwrap_or("");
    let tail = &body[body.len().saturating_sub(8)..];
    match f.get(2..).map(|c| c.join(" ")).filter(|c| !c.is_empty()) {
        Some(c) => format!("{kind} …{tail} {c}"),
        None => format!("{kind} …{tail}"),
    }
}

/// a GitHub user name as GitHub allows it (letters, digits, single hyphens, up to 39)
pub fn valid_github_user(u: &str) -> bool {
    !u.is_empty()
        && u.len() <= 39
        && u.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && !u.starts_with('-')
        && !u.ends_with('-')
        && !u.contains("--")
}

#[cfg(test)]
mod tests {
    use super::*;

    // a made-up key: the right shape (its type, then 32 bytes), not anyone's
    const KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8g test@example";

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("titan-setup-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn wanted_on_a_fresh_phone_only() {
        let r = tmp("fresh");
        let home = r.join("home/pocket");
        std::fs::create_dir_all(&home).unwrap();
        unsafe { std::env::remove_var("TITAN_ACCOUNTS_DIR") };
        assert_eq!(not_wanted(&r, &home), None);
        // a networks file with no network is still fresh
        std::fs::create_dir_all(r.join("etc/wpa_supplicant")).unwrap();
        std::fs::write(at(&r, WPA_CONF), "ctrl_interface=/run/wpa_supplicant\nupdate_config=1\n").unwrap();
        assert_eq!(not_wanted(&r, &home), None);
        std::fs::write(at(&r, WPA_CONF), "update_config=1\nnetwork={\n ssid=\"x\"\n}\n").unwrap();
        assert!(not_wanted(&r, &home).unwrap().contains("Wi-Fi networks"));
        std::fs::remove_file(at(&r, WPA_CONF)).unwrap();
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        std::fs::write(home.join(".ssh/authorized_keys"), format!("{KEY}\n")).unwrap();
        assert!(not_wanted(&r, &home).unwrap().contains("SSH keys"));
        std::fs::remove_file(home.join(".ssh/authorized_keys")).unwrap();
        let acc = home.join(".config/titan-accounts");
        std::fs::create_dir_all(&acc).unwrap();
        std::fs::write(acc.join("accounts.json"), r#"{"accounts": []}"#).unwrap();
        assert_eq!(not_wanted(&r, &home), None);
        std::fs::write(acc.join("accounts.json"), r#"{"accounts": [{"id": "x", "unknown": 1}]}"#).unwrap();
        assert!(not_wanted(&r, &home).unwrap().contains("accounts"));
        std::fs::remove_file(acc.join("accounts.json")).unwrap();
        std::fs::create_dir_all(r.join("var/lib/titan-auth")).unwrap();
        std::fs::write(r.join("var/lib/titan-auth/kind"), "pin\n").unwrap();
        assert!(not_wanted(&r, &home).unwrap().contains("screen lock"));
        std::fs::remove_file(r.join("var/lib/titan-auth/kind")).unwrap();
        std::fs::create_dir_all(r.join("var/lib")).unwrap();
        std::fs::write(at(&r, MIGRATED), "x").unwrap();
        assert_eq!(not_wanted(&r, &home).as_deref(), Some("migrated from the classic root"));
        std::fs::remove_file(at(&r, MIGRATED)).unwrap();
        mark_done(&r, &[("Wi-Fi".into(), "skipped".into())]).unwrap();
        assert_eq!(not_wanted(&r, &home).as_deref(), Some("already done"));
        assert!(std::fs::read_to_string(at(&r, DONE)).unwrap().contains("Wi-Fi: skipped"));
        let _ = std::fs::remove_dir_all(&r);
    }

    const XML: &str = r#"<serviceproviders>
<country code="us"><provider><name>A</name><gsm><network-id mcc="310" mnc="260"/><network-id mcc="311" mnc="480"/></gsm></provider>
<provider><name>B</name><gsm><network-id mcc="310" mnc="410"/></gsm></provider></country>
<country code="gu"><provider><name>C</name><gsm><network-id mcc="310" mnc="032"/></gsm></provider></country>
<country code="de"><provider><name>D</name><gsm><network-id mcc="262" mnc="01"/></gsm></provider></country>
</serviceproviders>"#;
    const ZONES: &str = "# comment\nDE\t+5230+01322\tEurope/Berlin\tmost of Germany\nDE\t+4742+00841\tEurope/Busingen\tBusingen\n\
US\t+404251-0740023\tAmerica/New_York\tEastern (most areas)\nUS\t+415100-0873900\tAmerica/Chicago\tCentral (most areas)\n\
US\t+340308-1181434\tAmerica/Los_Angeles\tPacific\n";

    #[test]
    fn countries_and_zones() {
        assert_eq!(mcc_country(XML, 310).as_deref(), Some("US"));
        assert_eq!(mcc_country(XML, 262).as_deref(), Some("DE"));
        assert_eq!(mcc_country(XML, 999), None);
        assert_eq!(country_name("#x\nDE\tGermany\nUS\tUnited States\n", "US").as_deref(), Some("United States"));
        let z = country_zones(ZONES, "US");
        assert_eq!(z.iter().map(|z| z.0.as_str()).collect::<Vec<_>>(), ["America/New_York", "America/Chicago", "America/Los_Angeles"]);
        let ny = z[0].1.unwrap();
        assert!((ny.0 - 40.7142).abs() < 0.01 && (ny.1 + 74.0064).abs() < 0.01);
        let b = iso6709("+5230+01322").unwrap();
        assert!((b.0 - 52.5).abs() < 1e-9 && (b.1 - 13.3667).abs() < 1e-3);
        // New York to Los Angeles, about 3940 km
        assert!((distance_km(ny, z[2].1.unwrap()) - 3940.0).abs() < 40.0);
        assert_eq!(serving_mcc(r#"{"time":1,"cells":[{"serving":false,"mcc":262},{"serving":true,"mcc":310}]}"#), Some(310));
        assert_eq!(serving_mcc(r#"{"cells":[{"serving":true},{"mcc":262}]}"#), Some(262));
        assert_eq!(serving_mcc(r#"{"cells":[]}"#), None);
        assert_eq!(sim_mcc(r#"{"ev":"status","mccmnc":"26201"}"#), Some(262));
        assert_eq!(sim_mcc(r#"{"ev":"status","mccmnc":""}"#), None);
    }

    #[test]
    fn guess_orders_by_the_cell_estimate() {
        let r = tmp("guess");
        for (rel, text) in [(PROVIDERS, XML), (ZONE_TAB, ZONES), (ISO3166_TAB, "US\tUnited States\nDE\tGermany\n")] {
            std::fs::create_dir_all(at(&r, rel).parent().unwrap()).unwrap();
            std::fs::write(at(&r, rel), text).unwrap();
        }
        // no network, no SIM: no guess
        assert_eq!(guess(&r, None), None);
        // the SIM's country
        let g = guess(&r, Some(r#"{"mccmnc":"262010"}"#)).unwrap();
        assert_eq!((g.source, g.country.as_str(), g.name.as_str(), g.zones[0].as_str()), ("the SIM", "DE", "Germany", "Europe/Berlin"));
        // the network wins over the SIM; an estimate near Chicago puts Chicago first
        std::fs::create_dir_all(r.join("run")).unwrap();
        std::fs::write(at(&r, CELLS), r#"{"cells":[{"serving":true,"mcc":311}]}"#).unwrap();
        let g = guess(&r, Some(r#"{"mccmnc":"262010"}"#)).unwrap();
        assert_eq!((g.source, g.zones[0].as_str()), ("the network", "America/New_York"));
        std::fs::write(at(&r, CELL_FIX), r#"{"lat":41.5,"lon":-88.0,"accuracy":3000}"#).unwrap();
        let g = guess(&r, None).unwrap();
        assert_eq!(g.zones, ["America/Chicago", "America/New_York", "America/Los_Angeles"]);
        let _ = std::fs::remove_dir_all(&r);
    }

    #[test]
    fn one_zone_per_clock() {
        let zones: Vec<String> = ["America/New_York", "America/Detroit", "America/Chicago", "America/Denver", "America/Phoenix"]
            .iter()
            .map(|z| z.to_string())
            .collect();
        let off = |z: &str| match z {
            "America/New_York" | "America/Detroit" => (-300, -240),
            "America/Chicago" => (-360, -300),
            "America/Denver" => (-420, -360),
            _ => (-420, -420),
        };
        assert_eq!(distinct_clocks(&zones, off), ["America/New_York", "America/Chicago", "America/Denver", "America/Phoenix"]);
    }

    #[test]
    fn keys() {
        assert_eq!(parse_keys(KEY), [KEY]);
        // twice, a comment line, options, a bad body, a type that doesn't match its body
        let text = format!("# mine\n{KEY}\n{KEY} again\ncommand=\"x\" {KEY}\nssh-ed25519 AAAA!!!!\nssh-rsa {}\n\n", KEY.split(' ').nth(1).unwrap());
        assert_eq!(parse_keys(&text), [KEY]);
        assert_eq!(count_keys("no keys here"), 0);
        assert_eq!(key_label(KEY), "ed25519 …GxwdHh8g test@example");
        assert!(valid_github_user("octo-cat") && !valid_github_user("-x") && !valid_github_user("a--b") && !valid_github_user("a/b"));
        assert!(!valid_github_user("") && !valid_github_user(&"a".repeat(40)));
    }
}
