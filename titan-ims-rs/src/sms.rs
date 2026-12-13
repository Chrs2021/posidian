//! SMS: TS 23.040's TPDUs in TS 24.011's RP messages (the SIP MESSAGE carrying them is in
//! ua.rs). The message store is SQLite, reached through libsqlite3 (dlopen, prepared
//! statements), so a message body is never put into a shell command.
use crate::util::{now, only};

// ---- GSM 7-bit alphabet ----

// The GSM 7-bit default alphabet (3GPP TS 23.038), written with explicit code points so no
// Unicode normalization can shift a position. Index == septet value.
pub const GSM7: &str = "\u{40}\u{a3}\u{24}\u{a5}\u{e8}\u{e9}\u{f9}\u{ec}\u{f2}\u{c7}\n\u{d8}\u{f8}\r\u{c5}\u{e5}\
\u{394}\u{5f}\u{3a6}\u{393}\u{39b}\u{3a9}\u{3a0}\u{3a8}\u{3a3}\u{398}\u{39e}\u{1b}\u{c6}\u{e6}\u{df}\u{c9}\
\u{20}!\"#\u{a4}%&'()*+,-./0123456789:;<=>?\u{a1}ABCDEFGHIJKLMNOPQRSTUVWXYZ\u{c4}\u{d6}\u{d1}\u{dc}\u{a7}\u{bf}\
abcdefghijklmnopqrstuvwxyz\u{e4}\u{f6}\u{f1}\u{fc}\u{e0}";

fn gsm7_chars() -> Vec<char> {
    GSM7.chars().collect()
}

fn ext_pairs() -> Vec<(u8, char)> {
    vec![(0x0A, '\u{c}'), (0x14, '^'), (0x28, '{'), (0x29, '}'), (0x2F, '\\'), (0x3C, '['), (0x3D, '~'), (0x3E, ']'), (0x40, '|'), (0x65, '\u{20ac}')]
}

/// text as GSM 7-bit septets, or None if a character is not in the alphabet
pub fn gsm7_septets(text: &str) -> Option<Vec<u8>> {
    let table = gsm7_chars();
    let ext = ext_pairs();
    let mut out = vec![];
    for ch in text.chars() {
        if ch == '\u{1b}' {
            return None;
        }
        if let Some(i) = table.iter().position(|&c| c == ch) {
            out.push(i as u8);
        } else if let Some(&(code, _)) = ext.iter().find(|(_, c)| *c == ch) {
            out.push(0x1B);
            out.push(code);
        } else {
            return None;
        }
    }
    Some(out)
}

/// Packed, after `fill` padding bits (they align the text after a user data header)
pub fn gsm7_pack(septets: &[u8], fill: u32) -> Vec<u8> {
    let mut v: u32 = 0;
    let mut bits = fill;
    let mut out = vec![];
    for &s in septets {
        v |= (s as u32) << bits;
        bits += 7;
        while bits >= 8 {
            out.push((v & 0xff) as u8);
            v >>= 8;
            bits -= 8;
        }
    }
    if bits > 0 {
        out.push((v & 0xff) as u8);
    }
    out
}

pub fn gsm7_unpack(data: &[u8], count: usize, fill: u32) -> String {
    let table = gsm7_chars();
    let ext = ext_pairs();
    // GSM packing is LSB-first; read 7-bit septets straight from the bytes (no accumulator, so
    // a full 140-byte message does not overflow)
    let bit = |i: usize| -> u8 { (data.get(i / 8).copied().unwrap_or(0) >> (i % 8)) & 1 };
    let mut septets = vec![];
    for k in 0..count {
        let mut s = 0u8;
        for j in 0..7 {
            s |= bit(fill as usize + k * 7 + j) << j;
        }
        septets.push(s);
    }
    let mut text = String::new();
    let mut esc = false;
    for s in septets {
        if esc {
            text.push(ext.iter().find(|(c, _)| *c == s).map(|(_, ch)| *ch).unwrap_or(' '));
            esc = false;
        } else if s == 0x1B {
            esc = true;
        } else {
            text.push(*table.get(s as usize).unwrap_or(&' '));
        }
    }
    text
}

