//! CTAPHID over hidraw (CTAP 2.1 §11.2): USB security keys, and titan-nfc fido-bridge's virtual
//! key for NFC ones. Devices are the hidraw nodes whose report descriptor carries the FIDO usage
//! page (0xF1D0); the browser's user may open them (70-titan-fido.rules).

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const PKT: usize = 64;
const BROADCAST: u32 = 0xFFFF_FFFF;
const CMD_INIT: u8 = 0x06;
const CMD_CBOR: u8 = 0x10;
const CMD_CANCEL: u8 = 0x11;
const CMD_KEEPALIVE: u8 = 0x3B;
const CMD_ERROR: u8 = 0x3F;

/// a FIDO HID device found
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub path: String,
    pub name: String,
    /// titan-nfc fido-bridge's virtual key (an NFC key behind it)
    pub nfc: bool,
}

/// the FIDO devices present
pub fn list() -> Vec<Found> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir("/sys/class/hidraw") else { return out };
    let mut names: Vec<String> = rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    for n in names {
        let base = format!("/sys/class/hidraw/{n}/device");
        let Ok(rdesc) = std::fs::read(format!("{base}/report_descriptor")) else { continue };
        if !rdesc.windows(3).any(|w| w == [0x06, 0xD0, 0xF1]) {
            continue;
        }
        let uevent = std::fs::read_to_string(format!("{base}/uevent")).unwrap_or_default();
        let name = uevent.lines().find_map(|l| l.strip_prefix("HID_NAME=")).unwrap_or("security key").to_string();
        let nfc = uevent.contains("HID_PHYS=titan-nfc");
        out.push(Found { path: format!("/dev/{n}"), name, nfc });
    }
    out
}

/// the NFC bridge's wake-up file (titan-fido-nfc.path starts the bridge when it's written)
const NFC_WAKE: &str = "/run/titan-fido-nfc/wake";

/// Start the NFC bridge if it's asleep (it exits 30 s after its last request) and wait up to
/// 1.5 s for its virtual key: true once it's there.
pub fn wake_nfc_bridge() -> bool {
    if list().iter().any(|f| f.nfc) {
        return true;
    }
    if OpenOptions::new().write(true).truncate(true).open(NFC_WAKE).and_then(|mut f| f.write_all(b"1")).is_err() {
        return false; // no bridge on this system, or not ours to start
    }
    let end = Instant::now() + Duration::from_millis(1500);
    while Instant::now() < end {
        if list().iter().any(|f| f.nfc) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

#[derive(Debug, PartialEq)]
pub enum HidError {
    Io(String),
    /// CTAPHID_ERROR from the device
    Device(u8),
    Timeout,
    Cancelled,
}

impl std::fmt::Display for HidError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            HidError::Io(e) => write!(f, "{e}"),
            HidError::Device(c) => write!(f, "CTAPHID error {c:#04x}"),
            HidError::Timeout => write!(f, "the key didn't answer"),
            HidError::Cancelled => write!(f, "cancelled"),
        }
    }
}

pub struct Device {
    f: File,
    cid: u32,
    pub found: Found,
}

