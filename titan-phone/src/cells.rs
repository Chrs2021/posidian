//! The cells the modem reports, for Phone Settings' Cells page (private/phone-apps.md, "Cell towers").
//! `titan-cellloc cells` asks the modem on its own channel and gives this as JSON; the parsing
//! lives here so it can be tested without a modem.
//!
//! What each answer holds, from the vendor RIL's parsers (libmtk-ril, decompiled locally):
//!
//! - `+ECELL: <n>` then n cells of 13 values, or 15 with BSIC and ARFCN: act (0 GSM, 2 UMTS,
//!   7 LTE), cell id (hex), LAC/TAC (hex), MCC, "MNC", PSC/PCI, sig1, sig2, RSRP and RSRQ
//!   (quarter dB), timing advance, RSSNR, CQI[, BSIC, ARFCN]. The first cell is the serving one.
//!   The 15-value layout needs `AT+ECELL=4` first (the RIL sends it at start-up). On LTE, sig1
//!   and sig2 are RSRP and RSRQ again as 27.007 indices (dBm + 140, 2 × (dB + 20)); unknown
//!   values are empty. Measured on the phone: TA shows in connected mode only.
//! - `+CSQ: <rssi>,<ber>`: RSSI as 27.007's index, -113 + 2n dBm (99 unknown). (`+ECSQ`, the
//!   RIL's signal report, reads all zeros on this modem.)
//! - `+ECAINFO: <x>,<pcell bw>,<scell bw>,...`: bandwidths in 100 kHz, 0 when not known; when
//!   the primary's is 0, `AT+ELTEBWINFO=1` answers `+ELTEBWINFO: <bw>` (then `=0`), as the RIL does.
//! - `+CEREG: <n>,<stat>[,...]` and `+COPS: <mode>[,<format>,"<oper>"[,<act>]]`.
//!
//! 0x7fffffff, or all ones in a hex field, means unknown. Cell identities locate the phone:
//! nothing here logs them, and `describe` masks them.

const UNKNOWN: i64 = 0x7fff_ffff;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Cell {
    pub serving: bool,
    pub act: u8,
    pub ci: Option<u64>,
    pub area: Option<u32>,
    pub mcc: Option<u16>,
    pub mnc: Option<String>,
    pub pci: Option<u32>,
    pub sig1: Option<i64>,
    pub sig2: Option<i64>,
    pub rsrp: Option<f64>, // dBm
    pub rsrq: Option<f64>, // dB
    pub ta: Option<u32>,
    pub rssnr: Option<i64>,
    pub cqi: Option<i64>,
    pub bsic: Option<i64>,
    pub arfcn: Option<u32>,
    pub site: Option<Site>, // where its tower is, from the tower database
}

/// A tower's place: the database's position and spread (m), and how the cell was matched:
/// "cell" (its own entry), "site" (another sector of its LTE site), "pci" (a site with its
/// PCI near the serving one), "beacondb" (BeaconDB's estimate for the cells: near the tower)
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Site {
    pub lat: f64,
    pub lon: f64,
    pub range: f64,
    pub how: &'static str,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Report {
    pub time: u64,
    pub reg: Option<u8>,          // +CEREG stat
    pub operator: Option<String>, // MCC+MNC from +COPS
    pub carrier: Option<String>,  // its name, from the provider database
    pub cops_act: Option<u8>,
    pub rssi: Option<f64>,         // dBm, from +CSQ
    pub bw_khz: Option<u32>,       // the primary cell's bandwidth
    pub scell_bw_khz: Option<u32>, // a secondary (aggregated) cell's
    pub cells: Vec<Cell>,
    pub errors: Vec<String>,
    pub phone: Option<(f64, f64, u64)>, // the last GPS position and its age (s)
    pub tower_db: Option<bool>,          // whether there is a tower database to place them
    pub beacondb: Option<&'static str>,  // the fallback: off, on, unknown (it lacks the cell), failed
}

fn tok(t: &str) -> &str {
    t.trim().trim_matches('"')
}

/// A value, None when it is the modem's "unknown"
pub fn num(t: &str, hex: bool) -> Option<i64> {
    let t = tok(t);
    let v = if hex { i64::from_str_radix(t, 16).ok()? } else { t.parse().ok()? };
    let all_ones = hex && v > 0 && (v + 1) & v == 0 && v >= 0xffff;
    (v != UNKNOWN && !all_ones && (hex || v != -UNKNOWN - 1)).then_some(v)
}

