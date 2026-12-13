//! MMS (OMA MMS 1.2/1.3): the notification that comes as a WAP push SMS, the message fetched
//! from the carrier's MMS server (MMSC) over HTTP on the cellular data connection, the
//! acknowledgement, and sending. The PDUs are the binary WSP encoding (OMA-WAP-MMS-ENC,
//! WAP-230-WSP). Message text, numbers and addresses are never logged: only types, sizes and
//! states.
//!
//! The MMSC comes from /etc/titan-ims/mms.conf (`mmsc=`, `proxy=`) when it exists, else from
//! mobile-broadband-provider-info for the SIM's MCC/MNC. Fetching and posting go through curl
//! bound to the cellular data interface that has a default route (the MMSC is only reachable
//! from the carrier's network); with none, titan-net is asked to bring data up (`need_data`).
use crate::util::{log, run_t};
use std::path::{Path, PathBuf};

pub const DIR: &str = "/var/lib/titan-ims/mms";
const CONF: &str = "/etc/titan-ims/mms.conf";
const PROVIDERS: &str = "/usr/share/mobile-broadband-provider-info/serviceproviders.xml";
const MMS_TYPE: &str = "application/vnd.wap.mms-message";
const USER_AGENT: &str = "Titan-Pocket-Linux/1.0";

// X-Mms-Message-Type values
pub const SEND_REQ: u8 = 0x80;
pub const SEND_CONF: u8 = 0x81;
pub const NOTIFICATION_IND: u8 = 0x82;
pub const NOTIFYRESP_IND: u8 = 0x83;
pub const RETRIEVE_CONF: u8 = 0x84;

