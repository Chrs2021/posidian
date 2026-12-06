//! AWDL on the radio, as OWL's daemon ran it (its core.c, io.c, netutils.c), for titan-awdl:
//!
//!     titan-airdrop owl -i radiotap0 -c 149 -h awdl0 [-N] [-S intersect|static] [-R us] [-T us] [-G tu] [-f] [-v]
//!
//! (OWL's own options; -N, the monitor interface is set up already, is the only way here: the
//! driver's radiotap0, which titan-awdl brings up on the channel.) Frames come and go through a
//! packet socket on radiotap0, filtered in the kernel to AWDL's BSSID (address 3) as OWL's pcap
//! filter did; awdl0 is a TAP device with radiotap0's address, whose kernel-made link-local address
//! is what AirDrop uses, and each peer gets a permanent neighbour entry. One thread, a poll loop:
//! the radio, awdl0, and OWL's timers (channel per slot, PSF every 110 TU, MIF mid-EAW, the
//! unicast and multicast gates, the peer table every second).

use std::{
    collections::VecDeque,
    ffi::CString,
    fs,
    io::{self, Write},
    os::fd::RawFd,
    process::{Command, Stdio},
    sync::atomic::{AtomicU8, Ordering},
};

use super::{Addr, PEERS_CLEAN_US, PeerEvent, State, Strategy, chan_opclass, now_us, tu_to_us, wire};

/// 0 errors only, 1 info (OWL's default), 2 debug, 3 trace
static LEVEL: AtomicU8 = AtomicU8::new(1);

pub fn log_info(s: &str) {
    if LEVEL.load(Ordering::Relaxed) >= 1 {
        let _ = writeln!(io::stdout(), "owl: {s}");
    }
}

pub fn log_debug(s: &str) {
    if LEVEL.load(Ordering::Relaxed) >= 2 {
        let _ = writeln!(io::stdout(), "owl: {s}");
    }
}

fn fail(s: &str) -> ! {
    eprintln!("owl: {s}");
    std::process::exit(1);
}

// ---- the radio: a packet socket on the monitor interface ----

fn ifindex(name: &str) -> Option<u32> {
    let c = CString::new(name).ok()?;
    let i = unsafe { libc::if_nametoindex(c.as_ptr()) };
    (i != 0).then_some(i)
}

fn mac_of(name: &str) -> Option<Addr> {
    let t = fs::read_to_string(format!("/sys/class/net/{name}/address")).ok()?;
    let b: Vec<u8> = t.trim().split(':').filter_map(|h| u8::from_str_radix(h, 16).ok()).collect();
    b.try_into().ok()
}

/// frames whose address 3 is AWDL's BSSID (00:25:00:ff:94:73), after radiotap's own length: OWL's
/// "wlan addr3" pcap filter, compiled by hand
fn bssid_filter() -> Vec<libc::sock_filter> {
    let f = |code: u16, jt: u8, jf: u8, k: u32| libc::sock_filter { code, jt, jf, k };
    vec![
        f(0x30, 0, 0, 3),           // ldb [3]: radiotap length, high byte
        f(0x64, 0, 0, 8),           // lsh #8
        f(0x07, 0, 0, 0),           // tax
        f(0x30, 0, 0, 2),           // ldb [2]: low byte
        f(0x4c, 0, 0, 0),           // or x
        f(0x07, 0, 0, 0),           // tax: X = radiotap length
        f(0x40, 0, 0, 16),          // ld [x+16]: address 3, first 4 bytes
        f(0x15, 0, 3, 0x0025_00ff), // jeq
        f(0x48, 0, 0, 20),          // ldh [x+20]: its last 2
        f(0x15, 0, 1, 0x9473),      // jeq
        f(0x06, 0, 0, 0x40000),     // ret: the frame
        f(0x06, 0, 0, 0),           // ret: nothing
    ]
}

fn check(r: libc::c_int, what: &str) -> io::Result<libc::c_int> {
    if r < 0 { Err(io::Error::new(io::Error::last_os_error().kind(), format!("{what}: {}", io::Error::last_os_error()))) } else { Ok(r) }
}

