//! Navigation data the chip decodes from the sky (tools/gnss/navsub.py):
//! GPS subframes (2B frames), BeiDou D1 subframes (4B) and GLONASS strings
//! (3B) to broadcast ephemeris, the Klobuchar ionosphere model, the three
//! systems' almanacs (to aim a search offline), and GPS ephemeris back to
//! RINEX 3 records. A logged payload byte (0xCA already
//! undone by the probe) only needs rotr8(b, 3).

use std::collections::{BTreeMap, HashMap};

use crate::eph::{Eph, GloAlm, Key};
use crate::util::{self, fmt_e, parse_hex, Utc};

/// IS-GPS-200's value of pi
const PI: f64 = 3.1415926535898;

fn rotr(b: u8, n: u32) -> u8 {
    b.rotate_right(n)
}

fn s(v: u64, n: u32) -> i64 {
    if (v >> (n - 1)) & 1 == 1 {
        v as i64 - (1i64 << n)
    } else {
        v as i64
    }
}

/// (prn, subframe id, status, [10 words]) of a 2B payload as logged
pub fn decode(payload: &[u8]) -> Option<(u8, u8, u16, [u32; 10])> {
    if payload.len() < 46 {
        return None;
    }
    let b: Vec<u8> = payload.iter().map(|&x| rotr(x, 3)).collect();
    let mut w = [0u32; 10];
    for i in 0..10 {
        w[i] = (b[7 + 4 * i] as u32) << 24 | (b[6 + 4 * i] as u32) << 16 | (b[9 + 4 * i] as u32) << 8 | b[8 + 4 * i] as u32;
    }
    Some((b[2], b[4], b[0] as u16 | (b[1] as u16) << 8, w))
}

/// IS-GPS-200 20.3.3.3/4: an ephemeris from the 24-bit data of subframes
/// 1-3, or None if their issues of data don't agree
pub fn ephemeris(sf1: &[u32; 10], sf2: &[u32; 10], sf3: &[u32; 10]) -> Option<Eph> {
    let d = |w: &[u32; 10]| -> [u64; 10] {
        let mut o = [0u64; 10];
        for i in 0..10 {
            o[i] = (w[i] & 0xFFFFFF) as u64;
        }
        o
    };
    let (d1, d2, d3) = (d(sf1), d(sf2), d(sf3));
    let iodc = ((d1[2] >> 6) & 3) << 8 | d1[7] >> 16;
    let (iode2, iode3) = (d2[2] >> 16, d3[9] >> 16);
    if !(iode2 == iode3 && iode3 == iodc & 0xFF) {
        return None;
    }
    let p = |x: i64, e: i32| x as f64 * 2f64.powi(e);
    Some(Eph {
        sys: 'G',
        freq: crate::eph::F1,
        week: (d1[2] >> 14) as f64, // 10 bits, modulo 1024
        sva: ((d1[2] >> 8) & 0xF) as f64,
        svh: ((d1[2] >> 2) & 0x3F) as f64,
        iodc: iodc as f64,
        tgd: p(s(d1[6] & 0xFF, 8), -31),
        toc: Some(((d1[7] & 0xFFFF) * 16) as f64),
        af2: p(s(d1[8] >> 16, 8), -55),
        af1: p(s(d1[8] & 0xFFFF, 16), -43),
        af0: p(s(d1[9] >> 2, 22), -31),
        iode: iode2 as f64,
        crs: p(s(d2[2] & 0xFFFF, 16), -5),
        dn: p(s(d2[3] >> 8, 16), -43) * PI,
        m0: p(s((d2[3] & 0xFF) << 24 | d2[4], 32), -31) * PI,
        cuc: p(s(d2[5] >> 8, 16), -29),
        e: p(((d2[5] & 0xFF) << 24 | d2[6]) as i64, -33),
        cus: p(s(d2[7] >> 8, 16), -29),
        sqrta: p(((d2[7] & 0xFF) << 24 | d2[8]) as i64, -19),
        toe: ((d2[9] >> 8) * 16) as f64,
        fit: ((d2[9] >> 7) & 1) as f64,
        cic: p(s(d3[2] >> 8, 16), -29),
        omega0: p(s((d3[2] & 0xFF) << 24 | d3[3], 32), -31) * PI,
        cis: p(s(d3[4] >> 8, 16), -29),
        i0: p(s((d3[4] & 0xFF) << 24 | d3[5], 32), -31) * PI,
        crc: p(s(d3[6] >> 8, 16), -5),
        w: p(s((d3[6] & 0xFF) << 24 | d3[7], 32), -31) * PI,
        omegadot: p(s(d3[8], 24), -43) * PI,
        idot: p(s((d3[9] >> 2) & 0x3FFF, 14), -43) * PI,
        ..Default::default()
    })
}

