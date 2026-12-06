//! fido-bridge: NFC security keys for the browser (docs/nfc.md, "Security keys").
//!
//! Chromium on Linux speaks to security keys over USB HID only. This bridge creates a virtual
//! FIDO HID device (/dev/uhid) and relays what the browser sends it to a key held against the
//! phone's back, over ISO-DEP: CTAPHID_CBOR as NFCCTAP_MSG APDUs (CTAP 2), CTAPHID_MSG as the
//! U2F APDU itself (CTAP 1). The key does every bit of the cryptography and its own checks; the
//! browser hashes the site's identity into each request. The bridge only carries bytes, logs
//! nothing of what they hold, and keeps nothing.
//!
//! The NFC controller is opened when a request comes and closed after a few idle seconds (the
//! driver powers it down when closed, and lets one program at a time have it); the bridge itself
//! exits after 30 idle seconds, and titan-fido-nfc.path starts it again on demand. While no key is in the field the browser gets CTAPHID keepalives
//! ("touch needed"), so its own prompt stays up; a CANCEL from it ends the wait.

use crate::rf::{self, Tag, PROTO_ISO_DEP};
use crate::Ctrl;
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

// ---- CTAPHID (CTAP 2.1, section 11.2) ----

const PKT: usize = 64;
const INIT_DATA: usize = PKT - 7;
const CONT_DATA: usize = PKT - 5;
const MAX_MSG: usize = INIT_DATA + 128 * CONT_DATA;
const BROADCAST: u32 = 0xFFFF_FFFF;

const CMD_PING: u8 = 0x01;
const CMD_MSG: u8 = 0x03;
const CMD_LOCK: u8 = 0x04;
const CMD_INIT: u8 = 0x06;
const CMD_WINK: u8 = 0x08;
const CMD_CBOR: u8 = 0x10;
const CMD_CANCEL: u8 = 0x11;
const CMD_KEEPALIVE: u8 = 0x3B;
const CMD_ERROR: u8 = 0x3F;

const ERR_INVALID_CMD: u8 = 0x01;
const ERR_INVALID_LEN: u8 = 0x03;
const ERR_INVALID_SEQ: u8 = 0x04;
const ERR_CHANNEL_BUSY: u8 = 0x06;
const ERR_INVALID_CHANNEL: u8 = 0x0B;

const KEEPALIVE_PROCESSING: u8 = 1;
const KEEPALIVE_UPNEEDED: u8 = 2;

// CTAP 2 status codes the bridge answers with itself
const CTAP1_ERR_INVALID_COMMAND: u8 = 0x01;
const CTAP2_ERR_KEEPALIVE_CANCEL: u8 = 0x2D;
const CTAP2_ERR_USER_ACTION_TIMEOUT: u8 = 0x2F;
const CTAP1_ERR_OTHER: u8 = 0x7F;

/// a key must come within this long of a request
const WAIT_KEY: Duration = Duration::from_secs(60);
/// the controller is closed after this long without a request
const IDLE: Duration = Duration::from_secs(5);
/// the bridge itself (and its virtual key) goes after this long without a request; the
/// titan-fido-nfc.path unit starts it again when /run/titan-fido-nfc/wake is written (the
/// WebKit layer does that when a site asks for a passkey)
const EXIT_IDLE: Duration = Duration::from_secs(30);
/// how often keepalives go out while waiting (CTAP: at most 100 ms apart)
const TICK: Duration = Duration::from_millis(100);
/// a U2F (CTAP 1) request without a key answers "presence needed" after this long: the
/// browser asks again, as U2F expects
const U2F_WAIT: Duration = Duration::from_millis(400);

/// 64-byte reports for one message (CTAPHID framing)
pub fn frames(cid: u32, cmd: u8, data: &[u8]) -> Vec<[u8; PKT]> {
    let mut out = Vec::new();
    let mut p = [0u8; PKT];
    p[..4].copy_from_slice(&cid.to_be_bytes());
    p[4] = 0x80 | cmd;
    p[5..7].copy_from_slice(&(data.len() as u16).to_be_bytes());
    let n = data.len().min(INIT_DATA);
    p[7..7 + n].copy_from_slice(&data[..n]);
    out.push(p);
    for (seq, chunk) in data[n..].chunks(CONT_DATA).enumerate() {
        let mut p = [0u8; PKT];
        p[..4].copy_from_slice(&cid.to_be_bytes());
        p[4] = seq as u8;
        p[5..5 + chunk.len()].copy_from_slice(chunk);
        out.push(p);
    }
    out
}

