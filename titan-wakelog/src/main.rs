//! titan-wakelog: what wakes the Titan Pocket from sleep, wake by wake, in everyday use.
//!
//! The kernel's mt6771-spm driver prints one line for every deep sleep as the phone comes out of
//! it (`mt6771-spm: suspend 0: ... r12 0x100, ... slept 285144 ms, debug 0x1913ff ...`); R12 is
//! the SPM's record of what ended the sleep. This service reads those lines from /dev/kmsg and,
//! for each wake, writes one line with
//!
//!   - how long the sleep was and what ended it (R12's bits by the SPM's own names:
//!     `CCIF0` the modem, `EINT` the PMIC (RTC alarm, power key, charger) or another external
//!     interrupt, `CONN2AP` the connectivity chip, `KP` the keypad, ...),
//!   - which of the kernel's wakeup sources counted events since the last wake
//!     (/sys/class/wakeup: `mt6358-rtc`, `titan-ims`, `bt_drv`, ...),
//!   - the screen (titan-powerkey's /run/titan/screen.off), the cable and the battery charge,
//!   - what the modem sent while the phone slept (titan_modem's debugfs "rx": packets per
//!     CCCI channel, AT lines by name only),
//!   - the packets the phone sent and received from the wake until it went back to sleep (at
//!     most WINDOW seconds): interface, direction, protocol and ports, and for TCP and UDP the
//!     process that owns the local socket (`[titan-mail]`, from /proc/net and the
//!     processes' fds; `[?]` once the socket is gone). Ephemeral ports (32768 and up) are shown
//!     as `*`. No addresses are kept, read past the transport header or written anywhere.
//!
//! A wake with no packets and `CCIF0` came from the modem itself: an AT report or a modem
//! message. Once an hour (at the first wake after the hour turns) a summary line counts the
//! wakes by reason, the time asleep, the packets by kind and, when the cable stayed out, the
//! average current from the battery gauge's charge (1 mAh steps).
//!
//! Packets come from an AF_PACKET socket on every interface but the loopback and USB gadget
//! ones, read 128 bytes at a time. While the phone sleeps this process is frozen; what arrives
//! at the wake is read after it, which is the moment the log wants.
//!
//! Log: /var/log/titan-wakelog/YYYY-MM-DD.log, one line per wake, flushed as written. It holds
//! the phone's own traffic pattern: never commit or publish it.
//!
//!   titan-wakelog            the service
//!   titan-wakelog summary [YYYY-MM-DD]
//!                            today's (or that day's) wakes by reason and packets by kind

use std::collections::{HashMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::io::AsRawFd;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

const DIR: &str = "/var/log/titan-wakelog";
const SCREEN_OFF: &str = "/run/titan/screen.off";
const PS: &str = "/sys/class/power_supply";
const GAUGE: &str = "oz8806-battery";
const WINDOW: f64 = 15.0; // seconds after a wake whose packets are counted for it
const KEEP: f64 = 120.0; // seconds of packets kept in memory

// ---- libc, without crates ----

#[repr(C)]
struct SockaddrLl {
    family: u16,
    protocol: u16,
    ifindex: i32,
    hatype: u16,
    pkttype: u8,
    halen: u8,
    addr: [u8; 8],
}

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}

#[repr(C)]
struct Tm {
    sec: i32,
    min: i32,
    hour: i32,
    mday: i32,
    mon: i32,
    year: i32,
    wday: i32,
    yday: i32,
    isdst: i32,
    gmtoff: i64,
    zone: *const u8,
}

extern "C" {
    fn socket(domain: i32, ty: i32, proto: i32) -> i32;
    fn recvfrom(fd: i32, buf: *mut u8, len: usize, flags: i32, addr: *mut SockaddrLl, alen: *mut u32) -> isize;
    fn poll(fds: *mut PollFd, n: u64, timeout: i32) -> i32;
    fn localtime_r(t: *const i64, tm: *mut Tm) -> *mut Tm;
    fn tzset();
}

const AF_PACKET: i32 = 17;
const SOCK_DGRAM: i32 = 2;
const ETH_P_ALL_BE: i32 = 0x0300; // htons(3)
const MSG_TRUNC: i32 = 0x20;
const POLLIN: i16 = 1;

fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