/// The cells in `+ECELL: ...`; empty when the line can't be read
pub fn parse_ecell(line: &str) -> Vec<Cell> {
    let Some(rest) = line.trim().strip_prefix("+ECELL:") else { return vec![] };
    let t: Vec<&str> = rest.split(',').map(str::trim).collect();
    let Some(n) = t.first().and_then(|s| s.parse::<usize>().ok()) else { return vec![] };
    if n == 0 || (t.len() - 1) % n != 0 {
        return vec![];
    }
    let per = (t.len() - 1) / n;
    if per != 13 && per != 15 {
        return vec![];
    }
    let mut cells = vec![];
    for (i, c) in t[1..].chunks(per).enumerate() {
        let Some(act) = num(c[0], false).filter(|a| [0, 2, 7].contains(a)) else { continue };
        let lte = act == 7;
        let nonneg = |s: &str| num(s, false).filter(|&v| v >= 0);
        let mnc = tok(c[4]);
        cells.push(Cell {
            serving: i == 0,
            act: act as u8,
            ci: num(c[1], true).map(|v| v as u64),
            area: num(c[2], true).map(|v| v as u32),
            mcc: nonneg(c[3]).filter(|&v| (1..1000).contains(&v)).map(|v| v as u16),
            mnc: (mnc.len() >= 2 && mnc.len() <= 3 && mnc.bytes().all(|b| b.is_ascii_digit())).then(|| mnc.to_string()),
            pci: nonneg(c[5]).filter(|&v| v < 0xffff).map(|v| v as u32),
            sig1: num(c[6], false),
            sig2: num(c[7], false),
            // quarter dB(m); the RIL treats RSRP of -564 and below as none
            rsrp: if lte { num(c[8], false).filter(|&v| v < 0 && v > -564).map(|v| v as f64 / 4.0) } else { None },
            rsrq: if lte { num(c[9], false).filter(|&v| v < 0 && v > -200).map(|v| v as f64 / 4.0) } else { None },
            ta: if lte { nonneg(c[10]).filter(|&v| v <= 1282).map(|v| v as u32) } else { None },
            rssnr: num(c[11], false),
            cqi: nonneg(c[12]),
            bsic: if per == 15 { num(c[13], false) } else { None },
            arfcn: if per == 15 { nonneg(c[14]).map(|v| v as u32) } else { None },
            site: None,
        });
    }
    cells
}

/// RSSI (dBm) from `+CSQ: <rssi>,<ber>`
pub fn parse_csq(line: &str) -> Option<f64> {
    let n: i64 = tok(line.trim().strip_prefix("+CSQ:")?.split(',').next()?).parse().ok()?;
    (0..=31).contains(&n).then(|| -113.0 + 2.0 * n as f64)
}

/// The primary and secondary cells' bandwidths (kHz) from `+ECAINFO: ...`
pub fn parse_ecainfo(line: &str) -> (Option<u32>, Option<u32>) {
    let Some(rest) = line.trim().strip_prefix("+ECAINFO:") else { return (None, None) };
    let t: Vec<i64> = rest.split(',').map(|s| tok(s).parse::<i64>().unwrap_or(0)).collect();
    let khz = |i: usize| t.get(i).copied().filter(|&v| v > 0 && v <= 2000).map(|v| v as u32 * 100);
    (khz(1), khz(2))
}

/// `+ELTEBWINFO: <bw>` (100 kHz) to kHz
pub fn parse_ltebw(line: &str) -> Option<u32> {
    let v: i64 = tok(line.trim().strip_prefix("+ELTEBWINFO:")?.split(',').next()?).parse().ok()?;
    (v > 0 && v <= 2000).then_some(v as u32 * 100)
}

/// The registration state in `+CEREG: <n>,<stat>[,...]`
pub fn parse_cereg(line: &str) -> Option<u8> {
    let rest = line.trim().strip_prefix("+CEREG:")?;
    tok(rest.split(',').nth(1)?).parse().ok()
}

/// The operator code and access technology in `+COPS: <mode>,<format>,"<oper>",<act>`
pub fn parse_cops(line: &str) -> (Option<String>, Option<u8>) {
    let Some(rest) = line.trim().strip_prefix("+COPS:") else { return (None, None) };
    let t: Vec<&str> = rest.split(',').map(tok).collect();
    let oper = t.get(2).filter(|s| !s.is_empty()).map(|s| s.to_string());
    (oper, t.get(3).and_then(|s| s.parse().ok()))
}