/// a message coming in, report by report
struct Partial {
    cmd: u8,
    need: usize,
    data: Vec<u8>,
    seq: u8,
}

/// what one report did to the message being put together
#[derive(Debug, PartialEq)]
pub enum Fed {
    /// more reports to come
    More,
    /// a whole message: (channel, command, data)
    Done(u32, u8, Vec<u8>),
    /// a framing error to answer on this channel
    Error(u32, u8),
}

#[derive(Default)]
pub struct Assembler {
    partial: HashMap<u32, Partial>,
}

impl Assembler {
    pub fn feed(&mut self, r: &[u8]) -> Fed {
        if r.len() < PKT {
            return Fed::More;
        }
        let cid = u32::from_be_bytes([r[0], r[1], r[2], r[3]]);
        if cid == 0 {
            return Fed::Error(cid, ERR_INVALID_CHANNEL);
        }
        if r[4] & 0x80 != 0 {
            let cmd = r[4] & 0x7F;
            let need = u16::from_be_bytes([r[5], r[6]]) as usize;
            if self.partial.contains_key(&cid) && cmd != CMD_INIT {
                self.partial.remove(&cid);
                return Fed::Error(cid, ERR_INVALID_SEQ);
            }
            self.partial.remove(&cid);
            if need > MAX_MSG {
                return Fed::Error(cid, ERR_INVALID_LEN);
            }
            let n = need.min(INIT_DATA);
            let data = r[7..7 + n].to_vec();
            if n == need {
                return Fed::Done(cid, cmd, data);
            }
            self.partial.insert(cid, Partial { cmd, need, data, seq: 0 });
            return Fed::More;
        }
        let Some(p) = self.partial.get_mut(&cid) else {
            return Fed::More; // a stray continuation: ignored, as the spec allows
        };
        if r[4] != p.seq {
            self.partial.remove(&cid);
            return Fed::Error(cid, ERR_INVALID_SEQ);
        }
        p.seq += 1;
        let n = (p.need - p.data.len()).min(CONT_DATA);
        p.data.extend_from_slice(&r[5..5 + n]);
        if p.data.len() == p.need {
            let p = self.partial.remove(&cid).unwrap();
            return Fed::Done(cid, p.cmd, p.data);
        }
        Fed::More
    }
}

// ---- ISO 7816 / NFCCTAP (CTAP 2.1, section 11.3) ----

const FIDO_AID: [u8; 8] = [0xA0, 0x00, 0x00, 0x06, 0x47, 0x2F, 0x00, 0x01];

#[derive(Debug, PartialEq)]
pub enum CardErr {
    /// the key left the field (or stopped answering): wait for it again
    Gone,
    /// the request was cancelled
    Cancelled,
}

/// one APDU to the key and its answer (data and status word)
pub trait Card {
    fn transmit(&mut self, apdu: &[u8]) -> Result<Vec<u8>, CardErr>;
}

fn sw(r: &[u8]) -> (u8, u8) {
    match r.len() {
        n if n >= 2 => (r[n - 2], r[n - 1]),
        _ => (0x6F, 0x00),
    }
}

/// Send a command, chained in 255-byte blocks (CLA bit 0x10 on all but the last), with Le 00,
/// and gather the answer: 61xx asks for GET RESPONSE. Returns data and the final status word.
/// `processing`: called on 9100 (NFCCTAP: still working) before asking again; it returns false
/// to give up (cancel).
pub fn command(
    card: &mut impl Card,
    cla: u8,
    ins: u8,
    p1: u8,
    p2: u8,
    body: &[u8],
    processing: &mut dyn FnMut() -> bool,
) -> Result<(Vec<u8>, (u8, u8)), CardErr> {
    let blocks: Vec<&[u8]> = if body.is_empty() { vec![&[][..]] } else { body.chunks(255).collect() };
    let mut r = Vec::new();
    for (i, b) in blocks.iter().enumerate() {
        let last = i + 1 == blocks.len();
        let mut apdu = vec![if last { cla } else { cla | 0x10 }, ins, p1, p2];
        if !b.is_empty() {
            apdu.push(b.len() as u8);
            apdu.extend_from_slice(b);
        }
        if last {
            apdu.push(0x00);
        }
        r = card.transmit(&apdu)?;
        let s = sw(&r);
        if !last && s != (0x90, 0x00) {
            return Ok((Vec::new(), s));
        }
    }
    let mut data = Vec::new();
    loop {
        let s = sw(&r);
        data.extend_from_slice(&r[..r.len().saturating_sub(2)]);
        match s {
            (0x61, n) => r = card.transmit(&[0x00, 0xC0, 0x00, 0x00, n])?,
            (0x91, 0x00) if ins == 0x10 || ins == 0x11 => {
                // NFCCTAP: the authenticator is still at it (user presence and the like)
                data.clear();
                if !processing() {
                    return Err(CardErr::Cancelled);
                }
                std::thread::sleep(TICK);
                r = card.transmit(&[0x80, 0x11, 0x00, 0x00, 0x00])?;
            }
            _ => return Ok((data, s)),
        }
    }
}