fn local(t: f64) -> Tm {
    let s = t as i64;
    let mut tm = Tm { sec: 0, min: 0, hour: 0, mday: 0, mon: 0, year: 0, wday: 0, yday: 0, isdst: 0, gmtoff: 0, zone: std::ptr::null() };
    unsafe {
        tzset();
        localtime_r(&s, &mut tm);
    }
    tm
}

fn hms(t: f64) -> String {
    let tm = local(t);
    format!("{:02}:{:02}:{:02}", tm.hour, tm.min, tm.sec)
}

fn day(t: f64) -> String {
    let tm = local(t);
    format!("{:04}-{:02}-{:02}", tm.year + 1900, tm.mon + 1, tm.mday)
}

fn read(path: &str) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

// ---- packets ----

struct Pkt {
    t: f64,
    kind: String,
}

#[derive(Default)]
struct Packets {
    recent: VecDeque<Pkt>,
}

fn port(p: u16) -> String {
    if p >= 32768 { "*".into() } else { p.to_string() }
}

fn ports(b: &[u8]) -> String {
    if b.len() < 4 {
        return String::new();
    }
    let s = u16::from_be_bytes([b[0], b[1]]);
    let d = u16::from_be_bytes([b[2], b[3]]);
    format!(" {}>{}", port(s), port(d))
}

fn icmp6(t: u8) -> String {
    match t {
        128 => "echo-request".into(),
        129 => "echo-reply".into(),
        133 => "router-solicit".into(),
        134 => "router-advert".into(),
        135 => "neighbor-solicit".into(),
        136 => "neighbor-advert".into(),
        143 => "mld-report".into(),
        _ => format!("type {}", t),
    }
}

/// The local socket's owner: (TCP?, port) -> process name, from /proc/net/{tcp,udp}{,6}
/// (inodes) and /proc/*/fd (socket:[inode]). Rescanned on a miss or an entry older than
/// OWNER_AGE (a port can pass to another process), at most once a second.
#[derive(Default)]
struct Owners {
    names: HashMap<(bool, u16), (String, f64)>,
    scanned: f64,
}

const OWNER_AGE: f64 = 300.0;

impl Owners {
    fn get(&mut self, key: (bool, u16), t: f64) -> String {
        let fresh = self.names.get(&key).is_some_and(|(_, seen)| t - seen < OWNER_AGE);
        if !fresh && t - self.scanned >= 1.0 {
            self.names.retain(|_, (_, seen)| t - *seen < OWNER_AGE);
            self.scan(t);
        }
        self.names.get(&key).map(|(n, _)| n.clone()).unwrap_or_else(|| "?".into())
    }

    fn scan(&mut self, t: f64) {
        self.scanned = t;
        let mut inodes: HashMap<u64, (bool, u16)> = HashMap::new();
        for (f, tcp) in [("tcp", true), ("tcp6", true), ("udp", false), ("udp6", false)] {
            let Ok(text) = fs::read_to_string(format!("/proc/net/{}", f)) else { continue };
            for l in text.lines().skip(1) {
                let c: Vec<&str> = l.split_whitespace().collect();
                if c.len() < 10 {
                    continue;
                }
                let port = c[1].rsplit(':').next().and_then(|p| u16::from_str_radix(p, 16).ok());
                if let (Some(port), Ok(ino)) = (port, c[9].parse::<u64>()) {
                    if ino != 0 {
                        inodes.insert(ino, (tcp, port));
                    }
                }
            }
        }
        let Ok(procs) = fs::read_dir("/proc") else { return };
        for e in procs.flatten() {
            let pid = e.file_name().to_string_lossy().to_string();
            if !pid.bytes().all(|c| c.is_ascii_digit()) {
                continue;
            }
            let Ok(fds) = fs::read_dir(format!("/proc/{}/fd", pid)) else { continue };
            let mut comm = None;
            for fd in fds.flatten() {
                let Ok(l) = fs::read_link(fd.path()) else { continue };
                let l = l.to_string_lossy();
                let Some(ino) = l.strip_prefix("socket:[").and_then(|r| r.strip_suffix(']')).and_then(|n| n.parse::<u64>().ok()) else { continue };
                if let Some(key) = inodes.get(&ino) {
                    let name = comm.get_or_insert_with(|| read(&format!("/proc/{}/comm", pid)).unwrap_or_else(|| "?".into())).clone();
                    self.names.insert(*key, (name, t));
                }
            }
        }
    }
}

