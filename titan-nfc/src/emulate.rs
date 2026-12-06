//! Card emulation: the phone answers as an NFC Forum Type 4 tag holding one
//! NDEF message (host card emulation over the ST21NFC's ISO-DEP listen
//! mode, NFC-A). Phones read it like any tag; iPhones (XS and later) read
//! NDEF tags in the background and offer a URL record as a notification.
//!
//! Type 4 tag, mapping version 2.0: the reader selects the NDEF Tag
//! Application (AID D2760000850101), then the capability container file
//! (E103) and the NDEF file (E104), reading both with READ BINARY. The
//! files here are read-only.

use crate::nci::{to_hex, MT_NTF};
use crate::Ctrl;
use std::time::{Duration, Instant};

const NDEF_AID: &[u8] = &[0xD2, 0x76, 0x00, 0x00, 0x85, 0x01, 0x01];
const CC_FILE: u16 = 0xE103;
const NDEF_FILE: u16 = 0xE104;
/// Largest READ BINARY answer we offer (the reader reads in chunks of this)
const MLE: u16 = 0x0080;

const SW_OK: [u8; 2] = [0x90, 0x00];
const SW_WRONG_LENGTH: [u8; 2] = [0x67, 0x00];
const SW_NOT_ALLOWED: [u8; 2] = [0x69, 0x86];
const SW_SECURITY: [u8; 2] = [0x69, 0x82];
const SW_NOT_FOUND: [u8; 2] = [0x6A, 0x82];
const SW_WRONG_P1P2: [u8; 2] = [0x6B, 0x00];
const SW_INS: [u8; 2] = [0x6D, 0x00];

struct Type4 {
    cc: Vec<u8>,
    ndef_file: Vec<u8>,
    app_selected: bool,
    file: Option<u16>,
    /// times the reader read the end of the NDEF message
    served: u32,
}

impl Type4 {
    fn new(msg: &[u8]) -> Type4 {
        let mut ndef_file = (msg.len() as u16).to_be_bytes().to_vec();
        ndef_file.extend_from_slice(msg);
        let max = (ndef_file.len() as u16).to_be_bytes();
        let mle = MLE.to_be_bytes();
        let cc = vec![
            0x00, 0x0F, // CCLEN
            0x20, // mapping version 2.0
            mle[0], mle[1], // MLe
            0x00, 0x34, // MLc (we accept no writes anyway)
            0x04, 0x06, // NDEF File Control TLV
            0xE1, 0x04, // its file id
            max[0], max[1], // its size
            0x00, // read access: free
            0xFF, // write access: none
        ];
        Type4 { cc, ndef_file, app_selected: false, file: None, served: 0 }
    }

    /// One command APDU in, one response APDU out
    fn apdu(&mut self, c: &[u8]) -> Vec<u8> {
        if c.len() < 4 {
            return SW_WRONG_LENGTH.to_vec();
        }
        let (ins, p1, p2) = (c[1], c[2], c[3]);
        match ins {
            // SELECT
            0xA4 => {
                let lc = c.get(4).copied().unwrap_or(0) as usize;
                let data = c.get(5..5 + lc).unwrap_or(&[]);
                if p1 == 0x04 {
                    self.file = None;
                    self.app_selected = data == NDEF_AID;
                    return if self.app_selected { SW_OK } else { SW_NOT_FOUND }.to_vec();
                }
                if p1 == 0x00 && self.app_selected && data.len() == 2 {
                    let id = u16::from_be_bytes([data[0], data[1]]);
                    if id == CC_FILE || id == NDEF_FILE {
                        self.file = Some(id);
                        return SW_OK.to_vec();
                    }
                }
                SW_NOT_FOUND.to_vec()
            }
            // READ BINARY
            0xB0 => {
                let Some(f) = self.file else {
                    return SW_NOT_ALLOWED.to_vec();
                };
                let off = u16::from_be_bytes([p1, p2]) as usize;
                let le = match c.get(4) {
                    Some(0) | None => 256,
                    Some(&n) => n as usize,
                };
                let content = if f == CC_FILE { &self.cc } else { &self.ndef_file };
                if off > content.len() {
                    return SW_WRONG_P1P2.to_vec();
                }
                let end = (off + le).min(content.len());
                if f == NDEF_FILE && end == content.len() && content.len() > 2 {
                    self.served += 1;
                }
                let mut r = content[off..end].to_vec();
                r.extend_from_slice(&SW_OK);
                r
            }
            // UPDATE BINARY: read-only tag
            0xD6 => SW_SECURITY.to_vec(),
            _ => SW_INS.to_vec(),
        }
    }
}