/// WSP's well-known content types (WAP-230-WSP table 40), the ones MMS uses
fn wk_type(code: u8) -> &'static str {
    match code {
        0x00 => "*/*",
        0x01 => "text/*",
        0x02 => "text/html",
        0x03 => "text/plain",
        0x06 => "text/x-vcalendar",
        0x07 => "text/x-vcard",
        0x0C => "multipart/mixed",
        0x0F => "multipart/alternative",
        0x1C => "image/*",
        0x1D => "image/gif",
        0x1E => "image/jpeg",
        0x1F => "image/tiff",
        0x20 => "image/png",
        0x21 => "image/vnd.wap.wbmp",
        0x23 => "application/vnd.wap.multipart.mixed",
        0x26 => "application/vnd.wap.multipart.alternative",
        0x27 => "application/xml",
        0x28 => "text/xml",
        0x33 => "application/vnd.wap.multipart.related",
        0x3E => MMS_TYPE,
        _ => "application/octet-stream",
    }
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Part {
    pub ctype: String,
    pub name: Option<String>,
    pub data: Vec<u8>,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Pdu {
    pub msg_type: u8,
    pub transaction_id: Option<String>,
    pub from: Option<String>,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub subject: Option<String>,
    pub content_location: Option<String>,
    pub message_size: Option<u64>,
    pub response_status: Option<u8>,
    pub ctype: Option<String>,
    pub parts: Vec<Part>,
}

/// A reader over WSP-encoded bytes
struct R<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> R<'a> {
    fn peek(&self) -> Option<u8> {
        self.b.get(self.i).copied()
    }
    fn byte(&mut self) -> Option<u8> {
        let v = self.peek()?;
        self.i += 1;
        Some(v)
    }
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let s = self.b.get(self.i..self.i.checked_add(n)?)?;
        self.i += n;
        Some(s)
    }
    fn uintvar(&mut self) -> Option<u64> {
        let mut v = 0u64;
        for _ in 0..5 {
            let b = self.byte()?;
            v = v << 7 | (b & 0x7f) as u64;
            if b & 0x80 == 0 {
                return Some(v);
            }
        }
        None
    }
    /// a text-string: up to NUL, a leading quote (0x7F, or 0x22 for a quoted string) dropped
    fn text(&mut self) -> Option<String> {
        if matches!(self.peek(), Some(0x7f) | Some(0x22)) {
            self.i += 1;
        }
        let end = self.b[self.i..].iter().position(|&c| c == 0)?;
        let s = String::from_utf8_lossy(&self.b[self.i..self.i + end]).into_owned();
        self.i += end + 1;
        Some(s)
    }
    /// value-length: 0..30 itself, or 31 then a uintvar
    fn value_length(&mut self) -> Option<usize> {
        match self.byte()? {
            n @ 0..=30 => Some(n as usize),
            31 => self.uintvar().map(|v| v as usize),
            _ => None,
        }
    }
    fn is_length(&self) -> bool {
        matches!(self.peek(), Some(0..=31))
    }
    /// a long-integer (length then big-endian bytes) or a short one
    fn integer(&mut self) -> Option<u64> {
        let b = self.peek()?;
        if b >= 0x80 {
            self.i += 1;
            return Some((b & 0x7f) as u64);
        }
        let n = self.byte()? as usize;
        Some(self.take(n)?.iter().fold(0u64, |a, &x| a << 8 | x as u64))
    }
    /// an encoded-string-value: text, or a length, a charset and text (UTF-8 assumed)
    fn encoded_string(&mut self) -> Option<String> {
        if self.is_length() {
            let n = self.value_length()?;
            let end = self.i + n;
            let _charset = self.integer();
            let s = self.text();
            self.i = end;
            s
        } else {
            self.text()
        }
    }
    /// skip any header value
    fn skip_value(&mut self) -> Option<()> {
        match self.peek()? {
            0..=31 => {
                let n = self.value_length()?;
                self.take(n)?;
            }
            0x80..=0xff => self.i += 1,
            _ => {
                self.text()?;
            }
        }
        Some(())
    }
    /// a Content-Type value: (type, its parameters as (code-or-name, value) text pairs)
    fn content_type(&mut self) -> Option<(String, Vec<(String, String)>)> {
        let b = self.peek()?;
        if b >= 0x80 {
            self.i += 1;
            return Some((wk_type(b & 0x7f).into(), vec![]));
        }
        if b >= 0x20 {
            return Some((self.text()?, vec![]));
        }
        let n = self.value_length()?;
        let end = self.i + n;
        let t = match self.peek()? {
            c if c >= 0x80 => {
                self.i += 1;
                wk_type(c & 0x7f).to_string()
            }
            _ => self.text()?,
        };
        let mut params = vec![];
        while self.i < end {
            let key = match self.peek()? {
                c if c >= 0x80 => {
                    self.i += 1;
                    match c & 0x7f {
                        0x01 => "charset",
                        0x05 | 0x17 => "name",
                        0x06 | 0x18 => "filename",
                        0x09 | 0x19 => "type",
                        0x0A | 0x1A => "start",
                        _ => "?",
                    }
                    .to_string()
                }
                _ => self.text()?,
            };
            let val = match self.peek()? {
                c if c >= 0x80 => {
                    self.i += 1;
                    (c & 0x7f).to_string()
                }
                0..=31 => {
                    let v = self.integer()?;
                    v.to_string()
                }
                _ => self.text()?,
            };
            params.push((key, val));
        }
        self.i = end;
        Some((t, params))
    }
}

/// An address from a From/To value: "+15551234567/TYPE=PLMN" -> "+15551234567"
fn address(s: &str) -> String {
    s.split("/TYPE=").next().unwrap_or(s).to_string()
}

/// A WAP push (WSP Push PDU): its content type and body, if it carries an MMS PDU
pub fn wsp_push(data: &[u8]) -> Option<Vec<u8>> {
    let mut r = R { b: data, i: 0 };
    let _tid = r.byte()?;
    let ty = r.byte()?;
    if ty != 0x06 && ty != 0x07 {
        return None;
    }
    let hl = r.uintvar()? as usize;
    let hstart = r.i;
    let (ct, _) = r.content_type()?;
    r.i = hstart + hl;
    (ct == MMS_TYPE).then(|| data[r.i.min(data.len())..].to_vec())
}

