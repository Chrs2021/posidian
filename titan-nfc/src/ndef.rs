//! NDEF messages: parse for display, build URI/text records for writing.

const URI_PREFIXES: [&str; 36] = [
    "", "http://www.", "https://www.", "http://", "https://", "tel:", "mailto:",
    "ftp://anonymous:anonymous@", "ftp://ftp.", "ftps://", "sftp://", "smb://",
    "nfs://", "ftp://", "dav://", "news:", "telnet://", "imap:", "rtsp://", "urn:",
    "pop:", "sip:", "sips:", "tftp:", "btspp://", "btl2cap://", "btgoep://",
    "tcpobex://", "irdaobex://", "file://", "urn:epc:id:", "urn:epc:tag:",
    "urn:epc:pat:", "urn:epc:raw:", "urn:epc:", "urn:nfc:",
];

pub struct Record {
    pub tnf: u8,
    pub rtype: Vec<u8>,
    #[allow(dead_code)] // parsed for completeness; not shown
    pub id: Vec<u8>,
    pub payload: Vec<u8>,
}

pub fn parse(msg: &[u8]) -> Result<Vec<Record>, String> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < msg.len() {
        let hdr = msg[i];
        let (sr, il, tnf) = (hdr & 0x10 != 0, hdr & 0x08 != 0, hdr & 0x07);
        i += 1;
        let tlen = *msg.get(i).ok_or("truncated record")? as usize;
        i += 1;
        let plen = if sr {
            let v = *msg.get(i).ok_or("truncated record")? as usize;
            i += 1;
            v
        } else {
            let b = msg.get(i..i + 4).ok_or("truncated record")?;
            i += 4;
            u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize
        };
        let idlen = if il {
            let v = *msg.get(i).ok_or("truncated record")? as usize;
            i += 1;
            v
        } else {
            0
        };
        let take = |i: &mut usize, n: usize| -> Result<Vec<u8>, String> {
            let v = msg.get(*i..*i + n).ok_or("truncated record")?.to_vec();
            *i += n;
            Ok(v)
        };
        let rtype = take(&mut i, tlen)?;
        let id = take(&mut i, idlen)?;
        let payload = take(&mut i, plen)?;
        out.push(Record { tnf, rtype, id, payload });
        if hdr & 0x40 != 0 {
            break; // ME
        }
    }
    Ok(out)
}

fn printable(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect::<Vec<_>>().join("")
}

pub fn describe(r: &Record) -> String {
    match (r.tnf, r.rtype.as_slice()) {
        (1, b"U") if !r.payload.is_empty() => {
            let pre = URI_PREFIXES.get(r.payload[0] as usize).copied().unwrap_or("");
            format!("URI   {}{}", pre, printable(&r.payload[1..]))
        }
        (1, b"T") if !r.payload.is_empty() => {
            let st = r.payload[0];
            let lang_len = (st & 0x3F) as usize;
            let lang = printable(r.payload.get(1..1 + lang_len).unwrap_or(&[]));
            let text = r.payload.get(1 + lang_len..).unwrap_or(&[]);
            let text = if st & 0x80 != 0 {
                // UTF-16 (big endian, BOM optional)
                let units: Vec<u16> = text.chunks(2).filter(|c| c.len() == 2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
                String::from_utf16_lossy(&units)
            } else {
                printable(text)
            };
            format!("Text  [{lang}] {text}")
        }
        (1, b"Sp") => match parse(&r.payload) {
            Ok(inner) => format!(
                "Smart poster: {}",
                inner.iter().map(describe).collect::<Vec<_>>().join("; ")
            ),
            Err(_) => "Smart poster (unreadable)".into(),
        },
        (2, t) => {
            let t = printable(t);
            if t.starts_with("text/") || t == "application/json" {
                format!("MIME  {t}: {}", printable(&r.payload))
            } else if t == "application/vnd.wfa.wsc" {
                format!("MIME  {t} (Wi-Fi credentials, {} bytes)", r.payload.len())
            } else {
                format!("MIME  {t} ({} bytes) {}", r.payload.len(), hex(&r.payload))
            }
        }
        (3, _) => format!("URI record {}", printable(&r.rtype)),
        (4, t) => format!("External {}: {}", printable(t), hex(&r.payload)),
        (0, _) => "Empty record".into(),
        (tnf, t) => format!("TNF {tnf} type {} ({} bytes) {}", printable(t), r.payload.len(), hex(&r.payload)),
    }
}

fn record(tnf: u8, rtype: &[u8], payload: &[u8]) -> Vec<u8> {
    // MB | ME | SR (if short) | TNF
    let short = payload.len() < 256;
    let mut v = vec![0xC0 | if short { 0x10 } else { 0 } | tnf, rtype.len() as u8];
    if short {
        v.push(payload.len() as u8);
    } else {
        v.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    }
    v.extend_from_slice(rtype);
    v.extend_from_slice(payload);
    v
}

/// One-record message with a URI (longest matching prefix abbreviated)
pub fn uri(uri: &str) -> Vec<u8> {
    let (code, rest) = URI_PREFIXES
        .iter()
        .enumerate()
        .skip(1)
        .filter(|(_, p)| uri.starts_with(*p))
        .max_by_key(|(_, p)| p.len())
        .map(|(i, p)| (i as u8, &uri[p.len()..]))
        .unwrap_or((0, uri));
    let mut payload = vec![code];
    payload.extend_from_slice(rest.as_bytes());
    record(1, b"U", &payload)
}

/// One-record message with UTF-8 text
pub fn text(text: &str, lang: &str) -> Vec<u8> {
    let mut payload = vec![lang.len() as u8 & 0x3F];
    payload.extend_from_slice(lang.as_bytes());
    payload.extend_from_slice(text.as_bytes());
    record(1, b"T", &payload)
}

/// One-record message with a vCard (MIME `text/vcard`)
pub fn vcard(vcf: &str) -> Vec<u8> {
    record(2, b"text/vcard", vcf.as_bytes())
}
