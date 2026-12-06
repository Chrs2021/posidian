//! Multicast DNS on awdl0 (RFC 6762, DNS-SD RFC 6763), IPv6 only, as OpenDrop's zeroconf did:
//! browsing `_airdrop._tcp.local.` for receivers (PTR, then the instance's SRV, TXT and the
//! host's AAAA), and, receiving, answering for our own instance and announcing it.

use std::{
    collections::HashMap,
    io,
    net::{Ipv6Addr, SocketAddrV6, UdpSocket},
    os::fd::FromRawFd,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

pub const SERVICE: &str = "_airdrop._tcp.local";
const GROUP: Ipv6Addr = Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 0xfb);
const PORT: u16 = 5353;
const PTR: u16 = 12;
const TXT: u16 = 16;
const AAAA: u16 = 28;
const SRV: u16 = 33;
const ANY: u16 = 255;
const TTL: u32 = 120;

// ---- the wire format ----

fn put_name(out: &mut Vec<u8>, name: &str) {
    for label in name.trim_end_matches('.').split('.').filter(|l| !l.is_empty()) {
        let b = label.as_bytes();
        out.push(b.len().min(63) as u8);
        out.extend_from_slice(&b[..b.len().min(63)]);
    }
    out.push(0);
}

/// a name at `pos` (compression pointers followed); the name and the position after it
fn get_name(msg: &[u8], mut pos: usize) -> Option<(String, usize)> {
    let mut labels = Vec::new();
    let mut end = None;
    for _ in 0..64 {
        let len = *msg.get(pos)? as usize;
        if len == 0 {
            return Some((labels.join("."), end.unwrap_or(pos + 1)));
        }
        if len & 0xc0 == 0xc0 {
            let p = ((len & 0x3f) << 8) | *msg.get(pos + 1)? as usize;
            end.get_or_insert(pos + 2);
            pos = p;
            continue;
        }
        labels.push(String::from_utf8_lossy(msg.get(pos + 1..pos + 1 + len)?).to_string());
        pos += 1 + len;
    }
    None
}

/// a resource record as read
#[derive(Debug, Clone, PartialEq)]
pub enum Rr {
    Ptr { name: String, target: String },
    Srv { name: String, port: u16, target: String },
    Txt { name: String, items: Vec<String> },
    Aaaa { name: String, addr: Ipv6Addr },
}

/// a message's questions (name, type, unicast wanted) and records (all sections)
pub fn parse(msg: &[u8]) -> Option<(bool, Vec<(String, u16, bool)>, Vec<Rr>)> {
    if msg.len() < 12 {
        return None;
    }
    let response = msg[2] & 0x80 != 0;
    let qd = u16::from_be_bytes([msg[4], msg[5]]) as usize;
    let rrs = (u16::from_be_bytes([msg[6], msg[7]]) + u16::from_be_bytes([msg[8], msg[9]]) + u16::from_be_bytes([msg[10], msg[11]])) as usize;
    let mut pos = 12;
    let mut qs = Vec::new();
    for _ in 0..qd {
        let (name, p) = get_name(msg, pos)?;
        let ty = u16::from_be_bytes([*msg.get(p)?, *msg.get(p + 1)?]);
        let class = u16::from_be_bytes([*msg.get(p + 2)?, *msg.get(p + 3)?]);
        qs.push((name.to_lowercase(), ty, class & 0x8000 != 0));
        pos = p + 4;
    }
    let mut out = Vec::new();
    for _ in 0..rrs {
        let (name, p) = get_name(msg, pos)?;
        let ty = u16::from_be_bytes([*msg.get(p)?, *msg.get(p + 1)?]);
        let len = u16::from_be_bytes([*msg.get(p + 8)?, *msg.get(p + 9)?]) as usize;
        let d = p + 10;
        let data = msg.get(d..d + len)?;
        match ty {
            PTR => out.push(Rr::Ptr { name, target: get_name(msg, d)?.0 }),
            SRV if len >= 7 => {
                out.push(Rr::Srv { name, port: u16::from_be_bytes([data[4], data[5]]), target: get_name(msg, d + 6)?.0 })
            }
            TXT => {
                let mut items = Vec::new();
                let mut i = 0;
                while i < data.len() {
                    let l = data[i] as usize;
                    items.push(String::from_utf8_lossy(data.get(i + 1..i + 1 + l).unwrap_or(&[])).to_string());
                    i += 1 + l;
                }
                out.push(Rr::Txt { name, items });
            }
            AAAA if len == 16 => {
                let b: [u8; 16] = data.try_into().ok()?;
                out.push(Rr::Aaaa { name, addr: Ipv6Addr::from(b) });
            }
            _ => {}
        }
        pos = d + len;
    }
    Some((response, qs, out))
}

