//! titan-cellloc: a coarse position from the cells the modem hears (docs/modem.md, "Cell
//! location"). No GPS: the serving cell and its neighbours from the modem's `AT+ECELL`, their
//! sites from a tower database on the phone, and an estimate from the sites, the signal
//! strengths and the serving cell's timing advance.
//!
//!   titan-cellloc                 one estimate: writes OUT, prints how it was made (never where)
//!   titan-cellloc watch [SECS]    the service: an estimate every SECS (default 300)
//!   titan-cellloc import [--mcc 310,311]   OpenCelliD CSV on stdin -> DB
//!   titan-cellloc online on|off|status     BeaconDB for cells the DB lacks (off by default)
//!   titan-cellloc cells           the cells and their signal, identities masked
//!   titan-cellloc cells --json [SECS]      the same as JSON, every SECS until stdin closes
//!                                 (Phone Settings' Cells page), with each tower's site from
//!                                 the DB (the serving one from BeaconDB's answer when the DB
//!                                 lacks it and online is on) and the last GPS position; /run/titan-cells.json
//!                                 gets it too, without the positions
//!
//! `AT+ECELL` (the format from the vendor RIL's parser, RmcNetworkHandler::getCellInfoListV12):
//! `+ECELL: <n>` then n cells of 13 values, or 15 when the modem adds BSIC and ARFCN:
//! act (0 GSM, 2 UMTS, 7 LTE), cell id (hex), LAC/TAC (hex), MCC, "MNC", PSC/PCI, sig1,
//! sig2, RSRP and RSRQ (LTE, quarter dB), timing advance, RSSNR, CQI. The first cell is the
//! serving one. 0x7fffffff, or all ones, means unknown.
//!
//! The DB is OpenCelliD's (CC BY-SA 4.0), imported on the phone into a sorted binary file
//! read with pread. Cells it doesn't know may go to BeaconDB's MLS-style API, only when the
//! switch is on; each answer is kept in LEARNED so a cell is asked about once.
//!
//! Positions locate the phone: OUT is in /run, the state stays on the phone, and nothing here
//! prints or logs coordinates or full cell identities.
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufWriter, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileExt, OpenOptionsExt, PermissionsExt};
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use titan_phone::{carrier_name, cells};

const PORT: &str = "/dev/radio/cmd11"; // unused by the other services
const STATE: &str = "/var/lib/titan-cellloc";
const DB: &str = "/var/lib/titan-cellloc/cells.db";
const LEARNED: &str = "/var/lib/titan-cellloc/learned.tsv";
const ONLINE: &str = "/var/lib/titan-cellloc/online"; // exists: BeaconDB allowed
const OUT: &str = "/run/titan-cellloc.json";
const CELLS_OUT: &str = "/run/titan-cells.json"; // the cell report, for Phone Settings
const GNSS_POS: &str = "/var/lib/titan-gnss-open/position";
const BEACONDB: &str = "https://api.beacondb.net/v1/geolocate";

const UNKNOWN: i64 = 0x7fff_ffff;
const TA_M: f64 = 78.12; // LTE timing advance step: 16 Ts of round trip, one way
const NEAR_M: f64 = 15_000.0; // a neighbour's site must be this close to the serving one's
const SEED_OFF_M: f64 = 50_000.0; // the GPS daemon's rough position is redone past this
const SIBLING_EXTRA_M: f64 = 1_000.0;

// ---- the modem's report ----

#[derive(Debug, Clone, PartialEq)]
struct Cell {
    act: u8,
    ci: Option<u64>,
    area: Option<u32>,
    mcc: Option<u16>,
    mnc: Option<u16>,
    pci: Option<u16>,
    rsrp: Option<f64>, // dBm
    ta: Option<u32>,
    arfcn: Option<u32>,
}

fn num(t: &str, hex: bool) -> Option<i64> {
    let t = t.trim().trim_matches('"');
    let v = if hex { i64::from_str_radix(t, 16).ok()? } else { t.parse().ok()? };
    // unknown: the RIL's INT_MAX, or all ones in the field's width
    let all_ones = hex && v > 0 && (v + 1) & v == 0 && v >= 0xffff;
    (v != UNKNOWN && v >= 0 && !all_ones).then_some(v)
}

/// The cells in `+ECELL: ...`; an empty list when the line can't be read
fn parse_ecell(line: &str) -> Vec<Cell> {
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
    for c in t[1..].chunks(per) {
        let Some(act) = num(c[0], false).filter(|a| [0, 2, 7].contains(a)) else { continue };
        let lte = act == 7;
        let rsrp = num(c[8], false).or_else(|| c[8].trim().parse::<i64>().ok().filter(|&v| v < 0 && v > -564));
        cells.push(Cell {
            act: act as u8,
            ci: num(c[1], true).map(|v| v as u64),
            area: num(c[2], true).map(|v| v as u32),
            mcc: num(c[3], false).filter(|&v| (1..1000).contains(&v)).map(|v| v as u16),
            mnc: num(c[4], false).filter(|&v| v < 1000).map(|v| v as u16),
            pci: num(c[5], false).filter(|&v| v < 0xffff).map(|v| v as u16),
            // quarter dBm, negative; the RIL treats -564 and below as none
            rsrp: if lte { rsrp.filter(|&v| v < 0 && v > -564).map(|v| v as f64 / 4.0) } else { None },
            ta: if lte { num(c[10], false).filter(|&v| v <= 1282).map(|v| v as u32) } else { None },
            arfcn: if per == 15 { num(c[14], false).map(|v| v as u32) } else { None },
        });
    }
    cells
}

// ---- the modem ----

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}
const POLLIN: i16 = 1;

extern "C" {
    fn poll(fds: *mut PollFd, nfds: u64, timeout: i32) -> i32;
    fn flock(fd: i32, op: i32) -> i32;
}
const LOCK_EX: i32 = 2;
const LOCK: &str = "/run/titan-cellloc.lock"; // one session on the channel at a time