/// Protocol and ports of an IP packet, and for TCP/UDP (TCP?, source port, destination port);
/// nothing from the addresses.
fn classify(b: &[u8]) -> (String, Option<(bool, u16, u16)>) {
    if b.is_empty() {
        return ("empty".into(), None);
    }
    let (mut nh, mut off) = match b[0] >> 4 {
        4 if b.len() >= 20 => (b[9], ((b[0] & 15) as usize) * 4),
        6 if b.len() >= 40 => (b[6], 40),
        4 | 6 => return ("ip short".into(), None),
        _ => return ("not ip".into(), None),
    };
    let v6 = b[0] >> 4 == 6;
    // IPv6 extension headers: hop-by-hop, routing, destination options, fragment
    while v6 && matches!(nh, 0 | 43 | 60 | 44) && off + 8 <= b.len() {
        let next = b[off];
        off += if nh == 44 { 8 } else { 8 + 8 * b[off + 1] as usize };
        nh = next;
    }
    let rest = if off <= b.len() { &b[off..] } else { &[][..] };
    let fam = if v6 { "ip6" } else { "ip4" };
    let sock = if matches!(nh, 6 | 17) && rest.len() >= 4 {
        Some((nh == 6, u16::from_be_bytes([rest[0], rest[1]]), u16::from_be_bytes([rest[2], rest[3]])))
    } else {
        None
    };
    let kind = match nh {
        6 => format!("{} tcp{}", fam, ports(rest)),
        17 => format!("{} udp{}", fam, ports(rest)),
        1 => format!("ip4 icmp type {}", rest.first().copied().unwrap_or(255)),
        58 => format!("icmp6 {}", icmp6(rest.first().copied().unwrap_or(255))),
        50 => format!("{} esp", fam),
        51 => format!("{} ah", fam),
        n => format!("{} proto {}", fam, n),
    };
    (kind, sock)
}

fn ifnames() -> HashMap<i32, String> {
    let mut m = HashMap::new();
    if let Ok(d) = fs::read_dir("/sys/class/net") {
        for e in d.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if let Some(i) = read(&format!("/sys/class/net/{}/ifindex", name)).and_then(|s| s.parse().ok()) {
                m.insert(i, name);
            }
        }
    }
    m
}

fn capture(pk: Arc<Mutex<Packets>>) {
    let fd = unsafe { socket(AF_PACKET, SOCK_DGRAM, ETH_P_ALL_BE) };
    if fd < 0 {
        eprintln!("titan-wakelog: no packet socket ({}); wakes are logged without packets", std::io::Error::last_os_error());
        return;
    }
    let mut names = ifnames();
    let mut owners = Owners::default();
    let mut buf = [0u8; 128];
    loop {
        let mut sa = SockaddrLl { family: 0, protocol: 0, ifindex: 0, hatype: 0, pkttype: 0, halen: 0, addr: [0; 8] };
        let mut alen = std::mem::size_of::<SockaddrLl>() as u32;
        let n = unsafe { recvfrom(fd, buf.as_mut_ptr(), buf.len(), MSG_TRUNC, &mut sa, &mut alen) };
        if n < 0 {
            continue;
        }
        let len = (n as usize).min(buf.len());
        if !names.contains_key(&sa.ifindex) {
            names = ifnames();
        }
        let ifc = names.get(&sa.ifindex).cloned().unwrap_or_else(|| format!("if{}", sa.ifindex));
        if ifc == "lo" || ifc.starts_with("usb") {
            continue;
        }
        let dir = match sa.pkttype {
            0 => "in",
            1 => "bcast",
            2 => "mcast",
            4 => "out",
            _ => "other",
        };
        let t = now();
        let (mut kind, sock) = if u16::from_be(sa.protocol) == 0x0806 { ("arp".into(), None) } else { classify(&buf[..len]) };
        if let Some((tcp, sport, dport)) = sock {
            let lport = match dir {
                "out" => Some(sport),
                "in" => Some(dport),
                _ => None,
            };
            if let Some(lp) = lport {
                kind = format!("{} [{}]", kind, owners.get((tcp, lp), t));
            }
        }
        let mut p = pk.lock().unwrap();
        p.recent.push_back(Pkt { t, kind: format!("{} {} {}", ifc, dir, kind) });
        while p.recent.front().map_or(false, |f| f.t < t - KEEP) {
            p.recent.pop_front();
        }
    }
}