pub fn query(questions: &[(&str, u16)]) -> Vec<u8> {
    let mut m = vec![0, 0, 0, 0];
    m.extend_from_slice(&(questions.len() as u16).to_be_bytes());
    m.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
    for (name, ty) in questions {
        put_name(&mut m, name);
        m.extend_from_slice(&ty.to_be_bytes());
        m.extend_from_slice(&1u16.to_be_bytes());
    }
    m
}

fn put_rr(m: &mut Vec<u8>, name: &str, ty: u16, flush: bool, ttl: u32, data: &[u8]) {
    put_name(m, name);
    m.extend_from_slice(&ty.to_be_bytes());
    m.extend_from_slice(&(if flush { 0x8001u16 } else { 1 }).to_be_bytes());
    m.extend_from_slice(&ttl.to_be_bytes());
    m.extend_from_slice(&(data.len() as u16).to_be_bytes());
    m.extend_from_slice(data);
}

/// our instance, as a receiver announces it
#[derive(Clone)]
pub struct Instance {
    /// the 12 hex digits: `ID._airdrop._tcp.local`
    pub id: String,
    pub host: String,
    pub port: u16,
    pub addr: Ipv6Addr,
    pub txt: Vec<String>,
}

impl Instance {
    fn name(&self) -> String {
        format!("{}.{SERVICE}", self.id)
    }

    fn host_name(&self) -> String {
        format!("{}.local", self.host)
    }

    /// the response: the PTR as the answer, SRV, TXT and AAAA with it (`ttl` 0: goodbye)
    pub fn response(&self, ttl: u32) -> Vec<u8> {
        let mut m = vec![0, 0, 0x84, 0, 0, 0, 0, 4, 0, 0, 0, 0];
        let mut d = Vec::new();
        put_name(&mut d, &self.name());
        put_rr(&mut m, SERVICE, PTR, false, ttl, &d);
        let mut d = vec![0, 0, 0, 0];
        d.extend_from_slice(&self.port.to_be_bytes());
        put_name(&mut d, &self.host_name());
        put_rr(&mut m, &self.name(), SRV, true, ttl, &d);
        let mut d = Vec::new();
        for t in &self.txt {
            d.push(t.len() as u8);
            d.extend_from_slice(t.as_bytes());
        }
        put_rr(&mut m, &self.name(), TXT, true, ttl, &d);
        put_rr(&mut m, &self.host_name(), AAAA, true, ttl, &self.addr.octets());
        m
    }

    /// whether a question is ours
    fn asked(&self, name: &str, ty: u16) -> bool {
        let n = name.trim_end_matches('.');
        (n == SERVICE && matches!(ty, PTR | ANY))
            || (n == self.name().to_lowercase() && matches!(ty, SRV | TXT | ANY))
            || (n == self.host_name().to_lowercase() && matches!(ty, AAAA | ANY))
    }
}

// ---- the socket ----