/// (type of number, semi-octet BCD) of a phone number
pub fn bcd(number: &str) -> (u8, Vec<u8>) {
    let ton = if number.starts_with('+') { 0x91 } else { 0x81 };
    let mut d: Vec<u8> = only(number, |c| c.is_ascii_digit()).bytes().map(|b| b - b'0').collect();
    if d.len() % 2 == 1 {
        d.push(0xF);
    }
    let out = d.chunks(2).map(|c| c[1] << 4 | c[0]).collect();
    (ton, out)
}

pub fn unbcd(data: &[u8]) -> String {
    let mut s = String::new();
    for &b in data {
        s.push(char::from_digit((b & 15) as u32, 16).unwrap_or('f'));
        s.push(char::from_digit((b >> 4) as u32, 16).unwrap_or('f'));
    }
    s.to_uppercase().trim_end_matches('F').to_string()
}

/// (dcs, [(user data with header, user data length)]) of a message, in as many parts as it takes
pub fn sms_parts(text: &str) -> (u8, Vec<(Vec<u8>, usize)>) {
    let reff = (crate::util::rand_below(256)) as u8;
    if let Some(sept) = gsm7_septets(text) {
        if sept.len() <= 160 {
            return (0x00, vec![(gsm7_pack(&sept, 0), sept.len())]);
        }
        let mut chunks: Vec<Vec<u8>> = vec![];
        let mut cur: Vec<u8> = vec![];
        let mut i = 0;
        while i < sept.len() {
            let n = if sept[i] == 0x1B { 2 } else { 1 }; // an escape stays with its character
            if cur.len() + n > 153 {
                chunks.push(std::mem::take(&mut cur));
            }
            cur.extend_from_slice(&sept[i..i + n]);
            i += n;
        }
        chunks.push(cur);
        let total = chunks.len() as u8;
        return (
            0x00,
            chunks
                .iter()
                .enumerate()
                .map(|(k, c)| {
                    let mut ud = vec![5, 0, 3, reff, total, k as u8 + 1];
                    ud.extend_from_slice(&gsm7_pack(c, 1));
                    (ud, 7 + c.len())
                })
                .collect(),
        );
    }
    let u: Vec<u8> = text.encode_utf16().flat_map(|x| x.to_be_bytes()).collect();
    if u.len() <= 140 {
        return (0x08, vec![(u.clone(), u.len())]);
    }
    let mut chunks: Vec<Vec<u8>> = vec![];
    let mut i = 0;
    while i < u.len() {
        let mut end = (i + 134).min(u.len());
        if end < u.len() && (0xD8..=0xDB).contains(&u[end - 2]) {
            end -= 2; // not between a surrogate pair
        }
        chunks.push(u[i..end].to_vec());
        i = end;
    }
    let total = chunks.len() as u8;
    (
        0x08,
        chunks
            .iter()
            .enumerate()
            .map(|(k, c)| {
                let mut ud = vec![5, 0, 3, reff, total, k as u8 + 1];
                ud.extend_from_slice(c);
                (ud, 6 + c.len())
            })
            .collect(),
    )
}

/// An SMS-SUBMIT TPDU: relative validity of 4 days; `header`: ud starts with a user data header
pub fn sms_submit(to: &str, mr: u8, dcs: u8, ud: &[u8], udl: usize, header: bool) -> Vec<u8> {
    let first = 0x01 | 0x10 | if header { 0x40 } else { 0 };
    let (ton, num) = bcd(to);
    let digits = only(to, |c| c.is_ascii_digit()).len() as u8;
    let mut v = vec![first, mr, digits, ton];
    v.extend_from_slice(&num);
    v.extend_from_slice(&[0, dcs, 0xAA, udl as u8]);
    v.extend_from_slice(ud);
    v
}