/// Klobuchar coefficients (alpha0-3, beta0-3) from subframe 4 page 18 (SV ID
/// 56), or None for any other page
pub fn iono(words: &[u32; 10]) -> Option<[f64; 8]> {
    let d: Vec<u64> = words.iter().map(|&w| (w & 0xFFFFFF) as u64).collect();
    if (d[2] >> 16) & 0x3F != 56 {
        return None;
    }
    let b8 = |v: u64, sh: u32| s((v >> sh) & 0xFF, 8) as f64;
    Some([
        b8(d[2], 8) * 2f64.powi(-30),
        b8(d[2], 0) * 2f64.powi(-27),
        b8(d[3], 16) * 2f64.powi(-24),
        b8(d[3], 8) * 2f64.powi(-24),
        b8(d[3], 0) * 2f64.powi(11),
        b8(d[4], 16) * 2f64.powi(14),
        b8(d[4], 8) * 2f64.powi(16),
        b8(d[4], 0) * 2f64.powi(16),
    ])
}

/// the HOW's time of week of the next subframe's start, s (IS-GPS-200
/// 20.3.3.2: 17 bits in 6 s units): this subframe's end, GPS time of week
pub fn how_tow(words: &[u32; 10]) -> f64 {
    (((words[1] & 0xFFFFFF) >> 7) & 0x1FFFF) as f64 * 6.0
}

/// GPS minus UTC, s (delta t_LS), from subframe 4 page 18 (SV ID 56), or
/// None for any other page (IS-GPS-200 20.3.3.5.1.6)
pub fn leap(words: &[u32; 10]) -> Option<f64> {
    let d: Vec<u64> = words.iter().map(|&w| (w & 0xFFFFFF) as u64).collect();
    if (d[2] >> 16) & 0x3F != 56 {
        return None;
    }
    let l = s((d[8] >> 16) & 0xFF, 8);
    (0..=60).contains(&l).then_some(l as f64)
}

/// metres of a GPS or BeiDou URA index (IS-GPS-200 20.3.3.3.1.3; BDS-SIS-ICD
/// 5.2.4.5 uses the same table), None for 15 (no accuracy prediction)
pub fn ura_m(index: f64) -> Option<f64> {
    const M: [f64; 15] = [2.4, 3.4, 4.85, 6.85, 9.65, 13.65, 24.0, 48.0, 96.0, 192.0, 384.0, 768.0, 1536.0, 3072.0, 6144.0];
    M.get(index as usize).copied().filter(|_| index >= 0.0)
}

