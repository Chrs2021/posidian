//! Reader mode: RF discovery, tag activation, data exchange (NCI 2.0).

use crate::nci::{Packet, MT_NTF};
use crate::Ctrl;
use std::time::{Duration, Instant};

pub const PROTO_T2T: u8 = 0x02;
pub const PROTO_T3T: u8 = 0x03;
pub const PROTO_ISO_DEP: u8 = 0x04;
pub const PROTO_T5T: u8 = 0x06;

/// A tag activated by the controller
#[derive(Debug, Clone)]
pub struct Tag {
    pub protocol: u8,
    pub tech: u8,
    pub max_payload: usize,
    pub uid: Vec<u8>,
    pub sel_res: Option<u8>,
}

impl Tag {
    pub fn describe(&self) -> String {
        let tech = match self.tech & 0x7F {
            0x00 => "NFC-A",
            0x01 => "NFC-B",
            0x02 => "NFC-F",
            0x06 => "NFC-V",
            _ => "unknown tech",
        };
        let kind = match self.protocol {
            0x01 => "Type 1",
            PROTO_T2T => "Type 2 (NTAG / Ultralight)",
            PROTO_T3T => "Type 3 (FeliCa)",
            PROTO_ISO_DEP => "Type 4 (ISO-DEP)",
            0x05 => "NFC-DEP",
            PROTO_T5T => "Type 5 (ISO 15693)",
            0x80 => "MIFARE Classic",
            _ => "unknown protocol",
        };
        format!("{kind}, {tech}")
    }
}

/// Map protocols to interfaces and start polling for NFC-A/B/F/V tags
pub fn start_polling(c: &mut Ctrl) -> Result<(), String> {
    // RF_DISCOVER_MAP_CMD: (protocol, mode 1 = poll, interface)
    let map: &[u8] = &[
        4, //
        0x02, 0x01, 0x01, // T2T  -> Frame
        0x03, 0x01, 0x01, // T3T  -> Frame
        0x04, 0x01, 0x02, // ISO-DEP -> ISO-DEP interface
        0x06, 0x01, 0x01, // T5T  -> Frame
    ];
    c.nci.transact(0x1, 0x00, map, |_| {})?;
    // RF_DISCOVER_CMD: poll NFC-A, NFC-B, NFC-F, NFC-V, every cycle
    let disc: &[u8] = &[4, 0x00, 0x01, 0x01, 0x01, 0x02, 0x01, 0x06, 0x01];
    c.nci.transact(0x1, 0x03, disc, |_| {})?;
    Ok(())
}

/// Return to idle (stop polling / release the tag)
pub fn stop(c: &mut Ctrl) -> Result<(), String> {
    // RF_DEACTIVATE_CMD, type 0 = idle mode
    c.nci.transact(0x1, 0x06, &[0x00], |_| {})?;
    // the controller also sends RF_DEACTIVATE_NTF
    let _ = c.nci.recv(Duration::from_millis(200));
    Ok(())
}

/// Release the current tag and return the controller to discovery
/// (best effort: it may already be back in discovery after the tag left).
pub fn resume_discovery(c: &mut Ctrl) {
    // RF_DEACTIVATE_CMD, type 3 = discovery
    let _ = c.nci.cmd(0x1, 0x06, &[0x03]);
    let deadline = Instant::now() + Duration::from_millis(300);
    while let Ok(Some(_)) = c.nci.recv(deadline.saturating_duration_since(Instant::now())) {
        if Instant::now() >= deadline {
            break;
        }
    }
}

fn parse_activation(p: &Packet) -> Option<Tag> {
    let d = &p.payload;
    // disc id, interface, protocol, tech&mode, max payload, credits,
    // tech params length, tech params...
    if d.len() < 7 {
        return None;
    }
    let (protocol, tech, max_payload) = (d[2], d[3], d[4] as usize);
    let params = d.get(7..7 + d[6] as usize).unwrap_or(&[]);
    let (uid, sel_res) = match tech & 0x7F {
        // NFC-A: SENS_RES(2), NFCID1 len, NFCID1, SEL_RES len, SEL_RES
        0x00 if params.len() >= 3 => {
            let n = params[2] as usize;
            let uid = params.get(3..3 + n).unwrap_or(&[]).to_vec();
            let sel = params.get(3 + n + 1).copied();
            (uid, sel)
        }
        // NFC-B: SENSB_RES len, SENSB_RES (NFCID0 = bytes 1..5)
        0x01 if params.len() >= 6 => (params[2..6].to_vec(), None),
        // NFC-F: bit rate, SENSF_RES len, SENSF_RES (NFCID2 = bytes 2..10)
        0x02 if params.len() >= 12 => (params[4..12].to_vec(), None),
        // NFC-V: RES_FLAG, DSFID, UID (8 bytes, LSB first)
        0x06 if params.len() >= 10 => {
            let mut u = params[2..10].to_vec();
            u.reverse();
            (u, None)
        }
        _ => (Vec::new(), None),
    };
    Some(Tag { protocol, tech, max_payload: max_payload.max(1), uid, sel_res })
}

/// Wait for a tag (RF_INTF_ACTIVATED_NTF); selects the first one if
/// several are in the field
pub fn wait_tag(c: &mut Ctrl, timeout: Duration) -> Result<Option<Tag>, String> {
    let deadline = Instant::now() + timeout;
    let mut candidates: Vec<(u8, u8)> = Vec::new(); // (disc id, protocol)
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let Some(p) = c.nci.recv(left.min(Duration::from_millis(500)))? else {
            if left.is_zero() {
                return Ok(None);
            }
            continue;
        };
        if p.is(MT_NTF, 0x1, 0x05) {
            return Ok(parse_activation(&p));
        }
        if p.is(MT_NTF, 0x1, 0x03) && p.payload.len() >= 3 {
            // RF_DISCOVER_NTF: several tags; last one has notification type 0/1
            candidates.push((p.payload[0], p.payload[1]));
            let last = *p.payload.last().unwrap();
            if last != 2 {
                let (id, proto) = candidates[0];
                let intf = if proto == PROTO_ISO_DEP { 0x02 } else { 0x01 };
                c.nci.transact(0x1, 0x04, &[id, proto, intf], |_| {})?;
            }
        }
    }
}

/// Send a frame to the tag on the static RF connection and return its
/// answer. With the Frame interface the controller appends a status byte
/// (0 = OK), which is checked and stripped here.
pub fn exchange(c: &mut Ctrl, tag: &Tag, frame: &[u8], timeout: Duration) -> Result<Vec<u8>, String> {
    c.nci.data(0, frame, tag.max_payload)?;
    let deadline = Instant::now() + timeout;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let Some(p) = c.nci.recv(left)? else {
            return Err("tag did not answer".into());
        };
        if p.mt == 0 && p.gid == 0 {
            let mut d = p.payload;
            if tag.protocol != PROTO_ISO_DEP {
                match d.pop() {
                    Some(0) => {}
                    Some(s) => return Err(format!("RF status {s:#04x}")),
                    None => return Err("empty answer".into()),
                }
            }
            return Ok(d);
        }
        if p.is(MT_NTF, 0x1, 0x06) {
            return Err("tag left the field".into());
        }
        if p.is(MT_NTF, 0x0, 0x08) {
            // CORE_GENERIC_ERROR_NTF
            return Err(format!("controller error {:02X?}", p.payload));
        }
        // CORE_CONN_CREDITS_NTF and others: keep waiting
    }
}