pub fn rp_data_up(mr: u8, smsc: &str, tpdu: &[u8]) -> Vec<u8> {
    let (ton, num) = bcd(smsc);
    let mut v = vec![0 /* RP-DATA (up) */, mr, 0, num.len() as u8 + 1, ton];
    v.extend_from_slice(&num);
    v.push(tpdu.len() as u8);
    v.extend_from_slice(tpdu);
    v
}

/// RP-ACK with an empty SMS-DELIVER-REPORT
pub fn rp_ack_up(mr: u8) -> Vec<u8> {
    vec![2 /* RP-ACK (up) */, mr, 0x41, 2, 0, 0]
}

pub struct Rp {
    pub typ: u8,
    pub mr: u8,
    pub tpdu: Option<Vec<u8>>,
    pub cause: Option<u8>,
}

pub fn parse_rp(body: &[u8]) -> Option<Rp> {
    if body.len() < 2 {
        return None;
    }
    let (t, mr) = (body[0], body[1]);
    match t {
        1 => {
            // RP-DATA (down)
            let mut i = 2;
            i += 1 + *body.get(i)? as usize; // service centre
            i += 1 + *body.get(i)? as usize; // empty destination
            let n = *body.get(i)? as usize;
            Some(Rp { typ: t, mr, tpdu: Some(body.get(i + 1..i + 1 + n)?.to_vec()), cause: None })
        }
        4 | 5 => Some(Rp {
            typ: t,
            mr,
            tpdu: None,
            cause: (body.len() > 3 && body[2] != 0).then(|| body[3] & 0x7f),
        }),
        _ => Some(Rp { typ: t, mr, tpdu: None, cause: None }),
    }
}

pub struct Deliver {
    pub sender: String,
    pub text: String,
    pub part: Option<(u32, u8, u8)>, // (ref, total, seq)
    pub binary: bool,                // an 8-bit/WAP-push SMS (e.g. an MMS notification), not text
    pub data: Vec<u8>,               // a binary one's user data after the header (a WAP push PDU)
    pub pid: u8,                     // TP-PID; 0x40 is a "type 0" SMS: acknowledged, never shown
    pub mwi: Option<Mwi>,            // a message-waiting indication it carries
    pub shape: String,               // "PID 00 DCS C8 UDH 01 23": its form, for the log (no content)
}

/// A message-waiting indication in an SMS (TS 23.040 9.2.3.24.2 and .13, TS 23.038 4): networks
/// that don't answer the SIP message-summary subscription say "voicemail waiting" this way,
/// often in an SMS with no text at all
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mwi {
    pub kind: u8,           // 0 voicemail, 1 fax, 2 email, 3 other
    pub active: bool,       // messages waiting (false: the indication is cleared)
    pub count: Option<u32>, // how many, when it says
    pub store: bool,        // the text (if any) is to be kept; false: show the indication only
    pub how: &'static str,  // which form: "DCS", "UDH 01" or "UDH 23"
}

/// the Enhanced Voice Mail Information element (IEI 0x23): flags, the mailbox's access address
/// (an address field as in TP-OA), then the number of voice messages
fn enhanced_vm(v: &[u8]) -> Option<Mwi> {
    let flags = *v.first()?;
    let alen = *v.get(1)? as usize;
    let count = *v.get(3 + alen.div_ceil(2))? as u32;
    // a delete confirmation (bit 0) also carries how many are left
    Some(Mwi { kind: 0, active: count > 0, count: Some(count), store: flags & 0x10 != 0, how: "UDH 23" })
}

