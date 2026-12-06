//! SMS transfer PDUs (3GPP TS 23.040) for a guest's radio (titan-waydroid's ril.rs, the bridge's
//! emulated modems): the guest hands its texts over as SMS-SUBMIT PDUs and takes the ones
//! received as SMS-DELIVER PDUs; titan-ims sends and receives plain text. A long text is
//! concatenated parts (an 8-bit reference in the user data header). Alphabets: GSM 7-bit (TS
//! 23.038, with its extension table) and UCS-2; 8-bit data is read as Latin-1.

/// GSM 7-bit default alphabet (TS 23.038 6.2.1), by code
const GSM7: [char; 128] = [
    '@', '£', '$', '¥', 'è', 'é', 'ù', 'ì', 'ò', 'Ç', '\n', 'Ø', 'ø', '\r', 'Å', 'å', //
    'Δ', '_', 'Φ', 'Γ', 'Λ', 'Ω', 'Π', 'Ψ', 'Σ', 'Θ', 'Ξ', '\u{1b}', 'Æ', 'æ', 'ß', 'É', //
    ' ', '!', '"', '#', '¤', '%', '&', '\'', '(', ')', '*', '+', ',', '-', '.', '/', //
    '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', ':', ';', '<', '=', '>', '?', //
    '¡', 'A', 'B', 'C', 'D', 'E', 'F', 'G', 'H', 'I', 'J', 'K', 'L', 'M', 'N', 'O', //
    'P', 'Q', 'R', 'S', 'T', 'U', 'V', 'W', 'X', 'Y', 'Z', 'Ä', 'Ö', 'Ñ', 'Ü', '§', //
    '¿', 'a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i', 'j', 'k', 'l', 'm', 'n', 'o', //
    'p', 'q', 'r', 's', 't', 'u', 'v', 'w', 'x', 'y', 'z', 'ä', 'ö', 'ñ', 'ü', 'à', //
];
/// the extension table (after the escape 0x1b)
const GSM7_EXT: [(u8, char); 10] =
    [(0x0a, '\u{c}'), (0x14, '^'), (0x28, '{'), (0x29, '}'), (0x2f, '\\'), (0x3c, '['), (0x3d, '~'), (0x3e, ']'), (0x40, '|'), (0x65, '€')];

/// a text in GSM 7-bit septets, or None if a character isn't in the alphabet
fn to_gsm7(text: &str) -> Option<Vec<u8>> {
    let mut v = Vec::new();
    for c in text.chars() {
        if let Some(i) = GSM7.iter().position(|g| *g == c && c != '\u{1b}') {
            v.push(i as u8);
        } else if let Some((code, _)) = GSM7_EXT.iter().find(|(_, e)| *e == c) {
            v.extend([0x1b, *code]);
        } else {
            return None;
        }
    }
    Some(v)
}

fn from_gsm7(septets: &[u8]) -> String {
    let mut s = String::new();
    let mut esc = false;
    for &b in septets {
        let b = b & 0x7f;
        if esc {
            esc = false;
            s.push(GSM7_EXT.iter().find(|(c, _)| *c == b).map(|(_, e)| *e).unwrap_or(' '));
        } else if b == 0x1b {
            esc = true;
        } else {
            s.push(GSM7[b as usize]);
        }
    }
    s
}

/// septets packed into octets, the first `fill` bits left for the header's padding
fn pack7(septets: &[u8], fill: usize) -> Vec<u8> {
    let bits = fill + septets.len() * 7;
    let mut out = vec![0u8; bits.div_ceil(8)];
    for (i, &s) in septets.iter().enumerate() {
        let pos = fill + i * 7;
        let v = ((s & 0x7f) as u16) << (pos % 8);
        out[pos / 8] |= v as u8;
        if pos / 8 + 1 < out.len() {
            out[pos / 8 + 1] |= (v >> 8) as u8;
        }
    }
    out
}

