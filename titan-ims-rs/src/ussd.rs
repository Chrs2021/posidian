//! USSD over IMS (USSI, TS 24.390): the bodies and URIs. A code goes out in an INVITE whose
//! Request-URI is the code as a dialstring (RFC 4967) and whose body is multipart/mixed: an SDP
//! offer with port 0 (no media) and an application/vnd.3gpp.ussd+xml document. The network asks
//! for more in INFO requests (Info-Package g.3gpp.ussd), we answer in INFO, and it ends the
//! session with a BYE carrying the final text or an <error-code>. The session itself is in ua.rs.
use crate::sip::{find_sub, Msg};

pub const CTYPE: &str = "application/vnd.3gpp.ussd+xml";
pub const PACKAGE: &str = "g.3gpp.ussd";
const BOUNDARY: &str = "titan-ussd-boundary";

/// A plausible USSD code: digits, * and #, ending in # (1-160 characters)
pub fn valid_code(code: &str) -> bool {
    !code.is_empty() && code.len() <= 160 && code.ends_with('#') && code.bytes().all(|b| b.is_ascii_digit() || b == b'*' || b == b'#')
}

/// The USSD service URI: the code as a dialstring in the home domain (TS 24.390 4.5.4.1)
pub fn dialstring_uri(code: &str, domain: &str) -> String {
    format!("sip:{};phone-context={domain}@{domain};user=dialstring", code.replace('#', "%23"))
}

pub fn xml_escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&apos;"),
            c => o.push(c),
        }
    }
    o
}

pub fn xml_unescape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        o.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(j) = rest.find(';').filter(|&j| j <= 10) else {
            o.push('&');
            rest = &rest[1..];
            continue;
        };
        let ent = &rest[1..j];
        let c = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ if ent.starts_with("#x") || ent.starts_with("#X") => u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32),
            _ if ent.starts_with('#') => ent[1..].parse::<u32>().ok().and_then(char::from_u32),
            _ => None,
        };
        match c {
            Some(c) => {
                o.push(c);
                rest = &rest[j + 1..];
            }
            None => {
                o.push('&');
                rest = &rest[1..];
            }
        }
    }
    o.push_str(rest);
    o
}

fn ussd_xml(text: Option<&str>, error: Option<u32>) -> String {
    let mut x = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n<ussd-data>\r\n<language>en</language>\r\n");
    if let Some(t) = text {
        x += &format!("<ussd-string>{}</ussd-string>\r\n", xml_escape(t));
    }
    if let Some(e) = error {
        x += &format!("<error-code>{e}</error-code>\r\n");
    }
    x += "</ussd-data>\r\n";
    x
}

/// The INVITE's multipart body and its Content-Type: an SDP offer with port 0 and the code
pub fn invite_body(code: &str, addr: &str, version: u32) -> (String, Vec<u8>) {
    let sdp = format!(
        "v=0\r\no=- {version} {version} IN IP6 {addr}\r\ns=-\r\nc=IN IP6 {addr}\r\nt=0 0\r\n\
         m=audio 0 RTP/AVP 104 102 100\r\na=rtpmap:104 AMR-WB/16000/1\r\na=rtpmap:102 AMR/8000/1\r\n\
         a=rtpmap:100 telephone-event/16000\r\n"
    );
    let body = format!(
        "--{BOUNDARY}\r\nContent-Type: application/sdp\r\n\r\n{sdp}\r\n--{BOUNDARY}\r\nContent-Type: {CTYPE}\r\n\
         Content-Disposition: render;handling=optional\r\n\r\n{}\r\n--{BOUNDARY}--\r\n",
        ussd_xml(Some(code), None)
    );
    (format!("multipart/mixed;boundary={BOUNDARY}"), body.into_bytes())
}

/// An INFO body: the user's answer, or an error code when there is none to give
pub fn info_body(text: Option<&str>, error: Option<u32>) -> Vec<u8> {
    ussd_xml(text, error).into_bytes()
}

/// What a USSD document says
#[derive(Debug, Default, PartialEq)]
pub struct Data {
    pub text: Option<String>,
    pub error: Option<i64>,
    /// <UnstructuredSS-Notify>: no answer expected
    pub notify: bool,
}

fn element<'a>(x: &'a str, name: &str) -> Option<&'a str> {
    let open = format!("<{name}");
    let i = x.find(&open)?;
    let after = &x[i + open.len()..];
    // <name/> or <name attr...>
    let gt = after.find('>')?;
    if after[..gt].ends_with('/') {
        return Some("");
    }
    if !after[..gt].is_empty() && !after.starts_with(|c: char| c.is_whitespace()) {
        return element(&x[i + open.len()..], name); // a longer name with this prefix
    }
    let inner = &after[gt + 1..];
    let end = inner.find(&format!("</{name}"))?;
    Some(&inner[..end])
}

fn text_of(inner: &str) -> String {
    let t = inner.trim();
    match t.strip_prefix("<![CDATA[").and_then(|r| r.strip_suffix("]]>")) {
        Some(c) => c.to_string(),
        None => xml_unescape(t),
    }
}