/// An SMS-DELIVER, or None if it is not one
pub fn parse_deliver(tp: &[u8]) -> Option<Deliver> {
    let first = *tp.first()?;
    if first & 3 != 0 {
        return None;
    }
    let n = *tp.get(1)? as usize;
    let ton = *tp.get(2)?;
    let oct_len = n.div_ceil(2);
    let addr = tp.get(3..3 + oct_len)?;
    let sender = if ton & 0x70 == 0x50 {
        gsm7_unpack(addr, n * 4 / 7, 0)
    } else {
        format!("{}{}", if ton & 0x70 == 0x10 { "+" } else { "" }, unbcd(addr))
    };
    let mut i = 3 + oct_len;
    let pid = *tp.get(i)?;
    let dcs = *tp.get(i + 1)?;
    let udl = *tp.get(i + 9)? as usize;
    let ud = tp.get(i + 10..)?;
    i = 0; // reuse
    let _ = i;
    let mut part = None;
    let mut hdr = 0usize;
    let mut ieis = Vec::new();
    let mut ported = false; // a port-addressing header: WAP push (MMS notifications ride this)
    // TS 23.038 4: DCS 0xC0-0xEF, the message waiting groups (discard/store GSM 7, store UCS2)
    let mut mwi = (0xC0..=0xEF).contains(&dcs).then(|| Mwi {
        kind: dcs & 3,
        active: dcs & 0x08 != 0,
        count: None,
        store: dcs & 0xF0 != 0xC0,
        how: "DCS",
    });
    if first & 0x40 != 0 && !ud.is_empty() {
        hdr = ud[0] as usize + 1;
        let mut j = 1;
        while j + 1 < hdr {
            let (iei, ln) = (ud[j], ud[j + 1] as usize);
            let v = &ud[(j + 2).min(ud.len())..(j + 2 + ln).min(ud.len())];
            ieis.push(format!("{iei:02X}"));
            if iei == 0 && ln == 3 {
                part = Some((v[0] as u32, v[1], v[2]));
            } else if iei == 8 && ln == 4 {
                part = Some(((v[0] as u32) << 8 | v[1] as u32, v[2], v[3]));
            } else if iei == 4 || iei == 5 {
                ported = true;
            } else if iei == 0x01 && v.len() == 2 {
                // Special SMS Message Indication: store bit, type, count (a header one wins over
                // the DCS's; an enhanced one wins over both)
                if mwi.is_none_or(|m| m.how != "UDH 23") {
                    mwi = Some(Mwi { kind: v[0] & 3, active: v[1] > 0, count: Some(v[1] as u32), store: v[0] & 0x80 != 0, how: "UDH 01" });
                }
            } else if iei == 0x23 {
                if let Some(m) = enhanced_vm(v) {
                    mwi = Some(m);
                }
            }
            j += 2 + ln;
        }
    }
    // 0 GSM, 1 8-bit, 2 UCS2; in the message waiting groups bit 3 is the indication, not the alphabet
    let alphabet = match dcs & 0xF0 {
        0xF0 => (dcs >> 2) & 1,
        0xC0 | 0xD0 => 0,
        0xE0 => 2,
        _ => (dcs >> 2) & 3,
    };
    let binary = alphabet == 1 || ported; // not a human-readable text SMS
    let body = &ud[hdr.min(ud.len())..];
    let shape = format!("PID {pid:02X} DCS {dcs:02X}{}", if ieis.is_empty() { String::new() } else { format!(" UDH {}", ieis.join(" ")) });
    if binary {
        // don't try to read a WAP/MMS payload as text; the caller shows a placeholder
        return Some(Deliver { sender, text: String::new(), part, binary: true, data: body.to_vec(), pid, mwi, shape });
    }
    let text = match alphabet {
        0 => {
            let fill = (7 - (hdr * 8) % 7) % 7;
            let count = udl.saturating_sub((hdr * 8 + 6) / 7);
            gsm7_unpack(body, count, fill as u32)
        }
        2 => {
            let u: Vec<u16> = body.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
            String::from_utf16_lossy(&u)
        }
        _ => body.iter().map(|&b| b as char).collect(),
    };
    Some(Deliver { sender, text, part, binary: false, data: vec![], pid, mwi, shape })
}

// ---- the store (libsqlite3 via dlopen) ----

mod sql {
    use std::ffi::{c_void, CString};
    use std::os::raw::c_char;
    use std::sync::OnceLock;

    const RTLD_NOW: i32 = 2;
    pub const ROW: i32 = 100;
    const TRANSIENT: isize = -1;

