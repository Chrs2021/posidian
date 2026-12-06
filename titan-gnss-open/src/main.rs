//! titan-gnss-open: GPS positions for gpsd with no libmnl (docs/gnss-open.md).
//! The Rust port of the Python daemon (userspace/titan-gnss-open/titan-gnss-open),
//! with the same behaviour, files and environment settings.
//!
//! Each session it:
//!   1. makes sure it has GPS broadcast ephemeris no older than an hour or so
//!      (IGS's merged file, from the first of BRDC_URLS that serves a valid
//!      one, kept in STATE/brdc.rnx). Without the network it falls back, in
//!      order: the file up to EPH_MAX_AGE old with what the chip decoded
//!      before; then, up to SEARCH_MAX_AGE old, only to aim the search, so the
//!      chip can decode fresh ephemeris from the sky; the solver never uses
//!      orbits that old; then the almanac the chip sent before (STATE/
//!      almanac.rnx, entries up to state::ALMANAC_MAX_AGE), also only to aim;
//!   2. starts titan-gps-probe and writes it the session as it goes
//!      (session::Cycles, with the search assignments (02) and satellite list
//!      (03) of own02::regenerate for the satellites above the horizon at each
//!      moment, from the last position), CHUNK s at a time, LEAD s ahead. One
//!      session runs on (up to SESSION_MAX), with new orbits added as the file
//!      is renewed;
//!   3. reads the chip's 29 records as they come and, every couple of seconds,
//!      solves a snapshot fix over the last WINDOW s of batches
//!      (snapfix::fix_from): with five satellites the full rule (with a steady
//!      velocity when the phone clearly moves), with four a rough fix (the
//!      height and the clock held; only while the kernel says the clock is
//!      synchronised), reported with a larger DOP. It sends NMEA GGA and RMC to
//!      gpsd (udp 127.0.0.1:10110); with and between fixes GSV and GSA.
//!
//! While it runs it holds a wakelock (WAKE_LOCK) that lapses WAKE_HOLD s after
//! the last renewal, so a daemon that dies doesn't keep the phone awake.
//! /run/titan-gnss-open.status says what it is doing, for titan-location-gui,
//! in JSON: never a position.
//!
//! The receiver must be told the crystal's offset (session::CLOCKS); the
//! daemon starts with the clock that last worked (STATE/clock), and a session
//! that has tracked nothing after NO_TRACK s is ended; after two such the
//! other is tried, with a growing pause between sessions while neither tracks.
//!
//! STATE (/var/lib/titan-gnss-open) holds brdc.rnx, chip.rnx and
//! chip-gnss.json (ephemeris the chip sent), almanac.rnx, iono, clock, and position: "lat
//! lon", the last fix, which seeds the next session (before the first fix it
//! must hold a rough position, within some tens of km). They say where the
//! phone is or was: they stay on the phone.
//!
//!   titan-gnss-open                  the daemon (titan-gnss-open.service)
//!   titan-gnss-open replay LOG BRDC POSITION OUT [STATE]
//!                                    the session's record handling over a
//!                                    recorded probe log (TITAN_GNSS_RECORD),
//!                                    its fixes written to OUT (keep it local)

mod adapt;
mod demand;
mod eph;
mod json;
mod meas;
mod navsub;
mod own02;
mod session;
mod snapfix;
mod state;
mod tune;
mod util;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::net::UdpSocket;
use std::os::unix::process::CommandExt;
use std::process::{Child, ChildStdin, Command, ExitCode, Stdio};
use std::rc::Rc;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use eph::{Eph, Key, Table};
use session::Clock;
use snapfix::{Atmo, Kind, Meas, Rule};
use state::{State, Tier};
use util::{median, now, pyround, Utc};

const GPSD: &str = "127.0.0.1:10110";
const SESSION_MAX: f64 = 6.0 * 3600.0; // s: a session ends by itself after this (its 16-bit counters wrap at 18 h)
const CHUNK: f64 = 1.0; // s of script handed to the probe at a time
const LEAD: f64 = 1.5; // s before its time that a piece is written
const TRACK_AGE: f64 = 3.0; // s since its last tracked record that a satellite keeps the track form
const LOST: f64 = 300.0; // s without a tracked satellite, after some were: start over
const RETRY: f64 = 10.0; // s before the next session when the chip did not answer (then doubling)
const REST: f64 = 10.0; // s the receiver is left alone after a session
const QUICK_DOP: f64 = 3.0; // a rough (four-satellite) fix reports its HDOP times this
const DRIFT_MIN_SATS: usize = 2;
const DRIFT_CLAMP: f64 = 100.0; // Hz
const DRIFT_MAX: f64 = 2000.0; // Hz: B is never moved further than this from the profile's
const AIM_DITHER: [f64; 3] = [0.0, 80.0, -80.0];
const AIM_STEP: f64 = 4.0; // s per dither step
const AIM_QUIET: f64 = 6.0; // s without a new lock before the term is dithered
const AIM_LAG: f64 = 3.0; // s from a satellite's search to its lock, for the credit
const AIM_SPAN: f64 = 250.0; // Hz: the learned term stays this close to AIM_START
const AIM_MIN: usize = 3; // credits before the term moves
const AIM_RELOCK: f64 = 10.0;
const FIX_CN0: i32 = 12; // dB-Hz: a locked record's code phase is good from here
const NARROW: [(f64, i64); 3] = [(1.0, 96), (2.0, 12), (3.0, 7)]; // s since the lock -> window Hz
const NARROW_LAST: i64 = 4;
const STEER_LOST: f64 = 3.0;
const RECENTRE_N: usize = 5;
const RECENTRE_AGE: f64 = 5.0;
const STATS_EVERY: f64 = 30.0; // s between "locks:" lines in the log
const WINDOW: f64 = 60.0; // s of batches in each fix
const HEIGHT: (f64, f64) = (0.0, 300.0); // a-priori height above the ellipsoid and its sigma, m
const EVERY: f64 = 2.0; // s between fixes
const SLOW_FIX: f64 = 1.5; // s: a solve this long is logged
const GAP: f64 = 15.0; // s between sessions
const GAP_MAX: f64 = 300.0; // s between sessions that keep failing
const SILENCE: f64 = 90.0; // s with nothing from the probe: the chip stopped, start over
const NO_TRACK: f64 = 75.0; // s without a tracked satellite before the other clock is tried
const TRACK_CN0: i32 = 10; // dB-Hz: below this a "tracked" record is noise
const TRACK_MIN: u64 = 5; // records at TRACK_CN0 or more that count as tracking
const EARLIEST: f64 = 1767225600.0; // 2026-01-01: a clock before this has not been set
const MIN_CN0: i32 = 15;
const SKY_EVERY: f64 = 30.0; // s between elevations and azimuths
const SNR_AGE: f64 = 10.0; // s: a satellite not heard for this long has no SNR in GSV
const WAKE_LOCK: &str = "titan-gnss-open";
const WAKE_HOLD: u64 = 30; // s the wakelock lasts unless renewed (every WAKE_HOLD / 3)
const REFRESH_EVERY: f64 = 60.0; // s between looks at the orbit file's age during a session
const LOCKED: [[u8; 2]; 2] = [[0x02, 0x51], [0x02, 0x61]]; // 29 status bytes 6-7 in full lock
const TOW_KEEP: f64 = 120.0; // s of subframe times the clock estimate uses
const TOW_AGREE: f64 = 0.05; // s: three subframe times this close make an estimate
const STEP_MIN: f64 = 0.5; // s: an unsynced clock further off than this is set
const STEP_MAX: f64 = 3.0 * 86400.0; // s: never set it further than this (the week is the phone's)
const CAL_GAIN: f64 = 0.1; // the time calibration's step toward each synced fix
const CAL_SAVE: f64 = 300.0; // s between saves of the calibration

pub fn say(msg: &str) {
    println!("titan-gnss-open: {msg}");
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Steer {
    Off,
    Narrow,
    Recentre,
    /// adapt.rs: every reported GPS satellite narrowed in stages, less after a loss
    Adaptive,
}

/// The settings the environment can change (as the Python daemon's)
struct Config {
    state: String,
    probe: String,
    track: bool,
    drift_gain: f64,
    drift_slew: f64,
    aim_learn: bool,
    aim_window: i64,
    aim: bool,
    /// set an unsynced system clock from the satellites (TITAN_GNSS_SET_CLOCK)
    set_clock: bool,
    aim_ramp: f64,
    aim_ramp_secs: f64,
    aim_gain: f64,
    min_batch: usize,
    steer: Steer,
    /// adaptive steering: (s after the first report, window Hz) (TITAN_GNSS_STEER_STAGES)
    steer_stages: Vec<(f64, i64)>,
    /// adaptive steering: the window of GPS satellites not yet reported once two are locked,
    /// Hz (TITAN_GNSS_STEER_ALL; 0: the search window stays)
    steer_all: i64,
    /// how the 01 frame is filled (TITAN_GNSS_01, session::Frame01::parse)
    frame01: session::Frame01,
    /// follow the GPS term with the crystal's temperature and sweep for it (tune.rs, TITAN_GNSS_TUNE)
    tune: bool,
    b_step: Option<(f64, f64)>,
    /// a session all the time, not only while an app wants positions (TITAN_GNSS_ALWAYS)
    always: bool,
    drift_log: f64,
    record: Option<String>,
}

fn env_f(name: &str, d: f64) -> f64 {
    std::env::var(name).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(d)
}

fn env_flag(name: &str, d: &str) -> bool {
    std::env::var(name).unwrap_or_else(|_| d.into()) != "0"
}

impl Config {
    fn from_env() -> Config {
        let b_step = std::env::var("TITAN_GNSS_B_STEP").ok().and_then(|v| {
            let (a, b) = v.split_once(':')?;
            Some((a.parse().ok()?, b.parse().ok()?))
        });
        Config {
            state: std::env::var("TITAN_GNSS_OPEN_STATE").unwrap_or_else(|_| "/var/lib/titan-gnss-open".into()),
            probe: std::env::var("TITAN_GPS_PROBE").unwrap_or_else(|_| "/usr/local/bin/titan-gps-probe".into()),
            track: env_flag("TITAN_GNSS_TRACK", "0"),
            always: env_flag("TITAN_GNSS_ALWAYS", "0"),
            drift_gain: env_f("TITAN_GNSS_CLOCK_GAIN", 0.0),
            drift_slew: env_f("TITAN_GNSS_DRIFT_SLEW", 5.0),
            aim_learn: env_flag("TITAN_GNSS_AIM_LEARN", "0"),
            aim_window: env_f("TITAN_GNSS_GPS_WINDOW", 101.0) as i64,
            aim: env_flag("TITAN_GNSS_AIM", "1"),
            set_clock: env_flag("TITAN_GNSS_SET_CLOCK", "1"),
            aim_ramp: env_f("TITAN_GNSS_AIM_RAMP", 0.0),
            aim_ramp_secs: env_f("TITAN_GNSS_AIM_RAMP_SECS", 240.0),
            aim_gain: env_f("TITAN_GNSS_AIM_GAIN", 0.0),
            min_batch: env_f("TITAN_GNSS_MIN_BATCH", 2.0) as usize,
            steer: match std::env::var("TITAN_GNSS_STEER").as_deref() {
                Ok("narrow") => Steer::Narrow,
                Ok("recentre") => Steer::Recentre,
                Ok("adaptive") => Steer::Adaptive,
                _ => Steer::Off,
            },
            steer_stages: std::env::var("TITAN_GNSS_STEER_STAGES")
                .ok()
                .and_then(|s| adapt::parse_stages(&s))
                .unwrap_or_else(|| adapt::STAGES.to_vec()),
            steer_all: env_f("TITAN_GNSS_STEER_ALL", 0.0) as i64,
            tune: env_flag("TITAN_GNSS_TUNE", "0"),
            frame01: std::env::var("TITAN_GNSS_01").ok().and_then(|s| session::Frame01::parse(&s)).unwrap_or_default(),
            b_step,
            drift_log: env_f("TITAN_GNSS_DRIFT_LOG", 30.0),
            record: std::env::var("TITAN_GNSS_RECORD").ok().filter(|s| !s.is_empty()),
        }
    }

    /// the GPS search term each clock profile starts with, Hz
    fn aim_start(clock: &str) -> f64 {
        if clock == "modem" {
            -350.0
        } else {
            -150.0
        }
    }
}

// ---- libc, for what std doesn't have ----

#[repr(C)]
struct SigSet([u64; 16]);

extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
    fn adjtimex(buf: *mut u8) -> i32;
    fn clock_settime(clk: i32, tp: *const Timespec) -> i32;
    fn sigemptyset(set: *mut SigSet) -> i32;
    fn sigaddset(set: *mut SigSet, sig: i32) -> i32;
    fn pthread_sigmask(how: i32, set: *const SigSet, old: *mut SigSet) -> i32;
    fn sigwait(set: *const SigSet, sig: *mut i32) -> i32;
}
const SIGKILL: i32 = 9;
const SIGINT: i32 = 2;
const SIGTERM: i32 = 15;
const SIG_BLOCK: i32 = 0;
const TIME_ERROR: i32 = 5;