pub fn reg_text(stat: u8) -> &'static str {
    match stat {
        0 => "not registered",
        1 => "registered, home",
        2 => "searching",
        3 => "denied",
        4 => "unknown",
        5 => "registered, roaming",
        8 => "emergency only",
        _ => "?",
    }
}

pub fn rat_text(act: u8) -> &'static str {
    match act {
        0 => "GSM",
        2 => "UMTS",
        7 => "LTE",
        _ => "?",
    }
}

/// 3GPP TS 36.101 table 5.7.3-1, the downlink side: band, F_DL_low (MHz), N_Offs-DL, last EARFCN
const LTE_BANDS: &[(u16, f64, u32, u32)] = &[
    (1, 2110.0, 0, 599),
    (2, 1930.0, 600, 1199),
    (3, 1805.0, 1200, 1949),
    (4, 2110.0, 1950, 2399),
    (5, 869.0, 2400, 2649),
    (7, 2620.0, 2750, 3449),
    (8, 925.0, 3450, 3799),
    (9, 1844.9, 3800, 4149),
    (10, 2110.0, 4150, 4749),
    (11, 1475.9, 4750, 4949),
    (12, 729.0, 5010, 5179),
    (13, 746.0, 5180, 5279),
    (14, 758.0, 5280, 5379),
    (17, 734.0, 5730, 5849),
    (18, 860.0, 5850, 5999),
    (19, 875.0, 6000, 6149),
    (20, 791.0, 6150, 6449),
    (21, 1495.9, 6450, 6599),
    (25, 1930.0, 8040, 8689),
    (26, 859.0, 8690, 9039),
    (28, 758.0, 9210, 9659),
    (29, 717.0, 9660, 9769),
    (30, 2350.0, 9770, 9869),
    (32, 1452.0, 9920, 10359),
    (34, 2010.0, 36200, 36349),
    (38, 2570.0, 37750, 38249),
    (39, 1880.0, 38250, 38649),
    (40, 2300.0, 38650, 39649),
    (41, 2496.0, 39650, 41589),
    (42, 3400.0, 41590, 43589),
    (43, 3600.0, 43590, 45589),
    (46, 5150.0, 46790, 54539),
    (48, 3550.0, 55240, 56739),
    (66, 2110.0, 66436, 67335),
    (71, 617.0, 68586, 68935),
];

/// An LTE downlink EARFCN's band and centre frequency (MHz)
pub fn lte_band(earfcn: u32) -> Option<(u16, f64)> {
    LTE_BANDS
        .iter()
        .find(|b| (b.2..=b.3).contains(&earfcn))
        .map(|&(band, f, off, _)| (band, f + 0.1 * (earfcn - off) as f64))
}

/// For logs: the last two hex digits of an identity
pub fn mask(v: Option<u64>) -> String {
    v.map(|v| format!("..{:02x}", v & 0xff)).unwrap_or_else(|| "-".into())
}

/// One line about a cell for a terminal: identities masked
pub fn describe(c: &Cell) -> String {
    let mut s = format!("{} {}", if c.serving { "serving  " } else { "neighbour" }, rat_text(c.act));
    s += &format!(" ci {} tac {} pci {}", mask(c.ci), mask(c.area.map(u64::from)), if c.pci.is_some() { "set" } else { "-" });
    if let Some(a) = c.arfcn {
        s += &match (c.act, lte_band(a)) {
            (7, Some((b, _))) => format!(" B{b}"),
            _ => " ch".into(),
        };
    }
    for (name, v, unit) in [("rsrp", c.rsrp, "dBm"), ("rsrq", c.rsrq, "dB")] {
        if let Some(v) = v {
            s += &format!(" {name} {v:.1} {unit}");
        }
    }
    for (name, v) in [("sig1", c.sig1), ("sig2", c.sig2), ("rssnr", c.rssnr), ("cqi", c.cqi), ("ta", c.ta.map(i64::from))] {
        if let Some(v) = v {
            s += &format!(" {name} {v}");
        }
    }
    s
}

fn jstr(s: &str) -> String {
    let mut o = String::from("\"");
    for ch in s.chars() {
        match ch {
            '"' => o += "\\\"",
            '\\' => o += "\\\\",
            c if (c as u32) < 0x20 => o += &format!("\\u{:04x}", c as u32),
            c => o.push(c),
        }
    }
    o + "\""
}

struct Obj(Vec<String>);