    #[allow(non_snake_case)]
    struct Api {
        open: unsafe extern "C" fn(*const c_char, *mut *mut c_void) -> i32,
        exec: unsafe extern "C" fn(*mut c_void, *const c_char, *const c_void, *const c_void, *mut *mut c_char) -> i32,
        prepare: unsafe extern "C" fn(*mut c_void, *const c_char, i32, *mut *mut c_void, *mut *const c_char) -> i32,
        bind_text: unsafe extern "C" fn(*mut c_void, i32, *const c_char, i32, isize) -> i32,
        bind_int64: unsafe extern "C" fn(*mut c_void, i32, i64) -> i32,
        step: unsafe extern "C" fn(*mut c_void) -> i32,
        column_text: unsafe extern "C" fn(*mut c_void, i32) -> *const u8,
        finalize: unsafe extern "C" fn(*mut c_void) -> i32,
        last_rowid: unsafe extern "C" fn(*mut c_void) -> i64,
    }

    unsafe impl Sync for Api {}
    unsafe impl Send for Api {}

    fn api() -> &'static Api {
        static A: OnceLock<Api> = OnceLock::new();
        A.get_or_init(|| unsafe {
            let name = CString::new("libsqlite3.so.0").unwrap();
            let h = dlopen(name.as_ptr(), RTLD_NOW);
            assert!(!h.is_null(), "cannot load libsqlite3.so.0");
            let g = |s: &str| {
                let c = CString::new(s).unwrap();
                let p = dlsym(h, c.as_ptr());
                assert!(!p.is_null(), "sqlite symbol missing: {s}");
                p
            };
            Api {
                open: std::mem::transmute(g("sqlite3_open")),
                exec: std::mem::transmute(g("sqlite3_exec")),
                prepare: std::mem::transmute(g("sqlite3_prepare_v2")),
                bind_text: std::mem::transmute(g("sqlite3_bind_text")),
                bind_int64: std::mem::transmute(g("sqlite3_bind_int64")),
                step: std::mem::transmute(g("sqlite3_step")),
                column_text: std::mem::transmute(g("sqlite3_column_text")),
                finalize: std::mem::transmute(g("sqlite3_finalize")),
                last_rowid: std::mem::transmute(g("sqlite3_last_insert_rowid")),
            }
        })
    }

    extern "C" {
        fn dlopen(path: *const c_char, flags: i32) -> *mut c_void;
        fn dlsym(handle: *mut c_void, sym: *const c_char) -> *mut c_void;
    }

    pub enum P {
        T(String),
        I(i64),
    }

    pub struct Db {
        h: *mut c_void,
    }
    unsafe impl Send for Db {}

    impl Db {
        pub fn open(path: &str) -> Option<Db> {
            let a = api();
            let mut h = std::ptr::null_mut();
            let c = CString::new(path).ok()?;
            if unsafe { (a.open)(c.as_ptr(), &mut h) } != 0 {
                return None;
            }
            Some(Db { h })
        }

        pub fn exec(&self, sql: &str) {
            let a = api();
            let c = CString::new(sql).unwrap();
            unsafe { (a.exec)(self.h, c.as_ptr(), std::ptr::null(), std::ptr::null(), std::ptr::null_mut()) };
        }

        fn prepare(&self, sql: &str, params: &[P]) -> *mut c_void {
            let a = api();
            let mut stmt = std::ptr::null_mut();
            let c = CString::new(sql).unwrap();
            unsafe { (a.prepare)(self.h, c.as_ptr(), -1, &mut stmt, std::ptr::null_mut()) };
            for (i, p) in params.iter().enumerate() {
                let idx = i as i32 + 1;
                match p {
                    P::T(s) => {
                        // bind the string's own bytes (CString rejects interior NUL, which a
                        // mis-decoded binary SMS has); SQLITE_TRANSIENT copies them at once
                        let b = s.as_bytes();
                        unsafe { (a.bind_text)(stmt, idx, b.as_ptr() as *const c_char, b.len() as i32, TRANSIENT) };
                    }
                    P::I(n) => unsafe {
                        (a.bind_int64)(stmt, idx, *n);
                    },
                }
            }
            stmt
        }

        /// INSERT/UPDATE/DELETE; returns the last inserted rowid
        pub fn run(&self, sql: &str, params: &[P]) -> i64 {
            let a = api();
            let stmt = self.prepare(sql, params);
            unsafe {
                (a.step)(stmt);
                (a.finalize)(stmt);
                (a.last_rowid)(self.h)
            }
        }

        /// The first column of every row, as text
        pub fn query_col(&self, sql: &str, params: &[P]) -> Vec<String> {
            let a = api();
            let stmt = self.prepare(sql, params);
            let mut out = vec![];
            unsafe {
                while (a.step)(stmt) == ROW {
                    let p = (a.column_text)(stmt, 0);
                    out.push(if p.is_null() {
                        String::new()
                    } else {
                        let mut n = 0;
                        while *p.add(n) != 0 {
                            n += 1;
                        }
                        String::from_utf8_lossy(std::slice::from_raw_parts(p, n)).into_owned()
                    });
                }
                (a.finalize)(stmt);
            }
            out
        }
    }
}