// ---- wakes ----

const R12: [&str; 32] = [
    "PCM_TIMER", "SSPM_WDT", "KP", "APWDT", "APXGPT1", "CONN2AP", "EINT", "CONN_WDT",
    "CCIF0", "LOWBATTERY", "SSPM", "SCP", "SCP_WDT", "PCM_WDT", "USB_CDSC", "USB_POWERDWN",
    "SYS_TIMER", "EINT_SECURE", "CCIF1", "UART0", "AFE", "THERM_CTRL", "SYS_CIRQ", "MD2AP_PEER",
    "CSYSPWREQ", "MD1_WDT", "CLDMA", "SEJ_WDT", "ALL_SSPM", "CPU_IRQ", "CPU_WFI_AND", "MCUSYS_IDLE",
];

/// R12's bits by name; bit 0 (the PCM timer) is set along with others and only named alone.
fn reasons(r12: u32) -> String {
    let named: Vec<&str> = (1..32).filter(|b| r12 & (1 << b) != 0).map(|b| R12[b]).collect();
    if named.is_empty() {
        if r12 & 1 != 0 { "PCM_TIMER".into() } else { "none".into() }
    } else {
        named.join("+")
    }
}

fn field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let i = line.find(key)? + key.len();
    line[i..].split(|c: char| c == ',' || c == ' ').next()
}

fn hex(s: Option<&str>) -> u32 {
    s.and_then(|s| u32::from_str_radix(s.trim_start_matches("0x"), 16).ok()).unwrap_or(0)
}

fn wakeup_counts() -> HashMap<String, u64> {
    let mut m = HashMap::new();
    if let Ok(d) = fs::read_dir("/sys/class/wakeup") {
        for e in d.flatten() {
            let p = e.path();
            let name = read(&p.join("name").to_string_lossy());
            let n = read(&p.join("event_count").to_string_lossy()).and_then(|s| s.parse().ok());
            if let (Some(name), Some(n)) = (name, n) {
                m.insert(name, n);
            }
        }
    }
    m
}

fn plugged() -> bool {
    fs::read_dir(PS).map(|d| {
        d.flatten().any(|e| {
            let p = e.path().to_string_lossy().to_string();
            matches!(read(&format!("{}/type", p)).as_deref(), Some("USB") | Some("Mains"))
                && read(&format!("{}/online", p)).as_deref() == Some("1")
        })
    }).unwrap_or(false)
}

fn charge_mah() -> Option<i64> {
    read(&format!("{}/{}/charge_now", PS, GAUGE)).and_then(|s| s.parse::<i64>().ok()).map(|u| u / 1000)
}

const MODEM_RX: &str = "/sys/kernel/debug/titan-modem/rx";

/// The modem driver's receive counters (titan_modem's debugfs "rx", kernel modules from
/// 2026-11-17): packets per CCCI channel and AT lines by name (the text before ':', so no
/// identities or cell IDs). Empty when the file isn't there.
fn modem_rx() -> HashMap<String, u64> {
    let mut m = HashMap::new();
    let Ok(t) = fs::read_to_string(MODEM_RX) else { return m };
    for l in t.lines() {
        if let Some(rest) = l.strip_prefix("ccci channel packets:") {
            for f in rest.split_whitespace() {
                if let Some((c, n)) = f.split_once(':') {
                    if let (Ok(c), Ok(n)) = (c.parse::<u32>(), n.parse()) {
                        m.insert(format!("ch {}", channel(c)), n);
                    }
                }
            }
        } else {
            let f: Vec<&str> = l.split_whitespace().collect();
            if f.len() == 3 && f[0].parse::<u8>().is_ok() {
                if let Ok(n) = f[2].parse::<u64>() {
                    *m.entry(format!("at {}", f[1])).or_default() += n;
                }
            }
        }
    }
    m
}

/// The vendor's names for the CCCI channels that reach us (eccci's ccci_core.h)
fn channel(c: u32) -> String {
    match c {
        0 => "control".into(),
        2 => "system".into(),
        4 => "pcm".into(),
        10 => "AT".into(),
        14 => "file-service".into(),
        32 => "RPC".into(),
        34 => "IPC".into(),
        38 => "IPC-UART".into(),
        57 => "IMS-audio".into(),
        59 => "IMS-data".into(),
        66 => "ccmni-ack".into(),
        n => format!("{}", n),
    }
}