/// Each command's information lines (or why it failed), asked in one session on our own
/// channel. A command that fails doesn't stop the ones after it.
fn at_session(cmds: &[&str]) -> Result<Vec<Result<Vec<String>, String>>, String> {
    const O_NOCTTY: i32 = 0o400;
    const O_NONBLOCK: i32 = 0o4000;
    let lock = OpenOptions::new().create(true).truncate(false).write(true).open(LOCK).map_err(|e| format!("{LOCK}: {e}"))?;
    unsafe { flock(lock.as_raw_fd(), LOCK_EX) };
    let mut port = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(O_NOCTTY | O_NONBLOCK)
        .open(PORT)
        .map_err(|e| format!("{PORT}: {e}"))?;
    let mut buf = String::new();
    let mut out = vec![];
    for cmd in std::iter::once("ATE0").chain(cmds.iter().copied()) {
        port.write_all(format!("{cmd}\r").as_bytes()).map_err(|e| format!("write: {e}"))?;
        let end = Instant::now() + Duration::from_secs(5);
        let mut lines = vec![];
        let answer = 'cmd: loop {
            let left = end.saturating_duration_since(Instant::now()).as_millis() as i32;
            if left == 0 {
                break Err(format!("{cmd}: no answer"));
            }
            let mut p = PollFd { fd: port.as_raw_fd(), events: POLLIN, revents: 0 };
            if unsafe { poll(&mut p, 1, left.min(200)) } <= 0 {
                continue;
            }
            let mut b = [0u8; 4096];
            match port.read(&mut b) {
                Ok(n) if n > 0 => buf += &String::from_utf8_lossy(&b[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
                _ => return Err("the channel closed".into()),
            }
            while let Some(i) = buf.find('\n') {
                let line = buf[..i].trim().to_string();
                buf.drain(..=i);
                if line == "OK" {
                    break 'cmd Ok(std::mem::take(&mut lines));
                } else if line.contains("ERROR") {
                    break 'cmd Err(format!("{cmd}: {line}"));
                } else if line.starts_with('+') {
                    lines.push(line);
                }
            }
        };
        // a late answer to one that timed out must not be read as the next one's
        if answer.as_ref().is_err_and(|e| e.ends_with("no answer")) {
            buf.clear();
        }
        if cmd != "ATE0" {
            out.push(answer);
        }
    }
    Ok(out)
}

/// AT+ECELL's answer line
fn query_modem() -> Result<String, String> {
    let r = at_session(&["AT+ECELL"])?.pop().unwrap_or_else(|| Err("no answer".into()))?;
    r.into_iter().find(|l| l.starts_with("+ECELL:")).ok_or_else(|| "no +ECELL line".into())
}

// ---- the cell report (Phone Settings' Cells page) ----

/// One report: the cells, the serving cell's signal and bandwidth, registration, operator
fn cell_report(carriers: &mut HashMap<String, Option<String>>) -> Result<cells::Report, String> {
    // ECELL=4: the layout with the ARFCN (the RIL's start-up setting; it stays)
    let cmds = ["AT+ECELL=4", "AT+ECELL", "AT+CSQ", "AT+ECAINFO?", "AT+CEREG?", "AT+COPS?"];
    let answers = at_session(&cmds)?;
    let mut r = cells::Report { time: now(), ..Default::default() };
    let line = |a: &Result<Vec<String>, String>, p: &str| a.as_ref().ok().and_then(|l| l.iter().find(|l| l.starts_with(p)).cloned());
    for (cmd, a) in cmds.iter().zip(&answers) {
        if let Err(e) = a {
            r.errors.push(e.clone());
        } else if *cmd == "AT+ECELL" {
            r.cells = line(a, "+ECELL:").map(|l| cells::parse_ecell(&l)).unwrap_or_default();
        } else if *cmd == "AT+ECELL=4" {
        } else if *cmd == "AT+CSQ" {
            r.rssi = line(a, "+CSQ:").and_then(|l| cells::parse_csq(&l));
        } else if *cmd == "AT+ECAINFO?" {
            (r.bw_khz, r.scell_bw_khz) = line(a, "+ECAINFO:").map(|l| cells::parse_ecainfo(&l)).unwrap_or((None, None));
        } else if *cmd == "AT+CEREG?" {
            r.reg = line(a, "+CEREG:").and_then(|l| cells::parse_cereg(&l));
        } else {
            (r.operator, r.cops_act) = line(a, "+COPS:").map(|l| cells::parse_cops(&l)).unwrap_or((None, None));
        }
    }
    // the RIL asks this way when the CA report has no primary bandwidth, on LTE
    if r.bw_khz.is_none() && r.cops_act == Some(7) && matches!(r.reg, Some(1) | Some(5)) {
        if let Ok(a) = at_session(&["AT+ELTEBWINFO=1", "AT+ELTEBWINFO=0"]) {
            r.bw_khz = a.first().and_then(|a| line(a, "+ELTEBWINFO:")).and_then(|l| cells::parse_ltebw(&l));
        }
    }
    if let Some(code) = &r.operator {
        r.carrier = carriers.entry(code.clone()).or_insert_with(|| carrier_name(code)).clone();
    }
    Ok(r)
}

/// Where the report's towers are, from the DB (none imported: none), and the last GPS position.
/// The serving cell by its identity or another sector of its LTE site; a neighbour by its
/// identity or the nearest site with its PCI near the serving one
fn place(r: &mut cells::Report, db: Option<&Db>) {
    r.tower_db = Some(db.is_some());
    let site = |rec: Rec, extra: f64, how| cells::Site { lat: rec.pos().0, lon: rec.pos().1, range: rec.range as f64 + extra, how };
    if let Some(db) = db {
        let serving = r.cells.iter().find(|c| c.serving).cloned();
        let net = serving.as_ref().and_then(|s| Some((s.mcc?, s.mnc.as_deref()?.parse::<u16>().ok()?)));
        let mut near = None;
        for c in r.cells.iter_mut() {
            let mcc = c.mcc.or(net.map(|n| n.0));
            let mnc = c.mnc.as_deref().and_then(|m| m.parse::<u16>().ok()).or(net.map(|n| n.1));
            let (Some(mcc), Some(mnc)) = (mcc, mnc) else { continue };
            let own = c.area.zip(c.ci).and_then(|(a, ci)| db.exact(c.act, mcc, mnc, a, ci));
            c.site = if let Some(rec) = own {
                Some(site(rec, 0.0, "cell"))
            } else if c.serving && c.act == 7 {
                c.area.zip(c.ci).and_then(|(a, ci)| db.sibling(mcc, mnc, a, ci)).map(|rec| site(rec, SIBLING_EXTRA_M, "site"))
            } else if !c.serving {
                near.zip(c.pci).and_then(|(p, pci)| db.by_pci(c.act, mcc, mnc, pci as u16, p, NEAR_M)).map(|rec| site(rec, 0.0, "pci"))
            } else {
                None
            };
            if c.serving {
                near = c.site.as_ref().map(|s| (s.lat, s.lon));
            }
        }
    }
    let age = fs::metadata(GNSS_POS).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).map(|d| d.as_secs());
    r.phone = gnss_position().zip(age).map(|((lat, lon), age)| (lat, lon, age));
}

/// BeaconDB as the fallback for the serving cell's place, when the switch is on: its answer
/// (where it reckons a phone hearing these cells is, so near the tower) is kept in LEARNED,
/// so a cell is sent once; a cell it doesn't know isn't asked again by this process, and a
/// failed request is retried after RETRY
struct Online {
    learned: HashMap<CellKey, (f64, f64, f64)>,
    tried: HashMap<CellKey, (Instant, bool)>, // when, and whether BeaconDB said it doesn't know it
}

