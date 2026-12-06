//! SCO sockets (BlueZ's kernel side): the voice link to a headset. Its sound doesn't come
//! through the socket on this phone (the BTCVSD PCM carries it, titan-ims runs it); the socket
//! only makes and holds the link, with the voice setting that says CVSD or transparent (mSBC).
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

const AF_BLUETOOTH: i32 = 31;
const BTPROTO_SCO: i32 = 2;
const SOL_BLUETOOTH: i32 = 274;
const BT_VOICE: i32 = 11;
/// CVSD air coding from 16-bit linear input (the default)
pub const VOICE_CVSD: u16 = 0x0060;
/// transparent data (mSBC frames)
pub const VOICE_TRANSPARENT: u16 = 0x0003;

#[repr(C)]
struct SockaddrSco {
    family: u16,
    bdaddr: [u8; 6],
}

/// "AA:BB:CC:DD:EE:FF" as the kernel's bdaddr_t (least significant byte first)
pub fn parse_addr(s: &str) -> Option<[u8; 6]> {
    let v: Vec<u8> = s.split(':').filter_map(|p| u8::from_str_radix(p, 16).ok()).collect();
    if v.len() != 6 {
        return None;
    }
    let mut a = [0u8; 6];
    for i in 0..6 {
        a[i] = v[5 - i];
    }
    Some(a)
}

fn socket() -> io::Result<OwnedFd> {
    let fd = unsafe { libc::socket(AF_BLUETOOTH, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, BTPROTO_SCO) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn check(r: i32) -> io::Result<()> {
    if r < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// The voice link to `addr` (blocking: the controller takes up to a few seconds)
pub fn connect(addr: [u8; 6], voice: u16) -> io::Result<OwnedFd> {
    let fd = socket()?;
    let setting = voice;
    check(unsafe { libc::setsockopt(fd.as_raw_fd(), SOL_BLUETOOTH, BT_VOICE, &setting as *const u16 as *const libc::c_void, 2) })?;
    let sa = SockaddrSco { family: AF_BLUETOOTH as u16, bdaddr: addr };
    check(unsafe { libc::connect(fd.as_raw_fd(), &sa as *const SockaddrSco as *const libc::sockaddr, std::mem::size_of::<SockaddrSco>() as u32) })?;
    Ok(fd)
}

/// A socket that takes the links headsets open themselves (older ones, CVSD)
pub fn listen() -> io::Result<OwnedFd> {
    let fd = socket()?;
    let sa = SockaddrSco { family: AF_BLUETOOTH as u16, bdaddr: [0; 6] };
    check(unsafe { libc::bind(fd.as_raw_fd(), &sa as *const SockaddrSco as *const libc::sockaddr, std::mem::size_of::<SockaddrSco>() as u32) })?;
    check(unsafe { libc::listen(fd.as_raw_fd(), 1) })?;
    Ok(fd)
}

/// A link a headset opened, and its address
pub fn accept(l: &OwnedFd) -> io::Result<(OwnedFd, [u8; 6])> {
    let mut sa = SockaddrSco { family: 0, bdaddr: [0; 6] };
    let mut len = std::mem::size_of::<SockaddrSco>() as u32;
    let fd = unsafe { libc::accept4(l.as_raw_fd(), &mut sa as *mut SockaddrSco as *mut libc::sockaddr, &mut len, libc::SOCK_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((unsafe { OwnedFd::from_raw_fd(fd) }, sa.bdaddr))
}

#[cfg(test)]
mod tests {
    #[test]
    fn addr() {
        assert_eq!(super::parse_addr("00:11:22:33:44:5A"), Some([0x5a, 0x44, 0x33, 0x22, 0x11, 0x00]));
        assert_eq!(super::parse_addr("00:11:22"), None);
    }
}