/// True while the kernel calls the phone's clock synchronised: a rough fix
/// holds the time error and needs it
fn clock_synced() -> bool {
    let mut buf = [0u8; 512]; // struct timex, modes 0: read only
    unsafe { adjtimex(buf.as_mut_ptr()) != TIME_ERROR }
}

#[repr(C)]
struct Timespec {
    tv_sec: i64,
    tv_nsec: i64,
}

/// set the system clock (CLOCK_REALTIME) to unix time t
fn set_clock(t: f64) -> bool {
    let ts = Timespec { tv_sec: t.floor() as i64, tv_nsec: ((t - t.floor()) * 1e9) as i64 };
    unsafe { clock_settime(0, &ts) == 0 }
}

fn kill_group(child: &Child) {
    unsafe {
        kill(-(child.id() as i32), SIGKILL);
    }
}

// ---- NMEA ----

fn nmea(body: &str) -> String {
    let c = body.bytes().fold(0u8, |c, b| c ^ b);
    format!("${body}*{c:02X}\r\n")
}

/// NMEA's satellite numbers, as gpsd 3.22 reads them: GPS its PRN, GLONASS
/// 64 + its slot, BeiDou 200 + its PRN under the BD talker; BeiDou 38 and up
/// have none
fn nmea_sv(key: &Key) -> Option<i32> {
    match key.0 {
        'C' => (key.1 <= 37).then_some(200 + key.1),
        'R' => Some(key.1 + 64),
        _ => Some(key.1),
    }
    .filter(|n| *n != 0)
}

fn talker(sy: char) -> &'static str {
    match sy {
        'R' => "GL",
        'C' => "BD",
        _ => "GP",
    }
}

fn system_id(sy: char) -> i32 {
    match sy {
        'R' => 2,
        'C' => 4,
        _ => 1,
    }
}

type View = BTreeMap<Key, (f64, f64)>;

/// {key: (elevation, azimuth deg)} of the satellites above the horizon
fn sky(eph: &Table, t: f64, rx: &[f64; 3], lat: f64, lon: f64) -> View {
    let mut out = View::new();
    for (key, l) in eph {
        if l.is_empty() {
            continue;
        }
        // as own02::visible picks, but GLONASS too up to EPH_MAX_AGE
        let Some(e) = l
            .iter()
            .filter(|e| (t - e.t_toe).abs() <= if e.iode == -1.0 { state::ALMANAC_MAX_AGE } else { state::EPH_MAX_AGE })
            .min_by(|a, b| (t - a.t_toe).abs().total_cmp(&(t - b.t_toe).abs()))
        else {
            continue;
        };
        let Ok(s) = eph::position_any(e, t) else { continue };
        let [x, y, z] = snapfix::enu(&[s[0] - rx[0], s[1] - rx[1], s[2] - rx[2]], lat, lon);
        let el = z.atan2(x.hypot(y)).to_degrees();
        if el > 0.0 {
            out.insert(*key, (el, x.atan2(y).to_degrees().rem_euclid(360.0)));
        }
    }
    out
}

/// (PDOP, HDOP, VDOP) of the satellites in the fix, a clock unknown for each
/// constellation; None if they can't say
fn dops(view: &View, used: &BTreeSet<Key>) -> Option<(f64, f64, f64)> {
    let inview: Vec<&Key> = used.iter().filter(|k| view.contains_key(k)).collect();
    let systems: Vec<char> = inview.iter().map(|k| k.0).collect::<BTreeSet<_>>().into_iter().collect();
    let n = 3 + systems.len();
    if inview.len() < n {
        return None;
    }
    let h: Vec<Vec<f64>> = inview
        .iter()
        .map(|k| {
            let (el, az) = view[k];
            let (el, az) = (el.to_radians(), az.to_radians());
            let mut r = vec![-el.cos() * az.sin(), -el.cos() * az.cos(), -el.sin()];
            r.extend(systems.iter().map(|sy| if k.0 == *sy { 1.0 } else { 0.0 }));
            r
        })
        .collect();
    let a: Vec<Vec<f64>> = (0..n).map(|i| (0..n).map(|j| h.iter().map(|r| r[i] * r[j]).sum()).collect()).collect();
    let q: Vec<f64> =
        (0..3).map(|i| snapfix::gauss(&a, &(0..n).map(|r| if r == i { 1.0 } else { 0.0 }).collect::<Vec<_>>())[i]).collect();
    if q.iter().any(|x| *x <= 0.0) {
        return None;
    }
    Some(((q[0] + q[1] + q[2]).sqrt(), (q[0] + q[1]).sqrt(), q[2].sqrt()))
}

/// GSA (mode 3 with satellites in the fix, else 1) and GSV sentences
fn sky_nmea(view: &View, heard: &HashMap<Key, (i32, f64)>, used: &BTreeSet<Key>, dop: Option<(f64, f64, f64)>, now: f64) -> String {
    let mut out = String::new();
    let d: Vec<String> = match dop {
        Some((p, h, v)) => vec![format!("{p:.1}"), format!("{h:.1}"), format!("{v:.1}")],
        None => vec![String::new(); 3],
    };
    for sy in ['G', 'R', 'C'] {
        let mut sv: Vec<i32> = used.iter().filter(|k| k.0 == sy).filter_map(nmea_sv).collect();
        sv.sort();
        sv.truncate(12);
        if !sv.is_empty() || (sy == 'G' && used.is_empty()) {
            let mut f: Vec<String> = sv.iter().map(|x| x.to_string()).collect();
            f.resize(12, String::new());
            out += &nmea(&format!(
                "GNGSA,A,{},{},{},{}",
                if used.is_empty() { 1 } else { 3 },
                f.join(","),
                d.join(","),
                system_id(sy)
            ));
        }
    }
    for sy in ['G', 'R', 'C'] {
        let mut sats: Vec<(i32, Key)> = view.keys().filter(|k| k.0 == sy).filter_map(|k| Some((nmea_sv(k)?, *k))).collect();
        sats.sort();
        let pages: Vec<&[(i32, Key)]> = sats.chunks(4).collect();
        for (i, page) in pages.iter().enumerate() {
            let f: Vec<String> = page
                .iter()
                .map(|(sv, k)| {
                    let (cn0, t) = heard.get(k).copied().unwrap_or((0, 0.0));
                    let (el, az) = view[k];
                    let snr = if cn0 != 0 && now - t < SNR_AGE { format!("{cn0:02}") } else { String::new() };
                    format!("{:02},{:02},{:03},{}", sv, pyround(el) as i64, (pyround(az) as i64).rem_euclid(360), snr)
                })
                .collect();
            out += &nmea(&format!("{}GSV,{},{},{:02},{}", talker(sy), pages.len(), i + 1, sats.len(), f.join(",")));
        }
    }
    out
}

/// GGA and RMC (speed m/s, course degrees true), with `extra` between them
fn fix_nmea(lat: f64, lon: f64, h: f64, nsat: usize, utc: &Utc, hdop: f64, extra: &str, speed: f64, course: f64) -> String {
    let dm = |v: f64, digits: usize| {
        let a = v.abs();
        let d = a.trunc();
        format!("{:0w$}{:07.4}", d as i64, (a - d) * 60.0, w = digits)
    };
    let t = format!("{:02}{:02}{:02}.{:02}", utc.hour, utc.minute, utc.second, utc.micro / 10000);
    let (ns, ew) = (if lat >= 0.0 { "N" } else { "S" }, if lon >= 0.0 { "E" } else { "W" });
    let gga = nmea(&format!("GPGGA,{t},{},{ns},{},{ew},1,{nsat:02},{hdop:.1},{h:.1},M,0.0,M,,", dm(lat, 2), dm(lon, 3)));
    let rmc = nmea(&format!(
        "GPRMC,{t},A,{},{ns},{},{ew},{:.1},{course:.1},{:02}{:02}{:02},,,A",
        dm(lat, 2),
        dm(lon, 3),
        speed * 1.943844,
        utc.day,
        utc.month,
        utc.year % 100
    ));
    gga + extra + &rmc
}

// ---- one session ----

/// The clock loop: the drift the locked satellites' Doppler shows (measured,
/// robust, slewed; Hz)
struct Drift {
    now: f64,
    target: f64,
    applied: f64,
    t: f64,
}

impl Drift {
    fn applied(&mut self, slew: f64, now: f64) -> f64 {
        let step = slew * (now - self.t).max(0.0);
        self.t = now;
        let d = self.target - self.applied;
        self.applied += d.clamp(-step, step);
        self.applied
    }
}

/// The GPS acquisition term and what it learns from locks
struct AimState {
    c: f64,
    credits: Vec<f64>,
    hist: Vec<(f64, f64)>,
    last_lock: f64,
    phase: usize,
    t_phase: f64,
    locked: HashSet<Key>,
    seen: HashMap<Key, f64>,
}

#[derive(Default)]
struct SteerState {
    lock_t: HashMap<(u8, i32), f64>,
    last_lock: HashMap<(u8, i32), f64>,
    dev: HashMap<i32, Vec<(f64, f64)>>,
    res: VecDeque<(f64, f64)>,
}

#[derive(Default)]
struct Locks {
    keys: BTreeSet<Key>,
    burst: BTreeMap<i64, HashSet<Key>>,
    most: usize,
    cn0: Vec<f64>,
    t: f64,
    /// s into the session of the first GPS lock and of the first second with four locked
    first: Option<f64>,
    four: Option<f64>,
}

/// Batches of measurements in the order they began, as the Python daemon's dicts
#[derive(Default)]
struct Batches {
    order: Vec<((char, Vec<u8>, i64), i64, Vec<Meas>)>,
    index: HashMap<(char, Vec<u8>, i64), usize>,
}

