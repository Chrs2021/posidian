//! Call settings (supplementary services) over XCAP on Ut (TS 24.623), signed in with GBA
//! (TS 33.220, the GBA_ME variant: the phone derives the keys from the SIM's CK and IK).
//!
//! The bootstrap (Ub, TS 24.109): an HTTP request to the BSF with the IMPI; it answers 401 with an
//! AKA challenge (nonce = RAND || AUTN || …, algorithm AKAv1-MD5); the SIM answers it (as for the
//! IMS registration); the second request carries the digest with RES as the password; the BSF
//! answers with a B-TID and a lifetime. Ks = CK || IK; the key for one server (NAF) is
//! Ks_NAF = KDF(Ks, "gba-me", RAND, IMPI, NAF_Id), NAF_Id = the NAF's host name || the Ua security
//! protocol id (01 00 00 00 02: HTTP Digest, TS 33.220 annex H).
//!
//! Then XCAP (Ua, TS 33.222 section 5.3): HTTP Digest to the XCAP server with the B-TID as the user
//! name and base64(Ks_NAF) as the password, the realm being the server's
//! "3GPP-bootstrapping@…" one. Read only so far: GET of the user's simservs document.
//!
//! The servers are the carrier's (titan-carrier: the standard's names, or a carrier's own, as
//! T-Mobile's from MediaTek's operator table). T-Mobile's answer on IPv4 only, so curl goes
//! through 464XLAT on LTE (mms::route). Keys, the B-TID and the document never reach the
//! log: only status codes and sizes.

use crate::util::{b64decode, b64encode, md5_hex, params, run_t, token_hex};

/// Ua security protocol ids (TS 33.220 annex H): HTTP Digest in the clear, and HTTPS with the
/// server's certificate (01 00 01 then the TLS cipher suite). T-Mobile's XCAP server picks
/// TLS 1.2 TLS_RSA_WITH_AES_256_CBC_SHA256 (00 3D); curl is held to it (XCAP_CIPHERS) so the key
/// always matches the connection.
#[allow(dead_code)]
pub const UA_PROTOCOL_DIGEST: [u8; 5] = [0x01, 0x00, 0x00, 0x00, 0x02];
pub const UA_TLS_AES256_SHA256: [u8; 5] = [0x01, 0x00, 0x01, 0x00, 0x3D];
pub const XCAP_CIPHERS: [&str; 4] = ["--tls-max", "1.2", "--ciphers", "AES256-SHA256"];
/// TS 24.109: the bootstrap and the NAF requests carry this product token; a carrier that wants
/// more gets its own user agent as a header (titan-carrier's xcap_ua, Ua::xcap_headers)
pub const USER_AGENT: &str = "Titan-Pocket-Linux/1.0 3gpp-gba";

/// the 15-digit IMEI (with its Luhn check digit) from a GSMA instance id
/// ("urn:gsma:imei:TTTTTTTT-SSSSSS-0"); T-Mobile's table sends it as X-TMUS-IMEI
pub fn imei_from_instance(instance: &str) -> Option<String> {
    let d: String = instance.strip_prefix("urn:gsma:imei:")?.split('-').take(2).collect();
    if d.len() != 14 || !d.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let sum: u32 = d.bytes().enumerate().map(|(i, b)| {
        let v = (b - b'0') as u32;
        if i % 2 == 1 { let x = v * 2; x / 10 + x % 10 } else { v }
    }).sum();
    Some(format!("{d}{}", (10 - sum % 10) % 10))
}
/// the document, root only (it holds forwarding numbers)
pub const DOC: &str = "/run/titan-xcap.xml";

