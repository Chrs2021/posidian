//! A titan-gps-probe session script made from scratch, as it goes
//! (tools/gnss/session.py). The frames every captured libmnl session sends
//! identically (the 08 header, the 05 settings, 04, the 08 controls, 1C, 05
//! 0x0029, the short 03) are protocol constants; the counters are generated;
//! the 10 frame carries the receiver's clock (CLOCKS); the 02 frames are
//! placeholders that own02::regenerate fills. The schedule is libmnl's: a
//! setup burst at 722-761 ms, then a cycle every 500 ms for the first four,
//! every second after: 00/10/01 at T, the 02 group at T + 11 ms, and
//! 03/1C/05 0x0029 at T + 55 ms.

pub const HEADER_08: &str = "1a0000000000c301a502000000000078008004807b003100000000000500c8006f3ca45fe705\
0000d200b7002800404a1e00b0372800404a8f65070001002800ff008000470064005000d800\
5000bb0003003c006f00890088000200fb00010000009b08000001004e4f";
pub const SETUP_05: [&str; 10] = [
    "0a0000000000000000", "3200000100", "460200010beeff986e", "3600000000", "2a00000000", "3400000100", "0f0000e803",
    "1500000200", "0f0000f401", "1900000300",
];
const LIST_SHORT_03: &str = "0100";

/// The receiver's clock, which depends on the crystal's trim in the MT6358:
/// "modem" (the modem's trim, kept from its first start until a power-off)
/// and "preloader" (the trim the phone powers on with).
pub struct Clock {
    pub name: &'static str,
    pub a: i64,
    /// Hz: the clock's offset the chip searches around
    pub b: i64,
    /// B's step between constellation groups
    pub step: i64,
    /// the clock's error in ppm, for own02
    pub ppm: f64,
}

pub const CLOCKS: [Clock; 2] = [
    Clock { name: "modem", a: 27594, b: -200, step: 418, ppm: 0.0 },
    Clock { name: "preloader", a: 27208, b: 27390, step: 450, ppm: 24.4 },
];

pub fn clock(name: &str) -> Option<&'static Clock> {
    CLOCKS.iter().find(|c| c.name == name)
}

/// the 02 frames' constellation byte, bytes 2-3, and search-mode tail (12-19)
pub const TEMPLATE_02: [(u8, &str, &str); 3] =
    [(0x01, "0400", "e601000201004100"), (0x10, "0000", "9606000100000100"), (0x20, "0600", "cb01ff0300000100")];

fn u16h(v: i64) -> String {
    let v = (v & 0xFFFF) as u16;
    crate::util::hex(&v.to_le_bytes())
}

fn u32h(v: i64) -> String {
    let v = (v & 0xFFFF_FFFF) as u32;
    crate::util::hex(&v.to_le_bytes())
}

/// the 10 frame's payload for group values a, b (whole Hz) and b's step per
/// group: libmnl's low 16 bits are 0000, or ffff (one less) for b > 0
pub fn clock_10(a: i64, b: i64, step: i64) -> String {
    let mut s = String::from("01");
    for g in 0..3 {
        s += &u32h(a + 800 * g);
        let v = (b + step * g) * 65536 - (b > 0) as i64;
        s += &crate::util::hex(&(v as i32).to_le_bytes());
    }
    s
}

/// bytes 4-7 of a 02 frame for session time t (s): GPS in 1.5 s units, the
/// others in seconds, then 1/24 s
pub fn time_field(con: u8, t: f64) -> String {
    if con == 0x01 {
        return u16h((t / 1.5) as i64) + &u16h((t.rem_euclid(1.5) * 24.0) as i64);
    }
    u16h(t as i64) + &u16h((t.rem_euclid(1.0) * 24.0) as i64)
}

/// How the 01 frame is filled (TITAN_GNSS_01). Its fields, from libmnl's frames (Android trace
/// 2026-11-13, gnss-chip.md §3): bytes 0-1 the GPS search term in Hz as an i16 (0xffff while
/// unknown; libmnl's 02 centres sit at geometric + this, to ±2 Hz, all session), bytes 4-5 a
/// value near 0x0f75, bytes 6-7 the high half of the millisecond count whose low half is bytes
/// 8-9 (so libmnl's time doesn't wrap at 65.5 s), byte 17 = 2 once its clock term is known.
/// The default is the fixed frame the daemon has always sent (0x60, no high half, byte 17 0).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Frame01 {
    /// bytes 6-7: the millisecond count's high half
    pub ms_high: bool,
    /// bytes 0-1: the search term (`term`, or 0xffff while it's None)
    pub send_term: bool,
    pub term: Option<i64>,
    /// byte 17 = 2 while a term is sent
    pub flag: bool,
}

impl Frame01 {
    /// "ms,term,flag" (any of them), "libmnl" (all), "" or "off" (none)
    pub fn parse(s: &str) -> Option<Frame01> {
        let mut f = Frame01::default();
        for w in s.split(',').map(str::trim).filter(|w| !w.is_empty()) {
            match w {
                "off" => {}
                "libmnl" => f = Frame01 { ms_high: true, send_term: true, term: None, flag: true },
                "ms" => f.ms_high = true,
                "term" => f.send_term = true,
                "flag" => f.flag = true,
                _ => return None,
            }
        }
        Some(f)
    }

