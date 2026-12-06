//! NCI transport over the ST21NFC character device (/dev/st21nfc,
//! drivers/misc/mediatek/nfc/st21nfc/st21nfc.c).
//!
//! The driver is a raw pipe to the controller's I2C interface:
//! - write(): one complete NCI packet;
//! - read(): when the controller's IRQ line is high, first the 3-byte NCI
//!   header, then the payload length it announces (reading with no IRQ
//!   returns 0x7E filler bytes);
//! - poll(): readable while IRQ is high;
//! - ioctl PULSE_RESET: double pulse on the reset line; SET_POLARITY_HIGH:
//!   level-triggered IRQ (what ST's HAL selects).

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};

pub const DEVICE: &str = "/dev/st21nfc";
const ST21NFC_PULSE_RESET: u64 = 0xEA02; // _IO(0xEA, 0x02)
const ST21NFC_SET_POLARITY_HIGH: u64 = 0xEA05; // _IO(0xEA, 0x05)

extern "C" {
    fn ioctl(fd: i32, request: u64, ...) -> i32;
    fn poll(fds: *mut PollFd, nfds: u64, timeout: i32) -> i32;
}

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}
const POLLIN: i16 = 1;

/// Message types (first byte, bits 7..5); data packets have MT 0
pub const MT_CMD: u8 = 1;
pub const MT_RSP: u8 = 2;
pub const MT_NTF: u8 = 3;

#[derive(Clone, Debug)]
pub struct Packet {
    pub mt: u8,
    /// GID for control packets, connection id for data packets
    pub gid: u8,
    pub oid: u8,
    pub payload: Vec<u8>,
}

impl Packet {
    pub fn is(&self, mt: u8, gid: u8, oid: u8) -> bool {
        self.mt == mt && self.gid == gid && self.oid == oid
    }
}

pub struct Nci {
    dev: File,
    pub trace: bool,
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect::<Vec<_>>().join(" ")
}

impl Nci {
    pub fn open() -> Result<Nci, String> {
        let dev = OpenOptions::new()
            .read(true)
            .write(true)
            .open(DEVICE)
            .map_err(|e| format!("{DEVICE}: {e}"))?;
        let nci = Nci { dev, trace: std::env::var_os("TITAN_NFC_TRACE").is_some() };
        nci.ioctl(ST21NFC_SET_POLARITY_HIGH)?;
        Ok(nci)
    }

    fn ioctl(&self, req: u64) -> Result<(), String> {
        // SAFETY: argument-less ioctls of the st21nfc driver
        if unsafe { ioctl(self.dev.as_raw_fd(), req, 0u64) } < 0 {
            return Err(format!("ioctl {req:#x}: {}", io::Error::last_os_error()));
        }
        Ok(())
    }

    /// Hardware reset (double pulse); the controller then sends CORE_RESET_NTF
    pub fn hw_reset(&mut self) -> Result<(), String> {
        self.ioctl(ST21NFC_PULSE_RESET)
    }

    fn send_raw(&mut self, pkt: &[u8]) -> Result<(), String> {
        if self.trace {
            eprintln!("> {}", hex(pkt));
        }
        self.dev.write_all(pkt).map_err(|e| format!("write: {e}"))
    }

    /// Control command
    pub fn cmd(&mut self, gid: u8, oid: u8, payload: &[u8]) -> Result<(), String> {
        let mut p = vec![(MT_CMD << 5) | (gid & 0x0F), oid & 0x3F, payload.len() as u8];
        p.extend_from_slice(payload);
        self.send_raw(&p)
    }

    /// Data packet on a logical connection (segmented if needed)
    pub fn data(&mut self, conn: u8, payload: &[u8], max_payload: usize) -> Result<(), String> {
        let max = max_payload.clamp(1, 255);
        let mut chunks = payload.chunks(max).peekable();
        if payload.is_empty() {
            return self.send_raw(&[conn & 0x0F, 0, 0]);
        }
        while let Some(c) = chunks.next() {
            let pbf = if chunks.peek().is_some() { 0x10 } else { 0 };
            let mut p = vec![pbf | (conn & 0x0F), 0, c.len() as u8];
            p.extend_from_slice(c);
            self.send_raw(&p)?;
        }
        Ok(())
    }

