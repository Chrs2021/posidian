//! The motion sensors for our apps (titan_sensors.py's, in Rust): titan-sensord's streams when
//! the server runs (docs/sensord.md), else the SCP hub's IIO devices read directly, one of their
//! buffers this reader's own (titan_sensors::Source). Readings are in Android's device axes (x
//! right, y to the top of the screen, z out of it): m/s² (acc), rad/s (gyro), µT (mag).
//!
//! On Linux the hub doesn't calibrate the magnetometer (the server's accuracy stays below 2):
//! MagCal fits its hard-iron offset, kept in ~/.local/share/titan-sensors/mag.json (the Python
//! apps' file). Heading is where the phone points, tilt-compensated (titan_sensors.Heading).

pub use titan_sensors::Source;

use std::path::PathBuf;

/// titan-powerkey's flag: the panel is blanked
pub fn screen_off() -> bool {
    std::path::Path::new("/run/titan/screen.off").exists()
}

/// the accelerometer at hz, or None if there's none to read
pub fn accel(hz: u32) -> Option<Source> {
    Source::open("acc", hz, false)
}

/// one stream, started and stopped as an app needs it (titan_sensors.Sensor)
pub struct Sensor {
    pub name: String,
    pub hz: u32,
    src: Option<Source>,
    /// the last reading's accuracy (0-3)
    pub status: u8,
    /// when it was started, and when it last gave a reading (or started)
    pub started: Option<std::time::Instant>,
    pub last: Option<std::time::Instant>,
}

impl Sensor {
    pub fn new(name: &str, hz: u32) -> Self {
        Sensor { name: name.into(), hz, src: None, status: 0, started: None, last: None }
    }

    /// the server runs, or the sensor's IIO device is there
    pub fn available(&self) -> bool {
        std::path::Path::new(&titan_sensors::sock_path()).exists()
            || titan_sensors::iio::kind(&self.name).and_then(titan_sensors::iio::device).is_some()
    }

    pub fn start(&mut self) -> bool {
        if self.src.is_none() {
            self.src = Source::open(&self.name, self.hz, false);
            if self.src.is_some() {
                let now = std::time::Instant::now();
                self.started = Some(now);
                self.last = Some(now);
            }
        }
        self.src.is_some()
    }

    pub fn stop(&mut self) {
        self.src = None;
    }

    /// started (Python's fd >= 0)
    pub fn running(&self) -> bool {
        self.src.is_some()
    }

    /// the readings waiting: (time s, [x, y, z], accuracy). When the server goes away it carries
    /// on reading directly if it can.
    pub fn read(&mut self) -> Vec<(f64, [f64; 3], u8)> {
        let Some(src) = self.src.as_mut() else { return Vec::new() };
        match src.read_accuracy() {
            Some(v) => {
                if let Some(last) = v.last() {
                    self.status = last.2;
                    self.last = Some(std::time::Instant::now());
                }
                v
            }
            None => {
                self.src = None;
                self.start();
                Vec::new()
            }
        }
    }
}

fn state_dir() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/root".into())).join(".local/share/titan-sensors")
}

fn load(name: &str) -> Option<serde_json::Value> {
    serde_json::from_slice(&std::fs::read(state_dir().join(name)).ok()?).ok()
}

fn save(name: &str, data: &serde_json::Value) {
    let dir = state_dir();
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let p = dir.join(name);
    let tmp = dir.join(format!("{name}.tmp"));
    if std::fs::write(&tmp, data.to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, &p);
    }
}

pub type V3 = [f64; 3];

/// seconds after starting the gyro: its first readings swing
pub const GYRO_SETTLE: f64 = 0.6;

/// The gyro's zero offset, learned while the phone lies still: when the rate stays within a band
/// around its own recent mean for 0.4 s, that mean (slowly) becomes the bias. Kept in
/// ~/.local/share/titan-sensors/gyro.json (the Python apps' file).
pub struct GyroBias {
    pub b: V3,
    pub learned: bool,
    win: std::collections::VecDeque<(f64, V3)>,
    pub still: bool,
}

impl Default for GyroBias {
    fn default() -> Self {
        Self::new()
    }
}