const RETRY: Duration = Duration::from_secs(300);

impl Online {
    fn new() -> Online {
        Online { learned: load_learned(), tried: HashMap::new() }
    }
}

fn to_bin(c: &cells::Cell) -> Cell {
    Cell { act: c.act, ci: c.ci, area: c.area, mcc: c.mcc, mnc: c.mnc.as_deref().and_then(|m| m.parse().ok()), pci: c.pci.map(|p| p as u16), rsrp: c.rsrp, ta: c.ta, arfcn: c.arfcn }
}

/// The serving cell's place from what BeaconDB said before or, if allowed, says now
fn place_online(r: &mut cells::Report, on: &mut Online) {
    let allowed = std::path::Path::new(ONLINE).exists();
    r.beacondb = Some(if allowed { "on" } else { "off" });
    let bin: Vec<Cell> = r.cells.iter().map(to_bin).collect();
    let Some(s) = r.cells.iter_mut().find(|c| c.serving && c.site.is_none()) else { return };
    let (Some(mcc), Some(mnc), Some(area), Some(ci)) = (s.mcc, s.mnc.as_deref().and_then(|m| m.parse::<u16>().ok()), s.area, s.ci) else { return };
    let key = (s.act, mcc, mnc, area, ci);
    if let Some(&(lat, lon, acc)) = on.learned.get(&key) {
        s.site = Some(cells::Site { lat, lon, range: acc, how: "beacondb" });
        return;
    }
    if !allowed {
        return;
    }
    match on.tried.get(&key) {
        Some((_, true)) => {
            r.beacondb = Some("unknown");
            return;
        }
        Some((t, false)) if t.elapsed() < RETRY => {
            r.beacondb = Some("failed");
            return;
        }
        _ => {}
    }
    match beacondb(&bin, mcc, mnc) {
        Ok((lat, lon, acc)) => {
            save_learned(key, lat, lon, acc);
            on.learned.insert(key, (lat, lon, acc));
            s.site = Some(cells::Site { lat, lon, range: acc, how: "beacondb" });
        }
        Err(e) => {
            let unknown = e.contains("not known");
            on.tried.insert(key, (Instant::now(), unknown));
            r.beacondb = Some(if unknown { "unknown" } else { "failed" });
        }
    }
}

fn write_cells(json: &str) {
    let tmp = format!("{CELLS_OUT}.new");
    if fs::write(&tmp, json).is_ok() {
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o644));
        let _ = fs::rename(&tmp, CELLS_OUT);
    }
}

/// `cells`: one report, printed masked. `cells --json [SECS]`: JSON on stdout (and in
/// CELLS_OUT), again every SECS until stdin closes, so a page that reads it stops it by going away.
fn cells_cmd(args: &[String]) -> Result<(), String> {
    let mut carriers = HashMap::new();
    if args.first().map(String::as_str) != Some("--json") {
        let mut r = cell_report(&mut carriers)?;
        write_cells(&cells::to_json(&r));
        let db = Db::open(DB);
        place(&mut r, db.as_ref());
        place_online(&mut r, &mut Online::new());
        println!("registration: {}", r.reg.map(cells::reg_text).unwrap_or("-"));
        println!("operator: {} access {}", r.carrier.as_deref().unwrap_or("-"), r.cops_act.map(|a| a.to_string()).unwrap_or("-".into()));
        println!("rssi: {:?} dBm", r.rssi);
        println!("bandwidth: {:?} kHz, secondary {:?} kHz", r.bw_khz, r.scell_bw_khz);
        for c in &r.cells {
            // where the tower is never shows: how it was found, and how far from the phone
            let site = match &c.site {
                Some(s) => format!(", tower from {} ({}, spread {:.0} m){}", if s.how == "beacondb" { "BeaconDB" } else { "the DB" }, s.how, s.range, r.phone.map(|p| format!(", {:.1} km from the last GPS position", dist((p.0, p.1), (s.lat, s.lon)) / 1000.0)).unwrap_or_default()),
                None => format!(", tower not placed (DB {}, BeaconDB {})", if db.is_some() { "lacks it" } else { "none" }, r.beacondb.unwrap_or("-")),
            };
            println!("{}{site}", cells::describe(c));
        }
        for e in &r.errors {
            println!("error: {e}");
        }
        return Ok(());
    }
    let every = args.get(1).and_then(|s| s.parse::<u64>().ok()).map(|s| s.max(2));
    let mut stdout = std::io::stdout();
    let db = Db::open(DB);
    let mut online = Online::new();
    loop {
        let mut r = cell_report(&mut carriers).unwrap_or_else(|e| cells::Report { time: now(), errors: vec![e], ..Default::default() });
        // the file has no positions; the reader (the page, on this phone) gets them
        write_cells(&cells::to_json(&cells::without_places(&r)));
        place(&mut r, db.as_ref());
        place_online(&mut r, &mut online);
        let json = cells::to_json(&r);
        if stdout.write_all(json.as_bytes()).and_then(|_| stdout.flush()).is_err() {
            return Ok(()); // the reader went away
        }
        let Some(every) = every else { return Ok(()) };
        // wait on stdin: its end (or an error) is the reader leaving
        let mut p = PollFd { fd: 0, events: POLLIN, revents: 0 };
        if unsafe { poll(&mut p, 1, (every * 1000) as i32) } > 0 {
            let mut b = [0u8; 256];
            match std::io::stdin().read(&mut b) {
                Ok(0) | Err(_) => return Ok(()),
                Ok(_) => {} // anything written asks for a report now
            }
        }
    }
}

// ---- the tower database ----
//
// "TCELLDB1", u32 records, u32 PCI entries, then the records sorted by key (36 bytes:
// act u8, 0, mcc u16, mnc u16, 0 u16, area u32, cell u64, lat i32, lon i32 (1e-7 deg),
// range u32 m, pci u16 (0xffff none), samples u16), then the PCI index sorted by its key
// (20 bytes: act u8, 0, mcc u16, mnc u16, pci u16, lat i32, lon i32, range u32). LE.

const MAGIC: &[u8; 8] = b"TCELLDB1";
const HDR: u64 = 16;
const REC: usize = 36;
const PREC: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq)]
struct Rec {
    act: u8,
    mcc: u16,
    mnc: u16,
    area: u32,
    cell: u64,
    lat: i32,
    lon: i32,
    range: u32,
    pci: u16,
    samples: u16,
}