    fn wait_readable(&self, timeout: Duration) -> Result<bool, String> {
        let mut p = PollFd { fd: self.dev.as_raw_fd(), events: POLLIN, revents: 0 };
        let ms = timeout.as_millis().min(i32::MAX as u128) as i32;
        // SAFETY: one valid pollfd
        let r = unsafe { poll(&mut p, 1, ms) };
        if r < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                return Ok(false);
            }
            return Err(format!("poll: {e}"));
        }
        Ok(r > 0)
    }

    /// One packet (reassembling segmented ones), or None on timeout
    pub fn recv(&mut self, timeout: Duration) -> Result<Option<Packet>, String> {
        let deadline = Instant::now() + timeout;
        let mut out: Option<Packet> = None;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if !self.wait_readable(left)? {
                return Ok(None);
            }
            let mut hdr = [0u8; 3];
            self.dev.read_exact(&mut hdr).map_err(|e| format!("read: {e}"))?;
            if hdr == [0x7E; 3] {
                continue; // no IRQ: filler
            }
            let len = hdr[2] as usize;
            let mut payload = vec![0u8; len];
            if len > 0 {
                self.dev.read_exact(&mut payload).map_err(|e| format!("read: {e}"))?;
            }
            if self.trace {
                eprintln!("< {} {}", hex(&hdr), hex(&payload));
            }
            let mt = hdr[0] >> 5;
            let pbf = hdr[0] & 0x10 != 0;
            let gid = hdr[0] & 0x0F;
            let oid = hdr[1] & 0x3F;
            match out.as_mut() {
                Some(p) => p.payload.extend_from_slice(&payload),
                None => out = Some(Packet { mt, gid, oid, payload }),
            }
            if !pbf {
                return Ok(out);
            }
        }
    }

    /// Send a command and wait for its response (notifications that arrive
    /// meanwhile are passed to `on_ntf`)
    pub fn transact(
        &mut self,
        gid: u8,
        oid: u8,
        payload: &[u8],
        mut on_ntf: impl FnMut(&Packet),
    ) -> Result<Packet, String> {
        self.cmd(gid, oid, payload)?;
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.recv(left)? {
                None => return Err(format!("no response to command {gid:X}/{oid:02X}")),
                Some(p) if p.mt == MT_RSP && p.gid == gid && p.oid == oid => {
                    if p.payload.first().copied().unwrap_or(0xFF) != 0 {
                        return Err(format!(
                            "command {gid:X}/{oid:02X} failed: status {:#04x}",
                            p.payload.first().copied().unwrap_or(0xFF)
                        ));
                    }
                    return Ok(p);
                }
                Some(p) => on_ntf(&p),
            }
        }
    }
}

/// ST's NFC mode (the radio's master switch, kept by the controller) is off: the controller is
/// ST's (manufacturer 0x02) and the manufacturer information in its CORE_RESET_NTF ends in 0x00.
/// Measured 2026-11-21 (docs/nfc.md, "The controller's NFC mode"): 00 while every RF_DISCOVER was
/// rejected, 01 after PROP_NFC_MODE_SET on. The NTF is NCI 2.0's: trigger, configuration status,
/// NCI version, manufacturer id, information length, information.
pub fn st_nfc_mode_off(reset_ntf: &[u8]) -> bool {
    let Some(&n) = reset_ntf.get(4) else { return false };
    reset_ntf.get(3) == Some(&0x02) && n > 0 && reset_ntf.get(4 + n as usize) == Some(&0x00)
}

pub fn to_hex(b: &[u8]) -> String {
    hex(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// the controller's CORE_RESET_NTF payloads, as read on the phone
    fn ntf(last: u8) -> Vec<u8> {
        let mut v = vec![0x02, 0x01, 0x20, 0x02, 0x1A, 0x04, 0x04, 0x01, 0x14, 0x82, 0x14, 0x02, 0x02, 0x01, 0x59, 0xC0];
        v.extend_from_slice(&[0xBC, 0xE8, 0x59, 0xC0, 0x1C, 0x06, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0xA5, 0x5E, last]);
        v
    }

    #[test]
    fn nfc_mode() {
        assert!(st_nfc_mode_off(&ntf(0x00)));
        assert!(!st_nfc_mode_off(&ntf(0x01)));
        // another maker's controller, or a short notification: leave it alone
        let mut other = ntf(0x00);
        other[3] = 0x04;
        assert!(!st_nfc_mode_off(&other));
        assert!(!st_nfc_mode_off(&[0x02, 0x01, 0x20]));
    }
}
