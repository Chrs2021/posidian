//! Time, Python-compatible rounding and medians, hex: small things the
//! other modules share.

use std::time::{SystemTime, UNIX_EPOCH};

/// Unix seconds at the GPS epoch (1980-01-06)
pub const GPS_EPOCH_UNIX: f64 = 315_964_800.0;
/// GPS - UTC, seconds (since 2017)
pub const LEAP: f64 = 18.0;

pub fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// seconds since the GPS epoch for a Unix time (UTC)
pub fn gps_seconds(unix: f64) -> f64 {
    unix - GPS_EPOCH_UNIX + LEAP
}

/// days since 1970-01-01 of a civil date (Howard Hinnant's algorithm)
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// (year, month, day) of days since 1970-01-01
pub fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// A broken-down UTC time
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Utc {
    pub year: i64,
    pub month: i64,
    pub day: i64,
    pub hour: i64,
    pub minute: i64,
    pub second: i64,
    pub micro: i64,
}

impl Utc {
    pub fn from_unix(t: f64) -> Utc {
        let us = (t * 1e6).round() as i64;
        let secs = us.div_euclid(1_000_000);
        let micro = us.rem_euclid(1_000_000);
        let days = secs.div_euclid(86400);
        let sod = secs.rem_euclid(86400);
        let (year, month, day) = civil_from_days(days);
        Utc { year, month, day, hour: sod / 3600, minute: sod / 60 % 60, second: sod % 60, micro }
    }

    pub fn unix(&self) -> f64 {
        (days_from_civil(self.year, self.month, self.day) * 86400 + self.hour * 3600 + self.minute * 60 + self.second)
            as f64
            + self.micro as f64 / 1e6
    }

    /// day of the year, 1 = January 1st
    pub fn yday(&self) -> i64 {
        days_from_civil(self.year, self.month, self.day) - days_from_civil(self.year, 1, 1) + 1
    }
}

/// Python's round(): halves to even
pub fn pyround(x: f64) -> f64 {
    x.round_ties_even()
}

/// Python's statistics.median (None for no values)
pub fn median(v: &[f64]) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.total_cmp(b));
    let n = s.len();
    Some(if n % 2 == 1 { s[n / 2] } else { (s[n / 2 - 1] + s[n / 2]) / 2.0 })
}

pub fn parse_hex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 || !s.is_ascii() {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

pub fn hex(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        s.push_str(&format!("{x:02x}"));
    }
    s
}

/// Python's "%.*E" (two-digit exponent at least)
pub fn fmt_e(v: f64, prec: usize) -> String {
    let s = format!("{:.*E}", prec, v);
    let (mant, exp) = s.split_once('E').unwrap_or((&s, "0"));
    let e: i32 = exp.parse().unwrap_or(0);
    format!("{}E{}{:02}", mant, if e < 0 { '-' } else { '+' }, e.abs())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil() {
        for z in [-1000i64, 0, 365, 19000, 20409, 30000] {
            let (y, m, d) = civil_from_days(z);
            assert_eq!(days_from_civil(y, m, d), z);
        }
        let u = Utc::from_unix(1794704144.25);
        assert_eq!((u.year, u.month, u.day), (2026, 11, 15));
        assert_eq!(u.micro, 250000);
        assert_eq!(u.yday(), 319);
    }

    #[test]
    fn rounding_and_format() {
        assert_eq!(pyround(2.5), 2.0);
        assert_eq!(pyround(-150.5), -150.0);
        assert_eq!(pyround(3.5), 4.0);
        assert_eq!(fmt_e(-1.234e-4, 3), "-1.234E-04");
        assert_eq!(fmt_e(0.0, 12), "0.000000000000E+00");
        assert_eq!(fmt_e(123456.0, 2), "1.23E+05");
        assert_eq!(median(&[3.0, 1.0, 2.0, 10.0]), Some(2.5));
    }
}
