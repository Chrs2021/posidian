//! Small things the rest shares: the log, programs, randomness, MD5, base64, JSON, and the
//! few text patterns SIP needs.
use std::collections::HashMap;
use std::io::Read;
use std::process::{Command, Stdio};
use std::thread::{self, sleep};
use std::time::{Duration, Instant, SystemTime};

pub const WAKE_LOCK: &str = "titan-ims";

pub fn log(s: &str) {
    println!("{s}");
}

/// Seconds since the epoch
pub fn now() -> f64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

/// Seconds of time awake: CLOCK_MONOTONIC, which stands still while the phone is suspended. For
/// timers that should not all fall due the moment the phone wakes from a long sleep.
pub fn awake_s() -> f64 {
    #[repr(C)]
    struct Timespec {
        sec: i64,
        nsec: i64,
    }
    extern "C" {
        fn clock_gettime(clock: i32, ts: *mut Timespec) -> i32;
    }
    let mut ts = Timespec { sec: 0, nsec: 0 };
    unsafe { clock_gettime(1, &mut ts) }; // CLOCK_MONOTONIC
    ts.sec as f64 + ts.nsec as f64 * 1e-9
}

/// A wake lock that lapses, so a daemon that dies doesn't keep the phone awake
pub fn stay_awake(seconds: u64) {
    let _ = std::fs::write("/sys/power/wake_lock", format!("{WAKE_LOCK} {}", seconds * 1_000_000_000));
}

/// A program's exit code and output (1 and nothing when it can't start or overruns)
pub fn run_t(c: &[&str], timeout: u64) -> (i32, String) {
    let Ok(mut child) = Command::new(c[0])
        .args(&c[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return (1, String::new());
    };
    let mut pipe = child.stdout.take().unwrap();
    let reader = thread::spawn(move || {
        let mut v = vec![];
        let _ = pipe.read_to_end(&mut v);
        String::from_utf8_lossy(&v).into_owned() // a tool's output may not be UTF-8
    });
    let end = Instant::now() + Duration::from_secs(timeout);
    loop {
        match child.try_wait() {
            Ok(Some(st)) => return (st.code().unwrap_or(1), reader.join().unwrap_or_default()),
            Ok(None) if Instant::now() < end => sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return (1, String::new());
            }
        }
    }
}

pub fn run(c: &[&str]) -> (i32, String) {
    run_t(c, 15)
}

// ---- randomness ----

pub fn random_bytes(n: usize) -> Vec<u8> {
    let mut b = vec![0u8; n];
    if std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).is_err() {
        // no urandom: mix the clock, never seen in practice
        let t = now().to_bits();
        for (i, x) in b.iter_mut().enumerate() {
            *x = (t >> ((i % 8) * 8)) as u8 ^ i as u8;
        }
    }
    b
}

pub fn token_hex(n: usize) -> String {
    hex(&random_bytes(n))
}

pub fn rand_below(n: u64) -> u64 {
    let b = random_bytes(8);
    u64::from_le_bytes(b.try_into().unwrap()) % n.max(1)
}

/// lo <= x < hi
pub fn randrange(lo: u64, hi: u64) -> u64 {
    lo + rand_below(hi - lo)
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

/// What kind of identity a URI is, with nothing of it: for logs
pub fn shape(uri: &str) -> String {
    let (scheme, rest) = if let Some(r) = uri.strip_prefix("sips:") {
        ("sips", r)
    } else if let Some(r) = uri.strip_prefix("sip:") {
        ("sip", r)
    } else if let Some(r) = uri.strip_prefix("tel:") {
        ("tel", r)
    } else {
        return "other".to_string();
    };
    let r = rest.strip_prefix('+').unwrap_or(rest);
    let n = r.chars().take_while(|c| c.is_ascii_digit()).count();
    let plus = uri.chars().take(6).any(|c| c == '+');
    format!("{scheme}:{}{n} digits{}", if plus { "+" } else { "" }, if uri.contains('@') { "@domain" } else { "" })
}

// ---- MD5 (RFC 1321), for the digest ----

pub fn md5(data: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9,
        14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15,
        21, 6, 10, 15, 21,
    ];
    let k: Vec<u32> = (0..64).map(|i| ((i as f64 + 1.0).sin().abs() * 4294967296.0) as u32).collect();
    let (mut a0, mut b0, mut c0, mut d0) = (0x67452301u32, 0xefcdab89u32, 0x98badcfeu32, 0x10325476u32);
    let mut msg = data.to_vec();
    let bits = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bits.to_le_bytes());
    for chunk in msg.chunks(64) {
        let m: Vec<u32> = chunk.chunks(4).map(|w| u32::from_le_bytes(w.try_into().unwrap())).collect();
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let f = f.wrapping_add(a).wrapping_add(k[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f.rotate_left(S[i]));
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }
    let mut out = [0u8; 16];
    for (i, v) in [a0, b0, c0, d0].iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
    out
}