fn setsockopt<T>(fd: i32, level: i32, opt: i32, v: &T) -> io::Result<()> {
    let r = unsafe { libc::setsockopt(fd, level, opt, v as *const T as *const libc::c_void, size_of::<T>() as u32) };
    if r < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// port 5353 on `ifindex`, shared with any other responder, in the group, not hearing itself
pub fn socket(ifindex: u32) -> io::Result<UdpSocket> {
    let fd = unsafe { libc::socket(libc::AF_INET6, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let s = unsafe { UdpSocket::from_raw_fd(fd) };
    let one: i32 = 1;
    setsockopt(fd, libc::SOL_SOCKET, libc::SO_REUSEADDR, &one)?;
    setsockopt(fd, libc::SOL_SOCKET, libc::SO_REUSEPORT, &one)?;
    setsockopt(fd, libc::IPPROTO_IPV6, libc::IPV6_V6ONLY, &one)?;
    let mut sa: libc::sockaddr_in6 = unsafe { std::mem::zeroed() };
    sa.sin6_family = libc::AF_INET6 as u16;
    sa.sin6_port = PORT.to_be();
    let r = unsafe { libc::bind(fd, &sa as *const _ as *const libc::sockaddr, size_of::<libc::sockaddr_in6>() as u32) };
    if r < 0 {
        return Err(io::Error::last_os_error());
    }
    s.join_multicast_v6(&GROUP, ifindex)?;
    s.set_multicast_loop_v6(false)?;
    setsockopt(fd, libc::IPPROTO_IPV6, libc::IPV6_MULTICAST_IF, &(ifindex as i32))?;
    setsockopt(fd, libc::IPPROTO_IPV6, libc::IPV6_MULTICAST_HOPS, &255i32)?;
    s.set_read_timeout(Some(Duration::from_millis(250)))?;
    Ok(s)
}

fn group(ifindex: u32) -> SocketAddrV6 {
    SocketAddrV6::new(GROUP, PORT, 0, ifindex)
}

/// a receiver found: its id (the instance's first label), address, port and TXT flags
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub id: String,
    pub addr: Ipv6Addr,
    pub port: u16,
    pub flags: Option<u32>,
}

/// browse until `stop`: each receiver once, when its address and port are known
pub fn browse(ifindex: u32, stop: Arc<AtomicBool>, mut found: impl FnMut(Found)) -> io::Result<()> {
    let s = socket(ifindex)?;
    let mut ptrs: Vec<String> = Vec::new();
    let mut srv: HashMap<String, (u16, String)> = HashMap::new();
    let mut txt: HashMap<String, Option<u32>> = HashMap::new();
    let mut aaaa: HashMap<String, Ipv6Addr> = HashMap::new();
    let mut told: Vec<String> = Vec::new();
    let mut next = Instant::now();
    let mut gap = Duration::from_secs(1);
    let mut buf = [0u8; 9000];
    while !stop.load(Ordering::SeqCst) {
        if Instant::now() >= next {
            // the browse, and what's still missing of those seen
            let mut qs: Vec<(String, u16)> = vec![(SERVICE.into(), PTR)];
            for p in &ptrs {
                if told.contains(p) {
                    continue;
                }
                match srv.get(p) {
                    None => qs.push((p.clone(), SRV)),
                    Some((_, host)) if !aaaa.contains_key(host) => qs.push((host.clone(), AAAA)),
                    _ => {}
                }
            }
            let q: Vec<(&str, u16)> = qs.iter().map(|(n, t)| (n.as_str(), *t)).collect();
            let _ = s.send_to(&query(&q), group(ifindex));
            next = Instant::now() + gap;
            gap = (gap * 2).min(Duration::from_secs(8));
        }
        let n = match s.recv_from(&mut buf) {
            Ok((n, _)) => n,
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => continue,
            Err(e) => return Err(e),
        };
        let Some((true, _, rrs)) = parse(&buf[..n]) else { continue };
        super::debug(&format!(
            "mDNS response: {} records ({} PTR, {} SRV, {} AAAA)",
            rrs.len(),
            rrs.iter().filter(|r| matches!(r, Rr::Ptr { .. })).count(),
            rrs.iter().filter(|r| matches!(r, Rr::Srv { .. })).count(),
            rrs.iter().filter(|r| matches!(r, Rr::Aaaa { .. })).count()
        ));
        for rr in rrs {
            match rr {
                Rr::Ptr { name, target } if name.eq_ignore_ascii_case(SERVICE) => {
                    if !ptrs.iter().any(|p| p.eq_ignore_ascii_case(&target)) {
                        ptrs.push(target);
                        next = Instant::now(); // ask for its records now
                    }
                }
                Rr::Srv { name, port, target } => {
                    srv.insert(name.to_lowercase(), (port, target.to_lowercase()));
                }
                Rr::Txt { name, items } => {
                    let flags = items.iter().find_map(|i| i.strip_prefix("flags=")).and_then(|f| f.parse().ok());
                    txt.insert(name.to_lowercase(), flags);
                }
                Rr::Aaaa { name, addr } => {
                    aaaa.insert(name.to_lowercase(), addr);
                }
                _ => {}
            }
        }
        for p in &ptrs {
            let key = p.to_lowercase();
            if told.contains(&key) {
                continue;
            }
            let Some((port, host)) = srv.get(&key) else { continue };
            let Some(addr) = aaaa.get(host) else { continue };
            told.push(key.clone());
            let id = p.split('.').next().unwrap_or("").to_string();
            found(Found { id, addr: *addr, port: *port, flags: txt.get(&key).copied().flatten() });
        }
    }
    Ok(())
}

/// answer for `me` until `stop` (announced at the start, a goodbye at the end)
pub fn respond(ifindex: u32, me: Instance, stop: Arc<AtomicBool>) -> io::Result<()> {
    let s = socket(ifindex)?;
    let to = group(ifindex);
    let announce = me.response(TTL);
    let mut announcements = 0;
    let mut next = Instant::now();
    let mut buf = [0u8; 9000];
    while !stop.load(Ordering::SeqCst) {
        if announcements < 3 && Instant::now() >= next {
            let _ = s.send_to(&announce, to);
            announcements += 1;
            next = Instant::now() + Duration::from_secs(1 << announcements);
        }
        let (n, from) = match s.recv_from(&mut buf) {
            Ok(x) => x,
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => continue,
            Err(e) => return Err(e),
        };
        let Some((false, qs, _)) = parse(&buf[..n]) else { continue };
        let mine: Vec<&(String, u16, bool)> = qs.iter().filter(|(name, ty, _)| me.asked(name, *ty)).collect();
        if mine.is_empty() {
            continue;
        }
        let _ = s.send_to(&announce, to);
        if mine.iter().any(|q| q.2) {
            // asked for a unicast answer as well
            let _ = s.send_to(&announce, from);
        }
    }
    let _ = s.send_to(&me.response(0), to);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn response_reads_back() {
        let me = Instance {
            id: "0123456789ab".into(),
            host: "titanpocket".into(),
            port: 8771,
            addr: "fe80::1:2:3:4".parse().unwrap(),
            txt: vec!["flags=136".into()],
        };
        let (resp, qs, rrs) = parse(&me.response(TTL)).unwrap();
        assert!(resp && qs.is_empty());
        assert_eq!(rrs[0], Rr::Ptr { name: SERVICE.into(), target: format!("0123456789ab.{SERVICE}") });
        assert_eq!(rrs[1], Rr::Srv { name: format!("0123456789ab.{SERVICE}"), port: 8771, target: "titanpocket.local".into() });
        assert_eq!(rrs[2], Rr::Txt { name: format!("0123456789ab.{SERVICE}"), items: vec!["flags=136".into()] });
        assert_eq!(rrs[3], Rr::Aaaa { name: "titanpocket.local".into(), addr: me.addr });
        // a query for the service is ours; others aren't
        let (r, qs, _) = parse(&query(&[(SERVICE, PTR)])).unwrap();
        assert!(!r);
        assert!(me.asked(&qs[0].0, qs[0].1));
        assert!(!me.asked("_other._tcp.local", PTR));
        assert!(me.asked("titanpocket.local", AAAA));
    }

    #[test]
    fn compressed_names() {
        // a name, then a pointer to it (as iOS compresses its responses)
        let mut m = vec![0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 0];
        let svc_at = m.len();
        put_name(&mut m, SERVICE);
        m.extend_from_slice(&PTR.to_be_bytes());
        m.extend_from_slice(&1u16.to_be_bytes());
        m.extend_from_slice(&TTL.to_be_bytes());
        let d = [vec![4], b"abcd".to_vec(), vec![0xc0, svc_at as u8]].concat();
        m.extend_from_slice(&(d.len() as u16).to_be_bytes());
        m.extend_from_slice(&d);
        let (_, _, rrs) = parse(&m).unwrap();
        assert_eq!(rrs, vec![Rr::Ptr { name: SERVICE.into(), target: format!("abcd.{SERVICE}") }]);
    }
}
