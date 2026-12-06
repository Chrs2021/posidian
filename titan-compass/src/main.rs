//! titan-compass: a compass with the GPS beside it, on titan-ui (the Rust port of the Python
//! titan-compass in the overlay).
//!
//! The heading is tilt-compensated: the magnetometer's field and the accelerometer's gravity
//! give the phone's attitude (Android's getRotationMatrix), and the heading is where the top edge
//! points; held upright, where the camera points. The magnetometer is calibrated by the sensor
//! hub, which reports how sure it is (0-3), or by our own fit (titan_ui::sensors::MagCal): move
//! the phone in a figure eight until it says Good. The field strength is a check too: the
//! Earth's is 25-65 µT; much more means a magnet or steel nearby.
//!
//! The GPS button switches the receiver (titan-location, like the Location app) and the panel
//! shows gpsd's fix. With a fix gpsd also knows the magnetic declination there (its "magvar",
//! from the World Magnetic Model), and the compass can then point to true north: tap the dial to
//! switch. A bubble in the middle of the dial shows how level the phone is.

use gtk::prelude::*;
use gtk::{cairo, glib, pango};
use std::{
    cell::RefCell,
    f64::consts::PI,
    io::{Read, Write},
    net::TcpStream,
    os::fd::AsRawFd,
    rc::Rc,
    time::{Duration, Instant},
};
use titan_ui::{
    app, assets,
    frame::AppWindow,
    glass::GlassButton,
    sensors::{self, MagCal, Sensor, V3},
    water::round_half_even,
};

const TITAN_LOCATION: &str = "/usr/local/bin/titan-location";
const GPSD: &str = "127.0.0.1:2947";
const POINTS: [&str; 16] = ["N", "NNE", "NE", "ENE", "E", "ESE", "SE", "SSE", "S", "SSW", "SW", "WSW", "W", "WNW", "NW", "NNW"];
type Rgb = (f64, f64, f64);
const ACCURACY: [(&str, Rgb); 4] = [
    ("Unreliable", (1.0, 0.42, 0.48)),
    ("Low", (0.95, 0.65, 0.3)),
    ("Medium", (1.0, 0.82, 0.29)),
    ("Good", (0.48, 0.88, 0.48)),
];
const ACCENT: Rgb = (1.0, 0.824, 0.29);
const DANGER: Rgb = (1.0, 0.42, 0.48);
const DIM: (f64, f64, f64, f64) = (1.0, 1.0, 1.0, 0.72);
const WHITE: (f64, f64, f64, f64) = (1.0, 1.0, 1.0, 1.0);

fn a(c: Rgb, alpha: f64) -> (f64, f64, f64, f64) {
    (c.0, c.1, c.2, alpha)
}

/// the declination where the last fix was: true north without GPS running (it changes ~1° per
/// 100-200 km, so an old fix nearby is good enough)
fn decl_file() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/root".into())).join(".local/share/titan-sensors/declination.json")
}

fn location_on() -> bool {
    let Ok(mut c) = std::process::Command::new(TITAN_LOCATION)
        .arg("status")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
    else {
        return false;
    };
    let t = Instant::now();
    loop {
        match c.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if t.elapsed() < Duration::from_secs(5) => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = c.kill();
                let _ = c.wait();
                return false;
            }
        }
    }
    let mut out = String::new();
    c.stdout.take().map(|mut s| s.read_to_string(&mut out));
    out.trim() == "on"
}

fn fmt_coord(v: Option<f64>, pos: &str, neg: &str) -> String {
    match v {
        None => "—".into(),
        Some(v) => format!("{:.5}° {}", v.abs(), if v >= 0.0 { pos } else { neg }),
    }
}

fn ew(d: f64) -> &'static str {
    if d >= 0.0 { "E" } else { "W" }
}

/// Python's "%.0f"/"%.1f" (round half to even, as Rust's formatting)
fn f0(v: f64) -> String {
    format!("{v:.0}")
}