/// SELECT the FIDO applet: its version string ("FIDO_2_0" or "U2F_V2"), or None if the card
/// has no FIDO applet
pub fn select(card: &mut impl Card) -> Result<Option<String>, CardErr> {
    let (data, s) = command(card, 0x00, 0xA4, 0x04, 0x00, &FIDO_AID, &mut || true)?;
    Ok((s == (0x90, 0x00)).then(|| String::from_utf8_lossy(&data).into_owned()))
}

/// A CTAP 2 request (CTAPHID_CBOR's data: command byte and CBOR) as NFCCTAP_MSG; the answer is
/// CTAPHID_CBOR's (status byte and CBOR)
pub fn ctap2(card: &mut impl Card, req: &[u8], processing: &mut dyn FnMut() -> bool) -> Result<Vec<u8>, CardErr> {
    let (data, s) = command(card, 0x80, 0x10, 0x00, 0x00, req, processing)?;
    Ok(match s {
        (0x90, 0x00) if !data.is_empty() => data,
        // no NFCCTAP_MSG: a U2F-only key (the applet's "U2F_V2" says only that U2F is there;
        // keys like the YubiKey 5 say it and speak CTAP 2 too): the client falls back to U2F
        (0x6D, 0x00) | (0x6E, 0x00) => vec![CTAP1_ERR_INVALID_COMMAND],
        _ => vec![CTAP1_ERR_OTHER],
    })
}

/// A U2F request (CTAPHID_MSG's data: an APDU, extended length as U2F HID sends it, or short)
/// sent as a short APDU; the answer is data and status word, as U2F HID returns it
pub fn ctap1(card: &mut impl Card, apdu: &[u8]) -> Result<Vec<u8>, CardErr> {
    if apdu.len() < 4 {
        return Ok(vec![0x67, 0x00]);
    }
    let (cla, ins, p1, p2) = (apdu[0], apdu[1], apdu[2], apdu[3]);
    let rest = &apdu[4..];
    let body: &[u8] = if rest.len() >= 3 && rest[0] == 0 {
        // extended: 00 Lc(2) data [Le(2)]
        let lc = u16::from_be_bytes([rest[1], rest[2]]) as usize;
        match rest.get(3..3 + lc) {
            Some(b) => b,
            None => return Ok(vec![0x67, 0x00]),
        }
    } else if rest.len() > 1 {
        // short: Lc data [Le]
        let lc = rest[0] as usize;
        match rest.get(1..1 + lc) {
            Some(b) => b,
            None => return Ok(vec![0x67, 0x00]),
        }
    } else {
        &[]
    };
    let (mut data, s) = command(card, cla, ins, p1, p2, body, &mut || true)?;
    data.extend_from_slice(&[s.0, s.1]);
    Ok(data)
}

// ---- the NFC side ----

/// the controller while requests come, and the key in its field
struct Session {
    ctrl: Ctrl,
    tag: Option<Tag>,
    /// the FIDO applet's version, once selected on this tag
    applet: Option<String>,
}

impl Session {
    fn open() -> Result<Session, String> {
        let mut ctrl = crate::init()?;
        rf::start_polling(&mut ctrl)?;
        Ok(Session { ctrl, tag: None, applet: None })
    }

    /// the key went: back to discovery
    fn lost(&mut self) {
        self.tag = None;
        self.applet = None;
        rf::resume_discovery(&mut self.ctrl);
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = rf::stop(&mut self.ctrl);
    }
}

