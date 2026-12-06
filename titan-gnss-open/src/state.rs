//! The daemon's files: STATE (/var/lib/titan-gnss-open) and /run, the orbit
//! download with its server failover and file check, and the status file
//! for titan-location-gui (never a position).

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::rc::Rc;

use crate::eph::{self, Eph, Key, Table};
use crate::json::{self, Val};
use crate::navsub;
use crate::util::{self, fmt_e, Utc};
use crate::say;

pub const STATUS: &str = "/run/titan-gnss-open.status";
pub const CLOSED: &str = "/run/titan-gnss-open.closed";
pub const EPH_REFRESH: f64 = 3600.0; // s: fetch the ephemeris again after this
pub const EPH_MAX_AGE: f64 = 4.0 * 3600.0; // s: older than this, don't use it in a fix
pub const SEARCH_MAX_AGE: f64 = 48.0 * 3600.0; // s: older than this, don't even aim the search with it
pub const ALMANAC_MAX_AGE: f64 = 28.0 * 86400.0; // s: an almanac this far from its t_oa no longer aims
// BKG's three served when these were added (2026-11-04); IGN is another
// organisation. A login page answers 200: fetch_orbits checks the file.
pub const BRDC_URLS: [&str; 4] = [
    "https://igs.bkg.bund.de/root_ftp/IGS/BRDC/{y}/{doy}/BRDC00WRD_S_{y}{doy}0000_01D_MN.rnx.gz",
    "https://igs.bkg.bund.de/root_ftp/IGS/BRDC/{y}/{doy}/BRDC00WRD_R_{y}{doy}0000_01D_MN.rnx.gz",
    "https://igs.bkg.bund.de/root_ftp/MGEX/BRDC/{y}/{doy}/BRDC00WRD_S_{y}{doy}0000_01D_MN.rnx.gz",
    "https://igs.ign.fr/pub/igs/data/{y}/{doy}/BRDC00WRD_S_{y}{doy}0000_01D_MN.rnx.gz",
];
pub const FETCH_TIMEOUT: u32 = 20; // s for each server
pub const FETCH_BACK: f64 = 3.0 * 3600.0; // s: just after midnight UTC, yesterday's file
pub const MIN_ORBITS: usize = 20; // GPS satellites a valid file has at least

pub struct State {
    pub dir: String,
}

/// write a file through path.new, so a reader never sees half of it
pub fn write_atomic(path: &str, data: &[u8]) -> std::io::Result<()> {
    let tmp = format!("{path}.new");
    std::fs::write(&tmp, data)?;
    std::fs::rename(&tmp, path)
}

/// for titan-location-gui: {"state": ..., "at": ..., then the fields given
/// (already JSON)}. No position, ever.
pub fn status(state: &str, kw: &[(&str, String)]) {
    let mut s = format!("{{\"state\": {}, \"at\": {}", json::string(state), util::now() as i64);
    for (k, v) in kw {
        s += &format!(", {}: {}", json::string(k), v);
    }
    s += "}";
    let _ = write_atomic(STATUS, s.as_bytes());
}

pub fn mtime(path: &str) -> Option<f64> {
    let m = std::fs::metadata(path).ok()?.modified().ok()?;
    Some(m.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs_f64())
}

/// gzip -dc of data, or None
fn gunzip(data: &[u8]) -> Option<Vec<u8>> {
    let mut child =
        Command::new("gzip").arg("-dc").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let mut stdin = child.stdin.take()?;
    let data = data.to_vec();
    let w = std::thread::spawn(move || {
        let _ = stdin.write_all(&data);
    });
    let mut out = Vec::new();
    child.stdout.take()?.read_to_end(&mut out).ok()?;
    let _ = w.join();
    child.wait().ok()?.success().then_some(out)
}

fn split_header(raw: &[u8]) -> Option<(&[u8], &[u8])> {
    let k = b"END OF HEADER";
    let i = raw.windows(k.len()).position(|w| w == k)?;
    Some((&raw[..i], &raw[i + k.len()..]))
}

/// the decompressed file if data is one, with at least `least` GPS
/// satellites: servers answer 200 with login pages too
pub fn valid_orbits(data: &[u8], least: usize) -> Option<Vec<u8>> {
    if data.len() < 2 || data[..2] != [0x1f, 0x8b] {
        return None;
    }
    let raw = gunzip(data)?;
    let (_, rest) = split_header(&raw)?;
    // a RINEX 3 navigation record starts in column 1 with its satellite
    let mut sats = std::collections::HashSet::new();
    for line in rest.split(|&c| c == b'\n') {
        if line.len() >= 3 && line[0] == b'G' && line[1].is_ascii_digit() && line[2].is_ascii_digit() {
            sats.insert([line[1], line[2]]);
        }
    }
    (sats.len() >= least).then_some(raw)
}

