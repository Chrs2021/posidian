//! The cameras' pass-2 (DIP) tuning, from the vendor partition's camera libraries, for
//! titan_camera's dip-<sensor>.bin: demosaic, colour matrix and gamma, and the noise reduction
//! (NBC) and sharpening (SEEE) registers, one set and a set per ISO step.
//!
//! tools/camera/gen-dip-tuning.py found these by running the stock HAL in emulation. Here no
//! vendor code runs: the tables are the libraries' data symbols, and what the HAL does with them
//! is redone from how it was measured (docs/camera.md, "Pass 2"):
//!
//! - its ISO blend (SmoothANR, SmoothEE) mixes the two neighbouring ISO levels' tables field by
//!   field (single precision, rounded half away from zero), then recomputes the curves' slopes
//!   from the blended points; the sharpening curve's last slope comes from blending the curve's
//!   value at x = 255;
//! - its ISP managers' apply writes the table's words to the module's registers in order, with
//!   a few fixed words.
//!
//! On this phone's libraries the result is the emulation's, word for word (DIP_CRC).

use std::{collections::HashMap, fs, io, path::Path};

/// index 0 rear, 1 front: sensor, demosaic table, colour matrix table
pub const SENSORS: [(&str, &str, &str); 2] = [("ov16880", "UDM_0040", "CCM_0000"), ("ov8865", "UDM_0080", "CCM_0001")];
/// the HAL's two fixed words after the colour matrix (both sensors)
const CCM_CONTROL: [u32; 2] = [0x1FBE_0419, 0x1CE7_29CE];
/// the ISO steps the driver picks from: half stops over the sensors' gain (1x-16x)
pub const ISO_STEPS: [u32; 9] = [100, 141, 200, 283, 400, 566, 800, 1131, 1600];
/// what NBC's apply writes besides the table: a fixed luma curve and unity gains
const NBC_FIXED: [(u32, u32); 8] = [
    (0x37b4, 0x9b7b_5800),
    (0x37b8, 0xe6d9_d0c4),
    (0x37bc, 0x9b7b_5800),
    (0x37c0, 0xe6d9_d0c4),
    (0x37c4, 0x0100_0100),
    (0x37c8, 0x0100_0100),
    (0x37cc, 0x0100_0100),
    (0x37d0, 0x0100_0000),
];
/// dip-<sensor>.bin for this phone's libraries, by CRC-32: a match says the tuning is the one
/// the HAL's emulation gives (another vendor build's still goes in, said so)
pub const DIP_CRC: [(&str, u32); 2] = [("ov16880", 0x5349_0A7D), ("ov8865", 0x644D_514D)];

pub fn file_name(sensor: &str) -> String {
    format!("titan/dip-{sensor}.bin")
}

// ---- the libraries' data symbols ----

