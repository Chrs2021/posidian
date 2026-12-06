//! Broadcast ephemeris (RINEX 3 navigation files) to satellite position and
//! the Doppler a receiver sees, for GPS, BeiDou and GLONASS
//! (tools/gnss/gpseph.py, which this follows formula for formula).
//!
//! GPS and BeiDou orbits from their ICDs (IS-GPS-200 20.3.3.4.3; BeiDou
//! 5.2.4.12 with its geostationary satellites), GLONASS's broadcast state
//! integrated by Runge-Kutta (ICD A.3.1.2); a GLONASS almanac entry by its
//! own model (GloAlm: the node passage nearest the time, J2 precession).
//! Doppler is -(range rate) / the
//! carrier's wavelength, without the receiver's clock drift: the convention
//! of the chip's 02 frames.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

use crate::util::{self, Utc};

pub const MU: f64 = 3.986005e14;
pub const OMEGA_E: f64 = 7.2921151467e-5;
pub const C: f64 = 299792458.0;
pub const F1: f64 = 1575.42e6;
pub const MU_BDS: f64 = 3.986004418e14;
pub const OMEGA_BDS: f64 = 7.2921150e-5;
pub const F_B1I: f64 = 1561.098e6;
pub const MU_GLO: f64 = 3.9860044e14;
pub const J2_GLO: f64 = 1.0826257e-3;
pub const RE_GLO: f64 = 6378136.0;
pub const OMEGA_GLO: f64 = 7.292115e-5;
/// s: GLONASS's broadcast state is good for about +-15 min; far past that is an error
pub const GLO_MAX_SPAN: f64 = 4.0 * 3600.0;

/// (system, number): ('G', PRN), ('C', PRN), ('R', slot)
pub type Key = (char, i32);
pub type Table = BTreeMap<Key, Vec<Rc<Eph>>>;

/// One broadcast ephemeris of any of the three systems. Fields a system
/// doesn't have stay 0.
#[derive(Default, Debug)]
pub struct Eph {
    pub sys: char,
    /// the carrier, Hz
    pub freq: f64,
    /// the reference time, GPS seconds
    pub t_toe: f64,
    // GPS and BeiDou (Keplerian)
    pub af0: f64,
    pub af1: f64,
    pub af2: f64,
    pub iode: f64,
    pub crs: f64,
    pub dn: f64,
    pub m0: f64,
    pub cuc: f64,
    pub e: f64,
    pub cus: f64,
    pub sqrta: f64,
    pub toe: f64,
    pub cic: f64,
    pub omega0: f64,
    pub cis: f64,
    pub i0: f64,
    pub crc: f64,
    pub w: f64,
    pub omegadot: f64,
    pub idot: f64,
    pub week: f64,
    pub sva: f64,
    pub svh: f64,
    pub tgd: f64,
    pub iodc: f64,
    pub fit: f64,
    pub toc: Option<f64>,
    // BeiDou
    pub aode: Option<f64>,
    pub aodc: f64,
    pub tgd2: f64,
    pub prn: i32,
    // GLONASS (PZ-90, km)
    pub mtaun: f64,
    pub gamma: f64,
    pub tk: f64,
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub vx: f64,
    pub vy: f64,
    pub vz: f64,
    pub ax: f64,
    pub ay: f64,
    pub az: f64,
    pub k: i32,
    pub age: f64,
    pub slot: i32,
    /// a GLONASS almanac entry (navsub::glo_almanac): its position comes
    /// from this, not from the state vector above
    pub glo_alm: Option<GloAlm>,
    /// the last state integrated (GLONASS): callers mostly step forward
    pub last: Cell<Option<(f64, [f64; 6])>>,
    /// snapfix's orbit table: knot number -> (x, y, z, clock s)
    pub knots: RefCell<HashMap<i64, [f64; 4]>>,
}

/// A GLONASS almanac entry (ICD 4.5, strings 6-15), in our units: good to a
/// few kilometres for days, enough to aim a search
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GloAlm {
    /// the first ascending node passage of the almanac's day, GPS seconds
    pub t_node: f64,
    /// its longitude, rad (earth-fixed, PZ-90)
    pub lambda: f64,
    /// inclination, rad (63 degrees plus the almanac's correction)
    pub i: f64,
    /// the draconic period of that orbit, s (43200 plus the correction)
    pub tdr: f64,
    /// the period's change per orbit, s
    pub tdr_dot: f64,
    pub e: f64,
    /// argument of perigee, rad
    pub w: f64,
}