pub fn md5_hex(data: &[u8]) -> String {
    hex(&md5(data))
}

// ---- base64 ----

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn b64encode(data: &[u8]) -> String {
    let mut o = String::new();
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                o.push(B64[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                o.push('=');
            }
        }
    }
    o
}

/// Lenient, as Python's: characters outside the alphabet are skipped
pub fn b64decode(s: &str) -> Vec<u8> {
    let mut out = vec![];
    let (mut acc, mut n) = (0u32, 0);
    for c in s.bytes() {
        if c == b'=' {
            break;
        }
        let Some(v) = B64.iter().position(|&x| x == c) else { continue };
        acc = acc << 6 | v as u32;
        n += 6;
        if n >= 8 {
            n -= 8;
            out.push((acc >> n) as u8);
        }
    }
    out
}

// ---- SIP text ----

fn word(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '-'
}

/// key=value and key="value" pairs, keys lower-cased, as `([\w-]+)=("[^"]*"|[^,;\s]+)`
pub fn params(s: &str) -> HashMap<String, String> {
    let c: Vec<char> = s.chars().collect();
    let mut out = HashMap::new();
    let mut i = 0;
    while i < c.len() {
        if !word(c[i]) {
            i += 1;
            continue;
        }
        let mut j = i;
        while j < c.len() && word(c[j]) {
            j += 1;
        }
        if j >= c.len() || c[j] != '=' {
            i = j;
            continue;
        }
        let v0 = j + 1;
        let mut end = v0;
        let quoted_end = (c.get(v0) == Some(&'"')).then(|| c[v0 + 1..].iter().position(|&x| x == '"')).flatten();
        if let Some(q) = quoted_end {
            end = v0 + 1 + q + 1;
        } else {
            while end < c.len() && !(c[end] == ',' || c[end] == ';' || c[end].is_whitespace()) {
                end += 1;
            }
        }
        if end == v0 {
            i = j + 1;
            continue;
        }
        let key: String = c[i..j].iter().collect::<String>().to_lowercase();
        let val: String = c[v0..end].iter().collect::<String>().trim_matches('"').to_string();
        out.insert(key, val);
        i = end;
    }
    out
}

/// Every `<...>` in a header
pub fn angles(s: &str) -> Vec<String> {
    let mut out = vec![];
    let mut rest = s;
    while let Some(i) = rest.find('<') {
        let after = &rest[i + 1..];
        match after.find('>') {
            Some(0) => rest = after,
            Some(j) => {
                out.push(after[..j].to_string());
                rest = &after[j + 1..];
            }
            None => break,
        }
    }
    out
}

pub fn first_angle(s: &str) -> Option<String> {
    angles(s).into_iter().next()
}

pub fn only(s: &str, keep: impl Fn(char) -> bool) -> String {
    s.chars().filter(|&c| keep(c)).collect()
}

pub fn all_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// A national number as E.164 (+1 for ten digits, + for eleven starting with 1)
pub fn e164(n: &str) -> String {
    if n.len() == 10 && all_digits(n) {
        format!("+1{n}")
    } else if n.len() == 11 && n.starts_with('1') && all_digits(n) {
        format!("+{n}")
    } else {
        n.to_string()
    }
}

// ---- JSON: the control socket's lines ----

#[derive(Debug, Clone, PartialEq)]
pub enum J {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<J>),
    Obj(Vec<(String, J)>),
}

impl J {
    pub fn get(&self, k: &str) -> Option<&J> {
        match self {
            J::Obj(v) => v.iter().rev().find(|(n, _)| n == k).map(|(_, v)| v),
            _ => None,
        }
    }

    /// Python's str() of it
    pub fn py_str(&self) -> String {
        match self {
            J::Null => "None".into(),
            J::Bool(b) => if *b { "True" } else { "False" }.into(),
            J::Num(n) if n.fract() == 0.0 && n.abs() < 1e15 => format!("{}", *n as i64),
            J::Num(n) => format!("{n}"),
            J::Str(s) => s.clone(),
            other => dumps(other),
        }
    }