/// the special message of subframe 4 page 17 (SV ID 55): 22 characters
/// (IS-GPS-200 20.3.3.5.1.9), None for any other page or a blank one
pub fn special_message(words: &[u32; 10]) -> Option<String> {
    let d: Vec<u32> = words.iter().map(|&w| w & 0xFFFFFF).collect();
    if (d[2] >> 16) & 0x3F != 55 {
        return None;
    }
    let mut b = vec![(d[2] >> 8) as u8, d[2] as u8];
    for w in &d[3..9] {
        b.extend([(w >> 16) as u8, (w >> 8) as u8, *w as u8]);
    }
    b.extend([(d[9] >> 16) as u8, (d[9] >> 8) as u8]);
    let text: String = b.iter().map(|&c| if (0x20..0x7F).contains(&c) { c as char } else { '?' }).collect();
    let text = text.trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// IS-GPS-200 20.3.3.5.1.2: one satellite's almanac from a subframe 4 or 5
/// page (SV ID 1-32), as a Keplerian Eph with no corrections (iode -1 marks
/// it), its reference time resolved to the week nearest t_gps (a satellite
/// sends an almanac whose t_oa is within a few days of the time it is sent).
/// For aiming the search only: about a kilometre off after two days.
pub fn almanac(words: &[u32; 10], t_gps: f64) -> Option<(i32, Eph)> {
    let d: Vec<u64> = words.iter().map(|&w| (w & 0xFFFFFF) as u64).collect();
    let sv = ((d[2] >> 16) & 0x3F) as i32;
    if !(1..=32).contains(&sv) {
        return None;
    }
    let p = |x: i64, e: i32| x as f64 * 2f64.powi(e);
    let sqrta = p(d[5] as i64, -11);
    let e = p((d[2] & 0xFFFF) as i64, -21);
    // a page of a satellite that isn't there is zeros or a dummy pattern
    if !(5000.0..5300.0).contains(&sqrta) || e > 0.05 {
        return None;
    }
    let toa = p(((d[3] >> 16) & 0xFF) as i64, 12);
    let week = (t_gps / 604800.0).floor();
    let t_toe = [week - 1.0, week, week + 1.0]
        .into_iter()
        .map(|w| w * 604800.0 + toa)
        .min_by(|a, b| (a - t_gps).abs().total_cmp(&(b - t_gps).abs()))
        .unwrap();
    let af0 = s(((d[9] >> 16) & 0xFF) << 3 | (d[9] >> 2) & 7, 11);
    Some((
        sv,
        Eph {
            sys: 'G',
            freq: crate::eph::F1,
            week: (t_toe / 604800.0).floor(),
            t_toe,
            toe: toa,
            e,
            sqrta,
            i0: (0.30 + p(s(d[3] & 0xFFFF, 16), -19)) * PI,
            omegadot: p(s((d[4] >> 8) & 0xFFFF, 16), -38) * PI,
            svh: (d[4] & 0xFF) as f64,
            omega0: p(s(d[6], 24), -23) * PI,
            w: p(s(d[7], 24), -23) * PI,
            m0: p(s(d[8], 24), -23) * PI,
            af0: p(af0, -20),
            af1: p(s((d[9] >> 5) & 0x7FF, 11), -38),
            iode: -1.0,
            ..Default::default()
        },
    ))
}

/// the full GPS week (the subframe gives it modulo 1024) and t_toe, the week
/// whose toe is nearest t_gps
fn resolve_week(e: &mut Eph, t_gps: f64) {
    let base = (t_gps / 604800.0).floor() as i64;
    let mut best = base - 1;
    let mut best_d = f64::INFINITY;
    for wk in [base - 1, base, base + 1] {
        let d = if wk.rem_euclid(1024) == (e.week as i64).rem_euclid(1024) {
            (wk as f64 * 604800.0 + e.toe - t_gps).abs()
        } else {
            1e18
        };
        if d < best_d {
            best_d = d;
            best = wk;
        }
    }
    e.week = best as f64;
    e.t_toe = best as f64 * 604800.0 + e.toe;
}

/// the payload of a probe-log line `<ms> <type> <seq> <payload hex>` of that type
fn frame<'a>(line: &'a str, kind: &str) -> Option<(i64, Vec<u8>)> {
    let f: Vec<&str> = line.split_whitespace().collect();
    if f.len() != 4 || f[1] != kind {
        return None;
    }
    Some((f[0].parse().ok()?, parse_hex(f[3])?))
}

/// {prn: [ephemeris]} from probe-log lines' 2B frames (navsub.from_lines)
pub fn from_lines(lines: &[String], t_gps: Option<f64>) -> BTreeMap<i32, Vec<Eph>> {
    let mut sub: HashMap<u8, HashMap<u8, [u32; 10]>> = HashMap::new();
    let mut out: BTreeMap<i32, Vec<Eph>> = BTreeMap::new();
    for line in lines {
        let Some((_, p)) = frame(line, "2b") else { continue };
        let Some((prn, sfid, status, words)) = decode(&p) else { continue };
        if status != 0 || !(1..=3).contains(&sfid) || !(1..=32).contains(&prn) {
            continue;
        }
        if (words[1] >> 2) & 7 != sfid as u32 {
            continue; // the HOW's subframe id must agree
        }
        let s = sub.entry(prn).or_default();
        s.insert(sfid, words);
        if s.len() == 3 {
            if let Some(mut e) = ephemeris(&s[&1], &s[&2], &s[&3]) {
                let l = out.entry(prn as i32).or_default();
                if !l.iter().any(|x| x.iode == e.iode && x.toe == e.toe) {
                    if let Some(t) = t_gps {
                        resolve_week(&mut e, t);
                    }
                    l.push(e);
                }
            }
        }
    }
    out
}