/// An MMS PDU: its headers, then (for a message) its multipart body
pub fn parse(pdu: &[u8]) -> Option<Pdu> {
    let mut r = R { b: pdu, i: 0 };
    let mut p = Pdu::default();
    while let Some(field) = r.byte() {
        match field {
            0x8C => p.msg_type = r.byte()?,
            0x98 => p.transaction_id = r.text(),
            0x83 => p.content_location = r.text(),
            0x8E => p.message_size = r.integer(),
            0x92 => p.response_status = r.byte(),
            0x96 => p.subject = r.encoded_string(),
            0x97 => p.to.push(address(&r.encoded_string()?)),
            0x82 => p.cc.push(address(&r.encoded_string()?)),
            0x89 => {
                let n = r.value_length()?;
                let end = r.i + n;
                if r.byte()? == 0x80 {
                    p.from = r.encoded_string().map(|s| address(&s));
                }
                r.i = end;
            }
            0x84 => {
                let (t, _) = r.content_type()?;
                p.ctype = Some(t.clone());
                if t.contains("multipart") {
                    p.parts = multipart(&pdu[r.i..])?;
                }
                return Some(p); // Content-Type is the last header: the body follows
            }
            f if f >= 0x80 => r.skip_value()?,
            _ => return None,
        }
    }
    Some(p)
}

/// A WSP multipart body: a count, then each part's headers and data
fn multipart(b: &[u8]) -> Option<Vec<Part>> {
    let mut r = R { b, i: 0 };
    let n = r.uintvar()?;
    let mut parts = vec![];
    for _ in 0..n {
        let hl = r.uintvar()? as usize;
        let dl = r.uintvar()? as usize;
        let hstart = r.i;
        let (ctype, params) = r.content_type()?;
        let mut name = params.iter().find(|(k, _)| k == "name" || k == "filename").map(|(_, v)| v.clone());
        // the part's other headers: Content-Location (0x8E) names it
        while r.i < hstart + hl {
            let h = r.byte()?;
            if h == 0x8E {
                let v = r.text();
                name = name.or(v);
            } else if h >= 0x80 {
                r.skip_value()?;
            } else {
                // a header named in text
                r.i -= 1;
                r.text()?;
                r.skip_value()?;
            }
        }
        r.i = hstart + hl;
        let data = r.take(dl)?.to_vec();
        parts.push(Part { ctype, name, data });
    }
    Some(parts)
}

fn put_text(o: &mut Vec<u8>, s: &str) {
    if s.as_bytes().first().is_some_and(|&c| c >= 0x80) {
        o.push(0x7f);
    }
    o.extend_from_slice(s.as_bytes());
    o.push(0);
}

fn put_uintvar(o: &mut Vec<u8>, mut v: u64) {
    let mut bytes = vec![(v & 0x7f) as u8];
    v >>= 7;
    while v > 0 {
        bytes.push((v & 0x7f) as u8 | 0x80);
        v >>= 7;
    }
    bytes.reverse();
    o.extend(bytes);
}

fn put_length(o: &mut Vec<u8>, n: usize) {
    if n <= 30 {
        o.push(n as u8);
    } else {
        o.push(31);
        put_uintvar(o, n as u64);
    }
}

/// m-notifyresp-ind: the message was retrieved (status 0x81), so the MMSC stops notifying
pub fn notifyresp(transaction_id: &str) -> Vec<u8> {
    let mut o = vec![0x8C, NOTIFYRESP_IND, 0x98];
    put_text(&mut o, transaction_id);
    o.extend([0x8D, 0x92, 0x95, 0x81]);
    o
}

/// m-send-req: text and files to one or more numbers (multipart/mixed, the text UTF-8)
pub fn send_req(transaction_id: &str, to: &[String], text: &str, files: &[(String, String, Vec<u8>)]) -> Vec<u8> {
    let mut o = vec![0x8C, SEND_REQ, 0x98];
    put_text(&mut o, transaction_id);
    o.extend([0x8D, 0x92]);
    o.extend([0x89, 0x01, 0x81]); // From: insert-address-token (the MMSC fills it in)
    for t in to {
        o.push(0x97);
        put_text(&mut o, &format!("{t}/TYPE=PLMN"));
    }
    o.extend([0x84, 0xA3]); // Content-Type: application/vnd.wap.multipart.mixed
    let mut parts: Vec<(Vec<u8>, &[u8])> = vec![];
    if !text.is_empty() {
        // text/plain; charset=utf-8, Content-Location "text.txt"
        let mut h = vec![];
        put_length(&mut h, 3);
        h.extend([0x83, 0x81, 0xEA]);
        h.push(0x8E);
        put_text(&mut h, "text.txt");
        parts.push((h, text.as_bytes()));
    }
    for (name, ctype, data) in files {
        let mut h = vec![];
        let mut ct = vec![];
        put_text(&mut ct, ctype);
        ct.push(0x85); // name=
        put_text(&mut ct, name);
        put_length(&mut h, ct.len());
        h.extend(ct);
        h.push(0x8E);
        put_text(&mut h, name);
        parts.push((h, data));
    }
    put_uintvar(&mut o, parts.len() as u64);
    for (h, d) in parts {
        put_uintvar(&mut o, h.len() as u64);
        put_uintvar(&mut o, d.len() as u64);
        o.extend(h);
        o.extend_from_slice(d);
    }
    o
}