fn open_radio(name: &str) -> io::Result<RawFd> {
    let idx = ifindex(name).ok_or_else(|| io::Error::other(format!("no interface {name}")))?;
    let proto = (libc::ETH_P_ALL as u16).to_be() as i32;
    let fd = check(unsafe { libc::socket(libc::AF_PACKET, libc::SOCK_RAW | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC, proto) }, "packet socket")?;
    let prog = bssid_filter();
    let fprog = libc::sock_fprog { len: prog.len() as u16, filter: prog.as_ptr() as *mut _ };
    check(
        unsafe { libc::setsockopt(fd, libc::SOL_SOCKET, libc::SO_ATTACH_FILTER, &fprog as *const _ as *const libc::c_void, size_of::<libc::sock_fprog>() as u32) },
        "filter",
    )?;
    // our own injected frames aren't read back (pcap's direction in, which OWL asked for)
    let one: libc::c_int = 1;
    unsafe { libc::setsockopt(fd, libc::SOL_PACKET, 23 /* PACKET_IGNORE_OUTGOING */, &one as *const _ as *const libc::c_void, 4) };
    let mut sll: libc::sockaddr_ll = unsafe { std::mem::zeroed() };
    sll.sll_family = libc::AF_PACKET as u16;
    sll.sll_protocol = proto as u16;
    sll.sll_ifindex = idx as i32;
    check(unsafe { libc::bind(fd, &sll as *const _ as *const libc::sockaddr, size_of::<libc::sockaddr_ll>() as u32) }, "bind")?;
    Ok(fd)
}

// ---- awdl0: a TAP device ----

fn ifreq(name: &str) -> libc::ifreq {
    let mut r: libc::ifreq = unsafe { std::mem::zeroed() };
    for (i, b) in name.bytes().take(15).enumerate() {
        r.ifr_name[i] = b as libc::c_char;
    }
    r
}

fn open_tap(name: &str, mac: Addr) -> io::Result<RawFd> {
    let path = CString::new("/dev/net/tun").unwrap();
    let fd = check(unsafe { libc::open(path.as_ptr(), libc::O_RDWR | libc::O_NONBLOCK | libc::O_CLOEXEC) }, "/dev/net/tun")?;
    let mut r = ifreq(name);
    r.ifr_ifru.ifru_flags = (libc::IFF_TAP | libc::IFF_NO_PI) as i16;
    check(unsafe { libc::ioctl(fd, libc::TUNSETIFF, &mut r) }, "TUNSETIFF")?;
    let s = check(unsafe { libc::socket(libc::AF_INET6, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0) }, "socket")?;
    let res = (|| {
        // awdl0 has the radio's address: peers answer it, and its link-local address is ours
        let mut r = ifreq(name);
        let mut sa: libc::sockaddr = unsafe { std::mem::zeroed() };
        sa.sa_family = libc::ARPHRD_ETHER;
        for (i, b) in mac.iter().enumerate() {
            sa.sa_data[i] = *b as libc::c_char;
        }
        r.ifr_ifru.ifru_hwaddr = sa;
        check(unsafe { libc::ioctl(s, libc::SIOCSIFHWADDR, &mut r) }, "hardware address")?;
        let mut r = ifreq(name);
        r.ifr_ifru.ifru_mtu = 1450;
        check(unsafe { libc::ioctl(s, libc::SIOCSIFMTU, &mut r) }, "MTU")?;
        let mut r = ifreq(name);
        check(unsafe { libc::ioctl(s, libc::SIOCGIFFLAGS, &mut r) }, "flags")?;
        unsafe { r.ifr_ifru.ifru_flags |= (libc::IFF_UP | libc::IFF_RUNNING) as i16 };
        check(unsafe { libc::ioctl(s, libc::SIOCSIFFLAGS, &mut r) }, "up")?;
        Ok(())
    })();
    unsafe { libc::close(s) };
    res.map(|_| fd)
}

/// a peer's link-local address (RFC 4291's from its MAC)
pub fn link_local(mac: &Addr) -> std::net::Ipv6Addr {
    std::net::Ipv6Addr::new(
        0xfe80,
        0,
        0,
        0,
        u16::from_be_bytes([mac[0] ^ 0x02, mac[1]]),
        u16::from_be_bytes([mac[2], 0xff]),
        u16::from_be_bytes([0xfe, mac[3]]),
        u16::from_be_bytes([mac[4], mac[5]]),
    )
}

