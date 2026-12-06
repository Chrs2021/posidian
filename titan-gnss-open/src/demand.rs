//! When the receiver runs, and where a session starts from.
//!
//! **On demand.** "Location on" means apps may have a position, not that the receiver runs all
//! the time: a session runs while some app is connected to gpsd (its TCP port, 2947: the
//! Location app, Maps, Compass, titan-ims for an emergency call), or while HOLD exists (tools
//! that want the receiver without a gpsd client), and ends IDLE_GRACE s after the last one
//! went. Between sessions the daemon holds no wakelock, so the phone sleeps. TITAN_GNSS_ALWAYS=1
//! keeps the old behaviour (a session all the time).
//!
//! **The seed.** A session's search is aimed from a position within some tens of km. The last
//! fix (STATE/position) is the best one, unless the phone has moved far since: then the
//! coarse position from the cells the modem hears (titan-cellloc, CELLLOC) is used instead,
//! and with no fix at all too. A cell estimate older than CELL_FRESH is renewed first
//! (`titan-cellloc` once, offline from the tower database on the phone).
//!
//! Positions are compared by distance; none is logged.

use crate::json;
use std::process::{Command, Stdio};

/// gpsd's port: an established connection to it is an app that wants positions
pub const GPSD_PORT: u16 = 2947;
/// while this file exists the receiver runs without a client
pub const HOLD: &str = "/run/titan-gnss-open.hold";
/// s after the last client went that the session ends (an app switch or a short screen-off
/// doesn't restart the receiver)
pub const IDLE_GRACE: f64 = 120.0;
/// titan-cellloc's estimate: {"time", "lat", "lon", "accuracy" (m), ...}
pub const CELLLOC: &str = "/run/titan-cellloc.json";
pub const CELLLOC_BIN: &str = "/usr/local/sbin/titan-cellloc";
/// s: a cell estimate younger than this is used as it is
pub const CELL_FRESH: f64 = 1800.0;
/// m: the last fix stays the seed unless the cell estimate is further than this from it (or
/// three times its accuracy, if that's more)
pub const MOVED: f64 = 30_000.0;

/// established TCP connections to `port` in /proc/net/tcp and tcp6 (each once: the server's end)
pub fn clients(port: u16) -> usize {
    ["/proc/net/tcp", "/proc/net/tcp6"].iter().map(|f| std::fs::read_to_string(f).map(|t| count(&t, port)).unwrap_or(0)).sum()
}

/// in a /proc/net/tcp table: lines whose local port is `port` and state ESTABLISHED (01)
pub fn count(table: &str, port: u16) -> usize {
    let want = format!(":{port:04X}");
    table
        .lines()
        .skip(1)
        .filter(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            f.len() > 3 && f[1].ends_with(&want) && f[3] == "01"
        })
        .count()
}

pub struct Demand {
    always: bool,
    /// when an app (or HOLD) last wanted positions
    pub last: f64,
}

impl Demand {
    pub fn new(always: bool, now: f64) -> Demand {
        Demand { always, last: now }
    }

    /// does anything want positions now (and note when it last did)
    pub fn wanted(&mut self, now: f64) -> bool {
        let w = self.always || std::path::Path::new(HOLD).exists() || clients(GPSD_PORT) > 0;
        if w {
            self.last = now;
        }
        w
    }

    /// a running session should end: nothing has wanted positions for IDLE_GRACE
    pub fn done(&mut self, now: f64) -> bool {
        !self.wanted(now) && now - self.last >= IDLE_GRACE
    }
}

/// a coarse position: where, how good (m), and how old (s)
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cell {
    pub lat: f64,
    pub lon: f64,
    pub accuracy: f64,
    pub time: f64,
}

pub fn parse_cell(text: &str) -> Option<Cell> {
    let v = json::parse(text).ok()?;
    let n = |k: &str| v.get(k).and_then(|x| x.num());
    let c = Cell { lat: n("lat")?, lon: n("lon")?, accuracy: n("accuracy").unwrap_or(5000.0), time: n("time").unwrap_or(0.0) };
    (c.lat.abs() <= 90.0 && c.lon.abs() <= 180.0 && !(c.lat == 0.0 && c.lon == 0.0)).then_some(c)
}

pub fn read_cell() -> Option<Cell> {
    parse_cell(&std::fs::read_to_string(CELLLOC).ok()?)
}