fn curl(url: &str) -> Result<Vec<u8>, String> {
    let out = Command::new("curl")
        .args(["-sS", "-L", "--fail", "--max-time", &FETCH_TIMEOUT.to_string(), "-A", "titan-gnss-open", "-o", "-", url])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|_| "no curl".to_string())?;
    match out.status.code() {
        Some(0) => Ok(out.stdout),
        Some(6) | Some(7) => Err("URLError".into()),
        Some(22) => Err("HTTPError".into()),
        Some(28) => Err("timeout".into()),
        Some(c) => Err(format!("curl {c}")),
        None => Err("curl killed".into()),
    }
}

/// that UTC day's file from the first server with a valid one
fn fetch_day(day: &Utc, least: usize) -> Option<Vec<u8>> {
    for url in BRDC_URLS {
        let url = url.replace("{y}", &day.year.to_string()).replace("{doy}", &format!("{:03}", day.yday()));
        let host = url.split('/').nth(2).unwrap_or("?").to_string();
        match curl(&url) {
            Err(e) => say(&format!("ephemeris: {host}: {e}")),
            Ok(data) => match valid_orbits(&data, least) {
                None => say(&format!("ephemeris: {host}: not a valid file")),
                Some(raw) => {
                    say(&format!("ephemeris fetched from {host}"));
                    return Some(raw);
                }
            },
        }
    }
    None
}

/// the orbit file into path; true if a server had it. For FETCH_BACK after
/// midnight UTC that is yesterday's file with what today's has so far
/// added: today's alone has too few GPS satellites then, and yesterday's
/// alone ends at midnight, which loses GLONASS from 01:00 UTC.
pub fn fetch_orbits(path: &str) -> bool {
    let now = util::now();
    let today = Utc::from_unix(now);
    let day = Utc::from_unix(now - FETCH_BACK);
    let Some(mut raw) = fetch_day(&day, MIN_ORBITS) else { return false };
    if (day.year, day.month, day.day) != (today.year, today.month, today.day) {
        if let Some(more) = fetch_day(&today, 1) {
            while raw.last() == Some(&b'\n') {
                raw.pop();
            }
            raw.push(b'\n');
            if let Some((_, rest)) = split_header(&more) {
                if let Some(i) = rest.iter().position(|&c| c == b'\n') {
                    raw.extend_from_slice(&rest[i + 1..]);
                }
            }
        }
    }
    write_atomic(path, &raw).is_ok()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Tier {
    /// for fixes
    Fresh,
    /// only to aim the receiver: an orbit file up to SEARCH_MAX_AGE old
    Search,
    /// only to aim the receiver: the almanac the chip sent (STATE/almanac.rnx)
    Almanac,
}

impl Tier {
    pub fn name(self) -> &'static str {
        match self {
            Tier::Fresh => "fresh",
            Tier::Search => "search",
            Tier::Almanac => "almanac",
        }
    }

    /// these orbits only aim the receiver: fixes use what the chip decodes
    pub fn aim_only(self) -> bool {
        self != Tier::Fresh
    }
}

impl State {
    pub fn path(&self, name: &str) -> String {
        format!("{}/{}", self.dir, name)
    }

    /// (GPS ephemeris, which tier it is), fetched again when it's old; None
    /// if nothing is usable
    pub fn ephemeris(&self) -> Option<(Table, Tier)> {
        let path = self.path("brdc.rnx");
        let mut age = mtime(&path).map(|m| util::now() - m);
        if age.map_or(true, |a| a > EPH_REFRESH) && fetch_orbits(&path) {
            age = Some(0.0);
        }
        let mut eph = if age.is_some_and(|a| a <= EPH_MAX_AGE) {
            eph::load(&path, true).unwrap_or_else(|_| {
                say("ephemeris: the file could not be read");
                Table::new()
            })
        } else {
            Table::new()
        };
        // GPS ephemeris the chip itself sent in earlier sessions: the newest
        // issues, and all there is while offline
        let now = util::gps_seconds(util::now());
        for (key, l) in self.chip_ephemeris() {
            for e in l {
                if (now - e.t_toe).abs() < EPH_MAX_AGE {
                    eph::add_issue(&mut eph, key, &e);
                }
            }
        }
        if !eph.is_empty() {
            return Some((eph, Tier::Fresh));
        }
        // (the almanac goes in too: own02 aims with an ephemeris only within
        // 4 h of its reference time, and a file this old may have none)
        if age.is_some_and(|a| a <= SEARCH_MAX_AGE) {
            if let Ok(mut t) = eph::load(&path, true) {
                for (key, l) in self.almanac() {
                    for e in l {
                        eph::add_issue(&mut t, key, &e);
                    }
                }
                return Some((t, Tier::Search));
            }
        }
        // offline for longer, or never online: the almanac the chip sent
        let alm = self.almanac();
        if !alm.is_empty() {
            return Some((alm, Tier::Almanac));
        }
        None
    }