struct State {
    acc: Sensor,
    mag: Sensor,
    cal: MagCal,
    calibrating: bool,
    g: Option<V3>,
    m: Option<V3>,
    heading: Option<f64>,
    back: bool,
    tilt: f64,
    want_true: bool,
    true_north: bool,
    saved_dec: Option<serde_json::Value>,
    rates: (f64, f64),
    counts: (usize, usize),
    rate_t: Instant,
    paused: bool,
    sock: Option<TcpStream>,
    watch: Option<glib::SourceId>,
    buf: Vec<u8>,
    tpv: serde_json::Value,
    sats: Option<(i64, i64)>,
    gps_on: bool,
    busy: bool,
}

impl State {
    fn mode_gps(&self) -> i64 {
        self.tpv.get("mode").and_then(|m| m.as_i64()).unwrap_or(0)
    }

    /// east-positive magnetic declination from gpsd, with a fix
    fn live_declination(&self) -> Option<f64> {
        if self.gps_on && self.mode_gps() >= 2 { self.tpv.get("magvar").and_then(|v| v.as_f64()) } else { None }
    }

    /// the live one, else the last fix's
    fn declination(&self) -> Option<f64> {
        self.live_declination().or_else(|| self.saved_dec.as_ref().and_then(|s| s.get("magvar")?.as_f64()))
    }

    fn remember_declination(&mut self) {
        let t = &self.tpv;
        let mode = t.get("mode").and_then(|m| m.as_i64()).unwrap_or(0);
        let dec = if mode >= 2 { t.get("magvar").and_then(|v| v.as_f64()) } else { None };
        let (Some(dec), Some(lat)) = (dec, t.get("lat").and_then(|v| v.as_f64())) else { return };
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
        let old = self.saved_dec.clone().unwrap_or(serde_json::Value::Null);
        let old_dec = old.get("magvar").and_then(|v| v.as_f64()).unwrap_or(999.0);
        let old_saved = old.get("saved").and_then(|v| v.as_f64()).unwrap_or(0.0);
        if (old_dec - dec).abs() < 0.05 && now - old_saved < 3600.0 {
            return;
        }
        let v = serde_json::json!({"magvar": dec, "lat": lat, "lon": t.get("lon"), "time": t.get("time"), "saved": now});
        let p = decl_file();
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = p.with_extension("json.tmp");
        if std::fs::write(&tmp, v.to_string()).is_ok() {
            let _ = std::fs::rename(&tmp, &p);
        }
        self.saved_dec = Some(v);
    }

    fn read_sensors(&mut self) {
        let acc = self.acc.read();
        let mag = self.mag.read();
        self.counts.0 += acc.len();
        self.counts.1 += mag.len();
        for (_, v, _) in acc {
            self.g = Some(sensors::smooth(&self.g, &v, 0.2));
        }
        for (_, b, st) in mag {
            let mut b = b;
            if st < 2 {
                // the hub's own calibration isn't there
                let c = self.cal.c;
                self.cal.feed(b);
                if self.calibrating && self.cal.c.is_some() && self.cal.c != c {
                    self.calibrating = false;
                    self.heading = None;
                }
                b = self.cal.correct(b);
            }
            self.m = Some(sensors::smooth(&self.m, &b, 0.2));
        }
        let dt = self.rate_t.elapsed().as_secs_f64();
        if dt >= 1.0 {
            self.rates = (self.counts.0 as f64 / dt, self.counts.1 as f64 / dt);
            self.counts = (0, 0);
            self.rate_t = Instant::now();
        }
    }

    fn field_parts(&self) -> Option<(f64, f64, f64)> {
        sensors::field_parts(&self.g?, &self.m?)
    }

    fn disturbed(&self) -> bool {
        match (self.g, self.m) {
            (Some(g), Some(m)) => sensors::disturbed(&g, &m),
            _ => false,
        }
    }

    /// degrees from magnetic north, or None (no data, or the field is along gravity)
    fn raw_heading(&mut self) -> Option<f64> {
        let (g, m) = (self.g?, self.m?);
        let (h, tilt) = sensors::heading_of(&g, &m, &mut self.back)?;
        self.tilt = tilt;
        Some(h)
    }