/// ECEF position (m) at GPS seconds t from a GLONASS almanac entry: from
/// the node passage before t (orbit W after the almanac's, the period growing
/// by tdr_dot each), the orbit's semi-major axis from its draconic period
/// with J2 (ICD A.3.1.3), the node moving with J2 precession less the earth's
/// turn. Leaves out the ICD's periodic J2 corrections (about a kilometre).
pub fn glo_alm_position(a: &GloAlm, t: f64) -> [f64; 3] {
    let two_pi = 2.0 * std::f64::consts::PI;
    let node = |w: f64| a.t_node + w * a.tdr + w * w * a.tdr_dot;
    let mut w = ((t - a.t_node) / a.tdr).floor();
    while node(w) > t {
        w -= 1.0;
    }
    while node(w + 1.0) <= t {
        w += 1.0;
    }
    let t_w = node(w);
    let tdr = a.tdr + (2.0 * w + 1.0) * a.tdr_dot;
    let n = two_pi / tdr;
    let (e, ci, si) = (a.e, a.i.cos(), a.i.sin());
    let ew = 1.0 + e * a.w.cos();
    let mut sma = (MU_GLO * (tdr / two_pi).powi(2)).cbrt();
    for _ in 0..5 {
        let p = sma * (1.0 - e * e);
        let k = 1.5 * J2_GLO * (RE_GLO / p).powi(2);
        let tosc = tdr / (1.0 - k * ((2.0 - 2.5 * si * si) * (1.0 - e * e).powf(1.5) / (ew * ew) + ew.powi(3) / (1.0 - e * e)));
        sma = (MU_GLO * (tosc / two_pi).powi(2)).cbrt();
    }
    let p = sma * (1.0 - e * e);
    let j = J2_GLO * (RE_GLO / p).powi(2) * n;
    let omdot = -1.5 * j * ci;
    let wdot = 0.75 * j * (5.0 * ci * ci - 1.0);
    let lam = a.lambda + (omdot - OMEGA_GLO) * (t_w - a.t_node);
    let om_w = a.w + wdot * (t_w - a.t_node);
    // at the node the argument of latitude is 0: the true anomaly is -w
    let e0 = 2.0 * (((1.0 - e) / (1.0 + e)).sqrt() * (-om_w / 2.0).tan()).atan();
    let m0 = e0 - e * e0.sin();
    let tk = t - t_w;
    let m = m0 + n * tk;
    let mut ek = m;
    for _ in 0..10 {
        ek = m + e * ek.sin();
    }
    let v = ((1.0 - e * e).sqrt() * ek.sin()).atan2(ek.cos() - e);
    let u = v + om_w + wdot * tk;
    let r = sma * (1.0 - e * ek.cos());
    let om = lam + (omdot - OMEGA_GLO) * tk;
    let (x, y) = (r * u.cos(), r * u.sin());
    [x * om.cos() - y * ci * om.sin(), x * om.sin() + y * ci * om.cos(), y * si]
}

impl Eph {
    /// the satellite clock drift, s/s
    pub fn clock_drift(&self) -> f64 {
        if self.sys == 'R' {
            self.gamma
        } else {
            self.af1
        }
    }
}

/// the ephemeris whose reference time is nearest t (the first of equals)
pub fn nearest(l: &[Rc<Eph>], t: f64) -> &Rc<Eph> {
    let mut best = &l[0];
    for e in &l[1..] {
        if (t - e.t_toe).abs() < (t - best.t_toe).abs() {
            best = e;
        }
    }
    best
}

fn num(line: &str, a: usize, b: usize) -> Result<f64, String> {
    let s = line.get(a.min(line.len())..b.min(line.len())).unwrap_or("").trim().replace('D', "E");
    if s.is_empty() {
        return Ok(0.0);
    }
    s.parse().map_err(|_| format!("not a number: {s:?}"))
}