impl Batches {
    fn entry(&mut self, key: (char, Vec<u8>, i64), ms: i64) -> &mut Vec<Meas> {
        let i = match self.index.get(&key) {
            Some(i) => *i,
            None => {
                self.order.push((key.clone(), ms, Vec::new()));
                self.index.insert(key, self.order.len() - 1);
                self.order.len() - 1
            }
        };
        &mut self.order[i].2
    }
    /// drop the batches begun more than `ms` before
    fn prune(&mut self, ms: i64, window_ms: f64) {
        self.order.retain(|(_, b_ms, _)| ((ms - b_ms) as f64) <= window_ms);
        self.index = self.order.iter().enumerate().map(|(i, (k, _, _))| (k.clone(), i)).collect();
    }
    fn view(&self) -> Vec<(i64, &Vec<Meas>)> {
        self.order.iter().map(|(_, ms, l)| (*ms, l)).collect()
    }
    fn len(&self) -> usize {
        self.order.len()
    }
}

/// The session's script, written to the probe as it goes
struct Feed {
    cycles: session::Cycles,
    pending: Option<(i64, Vec<String>)>,
    buf: Vec<String>,
    k: i64,
    stdin: Option<ChildStdin>,
    next_write: f64,
    cache: own02::Cache,
}

enum Flow {
    Go,
    /// end the session (the probe killed)
    Kill,
}

struct Sess<'a> {
    cfg: &'a Config,
    st: &'a State,
    clock: &'static Clock,
    tier: Tier,
    lat: f64,
    lon: f64,
    rx: [f64; 3],
    start: f64,
    t_start: f64,
    live: bool,
    sock: Option<UdpSocket>,
    atmo: Atmo,
    /// GPS ephemeris (ephemeris())
    eph: Table,
    /// what the search assignments come from
    table: Table,
    /// the solver's, when it isn't `table` (orbits that only aim the search)
    solve_own: Option<Table>,
    /// GLONASS and BeiDou too (the Python daemon's `gnss` not empty)
    has_gnss: bool,
    /// the brdc file loaded, or the chip's own: BeiDou and GLONASS from the chip go into the solve
    gnss_some: bool,
    // the clock loop and the steering
    drift: Drift,
    aim: AimState,
    steer: SteerState,
    adapt: adapt::Adapt,
    /// tune.rs: the term's model and sweep, and the crystal's thermistor (path, last count, when)
    tune: Option<tune::Tune>,
    tsx_path: Option<String>,
    tsx: Option<f64>,
    tsx_t: f64,
    locks: Locks,
    following: HashMap<(u8, i32), (f64, bool)>,
    first_res: HashMap<Key, Vec<f64>>,
    recent_dd: HashMap<Key, (f64, f64)>,
    last_drift_log: f64,
    // the records
    lines_seen: u64,
    tracked: u64,
    last_tracked: f64,
    clock_err: f64,
    trusted: bool,
    batches: Batches,
    merged: Batches,
    ident: HashMap<((char, i32), i64), Option<Key>>,
    last_fix: f64,
    last_try: f64,
    fixes: u64,
    seed: [f64; 3],
    nav: Vec<String>,
    nav_cr: Vec<String>,
    heard: HashMap<Key, (i32, f64)>,
    /// every record's satellite (no orbit needed for GPS): C/N0, when, in full lock
    sig: HashMap<Key, (i32, f64, bool)>,
    ident_aim: HashMap<((char, i32), i64), Option<Key>>,
    /// the satellites in the last fix
    last_used: BTreeSet<Key>,
    /// unhealthy by the orbit file's newest records, or by an almanac page
    sick: BTreeSet<Key>,
    /// GPS ephemerides decoded in this session (their sva is the URA index)
    decoded: HashSet<usize>,
    /// special messages (subframe 4 page 17), by the satellite that sent them
    msgs: HashMap<Key, String>,
    // time from the sky
    /// the kernel called the clock synchronised at the start
    synced: bool,
    /// (when, subframe end less its arrival on the session's clock, s)
    tow_dt: VecDeque<(f64, f64)>,
    tow_med: Option<f64>,
    /// (true time less the phone's, s; "subframes" or "fix"; when)
    time: Option<(f64, &'static str, f64)>,
    cal: (f64, f64),
    cal_saved: f64,
    clock_set: bool,
    restart: bool,
    leap: Option<f64>,
    view: View,
    sky_t: f64,
    cache_cr: Table,
    chip: Table,
    /// the GPS almanac (STATE/almanac.rnx), newest entry per satellite
    alm: BTreeMap<i32, Rc<Eph>>,
    /// the BeiDou and GLONASS almanac (STATE/almanac-gnss.json), newest per satellite
    alm_cr: BTreeMap<Key, Rc<Eph>>,
    /// GLONASS almanac strings being paired
    glo_alm: navsub::GloAlmanacs,
    reported: f64,
    /// replay: (log ms, fix) of each fix
    log: Vec<(i64, snapfix::Fix)>,
}

