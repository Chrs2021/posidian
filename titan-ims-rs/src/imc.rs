//! The modem's IMS controller (IMC): telling it whether we are registered, so that `+CIREG` and
//! the modem's own choices (its USSD and SMS domain, its voice-centric LTE behaviour) see the
//! registration this client holds. On Android `volte_imcb` does this on `/dev/ccci_imsc`; here
//! titan-mdd carries the same channel (CCCI 54 up, 55 down) on a Unix socket, each message as a
//! 32-bit little-endian length and the bytes (docs/modem.md, "The modem told of the
//! registration").
//!
//! A message is a 64-byte header and its body, padded to the CCCI MTU (0xd80 bytes) as
//! `volte_imcb` sends them: the message id (32 bits), a sequence number (16), the destination
//! (8: 2, the IMS control bridge), a flag (8: 0), the SIM (32), 4 bytes, the body's length
//! (32), 4 bytes of 0 and padding to 64. The link starts with our version (100012, the header
//! file's 0x79), answered by the modem's (100008: 0x79 and message-id version 1); then the
//! registration state of the SIM's two accounts (normal 0, emergency 1) goes in 100026, a
//! 32-byte body. Everything else the modem sends is logged by id and length only (messages
//! can carry identities).
use crate::util::{log, now};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::time::Duration;

pub const SOCK: &str = "/run/titan-imc.sock";
const VERNO: u32 = 0x79; // IMCB_IMC_HEADER_FILE_VERNO
const MSGID_VERNO: u32 = 1;
const FRAME: usize = 0xd80; // CCCI_MTU (3584 - 128)
const HDR: usize = 64;
const DEST_IMCB: u8 = 2;
pub const MSG_VERNO_IND: u32 = 100_008; // the modem's version
pub const MSG_VERNO_REQ: u32 = 100_012; // ours
pub const MSG_DISABLE: u32 = 100_013; // versions differ: the link is not used
pub const MSG_REG_STATE: u32 = 100_026;
pub const MSG_RAT_CHANGE: u32 = 100_034; // the modem's radio access type for an account
const RAT_UNSPEC: u8 = 0x80;
const RETRY: f64 = 30.0;

/// The registration states the IMC knows, as volte_imcb maps the UA's onto them (1, registering,
/// is not used here)
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Reg {
    Unregistered = 0,
    Registered = 2,
}

/// One message as it goes on the channel
pub fn frame(id: u32, seq: u16, sim: u32, body: &[u8]) -> Vec<u8> {
    let mut f = vec![0u8; FRAME.max(HDR + body.len())];
    f[0..4].copy_from_slice(&id.to_le_bytes());
    f[4..6].copy_from_slice(&seq.to_le_bytes());
    f[6] = DEST_IMCB;
    f[8..12].copy_from_slice(&sim.to_le_bytes());
    f[16..20].copy_from_slice(&(body.len() as u32).to_le_bytes());
    f[HDR..HDR + body.len()].copy_from_slice(body);
    f
}

/// A message from the modem: (id, destination, SIM, body)
pub fn parse(f: &[u8]) -> Option<(u32, u8, u32, &[u8])> {
    let w = |i: usize| f.get(i..i + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()));
    let (id, sim, len) = (w(0)?, w(8)?, w(16)? as usize);
    let body = f.get(HDR..HDR.checked_add(len)?)?;
    Some((id, *f.get(6)?, sim, body))
}

/// The registration state body (32 bytes): account, state, cause (16 bits), the SIP status
/// (200 once registered, as volte_imcb sets it), retry-after, then the radio access type the
/// modem reported for the account (0x80, unspecified, until it has)
pub fn reg_body(acct: u8, state: Reg, rat: u8) -> [u8; 32] {
    let mut b = [0u8; 32];
    b[0] = acct;
    b[1] = state as u8;
    if state == Reg::Registered {
        b[4..8].copy_from_slice(&200u32.to_le_bytes());
    }
    b[0xc] = rat;
    b
}

pub struct Imc {
    path: Option<String>,
    s: Option<UnixStream>,
    buf: Vec<u8>,
    seq: u16,
    linked: bool,
    next_try: f64,
    reported: Option<Reg>,
    rat: HashMap<u8, u8>,
    pub changed: bool, // a state was just reported (the caller reads +CIREG)
}

impl Imc {
    /// None: no link (tests)
    pub fn new(path: Option<&str>) -> Imc {
        Imc { path: path.map(String::from), s: None, buf: vec![], seq: 0, linked: false, next_try: 0.0, reported: None, rat: HashMap::new(), changed: false }
    }