/// The MMSC (and a proxy, host:port) for this SIM: mms.conf, else the provider database
pub fn mmsc(mccmnc: &str) -> Option<(String, Option<String>)> {
    if let Ok(c) = std::fs::read_to_string(CONF) {
        let get = |k: &str| c.lines().find_map(|l| l.trim().strip_prefix(k).map(|v| v.trim().to_string())).filter(|v| !v.is_empty());
        if let Some(m) = get("mmsc=") {
            return Some((m, get("proxy=")));
        }
    }
    let xml = std::fs::read_to_string(PROVIDERS).ok()?;
    providers_mmsc(&xml, mccmnc)
}

/// The first APN with an <mmsc> under a provider whose network-id is the SIM's MCC/MNC
fn providers_mmsc(xml: &str, mccmnc: &str) -> Option<(String, Option<String>)> {
    if mccmnc.len() < 5 {
        return None;
    }
    let (mcc, mnc) = mccmnc.split_at(3);
    let mnc_n = mnc.parse::<u32>().ok();
    for prov in xml.split("<provider").skip(1) {
        let prov = prov.split("</provider>").next().unwrap_or("");
        // MNCs compared as numbers: "260" and "26" are one network in some entries
        let ours = prov.split("<network-id").skip(1).any(|n| {
            let attr = |k: &str| n.split(&format!("{k}=\"")).nth(1).and_then(|v| v.split('"').next()).unwrap_or("");
            attr("mcc") == mcc && attr("mnc").parse::<u32>().ok() == mnc_n
        });
        if !ours {
            continue;
        }
        for apn in prov.split("<apn ").skip(1) {
            let apn = apn.split("</apn>").next().unwrap_or("");
            let tag = |t: &str| apn.split(&format!("<{t}>")).nth(1).and_then(|v| v.split(&format!("</{t}>")).next()).map(|v| v.trim().to_string());
            if let Some(m) = tag("mmsc") {
                let proxy = tag("mmsproxy").map(|p| if p.contains(':') { p } else { format!("{p}:80") });
                return Some((m, proxy));
            }
        }
    }
    None
}

/// The cellular interface with the default route (IPv6 first): the MMSC is reached through it
/// The interface to reach `url` (or the proxy, when there is one) by. The carrier's LTE is IPv6
/// only: a host with an IPv6 address is reached on LTE itself, one with only IPv4 through the
/// 464XLAT translator (`clat`, titan-net), whose IPv6 side titan-net keeps on LTE. (A carrier
/// MMSC with only an A record never answered on the LTE interface: curl timed out, 2026-11-20.)
///
/// The name is looked up in the carrier's own DNS on that interface: with Wi-Fi up the system
/// resolver asks Wi-Fi's DNS, which gave T-Mobile's MMSC only an A record, while T-Mobile's DNS
/// gives it an AAAA, and the download over LTE's IPv6 to that address worked (2026-11-20). The
/// answer goes to curl as `--resolve`. (titan-net routes the carrier's DNS servers over LTE.)
pub fn iface_for(url: &str, proxy: &Option<String>) -> (Option<String>, Option<String>) {
    let cell = cell_iface().filter(|c| c != "clat");
    let target = match proxy {
        Some(p) if p.contains(':') => p.clone(),
        Some(p) => format!("{p}:80"),
        None => match host_port(url) {
            Some(t) => t,
            None => return (cell, None),
        },
    };
    let (host, port) = target.rsplit_once(':').unwrap_or((&target, "80"));
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if host.parse::<std::net::IpAddr>().is_ok() {
        return (if host.contains(':') { cell } else { clat_or(cell) }, None);
    }
    if let Some(dev) = &cell {
        let (_, out) = run_t(&["resolvectl", "-i", dev, "query", "-t", "AAAA", "--legend=no", host], 10);
        if let Some(a) = parse_aaaa(&out) {
            return (cell.clone(), Some(format!("{host}:{port}:[{a}]")));
        }
    }
    use std::net::ToSocketAddrs;
    let v6 = target.to_socket_addrs().map(|mut a| a.any(|s| matches!(s, std::net::SocketAddr::V6(x) if x.ip().to_ipv4_mapped().is_none()))).unwrap_or(false);
    (if v6 { cell } else { clat_or(cell) }, None)
}

