//! SIP message parsing, SDP, the IPsec security associations (TS 33.203, set with `ip xfrm`),
//! and the per-call record.
use crate::util::{hex, run, token_hex};
use std::net::Ipv6Addr;

pub const SAFE_HEADERS: [&str; 6] = ["warning", "retry-after", "min-expires", "server", "reason", "expires"];

/// A parsed SIP message
pub struct Msg {
    pub first: String,
    pub h: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub status: Option<u16>,
    pub reason: Option<String>,
}

impl Msg {
    pub fn parse(raw: &[u8]) -> Msg {
        let split = find_sub(raw, b"\r\n\r\n");
        let (head, body) = match split {
            Some(i) => (&raw[..i], raw[i + 4..].to_vec()),
            None => (raw, vec![]),
        };
        let head = String::from_utf8_lossy(head);
        let mut lines = head.split("\r\n");
        let first = lines.next().unwrap_or("").to_string();
        let mut h: Vec<(String, String)> = vec![];
        for x in lines {
            if (x.starts_with(' ') || x.starts_with('\t')) && !h.is_empty() {
                let last = h.last_mut().unwrap();
                last.1 = format!("{} {}", last.1, x.trim());
            } else if let Some((k, v)) = x.split_once(':') {
                h.push((k.trim().to_lowercase(), v.trim().to_string()));
            }
        }
        let (status, reason) = first
            .strip_prefix("SIP/2.0 ")
            .and_then(|r| r.split_once(' '))
            .map(|(c, r)| (c.trim().parse::<u16>().ok(), Some(r.to_string())))
            .unwrap_or((None, None));
        Msg { first, h, body, status, reason }
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.h.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    pub fn all(&self, name: &str) -> Vec<&str> {
        self.h.iter().filter(|(k, _)| k == name).map(|(_, v)| v.as_str()).collect()
    }

    pub fn method(&self) -> &str {
        self.first.split(' ').next().unwrap_or("")
    }

    pub fn describe(&self) -> String {
        let safe: Vec<String> =
            self.h.iter().filter(|(k, _)| SAFE_HEADERS.contains(&k.as_str())).map(|(k, v)| format!("{k}: {}", &v[..v.len().min(70)])).collect();
        let head: String = self.first.chars().take(60).collect();
        if safe.is_empty() {
            head
        } else {
            format!("{head} | {}", safe.join(" | "))
        }
    }
}

pub fn find_sub(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// (one whole SIP message, the rest), or (None, buf) for a stream still filling
pub fn frame(buf: &[u8]) -> (Option<Vec<u8>>, Vec<u8>) {
    let Some(i) = find_sub(buf, b"\r\n\r\n") else { return (None, buf.to_vec()) };
    let head = String::from_utf8_lossy(&buf[..i + 2]).to_lowercase();
    let n = head
        .lines()
        .find_map(|l| {
            let l = l.trim_start();
            l.strip_prefix("content-length:").or_else(|| l.strip_prefix("l:")).and_then(|v| v.trim().parse::<usize>().ok())
        })
        .unwrap_or(0);
    if buf.len() < i + 4 + n {
        return (None, buf.to_vec());
    }
    (Some(buf[..i + 4 + n].to_vec()), buf[i + 4 + n..].to_vec())
}

/// The four ESP SAs of TS 33.203, transport mode, between our two ports and the P-CSCF's. The
/// keys come from the SIM (CK/IK); they are handed straight to the kernel's IPsec.
pub struct Xfrm {
    reqids: Vec<u32>,
}

impl Xfrm {
    pub fn new() -> Xfrm {
        Xfrm { reqids: vec![] }
    }

    fn auth_alg(alg: &str) -> Option<&'static str> {
        match alg {
            "hmac-sha-1-96" => Some("hmac(sha1)"),
            "hmac-md5-96" => Some("hmac(md5)"),
            _ => None,
        }
    }

    fn enc_alg(ealg: &str) -> Option<&'static str> {
        match ealg {
            "aes-cbc" => Some("cbc(aes)"),
            "des-ede3-cbc" => Some("cbc(des3_ede)"),
            "null" => Some("ecb(cipher_null)"),
            _ => None,
        }
    }