    pub fn fd(&self) -> Option<RawFd> {
        self.s.as_ref().map(|s| s.as_raw_fd())
    }

    pub fn state(&self) -> &'static str {
        match (&self.s, self.linked) {
            (None, _) => "off",
            (Some(_), false) => "connecting",
            (Some(_), true) => "linked",
        }
    }

    /// Connect when due, and report the registration when it differs from what the modem was told
    pub fn tick(&mut self, registered: bool) {
        let Some(path) = self.path.clone() else { return };
        if self.s.is_none() {
            if now() < self.next_try {
                return;
            }
            self.next_try = now() + RETRY;
            let Ok(s) = UnixStream::connect(&path) else { return };
            let _ = s.set_write_timeout(Some(Duration::from_secs(2)));
            self.s = Some(s);
            self.buf.clear();
            self.linked = false;
            self.reported = None;
            log("imc: connected, sending our version");
            self.send(MSG_VERNO_REQ, &VERNO.to_le_bytes());
        }
        if self.linked {
            self.report(if registered { Reg::Registered } else { Reg::Unregistered });
        }
    }

    pub fn report(&mut self, state: Reg) {
        if !self.linked || self.reported == Some(state) {
            return;
        }
        // the normal account as it is, the emergency one never registered
        for (acct, st) in [(0u8, state), (1, Reg::Unregistered)] {
            let rat = self.rat.get(&acct).copied().unwrap_or(RAT_UNSPEC);
            self.send(MSG_REG_STATE, &reg_body(acct, st, rat));
        }
        if self.s.is_some() {
            log(&format!("imc: registration reported: {state:?}"));
            self.reported = Some(state);
            self.changed = true;
        }
    }

    fn send(&mut self, id: u32, body: &[u8]) {
        let f = frame(id, self.seq, 0, body);
        self.seq = self.seq.wrapping_add(1);
        let mut out = (f.len() as u32).to_le_bytes().to_vec();
        out.extend_from_slice(&f);
        if let Some(s) = self.s.as_mut() {
            if let Err(e) = s.write_all(&out) {
                log(&format!("imc: {e}"));
                self.drop_link();
            }
        }
    }

    fn drop_link(&mut self) {
        self.s = None;
        self.linked = false;
        self.reported = None;
        self.next_try = now() + RETRY;
    }

    pub fn on_readable(&mut self) {
        let mut b = [0u8; 8192];
        let n = self.s.as_mut().and_then(|s| s.read(&mut b).ok()).unwrap_or(0);
        if n == 0 {
            log("imc: the link closed");
            self.drop_link();
            return;
        }
        self.buf.extend_from_slice(&b[..n]);
        while self.buf.len() >= 4 {
            let len = u32::from_le_bytes(self.buf[..4].try_into().unwrap()) as usize;
            if self.buf.len() < 4 + len {
                break;
            }
            let f: Vec<u8> = self.buf.drain(..4 + len).skip(4).collect();
            self.handle(&f);
        }
    }

    fn handle(&mut self, f: &[u8]) {
        let Some((id, dest, _sim, body)) = parse(f) else {
            log(&format!("imc < {} bytes, no header", f.len()));
            return;
        };
        let w = |i: usize| body.get(i..i + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()));
        match id {
            MSG_VERNO_IND => {
                let (sv, mv) = (w(0).unwrap_or(0), w(4).unwrap_or(0));
                if (sv, mv) == (VERNO, MSGID_VERNO) {
                    log(&format!("imc: the modem's version matches ({sv:#x}, {mv}): linked"));
                    self.linked = true;
                    self.report(Reg::Unregistered); // as volte_imcb starts; tick() sends the real one
                } else {
                    log(&format!("imc: the modem's version is {sv:#x}, {mv}, ours {VERNO:#x}, {MSGID_VERNO}: not used"));
                    self.send(MSG_DISABLE, &0u32.to_le_bytes());
                    self.path = None; // don't try again
                    self.drop_link();
                }
            }
            MSG_RAT_CHANGE if body.len() >= 2 => {
                if self.rat.insert(body[0], body[1]) != Some(body[1]) {
                    log(&format!("imc: account {} on radio access type {}", body[0], body[1]));
                    self.reported = None; // tell it again with the type
                }
            }
            _ => log(&format!("imc < id {id} dest {dest} len {}", body.len())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    #[test]
    fn frame_layout() {
        let f = frame(MSG_REG_STATE, 7, 0, &reg_body(0, Reg::Registered, 0x80));
        assert_eq!(f.len(), 0xd80);
        assert_eq!(&f[0..4], &100_026u32.to_le_bytes());
        assert_eq!((f[4], f[5], f[6], f[7]), (7, 0, 2, 0));
        assert_eq!(&f[16..20], &32u32.to_le_bytes());
        assert_eq!((f[64], f[65]), (0, 2));
        assert_eq!(&f[68..72], &200u32.to_le_bytes());
        assert_eq!(f[64 + 0xc], 0x80);
        let (id, dest, sim, body) = parse(&f).unwrap();
        assert_eq!((id, dest, sim, body.len()), (100_026, 2, 0, 32));
        assert!(parse(&f[..40]).is_none());
        assert_eq!(&reg_body(1, Reg::Unregistered, 3)[..8], &[1, 0, 0, 0, 0, 0, 0, 0]);
    }

    fn read_frame(c: &mut UnixStream) -> Vec<u8> {
        let mut l = [0u8; 4];
        c.read_exact(&mut l).unwrap();
        let mut f = vec![0u8; u32::from_le_bytes(l) as usize];
        c.read_exact(&mut f).unwrap();
        f
    }

    fn write_frame(c: &mut UnixStream, f: &[u8]) {
        let mut out = (f.len() as u32).to_le_bytes().to_vec();
        out.extend_from_slice(f);
        c.write_all(&out).unwrap();
    }

    #[test]
    fn link_and_report() {
        let dir = std::env::temp_dir().join(format!("titan-imc-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("imc.sock");
        let _ = std::fs::remove_file(&path);
        let l = UnixListener::bind(&path).unwrap();
        let mut imc = Imc::new(Some(path.to_str().unwrap()));
        imc.tick(true);
        let (mut m, _) = l.accept().unwrap();
        // our version first, and nothing reported before the modem's answer
        let f = read_frame(&mut m);
        let (id, _, _, body) = parse(&f).unwrap();
        assert_eq!((id, body), (MSG_VERNO_REQ, &0x79u32.to_le_bytes()[..]));
        assert_eq!(imc.state(), "connecting");
        let mut v = 0x79u32.to_le_bytes().to_vec();
        v.extend_from_slice(&1u32.to_le_bytes());
        write_frame(&mut m, &frame(MSG_VERNO_IND, 0, 0, &v));
        imc.on_readable();
        assert_eq!(imc.state(), "linked");
        // unregistered for both accounts, as volte_imcb starts
        for acct in [0, 1] {
            let f = read_frame(&mut m);
            let (id, _, _, b) = parse(&f).unwrap();
            assert_eq!((id, b[0], b[1]), (MSG_REG_STATE, acct, 0));
        }
        imc.tick(true);
        let f = read_frame(&mut m);
        let (_, _, _, b) = parse(&f).unwrap();
        assert_eq!((b[0], b[1], b[0xc]), (0, 2, 0x80));
        let _ = read_frame(&mut m); // the emergency account
        assert!(imc.changed);
        // the radio access type: reported again with it; then nothing new until a change
        write_frame(&mut m, &frame(MSG_RAT_CHANGE, 1, 0, &[0, 3]));
        imc.on_readable();
        imc.tick(true);
        let f = read_frame(&mut m);
        let (_, _, _, b) = parse(&f).unwrap();
        assert_eq!((b[1], b[0xc]), (2, 3));
        let _ = read_frame(&mut m);
        m.set_nonblocking(true).unwrap();
        imc.tick(true);
        let mut x = [0u8; 4];
        assert!(m.read(&mut x).is_err()); // WouldBlock: nothing sent
        m.set_nonblocking(false).unwrap();
        imc.tick(false);
        let f = read_frame(&mut m);
        assert_eq!(parse(&f).unwrap().3[1], 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn version_mismatch_disables() {
        let dir = std::env::temp_dir().join(format!("titan-imc-test2-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("imc.sock");
        let _ = std::fs::remove_file(&path);
        let l = UnixListener::bind(&path).unwrap();
        let mut imc = Imc::new(Some(path.to_str().unwrap()));
        imc.tick(false);
        let (mut m, _) = l.accept().unwrap();
        let _ = read_frame(&mut m);
        let mut v = 0x7au32.to_le_bytes().to_vec();
        v.extend_from_slice(&1u32.to_le_bytes());
        write_frame(&mut m, &frame(MSG_VERNO_IND, 0, 0, &v));
        imc.on_readable();
        let f = read_frame(&mut m);
        assert_eq!(parse(&f).unwrap().0, MSG_DISABLE);
        assert_eq!(imc.state(), "off");
        imc.tick(true); // never again
        assert_eq!(imc.state(), "off");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