    /// Python's bool() of it
    pub fn truthy(&self) -> bool {
        match self {
            J::Null => false,
            J::Bool(b) => *b,
            J::Num(n) => *n != 0.0,
            J::Str(s) => !s.is_empty(),
            J::Arr(a) => !a.is_empty(),
            J::Obj(o) => !o.is_empty(),
        }
    }

    pub fn int(&self) -> Option<i64> {
        match self {
            J::Num(n) if n.fract() == 0.0 => Some(*n as i64),
            J::Bool(b) => Some(*b as i64),
            _ => None,
        }
    }
}

pub fn str_field(d: &J, k: &str) -> String {
    d.get(k).map_or(String::new(), J::py_str)
}

pub fn parse_json(s: &str) -> Option<J> {
    let c: Vec<char> = s.chars().collect();
    let mut i = 0;
    let v = value(&c, &mut i)?;
    skip_ws(&c, &mut i);
    (i == c.len()).then_some(v)
}

fn skip_ws(c: &[char], i: &mut usize) {
    while *i < c.len() && c[*i].is_whitespace() {
        *i += 1;
    }
}

fn value(c: &[char], i: &mut usize) -> Option<J> {
    skip_ws(c, i);
    match *c.get(*i)? {
        '{' => {
            *i += 1;
            let mut o = vec![];
            skip_ws(c, i);
            if c.get(*i) == Some(&'}') {
                *i += 1;
                return Some(J::Obj(o));
            }
            loop {
                skip_ws(c, i);
                let J::Str(k) = string(c, i)? else { return None };
                skip_ws(c, i);
                if c.get(*i) != Some(&':') {
                    return None;
                }
                *i += 1;
                o.push((k, value(c, i)?));
                skip_ws(c, i);
                match c.get(*i)? {
                    ',' => *i += 1,
                    '}' => {
                        *i += 1;
                        return Some(J::Obj(o));
                    }
                    _ => return None,
                }
            }
        }
        '[' => {
            *i += 1;
            let mut a = vec![];
            skip_ws(c, i);
            if c.get(*i) == Some(&']') {
                *i += 1;
                return Some(J::Arr(a));
            }
            loop {
                a.push(value(c, i)?);
                skip_ws(c, i);
                match c.get(*i)? {
                    ',' => *i += 1,
                    ']' => {
                        *i += 1;
                        return Some(J::Arr(a));
                    }
                    _ => return None,
                }
            }
        }
        '"' => string(c, i),
        't' | 'f' | 'n' => {
            for (w, v) in [("true", J::Bool(true)), ("false", J::Bool(false)), ("null", J::Null)] {
                let wc: Vec<char> = w.chars().collect();
                if c[*i..].starts_with(&wc) {
                    *i += wc.len();
                    return Some(v);
                }
            }
            None
        }
        _ => {
            let start = *i;
            while *i < c.len() && matches!(c[*i], '-' | '+' | '.' | 'e' | 'E' | '0'..='9') {
                *i += 1;
            }
            c[start..*i].iter().collect::<String>().parse().ok().map(J::Num)
        }
    }
}

fn string(c: &[char], i: &mut usize) -> Option<J> {
    if c.get(*i) != Some(&'"') {
        return None;
    }
    *i += 1;
    let mut units: Vec<u16> = vec![];
    let mut s = String::new();
    let flush = |units: &mut Vec<u16>, s: &mut String| {
        if !units.is_empty() {
            *s += &String::from_utf16_lossy(units);
            units.clear();
        }
    };
    loop {
        let ch = *c.get(*i)?;
        *i += 1;
        match ch {
            '"' => {
                flush(&mut units, &mut s);
                return Some(J::Str(s));
            }
            '\\' => {
                let e = *c.get(*i)?;
                *i += 1;
                if e == 'u' {
                    let h: String = c.get(*i..*i + 4)?.iter().collect();
                    *i += 4;
                    units.push(u16::from_str_radix(&h, 16).ok()?);
                    continue;
                }
                flush(&mut units, &mut s);
                s.push(match e {
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    'b' => '\u{8}',
                    'f' => '\u{c}',
                    other => other,
                });
            }
            other => {
                flush(&mut units, &mut s);
                s.push(other);
            }
        }
    }
}