    /// the payload for the previous cycle's millisecond count `prev_ms` and the seconds count
    pub fn payload(&self, prev_ms: i64, secs: i64) -> String {
        let a = if !self.send_term { 0x60 } else { self.term.map_or(0xffff, |t| t & 0xffff) };
        let c = 0x111F | if self.ms_high { ((prev_ms >> 16) & 0xffff) << 16 } else { 0 };
        let flag = if self.flag && self.send_term && self.term.is_some() { "02" } else { "00" };
        format!("{}{}{}250400{}0000{flag}", u32h(a), u32h(c), u16h(prev_ms), u16h(secs))
    }
}

/// The session without an end: (script time ms, lines) of the header and
/// patch, then of each cycle. clock_b, if given to next(), is the B value
/// (Hz) to send in that cycle's 10 frame.
pub struct Cycles {
    clock: &'static Clock,
    clock_frame: String,
    t: i64,
    cycle: u32,
    prev_ms: i64,
    started: bool,
    pub frame01: Frame01,
}

impl Cycles {
    pub fn new(clock: &'static Clock) -> Cycles {
        Cycles { clock, clock_frame: clock_10(clock.a, clock.b, clock.step), t: 761, cycle: 0, prev_ms: 12, started: false, frame01: Frame01::default() }
    }

    pub fn next(&mut self, clock_b: Option<f64>) -> (i64, Vec<String>) {
        if !self.started {
            self.started = true;
            return (0, vec![format!("0 08 {HEADER_08}"), "3 PATCH".into(), "722 05 3200000100".into()]);
        }
        let t_ms = self.t;
        let ms = t_ms - 250;
        let t = t_ms as f64 / 1000.0;
        let mut g: Vec<(&str, String)> = Vec::new();
        if self.cycle == 0 {
            g.extend(SETUP_05.iter().map(|x| ("05", x.to_string())));
        } else if self.cycle < 4 {
            g.push(("05", "3400000100".into()));
        }
        if let Some(b) = clock_b {
            self.clock_frame = clock_10(self.clock.a, crate::util::pyround(b) as i64, self.clock.step);
        }
        g.push(("00", format!("0000{}", u16h(ms))));
        g.push(("10", self.clock_frame.clone()));
        g.push(("01", self.frame01.payload(self.prev_ms, (t / 1.5) as i64)));
        self.prev_ms = ms;
        let mut out: Vec<String> =
            g.iter().enumerate().map(|(i, (k, p))| format!("{}{} {} {}", if i > 0 { "+" } else { "" }, t_ms, k, p)).collect();
        let t2 = (t_ms + 11) as f64 / 1000.0;
        for (i, (con, b23, tail)) in TEMPLATE_02.iter().enumerate() {
            out.push(format!(
                "{}{} 02 00{:02x}{}{}00000000{}",
                if i > 0 { "+" } else { "" },
                t_ms + 11,
                con,
                b23,
                time_field(*con, t2),
                tail
            ));
        }
        let mut g: Vec<(&str, String)> = vec![("03", "0000".into()), ("03", LIST_SHORT_03.into())];
        if self.cycle == 0 {
            g.push(("04", "ff".repeat(30) + "0000"));
            g.push(("08", "10001000".into()));
        }
        g.push(("1c", String::new()));
        g.push(("05", "2900".into()));
        if t_ms > 7000 {
            g.push(("05", "1c00006400".into()));
        }
        for (i, (k, p)) in g.iter().enumerate() {
            out.push(format!("{}{} {} {}", if i > 0 { "+" } else { "" }, t_ms + 55, k, p).trim_end().to_string());
        }
        if self.cycle == 0 {
            out.push(format!("{} 08 1800", t_ms + 60));
        }
        self.t += if self.cycle < 4 { 500 } else { 1000 };
        self.cycle += 1;
        (t_ms, out)
    }
}

#[cfg(test)]
mod frame01_tests {
    use super::*;

    #[test]
    fn frame01() {
        // the old fixed frame by default
        assert_eq!(Frame01::default().payload(12, 0x6110), "600000001f1100000c0025040010610000" .to_string() + "00");
        assert_eq!(Frame01::parse(""), Some(Frame01::default()));
        assert_eq!(Frame01::parse("bogus"), None);
        let mut f = Frame01::parse("libmnl").unwrap();
        // no term yet: 0xffff, no flag; libmnl's first frames read ffff0000 ... 000000
        assert_eq!(&f.payload(12, 0x6110)[..8], "ffff0000");
        assert!(f.payload(12, 0x6110).ends_with("000000"));
        // a term of -83 Hz, 70.4 s in: the high half 1, the low half 70400 - 65536
        f.term = Some(-83);
        let p = f.payload(70_400, 0x6111);
        assert_eq!(&p[..8], "adff0000");
        assert_eq!(&p[8..16], "1f110100");
        assert_eq!(&p[16..20], "0013");
        assert!(p.ends_with("000002"));
        assert_eq!(Frame01::parse("ms").unwrap().payload(70_400, 0)[..16], *"600000001f110100");
    }
}
