//! Infrared protocol encoders -> carrier + mark/space timings (microseconds).
//!
//! Timings and the address/command packing follow the Flipper Zero firmware
//! (lib/infrared/encoder_decoder), so Flipper-IRDB values mean the same
//! thing here. Timings start with a mark and alternate; the trailing space
//! is the inter-frame gap. Repeat counts are included (SIRC 3x, Pioneer 2x).

pub const COMMON_FREQ: u32 = 38000;

pub struct Encoded {
    pub carrier: u32,
    pub timings: Vec<u32>,
}

/// `n` bits of `data`, LSB first
fn bits_lsb(data: u64, n: usize) -> Vec<bool> {
    (0..n).map(|i| (data >> i) & 1 == 1).collect()
}

fn bits_msb(data: u32, n: usize) -> Vec<bool> {
    (0..n).rev().map(|i| (data >> i) & 1 == 1).collect()
}

/// pulse distance/width coding: per bit a mark and a space
fn pdm(bits: &[bool], preamble: [u32; 2], one: [u32; 2], zero: [u32; 2], stop_mark: bool) -> Vec<u32> {
    let mut t = preamble.to_vec();
    for &b in bits {
        t.extend_from_slice(if b { &one } else { &zero });
    }
    if stop_mark {
        t.push(zero[0]);
    } else {
        t.pop(); // no space after the last mark
    }
    t
}

/// Manchester coding into merged mark/space durations, starting with a mark.
/// `one_mark_first`: RC6 sends "1" as mark+space, RC5 as space+mark.
fn manchester(bits: &[bool], unit: u32, one_mark_first: bool, double: Option<usize>) -> Vec<u32> {
    let mut levels: Vec<(bool, u32)> = Vec::new();
    for (i, &b) in bits.iter().enumerate() {
        let first = if one_mark_first { b } else { !b };
        let d = if double == Some(i) { 2 * unit } else { unit };
        for lvl in [first, !first] {
            match levels.last_mut() {
                Some((l, dur)) if *l == lvl => *dur += d,
                _ => levels.push((lvl, d)),
            }
        }
    }
    while levels.first().is_some_and(|l| !l.0) {
        levels.remove(0); // a leading space is part of the gap before
    }
    while levels.last().is_some_and(|l| !l.0) {
        levels.pop();
    }
    levels.into_iter().map(|(_, d)| d).collect()
}

/// append a space so the frame lasts `frame_us` (at least 1 ms)
fn gap(mut t: Vec<u32>, frame_us: u32) -> Vec<u32> {
    let sum: u32 = t.iter().sum();
    t.push(frame_us.saturating_sub(sum).max(1000));
    t
}

fn repeat(t: Vec<u32>, n: usize) -> Vec<u32> {
    let mut out = Vec::with_capacity(t.len() * n);
    for _ in 0..n {
        out.extend_from_slice(&t);
    }
    out
}

const NEC_PRE: [u32; 2] = [9000, 4500];
const NEC_ONE: [u32; 2] = [560, 1690];
const NEC_ZERO: [u32; 2] = [560, 560];