/// BeiDou D1 (B1I) from a 4B payload: (prn, subframe, status, the 224
/// information bits, first first)
pub fn decode_bds(payload: &[u8]) -> Option<(u8, u8, u16, Vec<u8>)> {
    if payload.len() < 47 {
        return None;
    }
    let b: Vec<u8> = payload.iter().map(|&x| rotr(x, 3)).collect();
    let mut bits = Vec::with_capacity(224);
    for i in 0..10 {
        let w = ((b[8 + 4 * i] as u32) << 24 | (b[7 + 4 * i] as u32) << 16 | (b[10 + 4 * i] as u32) << 8 | b[9 + 4 * i] as u32)
            & 0x3FFFFFFF;
        let (v, n) = if i == 0 { ((w >> 4) & ((1 << 26) - 1), 26) } else { ((w >> 8) & 0x3FFFFF, 22) };
        for k in (0..n).rev() {
            bits.push(((v >> k) & 1) as u8);
        }
    }
    Some((b[3], b[5], b[0] as u16 | (b[1] as u16) << 8, bits))
}

/// n bits of the 224 information bits from bit `start` (0 = first)
fn field(info: &[u8], start: usize, n: usize, signed: bool) -> i64 {
    let mut v: u64 = 0;
    for i in start..start + n {
        v = v << 1 | info[i] as u64;
    }
    if signed {
        s(v, n as u32)
    } else {
        v as i64
    }
}

/// a BeiDou ephemeris from subframes 1-3 (information bits)
pub fn bds_ephemeris(i1: &[u8], i2: &[u8], i3: &[u8]) -> Option<Eph> {
    let f = |i: &[u8], a, n| field(i, a, n, false) as f64;
    let g = |i: &[u8], a, n| field(i, a, n, true) as f64;
    let p = |e: i32| 2f64.powi(e);
    let mut e = Eph {
        sys: 'C',
        freq: crate::eph::F_B1I,
        svh: f(i1, 38, 1),
        aodc: f(i1, 39, 5),
        sva: f(i1, 44, 4),
        week: f(i1, 48, 13),
        toc: Some(f(i1, 61, 17) * 8.0),
        tgd: g(i1, 78, 10) * 0.1e-9,
        tgd2: g(i1, 88, 10) * 0.1e-9,
        af2: g(i1, 162, 11) * p(-66),
        af0: g(i1, 173, 24) * p(-33),
        af1: g(i1, 197, 22) * p(-50),
        aode: Some(f(i1, 219, 5)),
        dn: g(i2, 38, 16) * p(-43) * PI,
        cuc: g(i2, 54, 18) * p(-31),
        m0: g(i2, 72, 32) * p(-31) * PI,
        e: f(i2, 104, 32) * p(-33),
        cus: g(i2, 136, 18) * p(-31),
        crc: g(i2, 154, 18) * p(-6),
        crs: g(i2, 172, 18) * p(-6),
        sqrta: f(i2, 190, 32) * p(-19),
        toe: ((field(i2, 222, 2, false) << 15 | field(i3, 38, 15, false)) * 8) as f64,
        i0: g(i3, 53, 32) * p(-31) * PI,
        cic: g(i3, 85, 18) * p(-31),
        omegadot: g(i3, 103, 24) * p(-43) * PI,
        cis: g(i3, 127, 18) * p(-31),
        idot: g(i3, 145, 14) * p(-43) * PI,
        omega0: g(i3, 159, 32) * p(-31) * PI,
        w: g(i3, 191, 32) * p(-31) * PI,
        ..Default::default()
    };
    if !(5000.0 < e.sqrta && e.sqrta < 6600.0) || e.e > 0.1 {
        return None;
    }
    // BDT week 0 = GPS week 1356, BDT = GPST - 14 s
    e.t_toe = (e.week + 1356.0) * 604800.0 + e.toe + 14.0;
    Some(e)
}