fn clat_or(cell: Option<String>) -> Option<String> {
    if Path::new("/sys/class/net/clat").exists() {
        Some("clat".into())
    } else {
        cell
    }
}

/// the first address of `resolvectl query -t AAAA`'s answer ("name IN AAAA addr -- link: x")
fn parse_aaaa(out: &str) -> Option<std::net::Ipv6Addr> {
    out.lines().find_map(|l| {
        let w: Vec<&str> = l.split_whitespace().collect();
        let i = w.windows(2).position(|p| p == ["IN", "AAAA"])?;
        w.get(i + 2)?.parse().ok()
    })
}

/// A download that failed: retried later over its placeholder message. The file holds the
/// message's address (a secret of sorts): root only.
#[derive(Debug, Clone, PartialEq)]
pub struct Pending {
    pub mid: i64,
    pub tries: u32,
    pub peer: String,
    pub tid: String,
    pub url: String,
}

pub const PENDING: &str = "/var/lib/titan-ims/mms/pending.tsv";
/// tries before a download is given up (one every RETRY_S)
pub const MAX_TRIES: u32 = 12;
pub const RETRY_S: f64 = 300.0;

pub fn parse_pending(text: &str) -> Vec<Pending> {
    text.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.splitn(5, '\t').collect();
            if f.len() != 5 {
                return None;
            }
            Some(Pending { mid: f[0].parse().ok()?, tries: f[1].parse().ok()?, peer: f[2].into(), tid: f[3].into(), url: f[4].into() })
        })
        .collect()
}

pub fn load_pending() -> Vec<Pending> {
    parse_pending(&std::fs::read_to_string(PENDING).unwrap_or_default())
}

pub fn save_pending(v: &[Pending]) {
    use std::os::unix::fs::OpenOptionsExt;
    let text: String = v.iter().map(|p| format!("{}\t{}\t{}\t{}\t{}\n", p.mid, p.tries, p.peer, p.tid, p.url)).collect();
    let tmp = format!("{PENDING}.new");
    let _ = std::fs::create_dir_all(DIR);
    if let Ok(mut f) = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp) {
        use std::io::Write;
        if f.write_all(text.as_bytes()).is_ok() {
            let _ = std::fs::rename(&tmp, PENDING);
        }
    }
}

/// "host:port" of an http(s) URL (port 80 or 443 when it names none; IPv6 literals in brackets)
fn host_port(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let auth = rest.split(['/', '?', '#']).next()?;
    let auth = auth.rsplit('@').next()?;
    let has_port = if auth.starts_with('[') { auth.contains("]:") } else { auth.contains(':') };
    if auth.is_empty() {
        return None;
    }
    Some(if has_port { auth.to_string() } else { format!("{auth}:{}", if scheme.eq_ignore_ascii_case("https") { 443 } else { 80 }) })
}

/// The cellular data interface with a default route (IPv6 first), or None. Not the IMS PDN's:
/// its route (metric 4096, src/modem.rs) goes to an APN that has no DNS and no way to the MMSC,
/// and it is the only cellular route while Wi-Fi is up and data has not been brought up.
pub fn cell_iface() -> Option<String> {
    ["-6", "-4"].iter().find_map(|fam| data_dev(&run_t(&["ip", fam, "route", "show", "default"], 5).1))
}

/// The first `ccmni` or `clat` device in `ip route show default`'s lines, skipping the IMS route
fn data_dev(routes: &str) -> Option<String> {
    routes.lines().filter(|l| !l.split_whitespace().collect::<Vec<_>>().windows(2).any(|w| w == ["metric", "4096"])).find_map(|l| {
        let mut w = l.split_whitespace();
        while let Some(x) = w.next() {
            if x == "dev" {
                return w.next().filter(|d| d.starts_with("ccmni") || *d == "clat").map(str::to_string);
            }
        }
        None
    })
}