/// the key on the RF connection
struct NfcCard<'a> {
    s: &'a mut Session,
}

impl Card for NfcCard<'_> {
    fn transmit(&mut self, apdu: &[u8]) -> Result<Vec<u8>, CardErr> {
        let tag = self.s.tag.clone().ok_or(CardErr::Gone)?;
        rf::exchange(&mut self.s.ctrl, &tag, apdu, Duration::from_secs(5)).map_err(|_| CardErr::Gone)
    }
}

/// a request for the key
struct Job {
    cid: u32,
    cmd: u8,
    data: Vec<u8>,
}

/// what both threads share: the device (for answers), the channel at work, its cancel flag
struct Shared {
    dev: File,
    busy: Mutex<Option<u32>>,
    cancel: AtomicBool,
    /// the last request (or answer)
    last: Mutex<Instant>,
}

impl Shared {
    fn reply(&self, cid: u32, cmd: u8, data: &[u8]) {
        for f in frames(cid, cmd, data) {
            if let Err(e) = (&self.dev).write_all(&input_event(&f)) {
                eprintln!("titan-nfc fido: uhid write: {e}");
                return;
            }
        }
    }
}

/// the worker: one request at a time, the controller kept open between them
fn worker(sh: Arc<Shared>, rx: mpsc::Receiver<Job>) {
    let mut session: Option<Session> = None;
    loop {
        let job = match rx.recv_timeout(IDLE) {
            Ok(j) => j,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if session.take().is_some() {
                    eprintln!("titan-nfc fido: idle, NFC off");
                }
                continue;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        };
        let answer = handle(&sh, &mut session, &job);
        sh.reply(job.cid, job.cmd, &answer);
        *sh.last.lock().unwrap() = Instant::now();
        *sh.busy.lock().unwrap() = None;
    }
}

/// one request: wait for a key (keepalives meanwhile), select its applet, relay
fn handle(sh: &Shared, session: &mut Option<Session>, job: &Job) -> Vec<u8> {
    let cbor = job.cmd == CMD_CBOR;
    let start = Instant::now();
    let keepalive = |status: u8| sh.reply(job.cid, CMD_KEEPALIVE, &[status]);
    let fail = |status: u8| if cbor { vec![status] } else { vec![0x69, 0x85] };
    let mut last_ka = Instant::now() - TICK;
    loop {
        if sh.cancel.swap(false, Ordering::SeqCst) {
            eprintln!("titan-nfc fido: cancelled");
            return fail(CTAP2_ERR_KEEPALIVE_CANCEL);
        }
        let waited = start.elapsed();
        if waited > WAIT_KEY || (!cbor && waited > U2F_WAIT && session.as_ref().is_none_or(|s| s.tag.is_none())) {
            return fail(CTAP2_ERR_USER_ACTION_TIMEOUT);
        }
        if last_ka.elapsed() >= TICK && cbor {
            keepalive(KEEPALIVE_UPNEEDED);
            last_ka = Instant::now();
        }
        // the controller (another NFC program may have it: try again shortly)
        if session.is_none() {
            match Session::open() {
                Ok(s) => *session = Some(s),
                Err(e) => {
                    eprintln!("titan-nfc fido: NFC: {e}");
                    std::thread::sleep(Duration::from_millis(500));
                    continue;
                }
            }
        }
        let s = session.as_mut().unwrap();
        // a key in the field
        if s.tag.is_none() {
            match rf::wait_tag(&mut s.ctrl, TICK) {
                Ok(Some(t)) if t.protocol == PROTO_ISO_DEP => s.tag = Some(t),
                Ok(Some(_)) => s.lost(), // not a security key: keep looking
                Ok(None) => {}
                Err(e) => {
                    eprintln!("titan-nfc fido: NFC: {e}");
                    *session = None;
                }
            }
            continue;
        }
        if s.applet.is_none() {
            match select(&mut NfcCard { s }) {
                Ok(Some(v)) => {
                    eprintln!("titan-nfc fido: key in the field ({v})");
                    s.applet = Some(v);
                }
                Ok(None) | Err(_) => {
                    s.lost(); // no FIDO applet (a bank card, a transit card): ignored
                    continue;
                }
            }
        }
        let mut processing = || {
            if sh.cancel.load(Ordering::SeqCst) {
                return false;
            }
            keepalive(KEEPALIVE_PROCESSING);
            true
        };
        let r = if cbor { ctap2(&mut NfcCard { s }, &job.data, &mut processing) } else { ctap1(&mut NfcCard { s }, &job.data) };
        match r {
            Ok(answer) => return answer,
            Err(CardErr::Cancelled) => {
                sh.cancel.store(false, Ordering::SeqCst);
                return fail(CTAP2_ERR_KEEPALIVE_CANCEL);
            }
            Err(CardErr::Gone) => {
                eprintln!("titan-nfc fido: the key left before answering: waiting for it again");
                s.lost();
            }
        }
    }
}