/// the values of a record: three on its first line, four on each of the others
fn values(rec: &[&str]) -> Result<Vec<f64>, String> {
    let mut v = Vec::with_capacity(3 + 4 * rec.len());
    for k in 0..3 {
        v.push(num(rec[0], 23 + 19 * k, 42 + 19 * k)?);
    }
    for r in &rec[1..] {
        for k in 0..4 {
            v.push(num(r, 4 + 19 * k, 23 + 19 * k)?);
        }
    }
    Ok(v)
}

fn kepler(v: &[f64], e: &mut Eph) {
    e.af0 = v[0];
    e.af1 = v[1];
    e.af2 = v[2];
    e.crs = v[4];
    e.dn = v[5];
    e.m0 = v[6];
    e.cuc = v[7];
    e.e = v[8];
    e.cus = v[9];
    e.sqrta = v[10];
    e.toe = v[11];
    e.cic = v[12];
    e.omega0 = v[13];
    e.cis = v[14];
    e.i0 = v[15];
    e.crc = v[16];
    e.w = v[17];
    e.omegadot = v[18];
    e.idot = v[19];
    e.week = v[21];
    e.sva = v[23];
    e.svh = v[24];
    e.tgd = v[25];
}

/// {(system, number): [ephemeris]} for GPS, BeiDou and GLONASS records of a
/// RINEX 3 navigation file's text; satellites marked unhealthy are left out.
/// GPS only with `gps_only` (gpseph.load; else gpseph.load_gnss).
pub fn parse(text: &str, gps_only: bool) -> Result<BTreeMap<Key, Vec<Eph>>, String> {
    parse_health(text, gps_only, None)
}

/// the satellites whose newest record in a RINEX 3 navigation file marks
/// them unhealthy (parse leaves those records out)
pub fn unhealthy(path: &str) -> std::collections::BTreeSet<Key> {
    let Ok(raw) = std::fs::read(path) else { return Default::default() };
    let mut last = BTreeMap::new();
    let _ = parse_health(&String::from_utf8_lossy(&raw), false, Some(&mut last));
    last.into_iter().filter(|(_, sick)| *sick).map(|(k, _)| k).collect()
}

fn parse_health(text: &str, gps_only: bool, mut health: Option<&mut BTreeMap<Key, bool>>) -> Result<BTreeMap<Key, Vec<Eph>>, String> {
    let lines: Vec<&str> = text.lines().collect();
    let mut i = lines.iter().position(|l| l.contains("END OF HEADER")).ok_or("no END OF HEADER")? + 1;
    let mut out: BTreeMap<Key, Vec<Eph>> = BTreeMap::new();
    let num_of = |l: &str| l.get(1..3).and_then(|s| s.trim().parse::<i32>().ok());
    while i < lines.len() {
        let l = lines[i];
        let sys = l.chars().next().unwrap_or(' ');
        let n = match sys {
            'G' | 'C' => 8,
            'R' if !gps_only => 4,
            _ => {
                i += 1;
                continue;
            }
        };
        if sys == 'C' && gps_only {
            i += 1;
            continue;
        }
        let rec = &lines[i..(i + n).min(lines.len())];
        i += n;
        if rec.len() < n {
            break;
        }
        let number = num_of(l).ok_or_else(|| format!("no satellite number: {l:?}"))?;
        let v = values(rec)?;
        let mut e = Eph { sys, ..Default::default() };
        match sys {
            'G' => {
                kepler(&v, &mut e);
                e.iode = v[3];
                e.iodc = v[26];
                e.fit = v.get(28).copied().unwrap_or(0.0);
                if e.svh != 0.0 {
                    if let Some(h) = health.as_deref_mut() {
                        h.insert((sys, number), true);
                    }
                    continue;
                }
                e.t_toe = e.week * 604800.0 + e.toe;
                e.freq = F1;
            }
            'C' => {
                kepler(&v, &mut e);
                e.aode = Some(v[3]);
                e.tgd2 = v[26];
                e.aodc = v.get(28).copied().unwrap_or(0.0);
                if e.svh != 0.0 {
                    if let Some(h) = health.as_deref_mut() {
                        h.insert((sys, number), true);
                    }
                    continue;
                }
                // BDT week 0 = GPS week 1356; BDT = GPST - 14 s
                e.t_toe = (e.week + 1356.0) * 604800.0 + e.toe + 14.0;
                e.freq = F_B1I;
                e.prn = number;
            }
            _ => {
                let f: Vec<i64> = rec[0]
                    .get(4..23.min(rec[0].len()))
                    .unwrap_or("")
                    .split_whitespace()
                    .map(|x| x.parse::<i64>())
                    .collect::<Result<_, _>>()
                    .map_err(|_| format!("bad GLONASS epoch: {:?}", rec[0]))?;
                if f.len() != 6 {
                    return Err(format!("bad GLONASS epoch: {:?}", rec[0]));
                }
                e.mtaun = v[0];
                e.gamma = v[1];
                e.tk = v[2];
                e.x = v[3];
                e.vx = v[4];
                e.ax = v[5];
                e.svh = v[6];
                e.y = v[7];
                e.vy = v[8];
                e.ay = v[9];
                e.k = v[10] as i32;
                e.z = v[11];
                e.vz = v[12];
                e.az = v[13];
                e.age = v[14];
                if e.svh != 0.0 {
                    if let Some(h) = health.as_deref_mut() {
                        h.insert((sys, number), true);
                    }
                    continue;
                }
                let utc = Utc { year: f[0], month: f[1], day: f[2], hour: f[3], minute: f[4], second: f[5], micro: 0 };
                e.t_toe = util::gps_seconds(utc.unix());
                e.freq = 1602e6 + e.k as f64 * 0.5625e6;
            }
        }
        if let Some(h) = health.as_deref_mut() {
            h.insert((sys, number), false);
        }
        out.entry((sys, number)).or_default().push(e);
    }
    Ok(out)
}