pub fn parse_xml(x: &str) -> Data {
    Data {
        text: element(x, "ussd-string").map(text_of),
        // 0 is not a defined code: T-Mobile's USSI server sent it with a success message (2026-11-09)
        error: element(x, "error-code").and_then(|e| text_of(e).trim().parse().ok()).filter(|&e: &i64| e != 0),
        notify: x.contains("UnstructuredSS-Notify"),
    }
}

/// The USSD document in a message: the whole body, or the matching part of a multipart one
pub fn parse(m: &Msg) -> Option<Data> {
    let ct = m.get("content-type").or_else(|| m.get("c")).unwrap_or("").to_string();
    let low = ct.to_ascii_lowercase();
    if low.starts_with(CTYPE) {
        return Some(parse_xml(&String::from_utf8_lossy(&m.body)));
    }
    if !low.starts_with("multipart/") {
        return None;
    }
    let b = ct.split(';').find_map(|p| p.trim().strip_prefix("boundary=").or_else(|| p.trim().strip_prefix("Boundary=")))?.trim_matches('"').to_string();
    let delim = format!("--{b}");
    let body = &m.body;
    let mut pos = 0;
    let mut parts = vec![];
    while let Some(i) = find_sub(&body[pos..], delim.as_bytes()) {
        let start = pos + i + delim.len();
        parts.push(start);
        pos = start;
    }
    for w in parts.windows(2) {
        let part = &body[w[0]..w[1] - delim.len()];
        let Some(h) = find_sub(part, b"\r\n\r\n") else { continue };
        let head = String::from_utf8_lossy(&part[..h]).to_ascii_lowercase();
        if head.contains(CTYPE) {
            return Some(parse_xml(&String::from_utf8_lossy(&part[h + 4..])));
        }
    }
    None
}

/// The standard's error codes (TS 24.390 5.1.3.3), anything else is "unspecified"
pub fn error_text(code: i64) -> &'static str {
    match code {
        2 => "language or alphabet not supported",
        3 => "unexpected data value",
        4 => "USSD busy",
        _ => "error, unspecified",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(ct: &str, body: &[u8]) -> Msg {
        let mut raw = format!("BYE sip:x SIP/2.0\r\nContent-Type: {ct}\r\nContent-Length: {}\r\n\r\n", body.len()).into_bytes();
        raw.extend_from_slice(body);
        Msg::parse(&raw)
    }

    #[test]
    fn uri_and_codes() {
        assert_eq!(dialstring_uri("*135#", "home1.net"), "sip:*135%23;phone-context=home1.net@home1.net;user=dialstring");
        assert!(valid_code("*#100#") && valid_code("#225#") && valid_code("*135*1#"));
        assert!(!valid_code("12345") && !valid_code("*1<#") && !valid_code(""));
    }

    #[test]
    fn spec_example_bye() {
        // TS 24.390 table A.2-24, line breaks as in the spec
        let x = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n<ussd-data>\r\n<language>en</language>\r\n<ussd-string>Hello, your credit is $175.50. Thanks &amp; bye</ussd-string>\r\n</ussd-data>";
        let d = parse(&msg("application/vnd.3gpp.ussd+xml", x.as_bytes())).unwrap();
        assert_eq!(d.text.as_deref(), Some("Hello, your credit is $175.50. Thanks & bye"));
        assert_eq!(d.error, None);
        assert!(!d.notify);
    }

    #[test]
    fn error_and_ext() {
        let x = "<ussd-data><language>en</language><error-code>4</error-code><anyExt><UnstructuredSS-Notify/></anyExt></ussd-data>";
        let d = parse_xml(x);
        assert_eq!(d, Data { text: None, error: Some(4), notify: true });
        let x = "<ussd-data><ussd-string><![CDATA[1 <Balance>\n2 Data]]></ussd-string><anyExt><UnstructuredSS-Request/></anyExt></ussd-data>";
        let d = parse_xml(x);
        assert_eq!(d.text.as_deref(), Some("1 <Balance>\n2 Data"));
        let d = parse_xml("<ussd-data><ussd-string>Thank you</ussd-string><error-code>0</error-code></ussd-data>");
        assert_eq!((d.text.as_deref(), d.error), (Some("Thank you"), None));
        assert!(!d.notify);
    }

    #[test]
    fn multipart_roundtrip() {
        let (ct, body) = invite_body("*#100#", "2001:db8::1", 7);
        let d = parse(&msg(&ct, &body)).unwrap();
        assert_eq!(d.text.as_deref(), Some("*#100#"));
        let text = String::from_utf8(body).unwrap();
        assert!(text.contains("m=audio 0 RTP/AVP"));
        assert!(text.contains("Content-Disposition: render;handling=optional"));
        assert!(text.ends_with(&format!("--{BOUNDARY}--\r\n")));
    }

    #[test]
    fn entities() {
        assert_eq!(xml_unescape("a&lt;b&gt;&#65;&#x42;&bogus; &"), "a<b>AB&bogus; &");
        assert_eq!(xml_escape("<a & 'b'>"), "&lt;a &amp; &apos;b&apos;&gt;");
        let d = parse_xml(&String::from_utf8(info_body(Some("1 & 2"), None)).unwrap());
        assert_eq!(d.text.as_deref(), Some("1 & 2"));
    }
}