// ---- uhid ----

const UHID_DESTROY: u32 = 1;
const UHID_OUTPUT: u32 = 6;
const UHID_GET_REPORT: u32 = 9;
const UHID_GET_REPORT_REPLY: u32 = 10;
const UHID_CREATE2: u32 = 11;
const UHID_INPUT2: u32 = 12;
const UHID_SET_REPORT: u32 = 13;
const UHID_SET_REPORT_REPLY: u32 = 14;
/// sizeof(struct uhid_event): the type and the largest member, uhid_create2_req
const EVENT_SIZE: usize = 4 + 128 + 64 + 64 + 2 + 2 + 4 + 4 + 4 + 4 + 4096;
const BUS_USB: u16 = 0x03;
/// pid.codes' vendor ID, and a product ID it sets aside for private use
const VENDOR: u32 = 0x1209;
const PRODUCT: u32 = 0x0001;

/// a FIDO authenticator: usage page 0xF1D0, usage CTAPHID, 64-byte input and output reports
const REPORT_DESCRIPTOR: [u8; 34] = [
    0x06, 0xD0, 0xF1, // Usage Page (FIDO Alliance)
    0x09, 0x01, // Usage (CTAPHID)
    0xA1, 0x01, // Collection (Application)
    0x09, 0x20, //   Usage (Input Report Data)
    0x15, 0x00, //   Logical Minimum (0)
    0x26, 0xFF, 0x00, //   Logical Maximum (255)
    0x75, 0x08, //   Report Size (8)
    0x95, 0x40, //   Report Count (64)
    0x81, 0x02, //   Input (Data, Var, Abs)
    0x09, 0x21, //   Usage (Output Report Data)
    0x15, 0x00, //   Logical Minimum (0)
    0x26, 0xFF, 0x00, //   Logical Maximum (255)
    0x75, 0x08, //   Report Size (8)
    0x95, 0x40, //   Report Count (64)
    0x91, 0x02, //   Output (Data, Var, Abs)
    0xC0, // End Collection
];

fn create_event() -> Vec<u8> {
    let mut e = vec![0u8; EVENT_SIZE];
    e[..4].copy_from_slice(&UHID_CREATE2.to_ne_bytes());
    let mut o = 4;
    let name = b"Titan Pocket NFC security key";
    e[o..o + name.len()].copy_from_slice(name);
    o += 128;
    let phys = b"titan-nfc";
    e[o..o + phys.len()].copy_from_slice(phys);
    o += 64 + 64; // phys, uniq
    e[o..o + 2].copy_from_slice(&(REPORT_DESCRIPTOR.len() as u16).to_ne_bytes());
    e[o + 2..o + 4].copy_from_slice(&BUS_USB.to_ne_bytes());
    e[o + 4..o + 8].copy_from_slice(&VENDOR.to_ne_bytes());
    e[o + 8..o + 12].copy_from_slice(&PRODUCT.to_ne_bytes());
    // version, country: 0
    o += 20;
    e[o..o + REPORT_DESCRIPTOR.len()].copy_from_slice(&REPORT_DESCRIPTOR);
    e
}

/// UHID_INPUT2: one report to the browser
fn input_event(report: &[u8; PKT]) -> Vec<u8> {
    let mut e = Vec::with_capacity(4 + 2 + PKT);
    e.extend_from_slice(&UHID_INPUT2.to_ne_bytes());
    e.extend_from_slice(&(PKT as u16).to_ne_bytes());
    e.extend_from_slice(report);
    e
}