// ---- SHA-256 and HMAC (FIPS 180-4, RFC 2104) ----

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3,
    0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
    0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208,
    0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h: [u32; 8] = [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];
    let mut m = data.to_vec();
    m.push(0x80);
    while m.len() % 64 != 56 {
        m.push(0);
    }
    m.extend_from_slice(&((data.len() as u64) * 8).to_be_bytes());
    for block in m.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([block[4 * i], block[4 * i + 1], block[4 * i + 2], block[4 * i + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let mut v = h;
        for i in 0..64 {
            let s1 = v[4].rotate_right(6) ^ v[4].rotate_right(11) ^ v[4].rotate_right(25);
            let ch = (v[4] & v[5]) ^ (!v[4] & v[6]);
            let t1 = v[7].wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = v[0].rotate_right(2) ^ v[0].rotate_right(13) ^ v[0].rotate_right(22);
            let maj = (v[0] & v[1]) ^ (v[0] & v[2]) ^ (v[1] & v[2]);
            let t2 = s0.wrapping_add(maj);
            v = [t1.wrapping_add(t2), v[0], v[1], v[2], v[3].wrapping_add(t1), v[4], v[5], v[6]];
        }
        for i in 0..8 {
            h[i] = h[i].wrapping_add(v[i]);
        }
    }
    let mut out = [0u8; 32];
    for (i, x) in h.iter().enumerate() {
        out[4 * i..4 * i + 4].copy_from_slice(&x.to_be_bytes());
    }
    out
}

pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut k = if key.len() > 64 { sha256(key).to_vec() } else { key.to_vec() };
    k.resize(64, 0);
    let mut inner: Vec<u8> = k.iter().map(|b| b ^ 0x36).collect();
    inner.extend_from_slice(data);
    let mut outer: Vec<u8> = k.iter().map(|b| b ^ 0x5c).collect();
    outer.extend_from_slice(&sha256(&inner));
    sha256(&outer)
}

/// TS 33.220 annex B: HMAC-SHA-256(key, FC || P0 || L0 || P1 || L1 …), each L two bytes
pub fn kdf(key: &[u8], fc: u8, ps: &[&[u8]]) -> [u8; 32] {
    let mut s = vec![fc];
    for p in ps {
        s.extend_from_slice(p);
        s.extend_from_slice(&(p.len() as u16).to_be_bytes());
    }
    hmac_sha256(key, &s)
}

/// Ks_NAF for GBA_ME
pub fn ks_naf(ck: &[u8], ik: &[u8], rand: &[u8], impi: &str, naf_host: &str, ua: &[u8]) -> [u8; 32] {
    let mut ks = ck.to_vec();
    ks.extend_from_slice(ik);
    let mut naf_id = naf_host.as_bytes().to_vec();
    naf_id.extend_from_slice(ua);
    kdf(&ks, 0x01, &[b"gba-me", rand, impi.as_bytes(), &naf_id])
}

// ---- HTTP Digest (RFC 2617; RFC 3310 for AKA, where RES is the password) ----

/// the Authorization header's value answering a challenge (`chal`: the WWW-Authenticate value)
pub fn digest(chal: &str, user: &str, password: &[u8], method: &str, uri: &str, body: &[u8], cnonce: &str) -> String {
    let p = params(chal.trim_start_matches("Digest").trim());
    let realm = p.get("realm").cloned().unwrap_or_default();
    let nonce = p.get("nonce").cloned().unwrap_or_default();
    let algorithm = p.get("algorithm").cloned();
    let opaque = p.get("opaque").cloned();
    let qops: Vec<String> = p.get("qop").map(|q| q.split(',').map(|x| x.trim().to_string()).collect()).unwrap_or_default();
    let qop = if qops.iter().any(|q| q == "auth") { Some("auth") } else if qops.iter().any(|q| q == "auth-int") { Some("auth-int") } else { None };
    let mut a1 = format!("{user}:{realm}:").into_bytes();
    a1.extend_from_slice(password);
    let ha1 = md5_hex(&a1);
    let ha2 = match qop {
        Some("auth-int") => md5_hex(format!("{method}:{uri}:{}", md5_hex(body)).as_bytes()),
        _ => md5_hex(format!("{method}:{uri}").as_bytes()),
    };
    let nc = "00000001";
    let response = match qop {
        Some(q) => md5_hex(format!("{ha1}:{nonce}:{nc}:{cnonce}:{q}:{ha2}").as_bytes()),
        None => md5_hex(format!("{ha1}:{nonce}:{ha2}").as_bytes()),
    };
    let mut h = format!("Digest username=\"{user}\",realm=\"{realm}\",nonce=\"{nonce}\",uri=\"{uri}\",response=\"{response}\"");
    if let Some(a) = algorithm {
        h += &format!(",algorithm={a}");
    }
    if let Some(q) = qop {
        h += &format!(",qop={q},nc={nc},cnonce=\"{cnonce}\"");
    }
    if let Some(o) = opaque {
        h += &format!(",opaque=\"{o}\"");
    }
    h
}

