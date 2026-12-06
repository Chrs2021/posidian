//! NDEF read/write on NFC Forum tag types, and raw block access.
//!
//! Type 2 (NTAG, MIFARE Ultralight): READ 0x30 returns 16 bytes (4 pages),
//! WRITE 0xA2 writes one 4-byte page. The capability container is page 3,
//! NDEF is stored as TLVs from page 4. Type 4 uses ISO 7816 APDUs on the
//! NDEF application. Type 5 (ISO 15693) uses Read/Write Single Block.

use crate::ndef;
use crate::rf::{exchange, Tag, PROTO_ISO_DEP, PROTO_T2T, PROTO_T5T};
use crate::Ctrl;
use std::time::Duration;

const T: Duration = Duration::from_millis(500);

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect::<Vec<_>>().join(" ")
}

// ---- Type 2 ----

/// read 4 pages (16 bytes) starting at `page`
fn t2_read(c: &mut Ctrl, tag: &Tag, page: u8) -> Result<Vec<u8>, String> {
    let r = exchange(c, tag, &[0x30, page], T)?;
    if r.len() < 16 {
        return Err(format!("short READ response ({} bytes)", r.len()));
    }
    Ok(r[..16].to_vec())
}

/// write one 4-byte page
fn t2_write(c: &mut Ctrl, tag: &Tag, page: u8, data: &[u8; 4]) -> Result<(), String> {
    let mut frame = vec![0xA2, page];
    frame.extend_from_slice(data);
    let r = exchange(c, tag, &frame, T)?;
    // a 4-bit ACK (0x0A) is returned as one byte
    match r.first() {
        Some(0x0A) | None => Ok(()),
        Some(n) => Err(format!("WRITE page {page} NAK {n:#04x}")),
    }
}

/// read whole data area into a byte vector (stops at `pages`)
fn t2_read_all(c: &mut Ctrl, tag: &Tag, pages: u8) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut p = 0u8;
    while p < pages {
        let block = t2_read(c, tag, p)?;
        out.extend_from_slice(&block);
        p = p.saturating_add(4);
    }
    out.truncate(pages as usize * 4);
    Ok(out)
}

/// find the NDEF message TLV in a Type 2 memory image (from page 4)
fn ndef_from_tlv(mem: &[u8]) -> Result<Vec<u8>, String> {
    let mut i = 16; // page 4 = byte 16
    while i < mem.len() {
        let t = mem[i];
        i += 1;
        match t {
            0x00 => continue,        // NULL TLV
            0xFE => break,           // terminator
            _ => {}
        }
        if i >= mem.len() {
            break;
        }
        let len = if mem[i] == 0xFF {
            let v = u16::from_be_bytes([mem[i + 1], mem[i + 2]]) as usize;
            i += 3;
            v
        } else {
            let v = mem[i] as usize;
            i += 1;
            v
        };
        if t == 0x03 {
            return mem.get(i..i + len).map(|s| s.to_vec()).ok_or_else(|| "NDEF TLV truncated".into());
        }
        i += len;
    }
    Err("no NDEF message on tag".into())
}

/// wrap an NDEF message in a TLV and write it from page 4
fn t2_write_ndef(c: &mut Ctrl, tag: &Tag, msg: &[u8]) -> Result<(), String> {
    let mut tlv = Vec::new();
    tlv.push(0x03);
    if msg.len() < 0xFF {
        tlv.push(msg.len() as u8);
    } else {
        tlv.push(0xFF);
        tlv.extend_from_slice(&(msg.len() as u16).to_be_bytes());
    }
    tlv.extend_from_slice(msg);
    tlv.push(0xFE); // terminator
    while tlv.len() % 4 != 0 {
        tlv.push(0x00);
    }
    let mut page = 4u8;
    for chunk in tlv.chunks(4) {
        let mut buf = [0u8; 4];
        buf[..chunk.len()].copy_from_slice(chunk);
        t2_write(c, tag, page, &buf)?;
        page += 1;
    }
    Ok(())
}

// ---- Type 5 (ISO 15693) ----

