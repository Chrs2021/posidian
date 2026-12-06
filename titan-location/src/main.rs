//! titan-location-gui: the Titan Pocket's Location app, on titan-ui (the Rust
//! port of the Python app in the overlay, which is no longer kept in step).
//!
//! A switch for the GPS receiver (titan-location on/off: titan-gnss-open by
//! default, or MediaTek's libmnl engine; off by default because it drains
//! the battery), its live state and fix from gpsd (TPV), and the satellites
//! overhead with what each is doing. With titan-gnss-open the list comes
//! from its status file (/run/titan-gnss-open.status, "sats": in the fix,
//! locked, heard, whether its orbit is known yet); with the libmnl engine
//! from gpsd's SKY reports (in the fix, heard, not heard).
//!
//! Above the list, a sky plot (north up, east right, rings at 0, 30 and 60
//! degrees elevation) with each satellite as a dot in its state's colour, over
//! a map of where the sky is open or blocked: 30-degree sectors in three
//! bands, shaded by how often the satellites passing through were heard and
//! how strongly, built up while the app is open. The Phone clock row is
//! titan-gnss-open's "time": the phone's clock against the satellites'.
//!
//! A second switch shows altitude, speed and accuracy in feet, mph and miles
//! instead of metres, km/h and km (2026-11-23); the choice is kept in
//! $XDG_CONFIG_HOME/titan-location/units ("imperial" or "metric"). The
//! satellites' orbit accuracy stays in metres, as broadcast.
//!
//! TITAN_LOCATION_MASK=1 shows "(masked)" for latitude and longitude, and
//! TITAN_LOCATION_STATUS=FILE reads a made-up status instead of the daemon's,
//! for screenshots in tests (a real sky plot at a known time says roughly
//! where the phone is).

use gtk::prelude::*;
use gtk::{gio, glib, pango};
use serde_json::Value;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Instant,
};
use titan_ui::{
    app,
    check::WaterCheck,
    frame::{self, AppWindow},
    theme, water,
};

const TITAN_LOCATION: &str = "/usr/local/bin/titan-location";
/// what titan-gnss-open is really doing (never a position)
const STATUS: &str = "/run/titan-gnss-open.status";
const SEARCHING: &str = "Searching for satellites…";
/// titan-cellloc's coarse position from the cell towers (shown while there is no GPS fix)
const CELLLOC: &str = "/run/titan-cellloc.json";
/// s: an older cell estimate isn't shown
const CELL_FRESH: f64 = 1800.0;

/// the cells' estimate, if recent: (lat, lon, accuracy in m)
fn cell_estimate() -> Option<(f64, f64, f64)> {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(CELLLOC).ok()?).ok()?;
    let n = |k: &str| v.get(k).and_then(Value::as_f64);
    let (lat, lon) = (n("lat")?, n("lon")?);
    if unix_now() - n("time").unwrap_or(0.0) > CELL_FRESH || (lat == 0.0 && lon == 0.0) {
        return None;
    }
    Some((lat, lon, n("accuracy").unwrap_or(5000.0)))
}
const GPSD: (&str, u16) = ("127.0.0.1", 2947);
/// s: a status file older than this is from a daemon that's gone
const STATUS_STALE: f64 = 30.0;
/// sky map: sectors around, bands up (0-30, 30-60, 60-90 degrees)
const SECTORS: usize = 12;
const BANDS: usize = 3;
/// samples a sector needs before it is shaded
const MAP_MIN: u32 = 3;
const PLOT: i32 = 520;