/// a parsed file as a table of shared ephemerides
pub fn table(parsed: BTreeMap<Key, Vec<Eph>>) -> Table {
    parsed.into_iter().map(|(k, l)| (k, l.into_iter().map(Rc::new).collect())).collect()
}

pub fn load(path: &str, gps_only: bool) -> Result<Table, String> {
    let text = std::fs::read(path).map_err(|e| e.to_string())?;
    Ok(table(parse(&String::from_utf8_lossy(&text), gps_only)?))
}

fn kepler_orbit(e: &Eph, t: f64, mu: f64) -> (f64, f64, f64, f64, f64) {
    // (x, y in the orbit plane, inclination, tk, unused)
    let tk = t - e.t_toe;
    let a = e.sqrta * e.sqrta;
    let n = (mu / (a * a * a)).sqrt() + e.dn;
    let m = e.m0 + n * tk;
    let mut ek = m;
    for _ in 0..10 {
        ek = m + e.e * ek.sin();
    }
    let v = ((1.0 - e.e * e.e).sqrt() * ek.sin()).atan2(ek.cos() - e.e);
    let phi = v + e.w;
    let (s2, c2) = ((2.0 * phi).sin(), (2.0 * phi).cos());
    let u = phi + (e.cus * s2 + e.cuc * c2);
    let r = a * (1.0 - e.e * ek.cos()) + (e.crs * s2 + e.crc * c2);
    let i = e.i0 + (e.cis * s2 + e.cic * c2) + e.idot * tk;
    (r * u.cos(), r * u.sin(), i, tk, 0.0)
}

/// GPS ECEF position (m) at GPS seconds t
pub fn position(e: &Eph, t: f64) -> [f64; 3] {
    let (x, y, i, tk, _) = kepler_orbit(e, t, MU);
    let om = e.omega0 + (e.omegadot - OMEGA_E) * tk - OMEGA_E * e.toe;
    [x * om.cos() - y * i.cos() * om.sin(), x * om.sin() + y * i.cos() * om.cos(), y * i.sin()]
}

pub fn bds_geo(prn: i32) -> bool {
    (1..6).contains(&prn) || (59..64).contains(&prn)
}