impl Obj {
    fn new() -> Self {
        Obj(vec![])
    }
    fn raw(&mut self, k: &str, v: String) {
        self.0.push(format!("{}:{}", jstr(k), v));
    }
    fn raw_opt(&mut self, k: &str, v: Option<String>) {
        if let Some(v) = v {
            self.raw(k, v);
        }
    }
    fn s(&mut self, k: &str, v: Option<&str>) {
        if let Some(v) = v {
            self.raw(k, jstr(v));
        }
    }
    fn i(&mut self, k: &str, v: Option<i64>) {
        if let Some(v) = v {
            self.raw(k, v.to_string());
        }
    }
    fn f(&mut self, k: &str, v: Option<f64>) {
        if let Some(v) = v {
            self.raw(k, format!("{v:.2}"));
        }
    }
    fn done(self) -> String {
        format!("{{{}}}", self.0.join(","))
    }
}

fn cell_json(c: &Cell) -> String {
    let mut o = Obj::new();
    o.raw("serving", c.serving.to_string());
    o.s("rat", Some(rat_text(c.act)));
    o.i("act", Some(c.act as i64));
    o.i("ci", c.ci.map(|v| v as i64));
    o.i("area", c.area.map(i64::from));
    o.i("mcc", c.mcc.map(i64::from));
    o.s("mnc", c.mnc.as_deref());
    o.i("pci", c.pci.map(i64::from));
    o.i("arfcn", c.arfcn.map(i64::from));
    if let (7, Some((band, mhz))) = (c.act, c.arfcn.and_then(lte_band)) {
        o.i("band", Some(band as i64));
        o.f("dl_mhz", Some(mhz));
    }
    o.f("rsrp", c.rsrp);
    o.f("rsrq", c.rsrq);
    o.i("ta", c.ta.map(i64::from));
    o.i("rssnr", c.rssnr);
    o.i("cqi", c.cqi);
    o.i("sig1", c.sig1);
    o.i("sig2", c.sig2);
    o.i("bsic", c.bsic);
    if let Some(p) = &c.site {
        o.raw("site", format!("{{\"lat\":{:.6},\"lon\":{:.6},\"range\":{:.0},\"how\":{}}}", p.lat, p.lon, p.range, jstr(p.how)));
    }
    o.done()
}

/// The report as one line of JSON
pub fn to_json(r: &Report) -> String {
    let mut o = Obj::new();
    o.i("time", Some(r.time as i64));
    o.i("reg", r.reg.map(i64::from));
    o.s("reg_text", r.reg.map(reg_text));
    o.s("operator", r.operator.as_deref());
    o.s("carrier", r.carrier.as_deref());
    o.i("cops_act", r.cops_act.map(i64::from));
    o.f("rssi", r.rssi);
    o.i("bw_khz", r.bw_khz.map(i64::from));
    o.i("scell_bw_khz", r.scell_bw_khz.map(i64::from));
    o.raw("cells", format!("[{}]", r.cells.iter().map(cell_json).collect::<Vec<_>>().join(",")));
    o.raw("errors", format!("[{}]", r.errors.iter().map(|e| jstr(e)).collect::<Vec<_>>().join(",")));
    o.raw_opt("tower_db", r.tower_db.map(|b| b.to_string()));
    o.s("beacondb", r.beacondb);
    if let Some((lat, lon, age)) = r.phone {
        o.raw("phone", format!("{{\"lat\":{lat:.6},\"lon\":{lon:.6},\"age\":{age}}}"));
    }
    o.done() + "\n"
}