    /// the GPS almanac the chip sent (one entry per satellite, the newest),
    /// healthy entries within ALMANAC_MAX_AGE of their reference time
    pub fn almanac(&self) -> Table {
        let now = util::gps_seconds(util::now());
        let mut t = eph::load(&self.path("almanac.rnx"), true).unwrap_or_default();
        t.retain(|_, l| {
            l.retain(|e| (now - e.t_toe).abs() < ALMANAC_MAX_AGE);
            !l.is_empty()
        });
        t
    }

    /// keep the newest almanac entry of each healthy satellite in STATE/almanac.rnx
    pub fn save_almanac(&self, alm: &BTreeMap<i32, Rc<Eph>>) {
        let mut s = String::from(
            "     3.05           N: GNSS NAV DATA    G: GPS              RINEX VERSION / TYPE\n",
        );
        s += &format!("{:60}PGM / RUN BY / DATE\n", "titan-gnss-open     almanac from the chip's subframes 4-5");
        s += &format!("{:60}COMMENT\n", "no corrections (iode -1): only to aim the search");
        s += &format!("{:60}END OF HEADER\n", "");
        for (prn, e) in alm {
            s += &navsub::rinex(*prn, e);
            s += "\n";
        }
        let _ = write_atomic(&self.path("almanac.rnx"), s.as_bytes());
    }

    /// the almanac on file, whatever its age: the newest entry per satellite
    pub fn almanac_all(&self) -> BTreeMap<i32, Rc<Eph>> {
        let text = std::fs::read_to_string(self.path("almanac.rnx")).unwrap_or_default();
        let mut out = BTreeMap::new();
        if let Ok(p) = eph::parse(&text, true) {
            for ((_, prn), l) in p {
                if let Some(e) = l.into_iter().max_by(|a, b| a.t_toe.total_cmp(&b.t_toe)) {
                    out.insert(prn, Rc::new(e));
                }
            }
        }
        out
    }

    /// the BeiDou and GLONASS almanac the chip sent (STATE/almanac-gnss.json),
    /// entries within ALMANAC_MAX_AGE of their reference time
    pub fn almanac_gnss(&self) -> Table {
        let now = util::gps_seconds(util::now());
        let mut t = Table::new();
        for (key, e) in self.almanac_gnss_all() {
            if (now - e.t_toe).abs() < ALMANAC_MAX_AGE {
                t.entry(key).or_default().push(e);
            }
        }
        t
    }

    /// the BeiDou and GLONASS almanac on file, whatever its age
    pub fn almanac_gnss_all(&self) -> BTreeMap<Key, Rc<Eph>> {
        let mut out = BTreeMap::new();
        let Ok(s) = std::fs::read_to_string(self.path("almanac-gnss.json")) else { return out };
        let Ok(Val::Arr(rows)) = json::parse(&s) else { return out };
        for row in rows {
            if let Some((key, e)) = almanac_from_json(&row) {
                out.insert(key, Rc::new(e));
            }
        }
        out
    }

    pub fn save_almanac_gnss(&self, alm: &BTreeMap<Key, Rc<Eph>>) {
        let rows: Vec<String> = alm.iter().map(|(key, e)| almanac_to_json(key, e)).collect();
        let _ = write_atomic(&self.path("almanac-gnss.json"), format!("[{}]\n", rows.join(",\n ")).as_bytes());
    }

    /// Klobuchar coefficients the chip sent before
    pub fn load_iono(&self) -> Option<[f64; 8]> {
        let s = std::fs::read_to_string(self.path("iono")).ok()?;
        let v: Vec<f64> = s.split_whitespace().map(|x| x.parse()).collect::<Result<_, _>>().ok()?;
        v.try_into().ok()
    }