impl Rec {
    fn key(&self) -> (u8, u16, u16, u32, u64) {
        (self.act, self.mcc, self.mnc, self.area, self.cell)
    }
    fn pkey(&self) -> (u8, u16, u16, u16) {
        (self.act, self.mcc, self.mnc, self.pci)
    }
    fn pos(&self) -> (f64, f64) {
        (self.lat as f64 * 1e-7, self.lon as f64 * 1e-7)
    }
    fn bytes(&self) -> [u8; REC] {
        let mut b = [0u8; REC];
        b[0] = self.act;
        b[2..4].copy_from_slice(&self.mcc.to_le_bytes());
        b[4..6].copy_from_slice(&self.mnc.to_le_bytes());
        b[8..12].copy_from_slice(&self.area.to_le_bytes());
        b[12..20].copy_from_slice(&self.cell.to_le_bytes());
        b[20..24].copy_from_slice(&self.lat.to_le_bytes());
        b[24..28].copy_from_slice(&self.lon.to_le_bytes());
        b[28..32].copy_from_slice(&self.range.to_le_bytes());
        b[32..34].copy_from_slice(&self.pci.to_le_bytes());
        b[34..36].copy_from_slice(&self.samples.to_le_bytes());
        b
    }
    fn from(b: &[u8]) -> Rec {
        let u16_ = |i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
        let u32_ = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
        Rec {
            act: b[0],
            mcc: u16_(2),
            mnc: u16_(4),
            area: u32_(8),
            cell: u64::from_le_bytes(b[12..20].try_into().unwrap()),
            lat: u32_(20) as i32,
            lon: u32_(24) as i32,
            range: u32_(28),
            pci: u16_(32),
            samples: u16_(34),
        }
    }
    fn pbytes(&self) -> [u8; PREC] {
        let mut b = [0u8; PREC];
        b[0] = self.act;
        b[2..4].copy_from_slice(&self.mcc.to_le_bytes());
        b[4..6].copy_from_slice(&self.mnc.to_le_bytes());
        b[6..8].copy_from_slice(&self.pci.to_le_bytes());
        b[8..12].copy_from_slice(&self.lat.to_le_bytes());
        b[12..16].copy_from_slice(&self.lon.to_le_bytes());
        b[16..20].copy_from_slice(&self.range.to_le_bytes());
        b
    }
    fn pfrom(b: &[u8]) -> Rec {
        let u16_ = |i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
        let u32_ = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
        Rec {
            act: b[0],
            mcc: u16_(2),
            mnc: u16_(4),
            pci: u16_(6),
            lat: u32_(8) as i32,
            lon: u32_(12) as i32,
            range: u32_(16),
            area: 0,
            cell: 0,
            samples: 0,
        }
    }
}

/// A row of OpenCelliD's CSV: radio,mcc,net,area,cell,unit,lon,lat,range,samples,...
fn parse_csv(line: &str) -> Option<Rec> {
    let f: Vec<&str> = line.split(',').collect();
    if f.len() < 10 {
        return None;
    }
    let act = match f[0] {
        "GSM" => 0,
        "UMTS" => 2,
        "LTE" => 7,
        _ => return None, // CDMA, NR: not this modem's
    };
    let lon: f64 = f[6].parse().ok()?;
    let lat: f64 = f[7].parse().ok()?;
    if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
        return None;
    }
    Some(Rec {
        act,
        mcc: f[1].parse().ok()?,
        mnc: f[2].parse().ok()?,
        area: f[3].parse().ok()?,
        cell: f[4].parse().ok()?,
        pci: f[5].parse::<u32>().ok().filter(|&p| p < 0xffff).unwrap_or(0xffff) as u16,
        lon: (lon * 1e7).round() as i32,
        lat: (lat * 1e7).round() as i32,
        range: f[8].parse::<f64>().ok().map(|r| r.clamp(0.0, 1e8) as u32).unwrap_or(0),
        samples: f[9].parse::<u32>().ok().map(|s| s.min(0xffff) as u16).unwrap_or(0),
    })
}

fn write_db(mut recs: Vec<Rec>, path: &str) -> std::io::Result<(usize, usize)> {
    recs.sort_by_key(Rec::key);
    recs.dedup_by(|a, b| a.key() == b.key()); // the first of a key stays
    let mut pidx: Vec<Rec> = recs.iter().filter(|r| r.pci != 0xffff).copied().collect();
    pidx.sort_by_key(Rec::pkey);
    let tmp = format!("{path}.new");
    let mut w = BufWriter::new(File::create(&tmp)?);
    w.write_all(MAGIC)?;
    w.write_all(&(recs.len() as u32).to_le_bytes())?;
    w.write_all(&(pidx.len() as u32).to_le_bytes())?;
    for r in &recs {
        w.write_all(&r.bytes())?;
    }
    for r in &pidx {
        w.write_all(&r.pbytes())?;
    }
    w.flush()?;
    drop(w);
    fs::rename(&tmp, path)?;
    Ok((recs.len(), pidx.len()))
}

struct Db {
    f: File,
    n: u64,
    np: u64,
}

impl Db {
    fn open(path: &str) -> Option<Db> {
        let f = File::open(path).ok()?;
        let mut h = [0u8; HDR as usize];
        f.read_exact_at(&mut h, 0).ok()?;
        if &h[..8] != MAGIC {
            return None;
        }
        let n = u32::from_le_bytes(h[8..12].try_into().unwrap()) as u64;
        let np = u32::from_le_bytes(h[12..16].try_into().unwrap()) as u64;
        Some(Db { f, n, np })
    }

    fn rec(&self, i: u64) -> Option<Rec> {
        let mut b = [0u8; REC];
        self.f.read_exact_at(&mut b, HDR + i * REC as u64).ok()?;
        Some(Rec::from(&b))
    }

    fn prec(&self, i: u64) -> Option<Rec> {
        let mut b = [0u8; PREC];
        self.f.read_exact_at(&mut b, HDR + self.n * REC as u64 + i * PREC as u64).ok()?;
        Some(Rec::pfrom(&b))
    }

    /// The first index whose record is not less than `key` (by `cmp`)
    fn lower(&self, len: u64, get: impl Fn(u64) -> Option<Rec>, less: impl Fn(&Rec) -> bool) -> u64 {
        let (mut lo, mut hi) = (0, len);
        while lo < hi {
            let mid = (lo + hi) / 2;
            match get(mid) {
                Some(r) if less(&r) => lo = mid + 1,
                _ => hi = mid,
            }
        }
        lo
    }

    fn exact(&self, act: u8, mcc: u16, mnc: u16, area: u32, cell: u64) -> Option<Rec> {
        let k = (act, mcc, mnc, area, cell);
        let i = self.lower(self.n, |i| self.rec(i), |r| r.key() < k);
        self.rec(i).filter(|r| r.key() == k)
    }