/// {("C", prn): [ephemeris]} from probe-log lines' 4B frames: subframes 1, 2
/// and 3 of one 30 s frame (their SOW 0, 6, 12 s apart)
pub fn bds_from_lines(lines: &[String]) -> BTreeMap<Key, Vec<Eph>> {
    let mut sub: HashMap<u8, HashMap<u8, (i64, Vec<u8>)>> = HashMap::new();
    let mut out: BTreeMap<Key, Vec<Eph>> = BTreeMap::new();
    for line in lines {
        let Some((_, p)) = frame(line, "4b") else { continue };
        let Some((prn, fra, status, info)) = decode_bds(&p) else { continue };
        if status != 0 || !(1..=3).contains(&fra) || field(&info, 0, 11, false) != 0x712 || field(&info, 15, 3, false) != fra as i64 {
            continue;
        }
        let sow = field(&info, 18, 20, false);
        let s = sub.entry(prn).or_default();
        s.insert(fra, (sow, info));
        if fra == 3 && s.contains_key(&1) && s.contains_key(&2) && s[&2].0 - s[&1].0 == 6 && s[&3].0 - s[&2].0 == 6 {
            if let Some(mut e) = bds_ephemeris(&s[&1].1, &s[&2].1, &s[&3].1) {
                let l = out.entry(('C', prn as i32)).or_default();
                if !l.iter().any(|x| x.aode == e.aode && x.toe == e.toe) {
                    e.prn = prn as i32;
                    l.push(e);
                }
            }
        }
    }
    out
}

/// A BeiDou D1 subframe 4 or 5 page's almanac (BDS-SIS-ICD-B1I 5.2.4.15):
/// subframe 4 pages 1-24 are PRN 1-24, subframe 5 pages 1-6 PRN 25-30 and
/// pages 11-23 PRN 31-43 (the extended almanac; other pages there hold
/// other data, which the range checks turn away). A Keplerian Eph with no
/// corrections (iode -1 marks it), t_oa in the BDT week nearest t_gps; the
/// inclination is 0.30 semicircles plus the correction (geostationary
/// satellites: the correction alone). `info` is decode_bds's 224 bits, its
/// preamble and subframe id already checked by the caller.
pub fn bds_almanac(fra: u8, info: &[u8], t_gps: f64) -> Option<(i32, Eph)> {
    let pnum = field(info, 39, 7, false) as i32;
    let prn = match (fra, pnum) {
        (4, 1..=24) => pnum,
        (5, 1..=6) => pnum + 24,
        (5, 11..=23) => pnum + 20,
        _ => return None,
    };
    let f = |a, n| field(info, a, n, false) as f64;
    let g = |a, n| field(info, a, n, true) as f64;
    let p = |e: i32| 2f64.powi(e);
    let sqrta = f(46, 24) * p(-11);
    let e = f(116, 17) * p(-21);
    // MEO about 5282, IGSO and GEO about 6493; an empty page is zeros
    if !(5100.0..5400.0).contains(&sqrta) && !(6400.0..6600.0).contains(&sqrta) || e > 0.05 {
        return None;
    }
    let toa = f(149, 8) * p(12);
    // BDT = GPST - 14 s, BDT week 0 = GPS week 1356
    let t_bdt = t_gps - 14.0 - 1356.0 * 604800.0;
    let wk = (t_bdt / 604800.0).floor();
    let week = [wk - 1.0, wk, wk + 1.0]
        .into_iter()
        .min_by(|a, b| (a * 604800.0 + toa - t_bdt).abs().total_cmp(&(b * 604800.0 + toa - t_bdt).abs()))
        .unwrap();
    let base = if crate::eph::bds_geo(prn) { 0.0 } else { 0.30 };
    Some((
        prn,
        Eph {
            sys: 'C',
            freq: crate::eph::F_B1I,
            prn,
            week,
            toe: toa,
            t_toe: (week + 1356.0) * 604800.0 + toa + 14.0,
            sqrta,
            e,
            i0: (base + g(133, 16) * p(-19)) * PI,
            omega0: g(92, 24) * p(-23) * PI,
            omegadot: g(157, 17) * p(-38) * PI,
            w: g(174, 24) * p(-23) * PI,
            m0: g(198, 24) * p(-23) * PI,
            af0: g(81, 11) * p(-20),
            af1: g(70, 11) * p(-38),
            iode: -1.0,
            ..Default::default()
        },
    ))
}

/// GLONASS (L1OF) from a 3B payload: (channel k + 8, string number, the
/// string's bits 80..1)
pub fn decode_glo(payload: &[u8]) -> Option<(u8, u8, u128)> {
    if payload.len() < 14 {
        return None;
    }
    let b: Vec<u8> = payload.iter().map(|&x| rotr(x, 3)).collect();
    let mut v: u128 = 0;
    for i in (4..14).step_by(2) {
        v = (v << 16) | (b[i + 1] as u128) << 8 | b[i] as u128;
    }
    Some((b[0], b[2], v))
}