    pub fn save_iono(&self, k: &[f64; 8]) {
        let s = k.iter().map(|x| fmt_e(*x, 6).to_lowercase()).collect::<Vec<_>>().join(" ") + "\n";
        let _ = write_atomic(&self.path("iono"), s.as_bytes());
    }

    /// BeiDou and GLONASS ephemerides the chip sent before, of the last EPH_MAX_AGE
    pub fn chip_gnss(&self) -> Table {
        let now = util::gps_seconds(util::now());
        let mut out = Table::new();
        let Ok(s) = std::fs::read_to_string(self.path("chip-gnss.json")) else { return out };
        let Ok(Val::Arr(rows)) = json::parse(&s) else { return out };
        for row in rows {
            let Some((key, e)) = eph_from_json(&row) else { continue };
            if (now - e.t_toe).abs() < EPH_MAX_AGE {
                out.entry(key).or_default().push(Rc::new(e));
            }
        }
        out
    }

    pub fn save_chip_gnss(&self, cache: &Table) {
        let now = util::gps_seconds(util::now());
        let rows: Vec<String> = cache
            .iter()
            .flat_map(|(key, l)| l.iter().map(move |e| (key, e)))
            .filter(|(_, e)| (now - e.t_toe).abs() < EPH_MAX_AGE)
            .map(|(key, e)| eph_to_json(e, key.1))
            .collect();
        let _ = write_atomic(&self.path("chip-gnss.json"), format!("[{}]", rows.join(", ")).as_bytes());
    }

    /// GPS ephemerides the chip sent before (STATE/chip.rnx)
    pub fn chip_ephemeris(&self) -> Table {
        eph::load(&self.path("chip.rnx"), true).unwrap_or_default()
    }

    /// keep the chip's GPS ephemerides of the last EPH_MAX_AGE in STATE/chip.rnx
    pub fn save_chip_ephemeris(&self, new: &[(i32, Rc<Eph>)]) {
        let now = util::gps_seconds(util::now());
        let mut keep = self.chip_ephemeris();
        for (prn, e) in new {
            eph::add_issue(&mut keep, ('G', *prn), e);
        }
        let mut s = String::from(
            "     3.05           N: GNSS NAV DATA    G: GPS              RINEX VERSION / TYPE\n\
             titan-gnss-open     from the chip's 2B subframes            PGM / RUN BY / DATE\n",
        );
        s += &format!("{:60}END OF HEADER\n", "");
        for (key, l) in &keep {
            for e in l {
                if (now - e.t_toe).abs() < EPH_MAX_AGE {
                    s += &navsub::rinex(key.1, e);
                    s += "\n";
                }
            }
        }
        let _ = write_atomic(&self.path("chip.rnx"), s.as_bytes());
    }

    /// (B, L): a full fix's time error on a synced clock (the session's start
    /// against the chip's time base), and how long after its end a subframe
    /// reaches the daemon; learnt while the clock is synced (2026-11-18:
    /// 0.145 s and 0.24 s)
    pub fn time_cal(&self) -> (f64, f64) {
        let s = std::fs::read_to_string(self.path("time-cal")).unwrap_or_default();
        let v: Vec<f64> = s.split_whitespace().filter_map(|x| x.parse().ok()).collect();
        match v[..] {
            [b, l] if b.abs() < 2.0 && (0.0..3.0).contains(&l) => (b, l),
            _ => (0.145, 0.24),
        }
    }

    pub fn save_time_cal(&self, cal: (f64, f64)) {
        let _ = write_atomic(&self.path("time-cal"), format!("{:.4} {:.4}\n", cal.0, cal.1).as_bytes());
    }

    /// the last fix, "lat lon": it seeds the next session
    pub fn position(&self) -> Option<(f64, f64)> {
        let s = std::fs::read_to_string(self.path("position")).ok()?;
        let mut f = s.split_whitespace().map(|x| x.parse::<f64>());
        Some((f.next()?.ok()?, f.next()?.ok()?))
    }

    pub fn save_position(&self, lat: f64, lon: f64) {
        let _ = write_atomic(&self.path("position"), format!("{lat:.6} {lon:.6}\n").as_bytes());
    }