const CSS: &str = "
.big { font-size: 26px; font-weight: bold; }
.ok { color: #7BE07B; }
.wait { color: #FFD24A; }
.off { color: rgba(255, 255, 255, 0.78); }
.key { font-size: 18px; color: rgba(255, 255, 255, 0.78); }
.val { font-family: monospace; font-size: 20px; }
.hint { font-size: 17px; color: rgba(255, 255, 255, 0.78); }
.sv { font-size: 20px; font-weight: bold; }
.svsys { font-size: 15px; color: rgba(255, 255, 255, 0.70); }
.svstate { font-size: 18px; }
.svdetail { font-family: monospace; font-size: 16px; color: rgba(255, 255, 255, 0.78); }
.used { color: #7BE07B; }
.locked { color: #7FD8FF; }
.reading { color: #FFD24A; }
.heard { color: rgba(255, 255, 255, 0.88); }
.quiet { color: rgba(255, 255, 255, 0.55); }
.summary { font-size: 17px; color: rgba(255, 255, 255, 0.85); }
.legend { font-size: 16px; color: rgba(255, 255, 255, 0.85); }
.svhealth { font-size: 16px; }
.good { color: rgba(170, 235, 170, 0.85); }
.bad { color: #FF6B7A; }
.svmsg { font-size: 16px; font-style: italic; color: #FFD9A0; }
";

/// One satellite in the list
#[derive(Clone, Debug, PartialEq)]
struct Sat {
    /// 'G', 'R', 'C' (or another gpsd system letter)
    sys: char,
    /// PRN, or GLONASS slot
    num: i64,
    el: Option<i64>,
    az: Option<i64>,
    cn0: Option<i64>,
    /// (what it's doing, css)
    state: (&'static str, &'static str),
    /// for the order: in the fix, locked, heard, not heard
    rank: u8,
    /// Some(true) healthy, Some(false) unhealthy, None not known
    healthy: Option<bool>,
    /// the broadcast orbit's accuracy, m
    accuracy: Option<f64>,
    /// its special message
    msg: Option<String>,
}

fn system_name(sys: char) -> &'static str {
    match sys {
        'G' => "GPS",
        'R' => "GLONASS",
        'C' => "BeiDou",
        'E' => "Galileo",
        'J' => "QZSS",
        'S' => "SBAS",
        _ => "Other",
    }
}

fn int(v: &Value) -> Option<i64> {
    v.as_f64().map(|x| x.round() as i64)
}

/// How the sky looked in one sector: (samples heard, their C/N0 sum,
/// samples of a satellite there that was overhead and not heard)
#[derive(Clone, Copy, Default, Debug, PartialEq)]
struct Sector {
    heard: u32,
    cn0: u32,
    quiet: u32,
}

#[derive(Default)]
struct SkyMap {
    cells: [[Sector; SECTORS]; BANDS],
}

impl SkyMap {
    fn cell(el: i64, az: i64) -> Option<(usize, usize)> {
        if !(0..=90).contains(&el) {
            return None;
        }
        let band = ((el as usize) * BANDS / 90).min(BANDS - 1);
        let sector = (az.rem_euclid(360) as usize * SECTORS / 360) % SECTORS;
        Some((band, sector))
    }

    fn add(&mut self, sats: &[Sat]) {
        for s in sats {
            let (Some(el), Some(az)) = (s.el, s.az) else { continue };
            // near the horizon a satellite is often just too low: no say about the view
            if el < 5 {
                continue;
            }
            let Some((b, k)) = SkyMap::cell(el, az) else { continue };
            let c = &mut self.cells[b][k];
            match s.cn0 {
                Some(v) => {
                    c.heard += 1;
                    c.cn0 += v.max(0) as u32;
                }
                None => c.quiet += 1,
            }
        }
    }

    /// (r, g, b, a) for a sector, or None while it has too few samples
    fn shade(c: &Sector) -> Option<(f64, f64, f64, f64)> {
        let n = c.heard + c.quiet;
        if n < MAP_MIN {
            return None;
        }
        let frac = c.heard as f64 / n as f64;
        let mean = if c.heard > 0 { c.cn0 as f64 / c.heard as f64 } else { 0.0 };
        Some(if frac >= 0.7 && mean >= 30.0 {
            (0.48, 0.88, 0.48, 0.38) // open
        } else if frac >= 0.5 && mean >= 22.0 {
            (0.85, 0.88, 0.35, 0.34) // partly
        } else if frac >= 0.3 {
            (1.0, 0.62, 0.25, 0.34) // poor
        } else {
            (1.0, 0.35, 0.40, 0.40) // blocked
        })
    }
}

/// the dot colour of a state's css class
fn state_rgba(css: &str) -> (f64, f64, f64, f64) {
    match css {
        "used" => (0.48, 0.88, 0.48, 1.0),
        "locked" => (0.50, 0.85, 1.0, 1.0),
        "reading" => (1.0, 0.82, 0.29, 1.0),
        "heard" => (1.0, 1.0, 1.0, 0.88),
        _ => (1.0, 1.0, 1.0, 0.50),
    }
}

/// (x, y) on a plot of radius r centred at (cx, cy): north up, east right
fn sky_xy(el: f64, az: f64, cx: f64, cy: f64, r: f64) -> (f64, f64) {
    let d = r * (90.0 - el.clamp(0.0, 90.0)) / 90.0;
    let a = az.to_radians();
    (cx + d * a.sin(), cy - d * a.cos())
}

fn draw_sky(cr: &gtk::cairo::Context, w: f64, h: f64, map: &SkyMap, sats: &[Sat]) {
    use std::f64::consts::PI;
    let r = (w.min(h) / 2.0 - 26.0).max(10.0);
    let (cx, cy) = (w / 2.0, h / 2.0);
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.22);
    cr.arc(cx, cy, r, 0.0, 2.0 * PI);
    let _ = cr.fill();
    // the sky map: a wedge of a ring per sector (cairo angles: from +x, clockwise on screen)
    for (b, row) in map.cells.iter().enumerate() {
        let outer = r * (BANDS - b) as f64 / BANDS as f64;
        let inner = r * (BANDS - b - 1) as f64 / BANDS as f64;
        for (k, c) in row.iter().enumerate() {
            let Some((rr, gg, bb, aa)) = SkyMap::shade(c) else { continue };
            let a0 = (k as f64 * 360.0 / SECTORS as f64 - 90.0).to_radians();
            let a1 = ((k + 1) as f64 * 360.0 / SECTORS as f64 - 90.0).to_radians();
            cr.new_path();
            cr.arc(cx, cy, outer, a0, a1);
            cr.arc_negative(cx, cy, inner, a1, a0);
            cr.close_path();
            cr.set_source_rgba(rr, gg, bb, aa);
            let _ = cr.fill();
        }
    }
    // rings at 0, 30, 60 degrees and the four directions
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.30);
    cr.set_line_width(1.5);
    for el in [0.0, 30.0, 60.0] {
        cr.new_path();
        cr.arc(cx, cy, r * (90.0 - el) / 90.0, 0.0, 2.0 * PI);
        let _ = cr.stroke();
    }
    for az in [0.0f64, 90.0] {
        let (x0, y0) = sky_xy(0.0, az, cx, cy, r);
        let (x1, y1) = sky_xy(0.0, az + 180.0, cx, cy, r);
        cr.move_to(x0, y0);
        cr.line_to(x1, y1);
        let _ = cr.stroke();
    }
    cr.select_font_face("Sans", gtk::cairo::FontSlant::Normal, gtk::cairo::FontWeight::Bold);
    cr.set_font_size(18.0);
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.85);
    for (name, az) in [("N", 0.0), ("E", 90.0), ("S", 180.0), ("W", 270.0)] {
        let (x, y) = sky_xy(-17.0, az, cx, cy, r);
        if let Ok(e) = cr.text_extents(name) {
            cr.move_to(x - e.width() / 2.0 - e.x_bearing(), y - e.height() / 2.0 - e.y_bearing());
            let _ = cr.show_text(name);
        }
    }
    // the satellites, quiet ones first so the others draw over them
    cr.set_font_size(13.0);
    let mut order: Vec<&Sat> = sats.iter().filter(|s| s.el.is_some_and(|e| e >= 0) && s.az.is_some()).collect();
    order.sort_by(|a, b| b.rank.cmp(&a.rank));
    for s in order {
        let (x, y) = sky_xy(s.el.unwrap() as f64, s.az.unwrap() as f64, cx, cy, r);
        let (rr, gg, bb, aa) = state_rgba(s.state.1);
        cr.new_path();
        cr.arc(x, y, 9.0, 0.0, 2.0 * PI);
        cr.set_source_rgba(rr, gg, bb, aa);
        if s.cn0.is_some() {
            let _ = cr.fill();
        } else {
            cr.set_line_width(2.0);
            let _ = cr.stroke();
        }
        let name = format!("{}{}", s.sys, s.num);
        cr.set_source_rgba(1.0, 1.0, 1.0, if s.cn0.is_some() { 0.95 } else { 0.6 });
        cr.move_to(x + 12.0, y + 5.0);
        let _ = cr.show_text(&name);
    }
}

/// the Phone clock row from titan-gnss-open's "time"
fn clock_text(t: &Value) -> Option<String> {
    let ahead = t.get("ahead").and_then(Value::as_f64)?;
    let side = |a: f64| {
        if a.abs() < 0.0005 {
            "on time".to_string()
        } else {
            format!("{:.3} s {}", a.abs(), if a > 0.0 { "ahead" } else { "behind" })
        }
    };
    let src = t.get("source").and_then(Value::as_str).unwrap_or("");
    let by = if src == "fix" { "by the fix" } else { "by the satellites' time" };
    Some(if t.get("synced").and_then(Value::as_bool) == Some(true) {
        format!("network time; {} {by}", side(ahead))
    } else if t.get("set").and_then(Value::as_bool) == Some(true) && ahead.abs() < 0.5 {
        format!("set from the satellites; {}", side(ahead))
    } else {
        format!("{} {by}", side(ahead))
    })
}

/// "hh:mm:ss" UTC of unix time t
fn utc_hms(t: f64) -> String {
    let s = t.floor() as i64;
    format!("{:02}:{:02}:{:02}", s.rem_euclid(86400) / 3600, s.rem_euclid(3600) / 60, s.rem_euclid(60))
}

fn unix_now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

/// titan-gnss-open's "sats": [{"sv": "G05", "el", "az", "cn0", "lock", "used", "orbit"}]
fn sats_from_status(list: &[Value]) -> Vec<Sat> {
    let mut out: Vec<Sat> = list
        .iter()
        .filter_map(|s| {
            let sv = s.get("sv")?.as_str()?;
            let sys = sv.chars().next()?;
            let num = sv[1..].parse().ok()?;
            let cn0 = s.get("cn0").and_then(int);
            let flag = |k: &str| s.get(k).and_then(Value::as_bool).unwrap_or(false);
            let (state, rank) = if flag("used") {
                (("In the fix", "used"), 0)
            } else if flag("lock") && flag("orbit") {
                (("Locked", "locked"), 1)
            } else if flag("lock") {
                (("Locked, reading its orbit", "reading"), 1)
            } else if cn0.is_some() {
                (("Heard, not locked", "heard"), 2)
            } else if flag("orbit") {
                (("Not heard", "quiet"), 3)
            } else {
                (("Not heard, no orbit yet", "quiet"), 3)
            };
            let healthy = match s.get("health").and_then(Value::as_str) {
                Some("ok") => Some(true),
                Some("unhealthy") => Some(false),
                _ => None,
            };
            let accuracy = s.get("accuracy").and_then(Value::as_f64);
            let msg = s.get("msg").and_then(Value::as_str).map(str::to_string);
            Some(Sat { sys, num, el: s.get("el").and_then(int), az: s.get("az").and_then(int), cn0, state, rank, healthy, accuracy, msg })
        })
        .collect();
    order(&mut out);
    out
}

/// gpsd's SKY "satellites": [{"gnssid", "svid", "PRN", "el", "az", "ss", "used"}]
fn sats_from_sky(list: &[Value]) -> Vec<Sat> {
    let mut out: Vec<Sat> = list
        .iter()
        .filter_map(|s| {
            let gnss = s.get("gnssid").and_then(Value::as_i64);
            let sys = match gnss {
                Some(0) => 'G',
                Some(1) => 'S',
                Some(2) => 'E',
                Some(3) => 'C',
                Some(5) => 'J',
                Some(6) => 'R',
                _ => '?',
            };
            let num = s.get("svid").or_else(|| s.get("PRN")).and_then(Value::as_i64)?;
            let cn0 = s.get("ss").and_then(int).filter(|&x| x > 0);
            let (state, rank) = if s.get("used").and_then(Value::as_bool).unwrap_or(false) {
                (("In the fix", "used"), 0)
            } else if cn0.is_some() {
                (("Heard", "heard"), 2)
            } else {
                (("Not heard", "quiet"), 3)
            };
            // gpsd: 0 unknown, 1 OK, 2 unhealthy
            let healthy = match s.get("health").and_then(Value::as_i64) {
                Some(1) => Some(true),
                Some(2) => Some(false),
                _ => None,
            };
            Some(Sat {
                sys,
                num,
                el: s.get("el").and_then(int),
                az: s.get("az").and_then(int),
                cn0,
                state,
                rank,
                healthy,
                accuracy: None,
                msg: None,
            })
        })
        .collect();
    order(&mut out);
    out
}

/// "Healthy · orbit to 2.4 m", "Unhealthy", or None when nothing is known
fn health_text(s: &Sat) -> Option<(String, &'static str)> {
    match s.healthy {
        Some(false) => Some(("Unhealthy: the fix leaves it out".into(), "bad")),
        Some(true) => Some((
            match s.accuracy {
                Some(m) if m < 10.0 => format!("Healthy · orbit to {m:.1} m"),
                Some(m) => format!("Healthy · orbit to {m:.0} m"),
                None => "Healthy".into(),
            },
            "good",
        )),
        None => None,
    }
}

/// in the fix first, then locked, heard, not heard; louder, then higher, first
fn order(v: &mut [Sat]) {
    v.sort_by(|a, b| {
        a.rank
            .cmp(&b.rank)
            .then(b.cn0.unwrap_or(-1).cmp(&a.cn0.unwrap_or(-1)))
            .then(b.el.unwrap_or(-91).cmp(&a.el.unwrap_or(-91)))
            .then(a.sys.cmp(&b.sys))
            .then(a.num.cmp(&b.num))
    });
}

/// the Satellites row: "8 used / 22 heard / 29 overhead"
fn counts(v: &[Sat]) -> String {
    let used = v.iter().filter(|x| x.rank == 0).count();
    let heard = v.iter().filter(|x| x.cn0.is_some()).count();
    let up = v.iter().filter(|s| s.el.is_some_and(|e| e >= 0)).count();
    format!("{used} used / {heard} heard / {up} overhead")
}

fn summary(v: &[Sat]) -> String {
    let used = v.iter().filter(|s| s.rank == 0).count();
    let heard = v.iter().filter(|s| s.cn0.is_some()).count();
    let up = v.iter().filter(|s| s.el.is_some_and(|e| e >= 0)).count();
    format!("{used} in the fix · {heard} heard · {up} overhead")
}

/// a compass point for an azimuth
fn compass(az: i64) -> &'static str {
    const P: [&str; 8] = ["N", "NE", "E", "SE", "S", "SW", "W", "NW"];
    P[(((az.rem_euclid(360) as f64 + 22.5) / 45.0) as usize) % 8]
}

fn detail(s: &Sat) -> String {
    let sig = s.cn0.map_or("—".to_string(), |c| format!("{c} dB-Hz"));
    match (s.el, s.az) {
        (Some(e), Some(a)) => format!("{sig}  ·  {e}° up, {}", compass(a)),
        _ => sig,
    }
}

/// (what to say while there is no fix, the status) from titan-gnss-open's status
fn receiver_state(st: Option<&Value>) -> String {
    let Some(st) = st else { return SEARCHING.into() };
    let s = |k: &str| st.get(k).and_then(Value::as_str).unwrap_or("");
    let n = |k: &str| st.get(k).and_then(Value::as_i64).unwrap_or(0);
    // heard: by the satellite list when there is one (every satellite with a
    // signal, as the list shows), else the daemon's count of tracked ones
    let heard = st.get("sats").and_then(Value::as_array).map_or(n("heard"), |l| {
        l.iter().filter(|x| x.get("cn0").is_some_and(|c| !c.is_null())).count() as i64
    });
    match s("state") {
        "no-clock" => "Waiting for the clock to be set".into(),
        "no-position" => "Needs a rough position first".into(),
        "idle" => "On: the receiver starts when an app asks".into(),
        "no-orbits" => "No orbit data: needs a network once".into(),
        "starting" => "Starting the receiver…".into(),
        "restarting" => {
            if st.get("chip_answered").and_then(Value::as_bool).unwrap_or(false) {
                "Receiver restarting…".into()
            } else {
                "The GPS chip isn't answering: retrying".into()
            }
        }
        "tracking" => {
            if s("orbit") != "fresh" && n("orbits") == 0 {
                "Reading orbit data from the sky…".into()
            } else {
                format!("Hearing {heard} satellite{}: working out a fix…", if heard == 1 { "" } else { "s" })
            }
        }
        _ if heard > 0 => format!(
            "Hearing {heard} satellite{}, none locked yet{}",
            if heard == 1 { "" } else { "s" },
            if s("orbit") == "almanac" { " (offline: almanac)" } else { "" }
        ),
        _ => match s("orbit") {
            "search" => format!("{SEARCHING} (old orbit data)"),
            "almanac" => format!("{SEARCHING} (offline: almanac)"),
            _ => SEARCHING.into(),
        },
    }
}

/// the status file, if a daemon wrote it lately
fn read_status() -> Option<Value> {
    let path = std::env::var("TITAN_LOCATION_STATUS").unwrap_or_else(|_| STATUS.into());
    let text = std::fs::read_to_string(path).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs_f64();
    let at = v.get("at").and_then(Value::as_f64).unwrap_or(0.0);
    (now - at < STATUS_STALE).then_some(v)
}

// ---- units ----

const FT_PER_M: f64 = 3.280_84;
const M_PER_MI: f64 = 1609.344;

fn units_path() -> std::path::PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/root".into())).join(".config"));
    base.join("titan-location").join("units")
}

/// whether the user chose feet and miles (metric when nothing is saved)
fn load_imperial() -> bool {
    std::fs::read_to_string(units_path()).is_ok_and(|t| t.trim() == "imperial")
}

fn save_imperial(on: bool) {
    let p = units_path();
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let _ = std::fs::write(p, if on { "imperial\n" } else { "metric\n" });
}

/// a height in metres: "120 m" or "394 ft"
fn fmt_height(m: f64, imperial: bool) -> String {
    if imperial { format!("{:.0} ft", m * FT_PER_M) } else { format!("{m:.0} m") }
}

/// a speed in m/s: "12.3 km/h" or "7.6 mph"
fn fmt_speed(v: f64, imperial: bool) -> String {
    if imperial { format!("{:.1} mph", v * 3600.0 / M_PER_MI) } else { format!("{:.1} km/h", v * 3.6) }
}

/// a large distance in metres, as the cells' accuracy: "4 km" or "2.5 mi" (one decimal under 10)
fn fmt_far(m: f64, imperial: bool) -> String {
    let (v, unit) = if imperial { (m / M_PER_MI, "mi") } else { (m / 1000.0, "km") };
    let v = v.max(0.1);
    if v < 10.0 { format!("{v:.1} {unit}") } else { format!("{v:.0} {unit}") }
}

fn fmt_coord(v: Option<f64>, pos: &str, neg: &str) -> String {
    v.map_or("—".to_string(), |v| format!("{:.6}° {}", v.abs(), if v >= 0.0 { pos } else { neg }))
}

fn label(text: &str, css: &[&str], xalign: f32) -> gtk::Label {
    theme::label(text, css, xalign)
}

struct Gpsd {
    _conn: gio::SocketConnection,
}

struct Location {
    win: AppWindow,
    switch: WaterCheck,
    imperial: Cell<bool>,
    /// the last TPV with a fix, shown again when the units change
    last_tpv: RefCell<Option<Value>>,
    state: gtk::Label,
    vals: Vec<(&'static str, gtk::Label)>,
    sats_summary: gtk::Label,
    sats_box: gtk::Box,
    shown: RefCell<Vec<Sat>>,
    gpsd: RefCell<Option<Gpsd>>,
    connecting: Cell<bool>,
    busy: Cell<bool>,
    fix_at: Cell<Option<Instant>>,
    /// gpsd's last sky, for the libmnl engine
    sky: RefCell<Vec<Sat>>,
    plot: gtk::DrawingArea,
    map: Rc<RefCell<SkyMap>>,
    plot_sats: Rc<RefCell<Vec<Sat>>>,
}

impl Location {
    fn new(app: &gtk::Application) -> Rc<Location> {
        let win = AppWindow::new(app, "Location", Some("GPS and position"), None);
        theme::add_css(&WidgetExt::display(&win), CSS);

        let page = gtk::Box::new(gtk::Orientation::Vertical, 12);
        page.set_margin_bottom(18);
        let (p, inner) = water::panel((4, 18, 4, 18), 0);
        let switch = WaterCheck::new("Use GPS", "Off by default: it drains the battery", false);
        inner.append(&switch);
        let imperial = load_imperial();
        let units = WaterCheck::new("Miles and feet", "Off: kilometres and metres", imperial);
        inner.append(&units);
        page.append(&p);

        let (p, inner) = water::panel((14, 18, 14, 18), 8);
        let state = label("", &["big"], 0.0);
        state.set_wrap(true);
        inner.append(&state);
        let grid = gtk::Grid::new();
        grid.set_column_spacing(16);
        grid.set_row_spacing(6);
        let mut vals = Vec::new();
        for (i, (key, name)) in [
            ("sats", "Satellites"),
            ("lat", "Latitude"),
            ("lon", "Longitude"),
            ("alt", "Altitude"),
            ("speed", "Speed"),
            ("acc", "Accuracy"),
            ("time", "Time (UTC)"),
            ("clock", "Phone clock"),
        ]
        .into_iter()
        .enumerate()
        {
            grid.attach(&label(name, &["key"], 0.0), 0, i as i32, 1, 1);
            let v = label("—", &["val"], 0.0);
            v.set_selectable(true);
            grid.attach(&v, 1, i as i32, 1, 1);
            vals.push((key, v));
        }
        inner.append(&grid);
        page.append(&p);

        page.append(&frame::section("Satellites overhead"));
        let (p, inner) = water::panel((10, 18, 10, 18), 4);
        let sats_summary = label("", &["summary"], 0.0);
        inner.append(&sats_summary);
        let plot = gtk::DrawingArea::new();
        plot.set_content_width(PLOT);
        plot.set_content_height(PLOT);
        plot.set_halign(gtk::Align::Center);
        inner.append(&plot);
        let legend = label("", &["legend"], 0.0);
        legend.set_use_markup(true);
        legend.set_wrap(true);
        legend.set_markup(
            "<span foreground='#7BE07B'>●</span> in the fix  <span foreground='#7FD8FF'>●</span> locked  \
             <span foreground='#FFD24A'>●</span> reading orbit  ● heard  ○ not heard\n\
             Shading, built up while this is open: <span foreground='#7BE07B'>open</span>, \
             <span foreground='#D9E05A'>partly</span>, <span foreground='#FF9E40'>poor</span>, \
             <span foreground='#FF5966'>blocked</span> sky",
        );
        inner.append(&legend);
        let sats_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        inner.append(&sats_box);
        page.append(&p);

        let hint = label(
            "The first fix needs open sky and can take several minutes. Any gpsd client (cgps, gpspipe) sees the same data.",
            &["hint"],
            0.0,
        );
        hint.set_wrap(true);
        hint.set_wrap_mode(pango::WrapMode::WordChar);
        page.append(&hint);
        win.body().append(&frame::scroll(&page, water::ACCENT));

        let s = Rc::new(Location {
            win,
            switch,
            imperial: Cell::new(imperial),
            last_tpv: RefCell::new(None),
            state,
            vals,
            sats_summary,
            sats_box,
            shown: RefCell::new(Vec::new()),
            gpsd: RefCell::new(None),
            connecting: Cell::new(false),
            busy: Cell::new(false),
            fix_at: Cell::new(None),
            sky: RefCell::new(Vec::new()),
            plot,
            map: Rc::new(RefCell::new(SkyMap::default())),
            plot_sats: Rc::new(RefCell::new(Vec::new())),
        });
        let (map, sats) = (s.map.clone(), s.plot_sats.clone());
        s.plot.set_draw_func(move |_, cr, w, h| draw_sky(cr, w as f64, h as f64, &map.borrow(), &sats.borrow()));
        let w = Rc::downgrade(&s);
        s.switch.connect_toggled(move |_, on| {
            if let Some(s) = w.upgrade() {
                s.on_switch(on);
            }
        });
        let w = Rc::downgrade(&s);
        units.connect_toggled(move |_, on| {
            if let Some(s) = w.upgrade() {
                s.imperial.set(on);
                save_imperial(on);
                // shown again at once: the fix if one is current, else the cells' estimate
                let last = s.last_tpv.borrow().clone();
                match last {
                    Some(t) if s.fix_at.get().is_some_and(|t| t.elapsed().as_secs_f64() <= 10.0) => s.show_tpv(&t),
                    _ if s.switch.is_active() && !s.busy.get() => s.show_cells(),
                    _ => {}
                }
            }
        });
        s.refresh();
        let w = Rc::downgrade(&s);
        glib::timeout_add_seconds_local(2, move || {
            let Some(s) = w.upgrade() else { return glib::ControlFlow::Break };
            s.refresh();
            glib::ControlFlow::Continue
        });
        s
    }

    fn val(&self, key: &str, text: &str) {
        if let Some((_, l)) = self.vals.iter().find(|(k, _)| *k == key) {
            l.set_text(text);
        }
    }

    fn set_state(&self, text: &str, css: &str) {
        self.state.set_text(text);
        for c in ["ok", "wait", "off"] {
            self.state.remove_css_class(c);
        }
        self.state.add_css_class(css);
    }

    // ---- the switch ----

    /// ask titan-location whether Location is on, then show what follows
    fn refresh(self: &Rc<Self>) {
        if self.busy.get() {
            return;
        }
        let Ok(proc) = gio::Subprocess::newv(&[TITAN_LOCATION.as_ref(), "status".as_ref()], gio::SubprocessFlags::STDOUT_PIPE)
        else {
            return;
        };
        let w = Rc::downgrade(self);
        proc.communicate_utf8_async(None, None::<&gio::Cancellable>, move |res| {
            let Some(s) = w.upgrade() else { return };
            let on = matches!(&res, Ok((Some(out), _)) if out.trim() == "on");
            s.show(on);
        });
    }

    fn show(self: &Rc<Self>, on: bool) {
        if self.busy.get() {
            return;
        }
        if self.switch.is_active() != on {
            self.switch.set_active(on);
        }
        if !on {
            self.show_off();
            return;
        }
        self.ensure_gpsd();
        let st = read_status();
        if self.fix_at.get().is_none_or(|t| t.elapsed().as_secs_f64() > 10.0) {
            // no fix now: say why, and show roughly where from the cell towers meanwhile
            self.set_state(&receiver_state(st.as_ref()), "wait");
            self.show_cells();
        }
        let from_status = st.as_ref().and_then(|v| v.get("sats")).and_then(Value::as_array).map(|l| sats_from_status(l));
        if let Some(l) = &from_status {
            self.val("sats", &counts(l));
        } else if let Some(h) = st.as_ref().and_then(|v| v.get("heard")).and_then(Value::as_i64) {
            self.val("sats", &format!("{h} heard"));
        }
        let list = from_status.unwrap_or_else(|| self.sky.borrow().clone());
        let time = st.as_ref().and_then(|v| v.get("time"));
        self.val("clock", &time.and_then(clock_text).unwrap_or_else(|| "—".into()));
        if self.fix_at.get().is_none_or(|t| t.elapsed().as_secs_f64() > 10.0) {
            // no fix: the satellites' time, if the daemon has it
            if let Some(a) = time.and_then(|t| t.get("ahead")).and_then(Value::as_f64) {
                self.val("time", &format!("{} (satellites)", utc_hms(unix_now() - a)));
            }
        }
        // the sky map grows by one sample a refresh
        self.map.borrow_mut().add(&list);
        self.plot_sats.replace(list.clone());
        self.plot.queue_draw();
        self.show_sats(&list);
    }

    fn on_switch(self: &Rc<Self>, on: bool) {
        if self.busy.get() {
            return;
        }
        self.busy.set(true);
        self.state.set_text(if on { "Starting…" } else { "Stopping…" });
        let arg = if on { "on" } else { "off" };
        let Ok(proc) = gio::Subprocess::newv(&[TITAN_LOCATION.as_ref(), arg.as_ref()], gio::SubprocessFlags::NONE) else {
            self.busy.set(false);
            return;
        };
        let w = Rc::downgrade(self);
        proc.wait_async(None::<&gio::Cancellable>, move |_| {
            let Some(s) = w.upgrade() else { return };
            s.busy.set(false);
            s.refresh();
        });
    }

    // ---- gpsd ----

    fn ensure_gpsd(self: &Rc<Self>) {
        if self.gpsd.borrow().is_some() || self.connecting.get() {
            return;
        }
        self.connecting.set(true);
        let w = Rc::downgrade(self);
        gio::SocketClient::new().connect_to_host_async(GPSD.0, GPSD.1, None::<&gio::Cancellable>, move |res| {
            let Some(s) = w.upgrade() else { return };
            s.connecting.set(false);
            let Ok(conn) = res else { return };
            let watch = b"?WATCH={\"enable\":true,\"json\":true}\n";
            if conn.output_stream().write_all(watch, None::<&gio::Cancellable>).is_err() {
                return;
            }
            let input = gio::DataInputStream::new(&conn.input_stream());
            s.gpsd.replace(Some(Gpsd { _conn: conn }));
            s.read_gpsd(input);
        });
    }

    fn read_gpsd(self: &Rc<Self>, input: gio::DataInputStream) {
        let w = Rc::downgrade(self);
        let again = input.clone();
        input.read_line_utf8_async(glib::Priority::DEFAULT, None::<&gio::Cancellable>, move |res| {
            let Some(s) = w.upgrade() else { return };
            match res {
                Ok(Some(line)) => {
                    if let Ok(v) = serde_json::from_str::<Value>(&line) {
                        match v.get("class").and_then(Value::as_str) {
                            Some("TPV") => s.show_tpv(&v),
                            Some("SKY") => s.show_sky(&v),
                            _ => {}
                        }
                    }
                    s.read_gpsd(again);
                }
                // gpsd went away (Location off): connect again when it's back
                _ => {
                    s.gpsd.replace(None);
                }
            }
        });
    }

    // ---- display ----

    fn show_off(&self) {
        self.set_state("Location is off", "off");
        for (_, v) in &self.vals {
            v.set_text("—");
        }
        self.fix_at.set(None);
        self.sky.borrow_mut().clear();
        *self.map.borrow_mut() = SkyMap::default();
        self.plot_sats.borrow_mut().clear();
        self.plot.queue_draw();
        self.show_sats(&[]);
    }

    fn show_tpv(&self, t: &Value) {
        if !self.switch.is_active() || self.busy.get() {
            return;
        }
        let f = |k: &str| t.get(k).and_then(Value::as_f64);
        let mode = t.get("mode").and_then(Value::as_i64).unwrap_or(0);
        let imp = self.imperial.get();
        if mode >= 2 {
            self.last_tpv.replace(Some(t.clone()));
            self.fix_at.set(Some(Instant::now()));
            self.set_state(if mode == 2 { "2D fix" } else { "3D fix" }, "ok");
        } else {
            self.set_state(&receiver_state(read_status().as_ref()), "wait");
        }
        if std::env::var_os("TITAN_LOCATION_MASK").is_some() {
            // for screenshots in tests: never the position
            self.val("lat", if f("lat").is_some() { "(masked)" } else { "—" });
            self.val("lon", if f("lon").is_some() { "(masked)" } else { "—" });
        } else {
            self.val("lat", &fmt_coord(f("lat"), "N", "S"));
            self.val("lon", &fmt_coord(f("lon"), "E", "W"));
        }
        // above sea level (altHAE is above the WGS84 ellipsoid, ~30 m off here)
        let alt = f("altMSL").or(f("alt")).or(f("altHAE"));
        self.val("alt", &alt.map_or("—".into(), |a| fmt_height(a, imp)));
        self.val("speed", &f("speed").map_or("—".into(), |v| fmt_speed(v, imp)));
        let eph = f("eph").or_else(|| {
            let m = f("epx").unwrap_or(0.0).max(f("epy").unwrap_or(0.0));
            (m > 0.0).then_some(m)
        });
        self.val("acc", &eph.map_or("—".into(), |e| format!("±{}", fmt_height(e, imp))));
        let tm = t.get("time").and_then(Value::as_str).and_then(|s| s.get(11..19)).unwrap_or("—");
        self.val("time", tm);
    }

    /// the cells' coarse position in the fix's place, marked as such, while GPS has none
    fn show_cells(&self) {
        let Some((lat, lon, acc)) = cell_estimate() else { return };
        if std::env::var_os("TITAN_LOCATION_MASK").is_some() {
            self.val("lat", "(masked)");
            self.val("lon", "(masked)");
        } else {
            self.val("lat", &format!("\u{2248} {}", fmt_coord(Some(lat), "N", "S")));
            self.val("lon", &format!("\u{2248} {}", fmt_coord(Some(lon), "E", "W")));
        }
        self.val("alt", "\u{2014}");
        self.val("speed", "\u{2014}");
        self.val("acc", &format!("\u{b1}{} (cell towers)", fmt_far(acc, self.imperial.get())));
    }

    fn show_sky(&self, s: &Value) {
        if let Some(list) = s.get("satellites").and_then(Value::as_array) {
            let v = sats_from_sky(list);
            if read_status().is_none_or(|st| st.get("sats").is_none()) {
                self.val("sats", &counts(&v));
            }
            self.sky.replace(v);
        }
    }

    fn show_sats(&self, list: &[Sat]) {
        if *self.shown.borrow() == list {
            return;
        }
        self.shown.replace(list.to_vec());
        while let Some(c) = self.sats_box.first_child() {
            self.sats_box.remove(&c);
        }
        if list.is_empty() {
            self.sats_summary.set_text(if self.switch.is_active() { "No satellites yet" } else { "Location is off" });
            return;
        }
        self.sats_summary.set_text(&summary(list));
        for s in list {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 14);
            row.set_margin_top(8);
            row.set_margin_bottom(8);
            let id = gtk::Box::new(gtk::Orientation::Vertical, 0);
            id.set_size_request(92, -1);
            id.append(&label(&format!("{}{:02}", s.sys, s.num), &["sv", s.state.1], 0.0));
            id.append(&label(system_name(s.sys), &["svsys"], 0.0));
            row.append(&id);
            let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
            text.set_hexpand(true);
            let st = label(s.state.0, &["svstate", s.state.1], 0.0);
            st.set_wrap(true);
            text.append(&st);
            text.append(&label(&detail(s), &["svdetail"], 0.0));
            if let Some((h, css)) = health_text(s) {
                text.append(&label(&h, &["svhealth", css], 0.0));
            }
            if let Some(m) = &s.msg {
                let l = label(&format!("Message: “{m}”"), &["svmsg"], 0.0);
                l.set_wrap(true);
                text.append(&l);
            }
            row.append(&text);
            self.sats_box.append(&row);
        }
    }

    fn quit(&self) {
        self.gpsd.replace(None);
    }
}

fn main() -> glib::ExitCode {
    app::run("org.titanpocket.location", Some("titan-location"), move |a| {
        let s = Location::new(a);
        let win = s.win.clone();
        win.connect_close_request(move |_| {
            s.quit();
            glib::Propagation::Proceed
        });
        win
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_list() {
        let v: Value = serde_json::from_str(
            r#"[{"sv": "G05", "el": 40, "az": 120, "cn0": 31, "lock": true, "used": true, "orbit": true},
                {"sv": "R12", "el": 20, "az": 300, "cn0": 22, "lock": true, "used": false, "orbit": false},
                {"sv": "C23", "el": 60, "az": 10, "cn0": null, "lock": false, "used": false, "orbit": true},
                {"sv": "G13", "el": 70, "az": 200, "cn0": 18, "lock": false, "used": false, "orbit": true},
                {"sv": "G02", "el": 10, "az": 90, "cn0": 35, "lock": true, "used": false, "orbit": true},
                {"sv": "G07", "el": null, "az": null, "cn0": 15, "lock": false, "used": false, "orbit": false,
                 "health": "unhealthy", "accuracy": null, "msg": "TEST"}]"#,
        )
        .unwrap();
        let s = sats_from_status(v.as_array().unwrap());
        let names: Vec<String> = s.iter().map(|x| format!("{}{:02} {}", x.sys, x.num, x.state.0)).collect();
        assert_eq!(
            names,
            [
                "G05 In the fix",
                "G02 Locked",
                "R12 Locked, reading its orbit",
                "G13 Heard, not locked",
                "G07 Heard, not locked",
                "C23 Not heard",
            ]
        );
        assert_eq!(summary(&s), "1 in the fix · 5 heard · 5 overhead");
        assert_eq!(detail(&s[0]), "31 dB-Hz  ·  40° up, SE");
        assert_eq!(detail(&s[4]), "15 dB-Hz");
        assert_eq!(detail(&s[5]), "—  ·  60° up, N");
        assert_eq!(health_text(&s[4]).unwrap().0, "Unhealthy: the fix leaves it out");
        assert_eq!(s[4].msg.as_deref(), Some("TEST"));
        assert!(health_text(&s[0]).is_none());
        let mut ok = s[0].clone();
        ok.healthy = Some(true);
        ok.accuracy = Some(2.4);
        assert_eq!(health_text(&ok).unwrap().0, "Healthy · orbit to 2.4 m");
        ok.accuracy = Some(24.0);
        assert_eq!(health_text(&ok).unwrap().0, "Healthy · orbit to 24 m");
    }

    #[test]
    fn sky_map_and_clock() {
        assert_eq!(SkyMap::cell(10, 0), Some((0, 0)));
        assert_eq!(SkyMap::cell(45, 359), Some((1, 11)));
        assert_eq!(SkyMap::cell(90, 95), Some((2, 3)));
        assert_eq!(SkyMap::cell(-3, 10), None);
        let sat = |el, az, cn0| Sat {
            sys: 'G',
            num: 1,
            el: Some(el),
            az: Some(az),
            cn0,
            state: ("", ""),
            rank: 2,
            healthy: None,
            accuracy: None,
            msg: None,
        };
        let mut m = SkyMap::default();
        for _ in 0..4 {
            m.add(&[sat(40, 100, Some(38)), sat(20, 200, None), sat(3, 300, None)]);
        }
        assert_eq!(m.cells[1][3], Sector { heard: 4, cn0: 152, quiet: 0 });
        assert_eq!(SkyMap::shade(&m.cells[1][3]).unwrap().0, 0.48, "open");
        assert_eq!(SkyMap::shade(&m.cells[0][6]).unwrap().1, 0.35, "blocked");
        assert!(m.cells[0][10] == Sector::default(), "the horizon has no say");
        assert!(SkyMap::shade(&Sector { heard: 1, cn0: 40, quiet: 0 }).is_none());
        // north up, east right
        let (x, y) = sky_xy(0.0, 90.0, 100.0, 100.0, 50.0);
        assert!((x - 150.0).abs() < 1e-9 && (y - 100.0).abs() < 1e-9);
        let (x, y) = sky_xy(90.0, 0.0, 100.0, 100.0, 50.0);
        assert!((x - 100.0).abs() < 1e-9 && (y - 100.0).abs() < 1e-9);
        let t: Value = serde_json::from_str(r#"{"source": "subframes", "ahead": -1.234, "synced": false, "set": false}"#).unwrap();
        assert_eq!(clock_text(&t).unwrap(), "1.234 s behind by the satellites' time");
        let t: Value = serde_json::from_str(r#"{"source": "fix", "ahead": 0.021, "synced": true, "set": false}"#).unwrap();
        assert_eq!(clock_text(&t).unwrap(), "network time; 0.021 s ahead by the fix");
        let t: Value = serde_json::from_str(r#"{"source": null, "ahead": null}"#).unwrap();
        assert!(clock_text(&t).is_none());
        assert_eq!(utc_hms(86399.9), "23:59:59");
    }

    #[test]
    fn sky_list() {
        let v: Value = serde_json::from_str(
            r#"[{"PRN": 5, "gnssid": 0, "svid": 5, "el": 40.0, "az": 120.0, "ss": 31.0, "used": true},
                {"PRN": 72, "gnssid": 6, "svid": 8, "el": 30.0, "az": 200.0, "ss": 0.0, "used": false},
                {"PRN": 201, "gnssid": 3, "svid": 1, "el": 50.0, "az": 10.0, "ss": 25.0, "used": false}]"#,
        )
        .unwrap();
        let s = sats_from_sky(v.as_array().unwrap());
        let names: Vec<String> = s.iter().map(|x| format!("{}{:02} {}", x.sys, x.num, x.state.0)).collect();
        assert_eq!(names, ["G05 In the fix", "C01 Heard", "R08 Not heard"]);
    }

    #[test]
    fn states_and_compass() {
        let st: Value = serde_json::from_str(r#"{"state": "searching", "orbit": "almanac"}"#).unwrap();
        assert_eq!(receiver_state(Some(&st)), "Searching for satellites… (offline: almanac)");
        let st: Value = serde_json::from_str(r#"{"state": "tracking", "orbit": "almanac", "orbits": 0}"#).unwrap();
        assert_eq!(receiver_state(Some(&st)), "Reading orbit data from the sky…");
        let st: Value = serde_json::from_str(r#"{"state": "tracking", "orbit": "fresh", "orbits": 9, "heard": 1,
            "sats": [{"sv": "G01", "cn0": 20}, {"sv": "G02", "cn0": null}, {"sv": "G03", "cn0": 30}]}"#).unwrap();
        assert_eq!(receiver_state(Some(&st)), "Hearing 2 satellites: working out a fix…");
        let st: Value = serde_json::from_str(r#"{"state": "tracking", "orbit": "fresh", "orbits": 9, "heard": 1}"#).unwrap();
        assert_eq!(receiver_state(Some(&st)), "Hearing 1 satellite: working out a fix…");
        let st: Value = serde_json::from_str(r#"{"state": "restarting", "chip_answered": false}"#).unwrap();
        assert_eq!(receiver_state(Some(&st)), "The GPS chip isn't answering: retrying");
        let st: Value = serde_json::from_str(r#"{"state": "searching", "orbit": "fresh", "sats": [{"sv": "G01", "cn0": 20}]}"#).unwrap();
        assert_eq!(receiver_state(Some(&st)), "Hearing 1 satellite, none locked yet");
        assert_eq!(receiver_state(None), SEARCHING);
        assert_eq!([0, 44, 68, 180, 337, 338, 359, -10].map(compass), ["N", "NE", "E", "S", "NW", "N", "N", "N"]);
        assert_eq!(fmt_coord(Some(-1.5), "N", "S"), "1.500000° S");
    }

    #[test]
    fn units() {
        assert_eq!(fmt_height(100.0, false), "100 m");
        assert_eq!(fmt_height(100.0, true), "328 ft");
        assert_eq!(fmt_speed(10.0, false), "36.0 km/h");
        assert_eq!(fmt_speed(10.0, true), "22.4 mph");
        assert_eq!(fmt_far(4000.0, false), "4.0 km");
        assert_eq!(fmt_far(4000.0, true), "2.5 mi");
        assert_eq!(fmt_far(25_000.0, false), "25 km");
        assert_eq!(fmt_far(10.0, true), "0.1 mi");
    }
}