fn u16le(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}
fn u32le(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}
fn u64le(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

/// an AArch64 shared library's defined data symbols whose names start with `prefix`, with
/// their bytes (from the loadable segments)
pub fn symbols(lib: &[u8], prefix: &str) -> Option<HashMap<String, Vec<u8>>> {
    if lib.get(..5)? != b"\x7fELF\x02" {
        return None;
    }
    let (phoff, shoff) = (u64le(lib, 0x20)? as usize, u64le(lib, 0x28)? as usize);
    let (phsz, phnum) = (u16le(lib, 0x36)? as usize, u16le(lib, 0x38)? as usize);
    let (shsz, shnum) = (u16le(lib, 0x3a)? as usize, u16le(lib, 0x3c)? as usize);
    let mut loads = Vec::new();
    for i in 0..phnum {
        let p = phoff + i * phsz;
        if u32le(lib, p)? == 1 {
            // PT_LOAD: offset, vaddr, file size
            loads.push((u64le(lib, p + 16)?, u64le(lib, p + 8)?, u64le(lib, p + 32)?));
        }
    }
    let sec = |i: usize| -> Option<(u32, u64, u64, u32)> {
        let s = shoff + i * shsz;
        Some((u32le(lib, s + 4)?, u64le(lib, s + 24)?, u64le(lib, s + 32)?, u32le(lib, s + 40)?))
    };
    let dynsym = (0..shnum).find_map(|i| sec(i).filter(|s| s.0 == 11))?;
    let strtab = sec(dynsym.3 as usize)?.1 as usize;
    let mut out = HashMap::new();
    for k in 0..dynsym.2 as usize / 24 {
        let e = dynsym.1 as usize + k * 24;
        let (name, shndx, value, size) = (u32le(lib, e)? as usize, u16le(lib, e + 6)?, u64le(lib, e + 8)?, u64le(lib, e + 16)?);
        if size == 0 || shndx == 0 {
            continue;
        }
        let n = &lib[strtab + name..];
        let n = &n[..n.iter().position(|&c| c == 0)?];
        if !n.starts_with(prefix.as_bytes()) {
            continue;
        }
        if let Some(&(off, va, filesz)) = loads.iter().find(|&&(_, va, sz)| va <= value && value < va + sz) {
            let at = (value - va + off) as usize;
            if value + size <= va + filesz {
                out.insert(String::from_utf8_lossy(n).into_owned(), lib.get(at..at + size as usize)?.to_vec());
            }
        }
    }
    Some(out)
}

fn words(b: &[u8]) -> Vec<u32> {
    b.chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect()
}

/// the tuning's ISO levels, one per noise-reduction table: kept in the tuning library as
/// 16-bit values, 100, 200, 400 ... rising
pub fn iso_levels(tuning_lib: &[u8], n: usize) -> Option<Vec<u32>> {
    let head: Vec<u8> = [100i16, 200, 400].iter().flat_map(|v| v.to_le_bytes()).collect();
    let mut i = 0;
    while let Some(k) = tuning_lib[i..].windows(6).position(|w| w == head.as_slice()) {
        let at = i + k;
        let lv: Option<Vec<u32>> = (0..n).map(|j| u16le(tuning_lib, at + 2 * j).map(|v| v as u32)).collect();
        if let Some(lv) = lv
            && lv.windows(2).all(|w| w[0] < w[1] && w[1] < 0x8000)
        {
            return Some(lv);
        }
        i = at + 1;
    }
    None
}

// ---- the ISO blend ----

/// a register field the blend mixes: (lowest bit, width, signed)
#[derive(Clone, Copy)]
struct F(u32, u32, bool);

/// the fields the blend mixes, word by word (measured); the other bits are left 0, or are the
/// slopes `nbc_slopes` / `seee_slopes` compute
#[rustfmt::skip]
const NBC_FIELDS: [&[F]; 48] = [
    &[F(0, 1, false), F(1, 1, false), F(4, 1, false), F(6, 1, false), F(8, 2, false), F(10, 2, false), F(20, 1, false), F(24, 1, false), F(28, 1, false), F(29, 1, false)],
    &[F(0, 2, false), F(8, 2, false), F(12, 1, false), F(24, 3, false)],
    &[F(0, 5, false), F(8, 5, false), F(16, 8, false), F(24, 8, false)],
    &[F(0, 5, false), F(8, 5, false), F(16, 8, false)],
    &[F(0, 8, false), F(8, 8, false), F(16, 8, false), F(24, 8, false)],
    &[F(0, 5, false), F(8, 5, false), F(16, 5, false), F(24, 5, false)],
    &[],
    &[F(0, 8, false), F(8, 8, false), F(16, 8, false)],
    &[F(0, 5, false), F(8, 5, false), F(16, 5, false), F(24, 5, false)],
    &[F(24, 5, true)],
    &[F(0, 8, false), F(8, 8, false), F(16, 8, false), F(24, 8, false)],
    &[F(24, 6, true)],
    &[F(0, 8, false), F(8, 8, false), F(16, 8, false)],
    &[F(0, 6, false), F(8, 6, false), F(16, 6, false), F(24, 6, false)],
    &[F(24, 5, true)],
    &[F(0, 8, false), F(8, 8, false), F(16, 8, false), F(24, 8, false)],
    &[F(8, 5, false), F(16, 8, false)],
    &[F(0, 8, false), F(8, 8, false), F(16, 8, false), F(24, 8, false)],
    &[F(0, 4, false), F(4, 3, false)],
    &[F(0, 8, false), F(8, 8, false), F(16, 8, false), F(24, 8, false)],
    &[F(0, 8, false), F(8, 8, false), F(16, 8, false), F(24, 8, false)],
    &[F(0, 8, false), F(8, 8, false), F(16, 8, false), F(24, 8, false)],
    &[F(0, 8, false), F(8, 8, false), F(16, 8, false), F(24, 8, false)],
    &[F(0, 8, false), F(8, 8, false), F(16, 8, false), F(24, 8, false)],
    &[F(0, 8, false), F(8, 8, false), F(16, 8, false)],
    &[F(0, 5, false), F(8, 5, false), F(16, 5, false), F(24, 5, false)],
    &[F(24, 5, true)],
    &[F(0, 4, false), F(8, 5, false), F(20, 4, false), F(24, 5, false)],
    &[F(0, 8, false), F(8, 8, false), F(16, 8, false), F(24, 8, false)],
    &[F(0, 8, false), F(8, 8, false), F(16, 8, false), F(24, 8, false)],
    &[F(0, 6, false), F(8, 6, false), F(16, 6, false)],
    &[F(0, 8, false), F(8, 8, false), F(16, 8, false), F(24, 8, false)],
    &[F(0, 4, false), F(4, 4, false), F(8, 4, false), F(12, 4, false), F(16, 2, false), F(20, 2, false), F(24, 2, false), F(28, 2, false)],
    &[F(0, 5, false), F(8, 5, false), F(16, 5, false), F(24, 5, false)],
    &[F(0, 8, false), F(8, 2, false), F(16, 8, false), F(24, 2, false)],
    &[F(0, 8, false), F(8, 8, false), F(16, 8, false), F(24, 8, false)],
    &[F(0, 7, false), F(8, 7, false), F(16, 7, false), F(24, 7, false)],
    &[F(8, 7, false), F(16, 5, false), F(24, 5, false)],
    &[F(0, 5, false), F(8, 5, false)],
    &[F(0, 7, false), F(8, 6, true)],
    &[],
    &[F(0, 8, false), F(8, 8, false), F(16, 7, false), F(24, 7, false)],
    &[F(0, 7, false), F(24, 5, false)],
    &[F(0, 8, false), F(8, 8, false), F(16, 8, false), F(24, 8, false)],
    &[F(0, 5, false), F(8, 5, false), F(16, 5, false), F(24, 5, false)],
    &[],
    &[F(0, 5, false), F(8, 5, true)],
    &[F(0, 8, false), F(8, 8, false), F(16, 8, false)],
];
#[rustfmt::skip]
const SEEE_FIELDS: [&[F]; 30] = [
    &[F(0, 8, false), F(8, 8, false), F(16, 8, false)],
    &[F(0, 8, false), F(8, 8, false), F(16, 8, false), F(24, 5, false)],
    &[F(0, 8, false), F(8, 8, false), F(16, 8, false), F(24, 8, false)],
    &[F(0, 5, false), F(8, 5, false), F(16, 5, false)],
    &[F(0, 9, false), F(10, 9, false), F(20, 9, false)],
    &[F(0, 9, false), F(10, 9, false), F(20, 9, false)],
    &[F(0, 8, false), F(8, 8, false), F(16, 5, false), F(21, 1, false), F(22, 9, false)],
    &[F(8, 8, false), F(16, 10, false)],
    &[F(8, 8, false), F(16, 10, false)],
    &[F(8, 8, false), F(16, 10, false)],
    &[F(8, 8, false), F(16, 10, false)],
    &[F(0, 8, true), F(16, 10, false)],
    &[F(0, 8, false), F(8, 8, false), F(16, 8, false)],
    &[F(0, 3, false), F(4, 3, false), F(8, 8, false), F(16, 8, false)],
    &[F(0, 8, false), F(8, 8, false), F(16, 8, false), F(24, 8, false)],
    &[F(0, 8, false), F(8, 8, false)],
    &[F(0, 8, false), F(8, 8, false)],
    &[F(0, 8, false), F(8, 8, false), F(16, 8, false), F(24, 8, false)],
    &[F(0, 8, false), F(8, 3, false), F(12, 3, false), F(16, 3, false), F(20, 3, false), F(24, 2, false), F(28, 2, false)],
    &[F(0, 8, false), F(8, 8, false), F(16, 8, false), F(24, 1, false)],
    &[F(0, 8, false), F(8, 8, false), F(16, 2, false)],
    &[F(0, 6, false), F(8, 10, false), F(20, 10, false), F(30, 1, false), F(31, 1, false)],
    &[F(0, 10, false), F(10, 6, false), F(16, 8, false), F(24, 8, false)],
    &[F(0, 6, false), F(6, 1, false), F(7, 1, false), F(8, 6, false), F(14, 6, false), F(20, 4, false), F(24, 8, false)],
    &[F(0, 6, false), F(8, 10, false), F(20, 10, false), F(30, 1, false)],
    &[F(0, 10, false), F(10, 6, false), F(16, 8, false), F(24, 8, false)],
    &[F(0, 6, false), F(6, 1, false), F(7, 1, false), F(8, 6, false), F(14, 6, false), F(20, 4, false), F(24, 8, false)],
    &[F(0, 6, false), F(8, 10, false), F(20, 10, false), F(30, 1, false)],
    &[F(0, 10, false), F(10, 6, false), F(16, 8, false), F(24, 8, false)],
    &[F(0, 6, false), F(6, 1, false), F(7, 1, false), F(8, 6, false), F(14, 6, false), F(20, 4, false), F(24, 8, false)],
];

#[derive(Clone, Copy, PartialEq)]
pub enum Module {
    Nbc,
    Seee,
}

fn get(t: &[u32], w: usize, lsb: u32, wid: u32, signed: bool) -> i32 {
    let v = (t[w] >> lsb) & ((1u32 << wid) - 1);
    if signed && v >> (wid - 1) != 0 { v as i32 - (1 << wid) } else { v as i32 }
}
fn put(t: &mut [u32], w: usize, lsb: u32, wid: u32, v: i32) {
    let m = ((1u32 << wid) - 1) << lsb;
    t[w] = (t[w] & !m) | (((v as u32) << lsb) & m);
}
/// a field of 8-bit lanes: (word, lane, width)
fn lane(t: &[u32], w: usize, l: u32, wid: u32) -> i32 {
    get(t, w, 8 * l, wid, false)
}
/// rise over run, scaled and rounded as the HAL does (single precision, half away from zero);
/// a run of 0 (or, for NBC's curves, a falling one) taken as 1
fn slope(dy: i32, dx: i32, scale: i32, lo: i32, hi: i32, falling_is_flat: bool) -> i32 {
    let dx = if dx == 0 || (dx < 0 && falling_is_flat) { 1 } else { dx };
    (((dy * scale) as f32 / dx as f32).round() as i32).clamp(lo, hi)
}
/// a curve's slopes from its points: ys and xs as (word, lane, width) or a fixed x
#[derive(Clone, Copy)]
enum P {
    Field(usize, u32, u32),
    At(i32),
}
fn pt(t: &[u32], p: P) -> i32 {
    match p {
        P::Field(w, l, wid) => lane(t, w, l, wid),
        P::At(v) => v,
    }
}
fn curve(t: &mut [u32], ys: &[P], xs: &[P], out: usize, wid: u32, scale: i32, lim: i32) {
    let y: Vec<i32> = ys.iter().map(|&p| pt(t, p)).collect();
    let x: Vec<i32> = xs.iter().map(|&p| pt(t, p)).collect();
    for i in 0..y.len() - 1 {
        let s = slope(y[i + 1] - y[i], x[i + 1] - x[i], scale, -lim, lim, true);
        put(t, out, 8 * i as u32, wid, s);
    }
}
fn lanes(w: usize, n: u32, wid: u32) -> Vec<P> {
    (0..n).map(|l| P::Field(w, l, wid)).collect()
}

/// the stock blend of two ISO levels' tables (`lo` at ISO `ilo`, `hi` at `ihi`) for ISO `iso`
pub fn blend(m: Module, lo: &[u32], hi: &[u32], iso: u32, ilo: u32, ihi: u32) -> Vec<u32> {
    let wt = (iso as f32 - ilo as f32) / (ihi as f32 - ilo as f32);
    let fields: &[&[F]] = if m == Module::Nbc { &NBC_FIELDS } else { &SEEE_FIELDS };
    let mut t = vec![0u32; lo.len()];
    for (w, fl) in fields.iter().enumerate().take(lo.len()) {
        for &F(lsb, wid, sg) in fl.iter() {
            let (a, b) = (get(lo, w, lsb, wid, sg), get(hi, w, lsb, wid, sg));
            put(&mut t, w, lsb, wid, (a as f32 + (b - a) as f32 * wt).round() as i32);
        }
    }
    match m {
        Module::Nbc => nbc_slopes(&mut t),
        Module::Seee => seee_slopes(&mut t, lo, hi, wt),
    }
    t
}

fn nbc_slopes(t: &mut [u32]) {
    let at = |v| vec![P::At(v)];
    let cat = |a: Vec<P>, b: Vec<P>| [a, b].concat();
    // the luma curve, nine points over two words of each
    curve(t, &cat(lanes(5, 4, 5), vec![P::Field(44, 0, 5)]), &cat(at(0), lanes(4, 4, 8)), 6, 5, 128, 15);
    let xs = cat(cat(vec![P::Field(4, 3, 8)], lanes(43, 3, 8)), at(255));
    curve(t, &cat(lanes(44, 4, 5), vec![P::Field(46, 0, 5)]), &xs, 45, 5, 128, 15);
    curve(t, &lanes(8, 4, 5), &cat(at(0), lanes(7, 3, 8)), 9, 5, 128, 15);
    // this one's slopes all run from its first point, as the HAL has it
    let (y, x): (Vec<i32>, Vec<i32>) = ((0..4).map(|l| lane(t, 10, l, 8)).collect(), [0, lane(t, 47, 0, 8), lane(t, 47, 1, 8), lane(t, 47, 2, 8)].into());
    for i in 0..3 {
        put(t, 11, 8 * i as u32, 6, slope(y[i + 1] - y[0], x[i + 1] - x[i], 128, -31, 31, true));
    }
    curve(t, &lanes(13, 4, 6), &cat(at(0), lanes(12, 3, 8)), 14, 5, 128, 15);
    curve(t, &lanes(25, 4, 5), &cat(at(0), lanes(24, 3, 8)), 26, 5, 128, 15);
    curve(t, &cat(lanes(36, 4, 7), vec![P::Field(39, 0, 7)]), &cat(at(0), lanes(35, 4, 8)), 40, 6, 8, 31);
    let (y0, y1, x0, x1) = (lane(t, 41, 2, 7), lane(t, 41, 3, 7), lane(t, 41, 0, 8), lane(t, 41, 1, 8));
    put(t, 42, 8, 5, slope(y1 - y0, x0, 8, 0, 31, true));
    let l0 = lane(t, 42, 0, 7);
    put(t, 42, 16, 5, slope(l0 - y0, x1 - x0, 8, 0, 31, true));
}

/// the edge-enhancement curve: points (x 8 bits at 8, y 10 bits at 16) in words 7-10, each
/// word's low byte the slope into its point; word 11's the slope after the last
fn seee_slopes(t: &mut [u32], lo: &[u32], hi: &[u32], wt: f32) {
    let (x7, y7) = (get(t, 7, 8, 8, false), get(t, 7, 16, 10, false));
    put(t, 7, 0, 8, if x7 != 0 { slope(y7, x7, 16, -128, 127, false) } else { 0 });
    for w in 8..=10 {
        let dy = get(t, w, 16, 10, false) - get(t, w - 1, 16, 10, false);
        let dx = get(t, w, 8, 8, false) - get(t, w - 1, 8, 8, false);
        put(t, w, 0, 8, slope(dy, dx, 16, -128, 127, false));
    }
    // the last slope: the curve's value at x = 255 is what's blended (double precision)
    let away = |v: f64| v.round();
    let end = |s: &[u32]| away(get(s, 10, 16, 10, false) as f64 + get(s, 11, 0, 8, true) as f64 * (255 - get(s, 10, 8, 8, false)) as f64 / 16.0);
    let e = away(end(lo) + (end(hi) - end(lo)) * wt as f64);
    let dx = 255 - get(t, 10, 8, 8, false);
    let v = away((e - get(t, 10, 16, 10, false) as f64) * 16.0 / (if dx != 0 { dx } else { 1 }) as f64);
    put(t, 11, 0, 8, (v as i32).clamp(-128, 127));
}

// ---- the ISP managers' apply ----

/// the registers the stock apply writes for a table, as {offset: value} where it differs
/// from an empty register image (as gen-dip-tuning.py records them)
pub fn apply(m: Module, t: &[u32]) -> Vec<(u32, u32)> {
    let mut r: Vec<(u32, u32)> = Vec::new();
    match m {
        Module::Nbc => {
            // YUV_EN: apply turns NBC off when the table's enables (word 0, bits 0-1) are
            if t[0] & 3 == 0 {
                r.push((0x0004, 0x40));
            }
            for (i, &v) in t.iter().take(43).enumerate() {
                r.push((0x3700 + 4 * i as u32, if i == 0 { v | 1 << 20 } else { v }));
            }
            r.extend(NBC_FIXED);
            for (i, &v) in t.iter().skip(43).take(5).enumerate() {
                r.push((0x37d4 + 4 * i as u32, v));
            }
        }
        Module::Seee => {
            r.push((0x46c4, 2)); // SEEE_CTRL: EE on
            for (i, &v) in t.iter().take(30).enumerate() {
                r.push((0x46c8 + 4 * i as u32, v));
            }
        }
    }
    r.retain(|&(_, v)| v != 0);
    r
}

// ---- one sensor's tuning ----

pub struct Tuning {
    pub udm: Vec<u32>,
    pub ccm: Vec<u32>,
    pub ggm: Vec<u32>,
    /// one set for any ISO (the middle table): {offset, value}
    pub nbc: Vec<(u32, u32)>,
    pub seee: Vec<(u32, u32)>,
    /// by ISO step: registers, then a row of values per step
    pub nbc_iso: (Vec<u32>, Vec<Vec<u32>>),
    pub seee_iso: (Vec<u32>, Vec<Vec<u32>>),
}

fn iso_sets(m: Module, tables: &[Vec<u32>], levels: &[u32]) -> (Vec<u32>, Vec<Vec<u32>>) {
    let rows: Vec<Vec<(u32, u32)>> = ISO_STEPS
        .iter()
        .map(|&iso| {
            let hi = levels.iter().position(|&v| v >= iso).unwrap_or(levels.len() - 1).max(1);
            let lo = hi - 1;
            apply(m, &blend(m, &tables[lo], &tables[hi], iso.min(levels[levels.len() - 1]), levels[lo], levels[hi]))
        })
        .collect();
    let mut regs: Vec<u32> = rows.iter().flatten().map(|&(o, _)| o).collect();
    regs.sort_unstable();
    regs.dedup();
    let vals = rows
        .iter()
        .map(|row| regs.iter().map(|o| row.iter().find(|(r, _)| r == o).map_or(0, |&(_, v)| v)).collect())
        .collect();
    (regs, vals)
}

/// a sensor's tuning from the vendor partition's lib64
pub fn tuning(lib64: &Path, sensor: usize) -> io::Result<Tuning> {
    let (s, udm, ccm) = SENSORS[sensor];
    let bad = |m: String| io::Error::new(io::ErrorKind::InvalidData, m);
    let read = |name: &str| fs::read(lib64.join(name));
    let prefix = format!("{s}mipiraw_");
    let pre_lib = read(&format!("libCamera_{s}mipiraw_Scene_Preview.so"))?;
    let pre = symbols(&pre_lib, &prefix).ok_or_else(|| bad(format!("libCamera_{s}mipiraw_Scene_Preview.so: not a 64-bit library")))?;
    let cap_lib = read(&format!("libCamera_{s}mipiraw_Scene_Capture.so"))?;
    let cap = symbols(&cap_lib, &prefix).ok_or_else(|| bad(format!("libCamera_{s}mipiraw_Scene_Capture.so: not a 64-bit library")))?;
    let sym = |m: &HashMap<String, Vec<u8>>, n: &str, min: usize| -> io::Result<Vec<u32>> {
        let w = words(m.get(&format!("{prefix}{n}")).ok_or_else(|| bad(format!("{prefix}{n} not found")))?);
        if w.len() < min { Err(bad(format!("{prefix}{n} is short"))) } else { Ok(w) }
    };
    let tables = |name: &str, len: usize| -> io::Result<Vec<Vec<u32>>> {
        let mut names: Vec<&String> = pre.keys().filter(|k| k.starts_with(&format!("{prefix}{name}_"))).collect();
        names.sort();
        let t: Vec<Vec<u32>> = names.iter().map(|n| words(&pre[*n])).collect();
        if t.is_empty() || t.iter().any(|t| t.len() < len) {
            return Err(bad(format!("{prefix}{name}_*: none, or short")));
        }
        Ok(t.into_iter().map(|mut t| {
            t.truncate(len);
            t
        }).collect())
    };
    let anr = tables("NBC_ANR", 48)?;
    let ee = tables("EE", 30)?;
    let tuning_lib = read(&format!("{s}_mipi_raw_tuning.so"))?;
    let levels = iso_levels(&tuning_lib, anr.len()).ok_or_else(|| bad(format!("{s}_mipi_raw_tuning.so: no ISO levels")))?;
    if ee.len() != levels.len() {
        return Err(bad(format!("{s}: {} sharpening tables for {} ISO levels", ee.len(), levels.len())));
    }
    Ok(Tuning {
        udm: sym(&pre, udm, 20)?[..20].to_vec(),
        ccm: [&sym(&cap, ccm, 10)?[4..10], &CCM_CONTROL[..]].concat(),
        ggm: sym(&pre, "GMA_0001", 192)?[..192].to_vec(),
        nbc: apply(Module::Nbc, &anr[anr.len() / 2]),
        seee: apply(Module::Seee, &ee[ee.len() / 2]),
        nbc_iso: iso_sets(Module::Nbc, &anr, &levels),
        seee_iso: iso_sets(Module::Seee, &ee, &levels),
    })
}

/// titan_camera's file: "TDIP", version 1, the counts, then the tables (titan_camera.c,
/// dip_tuning_load, has the layout)
pub fn to_file(t: &Tuning) -> Vec<u8> {
    let mut w: Vec<u32> = vec![
        0x5049_4454,
        1,
        t.nbc.len() as u32,
        t.seee.len() as u32,
        ISO_STEPS.len() as u32,
        t.nbc_iso.0.len() as u32,
        t.seee_iso.0.len() as u32,
        0,
    ];
    w.extend(&t.udm);
    w.extend(&t.ccm);
    w.extend(&t.ggm);
    for &(o, v) in t.nbc.iter().chain(&t.seee) {
        w.extend([o, v]);
    }
    w.extend(ISO_STEPS);
    for (regs, vals) in [&t.nbc_iso, &t.seee_iso] {
        w.extend(regs);
        vals.iter().for_each(|row| w.extend(row));
    }
    w.iter().flat_map(|v| v.to_le_bytes()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields() {
        let mut t = vec![0u32; 2];
        put(&mut t, 1, 24, 5, -3);
        assert_eq!(t[1], 0x1d00_0000);
        assert_eq!(get(&t, 1, 24, 5, true), -3);
        assert_eq!(get(&t, 1, 24, 5, false), 29);
    }

    #[test]
    fn slopes_round_and_clamp() {
        assert_eq!(slope(2, 64, 128, -15, 15, true), 4);
        assert_eq!(slope(-1, 0, 128, -15, 15, true), -15);
        assert_eq!(slope(-5, 50, 16, -128, 127, false), -2); // -1.6
        assert_eq!(slope(1, 32, 16, -128, 127, false), 1); // 0.5: away from zero
        assert_eq!(slope(-1, 32, 16, -128, 127, false), -1);
    }

    #[test]
    fn blend_ends() {
        // at either level the blend is that level's table, slopes recomputed
        let mut a = vec![0u32; 48];
        let mut b = vec![0u32; 48];
        a[2] = 0x0102_0304;
        b[2] = 0x0506_0708;
        assert_eq!(blend(Module::Nbc, &a, &b, 100, 100, 200)[2], a[2]);
        assert_eq!(blend(Module::Nbc, &a, &b, 200, 100, 200)[2], b[2]);
        assert_eq!(blend(Module::Nbc, &a, &b, 150, 100, 200)[2], 0x0304_0506);
    }

    #[test]
    fn apply_nbc() {
        let mut t = vec![0u32; 48];
        t[0] = 0x43;
        t[44] = 9;
        let r = apply(Module::Nbc, &t);
        assert_eq!(r[0], (0x3700, 0x0010_0043));
        assert!(r.contains(&(0x37d8, 9)) && r.contains(&(0x37b4, 0x9b7b_5800)));
        assert!(!r.iter().any(|&(o, _)| o == 0x0004));
        t[0] = 0;
        assert_eq!(apply(Module::Nbc, &t)[0], (0x0004, 0x40));
    }

    #[test]
    fn levels_in_a_library() {
        let mut lib = vec![0u8; 64];
        lib.extend([100u16, 200, 400, 800, 1200].iter().flat_map(|v| v.to_le_bytes()));
        lib.extend([0u8; 16]);
        assert_eq!(iso_levels(&lib, 5), Some(vec![100, 200, 400, 800, 1200]));
        assert_eq!(iso_levels(&lib, 7), None);
    }
}