/// titan-net brings data up when asked, Wi-Fi or not (docs/modem.md, "Network switches")
const DATA_WANTED: &str = "/run/titan-net/data-wanted";
const NET_STATE: &str = "/var/lib/titan-net/state.json";
const DATA_WAIT: u64 = 45;

/// A cellular data interface for the MMSC: the one up, else ask titan-net for one and wait.
/// titan-net keeps LTE data down while Wi-Fi has a route, and the MMSC is only reachable from
/// the carrier's network, so every MMS on Wi-Fi went out on the IMS PDN and failed (2026-12-11).
pub fn need_data() -> Result<String, String> {
    if let Some(d) = cell_iface() {
        return Ok(d);
    }
    let state = std::fs::read_to_string(NET_STATE).unwrap_or_default();
    if state.replace(' ', "").contains("\"cell\":false") {
        return Err("Cellular data is off (Phone Settings): MMS needs it".into());
    }
    let _ = std::fs::create_dir_all("/run/titan-net");
    // the request is the file's time: titan-net answers each one once
    std::fs::write(DATA_WANTED, b"mms\n").map_err(|e| format!("asking titan-net for data: {e}"))?;
    log("MMS: no cellular data: asked titan-net for it");
    let t0 = std::time::Instant::now();
    while t0.elapsed().as_secs() < DATA_WAIT {
        std::thread::sleep(std::time::Duration::from_secs(1));
        if let Some(d) = cell_iface() {
            log(&format!("MMS: cellular data up in {} s", t0.elapsed().as_secs()));
            return Ok(d);
        }
    }
    Err(format!("no cellular data after {DATA_WAIT} s"))
}

fn curl_base(route: &(Option<String>, Option<String>), proxy: &Option<String>) -> Vec<String> {
    let mut a: Vec<String> = ["curl", "-s", "-f", "--max-time", "120", "-A", USER_AGENT, "-H"].iter().map(|s| s.to_string()).collect();
    a.push(format!("Accept: {MMS_TYPE}, */*"));
    if let Some(i) = &route.0 {
        a.extend(["--interface".into(), i.clone()]);
    }
    if let Some(r) = &route.1 {
        a.extend(["--resolve".into(), r.clone()]);
    }
    if let Some(p) = proxy {
        a.extend(["--proxy".into(), format!("http://{p}")]);
    }
    a
}

/// GET a message from the MMSC (the notification's Content-Location)
pub fn fetch(url: &str, proxy: &Option<String>, out: &Path) -> Result<Vec<u8>, String> {
    need_data()?;
    let iface = iface_for(url, proxy);
    let mut a = curl_base(&iface, proxy);
    a.extend(["-o".into(), out.to_string_lossy().into_owned(), url.to_string()]);
    let args: Vec<&str> = a.iter().map(String::as_str).collect();
    let (code, _) = run_t(&args, 130);
    if code != 0 {
        return Err(format!("download failed (curl {code})"));
    }
    std::fs::read(out).map_err(|e| e.to_string())
}

/// POST a PDU to the MMSC; the answer's bytes
pub fn post(mmsc: &str, proxy: &Option<String>, pdu: &[u8], tmp: &Path) -> Result<Vec<u8>, String> {
    need_data()?;
    std::fs::write(tmp, pdu).map_err(|e| e.to_string())?;
    let answer = tmp.with_extension("answer");
    let iface = iface_for(mmsc, proxy);
    let mut a = curl_base(&iface, proxy);
    a.extend([
        "-H".into(),
        format!("Content-Type: {MMS_TYPE}"),
        "--data-binary".into(),
        format!("@{}", tmp.to_string_lossy()),
        "-o".into(),
        answer.to_string_lossy().into_owned(),
        mmsc.to_string(),
    ]);
    let args: Vec<&str> = a.iter().map(String::as_str).collect();
    let (code, _) = run_t(&args, 130);
    let _ = std::fs::remove_file(tmp);
    if code != 0 {
        return Err(format!("upload failed (curl {code})"));
    }
    let r = std::fs::read(&answer).map_err(|e| e.to_string());
    let _ = std::fs::remove_file(&answer);
    r
}