fn unpack7(octets: &[u8], fill: usize, count: usize) -> Vec<u8> {
    (0..count)
        .map(|i| {
            let pos = fill + i * 7;
            let lo = *octets.get(pos / 8).unwrap_or(&0) as u16;
            let hi = *octets.get(pos / 8 + 1).unwrap_or(&0) as u16;
            (((hi << 8 | lo) >> (pos % 8)) & 0x7f) as u8
        })
        .collect()
}

/// an address field (TS 23.040 9.1.2.5): digits (and a leading + as the international type)
fn address(number: &str) -> Vec<u8> {
    let intl = number.starts_with('+');
    let digits: Vec<u8> = number
        .chars()
        .filter_map(|c| match c {
            '0'..='9' => Some(c as u8 - b'0'),
            '*' => Some(10),
            '#' => Some(11),
            _ => None,
        })
        .collect();
    if digits.is_empty() && !number.is_empty() {
        // alphanumeric (a sender name): GSM 7-bit, type 0xd0
        let sept = to_gsm7(number).unwrap_or_default();
        let packed = pack7(&sept, 0);
        let mut v = vec![(sept.len() * 7).div_ceil(4) as u8, 0xd0];
        v.extend(packed);
        return v;
    }
    let mut v = vec![digits.len() as u8, if intl { 0x91 } else { 0x81 }];
    for pair in digits.chunks(2) {
        v.push(pair[0] | (pair.get(1).copied().unwrap_or(0xf) << 4));
    }
    v
}

fn read_address(b: &[u8]) -> Option<(String, usize)> {
    let n = *b.first()? as usize;
    let toa = *b.get(1)?;
    let octets = n.div_ceil(2);
    let raw = b.get(2..2 + octets)?;
    let s = if toa & 0x70 == 0x50 {
        from_gsm7(&unpack7(raw, 0, n * 4 / 7))
    } else {
        let mut s = String::new();
        if toa & 0x70 == 0x10 {
            s.push('+');
        }
        for (i, d) in raw.iter().flat_map(|o| [o & 0xf, o >> 4]).enumerate() {
            if i >= n {
                break;
            }
            s.push(match d {
                0..=9 => (b'0' + d) as char,
                10 => '*',
                11 => '#',
                _ => continue,
            });
        }
        s
    };
    Some((s, 2 + octets))
}

/// What Android sends: one SMS-SUBMIT
#[derive(Debug, PartialEq)]
pub struct Submit {
    pub to: String,
    pub text: String,
    /// (reference, count, seq) of a concatenated message's part
    pub part: Option<(u16, u8, u8)>,
}

