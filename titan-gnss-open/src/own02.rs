//! Our own channel assignments (tools/gnss/own02.py, regenerate()): every
//! write group's 02 frames replaced by frames for the satellites above the
//! horizon at that moment, with their Doppler from the ephemeris plus the
//! search term, and every 03 satellite list by theirs.

use std::collections::{HashMap, HashSet};

use crate::eph::{self, Key, Table};
use crate::util::{hex, parse_hex, pyround};

const BDS_OFFSET: f64 = -494.0; // Hz, libmnl's BeiDou 02 against ours (preloader clock)
const GLO_OFFSET: (f64, f64) = (483.0, 13.4); // Hz: a + b k for GLONASS channel k
const PPM_REF: f64 = 24.4;

/// How old a GLONASS broadcast orbit may be to aim a search (the broadcast
/// file lags real time by over an hour)
pub const GLO_AGE: f64 = 3.0 * 3600.0;

/// How far from its reference time an orbit may be and still aim a search:
/// an almanac entry of any system (iode -1: navsub::almanac, bds_almanac,
/// glo_almanac) state::ALMANAC_MAX_AGE, a GLONASS broadcast orbit GLO_AGE,
/// any other ephemeris 4 h
pub fn aim_age(sys: char, e: &eph::Eph) -> f64 {
    if e.iode == -1.0 {
        crate::state::ALMANAC_MAX_AGE
    } else if sys == 'R' {
        GLO_AGE
    } else {
        4.0 * 3600.0
    }
}

/// the orbit nearest t that is within aim_age of it (the first of equals),
/// so an almanac entry aims where the ephemeris beside it is too old
pub fn nearest_aim(l: &[std::rc::Rc<eph::Eph>], t: f64, sys: char) -> Option<&std::rc::Rc<eph::Eph>> {
    l.iter().filter(|e| (t - e.t_toe).abs() <= aim_age(sys, e)).min_by(|a, b| (t - a.t_toe).abs().total_cmp(&(t - b.t_toe).abs()))
}

/// (BeiDou's offset, GLONASS's a, b) for GPS's offset and the clock's error
pub fn offsets(offset: f64, clock_ppm: f64) -> (f64, f64, f64) {
    let s = clock_ppm / PPM_REF;
    (offset + (BDS_OFFSET + 150.0) * s, offset + (GLO_OFFSET.0 + 150.0) * s, GLO_OFFSET.1 * s)
}

pub fn con_byte(sys: char) -> u8 {
    match sys {
        'R' => 0x10,
        'C' => 0x20,
        _ => 0x01,
    }
}

/// a satellite above the mask: (elevation, constellation byte, 02 satellite byte, key)
pub type Vis = (f64, u8, i32, Key);

/// the satellites above the mask at GPS seconds t, highest first (GLONASS:
/// one satellite per channel)
pub fn visible(gnss: &Table, rx: &[f64; 3], lat: f64, lon: f64, t: f64, mask: f64) -> Result<Vec<Vis>, String> {
    let mut out: HashMap<(u8, i32), Vis> = HashMap::new();
    for (key, l) in gnss {
        if l.is_empty() {
            continue;
        }
        let Some(e) = nearest_aim(l, t, key.0) else { continue };
        let (_, el) = eph::look_any(e, t, rx, lat, lon)?;
        if el < mask {
            continue;
        }
        let sat = if key.0 == 'R' { e.k + 8 } else { key.1 };
        if key.0 == 'C' && sat > 63 {
            continue;
        }
        let k = (con_byte(key.0), sat);
        if out.get(&k).map_or(true, |o| el > o.0) {
            out.insert(k, (el, k.0, sat, *key));
        }
    }
    let mut v: Vec<Vis> = out.into_values().collect();
    v.sort_by(|a, b| b.0.total_cmp(&a.0).then(b.1.cmp(&a.1)).then(b.2.cmp(&a.2)).then(b.3.cmp(&a.3)));
    Ok(v)
}