impl<'a> Sess<'a> {
    #[allow(clippy::too_many_arguments)]
    fn new(cfg: &'a Config, st: &'a State, eph: Table, tier: Tier, lat: f64, lon: f64, clock: &'static Clock, start: f64, live: bool) -> Sess<'a> {
        let rx = eph::ecef(lat, lon, 0.0);
        // GLONASS and BeiDou search assignments from the same file too
        let mut gnss: Option<Table> = (tier != Tier::Almanac)
            .then(|| eph::load(&st.path("brdc.rnx"), false).ok())
            .flatten()
            .map(|t| {
            if tier == Tier::Search {
                // GLONASS's orbit data doesn't extrapolate this far
                t.into_iter().filter(|(k, _)| k.0 != 'R').collect()
            } else {
                t
            }
        });
        let chip_gnss = st.chip_gnss();
        if gnss.is_none() && !chip_gnss.is_empty() {
            gnss = Some(Table::new()); // offline: the chip's own ephemerides
        }
        // without fresh orbits the BeiDou and GLONASS almanacs aim those two
        // (own02::nearest_aim takes an almanac entry where an orbit is too old)
        let alm_gnss = if tier.aim_only() { st.almanac_gnss() } else { Table::new() };
        if gnss.is_none() && !alm_gnss.is_empty() {
            gnss = Some(Table::new());
        }
        if let Some(g) = gnss.as_mut() {
            for (key, l) in &eph {
                for e in l {
                    eph::add_issue(g, *key, e);
                }
            }
            for (key, l) in &chip_gnss {
                for e in l {
                    eph::add_same(g, *key, e);
                }
            }
            for (key, l) in &alm_gnss {
                for e in l {
                    eph::add_same(g, *key, e);
                }
            }
        }
        let has_gnss = gnss.as_ref().is_some_and(|g| !g.is_empty());
        let gnss_some = gnss.is_some();
        let table = match gnss {
            Some(g) if !g.is_empty() => g,
            _ => eph.clone(),
        };
        let solve_own = tier.aim_only().then(|| {
            // only what the chip has decoded, recently
            let mut s = Table::new();
            let when = util::gps_seconds(now());
            for (key, l) in st.chip_ephemeris() {
                for e in l {
                    if (when - e.t_toe).abs() < state::EPH_MAX_AGE {
                        eph::add_issue(&mut s, key, &e);
                    }
                }
            }
            for (key, l) in &chip_gnss {
                s.entry(*key).or_default().extend(l.iter().cloned());
            }
            s
        });
        let c0 = if !cfg.aim_learn {
            Config::aim_start(clock.name)
        } else {
            let c0 = Config::aim_start(clock.name);
            st.load_aim(clock.name).map_or(c0, |c| c.clamp(c0 - AIM_SPAN, c0 + AIM_SPAN))
        };
        Sess {
            cfg,
            st,
            clock,
            tier,
            lat,
            lon,
            rx,
            start,
            t_start: util::gps_seconds(start),
            live,
            sock: None,
            atmo: Atmo::default(),
            eph,
            table,
            solve_own,
            has_gnss,
            gnss_some,
            drift: Drift { now: 0.0, target: 0.0, applied: 0.0, t: start },
            aim: AimState {
                c: c0,
                credits: Vec::new(),
                hist: Vec::new(),
                last_lock: start,
                phase: 0,
                t_phase: start,
                locked: HashSet::new(),
                seen: HashMap::new(),
            },
            steer: SteerState::default(),
            adapt: adapt::Adapt::new(cfg.steer_stages.clone()),
            tune: (cfg.tune && clock.name != "preloader").then(|| {
                let m = std::fs::read_to_string(st.path(&format!("aim-{}.tsx", clock.name))).map(|t| tune::Model::parse(&t)).unwrap_or_default();
                tune::Tune::new(m, c0, start)
            }),
            tsx_path: if cfg.tune { tune::tsx_path() } else { None },
            tsx: None,
            tsx_t: 0.0,
            locks: Locks::default(),
            following: HashMap::new(),
            first_res: HashMap::new(),
            recent_dd: HashMap::new(),
            last_drift_log: 0.0,
            lines_seen: 0,
            tracked: 0,
            last_tracked: start,
            clock_err: 0.0,
            trusted: false,
            batches: Batches::default(),
            merged: Batches::default(),
            ident: HashMap::new(),
            last_fix: start,
            last_try: 0.0,
            fixes: 0,
            seed: rx,
            nav: Vec::new(),
            nav_cr: Vec::new(),
            heard: HashMap::new(),
            sig: HashMap::new(),
            ident_aim: HashMap::new(),
            last_used: BTreeSet::new(),
            sick: if tier == Tier::Almanac { BTreeSet::new() } else { eph::unhealthy(&st.path("brdc.rnx")) },
            decoded: HashSet::new(),
            msgs: HashMap::new(),
            synced: false,
            tow_dt: VecDeque::new(),
            tow_med: None,
            time: None,
            cal: st.time_cal(),
            cal_saved: start,
            clock_set: false,
            restart: false,
            leap: None,
            view: View::new(),
            sky_t: 0.0,
            cache_cr: chip_gnss,
            chip: st.chip_ephemeris(),
            alm: st.almanac_all(),
            alm_cr: st.almanac_gnss_all(),
            glo_alm: navsub::GloAlmanacs::default(),
            reported: 0.0,
            log: Vec::new(),
        }
    }

    fn solve(&self) -> &Table {
        self.solve_own.as_ref().unwrap_or(&self.table)
    }

    fn solve_mut(&mut self) -> &mut Table {
        self.solve_own.as_mut().unwrap_or(&mut self.table)
    }

    fn aimed(&self) -> bool {
        self.cfg.aim && self.clock.name != "preloader"
    }

    /// the B value for the cycle being written now
    fn clock_b(&mut self, now: f64) -> f64 {
        let d = self.drift.applied(self.cfg.drift_slew, now);
        let mut b = self.clock.b as f64 + (self.cfg.drift_gain * d).clamp(-DRIFT_MAX, DRIFT_MAX);
        if let Some((at, hz)) = self.cfg.b_step {
            if now - self.start > at {
                b += hz;
            }
        }
        b
    }

    /// what the tuner adds to the base term at time `at`: the warm-up ramp and the measured drift
    fn aim_drift(&mut self, at: f64, now: f64) -> f64 {
        let age = (at - self.start).clamp(0.0, self.cfg.aim_ramp_secs);
        let d = self.drift.applied(self.cfg.drift_slew, now);
        self.cfg.aim_ramp * age / 60.0 + (self.cfg.aim_gain * d).clamp(-DRIFT_MAX, DRIFT_MAX)
    }

    /// (GPS search offset Hz, window Hz) for the piece written now
    fn aim_now(&mut self, now: f64) -> (f64, Option<i64>) {
        if !self.aimed() {
            return (-150.0, None);
        }
        if self.tune.is_some() {
            let tsx = self.tsx_now(now);
            let locked = self.aim.seen.values().any(|t| now - t < AIM_RELOCK);
            let t = self.tune.as_mut().unwrap();
            let base = t.base(tsx);
            let off = t.offset(now, now + LEAD, locked);
            self.aim.c = base;
            self.aim.hist.push((now + LEAD, base + off));
            let n = self.aim.hist.len();
            if n > 120 {
                self.aim.hist.drain(..n - 120);
            }
            return (base + off + self.aim_drift(now + LEAD, now), Some(self.cfg.aim_window));
        }
        if self.cfg.aim_learn && now - self.aim.last_lock > AIM_QUIET {
            if now - self.aim.t_phase > AIM_STEP {
                self.aim.phase = (self.aim.phase + 1) % AIM_DITHER.len();
                self.aim.t_phase = now;
            }
        } else {
            self.aim.phase = 0;
        }
        let base = self.aim.c + AIM_DITHER[self.aim.phase];
        let n = self.aim.hist.len();
        if n > 120 {
            self.aim.hist.drain(..n - 120);
        }
        self.aim.hist.push((now + LEAD, base));
        let mut window = self.cfg.aim_window;
        if self.cfg.steer == Steer::Adaptive && self.cfg.steer_all > 0 {
            // the term is right once two GPS satellites hold a lock with it
            if self.aim.seen.values().filter(|t| now - **t < AIM_RELOCK).count() >= 2 {
                window = self.cfg.steer_all;
            }
        }
        (base + self.aim_drift(now + LEAD, now), Some(window))
    }

    /// GLONASS's and BeiDou's search offset: one common term
    fn aim_common(&mut self, now: f64) -> f64 {
        if !self.aimed() {
            return -150.0;
        }
        pyround(self.aim.c + self.aim_drift(now + LEAD, now))
    }

    /// (GPS satellites locked in the last AIM_RELOCK s, the undithered term)
    fn aim_hold(&mut self, now: f64) -> Option<(HashSet<i32>, f64)> {
        if !self.aimed() {
            return None;
        }
        let sats: HashSet<i32> = self.aim.seen.iter().filter(|(_, t)| now - **t < AIM_RELOCK).map(|(k, _)| k.1).collect();
        if sats.is_empty() {
            return None;
        }
        Some((sats, pyround(self.aim.c + self.aim_drift(now + LEAD, now))))
    }

    /// a GPS satellite's lock, its first or after AIM_RELOCK s lost: credit the base term its search had
    /// the crystal's thermistor count, read every 5 s
    fn tsx_now(&mut self, now: f64) -> Option<f64> {
        if now - self.tsx_t >= 5.0 {
            self.tsx_t = now;
            self.tsx = self.tsx_path.as_deref().and_then(tune::read_tsx);
        }
        self.tsx
    }

    fn save_tune(&self) {
        if let Some(t) = &self.tune {
            let _ = state::write_atomic(&self.st.path(&format!("aim-{}.tsx", self.clock.name)), t.model.text().as_bytes());
        }
    }

    fn aim_credit(&mut self, key: Key, now: f64) {
        self.aim.locked.insert(key);
        self.aim.last_lock = now;
        if self.tune.is_some() {
            let tsx = self.tsx_now(now);
            let (off, term, learnt) = self.tune.as_mut().unwrap().credit(now, tsx, key.1);
            self.aim.c = term;
            if learnt {
                self.save_tune();
            }
            say(&format!(
                "tune: G{} locked, swept {off:+.0} Hz{}; term {term:+.0} Hz at TSX {} ({} points)",
                key.1,
                if learnt { "" } else { ", held for a second satellite" },
                tsx.map_or("-".to_string(), |t| format!("{t:.0}")),
                self.tune.as_ref().unwrap().model.pts.len()
            ));
            return;
        }
        let Some(was) = self.aim.hist.iter().filter(|(t, _)| *t <= now - AIM_LAG).map(|(_, o)| *o).last() else { return };
        self.aim.credits.push(was);
        if self.cfg.aim_learn && self.aim.credits.len() >= AIM_MIN {
            let c0 = Config::aim_start(self.clock.name);
            self.aim.c = median(&self.aim.credits).unwrap().clamp(c0 - AIM_SPAN, c0 + AIM_SPAN);
            self.st.save_aim(self.clock.name, self.aim.c);
        }
        let d = self.aim_drift(now, now);
        say(&format!(
            "aim: G{} locked, searched at base {:+.0} Hz ({:+.0} drift); base {:+.0} Hz from {} locks",
            key.1,
            was,
            d,
            self.aim.c,
            self.aim.credits.len()
        ));
    }

    /// {(constellation byte, 02 satellite byte): (shift Hz, window Hz)} for the piece written now
    fn steer_now(&mut self, now: f64) -> HashMap<(u8, i32), (f64, Option<i64>)> {
        let mut out = HashMap::new();
        match self.cfg.steer {
            Steer::Narrow => {
                let s = &mut self.steer;
                let keys: Vec<(u8, i32)> = s.last_lock.keys().copied().collect();
                for k in keys {
                    if now - s.last_lock[&k] > STEER_LOST {
                        s.last_lock.remove(&k);
                        s.lock_t.remove(&k);
                        continue;
                    }
                    let age = now + LEAD - s.lock_t.get(&k).copied().unwrap_or(now);
                    let w = NARROW.iter().find(|(a, _)| age < *a).map_or(NARROW_LAST, |x| x.1);
                    out.insert(k, (0.0, Some(w)));
                }
            }
            Steer::Recentre => {
                for (sb, l) in &self.steer.dev {
                    if let Some(last) = l.last() {
                        if now - last.0 < RECENTRE_AGE {
                            let ds: Vec<f64> = l.iter().map(|x| x.1).collect();
                            out.insert((0x01, *sb), (median(&ds).unwrap(), None));
                        }
                    }
                }
            }
            Steer::Adaptive => {
                let (w, losses) = self.adapt.windows(now, now + LEAD);
                for ((con, sb), hz) in w {
                    out.insert((con, sb), (0.0, Some(hz)));
                }
                for ((_, sb), hz, left) in losses {
                    let next = match left {
                        0 => "the search window from now".to_string(),
                        n => format!("{} Hz at the narrowest from now", self.cfg.steer_stages[n as usize - 1].1),
                    };
                    say(&format!("steer: G{sb} lost at {hz} Hz; {next}"));
                }
            }
            Steer::Off => {}
        }
        out
    }

    fn identify(&mut self, sat: (char, i32), ms: i64) -> Option<Key> {
        let ik = (sat, ms.div_euclid(60000));
        if let Some(k) = self.ident.get(&ik) {
            return *k;
        }
        let k = snapfix::identify(sat, self.solve(), self.t_start + ms as f64 / 1000.0, &self.seed, self.lat, self.lon);
        self.ident.insert(ik, k);
        k
    }

    /// the clock from the subframes' times: their median, when three agree
    fn time_from_subframes(&mut self) {
        let now = util::now();
        let recent: Vec<f64> = self.tow_dt.iter().filter(|(t, _)| now - t < TOW_KEEP).map(|x| x.1).collect();
        let Some(med) = median(&recent) else { return };
        if recent.iter().filter(|d| (*d - med).abs() < TOW_AGREE).count() < 3 {
            return;
        }
        self.tow_med = Some(med);
        let (b, l) = self.cal;
        self.use_time(med - b + l, "subframes");
    }

    /// a clock estimate (true time less the phone's): kept for the status; an
    /// unsynced clock is set from it (once a session, which then starts over on
    /// the new time) or, if it is close, trusted for quick fixes
    fn use_time(&mut self, err: f64, source: &'static str) {
        let now = util::now();
        let fix_recent = self.time.is_some_and(|t| t.1 == "fix" && now - t.2 < 60.0);
        if source == "fix" || !fix_recent {
            self.time = Some((err, source, now));
        }
        if !self.live || self.synced {
            return;
        }
        let (b, _) = self.cal;
        if err.abs() > STEP_MIN {
            if self.clock_set || !self.cfg.set_clock {
                return;
            }
            self.clock_set = true;
            if err.abs() > STEP_MAX {
                say(&format!("the clock is {:.0} s off by the {source}: over {} days, not set", err, STEP_MAX / 86400.0));
            } else if set_clock(util::now() + err) {
                say(&format!("clock set from the satellites ({source}): it was {:+.3} s off; starting over on the new time", -err));
                self.time = Some((0.0, source, util::now()));
                self.restart = true;
            } else {
                say("the clock could not be set");
            }
        } else if !self.trusted {
            self.trusted = true;
            self.clock_err = err + b;
            say(&format!("time from the satellites ({source}): the clock is {:+.3} s off; quick fixes on", -err));
        }
    }

    /// a full fix's time error: the calibration while the clock is synced,
    /// otherwise a clock estimate
    fn fix_time(&mut self, dt: f64) {
        let (b, l) = self.cal;
        if self.synced {
            let nb = b + CAL_GAIN * (dt - b);
            let nl = self.tow_med.map_or(l, |m| l + CAL_GAIN * ((dt - m) - l));
            self.cal = (nb, nl);
            if util::now() - self.cal_saved > CAL_SAVE {
                self.st.save_time_cal(self.cal);
                self.cal_saved = util::now();
            }
        }
        self.use_time(dt - b, "fix");
    }

    /// a record's satellite for the status list: GPS by its PRN, the others
    /// by the solver's orbits or else the ones that aim the search
    fn identify_aim(&mut self, sat: (char, i32), ms: i64) -> Option<Key> {
        if sat.0 == 'G' {
            return Some(('G', sat.1));
        }
        let ik = (sat, ms.div_euclid(60000));
        if let Some(k) = self.ident_aim.get(&ik) {
            return *k;
        }
        let k = self.identify(sat, ms).or_else(|| {
            snapfix::identify(sat, &self.table, self.t_start + ms as f64 / 1000.0, &self.seed, self.lat, self.lon)
        });
        self.ident_aim.insert(ik, k);
        k
    }

    /// a 29 record (any layout) for the steering and the lock counts
    fn steer_record(&mut self, pl: &[u8], r: &meas::Record, ms: i64, now: f64) {
        let Some(key) = self.identify(r.sat, ms) else { return };
        let con = own02::con_byte(key.0);
        let sb = if key.0 == 'R' { r.sat.1 } else { key.1 };
        let locked = pl[7] == 0x51 || pl[7] == 0x61; // 0251, 0261 and the brief x951, x161...
        if self.cfg.steer == Steer::Adaptive && con == 0x01 {
            self.adapt.report((con, sb), now);
        }
        if locked {
            self.steer.last_lock.insert((con, sb), now);
            self.steer.lock_t.entry((con, sb)).or_insert(now);
            if LOCKED.contains(&[pl[6], pl[7]]) {
                self.locks.keys.insert(key);
                let b = self.locks.burst.entry(ms.div_euclid(1000)).or_default();
                b.insert(key);
                let n = b.iter().filter(|k| k.0 == 'G').count();
                self.locks.cn0.push(r.cn0 as f64);
                if key.0 == 'G' {
                    let t = now - self.start;
                    if self.locks.first.is_none() {
                        self.locks.first = Some(t);
                        say(&format!("first GPS lock {t:.0} s into the session ({}{})", key.0, key.1));
                    }
                    if n >= 4 && self.locks.four.is_none() {
                        self.locks.four = Some(t);
                        say(&format!("four GPS satellites locked {t:.0} s into the session"));
                    }
                }
            }
        }
        if self.cfg.steer == Steer::Recentre
            && key.0 == 'G'
            && self.solve().contains_key(&key)
            && (locked || [0x00, 0x11, 0x19].contains(&pl[7]))
        {
            let t = self.t_start + ms as f64 / 1000.0;
            let (la, lo) = eph::ecef_latlon(&self.seed);
            let Ok((g, _)) = eph::look_any(eph::nearest(&self.solve()[&key], t), t, &self.seed, la, lo) else { return };
            let res = &mut self.steer.res;
            res.push_back((now, r.doppler - g));
            while res.front().is_some_and(|x| now - x.0 > 10.0) {
                res.pop_front();
            }
            let med = median(&res.iter().map(|x| x.1).collect::<Vec<_>>()).unwrap_or(0.0);
            let l = self.steer.dev.entry(sb).or_default();
            l.push((now, r.doppler - g - med));
            if l.len() > RECENTRE_N {
                l.drain(..l.len() - RECENTRE_N);
            }
        }
        if now - self.locks.t > STATS_EVERY {
            self.locks.t = now;
            let sec = ms.div_euclid(1000);
            let held = self.locks.burst.range(sec - 3..sec).map(|(_, s)| s.len()).max().unwrap_or(0);
            let old: Vec<i64> = self.locks.burst.keys().copied().filter(|b| *b < ms.div_euclid(1000) - 2).collect();
            for b in old {
                let n = self.locks.burst.remove(&b).map_or(0, |s| s.len());
                self.locks.most = self.locks.most.max(n);
            }
            let mut names: Vec<String> = self.locks.keys.iter().map(|k| format!("{}{}", k.0, k.1)).collect();
            names.sort();
            let steer = match self.cfg.steer {
                Steer::Off => "off",
                Steer::Narrow => "narrow",
                Steer::Recentre => "recentre",
                Steer::Adaptive => "adaptive",
            };
            say(&format!(
                "locks (steer {steer}): {}; most at once {}, now {held}; locked C/N0 median {} ({} records){}",
                if names.is_empty() { "-".to_string() } else { names.join(" ") },
                self.locks.most,
                median(&self.locks.cn0).map_or("-".to_string(), |m| format!("{m:.0}")),
                self.locks.cn0.len(),
                if self.cfg.steer == Steer::Adaptive {
                    format!("; narrowed {}, lost while narrowed {}", self.adapt.narrowed, self.adapt.lost)
                } else {
                    String::new()
                } + &if self.tune.is_some() {
                    format!("; term {:+.0} Hz, TSX {}", self.aim.c, self.tsx.map_or("-".to_string(), |t| format!("{t:.0}")))
                } else {
                    String::new()
                }
            ));
        }
    }

    /// a BeiDou almanac page (subframes 4-5) or a GLONASS almanac pair
    /// (strings 6-15): kept, newest per satellite, in STATE/almanac-gnss.json
    fn almanac_cr(&mut self, line: &str, kind: &str, payload: &[u8]) {
        let Some(ms) = line.split_whitespace().next().and_then(|x| x.parse::<i64>().ok()) else { return };
        let t = self.t_start + ms as f64 / 1000.0;
        let found = if kind == "4b" {
            let Some((_, fra, status, info)) = navsub::decode_bds(payload) else { return };
            if !navsub::bds_page_ok(fra, status, &info) {
                return;
            }
            navsub::bds_almanac(fra, &info, t).map(|(prn, e)| (('C', prn), e))
        } else {
            let Some((ch, m, bits)) = navsub::decode_glo(payload) else { return };
            self.glo_alm.push(ch, m, bits, ms, t).map(|(slot, e)| (('R', slot), e))
        };
        let Some((key, e)) = found else { return };
        let had = self.alm_cr.get(&key).map(|x| x.t_toe);
        if had.is_some_and(|h| (h - e.t_toe).abs() < 1.0) {
            return;
        }
        self.alm_cr.insert(key, Rc::new(e));
        self.st.save_almanac_gnss(&self.alm_cr);
        if had.is_none() {
            say(&format!("almanac from the chip: {}{:02} ({} BeiDou and GLONASS satellites)", key.0, key.1, self.alm_cr.len()));
        }
    }

    /// a navigation frame: 3B and 4B (GLONASS strings, BeiDou subframes), or 2B (GPS)
    fn nav_frame(&mut self, line: &str, kind: &str, payload: &[u8]) {
        if kind == "3b" || kind == "4b" {
            self.nav_cr.push(line.to_string());
            self.almanac_cr(line, kind, payload);
            let done_set = if kind == "4b" {
                navsub::decode_bds(payload).is_some_and(|x| x.1 == 3)
            } else {
                navsub::decode_glo(payload).is_some_and(|x| x.1 == 4)
            };
            if !done_set {
                return;
            }
            let found = if kind == "4b" { navsub::bds_from_lines(&self.nav_cr) } else { navsub::glo_from_lines(&self.nav_cr, self.t_start) };
            let mut fresh = Vec::new();
            for (key, l) in found {
                for e in l {
                    let e = Rc::new(e);
                    if eph::add_same(&mut self.cache_cr, key, &e) {
                        fresh.push(key);
                    }
                    if self.gnss_some {
                        eph::add_same(self.solve_mut(), key, &e);
                    }
                }
            }
            if !fresh.is_empty() {
                self.st.save_chip_gnss(&self.cache_cr);
                say(&format!(
                    "ephemeris from the chip: {}",
                    fresh.iter().map(|k| format!("{}{:02}", k.0, k.1)).collect::<Vec<_>>().join(" ")
                ));
            }
            return;
        }
        self.nav.push(line.to_string());
        let Some((_, sfid, sv_status, words)) = navsub::decode(payload) else { return };
        if sv_status == 0 && (words[1] >> 2) & 7 == sfid as u32 && (1..=5).contains(&sfid) {
            // the subframe's end in GPS time, against when it came: the clock
            if let Some(ms) = line.split_whitespace().next().and_then(|x| x.parse::<i64>().ok()) {
                let t_line = self.t_start + ms as f64 / 1000.0;
                let tow = navsub::how_tow(&words);
                let wk = (t_line / 604800.0).floor();
                let t_end = [wk - 1.0, wk, wk + 1.0]
                    .into_iter()
                    .map(|w| w * 604800.0 + tow)
                    .min_by(|a, b| (a - t_line).abs().total_cmp(&(b - t_line).abs()))
                    .unwrap();
                self.tow_dt.push_back((util::now(), t_end - t_line));
                while self.tow_dt.len() > 40 {
                    self.tow_dt.pop_front();
                }
                self.time_from_subframes();
            }
        }
        if sfid == 4 && sv_status == 0 && (words[1] >> 2) & 7 == 4 {
            if let Some(m) = navsub::special_message(&words) {
                if let Some((prn, _, _, _)) = navsub::decode(payload) {
                    let key = ('G', prn as i32);
                    if self.msgs.get(&key) != Some(&m) {
                        say(&format!("special message from G{prn:02}: {m:?}"));
                        self.msgs.insert(key, m);
                    }
                }
            }
        }
        if sfid == 4 && sv_status == 0 {
            if let Some(l) = navsub::leap(&words) {
                if self.leap != Some(l) {
                    self.leap = Some(l);
                    if l != util::LEAP {
                        say(&format!("GPS-UTC from the chip is {l} s, not the {} s this build assumes", util::LEAP));
                    }
                }
            }
            // page 18: the ionosphere model
            if let Some(k) = navsub::iono(&words) {
                if self.atmo.iono != Some(k) {
                    self.atmo.iono = Some(k);
                    self.st.save_iono(&k);
                    say("ionosphere coefficients from the chip");
                }
            }
        }
        if (sfid == 4 || sfid == 5) && sv_status == 0 && (words[1] >> 2) & 7 == sfid as u32 {
            // pages with SV ID 1-32: one satellite's almanac each
            if let Some((prn, a)) = navsub::almanac(&words, self.t_start) {
                let had = self.alm.get(&prn).map(|x| x.t_toe);
                let healthy = a.svh == 0.0;
                if had != Some(a.t_toe) || !healthy {
                    if healthy {
                        self.alm.insert(prn, Rc::new(a));
                        self.sick.remove(&('G', prn));
                    } else {
                        self.alm.remove(&prn);
                        self.sick.insert(('G', prn));
                    }
                    if had.is_some() || healthy {
                        self.st.save_almanac(&self.alm);
                        if had.is_none() {
                            say(&format!("almanac from the chip: G{prn:02} ({} satellites)", self.alm.len()));
                        }
                    }
                }
            }
        }
        if sfid == 3 {
            // a subframe 3 may complete a set
            let mut fresh: Vec<(i32, Rc<Eph>)> = Vec::new();
            let mut new = Vec::new();
            for (prn, l) in navsub::from_lines(&self.nav, Some(self.t_start)) {
                for e in l {
                    let e = Rc::new(e);
                    self.decoded.insert(Rc::as_ptr(&e) as usize);
                    if eph::add_issue(&mut self.chip, ('G', prn), &e) {
                        fresh.push((prn, e.clone()));
                    }
                    if eph::add_issue(&mut self.eph, ('G', prn), &e) || self.tier.aim_only() {
                        if eph::add_issue(self.solve_mut(), ('G', prn), &e) {
                            new.push(prn);
                        }
                    }
                }
            }
            if !fresh.is_empty() {
                self.st.save_chip_ephemeris(&fresh);
                let names: Vec<String> = fresh.iter().map(|(p, _)| format!("G{p:02}")).collect();
                let news: Vec<String> = new.iter().map(|p| format!("G{p:02}")).collect();
                say(&format!(
                    "ephemeris from the chip: {}{}",
                    names.join(" "),
                    if news.is_empty() { String::new() } else { format!(" (new to this session: {})", news.join(" ")) }
                ));
            }
        }
    }

    fn report(&mut self, now: f64) {
        if !self.live {
            return;
        }
        if now - self.sky_t > SKY_EVERY {
            // the sky before anything is tracked too, for the app's list
            let (la, lo) = eph::ecef_latlon(&self.seed);
            self.view = sky(&self.table, util::gps_seconds(util::now()), &self.seed, la, lo);
            self.sky_t = now;
        }
        let hearing = self.heard.values().filter(|(c, t)| *c != 0 && now - t < SNR_AGE).count();
        let strong = self.heard.values().filter(|(c, t)| *c != 0 && *c >= MIN_CN0 && now - t < SNR_AGE).count();
        let state = if now - self.last_fix < 2.0 * EVERY + 3.0 && self.fixes > 0 {
            "fix"
        } else if hearing > 0 {
            "tracking"
        } else {
            "searching"
        };
        state::status(
            state,
            &[
                ("orbit", json::string(self.tier.name())),
                ("heard", hearing.to_string()),
                ("strong", strong.to_string()),
                ("above", self.view.len().to_string()),
                ("fixes", self.fixes.to_string()),
                ("orbits", self.solve().len().to_string()),
                ("sats", self.sat_list(now, state == "fix")),
                ("time", self.time_json()),
            ],
        );
    }

    /// {"source": "subframes" | "fix" | null, "ahead": the phone's clock less true
    /// time (s) | null, "subframes_ahead": the same by the subframes alone, "synced": the kernel's flag at the start, "set": set this
    /// session, "leap": GPS-UTC from the chip | null}
    fn time_json(&self) -> String {
        let (src, ahead) = match self.time {
            Some((err, src, _)) => (json::string(src), format!("{:.3}", -err)),
            None => ("null".into(), "null".into()),
        };
        // the subframes' own estimate too, to compare (B and L as now)
        let sub = self.tow_med.map_or("null".into(), |m| format!("{:.3}", -(m - self.cal.0 + self.cal.1)));
        format!(
            "{{\"source\": {src}, \"ahead\": {ahead}, \"subframes_ahead\": {sub}, \"synced\": {}, \"set\": {}, \"leap\": {}}}",
            self.synced,
            self.clock_set,
            self.leap.map_or("null".into(), |l| format!("{l}"))
        )
    }

    /// ("ok" | "unhealthy" | None, the broadcast orbit's accuracy in metres):
    /// by the newest orbit of the satellite (chip-decoded GPS and BeiDou carry
    /// the URA index, the orbit file metres; GLONASS none), or the orbit file's
    /// and almanac's health for one with no usable orbit
    fn health_of(&self, k: &Key, tg: f64) -> (Option<&'static str>, Option<f64>) {
        let e = [self.solve(), &self.table]
            .into_iter()
            .filter_map(|t| t.get(k))
            .flat_map(|l| l.iter())
            .filter(|e| e.iode != -1.0)
            .min_by(|a, b| (tg - a.t_toe).abs().total_cmp(&(tg - b.t_toe).abs()));
        let Some(e) = e else {
            return (self.sick.contains(k).then_some("unhealthy"), None);
        };
        let from_chip = self.decoded.contains(&(Rc::as_ptr(e) as usize))
            || self.cache_cr.get(k).is_some_and(|l| l.iter().any(|x| Rc::ptr_eq(x, e)));
        // what the satellite itself says now wins over the file's and the almanac's
        let sick = e.svh != 0.0 || !from_chip && self.sick.contains(k);
        let health = if sick { "unhealthy" } else { "ok" };
        let acc = match k.0 {
            'R' => None,
            _ if from_chip => navsub::ura_m(e.sva),
            _ => (e.sva > 0.0).then_some(e.sva),
        };
        (Some(health), acc)
    }

    /// the satellites above the horizon and those heard, for titan-location-gui:
    /// [{"sv": "G05", "el", "az" (degrees, null if not in the sky view),
    /// "cn0" (dB-Hz, null if not heard in SNR_AGE s), "lock", "used" (in the
    /// fix now), "orbit" (the solver has an ephemeris for it), "health" ("ok",
    /// "unhealthy" or null), "accuracy" (m, null if not known), "msg" (its
    /// special message, or null)}]
    fn sat_list(&self, now: f64, fixing: bool) -> String {
        let tg = util::gps_seconds(util::now());
        let mut keys: BTreeSet<Key> = self.view.keys().copied().collect();
        keys.extend(self.sig.iter().filter(|(_, v)| now - v.1 < SNR_AGE).map(|(k, _)| *k));
        let rows: Vec<String> = keys
            .iter()
            .map(|k| {
                let sky = self.view.get(k);
                let sig = self.sig.get(k).filter(|v| now - v.1 < SNR_AGE);
                let orbit = self
                    .solve()
                    .get(k)
                    .is_some_and(|l| l.iter().any(|e| e.iode != -1.0 && (tg - e.t_toe).abs() < state::EPH_MAX_AGE));
                let deg = |v: Option<f64>| v.map_or("null".to_string(), |x| format!("{}", x.round() as i64));
                let (health, acc) = self.health_of(k, tg);
                format!(
                    "{{\"sv\": \"{}{:02}\", \"el\": {}, \"az\": {}, \"cn0\": {}, \"lock\": {}, \"used\": {}, \"orbit\": {}, \"health\": {}, \"accuracy\": {}, \"msg\": {}}}",
                    k.0,
                    k.1,
                    deg(sky.map(|s| s.0)),
                    deg(sky.map(|s| s.1)),
                    sig.map_or("null".to_string(), |v| v.0.to_string()),
                    sig.is_some_and(|v| v.2),
                    fixing && self.last_used.contains(k),
                    orbit,
                    health.map_or("null".to_string(), json::string),
                    acc.map_or("null".to_string(), |m| format!("{m}")),
                    self.msgs.get(k).map_or("null".to_string(), |m| json::string(m))
                )
            })
            .collect();
        format!("[{}]", rows.join(", "))
    }

    fn send(&self, s: &str) {
        if let Some(sock) = &self.sock {
            let _ = sock.send_to(s.as_bytes(), GPSD);
        }
    }

    /// one line from the probe
    fn on_line(&mut self, line: &str, now: f64) -> Flow {
        self.lines_seen += 1;
        if now - self.reported > 5.0 {
            // the chip is talking, whether or not it hears anyone
            self.reported = now;
            self.report(now);
        }
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() == 4 && (f[1] == "3b" || f[1] == "4b" || f[1] == "2b") {
            match util::parse_hex(f[3]) {
                Some(p) => self.nav_frame(line, f[1], &p),
                None => say("a navigation frame could not be read: ValueError"),
            }
            if self.restart {
                return Flow::Kill;
            }
            return Flow::Go;
        }
        if f.len() != 4 || f[1] != "29" {
            return Flow::Go;
        }
        let (Ok(ms), Some(pl)) = (f[0].parse::<i64>(), util::parse_hex(f[3])) else { return Flow::Go };
        if pl.len() < 27 {
            return Flow::Go;
        }
        let r = meas::record(&pl);
        if let Some(r) = &r {
            if r.cn0 >= TRACK_CN0 {
                self.steer_record(&pl, r, ms, now);
                if let Some(k) = self.identify_aim(r.sat, ms) {
                    self.sig.insert(k, (r.cn0, now, LOCKED.contains(&[pl[6], pl[7]])));
                }
            }
        }
        let r = match r {
            Some(r) if pl[5] == 0xA0 && r.cn0 >= TRACK_CN0 => r,
            _ => {
                let enough = self.tracked >= TRACK_MIN;
                let quiet_for = now - if enough { self.last_tracked } else { self.start };
                if quiet_for > if enough { LOST } else { NO_TRACK } {
                    say(&format!("nothing tracked for {} s with the {} clock", quiet_for as i64, self.clock.name));
                    self.tracked = 0; // the other clock next
                    return Flow::Kill;
                }
                return Flow::Go;
            }
        };
        self.tracked += 1;
        self.last_tracked = now;
        if r.sat.0 != 'G' && !self.has_gnss {
            return Flow::Go;
        }
        // GPS, GLONASS and BeiDou: each batch is one constellation's, with its own clock bias
        let Some(key) = self.identify(r.sat, ms) else { return Flow::Go };
        let t_rec = self.t_start + ms as f64 / 1000.0;
        self.heard.insert(key, (r.cn0, now)); // weak ones too: they're in the sky view
        let status = [pl[6], pl[7]];
        if status == [0x02, 0x61] && r.cn0 >= MIN_CN0 && self.solve().contains_key(&key) {
            // the clock loop: this satellite's Doppler error, against its own first seconds
            let (la, lo) = eph::ecef_latlon(&self.seed);
            let e = eph::nearest(&self.solve()[&key], t_rec).clone();
            if let Ok((pred, _)) = eph::look_any(&e, t_rec, &self.seed, la, lo) {
                let res = (r.doppler - pred) * 1575.42e6 / e.freq;
                let first = self.first_res.entry(key).or_default();
                if first.len() < 6 {
                    first.push(res);
                } else {
                    let m = median(first).unwrap();
                    self.recent_dd.insert(key, (now, res - m));
                }
                let ds: Vec<f64> = self.recent_dd.values().filter(|(t, _)| now - t < 3.0).map(|x| x.1).collect();
                if let Some(m) = median(&ds) {
                    self.drift.now = m;
                    if ds.len() >= DRIFT_MIN_SATS {
                        self.drift.target = m.clamp(-DRIFT_CLAMP, DRIFT_CLAMP);
                    }
                }
                if now - self.last_drift_log > self.cfg.drift_log && !ds.is_empty() {
                    self.last_drift_log = now;
                    let following = self.drift.applied; // as the Python daemon: read before clock_b() slews it
                    let b = self.clock_b(now);
                    say(&format!(
                        "clock: drift {:+.0} Hz from {} satellites (following {:+.0}), B {} Hz, t {:.0} s",
                        self.drift.now,
                        ds.len(),
                        following,
                        b as i64,
                        now - self.start
                    ));
                }
            }
        }
        // once in full lock, the 02 frames take the track form for it (TRACK)
        if LOCKED.contains(&status) || !self.cfg.aim {
            let con = own02::con_byte(key.0);
            let sb = if key.0 == 'R' { r.sat.1 } else { key.1 };
            self.following.insert((con, sb), (now, status == [0x02, 0x61]));
            if self.cfg.aim && key.0 == 'G' {
                if !self.aim.locked.contains(&key) || now - self.aim.seen.get(&key).copied().unwrap_or(now) > AIM_RELOCK {
                    self.aim_credit(key, now);
                }
                self.aim.seen.insert(key, now);
            }
        }
        // Into the fix: with AIM only records in full lock. Bytes 20-25 are the
        // measurement time in 1/128 ms: records share a clock bias only with the
        // same tag; `merged` has each burst's GPS records in one batch, moved to
        // one instant by their tags (the fallback).
        let take = if self.cfg.aim { LOCKED.contains(&status) && r.cn0 >= FIX_CN0 } else { r.cn0 >= MIN_CN0 };
        if take {
            let m = r.codephase as f64 / r.chips as f64 * snapfix::MS;
            let bytes = if self.cfg.aim { pl[20..26].to_vec() } else { pl[20..27].to_vec() };
            let l = self.batches.entry((r.sat.0, bytes, ms.div_euclid(400)), ms);
            if !l.iter().any(|x| x.0 == key) {
                l.push((key, m));
            }
            if self.cfg.aim && r.sat.0 == 'G' {
                let shifted = (m + snapfix::tag_shift(&pl)).rem_euclid(snapfix::MS);
                let l = self.merged.entry((r.sat.0, Vec::new(), ms.div_euclid(400)), ms);
                if !l.iter().any(|x| x.0 == key) {
                    l.push((key, shifted));
                }
            }
        }
        if now - self.last_try < EVERY {
            return Flow::Go;
        }
        self.last_try = now;
        self.report(now);
        if now - self.sky_t > SKY_EVERY {
            let (la, lo) = eph::ecef_latlon(&self.seed);
            self.view = sky(&self.table, t_rec, &self.seed, la, lo);
            self.sky_t = now;
        }
        self.batches.prune(ms, WINDOW * 1000.0);
        self.merged.prune(ms, WINDOW * 1000.0);
        self.try_fix(ms, now);
        Flow::Go
    }

    /// the fix rule over both batchings: a full fix from either before a quick one
    fn try_fix(&mut self, ms: i64, now: f64) {
        let rule = Rule {
            window: WINDOW,
            height: Some(HEIGHT),
            quick: self.trusted,
            clock: self.clock_err,
            motion: true,
            min_batch: self.cfg.min_batch,
            max_dt: self.trusted.then_some(snapfix::MAX_DT),
        };
        let mut got: Option<snapfix::Fix> = None;
        let mut err = None;
        for which in [&self.batches, &self.merged] {
            match snapfix::fix_from(&self.atmo, &which.view(), ms, self.t_start, self.solve(), &self.seed, &rule) {
                Ok(g) => {
                    if g.is_some() && (got.is_none() || g.as_ref().unwrap().kind == Kind::Full) {
                        got = g;
                    }
                }
                Err(e) => {
                    err = Some(e);
                    break;
                }
            }
            if got.as_ref().is_some_and(|g| g.kind == Kind::Full) {
                break;
            }
        }
        if let Some(e) = &err {
            say(&format!("a fix could not be solved: {e}"));
        }
        let took = util::now() - now;
        if self.live && took > SLOW_FIX {
            say(&format!("a fix took {took:.1} s to solve ({} batches)", self.batches.len()));
        }
        if err.is_some() {
            return;
        }
        let Some(fx) = got else {
            self.send(&sky_nmea(&self.view, &self.heard, &BTreeSet::new(), None, now));
            if now - self.last_fix > 60.0 && self.fixes == 0 && ms > 90000 {
                let recent: Vec<snapfix::Set> = self
                    .batches
                    .view()
                    .into_iter()
                    .filter(|(b_ms, l)| ((ms - b_ms) as f64) < WINDOW * 1000.0 && l.len() >= self.cfg.min_batch)
                    .map(|(b_ms, l)| (self.t_start + b_ms as f64 / 1000.0, l.clone()))
                    .collect();
                let names: BTreeSet<String> = recent.iter().flat_map(|(_, l)| l.iter().map(|(k, _)| format!("{}{}", k.0, k.1))).collect();
                say(&format!(
                    "no fix after {} s: {} batches in the window, {} times with 3+ equations, {} satellites counted ({}){}",
                    ms / 1000,
                    recent.len(),
                    snapfix::epochs(&recent),
                    snapfix::counted(&recent),
                    if names.is_empty() { "-".to_string() } else { names.into_iter().collect::<Vec<_>>().join(" ") },
                    if self.trusted { "" } else { "; clock not synced: no quick fix" }
                ));
                self.last_fix = now;
            }
            return;
        };
        let (mut speed, mut course) = (0.0, 0.0);
        if let Some(vel) = fx.vel {
            // moving: the fix is at the newest batch, with its velocity
            let [east, north, _] = snapfix::enu_basis(&fx.rx);
            let ve = east[0] * vel[0] + east[1] * vel[1] + east[2] * vel[2];
            let vn = north[0] * vel[0] + north[1] * vel[1] + north[2] * vel[2];
            speed = ve.hypot(vn);
            course = ve.atan2(vn).to_degrees().rem_euclid(360.0);
        }
        if fx.kind == Kind::Full {
            self.clock_err = fx.dt;
            if self.live {
                self.fix_time(fx.dt);
            }
        }
        let (flat, flon) = eph::ecef_latlon(&fx.rx);
        let h = eph::height(&fx.rx);
        self.seed = fx.rx;
        let nsat = fx.sats.len();
        let mut dop = dops(&self.view, &fx.sats);
        if fx.kind == Kind::Quick {
            // rough: say so in the error estimate
            dop = dop.map(|(p, h, v)| (p * QUICK_DOP, h * QUICK_DOP, v * QUICK_DOP));
        }
        let hdop = dop.map_or(if fx.kind == Kind::Quick { QUICK_DOP } else { 1.0 }, |d| d.1);
        let extra = sky_nmea(&self.view, &self.heard, &fx.sats, dop, now);
        self.send(&fix_nmea(flat, flon, h, nsat, &Utc::from_unix(util::now()), hdop, &extra, speed, course));
        self.fixes += 1;
        self.last_fix = now;
        self.last_used = fx.sats.clone();
        let kind = if fx.kind == Kind::Full { "full" } else { "quick" };
        if self.fixes == 1 {
            say(&format!("first fix {:.0} s into the session ({kind})", ms as f64 / 1000.0));
        }
        if self.fixes % 30 == 1 {
            if fx.kind == Kind::Full {
                self.st.save_position(flat, flon);
            }
            say(&format!(
                "fix {} ({kind}{}): {} satellites, {} batches, residual rms {:.0} m, time error {:+.2} s",
                self.fixes,
                if fx.vel.is_some() { ", moving" } else { "" },
                nsat,
                fx.used,
                fx.rms,
                fx.dt
            ));
        }
        if !self.live {
            self.log.push((ms, fx));
        }
    }

    // ---- the script ----

    /// write the next piece of the script when it's due (the Python daemon's feed thread)
    fn feed(&mut self, fd: &mut Feed, now: f64) {
        if fd.stdin.is_none() || now < fd.next_write {
            return;
        }
        loop {
            let (t_ms, lines) = match fd.pending.take() {
                Some(x) => x,
                None => {
                    let b = self.clock_b(now);
                    let mut f = self.cfg.frame01;
                    // the term the GPS search centres are aimed with (none on the uncalibrated clock)
                    f.term = self.aimed().then(|| self.aim_common(now) as i64);
                    fd.cycles.frame01 = f;
                    fd.cycles.next(Some(b))
                }
            };
            if t_ms as f64 >= (fd.k + 1) as f64 * CHUNK * 1000.0 {
                let (off, window) = self.aim_now(now);
                let aim = own02::Aim {
                    offset: self.aim_common(now),
                    clock_ppm: self.clock.ppm,
                    tracked: self.cfg.track.then(|| {
                        self.following.iter().filter(|(_, (t, _))| now - t < TRACK_AGE).map(|(k, (_, l))| (*k, *l)).collect()
                    }),
                    gps_window: window,
                    gps_offset: Some(pyround(off)),
                    gps_hold: self.aim_hold(now),
                    per_sat: self.steer_now(now),
                };
                let (la, lo) = (self.lat, self.lon);
                let piece = own02::regenerate(&fd.buf, &self.table, &self.rx, la, lo, self.t_start, &aim, &mut fd.cache);
                let (out, up) = match piece {
                    Ok((out, _, up)) => (out, up),
                    Err(e) => {
                        // a piece that can't be made ends the session
                        say(&format!("the session's script failed: {e}"));
                        fd.stdin = None;
                        return;
                    }
                };
                if fd.k == 0 {
                    say(&format!(
                        "session: {} clock, {} satellites to search{}",
                        self.clock.name,
                        up,
                        match self.tier {
                            Tier::Search => ", aimed with old orbits",
                            Tier::Almanac => ", aimed with the almanac",
                            Tier::Fresh => "",
                        }
                    ));
                }
                let text = out.join("\n") + "\n";
                let ok = fd.stdin.as_mut().is_some_and(|s| s.write_all(text.as_bytes()).and_then(|_| s.flush()).is_ok());
                fd.buf.clear();
                fd.k += 1;
                if !ok || t_ms as f64 > SESSION_MAX * 1000.0 {
                    fd.stdin = None; // the probe ends at the end of its script
                    return;
                }
                fd.pending = Some((t_ms, lines));
                fd.next_write = self.start + fd.k as f64 * CHUNK - LEAD;
                return;
            }
            fd.buf.extend(lines);
        }
    }
}

enum Ev {
    Line(String),
    End,
    Orbits(Result<std::collections::BTreeMap<Key, Vec<Eph>>, String>),
}

/// one probe session with the clock frame of `clock`; returns (lines from
/// the chip, fixes, tracked records) when it ends. With tier Search its
/// orbits only aim the receiver: fixes wait for what the chip decodes.
/// one session; its lines from the chip, fixes, tracked records, and whether it ended because
/// no app wanted positions any more
fn session(cfg: &Config, st: &State, eph: Table, tier: Tier, lat: f64, lon: f64, sock: &UdpSocket, clock: &'static Clock, iono: Option<[f64; 8]>, demand: &mut demand::Demand) -> (u64, u64, u64, bool) {
    let start = now();
    let mut s = Sess::new(cfg, st, eph, tier, lat, lon, clock, start, true);
    s.sock = sock.try_clone().ok();
    s.atmo.iono = iono;
    s.trusted = clock_synced();
    s.synced = s.trusted;
    let spawned = Command::new(&cfg.probe)
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn();
    let mut child = match spawned {
        Ok(c) => c,
        Err(e) => {
            say(&format!("session failed: {}: {}", cfg.probe, e.kind()));
            return (0, 0, 0, false);
        }
    };
    state::status("starting", &[("orbit", json::string(tier.name()))]);
    // TITAN_GNSS_RECORD=DIR keeps the probe's lines there (a "start" line
    // first) to replay. They say where the phone was: off unless asked.
    let mut rec = cfg.record.as_ref().and_then(|dir| {
        let mut f = std::fs::File::create(format!("{dir}/session-{}.log", start as i64)).ok()?;
        let u = Utc::from_unix(start);
        writeln!(f, "start {:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:06}", u.year, u.month, u.day, u.hour, u.minute, u.second, u.micro).ok()?;
        Some(f)
    });
    let (tx, rx) = mpsc::channel::<Ev>();
    let stdout = child.stdout.take().unwrap();
    let txo = tx.clone();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if txo.send(Ev::Line(line)).is_err() {
                break;
            }
        }
        let _ = txo.send(Ev::End);
    });
    // its stderr is read as it comes, so a full pipe can't stop it
    let tail = Arc::new(Mutex::new(VecDeque::<String>::new()));
    let stderr = child.stderr.take().unwrap();
    let tail2 = tail.clone();
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines() {
            let Ok(line) = line else { break };
            let mut t = tail2.lock().unwrap();
            t.push_back(line);
            if t.len() > 20 {
                t.pop_front();
            }
        }
    });
    let mut fd = Feed {
        cycles: session::Cycles::new(clock),
        pending: None,
        buf: Vec::new(),
        k: 0,
        stdin: child.stdin.take(),
        next_write: start,
        cache: own02::Cache::default(),
    };
    let refresh = s.gnss_some && !tier.aim_only();
    let mut next_refresh = start + REFRESH_EVERY;
    let mut fetching = false;
    let mut alive = start;
    let mut idle = false;
    let mut next_demand = start + 5.0;
    loop {
        let t = now();
        s.feed(&mut fd, t);
        if t >= next_demand {
            next_demand = t + 5.0;
            if demand.done(t) {
                say(&format!("no app has wanted a position for {} s: the receiver rests", demand::IDLE_GRACE as i64));
                kill_group(&child);
                idle = true;
                break;
            }
        }
        // nothing from the chip for SILENCE s ends the session, or this would wait for ever
        if t - alive > SILENCE {
            say(&format!("nothing from the chip for {} s: starting over", SILENCE as i64));
            kill_group(&child);
            alive = f64::INFINITY;
        }
        if refresh && !fetching && t >= next_refresh {
            // new orbits into the running session's table, when the file gets old
            let path = st.path("brdc.rnx");
            if state::mtime(&path).map_or(true, |m| t - m >= state::EPH_REFRESH) {
                fetching = true;
                let txr = tx.clone();
                std::thread::spawn(move || {
                    let r = if state::fetch_orbits(&path) {
                        std::fs::read(&path).map_err(|e| e.kind().to_string()).and_then(|b| eph::parse(&String::from_utf8_lossy(&b), false))
                    } else {
                        Ok(Default::default())
                    };
                    let _ = txr.send(Ev::Orbits(r));
                });
            } else {
                next_refresh = t + REFRESH_EVERY;
            }
        }
        let wait = if fd.stdin.is_some() { (fd.next_write - t).clamp(0.0, 0.5) } else { 0.5 };
        let ev = match rx.recv_timeout(Duration::from_secs_f64(wait)) {
            Ok(ev) => ev,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(_) => break,
        };
        match ev {
            Ev::End => break,
            Ev::Orbits(r) => {
                fetching = false;
                next_refresh = now() + REFRESH_EVERY;
                match r {
                    Ok(p) => {
                        for (key, l) in state::to_table(p) {
                            for e in l {
                                eph::add_same(&mut s.table, key, &e);
                            }
                        }
                    }
                    Err(e) => say(&format!("orbits could not be renewed: {e}")),
                }
            }
            Ev::Line(line) => {
                let t = now();
                if alive.is_finite() {
                    alive = t;
                }
                if let Some(f) = rec.as_mut() {
                    let _ = writeln!(f, "{line}");
                }
                if let Flow::Kill = s.on_line(&line, t) {
                    kill_group(&child);
                    break;
                }
            }
        }
    }
    fd.stdin = None;
    let _ = child.wait();
    for l in tail.lock().unwrap().iter() {
        if ["giving up", "not acknowledged", "is Location off", "read:", "write:"].iter().any(|k| l.contains(k)) {
            say(&format!("probe: {}", l.trim()));
        }
    }
    if s.fixes > 0 {
        let (flat, flon) = eph::ecef_latlon(&s.seed);
        st.save_position(flat, flon);
    }
    if cfg.aim_learn && s.aim.credits.len() >= AIM_MIN {
        st.save_aim(clock.name, s.aim.c);
    }
    say(&format!("session ended ({} fixes, GPS term {:+.0} Hz)", s.fixes, s.aim.c));
    (s.lines_seen, s.fixes, s.tracked, idle)
}