    /// Another sector of the same LTE site (eNB = cell id >> 8) in the same TAC
    fn sibling(&self, mcc: u16, mnc: u16, area: u32, cell: u64) -> Option<Rec> {
        let base = cell & !0xff;
        let i = self.lower(self.n, |i| self.rec(i), |r| r.key() < (7, mcc, mnc, area, base));
        self.rec(i).filter(|r| r.key() <= (7, mcc, mnc, area, base | 0xff))
    }

    /// Sites with this PCI, nearest to `near` first, within `within` metres
    fn by_pci(&self, act: u8, mcc: u16, mnc: u16, pci: u16, near: (f64, f64), within: f64) -> Option<Rec> {
        let k = (act, mcc, mnc, pci);
        let mut i = self.lower(self.np, |i| self.prec(i), |r| r.pkey() < k);
        let mut best: Option<(f64, Rec)> = None;
        while let Some(r) = self.prec(i).filter(|r| r.pkey() == k) {
            let d = dist(near, r.pos());
            if d <= within && best.as_ref().map_or(true, |(bd, _)| d < *bd) {
                best = Some((d, r));
            }
            i += 1;
        }
        best.map(|(_, r)| r)
    }
}

// ---- learned cells (BeaconDB's answers) ----

type CellKey = (u8, u16, u16, u32, u64);

fn load_learned() -> HashMap<CellKey, (f64, f64, f64)> {
    let mut m = HashMap::new();
    for l in fs::read_to_string(LEARNED).unwrap_or_default().lines() {
        let v: Vec<&str> = l.split('\t').collect();
        if v.len() < 8 {
            continue;
        }
        let p = |i: usize| v[i].parse::<f64>().ok();
        if let (Ok(a), Ok(c), Ok(n), Ok(ar), Ok(ce), Some(la), Some(lo), Some(acc)) =
            (v[0].parse(), v[1].parse(), v[2].parse(), v[3].parse(), v[4].parse(), p(5), p(6), p(7))
        {
            m.insert((a, c, n, ar, ce), (la, lo, acc));
        }
    }
    m
}

fn save_learned(k: CellKey, lat: f64, lon: f64, acc: f64) {
    let _ = fs::create_dir_all(STATE);
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).mode(0o600).open(LEARNED) {
        let _ = writeln!(f, "{}\t{}\t{}\t{}\t{}\t{lat:.6}\t{lon:.6}\t{acc:.0}\t{}", k.0, k.1, k.2, k.3, k.4, now());
    }
}

// ---- BeaconDB ----

fn radio_name(act: u8) -> &'static str {
    match act {
        0 => "gsm",
        2 => "wcdma",
        _ => "lte",
    }
}

/// The MLS-style request: every cell the modem gave, never the IP's location
fn beacondb_request(cells: &[Cell], mcc: u16, mnc: u16) -> String {
    let towers: Vec<String> = cells
        .iter()
        .filter(|c| c.ci.is_some() || c.pci.is_some())
        .map(|c| {
            let mut f = vec![
                format!("\"radioType\":\"{}\"", radio_name(c.act)),
                format!("\"mobileCountryCode\":{}", c.mcc.unwrap_or(mcc)),
                format!("\"mobileNetworkCode\":{}", c.mnc.unwrap_or(mnc)),
            ];
            if let Some(a) = c.area {
                f.push(format!("\"locationAreaCode\":{a}"));
            }
            if let Some(ci) = c.ci {
                f.push(format!("\"cellId\":{ci}"));
            }
            if let Some(p) = c.pci {
                f.push(format!("\"psc\":{p}"));
            }
            if let Some(r) = c.rsrp {
                f.push(format!("\"signalStrength\":{}", r.round() as i64));
            }
            if let Some(t) = c.ta {
                f.push(format!("\"timingAdvance\":{t}"));
            }
            format!("{{{}}}", f.join(","))
        })
        .collect();
    format!("{{\"considerIp\":false,\"cellTowers\":[{}]}}", towers.join(","))
}

fn json_num(s: &str, key: &str) -> Option<f64> {
    let i = s.find(&format!("\"{key}\""))? + key.len() + 2;
    let rest = s[i..].trim_start().strip_prefix(':')?.trim_start();
    let end = rest.find(|c: char| !(c.is_ascii_digit() || "+-.eE".contains(c))).unwrap_or(rest.len());
    rest[..end].parse().ok()
}

/// (lat, lon, accuracy) from a geolocate answer
fn beacondb_answer(s: &str) -> Option<(f64, f64, f64)> {
    let loc = &s[s.find("\"location\"")?..];
    Some((json_num(loc, "lat")?, json_num(loc, "lng")?, json_num(s, "accuracy")?))
}

fn beacondb(cells: &[Cell], mcc: u16, mnc: u16) -> Result<(f64, f64, f64), String> {
    let mut child = Command::new("curl")
        .args(["-sS", "--max-time", "15", "-A", "titan-cellloc/0.1", "-H", "Content-Type: application/json", "--data-binary", "@-", BEACONDB])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("curl: {e}"))?;
    child.stdin.take().unwrap().write_all(beacondb_request(cells, mcc, mnc).as_bytes()).map_err(|e| e.to_string())?;
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    let body = String::from_utf8_lossy(&out.stdout);
    beacondb_answer(&body).ok_or_else(|| if body.contains("notFound") { "not known there".into() } else { "no answer".into() })
}

// ---- geometry ----

fn dist(a: (f64, f64), b: (f64, f64)) -> f64 {
    let (la1, lo1, la2, lo2) = (a.0.to_radians(), a.1.to_radians(), b.0.to_radians(), b.1.to_radians());
    let h = ((la2 - la1) / 2.0).sin().powi(2) + la1.cos() * la2.cos() * ((lo2 - lo1) / 2.0).sin().powi(2);
    2.0 * 6_371_000.0 * h.sqrt().asin()
}

/// Metres east and north of `o`, and back
fn to_xy(o: (f64, f64), p: (f64, f64)) -> (f64, f64) {
    ((p.1 - o.1) * 111_320.0 * o.0.to_radians().cos(), (p.0 - o.0) * 110_540.0)
}
fn from_xy(o: (f64, f64), xy: (f64, f64)) -> (f64, f64) {
    (o.0 + xy.1 / 110_540.0, o.1 + xy.0 / (111_320.0 * o.0.to_radians().cos()))
}

/// A site heard at `rsrp`: stronger is nearer. Weight ~ 1/distance for a path-loss exponent of 3
fn weight(rsrp: Option<f64>) -> f64 {
    10f64.powf((rsrp.unwrap_or(-110.0) + 140.0) / 30.0)
}

#[derive(Debug, Clone, Copy)]
struct Anchor {
    pos: (f64, f64),
    w: f64,
    range: f64,
}