fn readable(f: &File, timeout: Duration) -> bool {
    let mut p = libc::pollfd { fd: f.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    let ms = timeout.as_millis().min(i32::MAX as u128) as i32;
    unsafe { libc::poll(&mut p, 1, ms) > 0 && p.revents & libc::POLLIN != 0 }
}

impl Device {
    /// open it and get a channel (CTAPHID_INIT)
    pub fn open(found: &Found) -> Result<Device, HidError> {
        let f = OpenOptions::new().read(true).write(true).open(&found.path).map_err(|e| HidError::Io(format!("{}: {e}", found.path)))?;
        let mut d = Device { f, cid: BROADCAST, found: found.clone() };
        let mut nonce = [0u8; 8];
        rand_core::RngCore::fill_bytes(&mut rand_core::OsRng, &mut nonce);
        d.send(CMD_INIT, &nonce)?;
        let end = Instant::now() + Duration::from_secs(3);
        loop {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(HidError::Timeout);
            }
            if let Some((cid, cmd, data)) = d.recv(left)? {
                if cid == BROADCAST && cmd == CMD_INIT && data.len() >= 17 && data[..8] == nonce {
                    d.cid = u32::from_be_bytes([data[8], data[9], data[10], data[11]]);
                    return Ok(d);
                }
            }
        }
    }

    fn send(&mut self, cmd: u8, data: &[u8]) -> Result<(), HidError> {
        let mut first = true;
        let mut seq = 0u8;
        let mut rest = data;
        loop {
            let mut r = [0u8; PKT + 1]; // report number 0, then the report
            r[1..5].copy_from_slice(&self.cid.to_be_bytes());
            let n = if first {
                r[5] = 0x80 | cmd;
                r[6..8].copy_from_slice(&(data.len() as u16).to_be_bytes());
                let n = rest.len().min(PKT - 7);
                r[8..8 + n].copy_from_slice(&rest[..n]);
                n
            } else {
                r[5] = seq;
                seq += 1;
                let n = rest.len().min(PKT - 5);
                r[6..6 + n].copy_from_slice(&rest[..n]);
                n
            };
            self.f.write_all(&r).map_err(|e| HidError::Io(format!("write: {e}")))?;
            rest = &rest[n..];
            first = false;
            if rest.is_empty() {
                return Ok(());
            }
        }
    }

    /// one message (any channel), or None on time-out
    fn recv(&mut self, timeout: Duration) -> Result<Option<(u32, u8, Vec<u8>)>, HidError> {
        let end = Instant::now() + timeout;
        let mut msg: Option<(u32, u8, usize, Vec<u8>, u8)> = None;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            if !readable(&self.f, left) {
                return Ok(None);
            }
            let mut r = [0u8; PKT];
            let n = self.f.read(&mut r).map_err(|e| HidError::Io(format!("read: {e}")))?;
            if n < PKT {
                continue;
            }
            let cid = u32::from_be_bytes([r[0], r[1], r[2], r[3]]);
            match msg.as_mut() {
                None if r[4] & 0x80 != 0 => {
                    let need = u16::from_be_bytes([r[5], r[6]]) as usize;
                    let take = need.min(PKT - 7);
                    let m = (cid, r[4] & 0x7F, need, r[7..7 + take].to_vec(), 0);
                    if take == need {
                        return Ok(Some((m.0, m.1, m.3)));
                    }
                    msg = Some(m);
                }
                Some(m) if cid == m.0 && r[4] == m.4 => {
                    m.4 += 1;
                    let take = (m.2 - m.3.len()).min(PKT - 5);
                    m.3.extend_from_slice(&r[5..5 + take]);
                    if m.3.len() == m.2 {
                        let m = msg.take().unwrap();
                        return Ok(Some((m.0, m.1, m.3)));
                    }
                }
                _ => {} // another channel's, or out of order: ignored
            }
        }
    }

    /// a CTAP 2 request (command byte and CBOR); the answer (status byte and CBOR). Keepalives
    /// go to `on_keepalive` (1 processing, 2 touch needed); `cancel` sends CTAPHID_CANCEL and the
    /// key answers "cancelled" (0x2D), returned as such.
    pub fn cbor(&mut self, req: &[u8], cancel: &AtomicBool, on_keepalive: &mut dyn FnMut(u8)) -> Result<Vec<u8>, HidError> {
        self.send(CMD_CBOR, req)?;
        let mut cancelled = false;
        let end = Instant::now() + Duration::from_secs(120);
        loop {
            if !cancelled && cancel.load(Ordering::SeqCst) {
                let _ = self.send(CMD_CANCEL, &[]);
                cancelled = true;
            }
            if Instant::now() > end {
                let _ = self.send(CMD_CANCEL, &[]);
                return Err(HidError::Timeout);
            }
            let Some((cid, cmd, data)) = self.recv(Duration::from_millis(150))? else { continue };
            if cid != self.cid {
                continue;
            }
            match cmd {
                CMD_KEEPALIVE => on_keepalive(data.first().copied().unwrap_or(0)),
                CMD_CBOR => return Ok(data),
                CMD_ERROR => return Err(HidError::Device(data.first().copied().unwrap_or(0x7F))),
                _ => {}
            }
        }
    }
}