    /// one line of gpsd's JSON
    fn gpsd_line(&mut self, line: &[u8]) {
        let Ok(msg) = serde_json::from_slice::<serde_json::Value>(line) else { return };
        match msg.get("class").and_then(|c| c.as_str()) {
            Some("TPV") => {
                self.tpv = msg;
                self.remember_declination();
            }
            Some("SKY") => {
                if let Some(sats) = msg.get("satellites").and_then(|s| s.as_array()) {
                    let used = sats.iter().filter(|x| x.get("used").and_then(|u| u.as_bool()).unwrap_or(false)).count();
                    self.sats = Some((used as i64, sats.len() as i64));
                } else if msg.get("uSat").is_some() {
                    let n = |k: &str| msg.get(k).and_then(|v| v.as_i64()).unwrap_or(0);
                    self.sats = Some((n("uSat"), n("nSat")));
                }
            }
            _ => {}
        }
    }
}

/// text at (x, y), its left edge (align 0) or right (1): its size
#[allow(clippy::too_many_arguments)]
fn text(cr: &cairo::Context, s: &str, x: f64, y: f64, size: i32, align: f64, rgba: (f64, f64, f64, f64), bold: bool, mono: bool) -> (i32, i32) {
    let layout = pangocairo::functions::create_layout(cr);
    let fam = if mono { "Monospace" } else { "Sans" };
    let desc = format!("{fam} {}{size}", if bold { "Bold " } else { "" });
    layout.set_font_description(Some(&pango::FontDescription::from_string(&desc)));
    layout.set_text(s);
    let (w, h) = layout.pixel_size();
    cr.set_source_rgba(rgba.0, rgba.1, rgba.2, rgba.3);
    cr.move_to(x - w as f64 * align, y);
    pangocairo::functions::show_layout(cr, &layout);
    (w, h)
}

fn text_centered(cr: &cairo::Context, s: &str, x: f64, y: f64, size: i32, rgba: (f64, f64, f64, f64), bold: bool) {
    let layout = pangocairo::functions::create_layout(cr);
    layout.set_font_description(Some(&pango::FontDescription::from_string(&format!("Sans {}{size}", if bold { "Bold " } else { "" }))));
    layout.set_text(s);
    let (w, h) = layout.pixel_size();
    cr.set_source_rgba(rgba.0, rgba.1, rgba.2, rgba.3);
    cr.move_to(x - w as f64 / 2.0, y - h as f64 / 2.0);
    pangocairo::functions::show_layout(cr, &layout);
}