/// `toggle`: RC5/RC6 toggle bit (flip it between key presses)
pub fn encode(protocol: &str, address: u32, command: u32, toggle: bool) -> Result<Encoded, String> {
    let p = protocol.to_ascii_uppercase();
    let (a, c) = (address as u64, command as u64);
    let enc = |carrier, timings| Ok(Encoded { carrier, timings });
    match p.as_str() {
        "NEC" => {
            let (a, c) = (a & 0xFF, c & 0xFF);
            let data = a | (a ^ 0xFF) << 8 | c << 16 | (c ^ 0xFF) << 24;
            enc(COMMON_FREQ, gap(pdm(&bits_lsb(data, 32), NEC_PRE, NEC_ONE, NEC_ZERO, true), 110_000))
        }
        "NECEXT" => {
            let data = (a & 0xFFFF) | (c & 0xFFFF) << 16;
            enc(COMMON_FREQ, gap(pdm(&bits_lsb(data, 32), NEC_PRE, NEC_ONE, NEC_ZERO, true), 110_000))
        }
        "NEC42" => {
            let (a, c) = (a & 0x1FFF, c & 0xFF);
            let data = a | (a ^ 0x1FFF) << 13 | c << 26 | (c ^ 0xFF) << 34;
            enc(COMMON_FREQ, gap(pdm(&bits_lsb(data, 42), NEC_PRE, NEC_ONE, NEC_ZERO, true), 110_000))
        }
        "NEC42EXT" => {
            let data = (a & 0x3FF_FFFF) | (c & 0xFFFF) << 26;
            enc(COMMON_FREQ, gap(pdm(&bits_lsb(data, 42), NEC_PRE, NEC_ONE, NEC_ZERO, true), 110_000))
        }
        "SAMSUNG32" => {
            let (a, c) = (a & 0xFF, c & 0xFF);
            let data = a | a << 8 | c << 16 | (c ^ 0xFF) << 24;
            let t = pdm(&bits_lsb(data, 32), [4500, 4500], [550, 1650], [550, 550], true);
            enc(COMMON_FREQ, gap(t, 110_000))
        }
        "KASEIKYO" => {
            let id = (address >> 24) & 3;
            let vendor = (address >> 8) & 0xFFFF;
            let (g1, g2) = ((address >> 4) & 0xF, address & 0xF);
            let mut d = [0u8; 6];
            d[0] = (vendor & 0xFF) as u8;
            d[1] = (vendor >> 8) as u8;
            let par = d[0] ^ d[1];
            let par = (par & 0xF) ^ (par >> 4);
            d[2] = (par & 0xF) | (g1 << 4) as u8;
            d[3] = (g2 & 0xF) as u8 | ((command & 0xF) << 4) as u8;
            d[4] = (id << 6) as u8 | ((command >> 4) & 0x3F) as u8;
            d[5] = d[2] ^ d[3] ^ d[4];
            let data = d.iter().enumerate().fold(0u64, |acc, (i, &b)| acc | (b as u64) << (8 * i));
            let u = 432;
            let t = pdm(&bits_lsb(data, 48), [8 * u, 4 * u], [u, 3 * u], [u, u], true);
            enc(COMMON_FREQ, gap(t, 130_000))
        }
        "RCA" => {
            let (a, c) = (a & 0xF, c & 0xFF);
            let data = a | c << 4 | (a ^ 0xF) << 12 | (c ^ 0xFF) << 16;
            let mut t = pdm(&bits_lsb(data, 24), [4000, 4000], [500, 2000], [500, 1000], true);
            t.push(8000);
            enc(COMMON_FREQ, t)
        }
        "PIONEER" => {
            let (a, c) = (a & 0xFF, c & 0xFF);
            let data = a | (a ^ 0xFF) << 8 | c << 16 | (c ^ 0xFF) << 24;
            let mut t = pdm(&bits_lsb(data, 33), [8500, 4225], [500, 1500], [500, 500], true);
            t.push(26_000);
            enc(40_000, repeat(t, 2))
        }
        "SIRC" | "SIRC15" | "SIRC20" => {
            let (n, amask) = match p.as_str() {
                "SIRC" => (12, 0x1F),
                "SIRC15" => (15, 0xFF),
                _ => (20, 0x1FFF),
            };
            let data = (c & 0x7F) | (a & amask) << 7;
            let t = pdm(&bits_lsb(data, n), [2400, 600], [1200, 600], [600, 600], false);
            enc(40_000, repeat(gap(t, 45_000), 3))
        }
        "RC5" | "RC5X" => {
            // S1, S2 (0 = RC5X, extended commands 64..127), toggle,
            // 5 address bits, 6 command bits; MSB first
            let mut bits = vec![true, p == "RC5", toggle];
            bits.extend(bits_msb(address, 5));
            bits.extend(bits_msb(command, 6));
            enc(36_000, gap(manchester(&bits, 889, false, None), 114_000))
        }
        "RC6" => {
            // leader, start bit 1, mode 000, double-length toggle,
            // 8 address + 8 command bits MSB first
            let mut bits = vec![true, false, false, false, toggle];
            bits.extend(bits_msb(address, 8));
            bits.extend(bits_msb(command, 8));
            let mut t = vec![2666, 889];
            t.extend(manchester(&bits, 444, true, Some(4)));
            enc(36_000, gap(t, 107_000))
        }
        _ => Err(format!("unsupported protocol {protocol}")),
    }
}