fn neighbor(dev: &str, mac: &Addr, add: bool) {
    let ip = link_local(mac).to_string();
    let lladdr = mac.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":");
    let mut c = Command::new("ip");
    if add {
        c.args(["-6", "neigh", "replace", &ip, "lladdr", &lladdr, "dev", dev, "nud", "permanent"]);
    } else {
        c.args(["-6", "neigh", "del", &ip, "dev", dev]);
    }
    let _ = c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
}

fn hostname() -> String {
    fs::read_to_string("/proc/sys/kernel/hostname").map(|h| h.trim().to_string()).unwrap_or_else(|_| "titan".into())
}

// ---- the loop ----

struct Daemon {
    st: State,
    radio: RawFd,
    tap: RawFd,
    host: String,
    /// the unicast frame waiting for its peer's slot, and the multicast ones for theirs
    next: Option<Vec<u8>>,
    mcast: VecDeque<Vec<u8>>,
    // timers: µs on the monotonic clock
    chan_at: u64,
    peers_at: u64,
    psf_at: u64,
    mif_at: u64,
    tx_at: Option<u64>,
    mcast_at: Option<u64>,
    stats_at: u64,
    /// unicast frames for an address that isn't a peer
    dropped: u64,
}

impl Daemon {
    fn send_radio(&self, f: &[u8]) {
        unsafe { libc::write(self.radio, f.as_ptr() as *const libc::c_void, f.len()) };
    }

    fn send_host(&self, f: &[u8]) {
        unsafe { libc::write(self.tap, f.as_ptr() as *const libc::c_void, f.len()) };
    }

    fn peer_events(&mut self) {
        for e in std::mem::take(&mut self.st.events) {
            match e {
                PeerEvent::Added(a) => neighbor(&self.host, &a, true),
                PeerEvent::Removed(a) => neighbor(&self.host, &a, false),
            }
        }
    }