/// an SMS-SUBMIT TPDU (Android's GsmSmsMessage.pdu, hex, without the SMSC)
pub fn read_submit(tpdu: &[u8]) -> Option<Submit> {
    let first = *tpdu.first()?;
    if first & 3 != 1 {
        return None;
    }
    let udhi = first & 0x40 != 0;
    let vpf = (first >> 3) & 3;
    // after the first octet: TP-MR, then TP-DA
    let (to, alen) = read_address(tpdu.get(2..)?)?;
    let mut i = 2 + alen;
    let _pid = *tpdu.get(i)?;
    let dcs = *tpdu.get(i + 1)?;
    i += 2;
    i += match vpf {
        2 => 1,
        1 | 3 => 7,
        _ => 0,
    };
    let udl = *tpdu.get(i)? as usize;
    let ud = tpdu.get(i + 1..)?;
    // the alphabet: TS 23.038 4 (general data coding groups, and the message waiting ones)
    let alphabet = if dcs & 0xc0 == 0 { (dcs >> 2) & 3 } else if dcs & 0xf0 == 0xf0 { (dcs >> 2) & 1 } else { 0 };
    let (mut part, mut hlen) = (None, 0);
    if udhi {
        let n = *ud.first()? as usize;
        hlen = n + 1;
        let h = ud.get(1..1 + n)?;
        let mut j = 0;
        while j + 1 < h.len() {
            let (iei, l) = (h[j], h[j + 1] as usize);
            let d = h.get(j + 2..j + 2 + l)?;
            match (iei, l) {
                (0x00, 3) => part = Some((d[0] as u16, d[1], d[2])),
                (0x08, 4) => part = Some((u16::from_be_bytes([d[0], d[1]]), d[2], d[3])),
                _ => {}
            }
            j += 2 + l;
        }
    }
    let text = match alphabet {
        0 => {
            // the header and its fill bits take whole septets
            let skip = (hlen * 8).div_ceil(7);
            let sept = unpack7(ud, 0, udl);
            from_gsm7(sept.get(skip..).unwrap_or(&[]))
        }
        2 => {
            let b = ud.get(hlen..udl.min(ud.len()))?;
            let u: Vec<u16> = b.chunks(2).filter(|c| c.len() == 2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
            String::from_utf16_lossy(&u)
        }
        _ => ud.get(hlen..udl.min(ud.len()))?.iter().map(|b| *b as char).collect(),
    };
    Some(Submit { to, text, part })
}

/// BCD with the digits swapped, as the timestamp's
fn semi_octet(v: u32) -> u8 {
    ((v % 10) << 4 | (v / 10) % 10) as u8
}

/// a text received, as Android's newSms takes it: one SMS-DELIVER PDU per part, each starting
/// with an empty SMSC address. `when`: (year, month, day, hour, minute, second), UTC
pub fn deliver(from: &str, text: &str, when: (u32, u32, u32, u32, u32, u32), reference: u8) -> Vec<Vec<u8>> {
    let gsm = to_gsm7(text);
    // the parts: septets (GSM) or UCS-2 octets, split to fit with a 6-octet concatenation header
    let parts: Vec<(u8, Vec<u8>)> = match &gsm {
        Some(s) if s.len() <= 160 => vec![(0, s.clone())],
        Some(s) => {
            let mut v = Vec::new();
            let mut i = 0;
            while i < s.len() {
                let mut end = (i + 153).min(s.len());
                // an escape isn't split from its character
                if end < s.len() && s[end - 1] == 0x1b {
                    end -= 1;
                }
                v.push((0, s[i..end].to_vec()));
                i = end;
            }
            v
        }
        None => {
            let u: Vec<u8> = text.encode_utf16().flat_map(|c| c.to_be_bytes()).collect();
            if u.len() <= 140 {
                vec![(8, u)]
            } else {
                // 67 UTF-16 units a part, a surrogate pair kept whole
                let units: Vec<u16> = text.encode_utf16().collect();
                let mut v = Vec::new();
                let mut i = 0;
                while i < units.len() {
                    let mut end = (i + 67).min(units.len());
                    if end < units.len() && (0xd800..0xdc00).contains(&units[end - 1]) {
                        end -= 1;
                    }
                    v.push((8, units[i..end].iter().flat_map(|c| c.to_be_bytes()).collect()));
                    i = end;
                }
                v
            }
        }
    };
    let count = parts.len() as u8;
    let (y, mo, d, h, mi, s) = when;
    let scts = [semi_octet(y % 100), semi_octet(mo), semi_octet(d), semi_octet(h), semi_octet(mi), semi_octet(s), 0];
    parts
        .iter()
        .enumerate()
        .map(|(n, (dcs, data))| {
            let multi = count > 1;
            // SMSC: none; TP-MTI deliver, more messages to send off, TP-UDHI when concatenated
            let mut p = vec![0x00, if multi { 0x44 } else { 0x04 }];
            p.extend(address(from));
            p.extend([0x00, *dcs]);
            p.extend(scts);
            let udh = [0x05, 0x00, 0x03, reference, count, n as u8 + 1];
            if *dcs == 0 {
                let (fill, hsep) = if multi { (1, 7) } else { (0, 0) };
                let packed = pack7(data, if multi { 48 + fill } else { 0 });
                p.push((hsep + data.len()) as u8);
                if multi {
                    let mut ud = packed;
                    ud[..6].copy_from_slice(&udh);
                    p.extend(ud);
                } else {
                    p.extend(packed);
                }
            } else {
                let mut ud = Vec::new();
                if multi {
                    ud.extend(udh);
                }
                ud.extend(data);
                p.push(ud.len() as u8);
                p.extend(ud);
            }
            p
        })
        .collect()
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn unhex(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn submit_gsm7() {
        // SMS-SUBMIT to +15551234567, "hello" (GSM 7-bit), relative validity
        let p =unhex("11000b915155214365f70000aa05e8329bfd06").unwrap();
        let s = read_submit(&p).unwrap();
        assert_eq!(s.to, "+15551234567");
        assert_eq!(s.text, "hello");
        assert_eq!(s.part, None);
    }

    #[test]
    fn submit_ucs2_and_parts() {
        // UCS-2 "é😀", a part 2 of 3 with reference 0x42
        let mut p = vec![0x41, 0x00];
        p.extend(address("5551234"));
        p.extend([0x00, 0x08]);
        let ud: Vec<u8> = [0x05, 0x00, 0x03, 0x42, 0x03, 0x02].into_iter().chain("é😀".encode_utf16().flat_map(|c| c.to_be_bytes())).collect();
        p.push(ud.len() as u8);
        p.extend(ud);
        let s = read_submit(&p).unwrap();
        assert_eq!(s.to, "5551234");
        assert_eq!(s.text, "é😀");
        assert_eq!(s.part, Some((0x42, 3, 2)));
    }

    #[test]
    fn deliver_reads_back() {
        let when = (2026, 11, 29, 15, 4, 5);
        // a short GSM text: the TPDU after the empty SMSC reads back as a submit-like body
        let d = deliver("+15551234567", "hi [there]", when, 1);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0][0], 0); // no SMSC
        assert_eq!(d[0][1] & 3, 0); // deliver
        let (from, n) = read_address(&d[0][2..]).unwrap();
        assert_eq!(from, "+15551234567");
        let i = 2 + n;
        assert_eq!(d[0][i + 1], 0); // GSM 7-bit
        let udl = d[0][i + 9] as usize;
        assert_eq!(from_gsm7(&unpack7(&d[0][i + 10..], 0, udl)), "hi [there]");
        // long and UCS-2: parts with a concatenation header, each part's text in order
        let long = "😀".repeat(40);
        let d = deliver("Bank", &long, when, 7);
        assert_eq!(d.len(), 2);
        let mut got = String::new();
        for (k, pdu) in d.iter().enumerate() {
            assert_eq!(pdu[1] & 0x40, 0x40);
            let (from, n) = read_address(&pdu[2..]).unwrap();
            assert_eq!(from, "Bank");
            let ud = &pdu[2 + n + 10..];
            assert_eq!(&ud[..6], &[5, 0, 3, 7, 2, k as u8 + 1]);
            let u: Vec<u16> = ud[6..].chunks(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
            got.push_str(&String::from_utf16(&u).unwrap());
        }
        assert_eq!(got, long);
        // long GSM: 153 septets a part, read back through the header's fill bits
        let long = "x".repeat(200);
        let d = deliver("123", &long, when, 9);
        assert_eq!(d.len(), 2);
        let (_, n) = read_address(&d[0][2..]).unwrap();
        let udl = d[0][2 + n + 9] as usize;
        assert_eq!(udl, 160);
        let sept = unpack7(&d[0][2 + n + 10..], 0, udl);
        assert_eq!(from_gsm7(&sept[7..]), "x".repeat(153));
    }

    #[test]
    fn gsm7_round_trip() {
        let t = "Price: 5€ {ok} ^_^ ÆØÅ";
        assert_eq!(from_gsm7(&to_gsm7(t).unwrap()), t);
        assert!(to_gsm7("日本").is_none());
        let s = to_gsm7("abcdefghij").unwrap();
        assert_eq!(unpack7(&pack7(&s, 0), 0, s.len()), s);
        assert_eq!(unpack7(&pack7(&s, 1), 1, s.len()), s);
    }
}