/// The Doppler and sky tables kept between the pieces of one session
#[derive(Default)]
pub struct Cache {
    memo: HashMap<(Key, i64, u64, u64), f64>,
    sky: HashMap<i64, Vec<Vis>>,
}

/// What the daemon aims each piece with
pub struct Aim {
    /// the common term (GLONASS's and BeiDou's, and GPS's without gps_offset), Hz
    pub offset: f64,
    pub clock_ppm: f64,
    /// {(constellation byte, 02 satellite byte): in full lock}: the track form
    pub tracked: Option<HashMap<(u8, i32), bool>>,
    /// the GPS search frames' window, Hz (instead of the template's 512)
    pub gps_window: Option<i64>,
    pub gps_offset: Option<f64>,
    /// (GPS satellites, offset): those satellites take that offset instead
    pub gps_hold: Option<(HashSet<i32>, f64)>,
    /// {(constellation byte, 02 satellite byte): (shift Hz, window Hz)}
    pub per_sat: HashMap<(u8, i32), (f64, Option<i64>)>,
}

/// Bytes 12-19 of a 02 frame for a satellite the chip tracks: in full lock, not
const TRACK_02: [(u8, &str, &str); 3] = [
    (0x01, "1e00040001034100", "1e00040001034300"),
    (0x10, "2100030001030100", "2100030001030300"),
    (0x20, "2100040001034100", "2100040001034300"),
];

fn put_window(q: &mut [u8], w: i64) {
    q[12..14].copy_from_slice(&((w + 7) as u16).to_le_bytes());
    q[14..16].copy_from_slice(&(w as u16).to_le_bytes());
}