    /// the clock (session::CLOCKS) that last tracked a satellite; the modem's at first
    pub fn load_clock(&self) -> &'static str {
        let name = std::fs::read_to_string(self.path("clock")).unwrap_or_default();
        crate::session::clock(name.trim()).map_or("modem", |c| c.name)
    }

    pub fn save_clock(&self, name: &str) {
        let _ = std::fs::write(self.path("clock"), format!("{name}\n"));
    }

    pub fn load_aim(&self, clock: &str) -> Option<f64> {
        std::fs::read_to_string(self.path(&format!("aim-{clock}"))).ok()?.trim().parse().ok()
    }

    pub fn save_aim(&self, clock: &str, c: f64) {
        let _ = std::fs::write(self.path(&format!("aim-{clock}")), format!("{c:.1}\n"));
    }
}

const BDS_FIELDS: [&str; 26] = [
    "svh", "aodc", "sva", "week", "toc", "tgd", "tgd2", "af2", "af0", "af1", "aode", "dn", "cuc", "m0", "e", "cus", "crc",
    "crs", "sqrta", "toe", "i0", "cic", "omegadot", "cis", "idot", "omega0",
];
const GLO_FIELDS: [&str; 17] =
    ["vx", "ax", "x", "vy", "ay", "y", "svh", "gamma", "vz", "az", "z", "mtaun", "age", "slot", "k", "tk", "t_toe"];

fn field(e: &Eph, name: &str) -> f64 {
    match name {
        "svh" => e.svh,
        "aodc" => e.aodc,
        "sva" => e.sva,
        "week" => e.week,
        "toc" => e.toc.unwrap_or(e.toe),
        "tgd" => e.tgd,
        "tgd2" => e.tgd2,
        "af2" => e.af2,
        "af0" => e.af0,
        "af1" => e.af1,
        "aode" => e.aode.unwrap_or(0.0),
        "dn" => e.dn,
        "cuc" => e.cuc,
        "m0" => e.m0,
        "e" => e.e,
        "cus" => e.cus,
        "crc" => e.crc,
        "crs" => e.crs,
        "sqrta" => e.sqrta,
        "toe" => e.toe,
        "i0" => e.i0,
        "cic" => e.cic,
        "omegadot" => e.omegadot,
        "cis" => e.cis,
        "idot" => e.idot,
        "omega0" => e.omega0,
        "w" => e.w,
        "vx" => e.vx,
        "ax" => e.ax,
        "x" => e.x,
        "vy" => e.vy,
        "ay" => e.ay,
        "y" => e.y,
        "gamma" => e.gamma,
        "vz" => e.vz,
        "az" => e.az,
        "z" => e.z,
        "mtaun" => e.mtaun,
        "age" => e.age,
        "slot" => e.slot as f64,
        "k" => e.k as f64,
        "tk" => e.tk,
        "t_toe" => e.t_toe,
        "freq" => e.freq,
        "prn" => e.prn as f64,
        _ => 0.0,
    }
}

fn set_field(e: &mut Eph, name: &str, v: f64) {
    match name {
        "svh" => e.svh = v,
        "aodc" => e.aodc = v,
        "sva" => e.sva = v,
        "week" => e.week = v,
        "toc" => e.toc = Some(v),
        "tgd" => e.tgd = v,
        "tgd2" => e.tgd2 = v,
        "af2" => e.af2 = v,
        "af0" => e.af0 = v,
        "af1" => e.af1 = v,
        "aode" => e.aode = Some(v),
        "dn" => e.dn = v,
        "cuc" => e.cuc = v,
        "m0" => e.m0 = v,
        "e" => e.e = v,
        "cus" => e.cus = v,
        "crc" => e.crc = v,
        "crs" => e.crs = v,
        "sqrta" => e.sqrta = v,
        "toe" => e.toe = v,
        "i0" => e.i0 = v,
        "cic" => e.cic = v,
        "omegadot" => e.omegadot = v,
        "cis" => e.cis = v,
        "idot" => e.idot = v,
        "omega0" => e.omega0 = v,
        "w" => e.w = v,
        "vx" => e.vx = v,
        "ax" => e.ax = v,
        "x" => e.x = v,
        "vy" => e.vy = v,
        "ay" => e.ay = v,
        "y" => e.y = v,
        "gamma" => e.gamma = v,
        "vz" => e.vz = v,
        "az" => e.az = v,
        "z" => e.z = v,
        "mtaun" => e.mtaun = v,
        "age" => e.age = v,
        "slot" => e.slot = v as i32,
        "k" => e.k = v as i32,
        "tk" => e.tk = v,
        "t_toe" => e.t_toe = v,
        "freq" => e.freq = v,
        "prn" => e.prn = v as i32,
        _ => {}
    }
}