/// wait until REST s after the last session closed the receiver (this
/// daemon's or the one before a restart)
fn rested() {
    let Some(m) = state::mtime(state::CLOSED) else { return };
    let wait = m + REST - now();
    if wait > 0.0 && wait <= REST {
        std::thread::sleep(Duration::from_secs_f64(wait));
    }
}

fn closed() {
    let _ = std::fs::File::create(state::CLOSED);
}

fn release_wake_lock() {
    let _ = std::fs::write("/sys/power/wake_unlock", WAKE_LOCK);
}

fn pkill_probe(probe: &str) {
    let name: String = probe.rsplit('/').next().unwrap_or(probe).chars().take(15).collect();
    let _ = Command::new("pkill").args(["-x", &name]).stdout(Stdio::null()).stderr(Stdio::null()).status();
}

/// whether the wakelock is wanted: during a session, not while the receiver rests
static AWAKE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn take_wake_lock() -> bool {
    match std::fs::write("/sys/power/wake_lock", format!("{WAKE_LOCK} {}", WAKE_HOLD * 1_000_000_000)) {
        Ok(()) => true,
        Err(e) => {
            say(&format!("wake_lock: {e}"));
            false
        }
    }
}

/// hold the wakelock (a session) or let it go (the receiver rests); true if that changed
fn awake(on: bool) -> bool {
    let was = AWAKE.swap(on, std::sync::atomic::Ordering::SeqCst);
    if on {
        take_wake_lock();
    } else if was {
        release_wake_lock();
    }
    was != on
}