impl GyroBias {
    pub fn new() -> Self {
        let saved = load("gyro.json").and_then(|s| {
            let a = s.get("bias")?.as_array()?.clone();
            Some([a.first()?.as_f64()?, a.get(1)?.as_f64()?, a.get(2)?.as_f64()?])
        });
        GyroBias { b: saved.unwrap_or([0.0; 3]), learned: saved.is_some(), win: Default::default(), still: false }
    }

    pub fn feed(&mut self, ts: f64, w: V3) {
        self.win.push_back((ts, w));
        while self.win.front().is_some_and(|f| ts - f.0 > 0.4) {
            self.win.pop_front();
        }
        if self.win.len() < 20 {
            self.still = false;
            return;
        }
        let n = self.win.len() as f64;
        let mut mean = [0.0; 3];
        for (_, v) in &self.win {
            for i in 0..3 {
                mean[i] += v[i] / n;
            }
        }
        let spread = self.win.iter().flat_map(|(_, v)| (0..3).map(move |i| (v[i] - mean[i]).abs())).fold(0.0, f64::max);
        self.still = spread < 0.04 && mean.iter().all(|m| m.abs() < 0.35);
        if self.still {
            let k = if self.learned { 0.05 } else { 0.3 };
            for i in 0..3 {
                self.b[i] += k * (mean[i] - self.b[i]);
            }
            self.learned = true;
        }
    }

    pub fn correct(&self, w: V3) -> V3 {
        [w[0] - self.b[0], w[1] - self.b[1], w[2] - self.b[2]]
    }

    pub fn save(&self) {
        if self.learned {
            save("gyro.json", &serde_json::json!({"bias": self.b}));
        }
    }
}