fn bds_position(e: &Eph, t: f64) -> [f64; 3] {
    let (x, y, i, tk, _) = kepler_orbit(e, t, MU_BDS);
    let toe = e.toe;
    // an almanac entry (iode -1) of a geostationary satellite takes the
    // ordinary formula (its inclination counted from 0)
    if bds_geo(e.prn) && e.iode != -1.0 {
        // geostationary: the orbit in an inertial-ish frame, then rotated by
        // the earth's turn and -5 degrees about x (BDS ICD 5.2.4.12)
        let om = e.omega0 + e.omegadot * tk - OMEGA_BDS * toe;
        let xg = x * om.cos() - y * i.cos() * om.sin();
        let yg = x * om.sin() + y * i.cos() * om.cos();
        let zg = y * i.sin();
        let f = (-5.0f64).to_radians();
        let y1 = yg * f.cos() + zg * f.sin();
        let z1 = -yg * f.sin() + zg * f.cos();
        let th = OMEGA_BDS * tk;
        return [xg * th.cos() + y1 * th.sin(), -xg * th.sin() + y1 * th.cos(), z1];
    }
    let om = e.omega0 + (e.omegadot - OMEGA_BDS) * tk - OMEGA_BDS * toe;
    [x * om.cos() - y * i.cos() * om.sin(), x * om.sin() + y * i.cos() * om.cos(), y * i.sin()]
}

fn glo_deriv(s: &[f64; 6], acc: &[f64; 3]) -> [f64; 6] {
    let [x, y, z, vx, vy, vz] = *s;
    let r2 = x * x + y * y + z * z;
    let r3 = r2 * r2.sqrt();
    let a = 1.5 * J2_GLO * MU_GLO * RE_GLO * RE_GLO / r2 / r3;
    let b = 5.0 * z * z / r2;
    let c = -MU_GLO / r3 - a * (1.0 - b);
    let w2 = OMEGA_GLO * OMEGA_GLO;
    [
        vx,
        vy,
        vz,
        (c + w2) * x + 2.0 * OMEGA_GLO * vy + acc[0],
        (c + w2) * y - 2.0 * OMEGA_GLO * vx + acc[1],
        (c - 2.0 * a) * z + acc[2],
    ]
}

/// the broadcast state integrated to t (Runge-Kutta 4 in steps of at most 60 s)
fn glo_position(e: &Eph, t: f64) -> Result<[f64; 3], String> {
    let mut s = [e.x * 1e3, e.y * 1e3, e.z * 1e3, e.vx * 1e3, e.vy * 1e3, e.vz * 1e3];
    let acc = [e.ax * 1e3, e.ay * 1e3, e.az * 1e3];
    let mut t_from = e.t_toe;
    if let Some((tl, sl)) = e.last.get() {
        if (t - tl).abs() < (t - t_from).abs() {
            t_from = tl;
            s = sl;
        }
    }
    let dt = t - t_from;
    if dt.abs() > GLO_MAX_SPAN {
        // a solver's runaway time error once asked for a position days away,
        // which is hours of integration
        return Err(format!("GLONASS orbit asked {dt:.0} s from its reference time"));
    }
    let n = ((dt.abs() / 60.0).ceil() as i64).max(1);
    let h = dt / n as f64;
    let add = |s: &[f64; 6], k: &[f64; 6], f: f64| {
        let mut o = [0.0; 6];
        for j in 0..6 {
            o[j] = s[j] + f * k[j];
        }
        o
    };
    for _ in 0..n {
        let k1 = glo_deriv(&s, &acc);
        let k2 = glo_deriv(&add(&s, &k1, h / 2.0), &acc);
        let k3 = glo_deriv(&add(&s, &k2, h / 2.0), &acc);
        let k4 = glo_deriv(&add(&s, &k3, h), &acc);
        for j in 0..6 {
            s[j] += h / 6.0 * (k1[j] + 2.0 * k2[j] + 2.0 * k3[j] + k4[j]);
        }
    }
    e.last.set(Some((t, s)));
    Ok([s[0], s[1], s[2]])
}

/// ECEF position (m) at GPS seconds t, any of the three systems
pub fn position_any(e: &Eph, t: f64) -> Result<[f64; 3], String> {
    match e.sys {
        'C' => Ok(bds_position(e, t)),
        'R' => match &e.glo_alm {
            Some(a) => Ok(glo_alm_position(a, t)),
            None => glo_position(e, t),
        },
        _ => Ok(position(e, t)),
    }
}