fn draw_dial(st: &State, cr: &cairo::Context, cx: f64, cy: f64, r: f64) {
    // the glass disc
    for (i, al) in [0.10, 0.07, 0.04].iter().enumerate() {
        cr.arc(cx, cy + 5.0 + 2.0 * i as f64, r + i as f64, 0.0, 2.0 * PI);
        cr.set_source_rgba(0.0, 0.0, 0.0, *al);
        let _ = cr.fill();
    }
    let bg = cairo::RadialGradient::new(cx - r * 0.3, cy - r * 0.4, r * 0.1, cx, cy, r);
    bg.add_color_stop_rgba(0.0, 1.0, 1.0, 1.0, 0.16);
    bg.add_color_stop_rgba(1.0, 1.0, 1.0, 1.0, 0.06);
    cr.arc(cx, cy, r, 0.0, 2.0 * PI);
    let _ = cr.set_source(&bg);
    let _ = cr.fill();
    cr.arc(cx, cy, r, 0.0, 2.0 * PI);
    cr.set_line_width(1.4);
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.6);
    let _ = cr.stroke();
    let hd = st.heading;
    let _ = cr.save();
    cr.translate(cx, cy);
    cr.rotate(-hd.unwrap_or(0.0).to_radians());
    let ink = if hd.is_some() && !st.disturbed() { 1.0 } else { 0.35 };
    // ticks: every 5 degrees, longer every 30
    for d in (0..360).step_by(5) {
        let an = (d as f64).to_radians();
        let big = d % 30 == 0;
        let r0 = r - if big { 20.0 } else { 11.0 };
        cr.move_to(r0 * an.sin(), -r0 * an.cos());
        cr.line_to((r - 5.0) * an.sin(), -(r - 5.0) * an.cos());
        cr.set_line_width(if big { 2.4 } else { 1.2 });
        cr.set_source_rgba(1.0, 1.0, 1.0, if big { 0.85 } else { 0.45 } * ink);
        let _ = cr.stroke();
    }
    for (d, lab) in [(0, "N"), (90, "E"), (180, "S"), (270, "W")] {
        let an = (d as f64).to_radians();
        let rr = r - 44.0;
        let _ = cr.save();
        cr.translate(rr * an.sin(), -rr * an.cos());
        cr.rotate(an);
        let col = if d == 0 { a(DANGER, ink) } else { (1.0, 1.0, 1.0, ink) };
        text_centered(cr, lab, 0.0, 0.0, 22, col, true);
        let _ = cr.restore();
    }
    for d in (30..360).step_by(30) {
        if d % 90 == 0 {
            continue;
        }
        let an = (d as f64).to_radians();
        let rr = r - 38.0;
        let _ = cr.save();
        cr.translate(rr * an.sin(), -rr * an.cos());
        cr.rotate(an);
        text_centered(cr, &d.to_string(), 0.0, 0.0, 12, (1.0, 1.0, 1.0, 0.7 * ink), false);
        let _ = cr.restore();
    }
    // the needle: north red, south white
    let l = r - 70.0;
    for (sgn, col) in [(1.0, DANGER), (-1.0, (0.92, 0.95, 1.0))] {
        cr.move_to(0.0, -sgn * l);
        cr.line_to(11.0, 0.0);
        cr.line_to(-11.0, 0.0);
        cr.close_path();
        cr.set_source_rgba(col.0, col.1, col.2, 0.92 * ink);
        let _ = cr.fill();
    }
    let _ = cr.restore();
    // the lubber line: where the phone points
    cr.move_to(cx, cy - r + 2.0);
    cr.line_to(cx - 11.0, cy - r - 16.0);
    cr.line_to(cx + 11.0, cy - r - 16.0);
    cr.close_path();
    cr.set_source_rgba(ACCENT.0, ACCENT.1, ACCENT.2, 1.0);
    let _ = cr.fill();
    // the bubble level in the middle: the bubble floats uphill
    let lr = 46.0;
    cr.arc(cx, cy, lr, 0.0, 2.0 * PI);
    cr.set_source_rgba(0.06, 0.09, 0.2, 0.55);
    let _ = cr.fill_preserve();
    cr.set_line_width(1.2);
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.5);
    let _ = cr.stroke();
    cr.arc(cx, cy, 12.0, 0.0, 2.0 * PI);
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.35);
    let _ = cr.stroke();
    if let (Some(g), false) = (st.g, st.back) {
        if let Some(an) = sensors::norm(&g) {
            // uphill on the screen is (x, -y) of gravity's reaction
            let k = (an[0].hypot(an[1]) / 20f64.to_radians().sin()).min(1.0);
            let ang = (-an[1]).atan2(an[0]);
            let (bx, by) = (cx + (lr - 13.0) * k * ang.cos(), cy + (lr - 13.0) * k * ang.sin());
            cr.arc(bx, by, 10.0, 0.0, 2.0 * PI);
            let col = if st.tilt < 2.5 { (0.48, 0.88, 0.48) } else { (0.75, 0.95, 1.0) };
            cr.set_source_rgba(col.0, col.1, col.2, 0.8);
            let _ = cr.fill();
            cr.arc(bx - 3.0, by - 3.0, 3.0, 0.0, 2.0 * PI);
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.9);
            let _ = cr.fill();
        }
    }
}