/// Put the controller into NFC-A ISO-DEP listen mode as a Type 4 tag.
/// NFC-A listen config (CORE_SET_CONFIG): SENS_RES, a 4-byte NFCID1 and a
/// SEL_RES whose bit 5 (0x20) advertises ISO-DEP, so a reader picks the
/// ISO-DEP protocol. Then map ISO-DEP in listen mode to the ISO-DEP
/// interface and start discovery listening on NFC-A.
fn start_listen(c: &mut Ctrl) -> Result<(), String> {
    // CORE_SET_CONFIG: NFC-A listen params, plus RF_FIELD_INFO so the
    // controller reports when a reader's field appears (for diagnosis)
    let cfg: &[u8] = &[
        5, // number of parameters
        0x30, 0x01, 0x04, // LA_BIT_FRAME_SDD
        0x31, 0x01, 0x00, // LA_PLATFORM_CONFIG (not NFC-DEP)
        0x32, 0x01, 0x20, // LA_SEL_INFO: ISO-DEP (bit 5)
        0x33, 0x04, 0x08, 0x01, 0x02, 0x03, // LA_NFCID1
        0x80, 0x01, 0x01, // RF_FIELD_INFO: on
    ];
    c.nci.transact(0x0, 0x02, cfg, |_| {})?;
    // RF_SET_LISTEN_MODE_ROUTING_CMD: route NFC-A technology and the
    // ISO-DEP protocol to the host (NFCEE 0x00), power state "switched on".
    // Without this the controller doesn't answer the reader's select.
    let route: &[u8] = &[
        0x00, // more = last
        2,    // entries
        0x00, 0x03, 0x00, 0x01, 0x00, // technology NFC-A -> DH
        0x01, 0x03, 0x00, 0x01, 0x04, // protocol ISO-DEP -> DH
    ];
    c.nci.transact(0x1, 0x01, route, |_| {})?;
    // RF_DISCOVER_MAP_CMD: ISO-DEP, mode listen (0x02), ISO-DEP interface
    c.nci.transact(0x1, 0x00, &[1, 0x04, 0x02, 0x02], |_| {})?;
    // RF_DISCOVER_CMD: listen NFC-A passive (0x80)
    c.nci.transact(0x1, 0x03, &[1, 0x80, 0x01], |_| {})?;
    Ok(())
}

/// Listen as a Type 4 tag holding `msg` for `secs` seconds. `log` gets one
/// line per event. Returns how many times a reader read the whole message.
pub fn run(c: &mut Ctrl, msg: &[u8], secs: u64, mut log: impl FnMut(String)) -> Result<u32, String> {
    start_listen(c)?;
    log(format!("listening as a Type 4 tag, {} byte NDEF", msg.len()));
    let mut tag = Type4::new(msg);
    let mut activated = false;
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        let Some(p) = c.nci.recv(left.min(Duration::from_millis(500)))? else {
            continue;
        };
        // RF_FIELD_INFO_NTF: a reader's RF field came or went
        if p.is(MT_NTF, 0x1, 0x07) {
            log(format!("RF field {}", if p.payload.first() == Some(&1) { "on" } else { "off" }));
            continue;
        }
        // RF_INTF_ACTIVATED_NTF: a reader selected us
        if p.is(MT_NTF, 0x1, 0x05) {
            activated = true;
            tag.app_selected = false;
            tag.file = None;
            log("reader in field".into());
            continue;
        }
        // RF_DEACTIVATE_NTF: reader left; the controller returns to listen
        if p.is(MT_NTF, 0x1, 0x06) {
            if activated {
                log("reader left".into());
            }
            activated = false;
            continue;
        }
        // data packet on connection 0: a command APDU from the reader
        if p.mt == 0 && p.gid == 0 {
            let capdu = p.payload;
            if c.nci.trace {
                log(format!("C-APDU {}", to_hex(&capdu)));
            }
            let before = tag.served;
            let rapdu = tag.apdu(&capdu);
            c.nci.data(0, &rapdu, c.max_ctrl_payload)?;
            if tag.served > before {
                log(format!("read {}", tag.served));
            }
        }
    }
    // back to idle
    let _ = c.nci.transact(0x1, 0x06, &[0x00], |_| {});
    let _ = c.nci.recv(Duration::from_millis(200));
    Ok(tag.served)
}