/// UHID_OUTPUT's report: 64 bytes, after the report number 0 when hidraw passes it on
fn output_report(ev: &[u8]) -> Option<Vec<u8>> {
    // struct uhid_output_req { u8 data[4096]; u16 size; u8 rtype; }
    let data = ev.get(4..4 + 4096)?;
    let size = u16::from_ne_bytes([*ev.get(4 + 4096)?, *ev.get(4 + 4097)?]) as usize;
    let d = data.get(..size.min(4096))?;
    Some(if d.len() == PKT + 1 && d[0] == 0 { d[1..].to_vec() } else { d.to_vec() })
}

/// `titan-nfc fido-bridge`: run until killed (the device goes with the program)
pub fn run() -> Result<(), String> {
    let dev = OpenOptions::new().read(true).write(true).open("/dev/uhid").map_err(|e| format!("/dev/uhid: {e}"))?;
    (&dev).write_all(&create_event()).map_err(|e| format!("uhid create: {e}"))?;
    eprintln!("titan-nfc fido: virtual security key up; NFC opens on request");
    let sh = Arc::new(Shared { dev, busy: Mutex::new(None), cancel: AtomicBool::new(false), last: Mutex::new(Instant::now()) });
    // idle: go (the device goes with the program; the path unit brings both back)
    let idle = sh.clone();
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(1));
        if idle.busy.lock().unwrap().is_none() && idle.last.lock().unwrap().elapsed() > EXIT_IDLE {
            eprintln!("titan-nfc fido: idle {} s, exiting until needed", EXIT_IDLE.as_secs());
            std::process::exit(0);
        }
    });
    let (tx, rx) = mpsc::channel();
    let w = sh.clone();
    std::thread::spawn(move || worker(w, rx));
    let mut asm = Assembler::default();
    let mut next_cid: u32 = 1;
    let mut buf = vec![0u8; EVENT_SIZE];
    loop {
        let n = (&sh.dev).read(&mut buf).map_err(|e| format!("uhid read: {e}"))?;
        if n < 4 {
            continue;
        }
        let ev = &buf[..n];
        match u32::from_ne_bytes([ev[0], ev[1], ev[2], ev[3]]) {
            UHID_OUTPUT => {
                *sh.last.lock().unwrap() = Instant::now();
                let Some(report) = output_report(ev) else { continue };
                match asm.feed(&report) {
                    Fed::More => {}
                    Fed::Error(cid, e) => sh.reply(cid, CMD_ERROR, &[e]),
                    Fed::Done(cid, cmd, data) => {
                        dispatch(&sh, &tx, &mut next_cid, cid, cmd, data);
                    }
                }
            }
            // no feature reports: answer at once, so nobody waits on the kernel's time-out
            UHID_GET_REPORT if n >= 8 => {
                let mut r = Vec::from(UHID_GET_REPORT_REPLY.to_ne_bytes());
                r.extend_from_slice(&ev[4..8]); // id
                r.extend_from_slice(&5u16.to_ne_bytes()); // err: EIO
                r.extend_from_slice(&0u16.to_ne_bytes()); // size
                let _ = (&sh.dev).write_all(&r);
            }
            UHID_SET_REPORT if n >= 8 => {
                let mut r = Vec::from(UHID_SET_REPORT_REPLY.to_ne_bytes());
                r.extend_from_slice(&ev[4..8]);
                r.extend_from_slice(&5u16.to_ne_bytes());
                let _ = (&sh.dev).write_all(&r);
            }
            _ => {} // START, STOP, OPEN, CLOSE
        }
    }
}