fn draw_info(st: &State, cr: &cairo::Context, x: f64, y: f64, w: f64) {
    let mut y = y;
    match st.heading {
        None => {
            let msg = if st.mag.running() || st.paused { "No compass data" } else { "No magnetometer (/dev/m_mag_misc)" };
            text(cr, msg, x, y, 15, 0.0, DIM, false, false);
            y += 30.0;
        }
        Some(hd) => {
            // the degrees, then the point of the compass and what points
            let (_, th) = text(cr, &format!("{}°", round_half_even(hd.rem_euclid(360.0))), x, y - 6.0, 40, 0.0, WHITE, true, false);
            y += th as f64 - 10.0;
            let i = ((hd.rem_euclid(360.0) + 11.25) / 22.5) as usize % 16;
            let (pw, _) = text(cr, POINTS[i], x, y, 18, 0.0, a(ACCENT, 1.0), true, false);
            text(cr, if st.back { "camera side" } else { "top edge" }, x + pw as f64 + 10.0, y + 4.0, 12, 0.0, DIM, false, false);
            y += 36.0;
        }
    }
    // the magnetometer
    let status = if st.mag.running() { st.mag.status } else { 0 };
    let pct;
    let (name, col): (&str, Rgb) = if status >= 2 {
        ACCURACY[status.min(3) as usize]
    } else if st.calibrating {
        pct = format!("{} %", round_half_even(100.0 * st.cal.coverage()));
        (pct.as_str(), ACCENT)
    } else if st.cal.calibrated() {
        ACCURACY[3]
    } else {
        ACCURACY[0]
    };
    text(cr, "Calibration", x, y, 13, 0.0, DIM, false, false);
    text(cr, name, x + w, y, 13, 1.0, a(col, 1.0), true, false);
    y += 22.0;
    if st.calibrating && status < 2 && st.mag.running() {
        text(cr, "Turn the phone slowly\nthrough a figure eight", x, y, 12, 0.0, a(ACCENT, 0.9), false, false);
        y += 40.0;
    }
    if let Some((f, hz, dip)) = st.field_parts() {
        let odd = st.disturbed();
        text(cr, "Field", x, y, 13, 0.0, DIM, false, false);
        let c = if !(20.0..=70.0).contains(&f) { a(DANGER, 1.0) } else { WHITE };
        text(cr, &format!("{} µT, dip {}°", f0(f), f0(dip)), x + w, y, 13, 1.0, c, false, true);
        y += 22.0;
        text(cr, "Horizontal", x, y, 13, 0.0, DIM, false, false);
        let c = if hz < 12.0 { a(DANGER, 1.0) } else { WHITE };
        text(cr, &format!("{hz:.1} µT"), x + w, y, 13, 1.0, c, false, true);
        y += 22.0;
        if odd {
            text(cr, "Magnet or steel nearby:\nthe heading is unreliable", x, y, 12, 0.0, a(DANGER, 0.95), false, false);
            y += 40.0;
        }
    }
    text(cr, "Tilt", x, y, 13, 0.0, DIM, false, false);
    let tilt = if st.g.is_some() { format!("{}°", f0(st.tilt)) } else { "—".into() };
    text(cr, &tilt, x + w, y, 13, 1.0, WHITE, false, true);
    y += 22.0;
    text(cr, "Rate acc/mag", x, y, 12, 0.0, DIM, false, false);
    text(cr, &format!("{}/{} Hz", f0(st.rates.0), f0(st.rates.1)), x + w, y, 12, 1.0, DIM, false, true);
    y += 30.0;
    // the GPS
    cr.move_to(x, y);
    cr.line_to(x + w, y);
    cr.set_line_width(1.0);
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.25);
    let _ = cr.stroke();
    y += 10.0;
    let tap = format!("Tap the dial: {} north", if st.true_north { "magnetic" } else { "true" });
    if !st.gps_on {
        text(cr, "GPS off", x, y, 15, 0.0, DIM, true, false);
        y += 26.0;
        match st.declination() {
            None => {
                text(cr, "GPS button: position,\ntrue north", x, y, 12, 0.0, DIM, false, false);
            }
            Some(dec) => {
                text(cr, &format!("Declination {:.1}° {}\nfrom the last fix", dec.abs(), ew(dec)), x, y, 12, 0.0, DIM, false, false);
                text(cr, &tap, x, y + 40.0, 12, 0.0, a(ACCENT, 0.9), false, false);
            }
        }
        return;
    }
    let t = &st.tpv;
    let mode = st.mode_gps();
    let state = match mode {
        2 => "2D fix",
        3 => "3D fix",
        m if m >= 2 => "?",
        _ => "Searching…",
    };
    let mut cs = state.chars();
    let state = cs.next().map_or(String::new(), |c| c.to_uppercase().collect::<String>() + cs.as_str());
    let col = if mode >= 2 { (0.48, 0.88, 0.48, 1.0) } else { a(ACCENT, 1.0) };
    text(cr, &state, x, y, 15, 0.0, col, true, false);
    if let Some((u, n)) = st.sats {
        text(cr, &format!("{u}/{n} sats"), x + w, y + 2.0, 12, 1.0, DIM, false, false);
    }
    y += 26.0;
    let num = |k: &str| t.get(k).and_then(|v| v.as_f64());
    let mut rows = vec![("Lat", fmt_coord(num("lat"), "N", "S")), ("Lon", fmt_coord(num("lon"), "E", "W"))];
    let alt = num("altMSL").or_else(|| if t.get("altMSL").is_none() { num("alt") } else { None });
    rows.push(("Alt", alt.map_or("—".into(), |v| format!("{} m", f0(v)))));
    let spd = num("speed");
    rows.push(("Speed", spd.map_or("—".into(), |v| format!("{:.1} km/h", v * 3.6))));
    let trk = num("track");
    rows.push((
        "Course",
        match trk {
            Some(v) if spd.unwrap_or(0.0) >= 0.5 => format!("{}° true", f0(v)),
            _ => "—".into(),
        },
    ));
    let dec = st.declination();
    rows.push(("Declin.", dec.map_or("—".into(), |d| format!("{:.1}° {}", d.abs(), ew(d)))));
    for (k, v) in rows {
        text(cr, k, x, y, 12, 0.0, DIM, false, false);
        text(cr, &v, x + w, y, 12, 1.0, WHITE, false, true);
        y += 20.0;
    }
    if dec.is_some() {
        text(cr, &tap, x, y + 4.0, 12, 0.0, a(ACCENT, 0.9), false, false);
    }
}