/// The estimate and its accuracy (m) from the serving site (first) and the neighbours' sites
fn estimate(anchors: &[Anchor], ta: Option<u32>) -> ((f64, f64), f64) {
    let s = anchors[0];
    let ring = ta.map(|t| t as f64 * TA_M);
    if anchors.len() == 1 {
        // no direction: the whole disc out to the TA ring, else the cell's spread
        let acc = match ring {
            Some(d) => d + TA_M,
            None if s.range > 0.0 => s.range,
            None => 2_000.0,
        };
        return (s.pos, acc.clamp(150.0, 20_000.0));
    }
    let wsum: f64 = anchors.iter().map(|a| a.w).sum();
    let xy: Vec<(f64, f64)> = anchors.iter().map(|a| to_xy(s.pos, a.pos)).collect();
    let mut c = (
        xy.iter().zip(anchors).map(|(p, a)| p.0 * a.w).sum::<f64>() / wsum,
        xy.iter().zip(anchors).map(|(p, a)| p.1 * a.w).sum::<f64>() / wsum,
    );
    // the timing advance puts the phone on a ring round the serving site; the neighbours
    // give the direction
    let r = c.0.hypot(c.1);
    if let Some(d) = ring {
        if r > 1.0 {
            c = (c.0 * d / r, c.1 * d / r);
        }
    }
    let spread = (xy.iter().zip(anchors).map(|(p, a)| a.w * ((p.0 - c.0).powi(2) + (p.1 - c.1).powi(2))).sum::<f64>() / wsum).sqrt();
    let mut acc = spread;
    if let Some(d) = ring {
        acc = acc.min(d + TA_M);
    }
    (from_xy(s.pos, c), acc.clamp(200.0, 20_000.0))
}

// ---- one estimate ----

#[derive(Debug)]
struct Fix {
    lat: f64,
    lon: f64,
    acc: f64,
    used: usize,
    seen: usize,
    source: &'static str,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// For the log: the last two hex digits of an id
fn mask(v: Option<u64>) -> String {
    v.map(|v| format!("..{:02x}", v & 0xff)).unwrap_or_else(|| "-".into())
}

fn describe(c: &Cell) -> String {
    let rat = match c.act {
        0 => "GSM",
        2 => "UMTS",
        _ => "LTE",
    };
    let rsrp = c.rsrp.map(|r| format!(" {r:.0} dBm")).unwrap_or_default();
    let ta = c.ta.map(|t| format!(" TA {t}")).unwrap_or_default();
    format!("{rat} ci {} pci {}{rsrp}{ta}", mask(c.ci), c.pci.map(|p| p.to_string()).unwrap_or("-".into()))
}

fn locate(cells: &[Cell], db: Option<&Db>, verbose: bool) -> Result<Fix, String> {
    let s = cells.first().ok_or("no cells")?;
    let (Some(mcc), Some(mnc)) = (s.mcc, s.mnc) else { return Err("the serving cell has no network code".into()) };
    let key = (s.act, mcc, mnc, s.area.unwrap_or(0), s.ci.unwrap_or(0));
    let mut learned = load_learned();
    let mut anchors = vec![];
    let mut source = "db";
    if let (Some(db), Some(area), Some(ci)) = (db, s.area, s.ci) {
        if let Some(r) = db.exact(s.act, mcc, mnc, area, ci) {
            anchors.push(Anchor { pos: r.pos(), w: weight(s.rsrp), range: r.range as f64 });
        } else if let Some(r) = (s.act == 7).then(|| db.sibling(mcc, mnc, area, ci)).flatten() {
            if verbose {
                println!("serving cell not in the DB; another sector of its site is");
            }
            anchors.push(Anchor { pos: r.pos(), w: weight(s.rsrp), range: r.range as f64 + SIBLING_EXTRA_M });
        }
    }
    if anchors.is_empty() {
        if let Some(&(la, lo, acc)) = learned.get(&key) {
            anchors.push(Anchor { pos: (la, lo), w: weight(s.rsrp), range: acc });
            source = "learned";
        }
    }
    if anchors.is_empty() {
        if !std::path::Path::new(ONLINE).exists() {
            return Err(format!("serving cell not in {}; BeaconDB is off", if db.is_some() { "the DB" } else { "any DB (none imported)" }));
        }
        let (la, lo, acc) = beacondb(cells, mcc, mnc).map_err(|e| format!("BeaconDB: {e}"))?;
        save_learned(key, la, lo, acc);
        learned.insert(key, (la, lo, acc));
        // BeaconDB's answer already uses every cell sent: it is the estimate
        return Ok(Fix { lat: la, lon: lo, acc, used: cells.len(), seen: cells.len(), source: "beacondb" });
    }
    let serving_pos = anchors[0].pos;
    for (i, n) in cells.iter().enumerate().skip(1) {
        let (nmcc, nmnc) = (n.mcc.unwrap_or(mcc), n.mnc.unwrap_or(mnc));
        let site = match (db, n.area, n.ci) {
            (Some(db), Some(a), Some(ci)) => db.exact(n.act, nmcc, nmnc, a, ci),
            _ => None,
        }
        .or_else(|| db.zip(n.pci).and_then(|(db, p)| db.by_pci(n.act, nmcc, nmnc, p, serving_pos, NEAR_M)));
        match site {
            Some(r) => anchors.push(Anchor { pos: r.pos(), w: weight(n.rsrp), range: r.range as f64 }),
            None if verbose => println!("neighbour {i} ({}) not placed", describe(n)),
            None => {}
        }
    }
    let used = anchors.len();
    let (pos, acc) = estimate(&anchors, s.ta);
    Ok(Fix { lat: pos.0, lon: pos.1, acc, used, seen: cells.len(), source })
}

fn write_out(f: &Fix) {
    let body = format!(
        "{{\"time\":{},\"lat\":{:.6},\"lon\":{:.6},\"accuracy\":{:.0},\"cells_used\":{},\"cells_seen\":{},\"source\":\"{}\"}}\n",
        now(),
        f.lat,
        f.lon,
        f.acc,
        f.used,
        f.seen,
        f.source
    );
    let tmp = format!("{OUT}.new");
    if fs::write(&tmp, body).is_ok() {
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o644));
        let _ = fs::rename(&tmp, OUT);
    }
}

fn gnss_position() -> Option<(f64, f64)> {
    let s = fs::read_to_string(GNSS_POS).ok()?;
    let mut it = s.split_whitespace().map(|v| v.parse::<f64>());
    Some((it.next()?.ok()?, it.next()?.ok()?))
}