/// (RAND, AUTN) from an AKA nonce: base64 of RAND (16) || AUTN (16) || server data
pub fn aka_nonce(chal: &str) -> Option<(Vec<u8>, Vec<u8>)> {
    let p = params(chal.trim_start_matches("Digest").trim());
    let n = b64decode(p.get("nonce")?);
    (n.len() >= 32).then(|| (n[..16].to_vec(), n[16..32].to_vec()))
}

/// the text between <tag> and </tag> (namespaces ignored)
pub fn xml_text(xml: &str, tag: &str) -> Option<String> {
    let start = xml.find(&format!(":{tag}>")).or_else(|| xml.find(&format!("<{tag}>")))?;
    let open_end = start + xml[start..].find('>')? + 1;
    let close = open_end + xml[open_end..].find("</")?;
    Some(xml[open_end..close].trim().to_string())
}

// ---- the HTTP exchanges (curl) ----

pub struct Reply {
    pub status: u32,
    pub www_auth: Option<String>,
    pub body: String,
}

/// one request with curl; `auth`: an Authorization value; extra headers; extra curl options;
/// a body (with its content type) for PUT
#[allow(clippy::too_many_arguments)]
pub fn request(method: &str, url: &str, route: &(Option<String>, Option<String>), auth: Option<&str>, extra: &[String], opts: &[&str], body: Option<(&str, &str)>) -> Result<Reply, String> {
    let mut a: Vec<String> = ["curl", "-s", "-i", "--max-time", "20", "-A", USER_AGENT, "-X", method].iter().map(|s| s.to_string()).collect();
    a.extend(opts.iter().map(|s| s.to_string()));
    if let Some(i) = &route.0 {
        a.extend(["--interface".into(), i.clone()]);
    }
    if let Some(r) = &route.1 {
        a.extend(["--resolve".into(), r.clone()]);
    }
    if let Some(v) = auth {
        a.extend(["-H".into(), format!("Authorization: {v}")]);
    }
    for h in extra {
        a.extend(["-H".into(), h.clone()]);
    }
    if let Some((b, ct)) = body {
        a.extend(["-H".into(), format!("Content-Type: {ct}"), "--data-binary".into(), b.to_string()]);
    }
    a.push(url.to_string());
    let args: Vec<&str> = a.iter().map(String::as_str).collect();
    let (code, out) = run_t(&args, 25);
    if code != 0 {
        return Err(format!("curl {code}"));
    }
    parse_reply(&out).ok_or_else(|| "no HTTP answer".into())
}

pub fn get(url: &str, route: &(Option<String>, Option<String>), auth: Option<&str>, extra: &[String], opts: &[&str]) -> Result<Reply, String> {
    request("GET", url, route, auth, extra, opts, None)
}

/// a signed-in XCAP session: what the NAF requests need, until it lapses
pub struct Session {
    pub btid: String,
    pub password: String,
    pub naf: String,
    pub until: f64,
}

/// curl -i's output: the last status line's code, its WWW-Authenticate, the body
pub fn parse_reply(out: &str) -> Option<Reply> {
    // a 100 Continue (or a proxy's line) can come first: take the last header block
    let mut rest = out;
    let mut last = None;
    while let Some(i) = rest.find("HTTP/") {
        let block = &rest[i..];
        let end = block.find("\r\n\r\n").map(|e| (e, 4)).or_else(|| block.find("\n\n").map(|e| (e, 2)));
        let (head, body) = match end {
            Some((e, n)) => (&block[..e], &block[e + n..]),
            None => (block, ""),
        };
        let status: u32 = head.split_whitespace().nth(1)?.parse().ok()?;
        let www_auth = head.lines().find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim().eq_ignore_ascii_case("www-authenticate").then(|| v.trim().to_string())
        });
        last = Some(Reply { status, www_auth, body: body.to_string() });
        if body.starts_with("HTTP/") {
            rest = body;
        } else {
            break;
        }
    }
    last
}

pub fn new_cnonce() -> String {
    b64encode(token_hex(8).as_bytes())
}

// ---- the simservs document ----

pub const NS_SS: &str = "http://uri.etsi.org/ngn/params/xml/simservs/xcap";
pub const NS_CP: &str = "urn:ietf:params:xml:ns:common-policy";
/// forwarding rules: id, the condition element besides rule-deactivated, the app's name
pub const CF_RULES: [(&str, &str, &str); 4] = [("cfu", "", "always"), ("cfb", "busy", "busy"), ("cfnry", "no-answer", "no answer"), ("cfnrc", "not-reachable", "unreachable")];