/// What the modem sent between two readings of the counters, most first
fn modem_delta(before: &HashMap<String, u64>, after: &HashMap<String, u64>) -> String {
    let mut d: Vec<(String, u64)> = after.iter()
        .filter_map(|(k, v)| {
            let n = v.saturating_sub(*before.get(k).unwrap_or(&0));
            if n > 0 { Some((k.clone(), n)) } else { None }
        })
        .collect();
    d.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    d.iter().map(|(k, n)| format!("{}x {}", n, k)).collect::<Vec<_>>().join(", ")
}

struct Wake {
    t: f64,
    slept_ms: u64,
    r12: u32,
    debug: u32,
    sources: String,
    screen_off: bool,
    plugged: bool,
    charge: Option<i64>,
    modem_before: HashMap<String, u64>, // the counters as the phone went to sleep
}

struct Hour {
    key: i64,
    t0: f64,
    q0: Option<i64>,
    t1: f64,
    q1: Option<i64>,
    plugged: bool,
    wakes: u32,
    slept_ms: u64,
    by: HashMap<String, u32>,
    pk: HashMap<String, u32>,
    md: HashMap<String, u32>,
}

impl Hour {
    fn new(t: f64, q: Option<i64>, plugged: bool) -> Hour {
        Hour { key: (t / 3600.0) as i64, t0: t, q0: q, t1: t, q1: q, plugged, wakes: 0, slept_ms: 0, by: HashMap::new(), pk: HashMap::new(), md: HashMap::new() }
    }
}

fn append(t: f64, line: &str) {
    let _ = fs::create_dir_all(DIR);
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(format!("{}/{}.log", DIR, day(t))) {
        let _ = writeln!(f, "{}", line);
    }
}

fn top(m: &HashMap<String, u32>, n: usize) -> String {
    let mut v: Vec<_> = m.iter().collect();
    v.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
    v.iter().take(n).map(|(k, c)| format!("{}x {}", c, k)).collect::<Vec<_>>().join("; ")
}

fn finish(w: &Wake, end: f64, pk: &Arc<Mutex<Packets>>, hour: &mut Hour) {
    let mut kinds: HashMap<String, u32> = HashMap::new();
    {
        let p = pk.lock().unwrap();
        for x in p.recent.iter().filter(|x| x.t >= w.t - 2.0 && x.t <= end) {
            *kinds.entry(x.kind.clone()).or_default() += 1;
        }
    }
    let why = reasons(w.r12);
    let modem = modem_delta(&w.modem_before, &modem_rx());
    for part in modem.split(", ").filter(|p| !p.is_empty()) {
        if let Some((n, k)) = part.split_once("x ") {
            *hour.md.entry(k.to_string()).or_default() += n.parse::<u32>().unwrap_or(0);
        }
    }
    let line = format!(
        "{} wake after {:.1} s: {} (r12 {:#x}, debug {:#x}); screen {}, {}, {}; sources: {}; modem: {}; packets: {}",
        hms(w.t), w.slept_ms as f64 / 1000.0, why, w.r12, w.debug,
        if w.screen_off { "off" } else { "on" },
        if w.plugged { "plugged" } else { "battery" },
        w.charge.map_or("charge ?".into(), |q| format!("{} mAh", q)),
        if w.sources.is_empty() { "none".into() } else { w.sources.clone() },
        if modem.is_empty() { "none".into() } else { modem },
        if kinds.is_empty() { "none".into() } else { top(&kinds, 8) },
    );
    append(w.t, &line);
    hour.wakes += 1;
    hour.slept_ms += w.slept_ms;
    *hour.by.entry(why).or_default() += 1;
    for (k, n) in kinds {
        *hour.pk.entry(k).or_default() += n;
    }
    hour.t1 = w.t;
    hour.q1 = w.charge;
    hour.plugged |= w.plugged;
}

fn summary_line(h: &Hour) -> String {
    let span = h.t1 - h.t0;
    let current = match (h.q0, h.q1, h.plugged) {
        (Some(a), Some(b), false) if span >= 600.0 => format!("{} mAh used, {:.1} mA", a - b, (a - b) as f64 * 3600.0 / span),
        (_, _, true) => "cable in during the hour".into(),
        _ => "too short for a current".into(),
    };
    format!(
        "{} hour {}-{}: {} wakes ({}); asleep {:.0} of {:.0} s; {}; modem: {}; packets: {}",
        hms(h.t1), hms(h.t0), hms(h.t1), h.wakes, top(&h.by, 6),
        h.slept_ms as f64 / 1000.0, span, current, top(&h.md, 8), top(&h.pk, 8),
    )
}