/// a whole message from the browser: answered here, or handed to the worker
fn dispatch(sh: &Shared, tx: &mpsc::Sender<Job>, next_cid: &mut u32, cid: u32, cmd: u8, data: Vec<u8>) {
    match cmd {
        CMD_INIT => {
            if data.len() != 8 {
                return sh.reply(cid, CMD_ERROR, &[ERR_INVALID_LEN]);
            }
            let new = if cid == BROADCAST {
                let c = *next_cid;
                *next_cid = if c >= 0xFFFF_FFFE { 1 } else { c + 1 };
                c
            } else {
                cid // resynchronisation: the same channel
            };
            let mut r = data.clone();
            r.extend_from_slice(&new.to_be_bytes());
            // CTAPHID protocol 2, device version 1.0.0, capabilities: WINK | CBOR
            r.extend_from_slice(&[2, 1, 0, 0, 0x01 | 0x04]);
            sh.reply(cid, CMD_INIT, &r);
        }
        _ if cid == BROADCAST => sh.reply(cid, CMD_ERROR, &[ERR_INVALID_CHANNEL]),
        CMD_PING => sh.reply(cid, CMD_PING, &data),
        CMD_WINK | CMD_LOCK => sh.reply(cid, cmd, &[]),
        CMD_CANCEL => {
            if *sh.busy.lock().unwrap() == Some(cid) {
                sh.cancel.store(true, Ordering::SeqCst);
            }
        }
        CMD_CBOR | CMD_MSG => {
            let mut busy = sh.busy.lock().unwrap();
            if busy.is_some() {
                return sh.reply(cid, CMD_ERROR, &[ERR_CHANNEL_BUSY]);
            }
            if data.is_empty() {
                return sh.reply(cid, CMD_ERROR, &[ERR_INVALID_LEN]);
            }
            *busy = Some(cid);
            sh.cancel.store(false, Ordering::SeqCst);
            let _ = tx.send(Job { cid, cmd, data });
        }
        _ => sh.reply(cid, CMD_ERROR, &[ERR_INVALID_CMD]),
    }
}