pub const SMS_DB: &str = "/var/lib/titan-ims/messages.sqlite3";

/// Messages on the phone, root's only: never in a log
pub struct Inbox {
    db: sql::Db,
}

impl Inbox {
    pub fn open() -> Inbox {
        Self::at(SMS_DB)
    }

    pub fn at(path: &str) -> Inbox {
        if let Some(dir) = std::path::Path::new(path).parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let db = sql::Db::open(path).expect("open the messages database");
        // the Messages app reads and marks it from the session (the titan group); SQLite gives
        // its -wal and -shm files the same owner and mode
        let _ = titan_session::share(path, 0o660, 0o600);
        db.exec("PRAGMA journal_mode=WAL"); // the messaging app reads while this writes
        db.exec(
            "CREATE TABLE IF NOT EXISTS messages (id INTEGER PRIMARY KEY, at INTEGER, peer TEXT, dir TEXT, body TEXT, state TEXT);\
             CREATE TABLE IF NOT EXISTS parts (peer TEXT, ref INTEGER, total INTEGER, seq INTEGER, body TEXT, at INTEGER,\
             PRIMARY KEY (peer, ref, total, seq));",
        );
        // who wrote an incoming message in a group thread (its peer is the group's numbers);
        // NULL elsewhere. Added 2026-12-11: older stores get the column, their rows stay NULL
        if db.query_col("SELECT 1 FROM pragma_table_info('messages') WHERE name = 'sender'", &[]).is_empty() {
            db.exec("ALTER TABLE messages ADD COLUMN sender TEXT");
        }
        Inbox { db }
    }

    pub fn add(&self, peer: &str, direction: &str, body: &str, state: &str) -> i64 {
        self.db.run(
            "INSERT INTO messages (at, peer, dir, body, state) VALUES (?,?,?,?,?)",
            &[sql::P::I(now() as i64), sql::P::T(peer.into()), sql::P::T(direction.into()), sql::P::T(body.into()), sql::P::T(state.into())],
        )
    }

    /// an incoming message in a group thread, with who wrote it
    pub fn add_from(&self, peer: &str, body: &str, state: &str, sender: &str) -> i64 {
        self.db.run(
            "INSERT INTO messages (at, peer, dir, body, state, sender) VALUES (?,?,'in',?,?,?)",
            &[sql::P::I(now() as i64), sql::P::T(peer.into()), sql::P::T(body.into()), sql::P::T(state.into()), sql::P::T(sender.into())],
        )
    }

    /// a group message's writer, once known (a retried download over its placeholder)
    pub fn set_sender(&self, mid: i64, sender: &str) {
        self.db.run("UPDATE messages SET sender=? WHERE id=?", &[sql::P::T(sender.into()), sql::P::I(mid)]);
    }

    /// a stored message's writer (tests)
    #[cfg(test)]
    pub fn sender(&self, mid: i64) -> Option<String> {
        self.db.query_col("SELECT sender FROM messages WHERE id=? AND sender IS NOT NULL", &[sql::P::I(mid)]).into_iter().next()
    }