    /// Our SAs, and every policy to or from our address (a run before this one may have left
    /// some); other addresses' policies stay (the emergency instance's PDN has its own)
    pub fn clear(&mut self, me: Ipv6Addr) {
        for r in &self.reqids {
            run(&["ip", "xfrm", "state", "deleteall", "reqid", &r.to_string()]);
        }
        let me = format!("{me}/128");
        run(&["ip", "xfrm", "policy", "deleteall", "src", &me]);
        run(&["ip", "xfrm", "policy", "deleteall", "dst", &me]);
        self.reqids.clear();
    }

    /// (auth key, enc key) formatted for the chosen algorithms
    pub fn keys(alg: &str, ealg: &str, ck: &[u8], ik: &[u8]) -> (Vec<u8>, Vec<u8>) {
        let a = if alg == "hmac-sha-1-96" {
            let mut v = ik.to_vec();
            v.extend_from_slice(&[0u8; 4]);
            v
        } else {
            ik.to_vec()
        };
        let e = match ealg {
            "aes-cbc" => ck.to_vec(),
            "des-ede3-cbc" => {
                let mut v = ck[..8].to_vec();
                v.extend_from_slice(&ck[8..16]);
                v.extend_from_slice(&ck[..8]);
                v
            }
            _ => vec![],
        };
        (a, e)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn sa(&mut self, src: Ipv6Addr, dst: Ipv6Addr, spi: u32, sport: u16, dport: u16, dir: &str, alg: &str, ealg: &str, ak: &[u8], ek: &[u8]) -> Result<(), String> {
        let reqid = (crate::util::rand_below(1 << 30) + 1000) as u32;
        self.reqids.push(reqid);
        let (src, dst, reqid_s, spi_s) = (src.to_string(), dst.to_string(), reqid.to_string(), spi.to_string());
        let (aalg, ealg_k) = (Self::auth_alg(alg).ok_or("unknown auth alg")?, Self::enc_alg(ealg).ok_or("unknown enc alg")?);
        let ak_hex = format!("0x{}", hex(ak));
        let ek_hex = if ek.is_empty() { String::new() } else { format!("0x{}", hex(ek)) };
        let mut cmd: Vec<&str> = vec![
            "ip", "xfrm", "state", "add", "src", &src, "dst", &dst, "proto", "esp", "spi", &spi_s, "mode", "transport",
            "reqid", &reqid_s, "auth-trunc", aalg, &ak_hex, "96", "enc", ealg_k,
        ];
        if !ek_hex.is_empty() {
            cmd.push(&ek_hex);
        }
        if run(&cmd).0 != 0 {
            return Err("cannot add an IPsec SA".into());
        }
        let (sp, dp) = (sport.to_string(), dport.to_string());
        let (src128, dst128) = (format!("{src}/128"), format!("{dst}/128"));
        for proto in ["tcp", "udp"] {
            let cmd = [
                "ip", "xfrm", "policy", "add", "src", &src128, "dst", &dst128, "proto", proto, "sport", &sp, "dport",
                &dp, "dir", dir, "tmpl", "src", &src, "dst", &dst, "proto", "esp", "mode", "transport", "reqid", &reqid_s,
            ];
            if run(&cmd).0 != 0 {
                return Err("cannot add an IPsec policy".into());
            }
        }
        Ok(())
    }
}

/// {addr, port, codecs, dtmf, qos, ...} of an SDP body
#[derive(Default)]
pub struct Sdp {
    pub addr: Option<String>,
    pub port: Option<u16>,
    pub codecs: Vec<(u8, String, u32, String)>, // pt, name, rate, fmtp
    pub dtmf: Vec<(u32, u8)>,                    // rate -> pt
    pub qos: bool,
    pub sendrecv: bool,
    /// the media direction attribute: "sendrecv" (none given), "sendonly", "recvonly", "inactive"
    pub direction: String,
    pub curr_remote: Option<String>,
}

pub fn parse_sdp(body: &[u8]) -> Sdp {
    let text = String::from_utf8_lossy(body);
    let mut out = Sdp { sendrecv: true, direction: "sendrecv".into(), ..Default::default() };
    let mut names: Vec<(u8, Vec<String>)> = vec![];
    let mut fmtps: Vec<(u8, String)> = vec![];
    let mut order: Vec<u8> = vec![];
    for line in text.split("\r\n") {
        if let Some(a) = line.strip_prefix("c=IN IP6 ") {
            out.addr = Some(a.trim().to_string());
        } else if let Some(m) = line.strip_prefix("m=audio ") {
            let f: Vec<&str> = m.split_whitespace().collect();
            out.port = f.first().and_then(|x| x.parse().ok());
            order = f.iter().skip(2).filter_map(|x| x.parse().ok()).collect();
        } else if let Some(r) = line.strip_prefix("a=rtpmap:") {
            if let Some((pt, rest)) = r.split_once(' ') {
                if let Ok(pt) = pt.parse() {
                    names.push((pt, rest.split('/').map(String::from).collect()));
                }
            }
        } else if let Some(r) = line.strip_prefix("a=fmtp:") {
            let (pt, rest) = r.split_once(' ').unwrap_or((r, ""));
            if let Ok(pt) = pt.parse() {
                fmtps.push((pt, rest.to_string()));
            }
        } else if line.starts_with("a=des:qos") || line.starts_with("a=curr:qos") {
            out.qos = true;
            if line.starts_with("a=curr:qos local") {
                out.curr_remote = line.split_whitespace().last().map(String::from);
            }
        } else if line == "a=inactive" || line == "a=sendonly" || line == "a=recvonly" {
            out.sendrecv = false;
            out.direction = line[2..].to_string();
        }
    }
    for pt in order {
        let Some((_, n)) = names.iter().find(|(p, _)| *p == pt) else { continue };
        let fmtp = fmtps.iter().find(|(p, _)| *p == pt).map(|(_, f)| f.clone()).unwrap_or_default();
        if n[0].eq_ignore_ascii_case("telephone-event") {
            out.dtmf.push((n.get(1).and_then(|r| r.parse().ok()).unwrap_or(0), pt));
        } else {
            out.codecs.push((pt, n[0].clone(), n.get(1).and_then(|r| r.parse().ok()).unwrap_or(0), fmtp));
        }
    }
    out
}

/// The caller-ID verification an incoming INVITE carries (STIR/SHAKEN as the US networks pass it
/// on, ATIS-1000074 and 3GPP TS 24.229): the `verstat` parameter of the P-Asserted-Identity's or
/// the From's URI ("TN-Validation-Passed", "TN-Validation-Failed", "No-TN-Validation"), as
/// "passed", "failed" or "none" (another value as it is); the attestation level from an
/// Attestation-Info header (A, B or C); and whether a signed Identity header came too
pub fn verification(m: &Msg) -> (Option<String>, Option<String>, bool) {
    let mut verstat = None;
    for h in m.all("p-asserted-identity").iter().chain(m.all("from").iter()) {
        let lower = h.to_ascii_lowercase();
        if let Some(i) = lower.find("verstat=") {
            let v: String = h[i + 8..].chars().take_while(|c| !";>,&@ \t".contains(*c)).collect();
            verstat = Some(match v.to_ascii_lowercase().as_str() {
                "tn-validation-passed" => "passed".to_string(),
                "tn-validation-failed" => "failed".to_string(),
                "no-tn-validation" => "none".to_string(),
                _ => v,
            });
            break;
        }
    }
    let attest = m.get("attestation-info").map(|a| a.trim().chars().take(1).collect::<String>().to_ascii_uppercase()).filter(|a| ["A", "B", "C"].contains(&a.as_str()));
    (verstat, attest, m.get("identity").is_some())
}

/// (pt, name, rate, fmtp) of the preferred codec in an SDP
pub fn pick_codec(sdp: &Sdp) -> Option<(u8, String, u32, String)> {
    // EVS when its library is here and their parameters leave us a mode we run
    if crate::evs::available() {
        if let Some(c) = sdp.codecs.iter().find(|(_, n, r, f)| n.eq_ignore_ascii_case("EVS") && *r == crate::evs::RTP_RATE && crate::evs::negotiate(f).is_some()) {
            return Some((c.0, "EVS".into(), c.2, c.3.clone()));
        }
    }
    for want in ["AMR-WB", "AMR"] {
        if let Some(c) = sdp.codecs.iter().find(|(_, name, _, _)| name.eq_ignore_ascii_case(want)) {
            return Some(c.clone());
        }
    }
    None
}

/// An emergency number's service URN (RFC 5031): 911 and 112 always, and the network's list,
/// its category (one service named) picking the sub-service
fn emergency_uri(n: &str, list: &str) -> Option<String> {
    let cat = crate::modem::emergency_category(n, list).or((n == "911" || n == "112").then_some(0))?;
    let sub = match cat {
        1 => ".police",
        2 => ".ambulance",
        4 => ".fire",
        8 => ".marine",
        16 => ".mountain",
        _ => "",
    };
    Some(format!("urn:service:sos{sub}"))
}

/// A dialable string to a request URI
pub fn number_uri(num: &str, domain: &str) -> String {
    let n: String = num.chars().filter(|c| c.is_ascii_digit() || "+*#".contains(*c)).collect();
    let list = std::fs::read_to_string(crate::modem::EMERGENCY_LIST).unwrap_or_default();
    if let Some(u) = emergency_uri(&n, &list) {
        return u; // untested, no emergency registration: the dialer warns
    }
    let n = crate::util::e164(&n);
    if n.starts_with('+') {
        format!("tel:{n}")
    } else {
        format!("sip:{n};phone-context={domain}@{domain};user=phone")
    }
}

/// The per-call record
pub struct Call {
    pub id: u32,
    pub incoming: bool,
    pub number: String,
    pub state: String,
    pub call_id: String,
    pub local_tag: String,
    pub remote_tag: Option<String>,
    pub local_uri: String,
    pub remote_uri: String,
    pub target: String,
    pub routes: Vec<String>,
    pub cseq: u32,
    pub branch: Option<String>,
    pub invite: Option<Msg>,
    pub media: Option<crate::media::Media>,
    pub qos_required: bool,
    pub qos_local: bool,
    pub update_sent: bool,
    pub rseq_seen: u32,
    pub prack_wait: bool,
    pub answered: bool,
    pub final_invite: bool,
    pub ringing: bool,
    pub refresh_at: Option<f64>,
    pub session_expires: u64,
    /// a USSD session (USSI), not a call: no media, no call events
    pub ussd: bool,
    /// we put it on hold (our SDP says sendonly); the other side did (theirs said sendonly/inactive)
    pub held: bool,
    pub remote_held: bool,
    /// a conference (to the conference factory, TS 24.147), and the calls still to be moved into
    /// it by REFER once it's up
    pub conference: bool,
    pub conf_queue: Vec<u32>,
    /// when our BYE went out: the record stays (ended) until its answer, at most 32 s
    pub bye_at: Option<f64>,
    /// the caller's number as the network verified it (STIR/SHAKEN, ATIS-1000074): "passed",
    /// "failed" or "none", and the attestation level (A, B, C) when the network gives it
    pub verstat: Option<String>,
    pub attest: Option<String>,
    /// came in while another call was up: it rings as call waiting
    pub waiting: bool,
    /// a re-INVITE of ours is out (hold or resume): its 200 must not restart the call
    pub reinvite: bool,
    /// an emergency call (urn:service:sos)
    pub sos: bool,
}

impl Call {
    pub fn new(id: u32, incoming: bool, number: &str) -> Call {
        Call {
            id,
            incoming,
            number: number.to_string(),
            state: "dialing".into(),
            call_id: String::new(),
            local_tag: token_hex(5),
            remote_tag: None,
            local_uri: String::new(),
            remote_uri: String::new(),
            target: String::new(),
            routes: vec![],
            cseq: 1,
            branch: None,
            invite: None,
            media: None,
            qos_required: false,
            qos_local: false,
            update_sent: false,
            rseq_seen: 0,
            prack_wait: false,
            answered: false,
            final_invite: false,
            ringing: false,
            refresh_at: None,
            session_expires: 0,
            ussd: false,
            held: false,
            remote_held: false,
            conference: false,
            conf_queue: vec![],
            bye_at: None,
            verstat: None,
            attest: None,
            waiting: false,
            reinvite: false,
            sos: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_message() {
        let raw = b"SIP/2.0 401 Unauthorized\r\nVia: SIP/2.0/UDP x\r\nContact: <sip:a>\r\n \t;expires=600\r\nContent-Length: 0\r\n\r\n";
        let m = Msg::parse(raw);
        assert_eq!(m.status, Some(401));
        assert_eq!(m.reason.as_deref(), Some("Unauthorized"));
        assert_eq!(m.get("contact"), Some("<sip:a> ;expires=600")); // folded continuation
        assert_eq!(m.all("via").len(), 1);
    }

    #[test]
    fn framing() {
        let buf = b"SIP/2.0 200 OK\r\nContent-Length: 3\r\n\r\nabcEXTRA";
        let (msg, rest) = frame(buf);
        assert_eq!(msg.unwrap().len(), buf.len() - 5);
        assert_eq!(rest, b"EXTRA");
        let (none, _) = frame(b"SIP/2.0 200 OK\r\nContent-Length: 10\r\n\r\nshort");
        assert!(none.is_none());
    }

    #[test]
    fn caller_verification() {
        let inv = |pai: &str, extra: &str| Msg::parse(format!("INVITE sip:me@x SIP/2.0\r\nVia: x\r\nFrom: <tel:+15550001111>;tag=a\r\nTo: <sip:me@x>\r\nCall-ID: c\r\nCSeq: 1 INVITE\r\nP-Asserted-Identity: {pai}\r\n{extra}Content-Length: 0\r\n\r\n").as_bytes());
        let m = inv("<tel:+15550001111;verstat=TN-Validation-Passed>", "Attestation-Info: A\r\nIdentity: eyJ.x.y;info=<https://cert>\r\n");
        assert_eq!(verification(&m), (Some("passed".into()), Some("A".into()), true));
        let m = inv("<sip:+15550001111;verstat=TN-Validation-Failed@ims.example;user=phone>", "");
        assert_eq!(verification(&m), (Some("failed".into()), None, false));
        let m = inv("\"Name\" <sip:+15550001111@ims.example;user=phone>", "");
        assert_eq!(verification(&m).0, None);
        let m = inv("<tel:+15550001111;verstat=No-TN-Validation>", "Attestation-Info: c\r\n");
        assert_eq!(verification(&m), (Some("none".into()), Some("C".into()), false));
    }

    #[test]
    fn sdp_and_uri() {
        let body = b"v=0\r\nc=IN IP6 2001:db8::1\r\nm=audio 5000 RTP/AVP 104 100\r\na=rtpmap:104 AMR-WB/16000/1\r\na=rtpmap:100 telephone-event/16000\r\na=des:qos mandatory local sendrecv\r\n";
        let s = parse_sdp(body);
        assert_eq!(s.port, Some(5000));
        assert_eq!(s.addr.as_deref(), Some("2001:db8::1"));
        assert!(s.qos);
        let c = pick_codec(&s).unwrap();
        assert_eq!(c.1, "AMR-WB");
        assert_eq!(s.dtmf, vec![(16000, 100)]);
        assert_eq!(number_uri("5551234567", "ims.example.org"), "tel:+15551234567");
        assert_eq!(emergency_uri("911", ""), Some("urn:service:sos".into()));
        assert_eq!(emergency_uri("933", "# x\n933 4\n"), Some("urn:service:sos.fire".into()));
        assert_eq!(emergency_uri("5551234567", "# x\n933 4\n"), None);
    }

    #[test]
    fn ipsec_keys() {
        let ck = vec![1u8; 16];
        let ik = vec![2u8; 16];
        let (a, e) = Xfrm::keys("hmac-sha-1-96", "aes-cbc", &ck, &ik);
        assert_eq!(a.len(), 20); // ik + 4 zero bytes
        assert_eq!(e, ck);
        let (a2, _) = Xfrm::keys("hmac-md5-96", "null", &ck, &ik);
        assert_eq!(a2, ik);
    }
}