/// string bits hi..lo (ICD numbering, 1 = last); sm: sign-magnitude
fn gbits(v: u128, hi: u32, lo: u32, sm: bool) -> f64 {
    let n = hi - lo + 1;
    let x = (v >> (lo - 1)) & ((1u128 << n) - 1);
    if sm && (x >> (n - 1)) & 1 == 1 {
        return -((x & ((1u128 << (n - 1)) - 1)) as f64);
    }
    x as f64
}

/// a GLONASS ephemeris from strings 1-4, for frequency channel k, received
/// near GPS seconds t_gps
pub fn glo_ephemeris(s1: u128, s2: u128, s3: u128, s4: u128, k: i32, t_gps: f64) -> Option<Eph> {
    let g = gbits;
    let p = |e: i32| 2f64.powi(e);
    let mut e = Eph {
        sys: 'R',
        vx: g(s1, 64, 41, true) * p(-20),
        ax: g(s1, 40, 36, true) * p(-30),
        x: g(s1, 35, 9, true) * p(-11),
        vy: g(s2, 64, 41, true) * p(-20),
        ay: g(s2, 40, 36, true) * p(-30),
        y: g(s2, 35, 9, true) * p(-11),
        svh: ((g(s2, 80, 78, false) as i64) >> 2) as f64,
        gamma: g(s3, 79, 69, true) * p(-40),
        vz: g(s3, 64, 41, true) * p(-20),
        az: g(s3, 40, 36, true) * p(-30),
        z: g(s3, 35, 9, true) * p(-11),
        mtaun: -g(s4, 80, 59, true) * p(-30),
        age: g(s4, 53, 49, false),
        slot: g(s4, 15, 11, false) as i32,
        k,
        ..Default::default()
    };
    let tk = g(s1, 76, 72, false) * 3600.0 + g(s1, 71, 66, false) * 60.0 + g(s1, 65, 65, false) * 30.0;
    let tb = g(s2, 76, 70, false) * 900.0; // Moscow time of day
    e.tk = (tk - 10800.0).rem_euclid(86400.0);
    let r = (e.x * e.x + e.y * e.y + e.z * e.z).sqrt();
    if !(1..=24).contains(&e.slot) || !(2.4e4 < r && r < 2.7e4) {
        return None;
    }
    // tb in UTC on the day that puts it nearest the reception time
    let rx = t_gps - util::LEAP + util::GPS_EPOCH_UNIX;
    let rx = (rx * 1e6).round() / 1e6; // a datetime's microseconds
    let day = (rx / 86400.0).floor() * 86400.0;
    let mut best = f64::NAN;
    for d in [-1.0, 0.0, 1.0] {
        let c = day + d * 86400.0 + tb - 10800.0;
        if best.is_nan() || (c - rx).abs() < (best - rx).abs() {
            best = c;
        }
    }
    e.t_toe = best - util::GPS_EPOCH_UNIX + util::LEAP;
    e.freq = 1602e6 + k as f64 * 0.5625e6;
    Some(e)
}

/// {("R", slot): [ephemeris]} from probe-log lines' 3B strings 1-4 of a
/// satellite received within 10 s, kept once the same content (all but t_k)
/// has come in two 30 s frames: the strings carry no check we can apply
pub fn glo_from_lines(lines: &[String], t_gps: f64) -> BTreeMap<Key, Vec<Eph>> {
    let mut strings: HashMap<u8, HashMap<u8, (i64, u128)>> = HashMap::new();
    let mut seen: HashMap<(u8, u128, u128, u128, u128), u32> = HashMap::new();
    let mut out: BTreeMap<Key, Vec<Eph>> = BTreeMap::new();
    for line in lines {
        let Some((ms, p)) = frame(line, "3b") else { continue };
        let Some((ch, m, bits)) = decode_glo(&p) else { continue };
        let st = strings.entry(ch).or_default();
        st.insert(m, (ms, bits));
        if m == 4 && [1u8, 2, 3].iter().all(|i| st.get(i).is_some_and(|x| ms - x.0 <= 10000)) {
            // leave out t_k and every string's Hamming bits (1-8)
            let sig = (ch, (st[&1].1 >> 8) & ((1u128 << 56) - 1), st[&2].1 >> 8, st[&3].1 >> 8, st[&4].1 >> 8);
            let n = seen.entry(sig).or_insert(0);
            *n += 1;
            if *n != 2 {
                continue;
            }
            if let Some(e) = glo_ephemeris(st[&1].1, st[&2].1, st[&3].1, st[&4].1, ch as i32 - 8, t_gps + ms as f64 / 1000.0) {
                let l = out.entry(('R', e.slot)).or_default();
                if !l.iter().any(|x| (x.t_toe - e.t_toe).abs() < 1.0) {
                    l.push(e);
                }
            }
        }
    }
    out
}