/// a BeiDou or GLONASS almanac entry as almanac-gnss.json keeps it
pub fn almanac_to_json(key: &Key, e: &Eph) -> String {
    let mut f: Vec<(&str, f64)> = vec![("num", key.1 as f64), ("t_toe", e.t_toe)];
    if let Some(a) = &e.glo_alm {
        f.extend([("k", e.k as f64), ("t_node", a.t_node), ("lambda", a.lambda), ("i", a.i), ("tdr", a.tdr), ("tdr_dot", a.tdr_dot), ("e", a.e), ("w", a.w)]);
    } else {
        f.extend([
            ("week", e.week),
            ("toe", e.toe),
            ("sqrta", e.sqrta),
            ("e", e.e),
            ("i0", e.i0),
            ("omega0", e.omega0),
            ("omegadot", e.omegadot),
            ("w", e.w),
            ("m0", e.m0),
            ("af0", e.af0),
            ("af1", e.af1),
        ]);
    }
    let body: Vec<String> = f.iter().map(|(k, v)| format!("{}: {}", json::string(k), json::num(*v))).collect();
    format!("{{{}: {}, {}}}", json::string("sys"), json::string(&e.sys.to_string()), body.join(", "))
}

pub fn almanac_from_json(v: &Val) -> Option<(Key, Eph)> {
    let sys = v.get("sys")?.str()?.chars().next()?;
    let n = |k: &str| v.get(k).and_then(Val::num);
    let num = n("num")? as i32;
    let e = match sys {
        'R' => {
            let k = n("k")? as i32;
            let a = eph::GloAlm { t_node: n("t_node")?, lambda: n("lambda")?, i: n("i")?, tdr: n("tdr")?, tdr_dot: n("tdr_dot")?, e: n("e")?, w: n("w")? };
            Eph { sys, freq: 1602e6 + k as f64 * 0.5625e6, t_toe: a.t_node, k, slot: num, iode: -1.0, glo_alm: Some(a), ..Default::default() }
        }
        'C' => Eph {
            sys,
            freq: eph::F_B1I,
            prn: num,
            t_toe: n("t_toe")?,
            week: n("week")?,
            toe: n("toe")?,
            sqrta: n("sqrta")?,
            e: n("e")?,
            i0: n("i0")?,
            omega0: n("omega0")?,
            omegadot: n("omegadot")?,
            w: n("w")?,
            m0: n("m0")?,
            af0: n("af0")?,
            af1: n("af1")?,
            iode: -1.0,
            ..Default::default()
        },
        _ => return None,
    };
    Some(((sys, num), e))
}

/// a BeiDou or GLONASS ephemeris as chip-gnss.json keeps it (the Python
/// daemon's dicts, with "num" the key's number)
pub fn eph_to_json(e: &Eph, num: i32) -> String {
    let mut f: Vec<(&str, String)> = Vec::new();
    let names: &[&str] = if e.sys == 'R' { &GLO_FIELDS } else { &BDS_FIELDS };
    for n in names {
        f.push((n, json::num(field(e, n))));
    }
    if e.sys != 'R' {
        f.push(("w", json::num(e.w)));
        f.push(("t_toe", json::num(e.t_toe)));
    }
    f.push(("sys", json::string(&e.sys.to_string())));
    f.push(("freq", json::num(e.freq)));
    if e.sys == 'C' {
        f.push(("prn", json::num(e.prn as f64)));
    }
    f.push(("num", json::num(num as f64)));
    format!("{{{}}}", f.iter().map(|(k, v)| format!("{}: {v}", json::string(k))).collect::<Vec<_>>().join(", "))
}

pub fn eph_from_json(v: &Val) -> Option<(Key, Eph)> {
    let Val::Obj(m) = v else { return None };
    let sys = v.get("sys")?.str()?.chars().next()?;
    let num = v.get("num")?.num()? as i32;
    v.get("t_toe")?.num()?;
    let mut e = Eph { sys, ..Default::default() };
    for (k, x) in m {
        if let Some(x) = x.num() {
            set_field(&mut e, k, x);
        }
    }
    if sys == 'C' && e.prn == 0 {
        e.prn = num;
    }
    if e.freq == 0.0 {
        e.freq = match sys {
            'R' => 1602e6 + e.k as f64 * 0.5625e6,
            'C' => eph::F_B1I,
            _ => eph::F1,
        };
    }
    Some(((sys, num), e))
}

/// keep a BTreeMap of parsed ephemerides as a table (from a thread)
pub fn to_table(p: BTreeMap<Key, Vec<Eph>>) -> Table {
    eph::table(p)
}
