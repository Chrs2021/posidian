//! titan-sensord's protocol and client (docs/sensord.md), and the IIO reading it shares with
//! the programs that fall back to reading a sensor themselves when the server isn't running.
//!
//! The socket is `/run/titan-sensors.sock` (TITAN_SENSORS_SOCK overrides it), SOCK_SEQPACKET.
//! A client sends text lines, one or more per packet:
//!
//!     sub STREAM [HZ] [keep]    subscribe (HZ 0 or none: the sensor's rate; keep: on while
//!                               the screen is off)
//!     unsub STREAM
//!
//! The server sends packets of one or more 32-byte records ([`Record`]). Each subscription is
//! answered first by a status record (FLAG_STATUS, x = 1 available, 0 not), then for an
//! on-change stream the state it's in (FLAG_INITIAL), then readings.

pub mod filters;
pub mod iio;

use std::{
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    time::Duration,
};

pub const SOCK: &str = "/run/titan-sensors.sock";

/// the socket's path (TITAN_SENSORS_SOCK overrides it, for tests)
pub fn sock_path() -> String {
    std::env::var("TITAN_SENSORS_SOCK").unwrap_or_else(|_| SOCK.to_string())
}

/// The streams: (id, name). Hardware ones first, derived after.
pub const STREAMS: &[(u8, &str)] = &[
    (1, "acc"),     // accelerometer, m/s², device axes
    (2, "gyro"),    // gyroscope, rad/s
    (3, "mag"),     // magnetometer, uT (uncalibrated)
    (4, "light"),   // ambient light, lux (x), on change
    (5, "prox"),    // proximity, x 0 near / 1 far, on change
    (6, "gravity"), // 0.4 s low-pass of acc; screen x, y: the screen's up (y down, length <= 1)
    (7, "motion"),  // the phone's own motion, tremor-filtered, m/s²; screen x, y (y down)
    (8, "spin"),    // turn about the screen's normal, drift removed, filtered, rad/s (z, screen x)
];

pub fn stream_id(name: &str) -> Option<u8> {
    STREAMS.iter().find(|(_, n)| *n == name).map(|(i, _)| *i)
}

pub fn stream_name(id: u8) -> Option<&'static str> {
    STREAMS.iter().find(|(i, _)| *i == id).map(|(_, n)| *n)
}

/// the state a subscriber gets first, for an on-change stream
pub const FLAG_INITIAL: u8 = 1;
/// the answer to a subscription: x = 1 available, 0 not
pub const FLAG_STATUS: u8 = 0x80;

pub const RECORD: usize = 32;

/// One reading: stream id, flags, accuracy (0-3, 0 unknown), x, y, z in device axes (Android's:
/// x right, y to the top of the screen, z out of it), the screen form (x right, y down) for the
/// derived streams, and the sample's time (CLOCK_MONOTONIC, ns).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Record {
    pub id: u8,
    pub flags: u8,
    pub accuracy: u8,
    pub v: [f32; 3],
    pub screen: [f32; 2],
    pub t: u64,
}

impl Record {
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&[self.id, self.flags, self.accuracy, 0]);
        for f in self.v.iter().chain(self.screen.iter()) {
            out.extend_from_slice(&f.to_le_bytes());
        }
        out.extend_from_slice(&self.t.to_le_bytes());
    }

    pub fn decode(b: &[u8]) -> Option<Record> {
        if b.len() < RECORD {
            return None;
        }
        let f = |o: usize| f32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        Some(Record {
            id: b[0],
            flags: b[1],
            accuracy: b[2],
            v: [f(4), f(8), f(12)],
            screen: [f(16), f(20)],
            t: u64::from_le_bytes(b[24..32].try_into().unwrap()),
        })
    }

    /// the time in seconds
    pub fn secs(&self) -> f64 {
        self.t as f64 / 1e9
    }

    pub fn xyz(&self) -> [f64; 3] {
        self.v.map(|v| v as f64)
    }
}

/// CLOCK_MONOTONIC, ns (what the IIO timestamps are set to)
pub fn now_ns() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

fn sockaddr(path: &str) -> io::Result<(libc::sockaddr_un, libc::socklen_t)> {
    let mut a: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    a.sun_family = libc::AF_UNIX as _;
    let b = path.as_bytes();
    if b.len() >= a.sun_path.len() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "socket path too long"));
    }
    for (d, s) in a.sun_path.iter_mut().zip(b) {
        *d = *s as _;
    }
    Ok((a, std::mem::size_of::<libc::sockaddr_un>() as _))
}