struct Compass {
    win: AppWindow,
    gps_btn: GlassButton,
    area: gtk::DrawingArea,
    st: RefCell<State>,
    weak: RefCell<std::rc::Weak<Compass>>,
}

impl Compass {
    fn new(app: &gtk::Application) -> Rc<Self> {
        let gps_btn = GlassButton::new(Some("GPS"))
            .with_icon(assets::icon("location"))
            .with_height(46)
            .with_text_size(17)
            .with_toggle(false);
        gps_btn.set_tooltip_text(Some("Switch the GPS receiver (as in Location)"));
        let cal_btn = GlassButton::new(Some("Calibrate")).with_height(46).with_text_size(17);
        cal_btn.set_tooltip_text(Some("Gather readings again: turn the phone through a figure eight"));
        let win = AppWindow::new(app, "Compass", Some("Magnetic north"), None);
        win.header().add_action(&cal_btn);
        win.header().add_action(&gps_btn);
        win.set_tilt_reader(false);
        let cal = MagCal::new();
        let saved_dec = std::fs::read(decl_file()).ok().and_then(|b| serde_json::from_slice(&b).ok());
        let st = State {
            acc: Sensor::new("acc", 50),
            mag: Sensor::new("mag", 50),
            calibrating: !cal.calibrated(),
            cal,
            g: None,
            m: None,
            heading: None,
            back: false,
            tilt: 0.0,
            want_true: true,
            true_north: false,
            saved_dec,
            rates: (0.0, 0.0),
            counts: (0, 0),
            rate_t: Instant::now(),
            paused: true,
            sock: None,
            watch: None,
            buf: Vec::new(),
            tpv: serde_json::json!({}),
            sats: None,
            gps_on: false,
            busy: false,
        };
        let area = gtk::DrawingArea::new();
        area.set_vexpand(true);
        area.set_margin_bottom(10);
        win.body().append(&area);
        let c = Rc::new(Compass { win, gps_btn, area, st: RefCell::new(st), weak: RefCell::new(std::rc::Weak::new()) });
        c.weak.replace(Rc::downgrade(&c));
        let w = Rc::downgrade(&c);
        c.area.set_draw_func(move |_, cr, width, height| {
            if let Some(c) = w.upgrade() {
                c.on_draw(cr, width as f64, height as f64);
            }
        });
        let tap = gtk::GestureClick::new();
        let w = Rc::downgrade(&c);
        tap.connect_pressed(move |_, _, _, _| {
            if let Some(c) = w.upgrade() {
                let mut st = c.st.borrow_mut();
                if st.declination().is_some() {
                    st.want_true = !st.want_true;
                    st.heading = None;
                }
            }
        });
        c.area.add_controller(tap);
        let w = Rc::downgrade(&c);
        cal_btn.connect_clicked(move |_| {
            if let Some(c) = w.upgrade() {
                let mut st = c.st.borrow_mut();
                st.cal.restart();
                st.calibrating = true;
            }
        });
        let w = Rc::downgrade(&c);
        c.gps_btn.connect_clicked(move |b| {
            if let Some(c) = w.upgrade() {
                c.on_gps(b.is_active());
            }
        });
        let w = Rc::downgrade(&c);
        c.win.connect_close_request(move |_| {
            if let Some(c) = w.upgrade() {
                let mut st = c.st.borrow_mut();
                st.acc.stop();
                st.mag.stop();
                st.sock = None;
                if let Some(id) = st.watch.take() {
                    id.remove();
                }
            }
            glib::Propagation::Proceed
        });
        let w = Rc::downgrade(&c);
        c.win.connect_is_active_notify(move |_| {
            if let Some(c) = w.upgrade() {
                c.update_pause();
            }
        });
        let w = Rc::downgrade(&c);
        c.area.add_tick_callback(move |_, _| match w.upgrade() {
            Some(c) => {
                c.on_tick();
                glib::ControlFlow::Continue
            }
            None => glib::ControlFlow::Break,
        });
        Self::every(&c, Duration::from_millis(500), |c| c.update_pause());
        Self::every(&c, Duration::from_secs(3), |c| c.refresh_gps());
        Self::every(&c, Duration::from_secs(2), |c| c.ensure_gpsd());
        c.refresh_gps();
        c
    }