/// A file name extension for a part
fn ext(ctype: &str) -> &'static str {
    match ctype.split(';').next().unwrap_or("").trim() {
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/gif" => "gif",
        "text/x-vcard" | "text/vcard" => "vcf",
        "video/3gpp" => "3gp",
        "video/mp4" => "mp4",
        "audio/amr" => "amr",
        _ => "bin",
    }
}

/// A retrieved message's text (its text/plain parts) and its other parts saved under dir
/// (SMIL layouts left out): (text, [(path, type)])
pub fn save_parts(p: &Pdu, dir: &Path) -> (String, Vec<(PathBuf, String)>) {
    let mut text = vec![];
    let mut files = vec![];
    let _ = std::fs::create_dir_all(dir);
    for (i, part) in p.parts.iter().enumerate() {
        let t = part.ctype.to_ascii_lowercase();
        if t.starts_with("text/plain") {
            text.push(String::from_utf8_lossy(&part.data).into_owned());
        } else if t.contains("smil") {
            continue;
        } else {
            let path = dir.join(format!("{i}.{}", ext(&t)));
            if std::fs::write(&path, &part.data).is_ok() {
                files.push((path, part.ctype.clone()));
            }
        }
    }
    if let Some(s) = p.subject.as_ref().filter(|s| !s.is_empty() && text.is_empty()) {
        text.push(s.clone());
    }
    (text.join("\n"), files)
}

/// What the messages app shows for a message: its text, then one "[image: path]" (or
/// "[file: path]") line a part
pub fn body_text(text: &str, files: &[(PathBuf, String)]) -> String {
    let mut lines: Vec<String> = vec![];
    if !text.is_empty() {
        lines.push(text.to_string());
    }
    for (path, t) in files {
        let kind = if t.starts_with("image/") { "image" } else { "file" };
        lines.push(format!("[{kind}: {}]", path.display()));
    }
    if lines.is_empty() {
        lines.push("[MMS - empty]".into());
    }
    lines.join("\n")
}