/// the SIM's XCAP server and BSF (titan-carrier: a carrier's own, the override file, or the
/// standard's names built from the MCC and MNC)
pub fn hosts(mccmnc: &str) -> Option<(String, String)> {
    let c = carrier_of(mccmnc)?;
    Some((c.xcap, c.bsf))
}

/// the carrier from the code the identity keeps (MCC and a 2- or 3-digit MNC)
pub fn carrier_of(mccmnc: &str) -> Option<titan_carrier::Carrier> {
    (mccmnc.len() == 5 || mccmnc.len() == 6).then(|| titan_carrier::Carrier::new(&mccmnc[..3], &mccmnc[3..]))
}

/// the opening tag of the first element with this local name (any prefix), and where its
/// content starts and ends (None for a self-closed one: an empty content)
fn element<'a>(xml: &'a str, local: &str) -> Option<(&'a str, &'a str)> {
    let mut i = 0;
    while let Some(off) = xml[i..].find('<') {
        let at = i + off;
        let rest = &xml[at + 1..];
        let name_end = rest.find(|c: char| c.is_whitespace() || c == '>' || c == '/')?;
        let name = &rest[..name_end];
        let lname = name.rsplit(':').next().unwrap_or(name);
        if lname == local && !name.starts_with('/') && !name.starts_with('?') {
            let tag_end = at + 1 + rest.find('>')?;
            let open = &xml[at..=tag_end];
            if open.ends_with("/>") {
                return Some((open, ""));
            }
            let close = format!("</{name}>");
            let content_end = tag_end + 1 + xml[tag_end + 1..].find(&close)?;
            return Some((open, &xml[tag_end + 1..content_end]));
        }
        i = at + 1;
    }
    None
}

fn attr(open: &str, name: &str) -> Option<String> {
    let key = format!("{name}=\"");
    let i = open.find(&key)? + key.len();
    Some(open[i..i + open[i..].find('"')?].to_string())
}