    fn every(c: &Rc<Self>, d: Duration, f: fn(&Compass)) {
        let w = Rc::downgrade(c);
        glib::timeout_add_local(d, move || match w.upgrade() {
            Some(c) => {
                f(&c);
                glib::ControlFlow::Continue
            }
            None => glib::ControlFlow::Break,
        });
    }

    // ---- running or paused ----

    fn update_pause(&self) {
        let paused = !self.win.is_active() || sensors::screen_off();
        let mut st = self.st.borrow_mut();
        if paused != st.paused {
            st.paused = paused;
            if paused {
                st.acc.stop();
                st.mag.stop();
            } else {
                st.acc.start();
                st.mag.start();
            }
            self.area.queue_draw();
        }
    }

    // ---- the GPS ----

    fn refresh_gps(&self) {
        if self.st.borrow().busy {
            return;
        }
        let on = location_on();
        {
            let mut st = self.st.borrow_mut();
            st.gps_on = on;
            if !on {
                st.tpv = serde_json::json!({});
                st.sats = None;
            }
        }
        self.gps_btn.set_active(on);
    }

    fn on_gps(&self, on: bool) {
        if self.st.borrow().busy {
            return;
        }
        let Ok(child) = std::process::Command::new(TITAN_LOCATION).arg(if on { "on" } else { "off" }).spawn() else { return };
        self.st.borrow_mut().busy = true;
        let w = self.weak.borrow().clone();
        glib::child_watch_add_local(glib::Pid(child.id() as i32), move |_, _| {
            if let Some(c) = w.upgrade() {
                c.st.borrow_mut().busy = false;
                c.refresh_gps();
            }
        });
    }

    fn ensure_gpsd(&self) {
        let mut st = self.st.borrow_mut();
        if st.sock.is_some() || !st.gps_on {
            return;
        }
        let Ok(addr) = GPSD.parse() else { return };
        let Ok(mut s) = TcpStream::connect_timeout(&addr, Duration::from_secs(2)) else { return };
        if s.write_all(b"?WATCH={\"enable\":true,\"json\":true}\n").is_err() || s.set_nonblocking(true).is_err() {
            return;
        }
        let fd = s.as_raw_fd();
        st.sock = Some(s);
        st.buf.clear();
        let w = self.weak.borrow().clone();
        let id = glib::source::unix_fd_add_local(fd, glib::IOCondition::IN | glib::IOCondition::HUP | glib::IOCondition::ERR, move |_, _| {
            match w.upgrade() {
                Some(c) => c.on_gpsd(),
                None => glib::ControlFlow::Break,
            }
        });
        st.watch = Some(id);
    }