/// a fresh cell estimate: the one there if young enough, else one made now (at most 30 s)
pub fn fresh_cell(now: f64) -> Option<Cell> {
    if let Some(c) = read_cell().filter(|c| now - c.time < CELL_FRESH) {
        return Some(c);
    }
    let child = Command::new(CELLLOC_BIN).stdout(Stdio::null()).stderr(Stdio::null()).spawn().ok()?;
    let pid = child.id();
    let waiter = std::thread::spawn(move || {
        let mut child = child;
        child.wait()
    });
    let start = std::time::Instant::now();
    while !waiter.is_finished() && start.elapsed().as_secs() < 30 {
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    if !waiter.is_finished() {
        let _ = Command::new("kill").arg(pid.to_string()).status();
    }
    let _ = waiter.join();
    read_cell().filter(|c| now - c.time < CELL_FRESH)
}

/// m between two positions (haversine)
pub fn distance(a: (f64, f64), b: (f64, f64)) -> f64 {
    let (la1, lo1, la2, lo2) = (a.0.to_radians(), a.1.to_radians(), b.0.to_radians(), b.1.to_radians());
    let h = ((la2 - la1) / 2.0).sin().powi(2) + la1.cos() * la2.cos() * ((lo2 - lo1) / 2.0).sin().powi(2);
    2.0 * 6_371_000.0 * h.sqrt().asin()
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Seed {
    /// the last fix
    Fix((f64, f64)),
    /// the cell estimate: there was no fix, or the phone moved far from it
    Cells((f64, f64), f64),
}

impl Seed {
    pub fn at(&self) -> (f64, f64) {
        match *self {
            Seed::Fix(p) | Seed::Cells(p, _) => p,
        }
    }
}

/// where a session starts from
pub fn choose(fix: Option<(f64, f64)>, cell: Option<Cell>) -> Option<Seed> {
    match (fix, cell) {
        (None, None) => None,
        (Some(f), None) => Some(Seed::Fix(f)),
        (None, Some(c)) => Some(Seed::Cells((c.lat, c.lon), c.accuracy)),
        (Some(f), Some(c)) => {
            if distance(f, (c.lat, c.lon)) > MOVED.max(3.0 * c.accuracy) {
                Some(Seed::Cells((c.lat, c.lon), c.accuracy))
            } else {
                Some(Seed::Fix(f))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_clients() {
        // a listener, two clients' server ends (v4 and the v6 table's form), a client's own end,
        // and a closing one
        let t = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n   0: 0100007F:0B83 00000000:0000 0A 00000000:00000000 00:00000000 00000000   111        0 1 1\n   1: 0100007F:0B83 0100007F:D4F2 01 00000000:00000000 00:00000000 00000000   111        0 2 1\n   2: 0100007F:D4F2 0100007F:0B83 01 00000000:00000000 00:00000000 00000000     0        0 3 1\n   3: 0100007F:0B83 0100007F:D500 08 00000000:00000000 00:00000000 00000000   111        0 4 1\n";
        assert_eq!(count(t, GPSD_PORT), 1);
        let t6 = "  sl  local_address remote_address st\n   0: 00000000000000000000000001000000:0B83 00000000000000000000000001000000:9C40 01 0 0 0\n";
        assert_eq!(count(t6, GPSD_PORT), 1);
    }

    #[test]
    fn idle_grace() {
        let mut d = Demand { always: false, last: 1000.0 };
        // no client here in the test (port 2947 isn't served): done only after the grace
        assert!(!d.done(1000.0 + IDLE_GRACE - 1.0) || clients(GPSD_PORT) > 0);
        let mut a = Demand::new(true, 0.0);
        assert!(a.wanted(5.0) && !a.done(10_000.0));
    }

    #[test]
    fn seeds() {
        let home = (40.0, -75.0);
        let near = Cell { lat: 40.05, lon: -75.02, accuracy: 2000.0, time: 0.0 };
        let far = Cell { lat: 34.0, lon: -118.0, accuracy: 3000.0, time: 0.0 };
        let vague = Cell { lat: 40.3, lon: -75.0, accuracy: 20_000.0, time: 0.0 };
        assert_eq!(choose(Some(home), None), Some(Seed::Fix(home)));
        assert_eq!(choose(Some(home), Some(near)), Some(Seed::Fix(home)));
        assert_eq!(choose(Some(home), Some(far)), Some(Seed::Cells((34.0, -118.0), 3000.0)));
        // 33 km off, but the estimate is only good to 20 km: the fix stays
        assert_eq!(choose(Some(home), Some(vague)), Some(Seed::Fix(home)));
        assert_eq!(choose(None, Some(near)).map(|s| s.at()), Some((40.05, -75.02)));
        assert_eq!(choose(None, None), None);
        assert!((distance((0.0, 0.0), (0.0, 1.0)) - 111_195.0).abs() < 10.0);
    }

    #[test]
    fn cell_file() {
        let c = parse_cell(r#"{"time":1795180000,"lat":40.5,"lon":-74.25,"accuracy":1500,"cells_used":3,"cells_seen":5,"source":"db"}"#).unwrap();
        assert_eq!((c.lat, c.lon, c.accuracy, c.time), (40.5, -74.25, 1500.0, 1795180000.0));
        assert!(parse_cell(r#"{"lat":0,"lon":0}"#).is_none());
        assert!(parse_cell("not json").is_none());
    }
}
