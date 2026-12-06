//! IPv6 sockets bound to the IMS interface. The options (SO_BINDTODEVICE, SO_REUSEADDR, the
//! traffic class) go on before bind, which std's constructors don't allow, so the socket is
//! made here and handed to std's types.
use std::ffi::c_void;
use std::io;
use std::net::{Ipv6Addr, TcpListener, TcpStream, UdpSocket};
use std::os::fd::FromRawFd;
use std::time::Duration;

const AF_INET6: i32 = 10;
const SOCK_STREAM: i32 = 1;
const SOCK_DGRAM: i32 = 2;
const SOCK_NONBLOCK: i32 = 0o4000;
const SOCK_CLOEXEC: i32 = 0o2000000;
const SOL_SOCKET: i32 = 1;
const SO_REUSEADDR: i32 = 2;
const SO_ERROR: i32 = 4;
const SO_KEEPALIVE: i32 = 9;
const SO_BINDTODEVICE: i32 = 25;
const IPPROTO_IPV6: i32 = 41;
const IPV6_TCLASS: i32 = 67;
const EINPROGRESS: i32 = 115;

#[repr(C)]
struct SockAddrIn6 {
    family: u16,
    port: u16, // network order
    flowinfo: u32,
    addr: [u8; 16],
    scope_id: u32,
}

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}

extern "C" {
    fn socket(domain: i32, ty: i32, proto: i32) -> i32;
    fn setsockopt(fd: i32, level: i32, name: i32, val: *const c_void, len: u32) -> i32;
    fn getsockopt(fd: i32, level: i32, name: i32, val: *mut c_void, len: *mut u32) -> i32;
    fn bind(fd: i32, addr: *const SockAddrIn6, len: u32) -> i32;
    fn connect(fd: i32, addr: *const SockAddrIn6, len: u32) -> i32;
    fn listen(fd: i32, backlog: i32) -> i32;
    fn close(fd: i32) -> i32;
    fn poll(fds: *mut PollFd, nfds: u64, timeout: i32) -> i32;
}

fn sa(addr: Ipv6Addr, port: u16) -> SockAddrIn6 {
    SockAddrIn6 { family: AF_INET6 as u16, port: port.to_be(), flowinfo: 0, addr: addr.octets(), scope_id: 0 }
}

fn check(r: i32, fd: i32) -> io::Result<()> {
    if r < 0 {
        let e = io::Error::last_os_error();
        unsafe { close(fd) };
        return Err(e);
    }
    Ok(())
}

fn opt_int(fd: i32, level: i32, name: i32, v: i32) -> io::Result<()> {
    check(unsafe { setsockopt(fd, level, name, &v as *const i32 as *const c_void, 4) }, fd)
}

/// A socket bound to the device (and the address and port, when given)
fn make(ty: i32, dev: &str, reuse: bool, tclass: Option<i32>) -> io::Result<i32> {
    let fd = unsafe { socket(AF_INET6, ty | SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    if reuse {
        opt_int(fd, SOL_SOCKET, SO_REUSEADDR, 1)?;
    }
    check(unsafe { setsockopt(fd, SOL_SOCKET, SO_BINDTODEVICE, dev.as_ptr() as *const c_void, dev.len() as u32) }, fd)?;
    if let Some(t) = tclass {
        opt_int(fd, IPPROTO_IPV6, IPV6_TCLASS, t)?;
    }
    Ok(fd)
}

fn bind_to(fd: i32, addr: Ipv6Addr, port: u16) -> io::Result<()> {
    let a = sa(addr, port);
    check(unsafe { bind(fd, &a, std::mem::size_of::<SockAddrIn6>() as u32) }, fd)
}

pub fn udp(dev: &str, addr: Ipv6Addr, port: u16, reuse: bool, tclass: Option<i32>) -> io::Result<UdpSocket> {
    let fd = make(SOCK_DGRAM, dev, reuse, tclass)?;
    bind_to(fd, addr, port)?;
    Ok(unsafe { UdpSocket::from_raw_fd(fd) })
}

/// The RTP socket: an even port in 30000-39000, the voice bearer's traffic class (EF)
pub fn rtp(dev: &str, addr: Ipv6Addr) -> io::Result<(UdpSocket, u16)> {
    let fd = make(SOCK_DGRAM, dev, false, Some(0xb8))?;
    let mut port = 0;
    for _ in 0..50 {
        port = (crate::util::randrange(30000, 39000) as u16) & !1;
        let a = sa(addr, port);
        if unsafe { bind(fd, &a, std::mem::size_of::<SockAddrIn6>() as u32) } == 0 {
            break;
        }
    }
    Ok((unsafe { UdpSocket::from_raw_fd(fd) }, port))
}

/// TCP from our address and port to the P-CSCF, within `timeout`; non-blocking once up
pub fn tcp_connect(dev: &str, addr: Ipv6Addr, port: u16, to: Ipv6Addr, to_port: u16, timeout: Duration) -> io::Result<TcpStream> {
    let fd = make(SOCK_STREAM | SOCK_NONBLOCK, dev, true, None)?;
    opt_int(fd, SOL_SOCKET, SO_KEEPALIVE, 1)?;
    bind_to(fd, addr, port)?;
    let a = sa(to, to_port);
    if unsafe { connect(fd, &a, std::mem::size_of::<SockAddrIn6>() as u32) } < 0 {
        let e = io::Error::last_os_error();
        if e.raw_os_error() != Some(EINPROGRESS) {
            unsafe { close(fd) };
            return Err(e);
        }
        let mut p = PollFd { fd, events: 4 /* POLLOUT */, revents: 0 };
        if unsafe { poll(&mut p, 1, timeout.as_millis() as i32) } <= 0 {
            unsafe { close(fd) };
            return Err(io::Error::new(io::ErrorKind::TimedOut, "timed out"));
        }
        let (mut err, mut len) = (0i32, 4u32);
        unsafe { getsockopt(fd, SOL_SOCKET, SO_ERROR, &mut err as *mut i32 as *mut c_void, &mut len) };
        if err != 0 {
            unsafe { close(fd) };
            return Err(io::Error::from_raw_os_error(err));
        }
    }
    Ok(unsafe { TcpStream::from_raw_fd(fd) })
}

pub fn tcp_listen(dev: &str, addr: Ipv6Addr, port: u16) -> io::Result<TcpListener> {
    let fd = make(SOCK_STREAM | SOCK_NONBLOCK, dev, true, None)?;
    bind_to(fd, addr, port)?;
    check(unsafe { listen(fd, 4) }, fd)?;
    Ok(unsafe { TcpListener::from_raw_fd(fd) })
}

/// Which of `fds` are readable within `ms` (-1: no limit)
pub fn readable(fds: &[i32], ms: i32) -> Vec<i32> {
    let mut p: Vec<PollFd> = fds.iter().map(|&fd| PollFd { fd, events: 1, revents: 0 }).collect();
    if p.is_empty() {
        std::thread::sleep(Duration::from_millis(ms.max(0) as u64));
        return vec![];
    }
    if unsafe { poll(p.as_mut_ptr(), p.len() as u64, ms) } <= 0 {
        return vec![];
    }
    p.iter().filter(|x| x.revents != 0).map(|x| x.fd).collect()
}

/// An OS error's text without Rust's " (os error N)", as Python's strerror
pub fn strerror(e: &io::Error) -> String {
    let s = e.to_string();
    match s.find(" (os error") {
        Some(i) => s[..i].to_string(),
        None => s,
    }
}