    fn on_gpsd(&self) -> glib::ControlFlow {
        let mut st = self.st.borrow_mut();
        let mut data = vec![0u8; 65536];
        let n = match st.sock.as_mut().map(|s| s.read(&mut data)) {
            Some(Ok(n)) => n,
            Some(Err(e)) if e.kind() == std::io::ErrorKind::WouldBlock => return glib::ControlFlow::Continue,
            _ => 0,
        };
        if n == 0 {
            st.sock = None;
            st.watch = None;
            return glib::ControlFlow::Break;
        }
        st.buf.extend_from_slice(&data[..n]);
        while let Some(i) = st.buf.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = st.buf.drain(..=i).collect();
            st.gpsd_line(&line[..line.len() - 1]);
        }
        glib::ControlFlow::Continue
    }

    // ---- each frame ----

    fn on_tick(&self) {
        let sub = {
            let mut st = self.st.borrow_mut();
            if st.paused {
                return;
            }
            st.read_sensors();
            if let Some(mut h) = st.raw_heading() {
                let dec = st.declination();
                st.true_north = st.want_true && dec.is_some();
                if st.true_north {
                    h = (h + dec.unwrap()).rem_euclid(360.0);
                }
                st.heading = Some(match st.heading {
                    None => h,
                    Some(o) => {
                        let d = (h - o + 540.0).rem_euclid(360.0) - 180.0;
                        (o + 0.18 * d).rem_euclid(360.0)
                    }
                });
            }
            match st.declination() {
                None => "Magnetic north · a GPS fix once gives true north".to_string(),
                Some(dec) => format!(
                    "{} north · declination {:.1}° {}{}",
                    if st.true_north { "True" } else { "Magnetic" },
                    dec.abs(),
                    ew(dec),
                    if st.live_declination().is_some() { "" } else { " (last fix)" }
                ),
            }
        };
        if self.win.header().subtitle_label().text() != sub {
            self.win.header().set_subtitle(Some(&sub));
        }
        self.area.queue_draw();
    }

    fn on_draw(&self, cr: &cairo::Context, w: f64, h: f64) {
        let st = self.st.borrow();
        let info_w = 220.0;
        let r = ((w - info_w - 30.0) / 2.0).min(h / 2.0 - 22.0);
        let (cx, cy) = (8.0 + r, h / 2.0 + 8.0);
        draw_dial(&st, cr, cx, cy, r);
        draw_info(&st, cr, w - info_w, 6.0, info_w - 4.0);
        if st.paused {
            cr.arc(cx, cy, 46.0, 0.0, 2.0 * PI);
            cr.set_source_rgba(0.06, 0.09, 0.2, 0.85);
            let _ = cr.fill();
            text_centered(cr, "Paused", cx, cy, 13, WHITE, true);
        }
    }
}

fn main() -> glib::ExitCode {
    app::run("org.titanpocket.compass", Some("titan-compass"), move |a| {
        let c = Compass::new(a);
        let win = c.win.clone();
        win.connect_destroy(move |_| {
            let _ = &c;
        });
        win
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words() {
        assert_eq!(fmt_coord(Some(-1.234567), "N", "S"), "1.23457° S");
        assert_eq!(fmt_coord(None, "N", "S"), "—");
        assert_eq!(POINTS[((359.0f64 + 11.25) / 22.5) as usize % 16], "N");
        assert_eq!(POINTS[((100.0f64 + 11.25) / 22.5) as usize % 16], "E");
        assert_eq!(f0(2.5), "2");
        assert_eq!(f0(3.5), "4");
        let mut st_tpv = serde_json::json!({});
        st_tpv["mode"] = 3.into();
        assert_eq!(st_tpv.get("mode").and_then(|m| m.as_i64()), Some(3));
    }
}