    /// a stored message's text and state (a downloaded MMS over its placeholder)
    pub fn set_body(&self, mid: i64, body: &str, state: &str) {
        self.db.run("UPDATE messages SET body=?, state=? WHERE id=?", &[sql::P::T(body.into()), sql::P::T(state.into()), sql::P::I(mid)]);
    }

    pub fn set_state(&self, mid: i64, state: &str) {
        self.db.run("UPDATE messages SET state=? WHERE id=?", &[sql::P::T(state.into()), sql::P::I(mid)]);
    }

    /// The whole message once its last part is in, else None
    pub fn add_part(&self, peer: &str, part: (u32, u8, u8), text: &str) -> Option<String> {
        let (reff, total, seq) = part;
        let t = now() as i64;
        self.db.run(
            "INSERT OR REPLACE INTO parts VALUES (?,?,?,?,?,?)",
            &[sql::P::T(peer.into()), sql::P::I(reff as i64), sql::P::I(total as i64), sql::P::I(seq as i64), sql::P::T(text.into()), sql::P::I(t)],
        );
        self.db.run("DELETE FROM parts WHERE at < ?", &[sql::P::I(t - 7 * 86400)]);
        let rows = self.db.query_col(
            "SELECT body FROM parts WHERE peer=? AND ref=? AND total=? ORDER BY seq",
            &[sql::P::T(peer.into()), sql::P::I(reff as i64), sql::P::I(total as i64)],
        );
        if rows.len() == total as usize {
            self.db.run(
                "DELETE FROM parts WHERE peer=? AND ref=? AND total=?",
                &[sql::P::T(peer.into()), sql::P::I(reff as i64), sql::P::I(total as i64)],
            );
            return Some(rows.concat());
        }
        None
    }
}