/// a SOCK_SEQPACKET Unix socket, close-on-exec
pub fn seqpacket() -> io::Result<OwnedFd> {
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

pub fn bind(fd: RawFd, path: &str) -> io::Result<()> {
    let (a, len) = sockaddr(path)?;
    if unsafe { libc::bind(fd, &a as *const _ as *const libc::sockaddr, len) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn set_nonblocking(fd: RawFd) {
    unsafe {
        let fl = libc::fcntl(fd, libc::F_GETFL);
        libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK);
    }
}

/// wait up to timeout for fd to be readable
pub fn wait_readable(fd: RawFd, timeout: Duration) -> bool {
    let mut p = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    unsafe { libc::poll(&mut p, 1, timeout.as_millis() as i32) > 0 }
}

/// A connection to the server. Its fd is for a main loop (GLib's unix_fd_add, poll): readable
/// when records wait.
pub struct Client {
    fd: OwnedFd,
    /// readings that came while waiting for a subscription's answer
    early: Vec<Record>,
}

impl Client {
    /// None if the server isn't running
    pub fn connect() -> Option<Client> {
        let fd = seqpacket().ok()?;
        let (a, len) = sockaddr(&sock_path()).ok()?;
        if unsafe { libc::connect(fd.as_raw_fd(), &a as *const _ as *const libc::sockaddr, len) } < 0 {
            return None;
        }
        set_nonblocking(fd.as_raw_fd());
        Some(Client { fd, early: Vec::new() })
    }

    pub fn fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }

    pub fn send(&self, line: &str) -> bool {
        let b = line.as_bytes();
        unsafe { libc::send(self.fd.as_raw_fd(), b.as_ptr().cast(), b.len(), libc::MSG_NOSIGNAL) == b.len() as isize }
    }

    /// subscribe and wait (up to 1 s) for the answer: whether the stream is available. hz 0:
    /// the sensor's rate; keep: it runs while the screen is off too.
    pub fn subscribe(&mut self, stream: &str, hz: u32, keep: bool) -> bool {
        let Some(id) = stream_id(stream) else { return false };
        if !self.send(&format!("sub {stream} {hz}{}\n", if keep { " keep" } else { "" })) {
            return false;
        }
        let end = std::time::Instant::now() + Duration::from_secs(1);
        loop {
            let left = end.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() || !wait_readable(self.fd(), left) {
                return false;
            }
            let Some(rs) = self.recv() else { return false };
            let mut answer = None;
            for r in rs {
                if r.id == id && r.flags & FLAG_STATUS != 0 {
                    answer = Some(r.v[0] != 0.0);
                } else {
                    self.early.push(r);
                }
            }
            if let Some(a) = answer {
                return a;
            }
        }
    }

    pub fn unsubscribe(&self, stream: &str) {
        self.send(&format!("unsub {stream}\n"));
    }

    /// one packet's records; None when the server went away
    fn recv(&self) -> Option<Vec<Record>> {
        let mut b = [0u8; RECORD * 256];
        let n = unsafe { libc::recv(self.fd.as_raw_fd(), b.as_mut_ptr().cast(), b.len(), libc::MSG_DONTWAIT) };
        if n == 0 {
            return None;
        }
        if n < 0 {
            let e = io::Error::last_os_error();
            return if e.kind() == io::ErrorKind::WouldBlock { Some(Vec::new()) } else { None };
        }
        Some(b[..n as usize].chunks_exact(RECORD).filter_map(Record::decode).collect())
    }

    /// every record waiting (status answers left out); None when the server went away
    pub fn read(&mut self) -> Option<Vec<Record>> {
        let mut out = std::mem::take(&mut self.early);
        loop {
            let rs = self.recv()?;
            if rs.is_empty() {
                break;
            }
            out.extend(rs.into_iter().filter(|r| r.flags & FLAG_STATUS == 0));
        }
        Some(out)
    }
}

/// One stream for a program: from the server if it runs, else straight from the IIO device
/// (hardware streams only; the server's derived streams need the server).
pub enum Source {
    Server(Client),
    Direct(iio::Buffer),
}

impl Source {
    /// stream ("acc", "gyro", "mag", "light", "prox") at hz; keep: on while the screen is off
    /// (the server's; reading directly, that's the program's own business)
    pub fn open(stream: &str, hz: u32, keep: bool) -> Option<Source> {
        if std::env::var("TITAN_SENSORS_DIRECT").as_deref() != Ok("1")
            && let Some(mut c) = Client::connect()
        {
            return c.subscribe(stream, hz, keep).then_some(Source::Server(c));
        }
        iio::Buffer::open(stream, hz).map(Source::Direct)
    }

    pub fn fd(&self) -> RawFd {
        match self {
            Source::Server(c) => c.fd(),
            Source::Direct(b) => b.fd(),
        }
    }

    pub fn from_server(&self) -> bool {
        matches!(self, Source::Server(_))
    }

    /// the readings waiting: (time s, [x, y, z]); an on-change stream's state at subscription
    /// comes first. None when the server went away: open it again (it may then read directly).
    pub fn read(&mut self) -> Option<Vec<(f64, [f64; 3])>> {
        match self {
            Source::Server(c) => Some(c.read()?.into_iter().map(|r| (r.secs(), r.xyz())).collect()),
            Source::Direct(b) => Some(b.read().into_iter().map(|(t, v)| (t as f64 / 1e9, v)).collect()),
        }
    }

    /// as read, with each reading's accuracy (0-3: the server's; 0 reading directly)
    pub fn read_accuracy(&mut self) -> Option<Vec<(f64, [f64; 3], u8)>> {
        match self {
            Source::Server(c) => Some(c.read()?.into_iter().map(|r| (r.secs(), r.xyz(), r.accuracy)).collect()),
            Source::Direct(b) => Some(b.read().into_iter().map(|(t, v)| (t as f64 / 1e9, v, 0)).collect()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_round_trip() {
        let r = Record { id: 7, flags: FLAG_INITIAL, accuracy: 2, v: [1.5, -2.25, 9.81], screen: [0.4, -0.6], t: 123_456_789_012 };
        let mut b = Vec::new();
        r.encode(&mut b);
        assert_eq!(b.len(), RECORD);
        assert_eq!(Record::decode(&b), Some(r));
    }

    #[test]
    fn streams_by_name() {
        assert_eq!(stream_id("gravity"), Some(6));
        assert_eq!(stream_name(5), Some("prox"));
        assert_eq!(stream_id("nope"), None);
    }
}