pub fn dot(a: &V3, b: &V3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

pub fn len(a: &V3) -> f64 {
    dot(a, a).sqrt()
}

pub fn cross(a: &V3, b: &V3) -> V3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

pub fn norm(v: &V3) -> Option<V3> {
    let m = len(v);
    if m > 1e-9 { Some([v[0] / m, v[1] / m, v[2] / m]) } else { None }
}

/// a low-pass step: o + k (n - o)
pub fn smooth(o: &Option<V3>, n: &V3, k: f64) -> V3 {
    match o {
        None => *n,
        Some(o) => [o[0] + k * (n[0] - o[0]), o[1] + k * (n[1] - o[1]), o[2] + k * (n[2] - o[2])],
    }
}

/// The magnetometer's hard-iron offset: a sphere fitted (least squares) to readings from many
/// directions. Turning the phone through a figure eight gathers them; the fit is kept when it
/// is tight.
pub struct MagCal {
    pub c: Option<V3>,
    pub r: Option<f64>,
    pts: Vec<V3>,
    pub fit_err: Option<f64>,
    err_raw: Option<f64>,
    err_fit: Option<f64>,
    pub using_fit: bool,
}

impl Default for MagCal {
    fn default() -> Self {
        Self::new()
    }
}

impl MagCal {
    pub const MIN_POINTS: usize = 40;

    pub fn new() -> Self {
        let saved = load("mag.json");
        let c = saved.as_ref().and_then(|s| {
            let a = s.get("centre")?.as_array()?;
            Some([a.first()?.as_f64()?, a.get(1)?.as_f64()?, a.get(2)?.as_f64()?])
        });
        let r = saved.as_ref().and_then(|s| s.get("radius")?.as_f64());
        let (c, r) = if c.is_some() && r.is_some() { (c, r) } else { (None, None) };
        MagCal { c, r, pts: Vec::new(), fit_err: None, err_raw: None, err_fit: None, using_fit: false }
    }

    pub fn calibrated(&self) -> bool {
        self.c.is_some()
    }

    /// 0..1: how much of the sphere the gathered points cover (by octant and axis, roughly)
    pub fn coverage(&self) -> f64 {
        if self.pts.is_empty() {
            return 0.0;
        }
        let n = self.pts.len() as f64;
        let mut cx = [0.0; 3];
        for p in &self.pts {
            for i in 0..3 {
                cx[i] += p[i] / n;
            }
        }
        let mut octs = std::collections::HashSet::new();
        for p in &self.pts {
            octs.insert((p[0] > cx[0], p[1] > cx[1], p[2] > cx[2]));
        }
        (octs.len() as f64 / 8.0 * (n / Self::MIN_POINTS as f64).min(1.0)).min(1.0)
    }

    pub fn feed(&mut self, m: V3) {
        for p in &self.pts {
            if (p[0] - m[0]).powi(2) + (p[1] - m[1]).powi(2) + (p[2] - m[2]).powi(2) < 36.0 {
                return; // 6 µT apart
            }
        }
        self.pts.push(m);
        if self.pts.len() > 300 {
            self.pts.remove(0);
        }
        if self.pts.len() >= Self::MIN_POINTS && self.pts.len() % 5 == 0 && self.coverage() >= 0.99 {
            self.fit();
        }
    }

    fn fit(&mut self) {
        // |m|² = 2 m·c + k: linear in (c, k); normal equations, 4x4
        let mut a = [[0.0f64; 5]; 4];
        for p in &self.pts {
            let row = [2.0 * p[0], 2.0 * p[1], 2.0 * p[2], 1.0];
            let rhs = dot(p, p);
            for i in 0..4 {
                for j in 0..4 {
                    a[i][j] += row[i] * row[j];
                }
                a[i][4] += row[i] * rhs;
            }
        }
        for i in 0..4 {
            let mut piv = i;
            for r in i..4 {
                if a[r][i].abs() > a[piv][i].abs() {
                    piv = r;
                }
            }
            if a[piv][i].abs() < 1e-9 {
                return;
            }
            a.swap(i, piv);
            for r in 0..4 {
                if r != i {
                    let f = a[r][i] / a[i][i];
                    for c in i..5 {
                        a[r][c] -= f * a[i][c];
                    }
                }
            }
        }
        let c = [a[0][4] / a[0][0], a[1][4] / a[1][1], a[2][4] / a[2][2]];
        let k = a[3][4] / a[3][3];
        let r2 = k + dot(&c, &c);
        if r2 <= 0.0 {
            return;
        }
        let r = r2.sqrt();
        let n = self.pts.len() as f64;
        let err = (self
            .pts
            .iter()
            .map(|p| (len(&[p[0] - c[0], p[1] - c[1], p[2] - c[2]]) - r).powi(2))
            .sum::<f64>()
            / n)
            .sqrt();
        self.fit_err = Some(err);
        if 15.0 < r && r < 90.0 && err < 0.08 * r {
            self.c = Some(c);
            self.r = Some(r);
            save("mag.json", &serde_json::json!({"centre": c, "radius": r}));
        }
    }

    /// The reading with the offset taken off, unless the hub has already done it: during a
    /// session it may start applying its own calibration while still reporting status 0.
    /// Whichever version's strength stays closer to the fitted field's wins (low-passed, so it
    /// doesn't flicker).
    pub fn correct(&mut self, m: V3) -> V3 {
        let (Some(c), Some(r)) = (self.c, self.r) else { return m };
        let fit = [m[0] - c[0], m[1] - c[1], m[2] - c[2]];
        let e_raw = (len(&m) - r).abs();
        let e_fit = (len(&fit) - r).abs();
        let er = self.err_raw.unwrap_or(e_raw) * 0.9 + 0.1 * e_raw;
        let ef = self.err_fit.unwrap_or(e_fit) * 0.9 + 0.1 * e_fit;
        self.err_raw = Some(er);
        self.err_fit = Some(ef);
        self.using_fit = ef <= er;
        if self.using_fit { fit } else { m }
    }

    pub fn restart(&mut self) {
        self.pts.clear();
        self.fit_err = None;
    }
}

/// where the phone points: tilt-compensated from gravity g and the field m (Android's
/// getRotationMatrix: east = field × gravity, north = gravity × east). The top edge's direction
/// while the phone is fairly flat, the camera's when it's upright (55-125° of tilt, with
/// hysteresis; face down is the top edge again). Degrees clockwise from magnetic north, and the
/// tilt; `back` is the mode, kept between calls.
pub fn heading_of(g: &V3, m: &V3, back: &mut bool) -> Option<(f64, f64)> {
    let a = norm(g)?;
    let h = norm(&cross(m, g))?; // east
    let mm = cross(&a, &h); // north
    let tilt = a[2].clamp(-1.0, 1.0).acos().to_degrees();
    if !*back && 55.0 < tilt && tilt < 125.0 {
        *back = true;
    } else if *back && !(45.0 < tilt && tilt < 135.0) {
        *back = false;
    }
    let (e, n) = if *back { (-h[2], -mm[2]) } else { (h[1], mm[1]) };
    Some((e.atan2(n).to_degrees().rem_euclid(360.0), tilt))
}

/// (total, horizontal, dip in degrees) of the field; the dip is positive where the field
/// points down (north of the magnetic equator)
pub fn field_parts(g: &V3, m: &V3) -> Option<(f64, f64, f64)> {
    let a = norm(g)?;
    let up = dot(m, &a);
    let f = len(m);
    let hz = (f * f - up * up).max(0.0).sqrt();
    Some((f, hz, (-up).atan2(hz).to_degrees()))
}

/// a magnet or steel nearby: Earth's horizontal field is 12 µT or more outside the polar
/// regions, its total 20-70 µT
pub fn disturbed(g: &V3, m: &V3) -> bool {
    match field_parts(g, m) {
        Some((f, hz, _)) => hz < 12.0 || !(20.0..=70.0).contains(&f),
        None => false,
    }
}

/// Where the phone points, for apps that only need that (Maps): titan_sensors.Heading.
///
/// quality() doesn't take a calibration on trust: a saved fit goes stale when the phone's own
/// magnetism changes (a case, a magnet), and the hub's "calibrated" output can carry an offset
/// too. Corrected readings must be about as strong as the fitted field, and their angle to
/// gravity (the dip) must stay put as the phone turns: Earth's field makes the same angle with
/// gravity however the phone is held, a leftover offset doesn't.
pub struct Heading {
    pub acc: Sensor,
    pub mag: Sensor,
    pub cal: MagCal,
    pub g: Option<V3>,
    pub m: Option<V3>,
    pub back: bool,
    pub tilt: f64,
    pub hub: bool,
    seen: Vec<(V3, f64)>,
    pub steady: Option<bool>,
    still: bool,
    strong: bool,
}

impl Heading {
    /// corrected |B| off the fit's by this fraction: good again below the first, stale above
    /// the second
    const STRENGTH_TOL: (f64, f64) = (0.08, 0.12);
    /// m/s²: a reading this close to the smoothed gravity is held still
    const STILL: f64 = 0.3;
    /// degrees: the dip's spread across orientations, at most
    const DIP_SPREAD: f64 = 8.0;

    pub fn new(hz: u32) -> Self {
        Heading {
            acc: Sensor::new("acc", hz),
            mag: Sensor::new("mag", hz),
            cal: MagCal::new(),
            g: None,
            m: None,
            back: false,
            tilt: 0.0,
            hub: false,
            seen: Vec::new(),
            steady: None,
            still: false,
            strong: true,
        }
    }

    pub fn available(&self) -> bool {
        self.mag.available() && self.acc.available()
    }

    pub fn start(&mut self) {
        self.acc.start();
        self.mag.start();
    }

    pub fn stop(&mut self) {
        self.acc.stop();
        self.mag.stop();
    }

    /// read what's waiting; the heading, or None
    pub fn update(&mut self) -> Option<f64> {
        for (_, a, _) in self.acc.read() {
            let g = smooth(&self.g, &a, 0.2);
            self.g = Some(g);
            self.still = len(&[a[0] - g[0], a[1] - g[1], a[2] - g[2]]) < Self::STILL;
        }
        for (_, b, st) in self.mag.read() {
            let hub = st >= 2;
            let c = self.cal.c;
            let mut b = b;
            if !hub {
                // the hub's own calibration isn't there
                self.cal.feed(b);
                b = self.cal.correct(b);
            }
            if hub != self.hub || self.cal.c != c {
                // another correction: start over
                self.hub = hub;
                self.seen.clear();
                self.steady = None;
                self.m = None;
            }
            self.m = Some(smooth(&self.m, &b, 0.2));
        }
        self.check_dip();
        self.heading()
    }

    /// note the dip in each new orientation (held still, no hand acceleration), new when the
    /// field points 20° or more away from every one seen; steady once three or more agree
    fn check_dip(&mut self) {
        let (Some(g), Some(m)) = (self.g, self.m) else { return };
        let (gn, f) = (len(&g), len(&m));
        if !self.still || gn < 1.0 || f < 1e-6 {
            return;
        }
        let a = [g[0] / gn, g[1] / gn, g[2] / gn];
        let fu = [m[0] / f, m[1] / f, m[2] / f];
        let apart = 20f64.to_radians().cos();
        if self.seen.iter().any(|(s, _)| dot(&fu, s) > apart) {
            return;
        }
        let dip = (-dot(&a, &fu)).clamp(-1.0, 1.0).asin().to_degrees();
        self.seen.push((fu, dip));
        if self.seen.len() > 24 {
            self.seen.remove(0);
        }
        if self.seen.len() >= 3 {
            let n = self.seen.len() as f64;
            let mu = self.seen.iter().map(|s| s.1).sum::<f64>() / n;
            let sd = (self.seen.iter().map(|s| (s.1 - mu).powi(2)).sum::<f64>() / n).sqrt();
            self.steady = Some(sd <= Self::DIP_SPREAD);
        }
    }

    pub fn heading(&mut self) -> Option<f64> {
        let (g, m) = (self.g?, self.m?);
        let (h, tilt) = heading_of(&g, &m, &mut self.back)?;
        self.tilt = tilt;
        Some(h)
    }

    /// 0 (unreliable) .. 3 (good). A dip that wanders as the phone turns is 0 whatever claims a
    /// calibration; otherwise the hub's accuracy when it calibrates, else MagCal's fit if the
    /// field is as strong as it says (1 if not: stale).
    pub fn quality(&mut self) -> u8 {
        if self.steady == Some(false) {
            return 0;
        }
        if self.hub {
            return self.mag.status;
        }
        let Some(r) = self.cal.r else { return 0 };
        if let Some(m) = self.m {
            let off = (len(&m) - r).abs() / r;
            if off > Self::STRENGTH_TOL.1 {
                self.strong = false;
            } else if off < Self::STRENGTH_TOL.0 {
                self.strong = true;
            }
        }
        if self.strong { 3 } else { 1 }
    }

    pub fn disturbed(&self) -> bool {
        match (self.g, self.m) {
            (Some(g), Some(m)) => disturbed(&g, &m),
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heading_and_fit() {
        // flat, top edge to magnetic north: the field's horizontal part along +y, dipping down
        let g = [0.0, 0.0, 9.8];
        let m = [0.0, 20.0, -40.0];
        let mut back = false;
        let (h, tilt) = heading_of(&g, &m, &mut back).unwrap();
        assert!(h.abs() < 1e-6 || (h - 360.0).abs() < 1e-6);
        assert!(tilt < 1e-6 && !back);
        // top edge to the east: north is to the left (-x)
        let (h, _) = heading_of(&g, &[-20.0, 0.0, -40.0], &mut back).unwrap();
        assert!((h - 90.0).abs() < 1e-6, "{h}");
        let (f, hz, dip) = field_parts(&g, &m).unwrap();
        assert!((f - 44.72).abs() < 0.01 && (hz - 20.0).abs() < 1e-9 && (dip - 63.43).abs() < 0.01);
        assert!(!disturbed(&g, &m));
        // a sphere of 45 µT about (10, -50, 5): the fit finds it
        let mut cal = MagCal { c: None, r: None, pts: Vec::new(), fit_err: None, err_raw: None, err_fit: None, using_fit: false };
        let mut k = 0;
        for i in 0..12 {
            for j in 0..12 {
                let (th, ph) = (i as f64 * 0.52 + 0.1, j as f64 * 0.26 + 0.05);
                let p = [10.0 + 45.0 * ph.sin() * th.cos(), -50.0 + 45.0 * ph.sin() * th.sin(), 5.0 + 45.0 * ph.cos()];
                cal.pts.push(p);
                k += 1;
            }
        }
        assert_eq!(k, 144);
        cal.fit_points_for_test();
        let c = cal.c.unwrap();
        assert!((c[0] - 10.0).abs() < 1e-6 && (c[1] + 50.0).abs() < 1e-6 && (cal.r.unwrap() - 45.0).abs() < 1e-6);
    }

    impl MagCal {
        fn fit_points_for_test(&mut self) {
            // fit() without saving to the user's state
            let home = std::env::var_os("HOME");
            unsafe { std::env::set_var("HOME", std::env::temp_dir()) };
            self.fit();
            match home {
                Some(h) => unsafe { std::env::set_var("HOME", h) },
                None => unsafe { std::env::remove_var("HOME") },
            }
        }
    }
}