/// GPS seconds of Moscow time `sec` on GLONASS day `na` (1-1461 counted from
/// the 1 January of a leap year), in the four-year interval that puts it
/// nearest t_gps
pub fn glo_day_time(na: f64, sec: f64, t_gps: f64) -> f64 {
    let msk_now = t_gps - util::LEAP + util::GPS_EPOCH_UNIX + 10800.0;
    let (y, _, _) = util::civil_from_days((msk_now / 86400.0).floor() as i64);
    let y4 = y - y.rem_euclid(4);
    [y4 - 4, y4, y4 + 4]
        .into_iter()
        .map(|y0| {
            let msk = (util::days_from_civil(y0, 1, 1) as f64 + na - 1.0) * 86400.0 + sec;
            msk - 10800.0 - util::GPS_EPOCH_UNIX + util::LEAP
        })
        .min_by(|a, b| (a - t_gps).abs().total_cmp(&(b - t_gps).abs()))
        .unwrap()
}

/// One GLONASS satellite's almanac from a pair of strings (ICD 4.5, table
/// 4.9): the even one (6, 8, ... 14: health, slot n, coarse clock, node
/// longitude, inclination correction, eccentricity) and the odd one after it
/// (perigee, node time, period correction and its rate, channel), on day `na`
/// of the four-year interval (string 5). An Eph with glo_alm set, iode -1;
/// None for a pair that isn't a plausible almanac (frame 5's strings 14 and
/// 15 hold other data) or a satellite marked unusable.
pub fn glo_almanac(even: u128, odd: u128, na: f64, t_gps: f64) -> Option<(i32, Eph)> {
    let g = gbits;
    let p = |e: i32| 2f64.powi(e);
    let healthy = g(even, 80, 80, false) == 1.0;
    let slot = g(even, 77, 73, false) as i32;
    let lambda = g(even, 62, 42, true) * p(-20);
    let di = g(even, 41, 24, true) * p(-20);
    let e = g(even, 23, 9, false) * p(-20);
    let w = g(odd, 80, 65, true) * p(-15);
    let t_lambda = g(odd, 64, 44, false) * p(-5);
    let dt = g(odd, 43, 22, true) * p(-9);
    let dt_dot = g(odd, 21, 15, true) * p(-14);
    let h = g(odd, 14, 10, false) as i32;
    let k = if h >= 25 { h - 32 } else { h };
    // GLONASS's draconic period is about 40544 s: 43200 s less some 2656
    if !healthy || !(1..=24).contains(&slot) || !(-2800.0..-2500.0).contains(&dt) || e > 0.03 || di.abs() > 0.1 || !(-7..=6).contains(&k) || !(1.0..=1461.0).contains(&na) {
        return None;
    }
    let t_node = glo_day_time(na, t_lambda, t_gps);
    let a = GloAlm {
        t_node,
        lambda: lambda * PI,
        i: (63.0 / 180.0 + di) * PI,
        tdr: 43200.0 + dt,
        tdr_dot: dt_dot,
        e,
        w: w * PI,
    };
    Some((
        slot,
        Eph {
            sys: 'R',
            freq: 1602e6 + k as f64 * 0.5625e6,
            t_toe: t_node,
            k,
            slot,
            iode: -1.0,
            glo_alm: Some(a),
            ..Default::default()
        },
    ))
}

/// Pairs GLONASS almanac strings as they come (a satellite sends string
/// 2j+1 two seconds after 2j) and takes the day from string 5. A pair is
/// kept once the same pair has come twice (a 2.5 min superframe apart):
/// the strings carry no check we can apply.
#[derive(Default)]
pub struct GloAlmanacs {
    /// channel -> (string number, ms, bits) of its last even string
    even: HashMap<u8, (u8, i64, u128)>,
    /// N^A from the last string 5
    na: Option<f64>,
    seen: HashMap<(u128, u128), u32>,
    /// keep a pair the first time (tests on short recordings)
    pub once: bool,
}