/// renew the wakelock while a session wants it, until the daemon exits
fn keep_awake() {
    loop {
        if AWAKE.load(std::sync::atomic::Ordering::SeqCst) && !take_wake_lock() {
            return;
        }
        std::thread::sleep(Duration::from_secs(WAKE_HOLD / 3));
    }
}

fn daemon() -> ExitCode {
    let cfg = Config::from_env();
    let st = State { dir: cfg.state.clone() };
    let _ = std::fs::create_dir_all(&st.dir);
    // SIGTERM and SIGINT are taken on a thread of their own: the probe goes,
    // the receiver is marked closed, the wakelock released, the status removed
    unsafe {
        let mut set = SigSet([0; 16]);
        sigemptyset(&mut set);
        sigaddset(&mut set, SIGTERM);
        sigaddset(&mut set, SIGINT);
        pthread_sigmask(SIG_BLOCK, &set, std::ptr::null_mut());
    }
    let probe = cfg.probe.clone();
    std::thread::spawn(move || {
        let mut set = SigSet([0; 16]);
        let mut sig = 0;
        unsafe {
            sigemptyset(&mut set);
            sigaddset(&mut set, SIGTERM);
            sigaddset(&mut set, SIGINT);
            sigwait(&set, &mut sig);
        }
        pkill_probe(&probe);
        closed();
        release_wake_lock();
        let _ = std::fs::remove_file(state::STATUS);
        std::process::exit(0);
    });
    std::thread::spawn(keep_awake);
    let iono = st.load_iono();
    let sock = UdpSocket::bind("0.0.0.0:0").expect("udp socket");
    let mut clock = st.load_clock();
    let mut quiet = 0u32; // sessions in a row that tracked nothing
    let mut dead = 0u32; // sessions in a row the chip did not answer
    let mut demand = demand::Demand::new(cfg.always, now());
    loop {
        if now() < EARLIEST {
            // everything here is computed from the time
            say("the clock has not been set: waiting");
            state::status("no-clock", &[]);
            std::thread::sleep(Duration::from_secs(30));
            continue;
        }
        // on demand: nothing wants positions, so the receiver rests and the phone may sleep
        if !demand.wanted(now()) {
            if awake(false) {
                say("no app wants a position: the receiver rests");
            }
            state::status("idle", &[]);
            std::thread::sleep(Duration::from_secs(2));
            continue;
        }
        if awake(true) {
            say("an app wants a position: starting");
        }
        // the seed: the last fix, or the cells' estimate when there is none or the phone may
        // have moved far since (only asked when the fix is over an hour old)
        let fix = st.position();
        let fix_age = state::mtime(&st.path("position")).map_or(f64::INFINITY, |m| now() - m);
        let cell = if fix.is_none() || fix_age > 3600.0 { demand::fresh_cell(now()) } else { None };
        let Some(seed) = demand::choose(fix, cell) else {
            say(&format!("no {}/position and no estimate from the cell towers (within some tens of km): waiting", st.dir));
            state::status("no-position", &[]);
            std::thread::sleep(Duration::from_secs(60));
            continue;
        };
        if let demand::Seed::Cells(_, acc) = seed {
            say(&format!(
                "{}: starting from the cell towers (to about {:.0} km)",
                if fix.is_some() { "the phone moved far from the last fix" } else { "no fix yet" },
                (acc / 1000.0).max(1.0)
            ));
        }
        let (lat, lon) = seed.at();
        let Some((eph, tier)) = st.ephemeris().filter(|(e, _)| !e.is_empty()) else {
            say("no usable ephemeris (offline?): waiting");
            state::status("no-orbits", &[]);
            std::thread::sleep(Duration::from_secs(60));
            continue;
        };
        rested();
        // the iono file may have been renewed by the last session
        let iono = st.load_iono().or(iono);
        let (lines, _fixes, tracked, idle) = session(&cfg, &st, eph, tier, lat, lon, &sock, session::clock(clock).unwrap(), iono, &mut demand);
        pkill_probe(&cfg.probe);
        closed();
        if idle {
            // no app wants positions any more: not a failed session, no pause
            continue;
        }
        if tracked >= TRACK_MIN {
            if clock != st.load_clock() {
                st.save_clock(clock);
            }
            quiet = 0;
        } else if lines > 0 {
            // the chip ran and tracked nothing: once more (some sessions never
            // measure), then the other clock, two sessions each
            quiet += 1;
            if quiet % 2 == 0 {
                let i = session::CLOCKS.iter().position(|c| c.name == clock).unwrap_or(0);
                clock = session::CLOCKS[(i + 1) % session::CLOCKS.len()].name;
            }
        }
        // a session that heard nothing: the chip needs longer, and must not be
        // hammered; sessions that track nothing with either clock: longer pauses too
        dead = if lines == 0 { dead + 1 } else { 0 };
        let gap = if dead > 0 {
            (RETRY * 2f64.powi(dead as i32 - 1)).min(GAP_MAX)
        } else {
            (GAP * 2f64.powi(quiet.max(1) as i32 - 1)).min(GAP_MAX)
        };
        state::status("restarting", &[("wait", json::num(gap)), ("chip_answered", (lines > 0).to_string())]);
        std::thread::sleep(Duration::from_secs_f64(gap));
    }
}