/// the script's lines with every write group's 02 frames and 03 lists for
/// the satellites above the horizon (session start t0, GPS seconds);
/// returns (lines, frames written, satellites at the start)
pub fn regenerate(
    lines: &[String], gnss: &Table, rx: &[f64; 3], lat: f64, lon: f64, t0: f64, aim: &Aim, cache: &mut Cache,
) -> Result<(Vec<String>, usize, usize), String> {
    let mut tmpl: HashMap<u8, Vec<u8>> = HashMap::new();
    for line in lines {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() == 3 && f[1] == "02" {
            if let Some(p) = parse_hex(f[2]).filter(|p| p.len() == 20) {
                tmpl.entry(p[1]).or_insert_with(|| p[12..20].to_vec());
            }
        }
    }
    if cache.memo.len() > 4000 {
        cache.memo.clear();
    }
    let (bds, glo_a, glo_b) = offsets(aim.offset, aim.clock_ppm);
    let doppler = |memo: &mut HashMap<(Key, i64, u64, u64), f64>, con: u8, key: Key, sat: i32, t: f64| -> Result<f64, String> {
        let mut g_off = aim.gps_offset.unwrap_or(aim.offset);
        if con == 0x01 {
            if let Some((sats, o)) = &aim.gps_hold {
                if sats.contains(&sat) {
                    g_off = *o;
                }
            }
        }
        let m = (key, (t / 2.0).floor() as i64, aim.offset.to_bits(), g_off.to_bits());
        if let Some(d) = memo.get(&m) {
            return Ok(*d);
        }
        let l = &gnss[&key];
        let (mut d, _) = eph::look_any(nearest_aim(l, t, key.0).unwrap_or_else(|| eph::nearest(l, t)), t, rx, lat, lon)?;
        d += match con {
            0x01 => g_off,
            0x20 => bds,
            _ => glo_a + glo_b * (sat - 8) as f64,
        };
        memo.insert(m, d);
        Ok(d)
    };
    if cache.sky.len() > 50 {
        cache.sky.clear();
    }
    let sats = |sky: &mut HashMap<i64, Vec<Vis>>, t: f64| -> Result<Vec<Vis>, String> {
        let s = (t / 10.0).floor() as i64;
        if let Some(v) = sky.get(&s) {
            return Ok(v.clone());
        }
        let v = visible(gnss, rx, lat, lon, t, 5.0)?;
        sky.insert(s, v.clone());
        Ok(v)
    };
    let mut out = Vec::with_capacity(lines.len() * 2);
    let mut done = 0;
    let mut i = 0;
    while i < lines.len() {
        // a write group: a line and the "+" lines after it
        let mut j = i + 1;
        while j < lines.len() && lines[j].starts_with('+') {
            j += 1;
        }
        let group = &lines[i..j];
        i = j;
        let is_frame = |l: &String, kinds: &[&str]| {
            let f: Vec<&str> = l.split_whitespace().collect();
            f.len() == 3 && kinds.contains(&f[1])
        };
        let stamp = if !group[0].is_empty() && !group[0].starts_with('#') { group[0].split_whitespace().next() } else { None };
        let Some(stamp) = stamp.filter(|_| group.iter().any(|l| is_frame(l, &["02", "03"]))) else {
            out.extend(group.iter().cloned());
            continue;
        };
        let stamp = stamp.trim_start_matches('+').to_string();
        let t = t0 + stamp.parse::<i64>().map_err(|_| format!("bad time {stamp}"))? as f64 / 1000.0;
        let vis = sats(&mut cache.sky, t)?;
        let mut new: Vec<String> = Vec::new();
        let mut cons_done: HashSet<u8> = HashSet::new();
        for line in group {
            let f: Vec<&str> = line.split_whitespace().collect();
            if f.len() == 3 && f[1] == "03" && f[2].starts_with("00") {
                let mut body = vec![0x00, vis.len() as u8];
                for (_, con, sat, _) in &vis {
                    body.push(*sat as u8);
                    body.push(*con);
                }
                new.push(format!("{stamp} 03 {}", hex(&body)));
                continue;
            }
            if f.len() == 3 && f[1] == "02" {
                let p = parse_hex(f[2]).unwrap_or_default();
                if p.len() != 20 || !tmpl.contains_key(&p[1]) {
                    new.push(line.clone());
                    continue;
                }
                if !cons_done.insert(p[1]) {
                    continue;
                }
                for &(_, con, sat, key) in &vis {
                    if con != p[1] {
                        continue;
                    }
                    let mut q = p.clone();
                    q[0] = sat as u8;
                    let lock = aim.tracked.as_ref().and_then(|m| m.get(&(con, sat)).copied());
                    let (shift, win) = if lock.is_none() { aim.per_sat.get(&(con, sat)).copied().unwrap_or((0.0, None)) } else { (0.0, None) };
                    let d = doppler(&mut cache.memo, con, key, sat, t)? + shift;
                    q[8..12].copy_from_slice(&(pyround(d * 65536.0) as i32).to_le_bytes());
                    match lock {
                        None => q[12..20].copy_from_slice(&tmpl[&con]),
                        Some(l) => {
                            let tr = TRACK_02.iter().find(|x| x.0 == con).unwrap();
                            q[12..20].copy_from_slice(&parse_hex(if l { tr.1 } else { tr.2 }).unwrap());
                        }
                    }
                    if lock.is_none() && con == 0x01 {
                        if let Some(w) = aim.gps_window.filter(|w| *w != 0) {
                            put_window(&mut q, w);
                        }
                    }
                    if let Some(w) = win.filter(|w| *w != 0) {
                        put_window(&mut q, w);
                    }
                    new.push(format!("{stamp} 02 {}", hex(&q)));
                    done += 1;
                }
                continue;
            }
            new.push(line.clone());
        }
        // keep the write-group marking: first line plain, the rest "+"
        for (k, line) in new.iter().enumerate() {
            let (ts, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
            let rest = rest.trim_start();
            out.push(format!("{}{} {}", if k > 0 { "+" } else { "" }, ts.trim_start_matches('+'), rest));
        }
    }
    let first = sats(&mut cache.sky, t0)?;
    Ok((out, done, first.len()))
}