/// The GPS daemon starts its search from a rough position (tens of km): give it ours when it
/// has none or the phone has moved far from it
fn seed_gnss(f: &Fix) -> Option<f64> {
    if f.acc > 20_000.0 || !std::path::Path::new(GNSS_POS).parent()?.is_dir() {
        return None;
    }
    let off = gnss_position().map(|p| dist(p, (f.lat, f.lon)));
    if off.is_some_and(|d| d < SEED_OFF_M) {
        return None;
    }
    let tmp = format!("{GNSS_POS}.new");
    fs::write(&tmp, format!("{:.6} {:.6}\n", f.lat, f.lon)).ok()?;
    fs::rename(&tmp, GNSS_POS).ok()?;
    Some(off.unwrap_or(f64::INFINITY))
}

fn once(verbose: bool) -> Result<Fix, String> {
    let line = query_modem()?;
    let cells = parse_ecell(&line);
    if cells.is_empty() {
        return Err("+ECELL listed no usable cell".into());
    }
    if verbose {
        for (i, c) in cells.iter().enumerate() {
            println!("{} {}", if i == 0 { "serving  " } else { "neighbour" }, describe(c));
        }
    }
    let db = Db::open(DB);
    let fix = locate(&cells, db.as_ref(), verbose)?;
    write_out(&fix);
    let ref_gps = gnss_position().map(|p| dist(p, (fix.lat, fix.lon)));
    println!(
        "estimate from {} of {} cells ({}), accuracy {:.0} m{}",
        fix.used,
        fix.seen,
        fix.source,
        fix.acc,
        ref_gps.map(|d| format!(", {:.0} m from the GPS daemon's last position", d)).unwrap_or_default()
    );
    if let Some(off) = seed_gnss(&fix) {
        println!("gave the GPS daemon this rough position ({})", if off.is_finite() { format!("its own was {:.0} km off", off / 1000.0) } else { "it had none".into() });
    }
    Ok(fix)
}