/// The session's record handling over a recorded probe log (a "start ISO"
/// line first, as TITAN_GNSS_RECORD writes), with the log's own times for the
/// clock and the clock taken as synchronised; the fixes go to OUT as JSON
/// lines {"ms", "kind", "x", "y", "z", "used", "rms", "dt", "sats"}. OUT says
/// where the phone was: keep it local.
fn replay(args: &[String]) -> ExitCode {
    if args.len() < 4 {
        eprintln!("usage: titan-gnss-open replay LOG BRDC POSITION OUT [STATE]");
        return ExitCode::from(2);
    }
    let cfg = Config::from_env();
    let dir = args.get(4).cloned().unwrap_or_else(|| std::env::temp_dir().join(format!("titan-gnss-replay-{}", std::process::id())).to_string_lossy().into());
    let _ = std::fs::create_dir_all(&dir);
    let st = State { dir: dir.clone() };
    if std::fs::copy(&args[1], st.path("brdc.rnx")).is_err() {
        eprintln!("replay: can't copy {}", args[1]);
        return ExitCode::FAILURE;
    }
    let text = std::fs::read_to_string(&args[0]).unwrap_or_default();
    let mut lines = text.lines();
    let Some(start) = lines.next().and_then(|l| l.strip_prefix("start ")).and_then(parse_iso) else {
        eprintln!("replay: the log has no start line");
        return ExitCode::FAILURE;
    };
    let pos = std::fs::read_to_string(&args[2]).unwrap_or_default();
    let p: Vec<f64> = pos.split_whitespace().take(2).filter_map(|x| x.parse().ok()).collect();
    if p.len() != 2 {
        eprintln!("replay: no position");
        return ExitCode::FAILURE;
    }
    let eph = eph::load(&st.path("brdc.rnx"), true).unwrap_or_default();
    let mut s = Sess::new(&cfg, &st, eph, Tier::Fresh, p[0], p[1], session::clock("modem").unwrap(), start, false);
    s.trusted = true;
    let t0 = std::time::Instant::now();
    let mut clock = start;
    for line in lines {
        if let Some(ms) = line.split_whitespace().next().and_then(|x| x.parse::<i64>().ok()) {
            clock = start + ms as f64 / 1000.0;
        }
        if let Flow::Kill = s.on_line(line, clock) {
            break;
        }
    }
    let mut out = String::new();
    for (ms, f) in &s.log {
        out += &format!(
            "{{\"ms\": {ms}, \"kind\": \"{}\", \"x\": {:?}, \"y\": {:?}, \"z\": {:?}, \"used\": {}, \"rms\": {:?}, \"dt\": {:?}, \"sats\": {}}}\n",
            if f.kind == Kind::Full { "full" } else { "quick" },
            f.rx[0],
            f.rx[1],
            f.rx[2],
            f.used,
            f.rms,
            f.dt,
            f.sats.len()
        );
    }
    if std::fs::write(&args[3], out).is_err() {
        eprintln!("replay: can't write {}", args[3]);
        return ExitCode::FAILURE;
    }
    eprintln!("replay: {} lines, {} fixes, {:.2} s", s.lines_seen, s.log.len(), t0.elapsed().as_secs_f64());
    if args.get(4).is_none() {
        let _ = std::fs::remove_dir_all(&dir);
    }
    ExitCode::SUCCESS
}

/// "YYYY-MM-DDTHH:MM:SS[.ffffff]" (UTC) to Unix seconds
fn parse_iso(s: &str) -> Option<f64> {
    let (date, time) = s.trim().split_once('T')?;
    let d: Vec<i64> = date.split('-').map(|x| x.parse().ok()).collect::<Option<_>>()?;
    let (hms, frac) = time.split_once('.').unwrap_or((time, "0"));
    let t: Vec<i64> = hms.split(':').map(|x| x.parse().ok()).collect::<Option<_>>()?;
    if d.len() != 3 || t.len() != 3 {
        return None;
    }
    let f: f64 = format!("0.{frac}").parse().ok()?;
    Some(Utc { year: d[0], month: d[1], day: d[2], hour: t[0], minute: t[1], second: t[2], micro: 0 }.unix() + f)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(|s| s.as_str()) == Some("replay") {
        return replay(&args[2..]);
    }
    daemon()
}

#[cfg(test)]
mod tests;