/// As Python's json.dumps: ", " and ": " separators, non-ASCII as \u escapes
pub fn dumps(v: &J) -> String {
    match v {
        J::Null => "null".into(),
        J::Bool(b) => b.to_string(),
        J::Num(n) if n.fract() == 0.0 && n.abs() < 1e15 => format!("{}", *n as i64),
        J::Num(n) => format!("{n}"),
        J::Str(s) => {
            let mut o = String::from("\"");
            for ch in s.chars() {
                match ch {
                    '"' => o += "\\\"",
                    '\\' => o += "\\\\",
                    '\n' => o += "\\n",
                    '\r' => o += "\\r",
                    '\t' => o += "\\t",
                    '\u{8}' => o += "\\b",
                    '\u{c}' => o += "\\f",
                    c if (c as u32) < 0x20 || (c as u32) > 0x7e => {
                        let mut b = [0u16; 2];
                        for u in c.encode_utf16(&mut b) {
                            o += &format!("\\u{u:04x}");
                        }
                    }
                    c => o.push(c),
                }
            }
            o + "\""
        }
        J::Arr(a) => format!("[{}]", a.iter().map(dumps).collect::<Vec<_>>().join(", ")),
        J::Obj(o) => format!(
            "{{{}}}",
            o.iter().map(|(k, v)| format!("{}: {}", dumps(&J::Str(k.clone())), dumps(v))).collect::<Vec<_>>().join(", ")
        ),
    }
}

/// A JSON object from pairs
pub fn obj(pairs: Vec<(&str, J)>) -> J {
    J::Obj(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

pub fn js(s: &str) -> J {
    J::Str(s.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digests() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"The quick brown fox jumps over the lazy dog"), "9e107d9d372bb6826bd81d3542a419d6");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        let long = b"12345678901234567890123456789012345678901234567890123456789012345678901234567890";
        assert_eq!(md5_hex(long), "57edf4a22be3c955ac49da2e2107b67a"); // RFC 1321, two blocks
        assert_eq!(b64encode(b"hello!?"), "aGVsbG8hPw==");
        assert_eq!(b64decode("aGVsbG8hPw=="), b"hello!?");
        assert_eq!(b64decode("aGVs\r\nbG8h"), b"hello!");
    }

    #[test]
    fn sip_params() {
        let p = params(r#"Digest realm="ims.example.org",nonce="ab=cd==",algorithm=AKAv1-MD5,qop="auth,auth-int""#);
        assert_eq!(p["realm"], "ims.example.org");
        assert_eq!(p["nonce"], "ab=cd==");
        assert_eq!(p["algorithm"], "AKAv1-MD5");
        assert_eq!(p["qop"], "auth,auth-int");
        let s = params("ipsec-3gpp; q=0.1; alg=hmac-sha-1-96;spi-c=123;port-s=5062");
        assert_eq!(s["q"], "0.1");
        assert_eq!(s["spi-c"], "123");
        assert_eq!(params("x=1;tag=abc")["tag"], "abc");
        assert_eq!(angles("<sip:a@b>;x, <tel:+1>"), vec!["sip:a@b", "tel:+1"]);
        assert_eq!(shape("sip:+15551234567@ims.example.org"), "sip:+11 digits@domain");
        assert_eq!(shape("tel:+15551234567"), "tel:+11 digits");
        assert_eq!(shape("urn:x"), "other");
        assert_eq!(e164("5551234567"), "+15551234567");
        assert_eq!(e164("15551234567"), "+15551234567");
        assert_eq!(e164("+44123"), "+44123");
    }

    #[test]
    fn json() {
        let v = parse_json(r#"{"cmd": "sms", "to": "555", "text": "hi 😀 \"x\"", "id": 3, "on": true}"#).unwrap();
        assert_eq!(str_field(&v, "cmd"), "sms");
        assert_eq!(str_field(&v, "text"), "hi 😀 \"x\"");
        assert_eq!(v.get("id").and_then(J::int), Some(3));
        assert!(v.get("on").unwrap().truthy());
        assert_eq!(str_field(&v, "id"), "3");
        assert_eq!(
            dumps(&obj(vec![("ev", js("call")), ("id", J::Num(1.0)), ("on", J::Bool(true)), ("t", js("é"))])),
            "{\"ev\": \"call\", \"id\": 1, \"on\": true, \"t\": \"\\u00e9\"}"
        );
        assert!(parse_json("{bad").is_none());
    }
}