fn service() {
    let pk = Arc::new(Mutex::new(Packets::default()));
    {
        let pk = pk.clone();
        thread::spawn(move || capture(pk));
    }
    let mut kmsg = match File::open("/dev/kmsg") {
        Ok(f) => f,
        Err(e) => {
            eprintln!("titan-wakelog: /dev/kmsg: {}", e);
            std::process::exit(1);
        }
    };
    let _ = kmsg.seek(SeekFrom::End(0));
    let t = now();
    append(t, &format!("{} start", hms(t)));
    let mut counts = wakeup_counts();
    let mut hour = Hour::new(t, charge_mah(), plugged());
    let mut pending: Option<Wake> = None;
    let mut modem_at_sleep = modem_rx();
    let mut buf = vec![0u8; 8192];
    loop {
        // the pending wake ends at WINDOW, at the next suspend, or at the next wake
        let timeout = pending.as_ref().map_or(-1, |w| (((w.t + WINDOW) - now()).max(0.0) * 1000.0) as i32);
        let mut pfd = PollFd { fd: kmsg.as_raw_fd(), events: POLLIN, revents: 0 };
        let r = unsafe { poll(&mut pfd, 1, timeout) };
        if r == 0 {
            if let Some(w) = pending.take() {
                finish(&w, w.t + WINDOW, &pk, &mut hour);
            }
            continue;
        }
        let n = match kmsg.read(&mut buf) {
            Ok(n) => n,
            Err(_) => continue, // EPIPE: records overwritten before we read them
        };
        let rec = String::from_utf8_lossy(&buf[..n]);
        let msg = rec.splitn(2, ';').nth(1).unwrap_or("").trim_end();
        if msg.starts_with("PM: suspend entry") {
            if let Some(w) = pending.take() {
                finish(&w, now(), &pk, &mut hour);
            }
            modem_at_sleep = modem_rx();
        } else if let Some(i) = msg.find("mt6771-spm: suspend ") {
            let line = &msg[i..];
            let t = now();
            if let Some(w) = pending.take() {
                finish(&w, t - 1.0, &pk, &mut hour);
            }
            if (t / 3600.0) as i64 != hour.key {
                if hour.wakes > 0 {
                    append(t, &summary_line(&hour));
                }
                hour = Hour::new(hour.t1, hour.q1, plugged());
                hour.key = (t / 3600.0) as i64;
            }
            let c = wakeup_counts();
            let mut src: Vec<String> = c.iter()
                .filter_map(|(k, v)| {
                    let d = v.saturating_sub(*counts.get(k).unwrap_or(&0));
                    if d > 0 { Some(format!("{} +{}", k, d)) } else { None }
                })
                .collect();
            src.sort();
            counts = c;
            pending = Some(Wake {
                t,
                slept_ms: field(line, "slept ").and_then(|s| s.parse().ok()).unwrap_or(0),
                r12: hex(field(line, "r12 ")),
                debug: hex(field(line, "debug ")),
                sources: src.join(", "),
                screen_off: fs::metadata(SCREEN_OFF).is_ok(),
                plugged: plugged(),
                charge: charge_mah(),
                modem_before: std::mem::take(&mut modem_at_sleep),
            });
        }
    }
}