    /// awdl0's frames: unicast waits in `next`, multicast queues (16), as OWL took them
    fn poll_host(&mut self, now: u64) {
        let mut buf = vec![0u8; 2048];
        while self.next.is_none() && self.mcast.len() < 16 {
            let n = unsafe { libc::read(self.tap, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
            if n <= 0 {
                break;
            }
            let f = buf[..n as usize].to_vec();
            if f.len() < 14 {
                continue;
            }
            if f[0] & 1 != 0 {
                self.mcast.push_back(f);
                self.mcast_at.get_or_insert(now);
            } else {
                self.next = Some(f);
                self.tx_at = Some(now);
            }
        }
    }

    fn send_data(&mut self, eth: &[u8]) {
        if let Some(f) = wire::data_frame(eth, &mut self.st) {
            self.st.stats.tx_data += 1;
            self.send_radio(&f);
        }
    }

    fn unicast(&mut self, now: u64) {
        let Some(f) = self.next.take() else {
            self.tx_at = None;
            return;
        };
        let dst: Addr = f[0..6].try_into().unwrap();
        if dst == self.st.self_address {
            self.send_host(&f);
        } else if !self.st.peers.contains_key(&dst) {
            self.dropped += 1;
        } else if let Some(peer) = self.st.peers.get(&dst) {
            let at = now + self.st.tx_delay_us;
            let wait = self.st.can_send_unicast_in(peer, at, self.st.unicast_guard_tu);
            if wait == 0 {
                self.send_data(&f);
                self.st.stats.tx_data_unicast += 1;
            } else {
                self.next = Some(f);
                self.tx_at = Some(now + wait);
                return;
            }
        }
        // sent, looped back or dropped (not a peer): the next one
        self.tx_at = None;
        self.poll_host(now);
    }

    fn multicast(&mut self, now: u64) {
        if self.mcast.is_empty() {
            self.mcast_at = None;
            return;
        }
        let wait = self.st.can_send_in(now, super::MULTICAST_GUARD_TU);
        if self.st.is_multicast_eaw(now) && wait == 0 {
            let f = self.mcast.pop_front().unwrap();
            self.send_data(&f);
            self.st.stats.tx_data_multicast += 1;
        } else {
            let us = if wait == 0 {
                tu_to_us(64)
            } else if wait < 0 {
                (-wait) as u64 + tu_to_us(super::MULTICAST_GUARD_TU)
            } else {
                wait as u64
            };
            self.mcast_at = Some(now + us);
            return;
        }
        self.mcast_at = if self.mcast.is_empty() { None } else { Some(now) };
        self.poll_host(now);
    }

    fn read_radio(&mut self, now: u64) {
        let mut buf = vec![0u8; 65536];
        let mut out = Vec::new();
        // a bounded batch, so the timers keep their time
        for _ in 0..64 {
            let n = unsafe { libc::recv(self.radio, buf.as_mut_ptr() as *mut libc::c_void, buf.len(), libc::MSG_DONTWAIT) };
            if n <= 0 {
                break;
            }
            out.clear();
            let r = wire::rx(&buf[..n as usize], &mut self.st, now, &mut out);
            if r == wire::Rx::Ok {
                for f in &out {
                    self.send_host(f);
                }
            } else if r.is_error() {
                self.st.stats.rx_unknown += 1;
            }
        }
        self.peer_events();
    }

    fn timers(&mut self, now: u64) {
        if now >= self.chan_at {
            self.chan_at = now + self.st.switch_channel(now);
        }
        if now >= self.peers_at {
            self.st.clean_peers(now);
            self.peer_events();
            self.peers_at = now + PEERS_CLEAN_US;
        }
        if now >= self.psf_at {
            let f = wire::action_frame(&mut self.st, wire::PSF, now);
            self.send_radio(&f);
            self.st.stats.tx_action += 1;
            self.psf_at = now + tu_to_us(self.st.psf_interval as u64);
        }
        if now >= self.mif_at {
            if super::chan_num(self.st.current, self.st.enc) > 0 {
                let f = wire::action_frame(&mut self.st, wire::MIF, now);
                self.send_radio(&f);
                self.st.stats.tx_action += 1;
            }
            // the next one in the middle of the next EAW
            let eaw = self.st.sync.presence_mode as u64 * self.st.sync.aw_period as u64;
            self.mif_at = now + self.st.sync.next_aw_us(now) + tu_to_us(eaw / 2);
        }
        if self.tx_at.is_some_and(|t| now >= t) {
            self.unicast(now);
        }
        if self.mcast_at.is_some_and(|t| now >= t) {
            self.multicast(now);
        }
        if now >= self.stats_at {
            let s = &self.st.stats;
            let peers: Vec<String> = self
                .st
                .peers
                .values()
                .map(|p| format!("class {} v{:x} mif {} {}", p.devclass, p.version, p.sent_mif as u8, if p.is_valid { "valid" } else { "-" }))
                .collect();
            log_debug(&format!("peers: [{}], dropped unicast {}", peers.join("; "), self.dropped));
            log_debug(&format!(
                "stats: rx action {} data {} unknown {}, tx action {} unicast {} multicast {}, peers {} ({} valid), queued {}",
                s.rx_action,
                s.rx_data,
                s.rx_unknown,
                s.tx_action,
                s.tx_data_unicast,
                s.tx_data_multicast,
                self.st.peers.len(),
                self.st.peers.values().filter(|p| p.is_valid).count(),
                self.mcast.len()
            ));
            self.stats_at = now + 10_000_000;
        }
    }

    fn run(&mut self) -> ! {
        loop {
            let now = now_us();
            self.timers(now);
            let next = [Some(self.chan_at), Some(self.peers_at), Some(self.psf_at), Some(self.mif_at), self.tx_at, self.mcast_at]
                .into_iter()
                .flatten()
                .min()
                .unwrap_or(now + 100_000);
            let wait = next.saturating_sub(now_us());
            let ts = libc::timespec { tv_sec: (wait / 1_000_000) as i64, tv_nsec: ((wait % 1_000_000) * 1000) as i64 };
            // awdl0 only while there's room for its frames
            let host_ev = if self.next.is_none() && self.mcast.len() < 16 { libc::POLLIN } else { 0 };
            let mut fds = [libc::pollfd { fd: self.radio, events: libc::POLLIN, revents: 0 }, libc::pollfd { fd: self.tap, events: host_ev, revents: 0 }];
            let r = unsafe { libc::ppoll(fds.as_mut_ptr(), 2, &ts, std::ptr::null()) };
            if r < 0 {
                let e = io::Error::last_os_error();
                if e.kind() != io::ErrorKind::Interrupted {
                    fail(&format!("poll: {e}"));
                }
                continue;
            }
            let now = now_us();
            if fds[0].revents & libc::POLLIN != 0 {
                self.read_radio(now);
            }
            if fds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                fail("the radio interface went away");
            }
            if fds[1].revents & libc::POLLIN != 0 {
                self.poll_host(now);
            }
        }
    }
}

fn usage() -> ! {
    eprintln!("usage: titan-airdrop owl -i IFACE -c 6|44|149 [-h awdl0] [-N] [-S intersect|static] [-R us] [-T us] [-G tu] [-f] [-v]");
    std::process::exit(2);
}

/// `titan-airdrop owl ARGS`: OWL's command line
pub fn main(args: &[String]) -> ! {
    let (mut wlan, mut host, mut chan) = (String::new(), "awdl0".to_string(), 6u8);
    let (mut strategy, mut rx_delay, mut tx_delay, mut guard, mut filter_rssi) = (Strategy::Intersect, 0u64, 0u64, super::UNICAST_GUARD_TU, true);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = || it.next().cloned().unwrap_or_else(|| usage());
        match a.as_str() {
            "-i" => wlan = val(),
            "-h" => host = val(),
            "-c" => chan = val().parse().unwrap_or_else(|_| usage()),
            "-N" => {} // the interface is in monitor mode already: the only way here
            "-f" => filter_rssi = false,
            "-v" => {
                LEVEL.fetch_add(1, Ordering::Relaxed);
            }
            "-S" => {
                strategy = match val().as_str() {
                    "static" => Strategy::Static,
                    "intersect" => Strategy::Intersect,
                    _ => usage(),
                }
            }
            "-R" => rx_delay = val().parse().unwrap_or_else(|_| usage()),
            "-T" => tx_delay = val().parse().unwrap_or_else(|_| usage()),
            "-G" => guard = val().parse().ok().filter(|g| (1..32).contains(g)).unwrap_or(super::UNICAST_GUARD_TU),
            _ => usage(),
        }
    }
    if wlan.is_empty() {
        fail("no interface (-i)");
    }
    let Some(c) = chan_opclass(chan) else { fail(&format!("channel {chan}: 6, 44 or 149")) };
    let mac = mac_of(&wlan).unwrap_or_else(|| fail(&format!("no address for {wlan}")));
    let radio = open_radio(&wlan).unwrap_or_else(|e| fail(&format!("{wlan}: {e}")));
    let tap = open_tap(&host, mac).unwrap_or_else(|e| fail(&format!("{host}: {e}")));
    let now = now_us();
    let mut st = State::new(&hostname(), mac, c, now);
    st.strategy = strategy;
    st.rx_delay_us = rx_delay;
    st.tx_delay_us = tx_delay;
    st.unicast_guard_tu = guard;
    st.filter_rssi = filter_rssi;
    log_info(&format!(
        "{wlan} -> {host}, channel {chan}, sequence {}, rx delay {rx_delay} us, tx delay {tx_delay} us",
        if strategy == Strategy::Intersect { "intersect" } else { "static" }
    ));
    let psf = tu_to_us(st.psf_interval as u64);
    let mut d = Daemon {
        st,
        radio,
        tap,
        host,
        next: None,
        mcast: VecDeque::new(),
        chan_at: now,
        peers_at: now + PEERS_CLEAN_US,
        psf_at: now + psf,
        mif_at: now,
        tx_at: None,
        mcast_at: None,
        stats_at: now + 10_000_000,
        dropped: 0,
    };
    d.run()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc4291() {
        let a = link_local(&[0x00, 0x11, 0x22, 0x33, 0x44, 0x55]);
        assert_eq!(a.to_string(), "fe80::211:22ff:fe33:4455");
    }
}