/// A national number as E.164, for SMS peers (the Python's own rule here)
pub fn sms_number(to: &str) -> String {
    crate::util::e164(&only(to, |c| c.is_ascii_digit() || c == '+'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inbox_keeps_a_group_messages_sender() {
        let dir = std::env::temp_dir().join(format!("titan-ims-sender-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("m.sqlite3");
        let path = path.to_str().unwrap();
        // a store from before the column: opening adds it, and the old row stays NULL
        {
            let old = sql::Db::open(path).unwrap();
            old.exec("CREATE TABLE messages (id INTEGER PRIMARY KEY, at INTEGER, peer TEXT, dir TEXT, body TEXT, state TEXT)");
            old.run("INSERT INTO messages (at, peer, dir, body, state) VALUES (1,'+15550000001','in','hi','read')", &[]);
        }
        let inbox = Inbox::at(path);
        assert_eq!(inbox.sender(1), None);
        let m = inbox.add_from("+15550000001,+15550000002", "hello", "new", "+15550000002");
        assert_eq!(inbox.sender(m).as_deref(), Some("+15550000002"));
        let p = inbox.add("+15550000001,+15550000002", "in", "[MMS - not downloaded]", "new");
        assert_eq!(inbox.sender(p), None);
        inbox.set_sender(p, "+15550000001");
        assert_eq!(inbox.sender(p).as_deref(), Some("+15550000001"));
        // opened again: the column is there once
        drop(inbox);
        let again = Inbox::at(path);
        assert_eq!(again.sender(m).as_deref(), Some("+15550000002"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn gsm7_roundtrip() {
        let s = gsm7_septets("Hi! €100?").unwrap();
        let packed = gsm7_pack(&s, 0);
        assert_eq!(gsm7_unpack(&packed, s.len(), 0), "Hi! €100?");
        assert!(gsm7_septets("emoji 😀").is_none());
    }

    #[test]
    fn numbers() {
        let (ton, num) = bcd("+15551234567");
        assert_eq!(ton, 0x91);
        assert_eq!(unbcd(&num), "15551234567");
        let (ton, _) = bcd("5551234");
        assert_eq!(ton, 0x81);
        assert_eq!(sms_number("(555) 123-4567"), "+15551234567");
    }

    #[test]
    fn submit_and_deliver() {
        // build a SUBMIT, then read the same address/text back through a DELIVER we hand-make
        let (dcs, parts) = sms_parts("Test message");
        assert_eq!(dcs, 0x00);
        assert_eq!(parts.len(), 1);
        // a GSM-7 DELIVER: first=0x00, OA +1555 (11 digits), proto 0, dcs 0, scts 7, udl, ud
        let (_, oa) = bcd("+15551234567");
        let sept = gsm7_septets("Hello").unwrap();
        let mut tp = vec![0x00, 11, 0x91];
        tp.extend_from_slice(&oa);
        tp.extend_from_slice(&[0, 0]); // proto, dcs
        tp.extend_from_slice(&[0u8; 7]); // scts
        tp.push(sept.len() as u8);
        tp.extend_from_slice(&gsm7_pack(&sept, 0));
        let d = parse_deliver(&tp).unwrap();
        assert_eq!(d.sender, "+15551234567");
        assert_eq!(d.text, "Hello");
        assert!(d.part.is_none());
        assert!(!d.binary);
    }

    /// a DELIVER from "128" with the given first octet, PID, DCS and user data (UDL = its length)
    fn deliver_from_128(first: u8, pid: u8, dcs: u8, ud: &[u8], udl: u8) -> Vec<u8> {
        let (_, oa) = bcd("128");
        let mut tp = vec![first, 3, 0x81];
        tp.extend_from_slice(&oa);
        tp.extend_from_slice(&[pid, dcs]);
        tp.extend_from_slice(&[0u8; 7]);
        tp.push(udl);
        tp.extend_from_slice(ud);
        tp
    }

    #[test]
    fn voicemail_indications() {
        // DCS "discard, voicemail active" with no text: the indication only
        let d = parse_deliver(&deliver_from_128(0x00, 0, 0xC8, &[], 0)).unwrap();
        assert_eq!(d.sender, "128");
        assert_eq!(d.text, "");
        assert_eq!(d.mwi, Some(Mwi { kind: 0, active: true, count: None, store: false, how: "DCS" }));
        // DCS "store, voicemail cleared"; the text is GSM 7 even though bit 3 is set elsewhere
        let sept = gsm7_septets("Hi").unwrap();
        let d = parse_deliver(&deliver_from_128(0x00, 0, 0xD0, &gsm7_pack(&sept, 0), 2)).unwrap();
        assert_eq!(d.text, "Hi");
        assert_eq!(d.mwi.map(|m| (m.active, m.store)), Some((false, true)));
        // UDH special SMS indication: discard, voicemail, 3 waiting; no text after the header
        let d = parse_deliver(&deliver_from_128(0x40, 0, 0x00, &[4, 0x01, 2, 0x00, 3], 5)).unwrap();
        assert_eq!(d.text, "");
        assert_eq!(d.mwi, Some(Mwi { kind: 0, active: true, count: Some(3), store: false, how: "UDH 01" }));
        // enhanced voice mail notification: access address of 3 digits, then 2 messages
        let (_, a) = bcd("123");
        let mut ie = vec![0x00, 3, 0x81];
        ie.extend_from_slice(&a);
        ie.extend_from_slice(&[2, 0]);
        let mut ud = vec![(ie.len() + 2) as u8, 0x23, ie.len() as u8];
        ud.extend_from_slice(&ie);
        let n = ud.len() as u8;
        let d = parse_deliver(&deliver_from_128(0x40, 0, 0x04, &ud, n)).unwrap();
        assert_eq!(d.mwi.map(|m| (m.active, m.count, m.how)), Some((true, Some(2), "UDH 23")));
        // a plain text has none; a type 0 SMS is marked by its PID
        let d = parse_deliver(&deliver_from_128(0x00, 0x40, 0x00, &[], 0)).unwrap();
        assert_eq!((d.pid, d.mwi), (0x40, None));
    }

    #[test]
    fn rp_messages() {
        let ack = rp_ack_up(7);
        let r = parse_rp(&ack).unwrap();
        assert_eq!(r.typ, 2);
        assert_eq!(r.mr, 7);
    }
}