fn t5_read_block(c: &mut Ctrl, tag: &Tag, block: u8) -> Result<Vec<u8>, String> {
    // flags 0x02 (high data rate), READ SINGLE BLOCK 0x20, block number
    let r = exchange(c, tag, &[0x02, 0x20, block], T)?;
    if r.is_empty() || r[0] != 0 {
        return Err(format!("ISO15693 error flags {:02X?}", r.first()));
    }
    Ok(r[1..].to_vec())
}

// ---- Type 4 (ISO-DEP APDUs) ----

fn apdu(c: &mut Ctrl, tag: &Tag, a: &[u8]) -> Result<Vec<u8>, String> {
    let r = exchange(c, tag, a, Duration::from_millis(800))?;
    if r.len() < 2 {
        return Err("short APDU response".into());
    }
    let sw = &r[r.len() - 2..];
    if sw != [0x90, 0x00] {
        return Err(format!("APDU status {:02X}{:02X}", sw[0], sw[1]));
    }
    Ok(r[..r.len() - 2].to_vec())
}

fn t4_read_ndef(c: &mut Ctrl, tag: &Tag) -> Result<Vec<u8>, String> {
    // SELECT NDEF application D2760000850101
    apdu(c, tag, &[0x00, 0xA4, 0x04, 0x00, 0x07, 0xD2, 0x76, 0x00, 0x00, 0x85, 0x01, 0x01, 0x00])?;
    // SELECT CC file 0xE103
    apdu(c, tag, &[0x00, 0xA4, 0x00, 0x0C, 0x02, 0xE1, 0x03])?;
    let cc = apdu(c, tag, &[0x00, 0xB0, 0x00, 0x00, 0x0F])?;
    let file_id = cc.get(9..11).ok_or("short CC")?;
    // SELECT NDEF file, then read length then content
    apdu(c, tag, &[0x00, 0xA4, 0x00, 0x0C, 0x02, file_id[0], file_id[1]])?;
    let lenb = apdu(c, tag, &[0x00, 0xB0, 0x00, 0x00, 0x02])?;
    let nlen = u16::from_be_bytes([lenb[0], lenb[1]]) as usize;
    let mut msg = Vec::new();
    let mut off = 2u16;
    while msg.len() < nlen {
        let want = (nlen - msg.len()).min(0xF0) as u8;
        let part = apdu(c, tag, &[0x00, 0xB0, (off >> 8) as u8, off as u8, want])?;
        if part.is_empty() {
            break;
        }
        off += part.len() as u16;
        msg.extend_from_slice(&part);
    }
    Ok(msg)
}

// ---- dispatch ----

pub fn read_ndef(c: &mut Ctrl, tag: &Tag) -> Result<Vec<u8>, String> {
    match tag.protocol {
        PROTO_T2T => {
            let mem = t2_read_all(c, tag, 44)?; // NTAG213 has 45 pages; enough for a quick read
            ndef_from_tlv(&mem)
        }
        PROTO_ISO_DEP => t4_read_ndef(c, tag),
        PROTO_T5T => {
            let mut mem = Vec::new();
            for b in 0..40u8 {
                match t5_read_block(c, tag, b) {
                    Ok(d) => mem.extend_from_slice(&d),
                    Err(_) => break,
                }
            }
            ndef_from_tlv(&mem)
        }
        _ => Err(format!("NDEF read not supported for {}", tag.describe())),
    }
}

pub fn write_ndef(c: &mut Ctrl, tag: &Tag, msg: &[u8]) -> Result<(), String> {
    match tag.protocol {
        PROTO_T2T => t2_write_ndef(c, tag, msg),
        _ => Err(format!("NDEF write not yet supported for {}", tag.describe())),
    }
}

/// hex dump of a Type 2 tag's pages
pub fn dump_t2(c: &mut Ctrl, tag: &Tag, pages: u8) -> Result<String, String> {
    let mem = t2_read_all(c, tag, pages)?;
    let mut out = String::new();
    for (i, page) in mem.chunks(4).enumerate() {
        out.push_str(&format!("page {i:3}: {}\n", hex(page)));
    }
    Ok(out)
}

pub fn print_ndef(msg: &[u8]) {
    match ndef::parse(msg) {
        Ok(records) if !records.is_empty() => {
            for r in &records {
                println!("  {}", ndef::describe(r));
            }
        }
        Ok(_) => println!("  (empty NDEF message)"),
        Err(e) => println!("  unparsable NDEF: {e} ({})", hex(msg)),
    }
}