impl GloAlmanacs {
    /// one 3B string (decode_glo's channel, number and bits) at log ms; an
    /// almanac entry (slot, Eph) when it completes one
    pub fn push(&mut self, ch: u8, m: u8, bits: u128, ms: i64, t_gps: f64) -> Option<(i32, Eph)> {
        if m == 5 {
            let na = gbits(bits, 80, 70, false);
            if (1.0..=1461.0).contains(&na) {
                self.na = Some(na);
            }
            return None;
        }
        if (6..=14).contains(&m) && m % 2 == 0 {
            self.even.insert(ch, (m, ms, bits));
            return None;
        }
        if !(7..=15).contains(&m) {
            return None;
        }
        let (em, ems, even) = *self.even.get(&ch)?;
        if em != m - 1 || !(0..=4000).contains(&(ms - ems)) {
            return None;
        }
        let na = self.na?;
        let n = self.seen.entry((even >> 8, bits >> 8)).or_insert(0);
        *n += 1;
        if *n != 2 && !(self.once && *n == 1) {
            return None;
        }
        glo_almanac(even, bits, na, t_gps)
    }
}

#[cfg(test)]
/// {slot: almanac entry} from probe-log lines' 3B strings (the last of each
/// slot), log ms counted from GPS seconds t_gps
pub fn glo_almanac_from_lines(lines: &[String], t_gps: f64, once: bool) -> BTreeMap<i32, Eph> {
    let mut c = GloAlmanacs { once, ..Default::default() };
    let mut out = BTreeMap::new();
    for line in lines {
        let Some((ms, p)) = frame(line, "3b") else { continue };
        let Some((ch, m, bits)) = decode_glo(&p) else { continue };
        if let Some((slot, e)) = c.push(ch, m, bits, ms, t_gps + ms as f64 / 1000.0) {
            out.insert(slot, e);
        }
    }
    out
}

#[cfg(test)]
/// {PRN: almanac entry} from probe-log lines' 4B subframes 4 and 5 (the last of each)
pub fn bds_almanac_from_lines(lines: &[String], t_gps: f64) -> BTreeMap<i32, Eph> {
    let mut out = BTreeMap::new();
    for line in lines {
        let Some((ms, p)) = frame(line, "4b") else { continue };
        let Some((_, fra, status, info)) = decode_bds(&p) else { continue };
        if !bds_page_ok(fra, status, &info) {
            continue;
        }
        if let Some((prn, e)) = bds_almanac(fra, &info, t_gps + ms as f64 / 1000.0) {
            out.insert(prn, e);
        }
    }
    out
}

/// a clean BeiDou subframe 4 or 5: no word failed, the preamble, the id agrees
pub fn bds_page_ok(fra: u8, status: u16, info: &[u8]) -> bool {
    status == 0 && (fra == 4 || fra == 5) && field(info, 0, 11, false) == 0x712 && field(info, 15, 3, false) == fra as i64
}

/// one RINEX 3 GPS navigation record (as eph::parse reads it)
pub fn rinex(prn: i32, e: &Eph) -> String {
    // RINEX gives a GPS satellite's clock epoch in GPS time: no leap seconds
    let t = Utc::from_unix(util::GPS_EPOCH_UNIX + e.week * 604800.0 + e.toc.unwrap_or(e.toe));
    let f = |v: f64| format!("{:>19}", fmt_e(v, 12));
    let rows: [&[f64]; 8] = [
        &[e.af0, e.af1, e.af2],
        &[e.iode, e.crs, e.dn, e.m0],
        &[e.cuc, e.e, e.cus, e.sqrta],
        &[e.toe, e.cic, e.omega0, e.cis],
        &[e.i0, e.crc, e.w, e.omegadot],
        &[e.idot, 0.0, e.week, 0.0],
        &[0.0, e.svh, e.tgd, e.iodc],
        &[e.toe, if e.fit != 0.0 { 4.0 } else { 0.0 }],
    ];
    let mut out = format!(
        "G{:02} {:04} {:02} {:02} {:02} {:02} {:02}",
        prn, t.year, t.month, t.day, t.hour, t.minute, t.second
    );
    for v in rows[0] {
        out += &f(*v);
    }
    for r in &rows[1..] {
        out += "\n    ";
        for v in r.iter() {
            out += &f(*v);
        }
    }
    out
}