/// the device goes when the program ends (closing /dev/uhid destroys it); UHID_DESTROY for
/// completeness if a caller wants it earlier
#[allow(dead_code)]
fn destroy(dev: &File) {
    let _ = (&*dev).write_all(&UHID_DESTROY.to_ne_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    /// a key answering from a script: (expected APDU, answer)
    struct Script(Vec<(Vec<u8>, Vec<u8>)>);
    impl Card for Script {
        fn transmit(&mut self, apdu: &[u8]) -> Result<Vec<u8>, CardErr> {
            if self.0.is_empty() {
                return Err(CardErr::Gone);
            }
            let (want, answer) = self.0.remove(0);
            assert_eq!(apdu, &want[..], "APDU");
            Ok(answer)
        }
    }

    #[test]
    fn hid_framing_round_trip() {
        let data: Vec<u8> = (0..300u32).map(|i| i as u8).collect();
        let f = frames(0x01020304, CMD_CBOR, &data);
        assert_eq!(f.len(), 1 + (300usize - 57).div_ceil(59));
        let mut a = Assembler::default();
        for (i, p) in f.iter().enumerate() {
            let r = a.feed(p);
            if i + 1 < f.len() {
                assert_eq!(r, Fed::More);
            } else {
                assert_eq!(r, Fed::Done(0x01020304, CMD_CBOR, data.clone()));
            }
        }
        // a continuation out of order
        let mut a = Assembler::default();
        assert_eq!(a.feed(&f[0]), Fed::More);
        assert_eq!(a.feed(&f[2]), Fed::Error(0x01020304, ERR_INVALID_SEQ));
        // too long
        let mut p = [0u8; 64];
        p[..4].copy_from_slice(&5u32.to_be_bytes());
        p[4] = 0x90;
        p[5..7].copy_from_slice(&8000u16.to_be_bytes());
        assert_eq!(Assembler::default().feed(&p), Fed::Error(5, ERR_INVALID_LEN));
        // channel 0 is never valid
        assert_eq!(Assembler::default().feed(&[0u8; 64]), Fed::Error(0, ERR_INVALID_CHANNEL));
    }

    #[test]
    fn select_and_ctap2_with_chaining_and_get_response() {
        let mut sel = vec![0x00, 0xA4, 0x04, 0x00, 0x08];
        sel.extend_from_slice(&FIDO_AID);
        sel.push(0x00);
        let req: Vec<u8> = (0..300u32).map(|i| i as u8).collect();
        let mut first = vec![0x90, 0x10, 0x00, 0x00, 255];
        first.extend_from_slice(&req[..255]);
        let mut second = vec![0x80, 0x10, 0x00, 0x00, 45];
        second.extend_from_slice(&req[255..]);
        second.push(0x00);
        let mut card = Script(vec![
            (sel, b"FIDO_2_0\x90\x00".to_vec()),
            (first, vec![0x90, 0x00]),
            (second, vec![0x91, 0x00]), // still working
            (vec![0x80, 0x11, 0x00, 0x00, 0x00], vec![0x00, 0xA1, 0x61, 0x02]), // 61 02: two more
            (vec![0x00, 0xC0, 0x00, 0x00, 0x02], vec![0x01, 0x02, 0x90, 0x00]),
        ]);
        assert_eq!(select(&mut card).unwrap().as_deref(), Some("FIDO_2_0"));
        let mut kas = 0;
        let r = ctap2(&mut card, &req, &mut || {
            kas += 1;
            true
        })
        .unwrap();
        assert_eq!(r, vec![0x00, 0xA1, 0x01, 0x02]);
        assert_eq!(kas, 1);
        assert!(card.0.is_empty());
    }

    #[test]
    fn cancel_during_processing_and_card_errors() {
        let mut card = Script(vec![(vec![0x80, 0x10, 0x00, 0x00, 0x01, 0x04, 0x00], vec![0x91, 0x00])]);
        assert_eq!(ctap2(&mut card, &[0x04], &mut || false), Err(CardErr::Cancelled));
        // no NFCCTAP_MSG (a U2F-only key): "invalid command", so the client falls back to U2F
        let mut card = Script(vec![(vec![0x80, 0x10, 0x00, 0x00, 0x01, 0x04, 0x00], vec![0x6D, 0x00])]);
        assert_eq!(ctap2(&mut card, &[0x04], &mut || true), Ok(vec![CTAP1_ERR_INVALID_COMMAND]));
        // any other failing status word: CTAP1_ERR_OTHER
        let mut card = Script(vec![(vec![0x80, 0x10, 0x00, 0x00, 0x01, 0x04, 0x00], vec![0x6F, 0x00])]);
        assert_eq!(ctap2(&mut card, &[0x04], &mut || true), Ok(vec![CTAP1_ERR_OTHER]));
        // no FIDO applet
        let mut sel = vec![0x00, 0xA4, 0x04, 0x00, 0x08];
        sel.extend_from_slice(&FIDO_AID);
        sel.push(0x00);
        let mut card = Script(vec![(sel, vec![0x6A, 0x82])]);
        assert_eq!(select(&mut card), Ok(None));
        // the key leaves
        assert_eq!(ctap2(&mut Script(vec![]), &[0x04], &mut || true), Err(CardErr::Gone));
    }

    #[test]
    fn u2f_extended_apdu_goes_short() {
        // U2F_AUTHENTICATE, extended Lc = 3, Le 0000
        let apdu = [0x00, 0x02, 0x03, 0x00, 0x00, 0x00, 0x03, 0xAA, 0xBB, 0xCC, 0x00, 0x00];
        let mut card = Script(vec![(vec![0x00, 0x02, 0x03, 0x00, 0x03, 0xAA, 0xBB, 0xCC, 0x00], vec![0x01, 0x90, 0x00])]);
        assert_eq!(ctap1(&mut card, &apdu).unwrap(), vec![0x01, 0x90, 0x00]);
        // U2F_VERSION, no data
        let mut card = Script(vec![(vec![0x00, 0x03, 0x00, 0x00, 0x00], b"U2F_V2\x90\x00".to_vec())]);
        assert_eq!(ctap1(&mut card, &[0x00, 0x03, 0x00, 0x00]).unwrap(), b"U2F_V2\x90\x00".to_vec());
        // a truncated body
        assert_eq!(ctap1(&mut Script(vec![]), &[0x00, 0x02, 0x03, 0x00, 0x00, 0x00, 0x09, 0x01]).unwrap(), vec![0x67, 0x00]);
    }

    #[test]
    fn uhid_layout() {
        let e = create_event();
        assert_eq!(e.len(), EVENT_SIZE);
        let o = 4 + 128 + 64 + 64;
        assert_eq!(u16::from_ne_bytes([e[o], e[o + 1]]) as usize, REPORT_DESCRIPTOR.len());
        assert_eq!(&e[o + 20..o + 20 + 3], &[0x06, 0xD0, 0xF1]);
        let mut out = vec![0u8; 4 + 4096 + 3];
        out[..4].copy_from_slice(&UHID_OUTPUT.to_ne_bytes());
        out[4] = 0; // report number
        out[5] = 0xAB;
        out[4 + 4096..4 + 4098].copy_from_slice(&65u16.to_ne_bytes());
        let r = output_report(&out).unwrap();
        assert_eq!(r.len(), 64);
        assert_eq!(r[0], 0xAB);
        assert_eq!(input_event(&[7u8; 64]).len(), 4 + 2 + 64);
    }
}