/// A day's log: wakes by reason and the packets seen at them.
fn summary(date: Option<&str>) {
    let d = date.map(String::from).unwrap_or_else(|| day(now()));
    let text = match fs::read_to_string(format!("{}/{}.log", DIR, d)) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{}/{}.log: {}", DIR, d, e);
            std::process::exit(1);
        }
    };
    let mut by: HashMap<String, u32> = HashMap::new();
    let mut quiet: HashMap<String, u32> = HashMap::new();
    let mut pk: HashMap<String, u32> = HashMap::new();
    let mut md: HashMap<String, u32> = HashMap::new();
    let (mut n, mut slept) = (0u32, 0f64);
    for l in text.lines().filter(|l| l.contains(" wake after ") && l.contains("screen off")) {
        n += 1;
        slept += field(l, "wake after ").and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
        let why = l.split(": ").nth(1).and_then(|s| s.split(" (").next()).unwrap_or("?").to_string();
        *by.entry(why.clone()).or_default() += 1;
        if let Some(m) = l.split("; modem: ").nth(1).and_then(|r| r.split("; packets: ").next()) {
            for p in m.split(", ").filter(|p| *p != "none") {
                if let Some((c, k)) = p.split_once("x ") {
                    *md.entry(k.to_string()).or_default() += c.parse::<u32>().unwrap_or(0);
                }
            }
        }
        let packets = l.rsplit("packets: ").next().unwrap_or("none");
        if packets == "none" {
            *quiet.entry(why).or_default() += 1;
        } else {
            for p in packets.split("; ") {
                if let Some((c, k)) = p.split_once("x ") {
                    *pk.entry(k.to_string()).or_default() += c.parse::<u32>().unwrap_or(0);
                }
            }
        }
    }
    println!("{}: {} wakes with the screen off, {:.0} s asleep before them", d, n, slept);
    println!("by reason: {}", top(&by, 12));
    println!("of those, with no packet: {}", top(&quiet, 12));
    println!("modem traffic at those wakes: {}", top(&md, 20));
    println!("packets at those wakes: {}", top(&pk, 20));
    for l in text.lines().filter(|l| l.contains(" hour ")) {
        println!("{}", l);
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(|s| s.as_str()) {
        None => service(),
        Some("summary") => summary(args.get(2).map(|s| s.as_str())),
        _ => {
            eprintln!("usage: titan-wakelog [summary [YYYY-MM-DD]]");
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modem_counters() {
        let mut a = HashMap::new();
        a.insert("at +ECSQ".to_string(), 3u64);
        let mut b = a.clone();
        b.insert("at +ECSQ".into(), 5);
        b.insert("ch RPC".into(), 1);
        assert_eq!(modem_delta(&a, &b), "2x at +ECSQ, 1x ch RPC");
        assert_eq!(channel(10), "AT");
    }

    #[test]
    fn names_r12() {
        assert_eq!(reasons(0x100), "CCIF0");
        assert_eq!(reasons(0x101), "CCIF0");
        assert_eq!(reasons(0x40), "EINT");
        assert_eq!(reasons(0x1), "PCM_TIMER");
        assert_eq!(reasons(0x120), "CONN2AP+CCIF0");
    }

    #[test]
    fn reads_spm_line() {
        let l = "mt6771-spm: suspend 0: wake src 0xe87d5ef, r12 0x100, wake sta 0x0, r13 0x86040800, slept 4377 ms, debug 0x1913ff, pc 0x0";
        assert_eq!(hex(field(l, "r12 ")), 0x100);
        assert_eq!(field(l, "slept ").and_then(|s| s.parse::<u64>().ok()), Some(4377));
        assert_eq!(hex(field(l, "debug ")), 0x1913ff);
    }

    #[test]
    fn classifies_without_addresses() {
        // IPv6 UDP 4500 -> 40000, addresses filled with 0xaa
        let mut p = vec![0x60, 0, 0, 0, 0, 16, 17, 64];
        p.extend([0xaa; 32]);
        p.extend([0x11, 0x94, 0x9c, 0x40, 0, 16, 0, 0]);
        assert_eq!(classify(&p).0, "ip6 udp 4500>*");
        // IPv6 ICMPv6 router advertisement
        let mut ra = vec![0x60, 0, 0, 0, 0, 8, 58, 255];
        ra.extend([0xaa; 32]);
        ra.extend([134, 0, 0, 0]);
        assert_eq!(classify(&ra).0, "icmp6 router-advert");
        // IPv4 TCP 443 -> 51000
        let mut v4 = vec![0x45, 0, 0, 40, 0, 0, 0, 0, 64, 6, 0, 0];
        v4.extend([0xaa; 8]);
        v4.extend([0x01, 0xbb, 0xc7, 0x38]);
        assert_eq!(classify(&v4).0, "ip4 tcp 443>*");
        // ESP (IMS over IPsec)
        let mut esp = vec![0x60, 0, 0, 0, 0, 8, 50, 64];
        esp.extend([0xaa; 32]);
        esp.extend([0; 8]);
        assert_eq!(classify(&esp).0, "ip6 esp");
    }
}