/// The report without positions (tower sites, the phone's), for a file others may read
pub fn without_places(r: &Report) -> Report {
    let mut r = r.clone();
    r.phone = None;
    r.tower_db = None;
    r.beacondb = None;
    for c in &mut r.cells {
        c.site = None;
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    // made-up values only
    const ECELL: &str = "+ECELL: 3,7,1a2b3c4,5e,1,\"01\",101,30,-1,-380,-40,5,12,15,7,66486,\
        7,FFFFFFF,FFFF,2147483647,\"\",202,25,-1,-420,-50,2147483647,8,10,2147483647,66486,\
        7,FFFFFFF,FFFF,2147483647,\"\",303,20,-1,-460,-60,2147483647,4,6,2147483647,5110";

    #[test]
    fn ecell() {
        let c = parse_ecell(ECELL);
        assert_eq!(c.len(), 3);
        assert!(c[0].serving && !c[1].serving);
        assert_eq!((c[0].ci, c[0].area, c[0].mcc, c[0].mnc.as_deref()), (Some(0x1a2b3c4), Some(0x5e), Some(1), Some("01")));
        assert_eq!((c[0].pci, c[0].rsrp, c[0].rsrq, c[0].ta, c[0].rssnr, c[0].cqi), (Some(101), Some(-95.0), Some(-10.0), Some(5), Some(12), Some(15)));
        assert_eq!((c[0].bsic, c[0].arfcn, c[0].sig1, c[0].sig2), (Some(7), Some(66486), Some(30), Some(-1)));
        assert_eq!((c[1].ci, c[1].area, c[1].mcc, c[1].mnc.clone(), c[1].ta, c[1].bsic), (None, None, None, None, None, None));
        assert_eq!(c[2].arfcn, Some(5110));
        let short = "+ECELL: 1,7,1a2b3c4,5e,1,\"1\",101,30,-1,-380,-40,5,12,15";
        assert_eq!(parse_ecell(short)[0].arfcn, None);
        assert!(parse_ecell("+ECELL: 0").is_empty());
        assert!(parse_ecell("+ECELL: 2,7,1").is_empty());
    }

    #[test]
    fn csq_ecainfo_cereg_cops() {
        assert_eq!(parse_csq("+CSQ: 13, 99"), Some(-87.0));
        assert_eq!(parse_csq("+CSQ: 99,99"), None);
        // the layout the modem gives in idle: empty unknowns
        let c = parse_ecell("+ECELL: 1,7,1a2b3c4,5e,1,01,101,55,25,-344,-30,,,,,66736");
        assert_eq!((c[0].rsrp, c[0].rsrq, c[0].ta, c[0].rssnr, c[0].arfcn), (Some(-86.0), Some(-7.5), None, None, Some(66736)));
        assert_eq!(parse_ecainfo("+ECAINFO: 1,200,50,0,0,0"), (Some(20_000), Some(5_000)));
        assert_eq!(parse_ecainfo("+ECAINFO: 1,0,0,0,0,0"), (None, None));
        assert_eq!(parse_ltebw("+ELTEBWINFO: 100"), Some(10_000));
        assert_eq!(parse_cereg("+CEREG: 2,1,\"005E\",\"01A2B3C4\",7"), Some(1));
        assert_eq!(parse_cereg("+CEREG: 0,5"), Some(5));
        assert_eq!(parse_cops("+COPS: 0,2,\"00101\",7"), (Some("00101".into()), Some(7)));
        assert_eq!(parse_cops("+COPS: 0"), (None, None));
    }

    #[test]
    fn bands() {
        assert_eq!(lte_band(66486).map(|b| b.0), Some(66));
        let (b, f) = lte_band(5110).unwrap();
        assert_eq!(b, 12);
        assert!((f - 739.0).abs() < 1e-6);
        assert_eq!(lte_band(1).map(|b| b.0), Some(1));
        assert_eq!(lte_band(2425).map(|b| b.0), Some(5));
        assert_eq!(lte_band(39700).map(|b| b.0), Some(41));
        assert_eq!(lte_band(5000), None);
    }

    #[test]
    fn json_and_masks() {
        let r = Report { time: 1, reg: Some(1), operator: Some("00101".into()), carrier: Some("Test \"Net\"".into()), bw_khz: Some(20_000), cells: parse_ecell(ECELL), ..Default::default() };
        let j = to_json(&r);
        assert!(j.contains("\"reg_text\":\"registered, home\""));
        assert!(j.contains("\"carrier\":\"Test \\\"Net\\\"\""));
        assert!(j.contains("\"band\":66"));
        assert!(j.contains("\"mnc\":\"01\""));
        assert!(j.ends_with("]}\n"));
        let mut r2 = r.clone();
        r2.cells[0].site = Some(Site { lat: 1.5, lon: -2.25, range: 900.0, how: "cell" });
        r2.phone = Some((1.25, -2.5, 60));
        let j2 = to_json(&r2);
        assert!(j2.contains("\"site\":{\"lat\":1.500000,\"lon\":-2.250000,\"range\":900,\"how\":\"cell\"}"));
        assert!(j2.contains("\"phone\":{\"lat\":1.250000,\"lon\":-2.500000,\"age\":60}}"));
        assert_eq!(to_json(&without_places(&r2)), j);
        let d = describe(&r.cells[0]);
        assert!(d.contains("ci ..c4") && d.contains("tac ..5e") && !d.contains("101") && !d.contains("1a2b3c4"));
    }
}