/// a forwarding rule's content, by id
fn rule<'a>(xml: &'a str, id: &str) -> Option<&'a str> {
    let key = format!("id=\"{id}\"");
    let at = xml.find(&key)?;
    let open_start = xml[..at].rfind('<')?;
    let after = at + xml[at..].find('>')? + 1;
    let name_end = xml[open_start + 1..].find(|c: char| c.is_whitespace())? + open_start + 1;
    let close = format!("</{}>", &xml[open_start + 1..name_end]);
    Some(&xml[after..after + xml[after..].find(&close)?])
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Forward {
    pub on: bool,
    pub number: String,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Settings {
    /// our number shown to those we call (OIR's default; true: shown)
    pub id_shown: bool,
    pub waiting: bool,
    /// cfu, cfb, cfnry, cfnrc
    pub forward: Vec<(String, Forward)>,
    pub barring_in: bool,
    pub barring_out: bool,
}

/// a target URI as a number ("tel:+15551234567", "sip:+1555…@host;user=phone")
fn number_of(target: &str) -> String {
    let t = target.trim();
    let t = t.strip_prefix("tel:").or_else(|| t.strip_prefix("sip:")).unwrap_or(t);
    t.split(['@', ';']).next().unwrap_or("").to_string()
}

pub fn parse_settings(xml: &str) -> Settings {
    let active = |local: &str| element(xml, local).and_then(|(o, _)| attr(o, "active")).is_some_and(|v| v == "true");
    let id_shown = element(xml, "originating-identity-presentation-restriction")
        .and_then(|(_, c)| element(c, "default-behaviour").map(|(_, t)| t.trim() != "presentation-restricted"))
        .unwrap_or(true);
    let forward = CF_RULES
        .iter()
        .map(|(id, _, _)| {
            let f = rule(xml, id).map(|r| Forward {
                on: element(r, "rule-deactivated").is_none(),
                number: element(r, "target").map(|(_, t)| number_of(t)).unwrap_or_default(),
            });
            (id.to_string(), f.unwrap_or_default())
        })
        .collect();
    Settings { id_shown, waiting: active("communication-waiting"), forward, barring_in: active("incoming-communication-barring"), barring_out: active("outgoing-communication-barring") }
}

/// one forwarding rule as an XCAP element body
pub fn rule_xml(id: &str, on: bool, number: &str) -> Option<String> {
    let (_, cond, _) = CF_RULES.iter().find(|r| r.0 == id)?;
    let mut c = String::new();
    if !on {
        c += "<rule-deactivated/>";
    }
    if !cond.is_empty() {
        c += &format!("<{cond}/>");
    }
    let n: String = number.chars().filter(|ch| ch.is_ascii_digit() || *ch == '+').collect();
    let target = if n.is_empty() { "<target/>".to_string() } else { format!("<target>tel:{n}</target>") };
    Some(format!("<cp:rule id=\"{id}\" xmlns:cp=\"{NS_CP}\" xmlns=\"{NS_SS}\"><cp:conditions>{c}</cp:conditions><cp:actions><forward-to>{target}</forward-to></cp:actions></cp:rule>"))
}

/// an XCAP request on the document or a node in it: method, document-relative node selector
/// ("" for the whole document), body and content type
pub fn node_path(doc_path: &str, selector: &str) -> String {
    if selector.is_empty() { doc_path.to_string() } else { format!("{doc_path}/~~/simservs/{selector}") }
}

/// the change asked for: (node selector, body, content type)
pub fn change(what: &str, on: bool, rule: &str, number: &str) -> Option<(String, String, &'static str)> {
    match what {
        "waiting" => Some(("communication-waiting/@active".into(), on.to_string(), "application/xcap-att+xml")),
        "id" => Some((
            "originating-identity-presentation-restriction/default-behaviour".into(),
            format!("<default-behaviour xmlns=\"{NS_SS}\">{}</default-behaviour>", if on { "presentation-not-restricted" } else { "presentation-restricted" }),
            "application/xcap-el+xml",
        )),
        "forward" => Some((
            format!("communication-diversion/cp:ruleset/cp:rule%5b@id=%22{rule}%22%5d?xmlns(cp={NS_CP})"),
            rule_xml(rule, on, number)?,
            "application/xcap-el+xml",
        )),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::hex;

    const DOC: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?><simservs xmlns=\"http://uri.etsi.org/ngn/params/xml/simservs/xcap\" xmlns:cp=\"urn:ietf:params:xml:ns:common-policy\"><originating-identity-presentation active=\"true\"></originating-identity-presentation><originating-identity-presentation-restriction active=\"true\"><default-behaviour>presentation-not-restricted</default-behaviour></originating-identity-presentation-restriction><communication-diversion active=\"true\"><cp:ruleset><cp:rule id=\"cfu\"><cp:conditions><rule-deactivated/></cp:conditions><cp:actions><forward-to><target/></forward-to></cp:actions></cp:rule><cp:rule id=\"cfb\"><cp:conditions><busy/></cp:conditions><cp:actions><forward-to><target>tel:+15550001111</target></forward-to></cp:actions></cp:rule><cp:rule id=\"cfnry\"><cp:conditions><rule-deactivated/><no-answer/></cp:conditions><cp:actions><forward-to><target/></forward-to></cp:actions></cp:rule><cp:rule id=\"cfnrc\"><cp:conditions><rule-deactivated/><not-reachable/></cp:conditions><cp:actions><forward-to><target/></forward-to></cp:actions></cp:rule></cp:ruleset></communication-diversion><communication-waiting active=\"true\"></communication-waiting><incoming-communication-barring active=\"false\"></incoming-communication-barring><outgoing-communication-barring active=\"false\"></outgoing-communication-barring></simservs>";

    #[test]
    fn settings_parse() {
        let s = parse_settings(DOC);
        assert!(s.id_shown && s.waiting && !s.barring_in && !s.barring_out);
        assert_eq!(s.forward[0], ("cfu".to_string(), Forward { on: false, number: String::new() }));
        assert_eq!(s.forward[1], ("cfb".to_string(), Forward { on: true, number: "+15550001111".into() }));
        assert!(!s.forward[2].1.on && !s.forward[3].1.on);
        let hidden = DOC.replace("presentation-not-restricted", "presentation-restricted");
        assert!(!parse_settings(&hidden).id_shown);
    }

    #[test]
    fn changes() {
        let (sel, body, ct) = change("waiting", false, "", "").unwrap();
        assert_eq!((sel.as_str(), body.as_str(), ct), ("communication-waiting/@active", "false", "application/xcap-att+xml"));
        let (sel, body, _) = change("forward", true, "cfnry", "(555) 000-2222").unwrap();
        assert!(sel.starts_with("communication-diversion/cp:ruleset/cp:rule%5b@id=%22cfnry%22%5d?xmlns(cp="));
        assert!(body.contains("<cp:conditions><no-answer/></cp:conditions>") && body.contains("<target>tel:5550002222</target>"));
        let (_, body, _) = change("forward", false, "cfu", "").unwrap();
        assert!(body.contains("<cp:conditions><rule-deactivated/></cp:conditions>") && body.contains("<target/>"));
        // a rule written back reads as written
        let doc = DOC.replace(&DOC[DOC.find("<cp:rule id=\"cfnry\"").unwrap()..DOC.find("<cp:rule id=\"cfnrc\"").unwrap()], &rule_xml("cfnry", true, "+15550002222").unwrap());
        assert_eq!(parse_settings(&doc).forward[2].1, Forward { on: true, number: "+15550002222".into() });
        assert!(change("barring", true, "", "").is_none() && change("forward", true, "cfx", "1").is_none());
        assert_eq!(hosts("310260"), Some(("xcap.msg.pc.t-mobile.com".into(), "bsf.msg.pc.t-mobile.com".into())));
        assert_eq!(hosts("23415"), Some(("xcap.ims.mnc015.mcc234.pub.3gppnetwork.org".into(), "bsf.mnc015.mcc234.pub.3gppnetwork.org".into())));
    }

    #[test]
    fn imei_check_digit() {
        // 49015420323751 -> check digit 8 (the classic Luhn example IMEI)
        assert_eq!(imei_from_instance("urn:gsma:imei:49015420-323751-0").as_deref(), Some("490154203237518"));
        assert_eq!(imei_from_instance("urn:uuid:x"), None);
    }

    #[test]
    fn sha256_vectors() {
        assert_eq!(hex(&sha256(b"abc")), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(hex(&sha256(b"")), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(hex(&sha256(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq")), "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1");
    }

    #[test]
    fn hmac_vectors() {
        // RFC 4231 test cases 1 and 2
        assert_eq!(hex(&hmac_sha256(&[0x0b; 20], b"Hi There")), "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7");
        assert_eq!(hex(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")), "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843");
    }

    #[test]
    fn kdf_layout() {
        // S = FC || P0 || L0 || P1 || L1: the same as HMAC over the hand-built string
        let s = [&[0x01u8][..], b"gba-me", &[0, 6], &[0xAA; 2], &[0, 2]].concat();
        assert_eq!(kdf(b"key", 0x01, &[b"gba-me", &[0xAA; 2]]), hmac_sha256(b"key", &s));
    }

    #[test]
    fn digest_rfc2617() {
        // RFC 2617 section 3.5's example (qop auth)
        let chal = r#"Digest realm="testrealm@host.com", qop="auth,auth-int", nonce="dcd98b7102dd2f0e8b11d0f600bfb0c093", opaque="5ccc069c403ebaf9f0171e9517f40e41""#;
        let h = digest(chal, "Mufasa", b"Circle Of Life", "GET", "/dir/index.html", b"", "0a4f113b");
        assert!(h.contains("response=\"6629fae49393a05397450978507c4ef1\""), "{h}");
        assert!(h.contains("qop=auth,nc=00000001,cnonce=\"0a4f113b\"") && h.contains("opaque=\"5ccc069c403ebaf9f0171e9517f40e41\""));
    }

    #[test]
    fn nonce_reply_xml() {
        let n = b64encode(&[[1u8; 16], [2u8; 16], [3u8; 16]].concat());
        let (r, a) = aka_nonce(&format!("Digest realm=\"bsf.example.net\",nonce=\"{n}\",algorithm=AKAv1-MD5,qop=\"auth-int\"")).unwrap();
        assert_eq!((r, a), (vec![1u8; 16], vec![2u8; 16]));
        let out = "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 401 Unauthorized\r\nServer: x\r\nWWW-Authenticate: Digest realm=\"r\", nonce=\"n\"\r\nContent-Length: 0\r\n\r\n";
        let r = parse_reply(out).unwrap();
        assert_eq!((r.status, r.www_auth.as_deref()), (401, Some("Digest realm=\"r\", nonce=\"n\"")));
        let x = "<?xml version=\"1.0\"?><BootstrappingInfo xmlns=\"uri:3gpp-gba\"><btid>abc@bsf.example.net</btid><lifetime>2026-11-21T10:00:00Z</lifetime></BootstrappingInfo>";
        assert_eq!(xml_text(x, "btid").as_deref(), Some("abc@bsf.example.net"));
        assert_eq!(xml_text(x, "lifetime").as_deref(), Some("2026-11-21T10:00:00Z"));
    }
}