pub fn log_pdu(what: &str, p: &Pdu) {
    log(&format!(
        "MMS: {what}: type {:#x}, {} parts, {} recipients{}",
        p.msg_type,
        p.parts.len(),
        p.to.len() + p.cc.len(),
        p.response_status.map(|s| format!(", status {s:#x}")).unwrap_or_default()
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_dev_skips_the_ims_route() {
        // the phone on Wi-Fi with only the IMS PDN up (2026-12-11), then with data up beside it
        let ims_only = "default via fe80::1 dev wlan0 proto ra metric 600 pref high\n\
                        unreachable default dev lo metric 4095 pref medium\n\
                        default dev ccmni0 metric 4096 pref medium\n";
        assert_eq!(data_dev(ims_only), None);
        let both = "default via fe80::1 dev wlan0 proto ra metric 600 pref high\n\
                    default dev ccmni1 metric 1024 pref medium\n\
                    unreachable default dev lo metric 4095 pref medium\n\
                    default dev ccmni0 metric 4096 pref medium\n";
        assert_eq!(data_dev(both).as_deref(), Some("ccmni1"));
        assert_eq!(data_dev("default dev clat metric 2048\n").as_deref(), Some("clat"));
        // metric 40960 is not the IMS route
        assert_eq!(data_dev("default dev ccmni2 metric 40960\n").as_deref(), Some("ccmni2"));
    }

    #[test]
    fn pending_and_aaaa() {
        let v = vec![Pending { mid: 37, tries: 2, peer: "+15550001111".into(), tid: "T1".into(), url: "http://mms.example.net/m?a=b\tc".into() }];
        let text: String = v.iter().map(|p| format!("{}\t{}\t{}\t{}\t{}\n", p.mid, p.tries, p.peer, p.tid, p.url)).collect();
        assert_eq!(parse_pending(&text), v);
        assert!(parse_pending("junk\n1\tx\tp\tt\tu\n").is_empty());
        let out = "mms.example.net IN AAAA 2001:db8::25                          -- link: ccmni1\n";
        assert_eq!(parse_aaaa(out), Some("2001:db8::25".parse().unwrap()));
        assert_eq!(parse_aaaa("mms.example.net: resolve call failed: No appropriate name servers"), None);
    }

    #[test]
    fn host_ports() {
        assert_eq!(host_port("http://mms.example.net/mms/wapenc?T=abc").as_deref(), Some("mms.example.net:80"));
        assert_eq!(host_port("https://a.example:8443/x").as_deref(), Some("a.example:8443"));
        assert_eq!(host_port("http://[2001:db8::1]/m").as_deref(), Some("[2001:db8::1]:80"));
        assert_eq!(host_port("http://[2001:db8::1]:81").as_deref(), Some("[2001:db8::1]:81"));
        assert_eq!(host_port("no scheme"), None);
    }

    /// A notification as carriers send it, inside a WAP push
    fn notification() -> Vec<u8> {
        let mut m = vec![0x8C, 0x82, 0x98];
        m.extend(b"T123\0");
        m.extend([0x8D, 0x92, 0x89, 0x0E, 0x80]);
        m.extend(b"+15550001111\0");
        m.extend([0x8A, 0x80, 0x8E, 0x02, 0x10, 0x00, 0x88, 0x05, 0x81, 0x03, 0x03, 0xF4, 0x80, 0x83]);
        m.extend(b"http://mmsc.example/mms?id=7\0");
        let mut push = vec![0x01, 0x06, 0x01, 0xBE];
        push.extend(m);
        push
    }

    #[test]
    fn reads_a_notification() {
        let pdu = wsp_push(&notification()).unwrap();
        let p = parse(&pdu).unwrap();
        assert_eq!(p.msg_type, NOTIFICATION_IND);
        assert_eq!(p.transaction_id.as_deref(), Some("T123"));
        assert_eq!(p.from.as_deref(), Some("+15550001111"));
        assert_eq!(p.message_size, Some(4096));
        assert_eq!(p.content_location.as_deref(), Some("http://mmsc.example/mms?id=7"));
    }

    #[test]
    fn send_req_reads_back() {
        let files = vec![("pic.jpg".to_string(), "image/jpeg".to_string(), vec![0xff, 0xd8, 0xff, 0xe0])];
        let pdu = send_req("X1", &["+15550002222".into(), "+15550003333".into()], "hello ☃", &files);
        let p = parse(&pdu).unwrap();
        assert_eq!(p.msg_type, SEND_REQ);
        assert_eq!(p.to, vec!["+15550002222", "+15550003333"]);
        assert_eq!(p.parts.len(), 2);
        assert_eq!(p.parts[0].ctype, "text/plain");
        assert_eq!(String::from_utf8_lossy(&p.parts[0].data), "hello ☃");
        assert_eq!(p.parts[1].ctype, "image/jpeg");
        assert_eq!(p.parts[1].name.as_deref(), Some("pic.jpg"));
        assert_eq!(p.parts[1].data, vec![0xff, 0xd8, 0xff, 0xe0]);
    }

    #[test]
    fn notifyresp_shape() {
        let p = parse(&notifyresp("T9")).unwrap();
        assert_eq!(p.msg_type, NOTIFYRESP_IND);
        assert_eq!(p.transaction_id.as_deref(), Some("T9"));
    }

    #[test]
    fn mmsc_from_providers() {
        let xml = r#"<serviceproviders><country code="us"><provider><name>Other</name><gsm><network-id mcc="310" mnc="410"/>
            <apn value="x"><mmsc>http://other/</mmsc></apn></gsm></provider>
            <provider><name>T</name><gsm><network-id mcc="310" mnc="260"/><apn value="fast.t-mobile.com"><usage type="internet"/></apn>
            <apn value="mms"><mmsc>http://mms.example/mms/wapenc</mmsc></apn></gsm></provider></country></serviceproviders>"#;
        assert_eq!(providers_mmsc(xml, "310260"), Some(("http://mms.example/mms/wapenc".into(), None)));
        assert_eq!(providers_mmsc(xml, "310999"), None);
    }

    #[test]
    fn body_lines() {
        let f = vec![(PathBuf::from("/x/1.jpg"), "image/jpeg".to_string())];
        assert_eq!(body_text("hi", &f), "hi\n[image: /x/1.jpg]");
    }
}