/// (Doppler Hz on the satellite's own carrier, elevation deg) seen from rx
/// (ECEF) at GPS seconds t
pub fn look_any(e: &Eph, t: f64, rx: &[f64; 3], lat: f64, lon: f64) -> Result<(f64, f64), String> {
    let omega = match e.sys {
        'C' => OMEGA_BDS,
        'R' => OMEGA_GLO,
        _ => OMEGA_E,
    };
    let rng = |tt: f64| -> Result<(f64, [f64; 3]), String> {
        let mut tau = 0.075;
        let mut d = [0.0; 3];
        for _ in 0..2 {
            let s = position_any(e, tt - tau)?;
            let th = omega * tau;
            let s = [s[0] * th.cos() + s[1] * th.sin(), -s[0] * th.sin() + s[1] * th.cos(), s[2]];
            d = [s[0] - rx[0], s[1] - rx[1], s[2] - rx[2]];
            tau = norm(&d) / C;
        }
        Ok((tau * C, d))
    };
    let (r1, _) = rng(t + 0.5)?;
    let (r0, d) = rng(t - 0.5)?;
    let rate = r1 - r0 - e.clock_drift() * C;
    let (la, lo) = (lat.to_radians(), lon.to_radians());
    let up = [la.cos() * lo.cos(), la.cos() * lo.sin(), la.sin()];
    let el = ((d[0] * up[0] + d[1] * up[1] + d[2] * up[2]) / norm(&d)).asin().to_degrees();
    Ok((-rate * e.freq / C, el))
}

pub fn norm(v: &[f64; 3]) -> f64 {
    (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt()
}

pub fn ecef(lat: f64, lon: f64, h: f64) -> [f64; 3] {
    let (a, f) = (6378137.0, 1.0 / 298.257223563);
    let e2 = f * (2.0 - f);
    let (la, lo) = (lat.to_radians(), lon.to_radians());
    let n = a / (1.0 - e2 * la.sin().powi(2)).sqrt();
    [(n + h) * la.cos() * lo.cos(), (n + h) * la.cos() * lo.sin(), (n * (1.0 - e2) + h) * la.sin()]
}

/// (lat, lon) in degrees of an ECEF point
pub fn ecef_latlon(r: &[f64; 3]) -> (f64, f64) {
    let (a, f) = (6378137.0, 1.0 / 298.257223563);
    let e2 = f * (2.0 - f);
    let lon = r[1].atan2(r[0]);
    let p = r[0].hypot(r[1]);
    let mut lat = r[2].atan2(p * (1.0 - e2));
    for _ in 0..5 {
        let n = a / (1.0 - e2 * lat.sin().powi(2)).sqrt();
        lat = (r[2] + e2 * n * lat.sin()).atan2(p);
    }
    (lat.to_degrees(), lon.to_degrees())
}

/// height above the ellipsoid of an ECEF point
pub fn height(r: &[f64; 3]) -> f64 {
    let (la, lo) = ecef_latlon(r);
    norm(r) - norm(&ecef(la, lo, 0.0))
}

/// add e to table[key] unless that GPS issue (IODE and toe) is there; true if it was new
pub fn add_issue(table: &mut Table, key: Key, e: &Rc<Eph>) -> bool {
    let l = table.entry(key).or_default();
    if l.iter().any(|x| x.iode == e.iode && x.toe == e.toe) {
        return false;
    }
    l.push(e.clone());
    true
}

/// the same issue of any system (the daemon's same_issue): reference times
/// within a second and the same AODE (GPS and GLONASS have none)
pub fn same_issue(a: &Eph, b: &Eph) -> bool {
    (a.t_toe - b.t_toe).abs() < 1.0 && a.aode == b.aode
}

/// add e to table[key] unless the same issue is there; true if it was new
pub fn add_same(table: &mut Table, key: Key, e: &Rc<Eph>) -> bool {
    let l = table.entry(key).or_default();
    if l.iter().any(|x| same_issue(x, e)) {
        return false;
    }
    l.push(e.clone());
    true
}