fn import(args: &[String]) -> Result<(), String> {
    let mccs: Option<Vec<u16>> = args.iter().position(|a| a == "--mcc").and_then(|i| args.get(i + 1)).map(|s| s.split(',').filter_map(|m| m.trim().parse().ok()).collect());
    let mut recs = vec![];
    let (mut rows, mut skipped) = (0u64, 0u64);
    for line in std::io::stdin().lock().lines() {
        let line = line.map_err(|e| e.to_string())?;
        rows += 1;
        match parse_csv(&line) {
            Some(r) if mccs.as_ref().map_or(true, |m| m.contains(&r.mcc)) => recs.push(r),
            _ => skipped += 1,
        }
    }
    fs::create_dir_all(STATE).map_err(|e| e.to_string())?;
    let (n, np) = write_db(recs, DB).map_err(|e| e.to_string())?;
    println!("{rows} rows: {n} cells in {DB} ({np} with a PCI/PSC), {skipped} skipped");
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let r = match args.first().map(String::as_str) {
        None => once(true).map(|_| ()),
        Some("watch") => {
            let secs = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(300u64).max(30);
            let mut last_err = String::new();
            loop {
                match once(false) {
                    Ok(_) => last_err.clear(),
                    Err(e) => {
                        if e != last_err {
                            println!("no estimate: {e}");
                        }
                        last_err = e;
                    }
                }
                sleep(Duration::from_secs(secs));
            }
        }
        Some("cells") => cells_cmd(&args[1..]),
        Some("import") => import(&args[1..]),
        Some("online") => match args.get(1).map(String::as_str) {
            Some("on") => fs::create_dir_all(STATE).and_then(|_| fs::write(ONLINE, "")).map_err(|e| e.to_string()).map(|_| println!("BeaconDB on: unknown cells are sent to {BEACONDB}")),
            Some("off") => {
                let _ = fs::remove_file(ONLINE);
                println!("BeaconDB off");
                Ok(())
            }
            _ => {
                println!("BeaconDB {}", if std::path::Path::new(ONLINE).exists() { "on" } else { "off" });
                Ok(())
            }
        },
        Some(_) => Err("usage: titan-cellloc [watch [SECS] | cells [--json [SECS]] | import [--mcc A,B] < cells.csv | online on|off|status]".into()),
    };
    if let Err(e) = r {
        eprintln!("titan-cellloc: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // made-up cells and places (a grid over open ocean): no real ones
    const ECELL: &str = "+ECELL: 3,7,1a2b3c4,5e,1,\"1\",101,30,-1,-380,-40,5,12,15,7,66486,\
        7,FFFFFFF,FFFF,2147483647,\"\",202,25,-1,-420,-50,2147483647,8,10,2147483647,66486,\
        7,FFFFFFF,FFFF,2147483647,\"\",303,20,-1,-460,-60,2147483647,4,6,2147483647,66486";

    fn rec(act: u8, area: u32, cell: u64, pci: u16, lat: f64, lon: f64, range: u32) -> Rec {
        Rec { act, mcc: 1, mnc: 1, area, cell, lat: (lat * 1e7) as i32, lon: (lon * 1e7) as i32, range, pci, samples: 1 }
    }

    #[test]
    fn ecell_layout() {
        let c = parse_ecell(ECELL);
        assert_eq!(c.len(), 3);
        assert_eq!(c[0], Cell { act: 7, ci: Some(0x1a2b3c4), area: Some(0x5e), mcc: Some(1), mnc: Some(1), pci: Some(101), rsrp: Some(-95.0), ta: Some(5), arfcn: Some(66486) });
        assert_eq!((c[1].ci, c[1].area, c[1].mcc, c[1].pci, c[1].rsrp, c[1].ta), (None, None, None, Some(202), Some(-105.0), None));
        // 13 values a cell (no BSIC/ARFCN), and garbage
        let short = "+ECELL: 1,7,1a2b3c4,5e,1,\"1\",101,30,-1,-380,-40,5,12,15";
        assert_eq!(parse_ecell(short)[0].arfcn, None);
        assert!(parse_ecell("+ECELL: 0").is_empty());
        assert!(parse_ecell("+ECELL: 2,7,1").is_empty());
        assert!(parse_ecell("+CEREG: 1").is_empty());
    }

    #[test]
    fn csv_rows() {
        let r = parse_csv("LTE,1,1,94,27443140,101,-30.5,-40.25,1200,33,1,0,0,0").unwrap();
        assert_eq!((r.act, r.area, r.cell, r.pci, r.range, r.samples), (7, 94, 27443140, 101, 1200, 33));
        assert_eq!(r.pos(), (-40.25, -30.5));
        assert!(parse_csv("radio,mcc,net,area,cell,unit,lon,lat,range,samples").is_none());
        assert!(parse_csv("CDMA,1,1,1,1,0,0,0,0,0").is_none());
        assert_eq!(parse_csv("GSM,1,1,1,1,,0,0,0,0").unwrap().pci, 0xffff);
    }

    fn test_db(name: &str, recs: Vec<Rec>) -> Db {
        let p = std::env::temp_dir().join(format!("titan-cellloc-{name}-{}.db", std::process::id()));
        write_db(recs, p.to_str().unwrap()).unwrap();
        Db::open(p.to_str().unwrap()).unwrap()
    }

    #[test]
    fn db_lookups() {
        let mut recs = vec![];
        for i in 0..500u64 {
            recs.push(rec(7, (i % 7) as u32, 1000 + i * 3, (i % 50) as u16, -40.0 + i as f64 * 0.01, -30.0, 900));
        }
        recs.push(rec(7, 0x5e, 0x1a2b3c4, 101, -40.0, -30.0, 1500));
        recs.push(rec(7, 0x5e, 0x1a2b301, 101, -40.001, -30.0, 1500)); // another sector, same site
        let db = test_db("lookups", recs);
        assert_eq!(db.exact(7, 1, 1, 0x5e, 0x1a2b3c4).unwrap().range, 1500);
        assert!(db.exact(7, 1, 1, 0x5f, 0x1a2b3c4).is_none());
        assert_eq!(db.sibling(1, 1, 0x5e, 0x1a2b3ff).unwrap().cell, 0x1a2b301);
        assert!(db.sibling(1, 1, 0x5e, 0x1a2c3ff).is_none());
        // PCI 7: sites every 0.5 deg of latitude from -39.93; the nearest to -38 within 15 km
        let r = db.by_pci(7, 1, 1, 7, (-38.0, -30.0), 15_000.0).unwrap();
        assert!(dist(r.pos(), (-38.0, -30.0)) < 15_000.0);
        assert!(db.by_pci(7, 1, 1, 7, (-20.0, -30.0), 15_000.0).is_none());
    }

    #[test]
    fn locate_with_neighbours_and_ta() {
        // serving site at the origin; neighbours 3 km east and 3 km north-east
        let o = (-40.0, -30.0);
        let e = from_xy(o, (3000.0, 0.0));
        let ne = from_xy(o, (2121.0, 2121.0));
        let db = test_db("locate", vec![
            rec(7, 0x5e, 0x1a2b3c4, 101, o.0, o.1, 1500),
            rec(7, 0x60, 0x1a2c001, 202, e.0, e.1, 1500),
            rec(7, 0x61, 0x1a2d001, 303, ne.0, ne.1, 1500),
            rec(7, 0x62, 0x1a2e001, 202, -41.0, -30.0, 1500), // the same PCI far away
        ]);
        let f = locate(&parse_ecell(ECELL), Some(&db), false).unwrap();
        assert_eq!((f.used, f.seen, f.source), (3, 3, "db"));
        // TA 5: about 390 m from the serving site, towards the neighbours (east-north-east)
        let (x, y) = to_xy(o, (f.lat, f.lon));
        assert!((x.hypot(y) - 5.0 * TA_M).abs() < 5.0, "{x} {y}");
        assert!(x > 0.0 && y > 0.0 && x > y);
        assert!((200.0..=TA_M * 6.0).contains(&f.acc));
    }

    #[test]
    fn serving_alone() {
        let a = Anchor { pos: (-40.0, -30.0), w: 1.0, range: 3000.0 };
        assert_eq!(estimate(&[a], None), ((-40.0, -30.0), 3000.0));
        assert!((estimate(&[a], Some(10)).1 - 11.0 * TA_M).abs() < 1e-6);
        assert_eq!(estimate(&[Anchor { range: 0.0, ..a }], None).1, 2000.0);
    }

    #[test]
    fn beacondb_shapes() {
        let req = beacondb_request(&parse_ecell(ECELL), 1, 1);
        assert!(req.starts_with("{\"considerIp\":false,"));
        assert!(req.contains("\"cellId\":27440068") && req.contains("\"locationAreaCode\":94"));
        assert!(req.contains("\"psc\":202,\"signalStrength\":-105"));
        assert!(req.contains("\"timingAdvance\":5"));
        let ans = "{\"location\": {\"lat\": -40.5, \"lng\": -30.25}, \"accuracy\": 1234.5}";
        assert_eq!(beacondb_answer(ans), Some((-40.5, -30.25, 1234.5)));
        assert_eq!(beacondb_answer("{\"error\":{\"code\":404,\"message\":\"notFound\"}}"), None);
    }

    #[test]
    fn masks() {
        assert_eq!(mask(Some(0x1a2b3c4)), "..c4");
        assert_eq!(describe(&parse_ecell(ECELL)[0]), "LTE ci ..c4 pci 101 -95 dBm TA 5");
    }

    #[test]
    fn place_sites() {
        // made-up cells and sites
        let path = std::env::temp_dir().join(format!("tcelldb-{}", std::process::id()));
        let p = path.to_str().unwrap();
        let rec = |cell, pci, lat: f64| Rec { act: 7, mcc: 1, mnc: 1, area: 0x5e, cell, lat: (lat * 1e7) as i32, lon: 0, range: 500, pci, samples: 3 };
        write_db(vec![rec(0x1a2b301, 101, 1.0), rec(0x777700, 202, 1.01)], p).unwrap();
        let db = Db::open(p).unwrap();
        let ecell = "+ECELL: 2,7,1a2b3c4,5e,1,\"01\",101,30,-1,-380,-40,5,12,15,7,66486,\
            7,FFFFFFF,FFFF,2147483647,\"\",202,25,-1,-420,-50,2147483647,8,10,2147483647,66486";
        let mut r = cells::Report { cells: cells::parse_ecell(ecell), ..Default::default() };
        place(&mut r, Some(&db));
        assert_eq!(r.cells[0].site.as_ref().map(|s| (s.how, s.range)), Some(("site", 1500.0)));
        assert_eq!(r.cells[1].site.as_ref().map(|s| (s.how, (s.lat * 100.0).round())), Some(("pci", 101.0)));
        let mut none = cells::Report { cells: cells::parse_ecell(ecell), ..Default::default() };
        place(&mut none, None);
        assert!(none.cells.iter().all(|c| c.site.is_none()));
        let _ = fs::remove_file(p);
    }

    #[test]
    fn online_learned() {
        // a cell BeaconDB answered for before (made up): placed without asking again
        let ecell = "+ECELL: 1,7,1a2b3c4,5e,1,\"01\",101,30,-1,-380,-40,5,12,15,7,66486";
        let mut r = cells::Report { cells: cells::parse_ecell(ecell), ..Default::default() };
        let mut on = Online { learned: HashMap::from([((7, 1, 1, 0x5e, 0x1a2b3c4), (1.5, 2.5, 700.0))]), tried: HashMap::new() };
        place_online(&mut r, &mut on);
        assert_eq!(r.cells[0].site.as_ref().map(|s| (s.how, s.range)), Some(("beacondb", 700.0)));
        assert_eq!(to_bin(&r.cells[0]).mnc, Some(1));
    }
}
