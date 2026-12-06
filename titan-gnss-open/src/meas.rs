//! The chip's 0x29 measurement records, the fields decoded so far
//! (tools/gnss/meas-match.py, record(); docs/gnss-open.md "Chip → host").

/// bit `start` and up of the payload, little-endian (bits past its end are 0)
fn bits(p: &[u8], start: usize, width: usize, signed: bool) -> i64 {
    let mut v: u64 = 0;
    for i in 0..width {
        let b = start + i;
        let bit = p.get(b / 8).map_or(0, |x| (x >> (b % 8)) & 1);
        v |= (bit as u64) << i;
    }
    if signed && (v >> (width - 1)) & 1 == 1 {
        v as i64 - (1i64 << width)
    } else {
        v as i64
    }
}

/// the code phase's two 10-bit counts, bit i of each
const CODE_A: [usize; 10] = [219, 220, 221, 222, 223, 216, 217, 218, 227, 228];
const CODE_B: [usize; 9] = [229, 230, 231, 224, 225, 226, 213, 214, 215];

/// whole chips of the constellation's code (GPS C/A 0-1022, GLONASS 0-510,
/// BeiDou B1I 0-2045) from the two counts: GPS A + B, GLONASS A + 2B,
/// BeiDou A + B + 1023 * bit 229
fn code_phase(p: &[u8], con: char) -> i64 {
    let a: i64 = CODE_A.iter().enumerate().map(|(i, &b)| bits(p, b, 1, false) << i).sum();
    let b: i64 = CODE_B.iter().enumerate().map(|(i, &bb)| bits(p, bb, 1, false) << i).sum();
    match con {
        'R' => (a + 2 * b) % 511,
        'C' => (a + b + 1023 * bits(p, 229, 1, false)) % 2046,
        _ => (a + b) % 1023,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    /// ('G', PRN), ('R', frequency channel k + 8), ('C', PRN mod 32 - 32 or PRN)
    pub sat: (char, i32),
    /// dB-Hz
    pub cn0: i32,
    /// integer chips, plus a per-batch offset
    pub codephase: i64,
    /// chips in 1 ms
    pub chips: i64,
    /// Hz, receiver drift excluded
    pub doppler: f64,
}

/// a 0x29 record, or None for one of no known constellation (or too short)
pub fn record(p: &[u8]) -> Option<Record> {
    if p.len() < 27 {
        return None;
    }
    let con = match p[2] {
        0x08 => 'G',
        0x80 => 'R',
        0x01 => 'C',
        _ => return None,
    };
    let sv = bits(p, 11, if con == 'C' { 6 } else { 5 }, false) as i32;
    Some(Record {
        sat: (con, if con == 'C' { sv - 32 } else { sv }),
        cn0: (((p[3] >> 3) | (p[3] & 1) << 5) as i32) - 3,
        codephase: code_phase(p, con),
        chips: match con {
            'R' => 511,
            'C' => 2046,
            _ => 1023,
        },
        doppler: bits(p, 240, 24, true) as f64 / 2048.0,
    })
}
