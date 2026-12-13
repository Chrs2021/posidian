//! The SIP user agent: registration over IPsec (keys from the SIM's AKA), calls, SMS, USSD (USSI), the
//! control socket the dialer talks to, and the event loop. TS 24.229 with AKA (RFC 3310) and
//! sec-agree (RFC 3329, TS 33.203). Identities, keys, addresses and SIP bodies are never
//! logged; only status lines and the headers in SAFE_HEADERS.
use crate::imc;
use crate::media::Media;
use crate::modem::{Aka, At, Identity, Isim, Pdn};
use crate::net::{readable, strerror, tcp_connect, tcp_listen, udp};
use crate::sip::{frame, number_uri, parse_sdp, pick_codec, Call, Msg, Sdp, Xfrm};
use crate::mms;
use crate::sms;
use crate::ussd;
use crate::util::{
    angles, awake_s, b64decode, b64encode, dumps, first_angle, js, log, md5_hex, now, obj, params, shape, stay_awake,
    str_field, token_hex, J,
};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{Ipv6Addr, SocketAddrV6, TcpListener, TcpStream, UdpSocket};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::mpsc::{channel, Receiver, Sender};

const USER_AGENT: &str = "Titan-Pocket-Linux/1.0";
const ICSI_MMTEL: &str = "urn%3Aurn-7%3A3gpp-service.ims.icsi.mmtel";
const ALLOW: &str = "INVITE,ACK,OPTIONS,CANCEL,BYE,UPDATE,INFO,REFER,NOTIFY,MESSAGE,PRACK";
const CTL: &str = "/run/titan-ims.sock";
const PING_AWAKE_S: f64 = 30.0; // the keepalive, in time awake (util::awake_s)
/// the emergency instance's control socket (titan-ims --emergency)
pub const CTL_SOS: &str = "/run/titan-ims-sos.sock";
/// its calls' ids as the main instance passes them on
const SOS_ID_BASE: u32 = 1000;
/// how long the emergency registration stays after the call, for the dispatcher's callback
const CALLBACK_S: f64 = 300.0;
/// an emergency instance that has no call going this long after it started gives up
const SOS_START_S: f64 = 60.0;
const WAKE_AT: &str = "/run/titan-wake-at";
/// voicemail waiting (RFC 3842 message-summary): {"waiting", "new", "old"} for the dialer and
/// the lock screen; the account's address stays in memory
const VOICEMAIL: &str = "/run/titan-voicemail.json";
const MAX_REGISTER_TRIES: usize = 3;
// strongest first; the network picks
const OFFER: [(&str, &str); 2] = [("hmac-sha-1-96", "aes-cbc"), ("hmac-md5-96", "aes-cbc")];

pub struct Ua {
    pdn: Pdn,
    id: Identity,
    sim: Isim,
    at: At,
    addr: Ipv6Addr,
    pcscf: Ipv6Addr,
    xfrm: Xfrm,
    call_id: String,
    tag: String,
    port_c: u16,
    port_s: u16,
    spi_c: u32,
    spi_s: u32,
    server: Option<String>, // chosen security-server offer
    pcscf_port_s: u16,
    pcscf_port_c: u16,
    auth_hdr: String,
    cseq: u32,
    reg_cseq: u32,
    // sockets
    udp: Vec<UdpSocket>,
    conns: HashMap<RawFd, TcpStream>,
    bufs: HashMap<RawFd, Vec<u8>>,
    conn: Option<RawFd>, // the main P-CSCF connection
    listener: Option<TcpListener>,
    ctl: Option<UnixListener>,
    ctl_clients: HashMap<RawFd, (UnixStream, Vec<u8>)>,
    // calls and registration
    calls: HashMap<u32, Call>,
    by_call_id: HashMap<String, u32>,
    next_id: u32,
    expires: u64,
    next_refresh: f64,
    routes: Vec<String>,
    tel: Option<String>,
    sip: Option<String>,
    registered: bool,
    sub_call_id: String,
    sub_cseq: u32,
    next_subscribe: f64,
    mwi_call_id: String,
    mwi_cseq: u32,
    next_mwi: f64,
    voicemail_uri: Option<String>, // the Message-Account: where Hold-1 calls
    voicemail: (bool, u32, u32),   // waiting, new, old
    next_ping: f64, // awake_s() time of the next keepalive
    notified: bool,
    inbox: sms::Inbox,
    sms_mr: u8,
    sms_out: HashMap<u8, i64>,        // RP reference -> message id
    sms_calls: HashMap<String, u8>,  // Call-ID of our MESSAGE -> RP reference
    restart: Option<String>,         // set to start the service over
    ussd: Option<u32>,               // the USSD session's id in calls
    ussd_deadline: f64,
    ussd_waiting: bool,              // the network asked; the user's answer is due
    imc: imc::Imc,                   // the modem's IMS controller, told of the registration
    // MMS downloads and sends run in threads (HTTP to the MMSC can take a minute); they answer here
    mms_tx: Sender<MmsDone>,
    mms_rx: Receiver<MmsDone>,
    /// retries of failed downloads (mms::PENDING): when next, and those under way
    next_mms_retry: f64,
    mms_inflight: std::collections::HashSet<i64>,
    /// the XCAP sign-in (call settings), while it lasts
    xcap: Option<crate::xcap::Session>,
    /// when the calls' sound statistics next go out (`media` events, once a second)
    next_media_ev: f64,
    /// a Bluetooth headset (titan-hfp): its name while connected, and its voice link's codec
    /// while that is up
    bt_headset: String,
    bt_air: Option<crate::bt::Air>,
    /// the voice effect for our calls (voicefx.rs): pitch in semitones and octaves; until the
    /// last call ends, never on an emergency call
    voice: (f32, i32),
    // ---- emergency calls (TS 23.167, TS 24.229 5.1.6) ----
    /// this is the emergency instance: emergency PDN, emergency registration, sos Contact
    pub emergency: bool,
    /// the emergency registration failed: calls go unauthenticated, without IPsec
    sos_unregistered: bool,
    /// the position sent with an emergency INVITE
    pub location: Option<crate::loc::Fix>,
    /// emergency instance: when it started, whether a call got through, when the last ended
    sos_started: f64,
    pub sos_connected: bool,
    sos_ended_at: Option<f64>,
    /// main instance: the emergency instance running for a call, and the number it calls
    sos_child: Option<SosChild>,
    /// main instance: the next emergency number dials here (the emergency instance failed)
    sos_here: bool,
}

/// The emergency instance as the main one sees it
struct SosChild {
    proc: std::process::Child,
    sock: Option<UnixStream>,
    buf: Vec<u8>,
    number: String,
    connected: bool,
}

/// An MMS job's outcome, for the main loop (which owns the inbox and the control socket)
enum MmsDone {
    /// `mid`: the placeholder a retried download replaces
    /// `sender`: who wrote it, when the thread is a group (`peer` the group's numbers)
    Received { peer: String, body: String, mid: Option<i64>, sender: Option<String> },
    Failed { peer: String, why: String, mid: Option<i64>, url: String, tid: String },
    Sent { mid: i64, ok: bool, why: String },
}

fn rr(lo: u32, hi: u32) -> u32 {
    crate::util::randrange(lo as u64, hi as u64) as u32
}

impl Ua {
    pub fn new(pdn: Pdn, id: Identity, sim: Isim, at: At) -> Ua {
        let mut ua = Self::with_inbox(pdn, id, sim, at, sms::Inbox::open());
        // The modem asserts (imc_reg_msghdlr.c:2427) about 13 s after our "Registered" report
        // (2026-11-15, docs/modem.md), so the IMC link is off unless TITAN_IMS_IMC=1
        if std::env::var("TITAN_IMS_IMC").as_deref() == Ok("1") {
            ua.imc = imc::Imc::new(Some(imc::SOCK));
        }
        ua
    }

    fn with_inbox(pdn: Pdn, id: Identity, sim: Isim, at: At, inbox: sms::Inbox) -> Ua {
        let addr = pdn.addr;
        let pcscf = pdn.pcscf[0];
        let port_c = (rr(40000, 50000)) as u16 & !1;
        let auth_hdr = format!(
            "Digest username=\"{}\",realm=\"{}\",nonce=\"\",algorithm=AKAv1-MD5,uri=\"sip:{}\",response=\"\"",
            id.impi, id.domain, id.domain
        );
        Ua {
            pdn,
            id,
            sim,
            at,
            addr,
            pcscf,
            xfrm: Xfrm::new(),
            call_id: token_hex(12),
            tag: token_hex(5),
            port_c,
            port_s: port_c + 1,
            spi_c: rr(0x1000_0000, 0x7fff_ffff),
            spi_s: rr(0x1000_0000, 0x7fff_ffff),
            server: None,
            pcscf_port_s: 5060,
            pcscf_port_c: 0,
            auth_hdr,
            cseq: 0,
            reg_cseq: 0,
            udp: vec![],
            conns: HashMap::new(),
            bufs: HashMap::new(),
            conn: None,
            listener: None,
            ctl: None,
            ctl_clients: HashMap::new(),
            calls: HashMap::new(),
            by_call_id: HashMap::new(),
            next_id: 1,
            expires: 0,
            next_refresh: 0.0,
            routes: vec![],
            tel: None,
            sip: None,
            registered: false,
            sub_call_id: token_hex(12),
            sub_cseq: 0,
            next_subscribe: 0.0,
            mwi_call_id: token_hex(12),
            mwi_cseq: 0,
            next_mwi: 0.0,
            voicemail_uri: None,
            voicemail: (false, 0, 0),
            bt_headset: String::new(),
            bt_air: None,
            voice: (0.0, 0),
            next_ping: 0.0,
            notified: false,
            inbox,
            sms_mr: crate::util::rand_below(256) as u8,
            sms_out: HashMap::new(),
            sms_calls: HashMap::new(),
            restart: None,
            ussd: None,
            ussd_deadline: 0.0,
            ussd_waiting: false,
            imc: imc::Imc::new(None),
            mms_tx: channel().0,
            mms_rx: channel().1,
            next_mms_retry: 0.0,
            mms_inflight: std::collections::HashSet::new(),
            xcap: None,
            next_media_ev: 0.0,
            emergency: false,
            sos_unregistered: false,
            location: None,
            sos_started: now(),
            sos_connected: false,
            sos_ended_at: None,
            sos_child: None,
            sos_here: false,
        }
        .with_mms_channel()
    }

    /// The emergency instance: its own PDN, AT channel and SIM channel; no SMS store
    pub fn new_emergency(pdn: Pdn, id: Identity, sim: Isim, at: At) -> Ua {
        let tmp = std::env::temp_dir().join(format!("titan-ims-sos-{}.sqlite3", std::process::id()));
        let mut ua = Self::with_inbox(pdn, id, sim, at, sms::Inbox::at(tmp.to_str().unwrap_or("/tmp/titan-ims-sos.sqlite3")));
        ua.emergency = true;
        ua
    }

    /// No emergency registration: the call goes to the P-CSCF unprotected (TS 24.229 5.1.6.8.2)
    pub fn prepare_unregistered(&mut self) {
        log("emergency: calling without registration");
        self.sos_unregistered = true;
        self.server = None;
        self.xfrm.clear(self.addr);
        self.pcscf_port_s = 5060;
        self.next_refresh = f64::INFINITY;
        if let Some(fd) = self.conn {
            self.drop_conn(fd);
        }
        if self.listener.is_none() {
            let _ = self.listen();
        }
    }

    fn with_mms_channel(mut self) -> Ua {
        let (tx, rx) = channel();
        self.mms_tx = tx;
        self.mms_rx = rx;
        self
    }

    // ---- transport ----

    fn udp_sock(&mut self, port: u16) -> std::io::Result<UdpSocket> {
        let s = udp(&self.pdn.dev, self.addr, port, true, None)?;
        let dup = s.try_clone()?;
        self.udp.push(s);
        Ok(dup)
    }

    fn connect(&mut self) -> std::io::Result<RawFd> {
        let s = tcp_connect(&self.pdn.dev, self.addr, self.port_c, self.pcscf, self.pcscf_port_s, std::time::Duration::from_secs(8))?;
        let fd = s.as_raw_fd();
        self.conns.insert(fd, s);
        self.bufs.insert(fd, vec![]);
        self.conn = Some(fd);
        Ok(fd)
    }

    fn listen(&mut self) -> std::io::Result<()> {
        self.listener = Some(tcp_listen(&self.pdn.dev, self.addr, self.port_s)?);
        Ok(())
    }

    /// Send on `conn` (or the main connection), reconnecting once; on an unrecoverable failure
    /// of a named connection, ask to start over
    fn send(&mut self, data: &[u8], conn: Option<RawFd>) {
        let named = conn.filter(|fd| self.conns.contains_key(fd));
        let target = named.or(self.conn);
        let fd = match target {
            Some(fd) => fd,
            None => match self.connect() {
                Ok(fd) => fd,
                Err(_) => {
                    self.restart = Some("no connection".into());
                    return;
                }
            },
        };
        if let Some(c) = self.conns.get_mut(&fd) {
            if c.write_all(data).is_ok() {
                return;
            }
        }
        // failed: drop it
        self.drop_conn(fd);
        if named.is_some() {
            self.restart = Some("a connection failed".into());
            return;
        }
        match self.connect() {
            Ok(fd) => {
                if let Some(c) = self.conns.get_mut(&fd) {
                    let _ = c.write_all(data);
                }
            }
            Err(_) => self.restart = Some("reconnect failed".into()),
        }
    }

    /// The P-CSCF closed the main connection: connect again at once and refresh the registration
    /// over the new one, so the network can reach the phone again straight away. Before, one
    /// silent try was made; when it failed, the next refresh (minutes later) found no connection,
    /// the service exited, and systemd's 120 s (more while asleep) left calls unreachable
    /// (2026-11-23, 15:30-15:35). Three tries, 2 s apart, then start over.
    fn reconnect_now(&mut self) {
        stay_awake(30);
        let mut last = String::new();
        for i in 1..=3 {
            match self.connect() {
                Ok(_) => {
                    log(&format!("reconnected (try {i}): refreshing the registration"));
                    self.next_refresh = now();
                    return;
                }
                Err(e) => {
                    last = e.to_string();
                    if i < 3 {
                        std::thread::sleep(std::time::Duration::from_secs(2));
                    }
                }
            }
        }
        self.restart = Some(format!("reconnect failed: {last}"));
    }

    fn drop_conn(&mut self, fd: RawFd) {
        self.bufs.remove(&fd);
        self.conns.remove(&fd); // closes the stream
        if self.conn == Some(fd) {
            self.conn = None;
        }
    }

    // ---- registration ----

    fn security_client(&self) -> String {
        OFFER
            .iter()
            .map(|(a, e)| {
                format!(
                    "ipsec-3gpp;prot=esp;mod=trans;spi-c={};spi-s={};port-c={};port-s={};alg={};ealg={}",
                    self.spi_c, self.spi_s, self.port_c, self.port_s, a, e
                )
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn contact(&self, port: Option<u16>, sms: bool) -> String {
        format!(
            "<sip:{}@[{}]:{}{}>;+sip.instance=\"<{}>\";+g.3gpp.icsi-ref=\"{}\";audio{}",
            self.id.user,
            self.addr,
            port.unwrap_or(self.port_s),
            // an emergency registration's Contact carries the "sos" URI parameter
            if self.emergency { ";sos" } else { "" },
            self.id.instance,
            ICSI_MMTEL,
            if sms && !self.emergency { ";+g.3gpp.smsip" } else { "" }
        )
    }

    fn pani(&mut self) -> Vec<String> {
        match self.id.cell_info(&mut self.at) {
            Some(p) => vec![format!("P-Access-Network-Info: {p}")],
            None => vec![],
        }
    }

    fn register_msg(&mut self, protected: bool, expires: u64) -> Vec<u8> {
        self.cseq += 1;
        self.reg_cseq = self.cseq;
        let port = if protected { self.port_s } else { 5060 };
        let via = if protected {
            format!("Via: SIP/2.0/TCP [{}]:{};branch=z9hG4bK{}", self.addr, port, token_hex(8))
        } else {
            format!("Via: SIP/2.0/UDP [{}]:{};branch=z9hG4bK{};rport", self.addr, port, token_hex(8))
        };
        let mut h = vec![
            format!("REGISTER sip:{} SIP/2.0", self.id.domain),
            via,
            "Max-Forwards: 70".into(),
            format!("From: <{}>;tag={}", self.id.impu, self.tag),
            format!("To: <{}>", self.id.impu),
            format!("Call-ID: {}", self.call_id),
            format!("CSeq: {} REGISTER", self.cseq),
            format!("Contact: {}", self.contact(Some(port), true)),
            format!("Expires: {expires}"),
            format!("Allow: {ALLOW}"),
            "Supported: path,gruu,sec-agree".into(),
            "Require: sec-agree".into(),
            "Proxy-Require: sec-agree".into(),
            format!("User-Agent: {USER_AGENT}"),
            format!("Authorization: {}", self.auth_hdr),
        ];
        h.extend(self.pani());
        h.push(format!("Security-Client: {}", self.security_client()));
        if let Some(s) = &self.server {
            h.push(format!("Security-Verify: {s}"));
        }
        h.push("Content-Length: 0".into());
        format!("{}\r\n\r\n", h.join("\r\n")).into_bytes()
    }

    /// Answer a 401: the SIM's AKA, the digest, and the IPsec SAs. Ok(true) when the SAs are up,
    /// Ok(false) to retry after a resync, Err on a real failure.
    fn challenge(&mut self, m: &Msg) -> Result<bool, String> {
        let p = params(m.get("www-authenticate").unwrap_or(""));
        let nonce = b64decode(p.get("nonce").map(|s| s.as_str()).unwrap_or(""));
        if nonce.len() < 32 || !p.get("algorithm").map(|a| a.to_lowercase().contains("aka")).unwrap_or(false) {
            return Err("not an AKA challenge".into());
        }
        let realm = p.get("realm").cloned().unwrap_or_else(|| self.id.domain.clone());
        // the SIM runs the authentication; we pass RAND and AUTN and read back its result
        let got = { Isim::auth(&self.sim, &mut self.at, &nonce[..16], &nonce[16..32]) }.ok_or("the SIM refused the challenge")?;
        let uri = format!("sip:{}", self.id.domain);
        let (res, ck, ik) = match got {
            Aka::Resync(auts) => {
                log("AKA: the SIM asks to resynchronise");
                self.auth_hdr = format!(
                    "Digest username=\"{}\",realm=\"{}\",nonce=\"{}\",uri=\"{}\",response=\"\",algorithm={},auts=\"{}\"",
                    self.id.impi,
                    realm,
                    p.get("nonce").cloned().unwrap_or_default(),
                    uri,
                    p.get("algorithm").cloned().unwrap_or_default(),
                    b64encode(&auts)
                );
                return Ok(false);
            }
            Aka::Ok { res, ck, ik } => (res, ck, ik),
        };
        let nonce_s = p.get("nonce").cloned().unwrap_or_default();
        let algorithm = p.get("algorithm").cloned().unwrap_or_default();
        let qop = if p.get("qop").map(|q| q.contains("auth")).unwrap_or(false) { Some("auth") } else { None };
        let cnonce = token_hex(8);
        let nc = "00000001";
        // the digest response (RFC 3310): the SIM's RES is the password
        let mut ha1_in = format!("{}:{}:", self.id.impi, realm).into_bytes();
        ha1_in.extend_from_slice(&res);
        let ha1 = md5_hex(&ha1_in);
        let ha2 = md5_hex(format!("REGISTER:{uri}").as_bytes());
        let resp = if let Some(q) = qop {
            md5_hex(format!("{ha1}:{nonce_s}:{nc}:{cnonce}:{q}:{ha2}").as_bytes())
        } else {
            md5_hex(format!("{ha1}:{nonce_s}:{ha2}").as_bytes())
        };
        self.auth_hdr = format!(
            "Digest username=\"{}\",realm=\"{}\",nonce=\"{}\",uri=\"{}\",response=\"{}\",algorithm={}",
            self.id.impi, realm, nonce_s, uri, resp, algorithm
        );
        if let Some(q) = qop {
            self.auth_hdr += &format!(",cnonce=\"{cnonce}\",qop={q},nc={nc}");
        }
        // pick the network's strongest IPsec offer
        let mut best: Option<String> = None;
        let mut bq = -1.0f64;
        for o in m.get("security-server").unwrap_or("").split(',') {
            let o = o.trim();
            let q: f64 = params(o).get("q").and_then(|v| v.parse().ok()).unwrap_or(0.0);
            if q > bq && o.starts_with("ipsec-3gpp") {
                best = Some(o.to_string());
                bq = q;
            }
        }
        let best = best.ok_or("no IPsec offer")?;
        self.server = Some(best.clone());
        let s = params(&best);
        let alg = s.get("alg").cloned().unwrap_or_default();
        let ealg = s.get("ealg").cloned().unwrap_or_else(|| "null".into());
        log(&format!("security: {alg}, {ealg}"));
        let (ak, ek) = Xfrm::keys(&alg, &ealg, &ck, &ik);
        self.pcscf_port_s = s.get("port-s").and_then(|v| v.parse().ok()).ok_or("no port-s")?;
        self.pcscf_port_c = s.get("port-c").and_then(|v| v.parse().ok()).ok_or("no port-c")?;
        let spi_s_net: u32 = s.get("spi-s").and_then(|v| v.parse().ok()).ok_or("no spi-s")?;
        let spi_c_net: u32 = s.get("spi-c").and_then(|v| v.parse().ok()).ok_or("no spi-c")?;
        let (me, them) = (self.addr, self.pcscf);
        self.xfrm.clear(self.addr);
        self.xfrm.sa(me, them, spi_s_net, self.port_c, self.pcscf_port_s, "out", &alg, &ealg, &ak, &ek)?;
        self.xfrm.sa(me, them, spi_c_net, self.port_s, self.pcscf_port_c, "out", &alg, &ealg, &ak, &ek)?;
        self.xfrm.sa(them, me, self.spi_s, self.pcscf_port_c, self.port_s, "in", &alg, &ealg, &ak, &ek)?;
        self.xfrm.sa(them, me, self.spi_c, self.pcscf_port_s, self.port_c, "in", &alg, &ealg, &ak, &ek)?;
        Ok(true)
    }

    /// The next final response on the main connection (for the protected REGISTER)
    fn wait_status(&mut self, secs: f64) -> Option<Msg> {
        let fd = self.conn?;
        let end = now() + secs;
        while now() < end {
            if readable(&[fd], ((end - now()) * 1000.0).max(0.0) as i32).is_empty() {
                continue;
            }
            let mut b = [0u8; 65535];
            let n = self.conns.get_mut(&fd)?.read(&mut b).ok()?;
            if n == 0 {
                return None;
            }
            let buf = self.bufs.get_mut(&fd)?;
            buf.extend_from_slice(&b[..n]);
            loop {
                let (raw, rest) = frame(buf);
                *buf = rest;
                match raw {
                    None => break,
                    Some(raw) => {
                        let m = Msg::parse(&raw);
                        if m.status.is_some_and(|s| s >= 200) {
                            return Some(m);
                        }
                    }
                }
            }
        }
        None
    }

    pub fn register(&mut self) -> bool {
        let plain = match self.udp_sock(5060) {
            Ok(s) => s,
            Err(_) => return false,
        };
        let client = match self.udp_sock(self.port_c) {
            Ok(s) => s,
            Err(_) => return false,
        };
        let server = match self.udp_sock(self.port_s) {
            Ok(s) => s,
            Err(_) => return false,
        };
        if self.listen().is_err() {
            return false;
        }
        let dest = SocketAddrV6::new(self.pcscf, 5060, 0, 0);
        let mut ok = false;
        for _ in 0..MAX_REGISTER_TRIES {
            let msg = self.register_msg(false, 3600);
            let _ = plain.send_to(&msg, dest);
            log("REGISTER sent");
            if readable(&[plain.as_raw_fd()], 15000).is_empty() {
                log("no answer");
                continue;
            }
            let mut b = [0u8; 65535];
            let Ok(n) = plain.recv(&mut b) else { continue };
            let m = Msg::parse(&b[..n]);
            log(&m.describe());
            if m.status != Some(401) {
                return false;
            }
            match self.challenge(&m) {
                Ok(true) => {
                    ok = true;
                    break;
                }
                Ok(false) => continue, // resynced: try again
                Err(e) => {
                    log(&format!("challenge: {e}"));
                    return false;
                }
            }
        }
        if !ok {
            return false;
        }
        if let Err(e) = self.connect() {
            log(&format!("TCP through IPsec: {}", strerror(&e)));
            return false;
        }
        let msg = self.register_msg(true, 3600);
        self.send(&msg, None);
        log("REGISTER sent (protected)");
        let m = match self.wait_status(20.0) {
            Some(m) => m,
            None => {
                log("no answer to the protected REGISTER");
                return false;
            }
        };
        log(&m.describe());
        if m.status != Some(200) {
            return false;
        }
        self.registered_ok(&m);
        // keep only the server socket
        let keep = server.as_raw_fd();
        self.udp.retain(|s| s.as_raw_fd() == keep);
        drop((plain, client));
        true
    }

    fn registered_ok(&mut self, m: &Msg) {
        // registered (again): the network's emergency numbers may have changed with it
        crate::modem::save_emergency_numbers(&mut self.at);
        let mut e: Option<u64> = None;
        for c in m.all("contact") {
            e = e.or_else(|| params(c).get("expires").and_then(|v| v.parse().ok()));
        }
        self.expires = e.or_else(|| m.get("expires").and_then(|v| v.parse().ok())).unwrap_or(600);
        self.routes.clear();
        for r in m.all("service-route") {
            self.routes.extend(r.split(',').map(|x| x.trim().to_string()));
        }
        for a in m.all("p-associated-uri") {
            for u in angles(a) {
                if u.starts_with("tel:") {
                    self.tel.get_or_insert(u);
                } else if u.starts_with("sip:") {
                    self.sip.get_or_insert(u);
                }
            }
        }
        self.next_refresh = now() + (self.expires as f64 * 0.6).max(60.0);
        self.registered = true;
        let associated: Vec<String> = m.all("p-associated-uri").iter().flat_map(|a| angles(a)).map(|u| shape(&u)).collect();
        log(&format!(
            "REGISTERED: {} s, service routes {}; SIM identity {}; associated {}",
            self.expires,
            self.routes.len(),
            shape(&self.id.impu),
            if associated.is_empty() { "none".into() } else { associated.join(", ") }
        ));
        self.emit(obj(vec![("ev", js("registered")), ("on", J::Bool(true))]));
    }

    fn my_uri(&self) -> String {
        if self.sos_unregistered {
            return "sip:anonymous@anonymous.invalid".into();
        }
        self.tel.clone().or_else(|| self.sip.clone()).unwrap_or_else(|| self.id.impu.clone())
    }

    fn via(&self, branch: Option<&str>) -> String {
        format!("Via: SIP/2.0/TCP [{}]:{};branch={}", self.addr, self.port_s, branch.map(String::from).unwrap_or_else(|| format!("z9hG4bK{}", token_hex(8))))
    }

    fn first_route(&self) -> String {
        format!("<sip:[{}]:{};lr>", self.pcscf, self.pcscf_port_s)
    }

    fn routes_with_first(&self) -> String {
        let mut v = vec![self.first_route()];
        v.extend(self.routes.iter().cloned());
        v.join(", ")
    }

    fn subscribe(&mut self) {
        self.sub_cseq += 1;
        let (call_id, cseq) = (self.sub_call_id.clone(), self.sub_cseq);
        self.subscribe_to("reg", "application/reginfo+xml", &call_id, cseq);
        self.next_subscribe = now() + 2000.0;
    }

    /// Voicemail waiting (RFC 3842), to our own address; refreshed before it expires
    fn subscribe_mwi(&mut self) {
        self.mwi_cseq += 1;
        let (call_id, cseq) = (self.mwi_call_id.clone(), self.mwi_cseq);
        self.subscribe_to("message-summary", "application/simple-message-summary", &call_id, cseq);
        self.next_mwi = now() + 2000.0; // until the answer's Expires sets it
    }

    fn subscribe_to(&mut self, event: &str, accept: &str, call_id: &str, cseq: u32) {
        let tag = &md5_hex(call_id.as_bytes())[..10];
        let pani = self.pani();
        let mut h = vec![
            format!("SUBSCRIBE {} SIP/2.0", self.id.impu),
            self.via(None),
            "Max-Forwards: 70".into(),
            format!("Route: {}", self.routes_with_first()),
            format!("From: <{}>;tag={}", self.id.impu, tag),
            format!("To: <{}>", self.id.impu),
            format!("Call-ID: {call_id}"),
            format!("CSeq: {cseq} SUBSCRIBE"),
            format!("Contact: {}", self.contact(None, false)),
            format!("Event: {event}"),
            format!("Accept: {accept}"),
            "Expires: 3600".into(),
            format!("P-Preferred-Identity: <{}>", self.id.impu),
            format!("Security-Verify: {}", self.server.clone().unwrap_or_default()),
            "Require: sec-agree".into(),
            "Proxy-Require: sec-agree".into(),
            format!("User-Agent: {USER_AGENT}"),
        ];
        h.extend(pani);
        h.push("Content-Length: 0".into());
        let msg = format!("{}\r\n\r\n", h.join("\r\n")).into_bytes();
        self.send(&msg, None);
    }

    /// A message-summary body (RFC 3842): kept, written for the apps, announced on a change
    fn on_message_summary(&mut self, body: &str) {
        let s = parse_message_summary(body);
        if let Some(u) = &s.account {
            self.voicemail_uri = Some(u.clone());
        }
        self.set_voicemail(s.waiting, s.new, s.old);
    }

    /// A voicemail indication in an SMS (networks that refuse the message-summary subscription
    /// send these): the count when it gives one, else at least one while waiting
    fn on_voicemail_sms(&mut self, m: sms::Mwi) {
        log(&format!("SMS: voicemail indication ({}), {}{}", m.how, if m.active { "waiting" } else { "cleared" }, m.count.map(|n| format!(", {n}")).unwrap_or_default()));
        let (_, new, old) = self.voicemail;
        let new = if m.active { m.count.unwrap_or(new.max(1)) } else { 0 };
        self.set_voicemail(m.active, new, old);
    }

    /// The voicemail state: written for the apps, announced on a change
    fn set_voicemail(&mut self, waiting: bool, new: u32, old: u32) {
        let tmp = format!("{VOICEMAIL}.new");
        let text = format!("{{\"waiting\": {waiting}, \"new\": {new}, \"old\": {old}}}\n");
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, VOICEMAIL);
        }
        if (waiting, new, old) != self.voicemail {
            log(&format!("voicemail: waiting {waiting}, {new} new, {old} old"));
            self.voicemail = (waiting, new, old);
            self.emit(obj(vec![("ev", js("voicemail")), ("waiting", J::Bool(waiting)), ("new", J::Num(new as f64)), ("old", J::Num(old as f64))]));
        }
    }

    /// Sign in to the XCAP server `naf` through the BSF `bsf` with GBA (xcap.rs): the B-TID and
    /// Ks_NAF, kept for half an hour. The log gets status codes only.
    fn xcap_session(&mut self, naf: &str, bsf: &str, iface: &str) -> Result<crate::xcap::Session, String> {
        use crate::xcap::*;
        let impi = self.id.impi.clone();
        // the BSF and XCAP servers answer HTTPS on the public internet (T-Mobile's, 2026-11-20), so
        // the default route serves (Wi-Fi or LTE); `iface` holds it to one
        let route = ((!iface.is_empty()).then(|| iface.to_string()), None);
        // `bsf` may carry a path ("host/bsf-auth/"); the realm is the host
        let (bsf_host, bsf_path) = match bsf.find('/') {
            Some(i) => (&bsf[..i], bsf[i..].to_string()),
            None => (bsf, "/".to_string()),
        };
        let bsf_url = format!("https://{bsf_host}{bsf_path}");
        let first = format!("Digest username=\"{impi}\",realm=\"{bsf_host}\",nonce=\"\",uri=\"{bsf_path}\",response=\"\"");
        let headers = self.xcap_headers();
        let r = get(&bsf_url, &route, Some(&first), &headers, &[])?;
        log(&format!("xcap: BSF first answer {}", r.status));
        let chal = r.www_auth.filter(|_| r.status == 401).ok_or(format!("BSF answered {}", r.status))?;
        let (rand, autn) = aka_nonce(&chal).ok_or("BSF challenge without an AKA nonce")?;
        let (res, ck, ik) = match self.sim.auth(&mut self.at, &rand, &autn) {
            Some(crate::modem::Aka::Ok { res, ck, ik }) => (res, ck, ik),
            Some(crate::modem::Aka::Resync(_)) => return Err("the SIM asked to resynchronise".into()),
            None => return Err("the SIM refused the challenge".into()),
        };
        let auth = digest(&chal, &impi, &res, "GET", &bsf_path, b"", &new_cnonce());
        let r = get(&bsf_url, &route, Some(&auth), &headers, &[])?;
        log(&format!("xcap: BSF second answer {} ({} bytes)", r.status, r.body.len()));
        if r.status != 200 {
            return Err(format!("BSF answered {} to the SIM's response", r.status));
        }
        let btid = xml_text(&r.body, "btid").ok_or("no B-TID in the BSF's answer")?;
        let password = crate::util::b64encode(&ks_naf(&ck, &ik, &rand, &impi, naf, &UA_TLS_AES256_SHA256));
        Ok(Session { btid, password, naf: naf.to_string(), until: now() + 1800.0 })
    }

    /// What the carrier wants on the BSF and XCAP requests (titan-carrier): its user agent, and
    /// the IMEI in a header of its own where it asks (T-Mobile: X-TMUS-IMEI; without them its
    /// BSF answers 403 instead of a challenge)
    fn xcap_headers(&self) -> Vec<String> {
        let Some(c) = crate::xcap::carrier_of(&self.id.mccmnc) else { return vec![] };
        let mut h = vec![format!("User-Agent: {}", c.xcap_ua)];
        if let (Some(name), Some(imei)) = (c.xcap_imei_header, crate::xcap::imei_from_instance(&self.id.instance)) {
            h.push(format!("{name}: {imei}"));
        }
        h
    }

    /// One XCAP request on our simservs document (`selector` "" for all of it), signed in (a
    /// lapsed or refused session is renewed once)
    fn xcap_request(&mut self, method: &str, selector: &str, body: Option<(&str, &str)>, iface: &str) -> Result<crate::xcap::Reply, String> {
        use crate::xcap::*;
        let (naf, bsf) = hosts(&self.id.mccmnc).ok_or("no XCAP server known for this SIM")?;
        let (naf, bsf) = (naf.as_str(), bsf.as_str());
        let xui = self.sip.clone().or_else(|| self.tel.clone()).ok_or("no public identity")?;
        let path = node_path(&format!("/simservs.ngn.etsi.org/users/{xui}/simservs.xml"), selector);
        let url = format!("https://{naf}{path}");
        let route = ((!iface.is_empty()).then(|| iface.to_string()), None);
        let mut extra = vec![format!("X-3GPP-Intended-Identity: \"{xui}\"")];
        extra.extend(self.xcap_headers());
        for attempt in 0..2 {
            if self.xcap.as_ref().is_none_or(|s| s.until < now() || s.naf != naf) {
                self.xcap = Some(self.xcap_session(naf, bsf, iface)?);
            }
            let r = request(method, &url, &route, None, &extra, &XCAP_CIPHERS, body)?;
            let r = if r.status == 401 {
                let chal = r.www_auth.ok_or("401 without a challenge")?;
                let s = self.xcap.as_ref().unwrap();
                let auth = digest(&chal, &s.btid, s.password.as_bytes(), method, &path, body.map(|b| b.0.as_bytes()).unwrap_or(b""), &new_cnonce());
                request(method, &url, &route, Some(&auth), &extra, &XCAP_CIPHERS, body)?
            } else {
                r
            };
            log(&format!("xcap: {method} {} answer {} ({} bytes)", if selector.is_empty() { "document" } else { "node" }, r.status, r.body.len()));
            if r.status == 401 && attempt == 0 {
                self.xcap = None; // signed in again once
                continue;
            }
            return Ok(r);
        }
        Err("XCAP refused the session".into())
    }

    /// Our call settings from the XCAP server; the document also goes to xcap::DOC (root only)
    pub fn xcap_get(&mut self, iface: &str) -> Result<crate::xcap::Settings, String> {
        let r = self.xcap_request("GET", "", None, iface)?;
        if r.status != 200 {
            return Err(format!("XCAP answered {}", r.status));
        }
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        if let Ok(mut f) = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(crate::xcap::DOC) {
            let _ = f.write_all(r.body.as_bytes());
        }
        Ok(crate::xcap::parse_settings(&r.body))
    }

    /// Change one setting (xcap::change), then read them all back
    pub fn xcap_set(&mut self, what: &str, on: bool, rule: &str, number: &str, iface: &str) -> Result<crate::xcap::Settings, String> {
        let (selector, body, ct) = crate::xcap::change(what, on, rule, number).ok_or("unknown setting")?;
        let r = self.xcap_request("PUT", &selector, Some((&body, ct)), iface)?;
        if r.status != 200 && r.status != 201 {
            return Err(format!("XCAP answered {} to the change", r.status));
        }
        self.xcap_get(iface)
    }

    /// Call voicemail: the Message-Account the network named, else our own number (most
    /// networks' voicemail answers a call to it)
    pub fn dial_voicemail(&mut self) {
        let target = self.voicemail_uri.clone().or_else(|| self.tel.clone()).or_else(|| self.sip.clone());
        let Some(t) = target else {
            self.emit(obj(vec![("ev", js("error")), ("text", js("no voicemail number from the network"))]));
            return;
        };
        let digits: String = t.split(['@', ';']).next().unwrap_or("").chars().filter(|c| c.is_ascii_digit() || *c == '+').collect();
        if digits.is_empty() {
            self.emit(obj(vec![("ev", js("error")), ("text", js("no voicemail number from the network"))]));
            return;
        }
        self.dial(&digits);
    }

    // ---- calls ----

    fn sdp(&self, cid: u32, answer: bool) -> Vec<u8> {
        let call = &self.calls[&cid];
        let m = call.media.as_ref().unwrap();
        let a = self.addr.to_string();
        let mut lines = vec![
            "v=0".to_string(),
            format!("o=- {} {} IN IP6 {}", call.id + 1000, call.cseq, a),
            "s=-".into(),
            format!("c=IN IP6 {}", a),
            "b=AS:49".into(),
            "b=RS:600".into(),
            "b=RR:2000".into(),
            "t=0 0".into(),
        ];
        let wb = m.codec_wb();
        let (pt, dtmf_pt, octet) = (m.pt, m.dtmf_pt, m.octet);
        if answer {
            let mut pts = vec![pt.to_string()];
            if let Some(d) = dtmf_pt {
                pts.push(d.to_string());
            }
            lines.push(format!("m=audio {} RTP/AVP {}", m.port, pts.join(" ")));
            let wide = wb || m.evs_fmtp().is_some();
            if let Some(f) = m.evs_fmtp() {
                lines.push(format!("a=rtpmap:{pt} EVS/16000/1"));
                if !f.is_empty() {
                    lines.push(format!("a=fmtp:{pt} {f}"));
                }
            } else {
                lines.push(format!("a=rtpmap:{} {}/{}/1", pt, if wb { "AMR-WB" } else { "AMR" }, if wb { 16000 } else { 8000 }));
                lines.push(format!("a=fmtp:{} mode-change-capability=2;max-red=0{}", pt, if octet { ";octet-align=1" } else { "" }));
            }
            if let Some(d) = dtmf_pt {
                lines.push(format!("a=rtpmap:{} telephone-event/{}", d, if wide { 16000 } else { 8000 }));
                lines.push(format!("a=fmtp:{d} 0-15"));
            }
        } else {
            // EVS first when its library is here (TS 26.114: the preferred codec leads)
            if crate::evs::available() {
                lines.push(format!("m=audio {} RTP/AVP 106 104 102 100 101", m.port));
                lines.push("a=rtpmap:106 EVS/16000/1".into());
                lines.push(format!("a=fmtp:106 {}", crate::evs::OFFER_FMTP));
            } else {
                lines.push(format!("m=audio {} RTP/AVP 104 102 100 101", m.port));
            }
            lines.extend([
                "a=rtpmap:104 AMR-WB/16000/1".into(),
                "a=fmtp:104 mode-change-capability=2;max-red=0".into(),
                "a=rtpmap:102 AMR/8000/1".into(),
                "a=fmtp:102 mode-change-capability=2;max-red=0".into(),
                "a=rtpmap:100 telephone-event/16000".into(),
                "a=fmtp:100 0-15".into(),
                "a=rtpmap:101 telephone-event/8000".into(),
                "a=fmtp:101 0-15".into(),
            ]);
        }
        lines.push("a=ptime:20".into());
        lines.push("a=maxptime:40".into());
        if call.qos_required || !answer {
            let up = call.final_invite; // established: both bearers are there
            lines.push(format!("a=curr:qos local {}", if call.qos_local || up { "sendrecv" } else { "none" }));
            lines.push(format!("a=curr:qos remote {}", if call.state == "qos-remote" || up { "sendrecv" } else { "none" }));
            lines.push("a=des:qos mandatory local sendrecv".into());
            lines.push(format!("a=des:qos {} remote sendrecv", if answer { "mandatory" } else { "optional" }));
            if answer && !call.qos_local && !up {
                lines.push("a=conf:qos remote sendrecv".into());
            }
        }
        // hold (RFC 3264 section 8.4): we send only while we hold; we receive only while held
        lines.push(match (call.held, call.remote_held) {
            (false, false) => "a=sendrecv",
            (true, false) => "a=sendonly",
            (false, true) => "a=recvonly",
            (true, true) => "a=inactive",
        }.into());
        format!("{}\r\n", lines.join("\r\n")).into_bytes()
    }

    fn request(&mut self, cid: u32, method: &str, body: Option<&[u8]>, extra: &[String], branch: Option<String>, cseq: Option<u32>) {
        self.request_ct(cid, method, body.map(|b| ("application/sdp", b)), extra, branch, cseq);
    }

    /// An in-dialog (or initial) request of a call or USSD session, with a body of any type
    fn request_ct(&mut self, cid: u32, method: &str, body: Option<(&str, &[u8])>, extra: &[String], branch: Option<String>, cseq: Option<u32>) {
        let (target, routes, remote_uri, remote_tag, local_uri, local_tag, call_id, conn, cseq) = {
            let call = self.calls.get_mut(&cid).unwrap();
            let cseq = cseq.unwrap_or_else(|| {
                call.cseq += 1;
                call.cseq
            });
            (call.target.clone(), call.routes.clone(), call.remote_uri.clone(), call.remote_tag.clone(), call.local_uri.clone(), call.local_tag.clone(), call.call_id.clone(), None::<RawFd>, cseq)
        };
        let to = format!("<{}>{}", remote_uri, remote_tag.map(|t| format!(";tag={t}")).unwrap_or_default());
        let mut h = vec![format!("{method} {target} SIP/2.0"), self.via(branch.as_deref()), "Max-Forwards: 70".into()];
        if !routes.is_empty() {
            h.push(format!("Route: {}", routes.join(", ")));
        }
        h.extend([
            format!("From: <{}>;tag={}", local_uri, local_tag),
            format!("To: {to}"),
            format!("Call-ID: {call_id}"),
            format!("CSeq: {cseq} {method}"),
            format!("Contact: {}", self.contact(None, false)),
            format!("User-Agent: {USER_AGENT}"),
        ]);
        if let Some(s) = &self.server {
            // sec-agree only over IPsec (an unregistered emergency call has none)
            h.extend([format!("Security-Verify: {s}"), "Require: sec-agree".into(), "Proxy-Require: sec-agree".into()]);
        }
        h.extend(extra.iter().cloned());
        h.extend(self.pani());
        if let Some((ct, _)) = body {
            h.push(format!("Content-Type: {ct}"));
        }
        h.push(format!("Content-Length: {}", body.map_or(0, |(_, b)| b.len())));
        let mut data = format!("{}\r\n\r\n", h.join("\r\n")).into_bytes();
        if let Some((_, b)) = body {
            data.extend_from_slice(b);
        }
        let _ = conn;
        if method == "BYE" {
            if let Some(c) = self.calls.get_mut(&cid) {
                c.bye_at = Some(now());
            }
        }
        self.send(&data, None);
    }

    pub fn dial(&mut self, number: &str) {
        self.dial_to(number, None);
    }

    /// Merge the calls that are up into a conference (3GPP TS 24.147, RFC 4579): a call to the
    /// conference factory, then, once it's answered, a REFER to it for each call (Refer-To: that
    /// party with Replaces naming our dialog with them), one at a time. The network then moves
    /// each party into the conference and ends our call with them.
    pub fn merge(&mut self) {
        let parts: Vec<u32> = self.calls.values().filter(|c| c.state != "ended" && !c.ussd && c.final_invite && !c.conference).map(|c| c.id).collect();
        let conf = self.calls.values().find(|c| c.conference && c.state != "ended").map(|c| c.id);
        if let Some(cf) = conf {
            // a conference is up: the other calls join it
            if parts.is_empty() {
                return;
            }
            self.calls.get_mut(&cf).unwrap().conf_queue = parts;
            self.hold(cf, false);
            self.conf_next(cf);
            return;
        }
        if parts.len() < 2 {
            self.emit(obj(vec![("ev", js("error")), ("text", js("a conference needs two calls"))]));
            return;
        }
        let factory = format!("sip:mmtel@conf-factory.{}", self.id.domain);
        if let Some(cf) = self.dial_to("Conference", Some(factory)) {
            let c = self.calls.get_mut(&cf).unwrap();
            c.conference = true;
            c.conf_queue = parts;
            log(&format!("call {cf}: a conference for {} calls", c.conf_queue.len()));
        }
    }

    /// The next REFER of a conference's queue (none left: done)
    fn conf_next(&mut self, cf: u32) {
        let Some(pid) = self.calls.get_mut(&cf).and_then(|c| (!c.conf_queue.is_empty()).then(|| c.conf_queue.remove(0))) else { return };
        let Some(p) = self.calls.get(&pid).filter(|p| p.state != "ended") else {
            return self.conf_next(cf);
        };
        // Replaces is in the party's terms: to-tag theirs, from-tag ours (RFC 3891); a tel: party
        // as a SIP URI (a tel: URI takes no headers)
        let esc = |s: &str| s.replace('%', "%25").replace('@', "%40").replace(';', "%3B").replace('=', "%3D").replace('?', "%3F").replace('&', "%26");
        let replaces = format!("{}%3Bto-tag%3D{}%3Bfrom-tag%3D{}", esc(&p.call_id), esc(p.remote_tag.as_deref().unwrap_or("")), esc(&p.local_tag));
        let who = match p.remote_uri.strip_prefix("tel:") {
            Some(n) => format!("sip:{n}@{};user=phone", self.id.domain),
            None => p.remote_uri.clone(),
        };
        let extra = vec![
            format!("Refer-To: <{who}?Replaces={replaces}>"),
            format!("Referred-By: <{}>", self.my_uri()),
            "Supported: replaces".into(),
            "Accept: message/sipfrag".into(),
        ];
        self.request_ct(cf, "REFER", None, &extra, None, None);
        log(&format!("call {cf}: REFER for call {pid}"));
    }

    /// A call to `number`, or to `uri` when given; its id
    fn dial_to(&mut self, number: &str, uri: Option<String>) -> Option<u32> {
        let sos = number_uri(number, &self.id.domain).starts_with("urn:service:sos");
        // the main instance hands an emergency call to the emergency instance (its own PDN and
        // registration), unless that failed and it falls back to calling here
        if sos && !self.emergency && !std::mem::take(&mut self.sos_here) {
            self.start_sos(number);
            return None;
        }
        if !self.registered && !(self.emergency && self.sos_unregistered) {
            self.emit(obj(vec![("ev", js("error")), ("text", js("not registered"))]));
            return None;
        }
        if self.calls.values().any(|c| c.state != "ended" && !c.ussd && !c.final_invite) {
            self.emit(obj(vec![("ev", js("error")), ("text", js("another call is still being set up"))]));
            return None;
        }
        // a second call: the one up goes on hold first
        let up: Vec<u32> = self.calls.values().filter(|c| c.state != "ended" && !c.ussd && !c.held).map(|c| c.id).collect();
        for cid in up {
            self.hold(cid, true);
        }
        let id = self.next_id;
        self.next_id += 1;
        let mut call = Call::new(id, false, number);
        call.call_id = token_hex(12);
        call.local_uri = self.my_uri();
        call.remote_uri = uri.unwrap_or_else(|| number_uri(number, &self.id.domain));
        call.target = call.remote_uri.clone();
        call.routes = {
            let mut v = vec![self.first_route()];
            v.extend(self.routes.iter().cloned());
            v
        };
        call.media = Some(self.new_media());
        call.branch = Some(format!("z9hG4bK{}", token_hex(8)));
        call.cseq = 1;
        let call_id = call.call_id.clone();
        let branch = call.branch.clone();
        self.calls.insert(id, call);
        self.by_call_id.insert(call_id, id);
        self.set_state(id, "dialing", None);
        let sdp = self.sdp(id, false);
        let my = self.my_uri();
        let mut extra = vec![];
        // an emergency INVITE names no service (the URN is the service) and, unregistered, no
        // identity (TS 24.229 5.1.6.8)
        if !self.sos_unregistered {
            extra.push(format!("P-Preferred-Identity: <{my}>"));
        }
        if !sos {
            extra.push("P-Preferred-Service: urn:urn-7:3gpp-service.ims.icsi.mmtel".into());
        }
        extra.extend([
            format!("Accept-Contact: *;+g.3gpp.icsi-ref=\"{ICSI_MMTEL}\""),
            "Supported: 100rel,precondition,replaces,timer".into(),
            format!("Allow: {ALLOW}"),
            "Accept: application/sdp,application/3gpp-ims+xml".into(),
            "P-Early-Media: supported".into(),
            "Session-Expires: 1800".into(),
            "Min-SE: 90".into(),
            "Privacy: none".into(),
        ]);
        // the position by value (RFC 6442): the SDP and a PIDF-LO in one multipart body
        let fix = if sos { self.location.clone() } else { None };
        if let Some(f) = fix {
            let boundary = format!("titan{}", token_hex(6));
            let pidf = crate::loc::pidf(&f, &format!("pres:{}", my.trim_start_matches("sip:").trim_start_matches("tel:")));
            let mut body = format!("--{boundary}\r\nContent-Type: application/sdp\r\n\r\n").into_bytes();
            body.extend_from_slice(&sdp);
            body.extend(format!("\r\n--{boundary}\r\nContent-Type: application/pidf+xml\r\nContent-ID: <{}>\r\n\r\n{pidf}\r\n--{boundary}--\r\n", crate::loc::CONTENT_ID).into_bytes());
            extra.push(format!("Geolocation: <cid:{}>", crate::loc::CONTENT_ID));
            extra.push("Geolocation-Routing: no".into());
            let ct = format!("multipart/mixed;boundary={boundary}");
            self.request_ct(id, "INVITE", Some((&ct, &body)), &extra, branch, Some(1));
        } else {
            self.request(id, "INVITE", Some(&sdp), &extra, branch, Some(1));
        }
        self.calls.get_mut(&id).unwrap().sos = sos;
        log(&format!("call {id}: INVITE sent{}", if sos { " (emergency)" } else { "" }));
        Some(id)
    }

    fn set_state(&mut self, cid: u32, state: &str, reason: Option<&str>) {
        let (incoming, number) = {
            let call = self.calls.get_mut(&cid).unwrap();
            call.state = state.to_string();
            (call.incoming, call.number.clone())
        };
        let mut ev = vec![("ev", js("call")), ("id", J::Num(cid as f64)), ("state", js(state)), ("dir", js(if incoming { "in" } else { "out" })), ("number", js(&number))];
        if let Some(v) = &self.calls[&cid].verstat {
            ev.push(("verstat", js(v)));
        }
        if let Some(a) = &self.calls[&cid].attest {
            ev.push(("attest", js(a)));
        }
        if let Some(r) = reason {
            ev.push(("reason", js(r)));
        }
        self.emit(obj(ev));
        if state != "dialing" {
            log(&format!("call {cid}: {state}{}", reason.map(|r| format!(" ({r})")).unwrap_or_default()));
        }
    }

    fn end(&mut self, cid: u32, reason: Option<&str>) {
        if self.calls.get(&cid).map(|c| c.state.as_str()) == Some("ended") {
            return;
        }
        if let Some(call) = self.calls.get_mut(&cid) {
            if let Some(m) = call.media.as_mut() {
                m.stop();
            }
            call.media = None;
        }
        let (sos, connected) = self.calls.get(&cid).map(|c| (c.sos, c.final_invite || c.ringing || c.state == "ringing")).unwrap_or((false, false));
        self.set_state(cid, "ended", reason);
        // the voice effect lasts while calls do
        if self.voice != (0.0, 0) && !self.calls.values().any(|c| c.state != "ended" && !c.ussd) {
            self.voice = (0.0, 0);
            self.voice_event();
        }
        if sos && self.emergency {
            self.sos_connected |= connected;
            self.sos_ended_at = Some(now());
        } else if sos && !connected {
            // the last IMS path failed: the dialer tries the modem's own emergency call
            log("emergency: the call over the normal registration failed");
            self.emit(obj(vec![("ev", js("error")), ("text", js("emergency call over IMS failed")), ("fallback", js("modem"))]));
        }
        if !self.calls.values().any(|c| c.waiting && !c.final_invite && c.state != "ended") {
            self.beep(false);
        }
    }

    /// Their SDP, in answer or offer: set up the media. True on success.
    fn use_answer(&mut self, cid: u32, sdp: &Sdp) -> bool {
        // what their side offers (names and rates only: which codecs a call could use, EVS among them)
        let offered: Vec<String> = sdp.codecs.iter().map(|(_, n, r, _)| format!("{n}/{r}")).collect();
        let picked = pick_codec(sdp);
        log(&format!(
            "call {cid}: codecs offered {}; using {}",
            offered.join(" "),
            picked.as_ref().map(|c| if c.1.eq_ignore_ascii_case("EVS") { format!("EVS ({})", c.3) } else { c.1.clone() }).unwrap_or("none".into())
        ));
        let Some((pt, name, rate, fmtp)) = picked else { return false };
        let (Some(addr), Some(port)) = (sdp.addr.clone(), sdp.port) else { return false };
        let mode = fmtp
            .split(';')
            .find_map(|p| p.trim().strip_prefix("mode-set="))
            .and_then(|v| v.split(',').filter_map(|x| x.parse::<i32>().ok()).max());
        let limit = if name == "AMR-WB" { 8 } else { 7 };
        let mode = mode.map(|m| m.min(limit));
        let octet = fmtp.replace(' ', "").contains("octet-align=1");
        let evs = if name.eq_ignore_ascii_case("EVS") { crate::evs::negotiate(&fmtp) } else { None };
        let dtmf_pt = sdp.dtmf.iter().find(|(r, _)| *r == rate).map(|(_, pt)| *pt);
        let Ok(remote) = addr.parse::<Ipv6Addr>() else { return false };
        let call = self.calls.get_mut(&cid).unwrap();
        if let Some(m) = call.media.as_mut() {
            m.configure(SocketAddrV6::new(remote, port, 0, 0), &name, pt, octet, dtmf_pt, mode, evs);
            true
        } else {
            false
        }
    }

    /// a call's sound, on the headset when its voice link is up
    fn new_media(&self) -> Media {
        let mut m = Media::new(&self.pdn.dev, self.addr);
        if self.bt_air.is_some() {
            m.set_bt(self.bt_air, "earpiece");
            m.route("bluetooth");
        }
        m
    }

    fn bt_event(&mut self) {
        let ev = obj(vec![
            ("ev", js("bt")),
            ("headset", js(&self.bt_headset)),
            ("audio", J::Bool(self.bt_air.is_some())),
            ("codec", js(self.bt_air.map_or("", |a| a.name()))),
        ]);
        self.emit(ev);
    }

    /// the voice effect's shift for this call: none on an emergency call (the dispatcher hears
    /// the caller as they are)
    fn voice_for(&self, cid: u32) -> f32 {
        let sos = self.emergency || self.calls.get(&cid).is_some_and(|c| c.sos);
        if sos { 0.0 } else { crate::voicefx::semitones(self.voice.0, self.voice.1) }
    }

    fn voice_event(&mut self) {
        let ev = obj(vec![("ev", js("voice")), ("pitch", J::Num(self.voice.0 as f64)), ("octave", J::Num(self.voice.1 as f64))]);
        self.emit(ev);
    }

    fn media_start(&mut self, cid: u32) {
        let semis = self.voice_for(cid);
        if let Some(call) = self.calls.get_mut(&cid) {
            if let Some(m) = call.media.as_mut() {
                m.set_voice(semis);
                m.start();
            }
        }
    }

    pub fn hangup(&mut self, cid: u32) {
        let Some(call) = self.calls.get(&cid) else { return };
        if call.state == "ended" || call.ussd {
            return;
        }
        let (incoming, final_invite, state) = (call.incoming, call.final_invite, call.state.clone());
        if incoming && !final_invite {
            let code = if state != "ending" { 486 } else { 487 };
            self.final_response(cid, code, "Busy Here");
            self.end(cid, Some("declined"));
        } else if state == "active" || (final_invite && incoming) {
            self.request(cid, "BYE", None, &["Reason: SIP;cause=200;text=\"User hangup\"".into()], None, None);
            self.end(cid, Some("hung up"));
        } else {
            self.cancel_invite(cid);
            self.end(cid, Some("cancelled"));
        }
    }

    /// CANCEL our INVITE: same branch and CSeq, no To tag
    fn cancel_invite(&mut self, cid: u32) {
        {
            let call = &self.calls[&cid];
            let h = vec![
                format!("CANCEL {} SIP/2.0", call.target),
                self.via(call.branch.as_deref()),
                "Max-Forwards: 70".into(),
                format!("Route: {}", self.routes_with_first()),
                format!("From: <{}>;tag={}", call.local_uri, call.local_tag),
                format!("To: <{}>", call.remote_uri),
                format!("Call-ID: {}", call.call_id),
                "CSeq: 1 CANCEL".into(),
                format!("Security-Verify: {}", self.server.clone().unwrap_or_default()),
                "Require: sec-agree".into(),
                "Proxy-Require: sec-agree".into(),
                "Reason: SIP;cause=487;text=\"User hangup\"".into(),
                "Content-Length: 0".into(),
            ];
            let data = format!("{}\r\n\r\n", h.join("\r\n")).into_bytes();
            self.send(&data, None);
        }
    }

    pub fn answer(&mut self, cid: u32) {
        let ok = self.calls.get(&cid).map(|c| c.incoming && !c.final_invite && c.state != "ended").unwrap_or(false);
        if !ok {
            return;
        }
        // call waiting: the call up goes on hold, freeing the mic and the earpiece
        let up: Vec<u32> = self.calls.values().filter(|c| c.id != cid && c.state != "ended" && !c.ussd && c.final_invite && !c.held).map(|c| c.id).collect();
        for other in up {
            self.hold(other, true);
        }
        self.beep(false);
        self.calls.get_mut(&cid).unwrap().answered = true;
        let body = self.sdp(cid, true);
        self.respond_invite(cid, 200, "OK", Some(&body), &[format!("Allow: {ALLOW}")]);
        self.calls.get_mut(&cid).unwrap().final_invite = true;
        self.media_start(cid);
        self.set_state(cid, "active", None);
    }

    /// Hold or resume an established call: a re-INVITE whose SDP says sendonly (or sendrecv
    /// again). The sound stops at once on hold and comes back when the resume is accepted.
    pub fn hold(&mut self, cid: u32, on: bool) {
        let ok = self.calls.get(&cid).is_some_and(|c| c.state != "ended" && !c.ussd && c.final_invite && c.held != on && !c.reinvite);
        if !ok {
            return;
        }
        let branch = format!("z9hG4bK{}", token_hex(8));
        {
            let c = self.calls.get_mut(&cid).unwrap();
            c.held = on;
            c.reinvite = true;
            c.branch = Some(branch.clone());
            if on {
                if let Some(m) = c.media.as_mut() {
                    m.pause();
                }
            }
        }
        if !on {
            // one call has the sound: anything else up goes on hold
            let up: Vec<u32> = self.calls.values().filter(|c| c.id != cid && c.state != "ended" && !c.ussd && c.final_invite && !c.held).map(|c| c.id).collect();
            for other in up {
                self.hold(other, true);
            }
        }
        let body = self.sdp(cid, true);
        let extra = vec![format!("Allow: {ALLOW}"), "Supported: 100rel,precondition,timer".into()];
        self.request(cid, "INVITE", Some(&body), &extra, Some(branch), None);
        self.set_state(cid, if on { "held" } else { "resuming" }, None);
    }

    /// Swap: the call up goes on hold and the held one comes back
    pub fn swap(&mut self) {
        let live = |c: &Call| c.state != "ended" && !c.ussd && c.final_invite;
        let up: Vec<u32> = self.calls.values().filter(|c| live(c) && !c.held).map(|c| c.id).collect();
        let held: Vec<u32> = self.calls.values().filter(|c| live(c) && c.held).map(|c| c.id).collect();
        let Some(&back) = held.first() else { return };
        for cid in up {
            self.hold(cid, true);
        }
        self.hold(back, false);
    }

    /// The call-waiting tone in the sound of the call that's up
    fn beep(&mut self, on: bool) {
        for c in self.calls.values_mut() {
            if let Some(m) = c.media.as_mut() {
                m.set_beep(on && m.running());
            }
        }
    }

    /// The answer to our hold or resume re-INVITE
    fn on_reinvite_status(&mut self, cid: u32, m: &Msg, n: u32) {
        let status = m.status.unwrap_or(0);
        if status < 200 {
            return;
        }
        let branch = self.calls[&cid].branch.clone();
        self.calls.get_mut(&cid).unwrap().reinvite = false;
        if status < 300 {
            self.ack(cid, n);
            if !m.body.is_empty() {
                let sdp = parse_sdp(&m.body);
                self.use_answer(cid, &sdp);
            }
        } else {
            // refused: the ACK goes in the re-INVITE's transaction; the call stays as it was
            self.request(cid, "ACK", None, &[], branch, Some(n));
            log(&format!("call {cid}: hold/resume refused: {status}"));
            let c = self.calls.get_mut(&cid).unwrap();
            c.held = !c.held;
        }
        let (held, remote_held) = { let c = &self.calls[&cid]; (c.held, c.remote_held) };
        if !held && !remote_held {
            self.media_start(cid);
        } else if let Some(m) = self.calls.get_mut(&cid).unwrap().media.as_mut() {
            m.pause();
        }
        self.set_state(cid, if held { "held" } else if remote_held { "remote-held" } else { "active" }, None);
    }

    fn final_response(&mut self, cid: u32, code: u16, reason: &str) {
        self.respond_invite(cid, code, reason, None, &[]);
        self.calls.get_mut(&cid).unwrap().final_invite = true;
    }

    /// A response to the stored INVITE of a call
    fn respond_invite(&mut self, cid: u32, code: u16, reason: &str, body: Option<&[u8]>, extra: &[String]) {
        let invite = self.calls.get(&cid).and_then(|c| c.invite.as_ref().map(|m| clone_msg(m)));
        if let Some(inv) = invite {
            self.response(&inv, code, reason, Some(cid), body, extra);
        }
    }

    // ---- USSD (USSI, TS 24.390) ----
    // A code is an INVITE to the code as a dialstring; the network asks for more in INFO and
    // ends with a BYE that carries the final text. Codes and texts are never logged (a reply
    // can hold a number or a balance): only states and lengths.

    fn ussd_event(&mut self, state: &str, text: Option<&str>) {
        let mut ev = vec![("ev", js("ussd")), ("state", js(state))];
        if let Some(t) = text {
            ev.push(("text", js(t)));
        }
        self.emit(obj(ev));
    }

    pub fn ussd_start(&mut self, code: &str) {
        let code = code.trim();
        if !ussd::valid_code(code) {
            self.ussd_event("failed", Some("not a USSD code"));
            return;
        }
        if !self.registered {
            self.ussd_event("failed", Some("not registered"));
            return;
        }
        if self.ussd.is_some() {
            self.ussd_cancel(None); // one session at a time: the new code replaces it
        }
        let id = self.next_id;
        self.next_id += 1;
        let mut call = Call::new(id, false, "");
        call.ussd = true;
        call.call_id = token_hex(12);
        call.local_uri = self.my_uri();
        call.remote_uri = ussd::dialstring_uri(code, &self.id.domain);
        call.target = call.remote_uri.clone();
        call.routes = {
            let mut v = vec![self.first_route()];
            v.extend(self.routes.iter().cloned());
            v
        };
        call.branch = Some(format!("z9hG4bK{}", token_hex(8)));
        call.cseq = 1;
        let (call_id, branch) = (call.call_id.clone(), call.branch.clone());
        self.calls.insert(id, call);
        self.by_call_id.insert(call_id, id);
        self.ussd = Some(id);
        self.ussd_waiting = false;
        self.ussd_deadline = now() + 60.0;
        let (ct, body) = ussd::invite_body(code, &self.addr.to_string(), id + 1000);
        let my = self.my_uri();
        let extra = vec![
            format!("P-Preferred-Identity: <{my}>"),
            format!("Accept-Contact: *;+g.3gpp.icsi-ref=\"{ICSI_MMTEL}\""),
            "Supported: 100rel".into(),
            format!("Allow: {ALLOW}"),
            format!("Accept: application/sdp, {}, multipart/mixed", ussd::CTYPE),
            format!("Recv-Info: {}", ussd::PACKAGE),
            "Privacy: none".into(),
        ];
        self.request_ct(id, "INVITE", Some((&ct, &body)), &extra, branch, Some(1));
        log(&format!("ussd {id}: INVITE sent ({} characters)", code.len()));
        self.ussd_event("sent", None);
    }

    /// The user's answer to the network's question
    pub fn ussd_reply(&mut self, text: &str) {
        let Some(cid) = self.ussd.filter(|_| self.ussd_waiting) else {
            self.ussd_event("failed", Some("no USSD question to answer"));
            return;
        };
        if text.is_empty() || text.chars().count() > 160 {
            self.ussd_event("failed", Some("the answer must be 1 to 160 characters"));
            return;
        }
        self.ussd_waiting = false;
        self.ussd_deadline = now() + 60.0;
        let body = ussd::info_body(Some(text), None);
        let extra = vec![format!("Info-Package: {}", ussd::PACKAGE), "Content-Disposition: Info-Package".into()];
        self.request_ct(cid, "INFO", Some((ussd::CTYPE, &body)), &extra, None, None);
        log(&format!("ussd {cid}: INFO sent ({} characters)", text.chars().count()));
        self.ussd_event("sent", None);
    }

    /// End the session from our side: BYE once it is set up, CANCEL before
    pub fn ussd_cancel(&mut self, why: Option<&str>) {
        let Some(cid) = self.ussd else { return };
        if self.calls[&cid].final_invite {
            self.request(cid, "BYE", None, &[], None, None);
        } else {
            self.cancel_invite(cid);
        }
        log(&format!("ussd {cid}: ended by us{}", why.map(|w| format!(" ({w})")).unwrap_or_default()));
        match why {
            Some(w) => self.ussd_finish(cid, "failed", Some(w)),
            None => self.ussd_finish(cid, "ended", None),
        }
    }

    fn ussd_finish(&mut self, cid: u32, state: &str, text: Option<&str>) {
        if let Some(c) = self.calls.get_mut(&cid) {
            c.state = "ended".into();
        }
        if self.ussd == Some(cid) {
            self.ussd = None;
            self.ussd_waiting = false;
            self.ussd_event(state, text);
        }
    }

    /// The final USSD text or error in a message (a BYE): (state, text, error code). With an
    /// error, the network's own text wins over the standard's name for the code.
    fn ussd_outcome(m: &Msg) -> (String, Option<String>, Option<i64>) {
        match ussd::parse(m) {
            Some(d) if d.error.is_some() => {
                let e = d.error.unwrap();
                let text = d.text.filter(|t| !t.trim().is_empty()).unwrap_or_else(|| ussd::error_text(e).to_string());
                ("failed".into(), Some(text), Some(e))
            }
            Some(d) => ("done".into(), d.text, None),
            None => ("done".into(), None, None),
        }
    }

    fn ussd_status(&mut self, cid: u32, m: &Msg, method: &str, n: u32) {
        let status = m.status.unwrap_or(0);
        if self.ussd != Some(cid) && method == "INVITE" && (200..300).contains(&status) {
            // answered after we gave up: ACK, then leave
            self.dialog_from(cid, m);
            self.ack(cid, n);
            self.request(cid, "BYE", None, &[], None, None);
            return;
        }
        match method {
            "INVITE" => {
                if status == 100 {
                    return;
                }
                log(&format!("ussd {cid}: {}", m.describe()));
                if let Some(tag) = params(m.get("to").unwrap_or("")).get("tag") {
                    self.calls.get_mut(&cid).unwrap().remote_tag = Some(tag.clone());
                }
                if status < 200 {
                    self.dialog_from(cid, m);
                    if let Some(rs) = m.get("rseq").and_then(|v| v.parse::<u32>().ok()) {
                        if rs > self.calls[&cid].rseq_seen {
                            self.calls.get_mut(&cid).unwrap().rseq_seen = rs;
                            self.request(cid, "PRACK", None, &[format!("RAck: {rs} {n} INVITE")], None, None);
                        }
                    }
                } else if status < 300 {
                    self.dialog_from(cid, m);
                    self.ack(cid, n);
                    let c = self.calls.get_mut(&cid).unwrap();
                    c.final_invite = true;
                    c.state = "active".into();
                    self.ussd_deadline = now() + 60.0;
                    // the standard puts no USSD text in the 200; show one if it comes
                    if let Some(t) = ussd::parse(m).and_then(|d| d.text) {
                        self.ussd_event("notify", Some(&t));
                    }
                } else {
                    self.ack_refused(cid, m, n);
                    let why = match ussd::parse(m) {
                        Some(d) if d.error.is_some() => ussd::error_text(d.error.unwrap()).to_string(),
                        _ if status == 404 => "the network has no USSD over IMS (404)".to_string(),
                        _ => format!("{status} {}", m.reason.clone().unwrap_or_default().chars().take(40).collect::<String>()),
                    };
                    self.ussd_finish(cid, "failed", Some(&why));
                }
            }
            "INFO" if status >= 300 => {
                log(&format!("ussd {cid}: INFO refused, {}", m.describe()));
                self.request(cid, "BYE", None, &[], None, None);
                self.ussd_finish(cid, "failed", Some(&format!("the network refused the answer ({status})")));
            }
            "BYE" => {
                log(&format!("ussd {cid}: BYE {status}"));
                if status >= 200 {
                    self.calls.get_mut(&cid).unwrap().bye_at = None;
                }
            }
            _ => {}
        }
    }

    fn ussd_request(&mut self, cid: u32, m: &Msg) {
        let method = m.method().to_string();
        match method.as_str() {
            "INFO" => {
                let pkg = m.get("info-package").unwrap_or("").to_ascii_lowercase();
                let data = if pkg.starts_with(ussd::PACKAGE) { ussd::parse(m) } else { None };
                let Some(d) = data else {
                    // RFC 6086: an INFO for a package we did not ask for
                    self.response(m, 469, "Bad Info Package", None, None, &[format!("Recv-Info: {}", ussd::PACKAGE)]);
                    return;
                };
                self.response(m, 200, "OK", None, None, &[]);
                log(&format!("ussd {cid}: INFO ({}{} characters)", if d.notify { "notify, " } else { "" }, d.text.as_deref().map_or(0, |t| t.chars().count())));
                if self.ussd != Some(cid) {
                    return;
                }
                if let Some(e) = d.error {
                    self.request(cid, "BYE", None, &[], None, None);
                    let text = d.text.clone().filter(|t| !t.trim().is_empty()).unwrap_or_else(|| ussd::error_text(e).to_string());
                    log(&format!("ussd {cid}: error-code {e}"));
                    self.ussd_finish(cid, "failed", Some(&text));
                } else if d.notify {
                    self.ussd_deadline = now() + 60.0;
                    self.ussd_event("notify", d.text.as_deref());
                } else {
                    self.ussd_waiting = true;
                    self.ussd_deadline = now() + 180.0; // the user's time to answer
                    self.ussd_event("request", Some(d.text.as_deref().unwrap_or("")));
                }
            }
            "BYE" => {
                self.response(m, 200, "OK", None, None, &[]);
                let (state, text, error) = Self::ussd_outcome(m);
                let code = error.map(|e| format!("error-code {e}, ")).unwrap_or_default();
                log(&format!("ussd {cid}: BYE from the network ({state}, {code}{} characters)", text.as_deref().map_or(0, |t| t.chars().count())));
                self.ussd_finish(cid, &state, text.as_deref());
            }
            "ACK" => {}
            _ => self.response(m, 200, "OK", None, None, &[]),
        }
    }

    // ---- SMS ----

    fn smsc(&mut self) -> Option<String> {
        for line in self.at.cmd("AT+CSCA?", 3.0) {
            if let Some(rest) = line.strip_prefix("+CSCA:") {
                if let Some(v) = rest.trim().split('"').nth(1) {
                    let v = v.to_string();
                    // the modem's UCS2 form
                    if v.len() % 4 == 0 && !v.is_empty() && v.bytes().all(|b| b.is_ascii_hexdigit()) && v.starts_with("00") {
                        if let Some(bytes) = crate::util::unhex(&v) {
                            let u: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
                            return Some(String::from_utf16_lossy(&u));
                        }
                    }
                    return Some(v);
                }
            }
        }
        None
    }

    fn sms_message(&mut self, uri: &str, body: &[u8], extra: &[String]) -> String {
        let cid = token_hex(12);
        let my = self.my_uri();
        let pani = self.pani();
        let mut h = vec![
            format!("MESSAGE {uri} SIP/2.0"),
            self.via(None),
            "Max-Forwards: 70".into(),
            format!("Route: {}", self.routes_with_first()),
            format!("From: <{my}>;tag={}", token_hex(5)),
            format!("To: <{uri}>"),
            format!("Call-ID: {cid}"),
            "CSeq: 1 MESSAGE".into(),
            format!("P-Preferred-Identity: <{my}>"),
            "Accept-Contact: *;+g.3gpp.smsip".into(),
            "Request-Disposition: no-fork".into(),
            format!("Allow: {ALLOW}"),
            format!("Security-Verify: {}", self.server.clone().unwrap_or_default()),
            "Require: sec-agree".into(),
            "Proxy-Require: sec-agree".into(),
            format!("User-Agent: {USER_AGENT}"),
        ];
        h.extend(extra.iter().cloned());
        h.extend(pani);
        h.push("Content-Type: application/vnd.3gpp.sms".into());
        h.push(format!("Content-Length: {}", body.len()));
        let mut data = format!("{}\r\n\r\n", h.join("\r\n")).into_bytes();
        data.extend_from_slice(body);
        self.send(&data, None);
        cid
    }

    /// `tag`: the sender's own name for it (Android's radio), echoed in its `sending` or `error`
    /// event so the sender knows the message's id
    pub fn sms_send(&mut self, to: &str, text: &str, class: Option<u8>, tag: &str) {
        let tagged = |mut v: Vec<(&'static str, J)>| {
            if !tag.is_empty() {
                v.push(("tag", js(tag)));
            }
            obj(v)
        };
        if !self.registered || text.is_empty() {
            let why = if !self.registered { "not registered" } else { "empty message" };
            self.emit(tagged(vec![("ev", js("error")), ("text", js(why))]));
            return;
        }
        let Some(smsc) = self.smsc() else {
            self.emit(tagged(vec![("ev", js("error")), ("text", js("no service centre on the SIM"))]));
            return;
        };
        let n = sms::sms_number(to);
        let mid = self.inbox.add(&n, "out", text, "sending");
        let (base_dcs, parts) = sms::sms_parts(text);
        // a message class (TP-DCS bit 4 set + the 2 class bits): 0 flash, 1 ME, 2 SIM, 3 TE
        let dcs = match class {
            Some(c) if c <= 3 => base_dcs | 0x10 | c,
            _ => base_dcs,
        };
        let uri = if smsc.starts_with('+') { format!("tel:{smsc}") } else { format!("tel:+{smsc}") };
        let multi = parts.len() > 1;
        for (ud, udl) in &parts {
            self.sms_mr = self.sms_mr.wrapping_add(1);
            let mr = self.sms_mr;
            self.sms_out.insert(mr, mid);
            let tpdu = sms::sms_submit(&n, mr, dcs, ud, *udl, multi);
            let body = sms::rp_data_up(mr, &smsc, &tpdu);
            let call_id = self.sms_message(&uri, &body, &[]);
            self.sms_calls.insert(call_id, mr);
        }
        log(&format!("SMS: sending, {} part{}", parts.len(), if parts.len() == 1 { "" } else { "s" }));
        self.emit(tagged(vec![("ev", js("sms-state")), ("id", J::Num(mid as f64)), ("state", js("sending"))]));
    }

    fn sms_finish(&mut self, mr: u8, ok: bool, why: &str) {
        let Some(mid) = self.sms_out.remove(&mr) else { return };
        let state = if ok { "sent" } else { "failed" };
        self.inbox.set_state(mid, state);
        log(&format!("SMS: {state}{}", if why.is_empty() { String::new() } else { format!(" ({why})") }));
        self.emit(obj(vec![("ev", js("sms-state")), ("id", J::Num(mid as f64)), ("state", js(state))]));
    }

    // ---- emergency calls ----

    /// Emergency instance: why it should stop now (no call got going, or the callback window
    /// after the call is over), else None
    fn sos_done(&self, now_t: f64) -> Option<&'static str> {
        if self.calls.values().any(|c| c.state != "ended") {
            return None;
        }
        match self.sos_ended_at {
            Some(t) if now_t - t >= CALLBACK_S => Some("the callback window is over"),
            None if now_t - self.sos_started >= SOS_START_S => Some("no call got going"),
            _ => None,
        }
    }

    /// Main instance: run the emergency instance for this number; its events come back here
    fn start_sos(&mut self, number: &str) {
        if let Some(c) = self.sos_child.as_mut() {
            if c.proc.try_wait().ok().flatten().is_none() {
                self.emit(obj(vec![("ev", js("error")), ("text", js("an emergency call is already being placed"))]));
                return;
            }
        }
        let exe = std::env::current_exe().unwrap_or_else(|_| "/usr/local/sbin/titan-ims".into());
        match std::process::Command::new(exe).args(["--emergency", number]).spawn() {
            Ok(proc) => {
                log("emergency: the emergency instance is starting");
                self.sos_child = Some(SosChild { proc, sock: None, buf: vec![], number: number.to_string(), connected: false });
                self.emit(obj(vec![("ev", js("emergency")), ("state", js("connecting"))]));
            }
            Err(e) => {
                log(&format!("emergency: could not start the emergency instance: {e}"));
                self.sos_here = true;
                self.dial(number);
            }
        }
    }

    /// Main instance: connect to the emergency instance, and when it ends without a call, fall
    /// back to an emergency call over the normal registration
    fn sos_poll(&mut self) {
        let Some(c) = self.sos_child.as_mut() else { return };
        if c.sock.is_none() {
            if let Ok(s) = UnixStream::connect(CTL_SOS) {
                s.set_nonblocking(true).ok();
                c.sock = Some(s);
            }
        }
        let Ok(Some(status)) = c.proc.try_wait() else { return };
        let (number, connected) = (c.number.clone(), c.connected);
        self.sos_read();
        self.sos_child = None;
        log(&format!("emergency: the emergency instance ended ({status})"));
        if !connected {
            if self.registered {
                log("emergency: trying over the normal registration");
                self.sos_here = true;
                self.dial(&number);
            } else {
                self.emit(obj(vec![("ev", js("error")), ("text", js("emergency call over IMS failed")), ("fallback", js("modem"))]));
            }
        }
    }

    /// Main instance: the emergency instance's events, passed on with its call ids moved up
    fn sos_read(&mut self) {
        let mut lines = vec![];
        if let Some(c) = self.sos_child.as_mut() {
            if let Some(s) = c.sock.as_mut() {
                let mut b = [0u8; 8192];
                loop {
                    match s.read(&mut b) {
                        Ok(0) => {
                            c.sock = None;
                            break;
                        }
                        Ok(n) => c.buf.extend_from_slice(&b[..n]),
                        Err(_) => break,
                    }
                }
            }
            while let Some(i) = c.buf.iter().position(|&x| x == b'\n') {
                lines.push(String::from_utf8_lossy(&c.buf[..i]).into_owned());
                c.buf.drain(..=i);
            }
        }
        for l in lines {
            let Some(mut d) = crate::util::parse_json(&l) else { continue };
            let ev = str_field(&d, "ev");
            if ev == "registered" || ev == "status" {
                continue; // the dialer's view of registration is this instance's
            }
            if ev == "call" {
                let st = str_field(&d, "state");
                if matches!(st.as_str(), "ringing" | "active") {
                    if let Some(c) = self.sos_child.as_mut() {
                        c.connected = true;
                    }
                }
                if let J::Obj(m) = &mut d {
                    for (k, v) in m.iter_mut() {
                        if k == "id" {
                            if let J::Num(n) = v {
                                *n += SOS_ID_BASE as f64;
                            }
                        }
                    }
                }
            }
            self.emit(d);
        }
    }

    /// Main instance: a command for the emergency call goes to the emergency instance
    fn sos_forward(&mut self, d: &J) -> bool {
        let Some(c) = self.sos_child.as_mut() else { return false };
        let Some(s) = c.sock.as_mut() else { return false };
        let cmd = str_field(d, "cmd");
        let id = d.get("id").and_then(J::int);
        let line = match (cmd.as_str(), id) {
            ("answer" | "hangup" | "hold", Some(i)) if i >= SOS_ID_BASE as i64 => {
                let mut d2 = d.clone();
                if let J::Obj(m) = &mut d2 {
                    for (k, v) in m.iter_mut() {
                        if k == "id" {
                            *v = J::Num((i - SOS_ID_BASE as i64) as f64);
                        }
                    }
                }
                dumps(&d2)
            }
            ("dtmf" | "mute" | "route" | "volume", _) if c.connected => dumps(d),
            _ => return false,
        };
        let _ = s.write_all(format!("{line}\n").as_bytes());
        true
    }

    // ---- MMS (src/mms.rs) ----

    /// Our own numbers, to leave out of a group's participants
    fn own_numbers(&self) -> Vec<String> {
        [&self.tel, &self.sip]
            .iter()
            .filter_map(|u| u.as_ref())
            .map(|u| u.trim_start_matches("tel:").trim_start_matches("sip:").split(['@', ';']).next().unwrap_or("").to_string())
            .collect()
    }

    /// A WAP push: an MMS notification starts a download in a thread
    fn on_wap_push(&mut self, sender: &str, data: &[u8]) {
        let Some(p) = mms::wsp_push(data).and_then(|b| mms::parse(&b)) else {
            log("SMS: a WAP push that isn't an MMS notification");
            return;
        };
        mms::log_pdu("notification", &p);
        if p.msg_type != mms::NOTIFICATION_IND {
            return; // delivery and read reports: nothing to show
        }
        let Some(url) = p.content_location.clone() else { return };
        let peer = p.from.clone().map(|f| sms::sms_number(&f)).unwrap_or_else(|| sender.to_string());
        let tid = p.transaction_id.clone().unwrap_or_default();
        let mccmnc = self.id.mccmnc.clone();
        let own = self.own_numbers();
        let tx = self.mms_tx.clone();
        stay_awake(150);
        std::thread::spawn(move || {
            let done = mms_download(&url, &tid, &mccmnc, &own, &peer, None);
            let _ = tx.send(done);
        });
    }

    /// Each call's sound statistics, for the call screen: codec, packets, loss, jitter, buffer
    fn media_events(&mut self) {
        let snaps: Vec<(u32, crate::media::Snapshot)> = self
            .calls
            .values()
            .filter(|c| c.state != "ended" && !c.ussd)
            .filter_map(|c| c.media.as_ref().filter(|m| m.running()).and_then(|m| m.snapshot()).map(|s| (c.id, s)))
            .collect();
        for (id, s) in snaps {
            self.emit(obj(vec![
                ("ev", js("media")),
                ("id", J::Num(id as f64)),
                ("codec", js(&s.codec)),
                ("sent", J::Num(s.sent as f64)),
                ("received", J::Num(s.received as f64)),
                ("expected", J::Num(s.expected as f64)),
                ("jitter_ms", J::Num((s.jitter_ms * 10.0).round() / 10.0)),
                ("buffered", J::Num(s.buffered as f64)),
                ("concealed", J::Num(s.concealed as f64)),
                ("silent", J::Num(s.silent as f64)),
                ("dropped", J::Num(s.dropped as f64)),
                ("bad", J::Num(s.bad as f64)),
                ("echo_canceller", J::Bool(s.echo_canceller)),
            ]));
        }
    }

    /// Try the failed downloads again (every mms::RETRY_S, and on `{"cmd": "mms-retry"}`)
    fn mms_retry(&mut self) {
        self.next_mms_retry = now() + mms::RETRY_S;
        for p in mms::load_pending() {
            if p.tries >= mms::MAX_TRIES || !self.mms_inflight.insert(p.mid) {
                continue;
            }
            log(&format!("MMS: retrying a download (try {})", p.tries + 1));
            let (mccmnc, own, tx) = (self.id.mccmnc.clone(), self.own_numbers(), self.mms_tx.clone());
            stay_awake(150);
            std::thread::spawn(move || {
                let _ = tx.send(mms_download(&p.url, &p.tid, &mccmnc, &own, &p.peer, Some(p.mid)));
            });
        }
    }

    /// Send an MMS (text and files) to one or more numbers, in a thread
    pub fn mms_send(&mut self, to: Vec<String>, text: &str, files: Vec<String>) {
        let to: Vec<String> = to.iter().map(|t| sms::sms_number(t)).filter(|t| !t.is_empty()).collect();
        if to.is_empty() || (text.is_empty() && files.is_empty()) {
            self.emit(obj(vec![("ev", js("error")), ("text", js("an MMS needs a number and something to send"))]));
            return;
        }
        let peer = { let mut p = to.clone(); p.sort(); p.join(",") };
        let shown = mms::body_text(text, &files.iter().map(|f| (std::path::PathBuf::from(f), mime_of(f).to_string())).collect::<Vec<_>>());
        let mid = self.inbox.add(&peer, "out", &shown, "sending");
        self.emit(obj(vec![("ev", js("sms-state")), ("id", J::Num(mid as f64)), ("state", js("sending"))]));
        let mccmnc = self.id.mccmnc.clone();
        let text = text.to_string();
        let tx = self.mms_tx.clone();
        stay_awake(150);
        std::thread::spawn(move || {
            let (ok, why) = match mms_upload(&to, &text, &files, &mccmnc) {
                Ok(()) => (true, String::new()),
                Err(e) => (false, e),
            };
            let _ = tx.send(MmsDone::Sent { mid, ok, why });
        });
    }

    /// The MMS threads' outcomes, from the main loop
    fn mms_poll(&mut self) {
        while let Ok(d) = self.mms_rx.try_recv() {
            match d {
                MmsDone::Received { peer, body, mid, sender } => {
                    let mid = match mid {
                        Some(m) => {
                            self.mms_inflight.remove(&m);
                            let mut v = mms::load_pending();
                            v.retain(|p| p.mid != m);
                            mms::save_pending(&v);
                            self.inbox.set_body(m, &body, "new");
                            if let Some(s) = &sender {
                                self.inbox.set_sender(m, s);
                            }
                            m
                        }
                        None => match &sender {
                            Some(s) => self.inbox.add_from(&peer, &body, "new", s),
                            None => self.inbox.add(&peer, "in", &body, "new"),
                        },
                    };
                    log("MMS: received");
                    self.emit(obj(vec![("ev", js("sms")), ("id", J::Num(mid as f64))]));
                }
                MmsDone::Failed { peer, why, mid, url, tid } => {
                    log(&format!("MMS: {why}"));
                    // remembered for a retry over its placeholder
                    let mut v = mms::load_pending();
                    match mid {
                        Some(m) => {
                            self.mms_inflight.remove(&m);
                            if let Some(p) = v.iter_mut().find(|p| p.mid == m) {
                                p.tries += 1;
                                if p.tries >= mms::MAX_TRIES {
                                    log("MMS: download given up");
                                }
                            }
                        }
                        None => {
                            let m = self.inbox.add(&peer, "in", "[MMS - not downloaded]", "new");
                            v.push(mms::Pending { mid: m, tries: 1, peer, tid, url });
                            self.emit(obj(vec![("ev", js("sms")), ("id", J::Num(m as f64))]));
                        }
                    }
                    v.retain(|p| p.tries < mms::MAX_TRIES);
                    mms::save_pending(&v);
                }
                MmsDone::Sent { mid, ok, why } => {
                    let state = if ok { "sent" } else { "failed" };
                    self.inbox.set_state(mid, state);
                    log(&format!("MMS: {state}{}", if why.is_empty() { String::new() } else { format!(" ({why})") }));
                    self.emit(obj(vec![("ev", js("sms-state")), ("id", J::Num(mid as f64)), ("state", js(state))]));
                }
            }
        }
    }

    fn on_message(&mut self, m: &Msg, conn: RawFd) {
        if !m.get("content-type").unwrap_or("").contains("vnd.3gpp.sms") {
            self.response(m, 415, "Unsupported Media Type", None, None, &[]);
            let _ = conn;
            return;
        }
        let rp = sms::parse_rp(&m.body);
        self.response(m, 200, "OK", None, None, &[]);
        let Some(rp) = rp else { return };
        match rp.typ {
            3 => self.sms_finish(rp.mr, true, ""), // RP-ACK (down)
            5 => self.sms_finish(rp.mr, false, &format!("cause {:?}", rp.cause)), // RP-ERROR (down)
            1 => {
                // RP-DATA (down): an incoming SMS
                if let Some(tp) = rp.tpdu {
                    match sms::parse_deliver(&tp) {
                        Some(d) if d.pid == 0x40 => log("SMS: a type 0 one (acknowledged, not kept)"),
                        Some(d) if d.mwi.is_some() && (d.binary || !d.mwi.unwrap().store || d.text.trim().is_empty()) => {
                            // voicemail (or fax/email) waiting with nothing to read: the
                            // indication only, not a text
                            let m = d.mwi.unwrap();
                            if m.kind == 0 {
                                self.on_voicemail_sms(m);
                            } else {
                                log(&format!("SMS: message waiting indication, type {} ({})", m.kind, m.how));
                            }
                        }
                        Some(d) if d.binary => {
                            // a WAP push (an MMS notification), maybe in parts: kept as hex
                            // in the parts table until whole
                            let data = match d.part {
                                Some(part) => self.inbox.add_part(&d.sender, part, &crate::util::hex(&d.data)).and_then(|h| crate::util::unhex(&h)),
                                None => Some(d.data.clone()),
                            };
                            if let Some(data) = data {
                                self.on_wap_push(&d.sender, &data);
                            }
                        }
                        Some(d) if d.part.is_none() && d.text.trim().is_empty() => {
                            // nothing to read: not filed as a blank text
                            log(&format!("SMS: an empty one ({}), not kept", d.shape));
                        }
                        Some(d) => {
                            if let Some(m) = d.mwi.filter(|m| m.kind == 0) {
                                self.on_voicemail_sms(m); // and its text is kept below
                            }
                            let text = match d.part {
                                Some(part) => self.inbox.add_part(&d.sender, part, &d.text),
                                None => Some(d.text.clone()),
                            };
                            if let Some(text) = text {
                                let mid = self.inbox.add(&d.sender, "in", &text, "new");
                                log("SMS: received");
                                // with its sender and text: Android's radio (titan-waydroid ril.rs)
                                // passes texts on without reading the database
                                self.emit(obj(vec![("ev", js("sms")), ("id", J::Num(mid as f64)), ("from", js(&d.sender)), ("text", js(&text))]));
                            }
                        }
                        None if tp.first().map(|b| b & 3) == Some(2) => log("SMS: a status report"),
                        None => log("SMS: could not read one"),
                    }
                }
                // acknowledge back to where it came from
                if let Some(u) = m.get("from").and_then(first_angle) {
                    let body = sms::rp_ack_up(rp.mr);
                    let extra = vec![format!("In-Reply-To: {}", m.get("call-id").unwrap_or(""))];
                    self.sms_message(&u, &body, &extra);
                }
            }
            _ => {}
        }
    }

    // ---- responses and requests ----

    fn response(&mut self, req: &Msg, code: u16, reason: &str, cid: Option<u32>, body: Option<&[u8]>, extra: &[String]) {
        let mut h = vec![format!("SIP/2.0 {code} {reason}")];
        h.extend(req.all("via").iter().map(|v| format!("Via: {v}")));
        h.extend(req.all("record-route").iter().map(|v| format!("Record-Route: {v}")));
        let mut to = req.get("to").unwrap_or("").to_string();
        if let Some(cid) = cid {
            if !to.contains(";tag=") && code > 100 {
                to += &format!(";tag={}", self.calls[&cid].local_tag);
            }
        }
        h.push(format!("From: {}", req.get("from").unwrap_or("")));
        h.push(format!("To: {to}"));
        h.push(format!("Call-ID: {}", req.get("call-id").unwrap_or("")));
        h.push(format!("CSeq: {}", req.get("cseq").unwrap_or("")));
        if cid.is_some() && (100..300).contains(&code) {
            h.push(format!("Contact: {}", self.contact(None, false)));
        }
        h.extend(extra.iter().cloned());
        if body.is_some() {
            h.push("Content-Type: application/sdp".into());
        }
        h.push(format!("Content-Length: {}", body.map_or(0, |b| b.len())));
        let mut data = format!("{}\r\n\r\n", h.join("\r\n")).into_bytes();
        if let Some(b) = body {
            data.extend_from_slice(b);
        }
        self.send(&data, None);
    }

    fn on_status(&mut self, m: &Msg) {
        let cseq: Vec<&str> = m.get("cseq").unwrap_or("0 X").split_whitespace().collect();
        let method = cseq.get(1).copied().unwrap_or("X");
        let n: u32 = cseq.first().and_then(|x| x.parse().ok()).unwrap_or(0);
        let status = m.status.unwrap_or(0);
        match method {
            "REGISTER" => {
                log(&m.describe());
                if status == 200 {
                    self.registered_ok(m);
                } else if status == 401 {
                    self.restart = Some("the network wants new keys".into());
                } else if status >= 300 {
                    self.restart = Some("refresh refused".into());
                }
            }
            "SUBSCRIBE" => {
                let mwi = m.get("call-id") == Some(self.mwi_call_id.as_str());
                log(&format!("SUBSCRIBE{}: {status}", if mwi { " (voicemail)" } else { "" }));
                if mwi && (200..300).contains(&status) {
                    let exp: f64 = m.get("expires").and_then(|e| e.trim().parse().ok()).unwrap_or(3600.0);
                    self.next_mwi = now() + (exp * 0.8).max(60.0);
                } else if mwi && status >= 300 && status != 401 {
                    self.next_mwi = now() + 6.0 * 3600.0; // not offered here: ask again much later
                }
            }
            "MESSAGE" => {
                let call_id = m.get("call-id").unwrap_or("").to_string();
                let mr = self.sms_calls.remove(&call_id);
                if status < 200 {
                    if let Some(mr) = mr {
                        self.sms_calls.insert(call_id, mr);
                    }
                    return;
                }
                log(&format!("SMS: {}", m.describe()));
                if status >= 300 {
                    if let Some(mr) = mr {
                        self.sms_finish(mr, false, &status.to_string());
                    }
                }
            }
            _ => {
                let Some(&cid) = m.get("call-id").and_then(|c| self.by_call_id.get(c)) else { return };
                if self.calls[&cid].ussd {
                    self.ussd_status(cid, m, method, n);
                    return;
                }
                match method {
                    "INVITE" => self.on_invite_status(cid, m, n),
                    "PRACK" if status == 200 => {
                        let (req, sent) = { let c = &self.calls[&cid]; (c.qos_required, c.update_sent) };
                        if req && !sent {
                            self.send_qos_update(cid);
                        }
                    }
                    "UPDATE" => {
                        log(&format!("call {cid}: UPDATE {status}"));
                        if status == 200 && !m.body.is_empty() {
                            let sdp = parse_sdp(&m.body);
                            self.use_answer(cid, &sdp);
                        }
                    }
                    "BYE" if status >= 200 => {
                        log(&format!("call {cid}: BYE {}", m.describe()));
                        self.calls.get_mut(&cid).unwrap().bye_at = None;
                    }
                    "REFER" => {
                        log(&format!("call {cid}: REFER {status}"));
                        if status >= 200 {
                            // accepted or not, on to the next call to move in
                            self.conf_next(cid);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    fn send_qos_update(&mut self, cid: u32) {
        {
            let c = self.calls.get_mut(&cid).unwrap();
            c.update_sent = true;
            c.qos_local = true;
        }
        let body = self.sdp(cid, true);
        self.request(cid, "UPDATE", Some(&body), &[], None, None);
    }

    fn on_invite_status(&mut self, cid: u32, m: &Msg, n: u32) {
        log(&format!("call {cid}: {}", m.describe()));
        if self.calls[&cid].reinvite {
            self.on_reinvite_status(cid, m, n);
            return;
        }
        let status = m.status.unwrap_or(0);
        if let Some(tag) = params(m.get("to").unwrap_or("")).get("tag") {
            self.calls.get_mut(&cid).unwrap().remote_tag = Some(tag.clone());
        }
        if (101..200).contains(&status) {
            self.dialog_from(cid, m);
            if !m.body.is_empty() {
                let sdp = parse_sdp(&m.body);
                if self.use_answer(cid, &sdp) {
                    self.calls.get_mut(&cid).unwrap().qos_required = sdp.qos;
                    self.media_start(cid); // early media and the bearer's gate
                }
            }
            if let Some(rs) = m.get("rseq").and_then(|v| v.parse::<u32>().ok()) {
                if rs > self.calls[&cid].rseq_seen {
                    self.calls.get_mut(&cid).unwrap().rseq_seen = rs;
                    self.request(cid, "PRACK", None, &[format!("RAck: {rs} {n} INVITE")], None, None);
                }
            }
            if status == 180 && self.calls[&cid].state != "ringing" {
                self.set_state(cid, "ringing", None);
            }
            return;
        }
        if status == 100 {
            return;
        }
        if status < 300 {
            let headers: std::collections::BTreeSet<&str> = m.h.iter().map(|(k, _)| k.as_str()).collect();
            log(&format!("call {cid}: answered, headers: {}", headers.into_iter().collect::<Vec<_>>().join(",").chars().take(230).collect::<String>()));
            self.dialog_from(cid, m);
            if !m.body.is_empty() {
                let sdp = parse_sdp(&m.body);
                log(&format!("call {cid}: answer offers {}, preconditions {}", sdp.codecs.iter().map(|c| c.1.as_str()).collect::<Vec<_>>().join(",").chars().take(40).collect::<String>(), sdp.qos));
                self.use_answer(cid, &sdp);
            }
            self.ack(cid, n);
            self.calls.get_mut(&cid).unwrap().final_invite = true;
            self.session_timer(cid, m);
            self.media_start(cid);
            if self.calls[&cid].state != "ended" {
                self.set_state(cid, "active", None);
            }
            if self.calls[&cid].conference {
                let focus = m.get("contact").is_some_and(|c| c.contains("isfocus"));
                log(&format!("call {cid}: conference up{}", if focus { " (isfocus)" } else { "" }));
                self.conf_next(cid);
            }
            return;
        }
        self.ack_refused(cid, m, n);
        self.end(cid, Some(&format!("{status} {}", m.reason.clone().unwrap_or_default().chars().take(40).collect::<String>())));
    }

    /// A refused INVITE: the ACK belongs to the INVITE's transaction
    fn ack_refused(&mut self, cid: u32, m: &Msg, n: u32) {
        let call = &self.calls[&cid];
        let h = vec![
            format!("ACK {} SIP/2.0", call.remote_uri),
            self.via(call.branch.as_deref()),
            "Max-Forwards: 70".into(),
            format!("Route: {}", self.routes_with_first()),
            format!("From: <{}>;tag={}", call.local_uri, call.local_tag),
            format!("To: {}", m.get("to").unwrap_or("")),
            format!("Call-ID: {}", call.call_id),
            format!("CSeq: {n} ACK"),
            "Content-Length: 0".into(),
        ];
        let data = format!("{}\r\n\r\n", h.join("\r\n")).into_bytes();
        self.send(&data, None);
    }

    fn dialog_from(&mut self, cid: u32, m: &Msg) {
        let mut rr: Vec<String> = vec![];
        for r in m.all("record-route") {
            rr.extend(r.split(',').map(|x| x.trim().to_string()));
        }
        let call = self.calls.get_mut(&cid).unwrap();
        if !rr.is_empty() {
            rr.reverse();
            call.routes = rr;
        }
        if let Some(c) = m.get("contact").and_then(first_angle) {
            call.target = c;
        }
    }

    fn ack(&mut self, cid: u32, n: u32) {
        self.request(cid, "ACK", None, &[], None, Some(n));
    }

    fn session_timer(&mut self, cid: u32, m: &Msg) {
        if let Some(se) = m.get("session-expires") {
            let secs: u64 = se.split(|c: char| !c.is_ascii_digit()).find(|s| !s.is_empty()).and_then(|s| s.parse().ok()).unwrap_or(0);
            let call = self.calls.get_mut(&cid).unwrap();
            call.session_expires = secs;
            if (se.contains("refresher=uac") && !call.incoming) || (se.contains("refresher=uas") && call.incoming) {
                call.refresh_at = Some(now() + secs as f64 * 0.5);
            }
        }
    }

    fn on_request(&mut self, m: &Msg, conn: RawFd) {
        let method = m.method().to_string();
        let cid = m.get("call-id").and_then(|c| self.by_call_id.get(c)).copied();
        if let Some(cid) = cid.filter(|c| self.calls[c].ussd) {
            self.ussd_request(cid, m);
            return;
        }
        match method.as_str() {
            "INVITE" if cid.is_none() => self.on_incoming(m, conn),
            "INVITE" => {
                let cid = cid.unwrap();
                let mut change = None;
                if !m.body.is_empty() {
                    let sdp = parse_sdp(&m.body);
                    self.use_answer(cid, &sdp);
                    // their hold: they send only (music) or nothing
                    let theirs = matches!(sdp.direction.as_str(), "sendonly" | "inactive");
                    let c = self.calls.get_mut(&cid).unwrap();
                    if c.final_invite && theirs != c.remote_held {
                        c.remote_held = theirs;
                        change = Some(theirs);
                    }
                }
                let body = self.sdp(cid, true);
                self.response(m, 200, "OK", Some(cid), Some(&body), &[format!("Allow: {ALLOW}")]);
                if let Some(theirs) = change {
                    let held = self.calls[&cid].held;
                    if theirs || held {
                        if let Some(me) = self.calls.get_mut(&cid).unwrap().media.as_mut() {
                            me.pause();
                        }
                    } else {
                        self.media_start(cid);
                    }
                    if !held {
                        self.set_state(cid, if theirs { "remote-held" } else { "active" }, None);
                    }
                }
            }
            "ACK" => {
                if let Some(cid) = cid {
                    let c = &self.calls[&cid];
                    if c.state != "active" && c.state != "ended" && c.answered {
                        self.set_state(cid, "active", None);
                    }
                }
            }
            "PRACK" => {
                self.response(m, 200, "OK", cid, None, &[]);
                if let Some(cid) = cid {
                    let (incoming, req, ringing) = { let c = &self.calls[&cid]; (c.incoming, c.qos_required, c.ringing) };
                    self.calls.get_mut(&cid).unwrap().prack_wait = false;
                    if incoming && !req && !ringing {
                        self.ring(cid, conn);
                    }
                }
            }
            "UPDATE" => {
                if let (Some(cid), false) = (cid, m.body.is_empty()) {
                    let sdp = parse_sdp(&m.body);
                    self.use_answer(cid, &sdp);
                    self.calls.get_mut(&cid).unwrap().qos_local = true;
                    let body = self.sdp(cid, true);
                    self.response(m, 200, "OK", Some(cid), Some(&body), &[]);
                    let (incoming, ringing) = { let c = &self.calls[&cid]; (c.incoming, c.ringing) };
                    if incoming && !ringing && matches!(sdp.curr_remote.as_deref(), Some("sendrecv") | Some("send") | Some("recv") | None) {
                        self.ring(cid, conn);
                    }
                } else {
                    self.response(m, 200, "OK", cid, None, &[]);
                }
            }
            "BYE" => {
                self.response(m, 200, "OK", cid, None, &[]);
                if let Some(cid) = cid {
                    self.end(cid, Some("the other side hung up"));
                }
            }
            "CANCEL" => {
                self.response(m, 200, "OK", cid, None, &[]);
                if let Some(cid) = cid {
                    if !self.calls[&cid].final_invite {
                        self.final_response(cid, 487, "Request Terminated");
                        self.end(cid, Some("missed"));
                    }
                }
            }
            "NOTIFY" if m.get("event").is_some_and(|e| e.trim().starts_with("refer")) => {
                // a REFER's progress (RFC 3515): the referred INVITE's status line as a sipfrag
                self.response(m, 200, "OK", cid, None, &[]);
                let frag = String::from_utf8_lossy(&m.body).lines().next().unwrap_or("").chars().take(40).collect::<String>();
                log(&format!("call {}: transfer progress: {frag}", cid.map(|c| c.to_string()).unwrap_or("?".into())));
            }
            "NOTIFY" if m.get("event").is_some_and(|e| e.trim().starts_with("message-summary")) => {
                self.response(m, 200, "OK", None, None, &[]);
                let text = String::from_utf8_lossy(&m.body).into_owned();
                self.on_message_summary(&text);
            }
            "NOTIFY" => {
                self.response(m, 200, "OK", None, None, &[]);
                let text = String::from_utf8_lossy(&m.body);
                let mut uris: Vec<String> = vec![];
                for cap in text.split("<uri>").skip(1) {
                    if let Some(u) = cap.split("</uri>").next() {
                        uris.push(u.to_string());
                    }
                }
                if !uris.is_empty() && !self.notified {
                    self.notified = true;
                    let shapes: std::collections::BTreeSet<String> = uris.iter().map(|u| shape(u)).collect();
                    log(&format!("reg event: {}", shapes.into_iter().collect::<Vec<_>>().join(", ")));
                    for u in &uris {
                        if self.tel.is_none() && u.starts_with("tel:+") {
                            self.tel = Some(u.clone());
                        } else if u.starts_with("sip:+") {
                            self.sip = Some(u.clone());
                        }
                    }
                }
                if reg_ended(&text, self.addr, self.port_s) {
                    log("the network ended the registration");
                    self.restart = Some("network deregistration".into());
                }
            }
            "OPTIONS" => self.response(m, 200, "OK", None, None, &[format!("Allow: {ALLOW}")]),
            "MESSAGE" => self.on_message(m, conn),
            _ => {
                let (code, reason) = if cid.is_none() { (405, "Method Not Allowed") } else { (200, "OK") };
                self.response(m, code, reason, cid, None, &[]);
            }
        }
    }

    fn on_incoming(&mut self, m: &Msg, conn: RawFd) {
        // a call being set up, or two already: busy; one call up: call waiting
        let live: Vec<&Call> = self.calls.values().filter(|c| c.state != "ended" && !c.ussd).collect();
        if live.iter().any(|c| !c.final_invite) || live.len() >= 2 {
            self.response(m, 486, "Busy Here", None, None, &[]);
            return;
        }
        let waiting = !live.is_empty();
        let mut number = String::new();
        for h in m.all("p-asserted-identity").iter().chain(m.all("from").iter()) {
            if let Some(start) = h.find("tel:").or_else(|| h.find("sip:")) {
                let rest = &h[start + 4..];
                let n: String = rest.chars().take_while(|c| c.is_ascii_digit() || "+*#".contains(*c)).collect();
                if !n.is_empty() {
                    number = n;
                    break;
                }
            }
        }
        let id = self.next_id;
        self.next_id += 1;
        let mut call = Call::new(id, true, &number);
        call.waiting = waiting;
        let (verstat, attest, signed) = crate::sip::verification(m);
        log(&format!(
            "call {id}: caller verification: verstat {}, attestation {}, Identity header {}",
            verstat.as_deref().unwrap_or("absent"),
            attest.as_deref().unwrap_or("absent"),
            if signed { "present" } else { "absent" }
        ));
        call.verstat = verstat;
        call.attest = attest;
        // what the network sends with a call, to learn where (if anywhere) it says more: header
        // names, and the identity headers with every digit masked
        let names: std::collections::BTreeSet<&str> = m.h.iter().map(|(k, _)| k.as_str()).collect();
        log(&format!("call {id}: INVITE headers: {}", names.into_iter().collect::<Vec<_>>().join(",")));
        for k in ["p-asserted-identity", "from", "p-called-party-id", "x-caller-info", "call-info"] {
            for v in m.all(k) {
                // digits masked, and a display name ("…") only by its length: neither reaches the log
                let mut masked = String::new();
                let mut quoted = None::<usize>;
                for c in v.chars() {
                    match (c, quoted) {
                        ('"', None) => quoted = Some(0),
                        ('"', Some(n)) => {
                            masked += &format!("\"<name, {n} chars>\"");
                            quoted = None;
                        }
                        (_, Some(n)) => quoted = Some(n + 1),
                        (c, None) => masked.push(if c.is_ascii_digit() { '#' } else { c }),
                    }
                }
                let masked: String = masked.chars().take(160).collect();
                log(&format!("call {id}: {k}: {masked}"));
            }
        }
        call.call_id = m.get("call-id").unwrap_or("").to_string();
        call.invite = Some(clone_msg(m));
        // the dialog's local URI is the one they called (RFC 3261 12.1.1), not our own choice
        call.local_uri = m.get("to").and_then(first_angle).unwrap_or_else(|| self.my_uri());
        call.remote_uri = m.get("from").and_then(first_angle).unwrap_or_default();
        call.remote_tag = params(m.get("from").unwrap_or("")).get("tag").cloned();
        call.target = m.get("contact").and_then(first_angle).unwrap_or_default();
        for r in m.all("record-route") {
            call.routes.extend(r.split(',').map(|x| x.trim().to_string()));
        }
        call.media = Some(self.new_media());
        let call_id = call.call_id.clone();
        self.calls.insert(id, call);
        let sdp = if m.body.is_empty() { None } else { Some(parse_sdp(&m.body)) };
        if sdp.as_ref().map(|s| self.use_answer_new(id, s)).unwrap_or(false) {
            // ok
        } else {
            self.response(m, 488, "Not Acceptable Here", None, None, &[]);
            if let Some(c) = self.calls.get_mut(&id) {
                if let Some(me) = c.media.as_mut() {
                    me.stop();
                }
            }
            self.calls.remove(&id);
            return;
        }
        self.by_call_id.insert(call_id, id);
        self.response(m, 100, "Trying", None, None, &[]);
        let sup = [m.all("supported"), m.all("require")].concat().join(",");
        let qos = sdp.as_ref().map(|s| s.qos).unwrap_or(false) && sup.contains("precondition");
        self.calls.get_mut(&id).unwrap().qos_required = qos;
        if qos {
            self.calls.get_mut(&id).unwrap().prack_wait = true;
            let body = self.sdp(id, true);
            self.response(m, 183, "Session Progress", Some(id), Some(&body), &["Require: 100rel,precondition".into(), "RSeq: 1".into(), format!("Allow: {ALLOW}")]);
            log(&format!("call {id}: incoming, 183 sent"));
        } else {
            self.ring(id, conn);
        }
    }

    // use_answer for a call just inserted (borrow is fine; same body as use_answer)
    fn use_answer_new(&mut self, cid: u32, sdp: &Sdp) -> bool {
        self.use_answer(cid, sdp)
    }

    fn ring(&mut self, cid: u32, _conn: RawFd) {
        self.calls.get_mut(&cid).unwrap().ringing = true;
        self.respond_invite(cid, 180, "Ringing", None, &[format!("Allow: {ALLOW}")]);
        let waiting = self.calls[&cid].waiting;
        if waiting {
            self.beep(true);
        }
        self.set_state(cid, if waiting { "waiting" } else { "incoming" }, None);
    }

    // ---- the control socket ----

    fn emit(&mut self, ev: J) {
        let data = format!("{}\n", dumps(&ev)).into_bytes();
        let fds: Vec<RawFd> = self.ctl_clients.keys().copied().collect();
        for fd in fds {
            let failed = self.ctl_clients.get_mut(&fd).map(|(c, _)| c.write_all(&data).is_err()).unwrap_or(false);
            if failed {
                self.ctl_clients.remove(&fd);
            }
        }
    }

    fn ctl_open(&mut self) {
        let path = if self.emergency { CTL_SOS } else { CTL };
        let _ = std::fs::remove_file(path);
        if let Ok(l) = UnixListener::bind(path) {
            // the session's apps (the dialer, Messages) are in the titan group
            let _ = titan_session::share(path, 0o660, 0o660);
            l.set_nonblocking(true).ok();
            self.ctl = Some(l);
        }
    }

    /// The call whose sound is on (not held), else the first call up
    fn sounding_call(&self) -> Option<u32> {
        let live = || self.calls.values().filter(|c| c.state != "ended" && !c.ussd);
        live().find(|c| c.media.as_ref().is_some_and(|m| m.running())).or_else(|| live().find(|c| !c.held)).map(|c| c.id)
    }

    fn ctl_command(&mut self, fd: RawFd, line: &str) {
        let Some(d) = crate::util::parse_json(line) else { return };
        if self.sos_forward(&d) {
            return;
        }
        match str_field(&d, "cmd").as_str() {
            "dial" => self.dial(&str_field(&d, "number")),
            "answer" => {
                if let Some(id) = d.get("id").and_then(J::int) {
                    self.answer(id as u32);
                }
            }
            "hangup" => {
                if let Some(id) = d.get("id").and_then(J::int) {
                    self.hangup(id as u32);
                }
            }
            "voicemail" => self.dial_voicemail(),
            "merge" => self.merge(),
            "mms-retry" => self.mms_retry(),
            "xcap-get" | "xcap-set" => {
                // call settings (xcap.rs): read, or change one and read back
                let iface = str_field(&d, "iface");
                let r = if str_field(&d, "cmd") == "xcap-get" {
                    self.xcap_get(&iface)
                } else {
                    let on = d.get("on").map(|v| v.truthy()).unwrap_or(false);
                    self.xcap_set(&str_field(&d, "what"), on, &str_field(&d, "rule"), &str_field(&d, "number"), &iface)
                };
                let ev = match r {
                    Ok(s) => {
                        let fw: Vec<(&str, J)> = s.forward.iter().map(|(id, f)| (id.as_str(), obj(vec![("on", J::Bool(f.on)), ("number", js(&f.number))]))).collect();
                        let settings = obj(vec![
                            ("id_shown", J::Bool(s.id_shown)),
                            ("waiting", J::Bool(s.waiting)),
                            ("forward", obj(fw)),
                            ("barring_in", J::Bool(s.barring_in)),
                            ("barring_out", J::Bool(s.barring_out)),
                        ]);
                        obj(vec![("ev", js("xcap")), ("ok", J::Bool(true)), ("settings", settings)])
                    }
                    Err(e) => obj(vec![("ev", js("xcap")), ("ok", J::Bool(false)), ("error", js(&e))]),
                };
                self.emit(ev);
            }
            "mms" => {
                let list = |k: &str| -> Vec<String> {
                    match d.get(k) {
                        Some(J::Arr(a)) => a.iter().filter_map(|v| if let J::Str(s) = v { Some(s.clone()) } else { None }).collect(),
                        _ => str_field(&d, k).split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(),
                    }
                };
                self.mms_send(list("to"), &str_field(&d, "text"), list("files"));
            }
            "hold" => {
                if let Some(id) = d.get("id").and_then(J::int) {
                    self.hold(id as u32, d.get("on").map(|v| v.truthy()).unwrap_or(true));
                }
            }
            "swap" => self.swap(),
            "ussd" => self.ussd_start(&str_field(&d, "code")),
            "ussd-reply" => self.ussd_reply(&str_field(&d, "text")),
            "ussd-cancel" => self.ussd_cancel(None),
            "sms" => {
                let class = d.get("class").and_then(J::int).filter(|c| (0..=3).contains(c)).map(|c| c as u8);
                self.sms_send(&str_field(&d, "to"), &str_field(&d, "text"), class, &str_field(&d, "tag"));
            }
            // the dialer's voice effect: {"pitch": semitones, "octave": -2..2}, for the calls up and
            // those to come, until the last one ends
            "voice" if !crate::voicefx::AVAILABLE => log("voice: no voice effects in this build"),
            "voice" => {
                let pitch = match d.get("pitch") {
                    Some(J::Num(n)) => (*n as f32).clamp(-12.0, 12.0),
                    _ => 0.0,
                };
                let octave = d.get("octave").and_then(J::int).unwrap_or(0).clamp(-2, 2) as i32;
                self.voice = (pitch, octave);
                let ids: Vec<u32> = self.calls.values().filter(|c| c.state != "ended" && !c.ussd).map(|c| c.id).collect();
                for cid in ids {
                    let semis = self.voice_for(cid);
                    if let Some(m) = self.calls.get_mut(&cid).and_then(|c| c.media.as_mut()) {
                        m.set_voice(semis);
                    }
                }
                log(&format!("voice: {pitch:+} semitones, {octave:+} octaves"));
                self.voice_event();
            }
            // titan-hfp: the headset connected (its name) or gone ("")
            "bt" => {
                self.bt_headset = str_field(&d, "headset");
                if self.bt_headset.is_empty() {
                    self.bt_air = None;
                }
                self.bt_event();
            }
            // titan-hfp: the headset's voice link is up with this codec, or down; every call's
            // sound follows it
            "bt-audio" => {
                let on = d.get("on").map(|v| v.truthy()).unwrap_or(false);
                let air = if on { crate::bt::Air::parse(&str_field(&d, "codec")).or(Some(crate::bt::Air::Cvsd)) } else { None };
                self.bt_air = air;
                for call in self.calls.values_mut().filter(|c| c.state != "ended" && !c.ussd) {
                    if let Some(m) = call.media.as_mut() {
                        m.set_bt(air, "earpiece");
                        if air.is_some() {
                            m.route("bluetooth");
                        }
                    }
                }
                self.bt_event();
            }
            "route" if str_field(&d, "device") == "bluetooth" && self.bt_air.is_none() => {
                // the headset's voice link first: titan-hfp opens it, then says bt-audio
                if !self.bt_headset.is_empty() {
                    self.emit(obj(vec![("ev", js("bt-want")), ("on", J::Bool(true))]));
                }
            }
            "route" if self.bt_air.is_some() && str_field(&d, "device") != "bluetooth" => {
                // off the headset: the call's sound moves now, and titan-hfp closes the link
                let device = str_field(&d, "device");
                for call in self.calls.values_mut().filter(|c| c.state != "ended" && !c.ussd) {
                    if let Some(m) = call.media.as_mut() {
                        m.route(&device);
                    }
                }
                self.emit(obj(vec![("ev", js("bt-want")), ("on", J::Bool(false))]));
            }
            "dtmf" | "mute" | "route" => {
                let cid = self.sounding_call();
                if let Some(cid) = cid {
                    let call = self.calls.get_mut(&cid).unwrap();
                    if let Some(m) = call.media.as_mut() {
                        match str_field(&d, "cmd").as_str() {
                            "dtmf" => m.dtmf(&str_field(&d, "digit")),
                            "mute" => m.set_muted(d.get("on").map(|v| v.truthy()).unwrap_or(false)),
                            _ => m.route(&str_field(&d, "device")),
                        }
                    }
                }
            }
            "volume" => {
                let cid = self.sounding_call();
                let media = cid.and_then(|cid| self.calls.get(&cid).and_then(|c| c.media.as_ref()));
                let mut reply = vec![("ev", js("volume"))];
                if let Some(db) = d.get("db").and_then(J::int) {
                    // the Sound app: the earpiece's level, kept, and taken at once in a call on it
                    let db = (db as i32).clamp(crate::media::EARPIECE_LO, crate::media::EARPIECE_HI);
                    crate::media::set_earpiece_db(db);
                    let live = media.map(|m| m.set_volume()).unwrap_or(false);
                    reply.extend([("handled", J::Bool(true)), ("device", js("earpiece")), ("db", J::Num(db as f64)), ("live", J::Bool(live))]);
                } else if media.is_some_and(|m| m.running() && m.device() == "bluetooth") {
                    // the headset's own volume (titan-hfp sends it +VGS)
                    let up = d.get("up").map(|v| v.truthy()).unwrap_or(false);
                    reply.extend([("handled", J::Bool(true)), ("device", js("bluetooth"))]);
                    self.emit(obj(vec![("ev", js("bt-volume")), ("up", J::Bool(up))]));
                } else {
                    let db = media.and_then(|m| m.volume(d.get("up").map(|v| v.truthy()).unwrap_or(false)));
                    reply.push(("handled", J::Bool(db.is_some())));
                    if let Some(db) = db {
                        reply.push(("device", js("earpiece")));
                        reply.push(("db", J::Num(db as f64)));
                    }
                }
                let data = format!("{}\n", dumps(&obj(reply))).into_bytes();
                if self.ctl_clients.get_mut(&fd).map(|(c, _)| c.write_all(&data).is_err()).unwrap_or(false) {
                    self.ctl_clients.remove(&fd);
                }
            }
            "status" => {
                let calls: Vec<J> = self
                    .calls
                    .values()
                    .filter(|c| c.state != "ended" && !c.ussd)
                    .map(|c| obj(vec![("id", J::Num(c.id as f64)), ("state", js(&c.state)), ("dir", js(if c.incoming { "in" } else { "out" })), ("number", js(&c.number))]))
                    .collect();
                let ussd = match self.ussd {
                    None => "idle",
                    Some(_) if self.ussd_waiting => "request",
                    Some(_) => "sent",
                };
                let reply = obj(vec![("ev", js("status")), ("registered", J::Bool(self.registered)), ("calls", J::Arr(calls)), ("ussd", js(ussd)), ("imc", js(self.imc.state())), ("voicemail", J::Num(self.voicemail.1 as f64)), ("bt", js(&self.bt_headset)), ("bt_audio", J::Bool(self.bt_air.is_some())), ("voice_fx", J::Bool(crate::voicefx::AVAILABLE)), ("voice_pitch", J::Num(self.voice.0 as f64)), ("voice_octave", J::Num(self.voice.1 as f64)), ("mccmnc", js(&self.id.mccmnc))]);
                let data = format!("{}\n", dumps(&reply)).into_bytes();
                if self.ctl_clients.get_mut(&fd).map(|(c, _)| c.write_all(&data).is_err()).unwrap_or(false) {
                    self.ctl_clients.remove(&fd);
                }
            }
            _ => {}
        }
    }

    // ---- the loop ----

    fn pump(&mut self, fd: RawFd, data: &[u8]) {
        self.bufs.entry(fd).or_default().extend_from_slice(data);
        loop {
            let buf = self.bufs.get(&fd).cloned().unwrap_or_default();
            let trimmed: Vec<u8> = {
                let mut i = 0;
                while i < buf.len() && (buf[i] == b'\r' || buf[i] == b'\n') {
                    i += 1;
                }
                buf[i..].to_vec()
            };
            let (raw, rest) = frame(&trimmed);
            if let Some(b) = self.bufs.get_mut(&fd) {
                *b = if raw.is_some() { rest } else { trimmed };
            }
            match raw {
                None => return,
                Some(raw) => self.dispatch(Msg::parse(&raw), Some(fd)),
            }
            if self.restart.is_some() {
                return;
            }
        }
    }

    fn wake_at(&self) {
        let when = self.next_refresh.min(self.next_subscribe).min(self.next_mwi.max(now() + 60.0)) as i64;
        let tmp = format!("{WAKE_AT}.new");
        if std::fs::write(&tmp, format!("{when}\n")).is_ok() {
            let _ = std::fs::rename(&tmp, WAKE_AT);
        }
    }

    fn dispatch(&mut self, m: Msg, conn: Option<RawFd>) {
        stay_awake(10); // whatever it is needs an answer before the phone sleeps again
        if m.status.is_some() {
            self.on_status(&m);
        } else {
            self.on_request(&m, conn.unwrap_or(-1));
        }
    }

    pub fn run_loop(&mut self) -> Result<(), String> {
        self.ctl_open();
        if !self.emergency {
            self.subscribe();
        }
        self.next_ping = awake_s() + PING_AWAKE_S;
        let mut woke_for = (f64::NAN, f64::NAN, f64::NAN);
        loop {
            if crate::terminating() {
                return Ok(()); // SIGTERM: stop cleanly
            }
            let now_t = now();
            self.imc.tick(self.registered);
            if self.imc.changed {
                // what the modem makes of it (+CIREG carries no identities)
                self.imc.changed = false;
                let r = self.at.cmd("AT+CIREG?", 3.0);
                log(&format!("imc: modem: {}", r.iter().find(|l| l.starts_with("+CIREG")).map_or("no +CIREG", |l| l.as_str())));
            }
            if now_t >= self.next_refresh {
                stay_awake(20);
                let msg = self.register_msg(true, 3600);
                self.send(&msg, None);
                self.next_refresh = now_t + 120.0; // until the answer sets it
            }
            if self.emergency {
                stay_awake(30); // an emergency call and its callback window: never asleep
                if let Some(why) = self.sos_done(now_t) {
                    log(&format!("emergency: {why}"));
                    return Ok(());
                }
            }
            if !self.emergency && now_t >= self.next_subscribe {
                stay_awake(20);
                self.subscribe();
            }
            if !self.emergency && self.registered && now_t >= self.next_mwi {
                stay_awake(20);
                self.subscribe_mwi();
            }
            if !self.emergency && (self.next_refresh, self.next_subscribe, self.next_mwi) != woke_for {
                woke_for = (self.next_refresh, self.next_subscribe, self.next_mwi);
                self.wake_at();
            }
            if self.calls.values().any(|c| c.state != "ended") {
                stay_awake(30); // a call: never asleep
            }
            // the keepalive (the modem still answers; CRLF on the SIP connection), every 30 s of
            // time awake: on wall-clock time it was always due after a sleep, and its exchange
            // (ESP on the IMS PDN, then the modem's answer) added a wake to nearly every wake
            if awake_s() >= self.next_ping {
                self.next_ping = awake_s() + PING_AWAKE_S;
                if self.at.cmd("AT", 3.0).last().map(|l| l != "OK").unwrap_or(true) {
                    return Err("the modem stopped answering".into());
                }
                if self.conn.is_some() {
                    self.send(b"\r\n\r\n", None);
                }
            }
            self.mms_poll();
            if now_t >= self.next_media_ev {
                self.next_media_ev = now_t + 1.0;
                self.media_events();
            }
            if self.registered && now_t >= self.next_mms_retry {
                self.mms_retry();
            }
            self.sos_poll();
            if self.ussd.is_some() && now_t >= self.ussd_deadline {
                let why = if self.ussd_waiting { "no answer given in time" } else { "no answer from the network" };
                self.ussd_cancel(Some(why));
            }
            // session refresh and pruning
            let ids: Vec<u32> = self.calls.keys().copied().collect();
            for cid in ids {
                let (refresh, active, incoming, se) = {
                    let Some(c) = self.calls.get(&cid) else { continue };
                    (c.refresh_at, c.state == "active", c.incoming, c.session_expires)
                };
                if let Some(at) = refresh {
                    if now_t >= at && active {
                        self.calls.get_mut(&cid).unwrap().refresh_at = Some(now_t + se as f64 * 0.5);
                        self.request(cid, "UPDATE", None, &[format!("Session-Expires: {se};refresher={}", if incoming { "uas" } else { "uac" })], None, None);
                    }
                }
                // an ended call stays until our BYE is answered (or Timer F, 32 s), so the answer is seen
                if self.calls.get(&cid).map(|c| c.state == "ended" && c.bye_at.map_or(true, |t| now_t - t > 32.0)).unwrap_or(false) {
                    if self.calls[&cid].bye_at.is_some() {
                        log(&format!("{} {cid}: no answer to the BYE", if self.calls[&cid].ussd { "ussd" } else { "call" }));
                    }
                    if let Some(c) = self.calls.remove(&cid) {
                        self.by_call_id.remove(&c.call_id);
                    }
                }
            }
            if self.restart.is_some() {
                return Err(self.restart.take().unwrap());
            }
            // poll every socket
            let mut fds: Vec<RawFd> = self.bufs.keys().copied().collect();
            fds.extend(self.udp.iter().map(|s| s.as_raw_fd()));
            if let Some(l) = &self.listener {
                fds.push(l.as_raw_fd());
            }
            if let Some(c) = &self.ctl {
                fds.push(c.as_raw_fd());
            }
            fds.extend(self.ctl_clients.keys().copied());
            fds.extend(self.imc.fd());
            if let Some(s) = self.sos_child.as_ref().and_then(|c| c.sock.as_ref()) {
                fds.push(s.as_raw_fd());
            }
            let ready = readable(&fds, 1000);
            for fd in ready {
                self.handle_ready(fd);
                if self.restart.is_some() {
                    return Err(self.restart.take().unwrap());
                }
            }
        }
    }

    fn handle_ready(&mut self, fd: RawFd) {
        if self.sos_child.as_ref().and_then(|c| c.sock.as_ref()).map(|s| s.as_raw_fd()) == Some(fd) {
            self.sos_read();
            return;
        }
        if self.imc.fd() == Some(fd) {
            self.imc.on_readable();
            return;
        }
        if self.listener.as_ref().map(|l| l.as_raw_fd()) == Some(fd) {
            if let Ok((c, _)) = self.listener.as_ref().unwrap().accept() {
                c.set_nonblocking(false).ok();
                let cfd = c.as_raw_fd();
                self.conns.insert(cfd, c);
                self.bufs.insert(cfd, vec![]);
            }
            return;
        }
        if self.ctl.as_ref().map(|c| c.as_raw_fd()) == Some(fd) {
            if let Ok((c, _)) = self.ctl.as_ref().unwrap().accept() {
                self.ctl_clients.insert(c.as_raw_fd(), (c, vec![]));
            }
            return;
        }
        if self.ctl_clients.contains_key(&fd) {
            let mut b = [0u8; 4096];
            let n = self.ctl_clients.get_mut(&fd).and_then(|(c, _)| c.read(&mut b).ok()).unwrap_or(0);
            if n == 0 {
                self.ctl_clients.remove(&fd);
                return;
            }
            self.ctl_clients.get_mut(&fd).unwrap().1.extend_from_slice(&b[..n]);
            loop {
                let line = {
                    // a command may drop this client (an event written to it failed: it hung
                    // up), and then there is nothing left to read (panicked here, 2026-11-20)
                    let Some((_, buf)) = self.ctl_clients.get_mut(&fd) else { break };
                    match buf.iter().position(|&x| x == b'\n') {
                        Some(i) => {
                            let line = String::from_utf8_lossy(&buf[..i]).into_owned();
                            buf.drain(..i + 1);
                            line
                        }
                        None => break,
                    }
                };
                self.ctl_command(fd, &line);
            }
            return;
        }
        if let Some(sock) = self.udp.iter().find(|s| s.as_raw_fd() == fd) {
            let mut b = [0u8; 65535];
            if let Ok(n) = sock.recv(&mut b) {
                self.dispatch(Msg::parse(&b[..n]), None);
            }
            return;
        }
        if self.conns.contains_key(&fd) {
            let mut b = [0u8; 65535];
            let n = self.conns.get_mut(&fd).and_then(|c| c.read(&mut b).ok()).unwrap_or(0);
            if n == 0 {
                let was_main = self.conn == Some(fd);
                self.drop_conn(fd);
                if was_main {
                    log("the P-CSCF closed our connection");
                    self.reconnect_now();
                }
                return;
            }
            self.pump(fd, &b[..n].to_vec());
        }
    }

    pub fn stop(&mut self) {
        self.registered = false;
        self.imc.report(imc::Reg::Unregistered);
        let ids: Vec<u32> = self.calls.keys().copied().collect();
        for cid in ids {
            if let Some(c) = self.calls.get_mut(&cid) {
                if let Some(m) = c.media.as_mut() {
                    m.stop();
                }
            }
        }
        if self.expires != 0 && self.conn.is_some() {
            let msg = self.register_msg(true, 0); // leave the network tidily
            self.send(&msg, None);
        }
        self.xfrm.clear(self.addr);
        let _ = std::fs::remove_file(WAKE_AT);
        let _ = std::fs::remove_file(CTL);
    }

    pub fn close_sim(&mut self) {
        let s = std::mem::replace(&mut self.sim, Isim::none());
        s.close(&mut self.at);
    }
}

/// A shallow copy of a Msg (the stored INVITE is answered more than once)
/// A file's type from its name, for an MMS part
fn mime_of(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("").to_ascii_lowercase().as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "vcf" => "text/x-vcard",
        "mp4" => "video/mp4",
        "3gp" => "video/3gpp",
        "txt" => "text/plain",
        _ => "application/octet-stream",
    }
}

/// Fetch, read, save and acknowledge one message (runs in a thread)
fn mms_download(url: &str, tid: &str, mccmnc: &str, own: &[String], from: &str, mid: Option<i64>) -> MmsDone {
    let fail = |why: String| MmsDone::Failed { peer: from.to_string(), why, mid, url: url.to_string(), tid: tid.to_string() };
    let Some((mmsc, proxy)) = mms::mmsc(mccmnc) else { return fail("no MMSC known for this SIM (set mmsc= in /etc/titan-ims/mms.conf)".into()) };
    let stamp = format!("{}-{}", now() as i64, token_hex(3));
    let dir = std::path::Path::new(mms::DIR).join(&stamp);
    let _ = std::fs::create_dir_all(&dir);
    let raw = match mms::fetch(url, &proxy, &dir.join("message.pdu")) {
        Ok(b) => b,
        Err(e) => return fail(e),
    };
    let Some(p) = mms::parse(&raw).filter(|p| p.msg_type == mms::RETRIEVE_CONF) else { return fail("could not read the message".into()) };
    mms::log_pdu("retrieved", &p);
    let _ = std::fs::remove_file(dir.join("message.pdu"));
    let (text, files) = mms::save_parts(&p, &dir);
    // a group: everyone on it but us, sorted, is the thread
    let me: Vec<String> = own.iter().map(|o| sms::sms_number(o)).collect();
    let mut people: Vec<String> = p.from.iter().chain(p.to.iter()).chain(p.cc.iter()).map(|a| sms::sms_number(a)).filter(|a| !a.is_empty() && !me.contains(a)).collect();
    people.sort();
    people.dedup();
    let writer = p.from.as_ref().map(|f| sms::sms_number(f)).filter(|f| !f.is_empty());
    let group = people.len() > 1;
    let peer = if group { people.join(",") } else { writer.clone().unwrap_or_else(|| from.to_string()) };
    // in a group the thread doesn't say who wrote it: kept beside it (Messages names them)
    let sender = if group { writer } else { None };
    // the acknowledgement, so the MMSC stops sending the notification
    if !tid.is_empty() {
        if let Err(e) = mms::post(&mmsc, &proxy, &mms::notifyresp(tid), &dir.join("ack.pdu")) {
            log(&format!("MMS: acknowledgement: {e}"));
        }
    }
    MmsDone::Received { peer, body: mms::body_text(&text, &files), mid, sender }
}

/// Build and post an m-send-req; Ok when the MMSC accepted it (runs in a thread)
fn mms_upload(to: &[String], text: &str, files: &[String], mccmnc: &str) -> Result<(), String> {
    let (mmsc, proxy) = mms::mmsc(mccmnc).ok_or("no MMSC known for this SIM")?;
    let mut parts = vec![];
    for f in files {
        let data = std::fs::read(f).map_err(|e| format!("{e}"))?;
        let name = std::path::Path::new(f).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
        parts.push((name, mime_of(f).to_string(), data));
    }
    let tid = token_hex(8);
    let pdu = mms::send_req(&tid, to, text, &parts);
    let _ = std::fs::create_dir_all(mms::DIR);
    let answer = mms::post(&mmsc, &proxy, &pdu, &std::path::Path::new(mms::DIR).join(format!("send-{tid}.pdu")))?;
    let conf = mms::parse(&answer).filter(|c| c.msg_type == mms::SEND_CONF).ok_or("the MMSC's answer could not be read")?;
    mms::log_pdu("send-conf", &conf);
    match conf.response_status {
        Some(0x80) => Ok(()),
        Some(s) => Err(format!("the MMSC refused it ({s:#x})")),
        None => Err("no status in the MMSC's answer".into()),
    }
}

#[derive(Debug, Default, PartialEq)]
pub struct MessageSummary {
    pub waiting: bool,
    pub account: Option<String>,
    pub new: u32,
    pub old: u32,
}

/// RFC 3842: "Messages-Waiting: yes", "Message-Account: <uri>", "Voice-Message: 2/8 (0/1)"
pub fn parse_message_summary(body: &str) -> MessageSummary {
    let mut s = MessageSummary::default();
    for line in body.lines() {
        let Some((k, v)) = line.split_once(':') else { continue };
        let v = v.trim();
        match k.trim().to_ascii_lowercase().as_str() {
            "messages-waiting" => s.waiting = v.eq_ignore_ascii_case("yes"),
            "message-account" => s.account = Some(v.trim_matches(['<', '>']).to_string()),
            "voice-message" => {
                let counts = v.split_whitespace().next().unwrap_or("");
                let mut it = counts.split('/').map(|n| n.parse::<u32>().unwrap_or(0));
                s.new = it.next().unwrap_or(0);
                s.old = it.next().unwrap_or(0);
            }
            _ => {}
        }
    }
    s
}

fn clone_msg(m: &Msg) -> Msg {
    Msg { first: m.first.clone(), h: m.h.clone(), body: m.body.clone(), status: m.status, reason: m.reason.clone() }
}

/// Whether a reg event (RFC 3680) ends this registration: the registration itself terminated, or
/// the contact at our address and port. A full-state NOTIFY also lists other contacts, such as
/// the one an earlier run left behind, as terminated; those are not ours.
fn reg_ended(xml: &str, addr: std::net::Ipv6Addr, port: u16) -> bool {
    let terminated = |tag: &str| tag.contains("state=\"terminated\"");
    for (i, _) in xml.match_indices("<registration") {
        if terminated(xml[i..].split('>').next().unwrap_or("")) {
            return true;
        }
    }
    for (i, _) in xml.match_indices("<contact") {
        let element = xml[i..].split("</contact>").next().unwrap_or("");
        if !terminated(element.split('>').next().unwrap_or("")) {
            continue;
        }
        let uri = element.split("<uri>").nth(1).and_then(|u| u.split("</uri>").next()).unwrap_or("");
        let host = uri.split_once('[').and_then(|(_, r)| r.split_once("]:"));
        if let Some((a, rest)) = host {
            let p: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if a.parse::<std::net::Ipv6Addr>().ok() == Some(addr) && p.parse::<u16>().ok() == Some(port) {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::time::Duration;

    /// A Ua on loopback: a fake AT channel that answers OK, a TCP pair as the P-CSCF
    /// connection, a socket pair as a control client. Returns (ua, the P-CSCF's end, events).
    fn harness(tag: &str) -> (Ua, TcpStream, UnixStream) {
        let (at_ours, at_theirs) = UnixStream::pair().unwrap();
        at_ours.set_nonblocking(true).unwrap();
        std::thread::spawn(move || {
            let mut s = at_theirs;
            let mut b = [0u8; 256];
            while let Ok(n) = s.read(&mut b) {
                if n == 0 {
                    break;
                }
                for _ in b[..n].iter().filter(|&&c| c == b'\r') {
                    let _ = s.write_all(b"\r\nOK\r\n");
                }
            }
        });
        let at = At::from_file(std::fs::File::from(std::os::fd::OwnedFd::from(at_ours)));
        let domain = "ims.mnc001.mcc001.3gppnetwork.org";
        let id = Identity {
            impi: format!("u@{domain}"),
            domain: domain.into(),
            impu: format!("sip:u@{domain}"),
            instance: "urn:gsma:imei:00000000-000000-0".into(),
            user: "u".into(),
            mccmnc: "00101".into(),
        };
        let pdn = Pdn { dev: "lo".into(), addr: Ipv6Addr::LOCALHOST, pcscf: vec![Ipv6Addr::LOCALHOST], cid: None };
        let db = std::env::temp_dir().join(format!("titan-ims-test-{tag}-{}.sqlite3", std::process::id()));
        let mut ua = Ua::with_inbox(pdn, id, Isim::none(), at, sms::Inbox::at(db.to_str().unwrap()));
        ua.registered = true;
        ua.server = Some("ipsec-3gpp;alg=hmac-sha-1-96;ealg=aes-cbc;spi-c=1;spi-s=2;port-c=3;port-s=4".into());
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (server, _) = l.accept().unwrap();
        server.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let fd = client.as_raw_fd();
        ua.conns.insert(fd, client);
        ua.bufs.insert(fd, vec![]);
        ua.conn = Some(fd);
        let (ev_ours, ev_theirs) = UnixStream::pair().unwrap();
        ev_theirs.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        ua.ctl_clients.insert(ev_ours.as_raw_fd(), (ev_ours, vec![]));
        (ua, server, ev_theirs)
    }

    fn read_msg(s: &mut TcpStream, pending: &mut Vec<u8>) -> Msg {
        loop {
            let (raw, rest) = frame(pending);
            if let Some(raw) = raw {
                *pending = rest;
                return Msg::parse(&raw);
            }
            let mut b = [0u8; 8192];
            let n = s.read(&mut b).expect("a message from the UA");
            assert!(n > 0, "the UA closed the connection");
            pending.extend_from_slice(&b[..n]);
        }
    }

    fn read_event(s: &mut UnixStream) -> J {
        let mut line = vec![];
        let mut b = [0u8; 1];
        while s.read(&mut b).expect("an event") == 1 && b[0] != b'\n' {
            line.push(b[0]);
        }
        crate::util::parse_json(&String::from_utf8_lossy(&line)).unwrap()
    }

    fn network(ua: &mut Ua, text: &str) {
        let fd = ua.conn;
        ua.dispatch(Msg::parse(text.as_bytes()), fd);
    }

    fn with_body(head: &str, body: &str) -> String {
        format!("{head}Content-Length: {}\r\n\r\n{body}", body.len())
    }

    fn invite(call_id: &str, from: &str) -> String {
        let sdp = "v=0\r\no=- 1 1 IN IP6 ::1\r\ns=-\r\nc=IN IP6 ::1\r\nt=0 0\r\nm=audio 5000 RTP/AVP 104 100\r\na=rtpmap:104 AMR-WB/16000/1\r\na=fmtp:104 mode-change-capability=2\r\na=rtpmap:100 telephone-event/16000\r\na=sendrecv\r\n";
        with_body(
            &format!(
                "INVITE sip:u@x SIP/2.0\r\nVia: SIP/2.0/TCP [::1]:5060;branch=z9hG4bK{call_id}\r\nFrom: <tel:{from}>;tag=t{call_id}\r\nTo: <sip:u@x>\r\nCall-ID: {call_id}\r\nCSeq: 1 INVITE\r\nContact: <sip:[::1]:5060>\r\nP-Asserted-Identity: <tel:{from}>\r\nContent-Type: application/sdp\r\n"
            ),
            sdp,
        )
    }

    /// the next call event (skipping others)
    fn call_event(ev: &mut UnixStream) -> (i64, String) {
        loop {
            let e = read_event(ev);
            if str_field(&e, "ev") == "call" {
                return (e.get("id").and_then(J::int).unwrap(), str_field(&e, "state"));
            }
        }
    }

    /// One call up, a second comes in: it waits (not 486), answering it holds the first with a
    /// sendonly re-INVITE, and swap reverses the two
    #[test]
    fn call_waiting_hold_and_swap() {
        let (mut ua, mut net, mut ev) = harness("waiting");
        let mut pending = vec![];
        network(&mut ua, &invite("a1", "+15550001111"));
        assert_eq!(read_msg(&mut net, &mut pending).status, Some(100));
        assert_eq!(read_msg(&mut net, &mut pending).status, Some(180));
        assert_eq!(call_event(&mut ev), (1, "incoming".into()));
        ua.answer(1);
        let ok = read_msg(&mut net, &mut pending);
        assert_eq!(ok.status, Some(200));
        assert!(String::from_utf8_lossy(&ok.body).contains("a=sendrecv"));
        assert_eq!(call_event(&mut ev), (1, "active".into()));

        network(&mut ua, &invite("b2", "+15550002222"));
        assert_eq!(read_msg(&mut net, &mut pending).status, Some(100));
        assert_eq!(read_msg(&mut net, &mut pending).status, Some(180), "a second call rings as waiting, not busy");
        assert_eq!(call_event(&mut ev), (2, "waiting".into()));

        ua.answer(2);
        let hold = read_msg(&mut net, &mut pending);
        assert!(hold.first.starts_with("INVITE "), "{}", hold.first);
        assert_eq!(hold.get("call-id"), Some("a1"));
        assert!(String::from_utf8_lossy(&hold.body).contains("a=sendonly"));
        let ok2 = read_msg(&mut net, &mut pending);
        assert_eq!((ok2.status, ok2.get("call-id")), (Some(200), Some("b2")));
        assert_eq!(call_event(&mut ev), (1, "held".into()));
        assert_eq!(call_event(&mut ev), (2, "active".into()));

        // the network accepts the hold: an ACK, the call stays held
        let cseq = hold.get("cseq").unwrap().split_whitespace().next().unwrap().to_string();
        let answer = "v=0\r\no=- 1 2 IN IP6 ::1\r\ns=-\r\nc=IN IP6 ::1\r\nt=0 0\r\nm=audio 5000 RTP/AVP 104\r\na=rtpmap:104 AMR-WB/16000/1\r\na=recvonly\r\n";
        network(&mut ua, &with_body(&format!("SIP/2.0 200 OK\r\nVia: x\r\nFrom: <sip:u@x>;tag=me\r\nTo: <tel:+15550001111>;tag=ta1\r\nCall-ID: a1\r\nCSeq: {cseq} INVITE\r\nContact: <sip:[::1]:5060>\r\nContent-Type: application/sdp\r\n"), answer));
        let ack = read_msg(&mut net, &mut pending);
        assert!(ack.first.starts_with("ACK "), "{}", ack.first);
        assert_eq!(call_event(&mut ev), (1, "held".into()));
        assert!(ua.calls[&1].held && !ua.calls[&1].reinvite);

        ua.swap();
        let h2 = read_msg(&mut net, &mut pending);
        assert_eq!(h2.get("call-id"), Some("b2"));
        assert!(String::from_utf8_lossy(&h2.body).contains("a=sendonly"));
        let r1 = read_msg(&mut net, &mut pending);
        assert_eq!(r1.get("call-id"), Some("a1"));
        assert!(String::from_utf8_lossy(&r1.body).contains("a=sendrecv"));
        assert_eq!(call_event(&mut ev), (2, "held".into()));
        assert_eq!(call_event(&mut ev), (1, "resuming".into()));
        for c in ua.calls.values_mut() {
            if let Some(m) = c.media.as_mut() {
                m.stop();
            }
        }
    }

    /// the next event of this kind (skipping others)
    fn event_of(ev: &mut UnixStream, kind: &str) -> J {
        loop {
            let e = read_event(ev);
            if str_field(&e, "ev") == kind {
                return e;
            }
        }
    }

    /// A Bluetooth headset (titan-hfp's commands): the dialer's choice asks for the voice link,
    /// the link moves the call's sound to it, the volume keys go to the headset, another output
    /// gives the link up, and a new call starts on the headset while the link is up
    #[test]
    fn bluetooth_headset() {
        let (mut ua, mut net, mut ev) = harness("bt");
        let mut pending = vec![];
        let fd = *ua.ctl_clients.keys().next().unwrap();
        network(&mut ua, &invite("h1", "+15550004444"));
        read_msg(&mut net, &mut pending);
        read_msg(&mut net, &mut pending);
        assert_eq!(call_event(&mut ev), (1, "incoming".into()));
        ua.answer(1);
        read_msg(&mut net, &mut pending);
        assert_eq!(call_event(&mut ev), (1, "active".into()));
        let device = |ua: &Ua, id: u32| ua.calls[&id].media.as_ref().unwrap().device().to_string();

        ua.ctl_command(fd, r#"{"cmd": "bt", "headset": "Test Headset"}"#);
        let e = event_of(&mut ev, "bt");
        assert_eq!((str_field(&e, "headset").as_str(), e.get("audio").map(|v| v.truthy())), ("Test Headset", Some(false)));
        // no link yet: the dialer's choice asks titan-hfp for it, the sound stays
        ua.ctl_command(fd, r#"{"cmd": "route", "device": "bluetooth"}"#);
        assert_eq!(event_of(&mut ev, "bt-want").get("on").map(|v| v.truthy()), Some(true));
        assert_eq!(device(&ua, 1), "earpiece");
        ua.ctl_command(fd, r#"{"cmd": "bt-audio", "on": true, "codec": "msbc"}"#);
        assert_eq!(str_field(&event_of(&mut ev, "bt"), "codec"), "msbc");
        assert_eq!(device(&ua, 1), "bluetooth");
        // the volume keys: the headset's
        ua.ctl_command(fd, r#"{"cmd": "volume", "up": true}"#);
        assert_eq!(event_of(&mut ev, "bt-volume").get("up").map(|v| v.truthy()), Some(true));
        let v = event_of(&mut ev, "volume");
        assert_eq!((v.get("handled").map(|v| v.truthy()), str_field(&v, "device").as_str()), (Some(true), "bluetooth"));
        // the loudspeaker: the sound moves now, and titan-hfp is told to close the link
        ua.ctl_command(fd, r#"{"cmd": "route", "device": "speaker"}"#);
        assert_eq!(event_of(&mut ev, "bt-want").get("on").map(|v| v.truthy()), Some(false));
        assert_eq!(device(&ua, 1), "speaker");
        ua.ctl_command(fd, r#"{"cmd": "bt-audio", "on": false}"#);
        assert_eq!(event_of(&mut ev, "bt").get("audio").map(|v| v.truthy()), Some(false));
        assert_eq!(device(&ua, 1), "speaker");
        // the link up again (the headset's button): the call follows; it going drops back
        ua.ctl_command(fd, r#"{"cmd": "bt-audio", "on": true, "codec": "cvsd"}"#);
        event_of(&mut ev, "bt");
        assert_eq!(device(&ua, 1), "bluetooth");
        // a second call while the link is up starts on the headset
        network(&mut ua, &invite("h2", "+15550005555"));
        assert_eq!(call_event(&mut ev), (2, "waiting".into()));
        assert_eq!(device(&ua, 2), "bluetooth");
        ua.ctl_command(fd, r#"{"cmd": "bt-audio", "on": false}"#);
        event_of(&mut ev, "bt");
        assert_eq!((device(&ua, 1), device(&ua, 2)), ("earpiece".to_string(), "earpiece".to_string()));
        ua.ctl_command(fd, r#"{"cmd": "status"}"#);
        let st = event_of(&mut ev, "status");
        assert_eq!((str_field(&st, "bt").as_str(), st.get("bt_audio").map(|v| v.truthy())), ("Test Headset", Some(false)));
        for c in ua.calls.values_mut() {
            if let Some(m) = c.media.as_mut() {
                m.stop();
            }
        }
    }

    /// The voice effect: set in a call (and kept for its sound), told to the dialer, never on an
    /// emergency call, gone when the last call ends
    #[test]
    #[cfg(feature = "voicefx")]
    fn voice_effect() {
        let (mut ua, mut net, mut ev) = harness("voice");
        let mut pending = vec![];
        let fd = *ua.ctl_clients.keys().next().unwrap();
        network(&mut ua, &invite("v1", "+15550006666"));
        read_msg(&mut net, &mut pending);
        read_msg(&mut net, &mut pending);
        assert_eq!(call_event(&mut ev), (1, "incoming".into()));
        ua.answer(1);
        read_msg(&mut net, &mut pending);
        ua.ctl_command(fd, r#"{"cmd": "voice", "pitch": 3.5, "octave": -1}"#);
        let e = event_of(&mut ev, "voice");
        assert_eq!((e.get("pitch").cloned(), e.get("octave").and_then(J::int)), (Some(J::Num(3.5)), Some(-1)));
        assert_eq!(ua.voice_for(1), -8.5);
        // an emergency call: no effect whatever is set
        ua.calls.get_mut(&1).unwrap().sos = true;
        assert_eq!(ua.voice_for(1), 0.0);
        ua.calls.get_mut(&1).unwrap().sos = false;
        // out of range: held to an octave of adjustment and two of shift
        ua.ctl_command(fd, r#"{"cmd": "voice", "pitch": 40, "octave": 9}"#);
        assert_eq!(ua.voice, (12.0, 2));
        event_of(&mut ev, "voice");
        ua.hangup(1);
        let e = event_of(&mut ev, "voice");
        assert_eq!(e.get("octave").and_then(J::int), Some(0));
        assert_eq!(ua.voice, (0.0, 0));
    }

    /// An answered incoming call hung up here: the BYE goes to their Contact through the
    /// Record-Route set in order, From = our tag (the To tag of our 200), To = their From
    #[test]
    fn hangup_incoming_sends_bye() {
        let (mut ua, mut net, mut ev) = harness("bye");
        let mut pending = vec![];
        let inv = invite("c1", "+15550003333").replacen("Contact:", "Record-Route: <sip:[::2]:5060;lr>, <sip:scscf.x;lr>\r\nRecord-Route: <sip:pcscf.x;lr>\r\nContact:", 1);
        network(&mut ua, &inv);
        read_msg(&mut net, &mut pending); // 100
        let ringing = read_msg(&mut net, &mut pending);
        assert_eq!(call_event(&mut ev), (1, "incoming".into()));
        ua.answer(1);
        let ok = read_msg(&mut net, &mut pending);
        assert_eq!(ok.status, Some(200));
        network(&mut ua, "ACK sip:u@x SIP/2.0\r\nVia: SIP/2.0/TCP [::1]:5060;branch=z9hG4bKa\r\nFrom: <tel:+15550003333>;tag=tc1\r\nTo: <sip:u@x>;tag=x\r\nCall-ID: c1\r\nCSeq: 1 ACK\r\nContent-Length: 0\r\n\r\n");
        ua.hangup(1);
        let bye = read_msg(&mut net, &mut pending);
        assert!(bye.first.starts_with("BYE sip:[::1]:5060 "), "{}", bye.first);
        assert_eq!(bye.get("route"), Some("<sip:[::2]:5060;lr>, <sip:scscf.x;lr>, <sip:pcscf.x;lr>"));
        let ltag = params(ok.get("to").unwrap()).get("tag").cloned().unwrap();
        assert_eq!(params(bye.get("from").unwrap()).get("tag"), Some(&ltag));
        assert_eq!(params(ringing.get("to").unwrap()).get("tag"), Some(&ltag));
        assert_eq!(bye.get("to"), Some("<tel:+15550003333>;tag=tc1"));
        assert_eq!(bye.get("call-id"), Some("c1"));
        assert!(bye.get("from").unwrap().starts_with("<sip:u@x>;"), "the URI they called");
        // the record stays until the BYE is answered, so the answer is seen
        assert!(ua.calls[&1].bye_at.is_some());
        network(&mut ua, &format!("SIP/2.0 200 OK\r\nVia: x\r\nFrom: {}\r\nTo: {}\r\nCall-ID: c1\r\nCSeq: 2 BYE\r\nContent-Length: 0\r\n\r\n", bye.get("from").unwrap(), bye.get("to").unwrap()));
        assert!(ua.calls[&1].bye_at.is_none());
    }

    /// Two calls merged: an INVITE to the conference factory, then (answered) a REFER to it for
    /// each call, one after the other, naming our dialog with that party in Replaces
    #[test]
    fn merge_into_conference() {
        let (mut ua, mut net, _ev) = harness("conf");
        let mut pending = vec![];
        let answer = "v=0\r\no=- 1 2 IN IP6 ::1\r\ns=-\r\nc=IN IP6 ::1\r\nt=0 0\r\nm=audio 5000 RTP/AVP 104\r\na=rtpmap:104 AMR-WB/16000/1\r\na=sendrecv\r\n";
        network(&mut ua, &invite("a1", "+15550001111"));
        read_msg(&mut net, &mut pending); // 100
        read_msg(&mut net, &mut pending); // 180
        ua.answer(1);
        read_msg(&mut net, &mut pending); // 200 for a1
        network(&mut ua, &invite("b2", "+15550002222"));
        read_msg(&mut net, &mut pending); // 100
        read_msg(&mut net, &mut pending); // 180 (waiting)
        ua.answer(2);
        read_msg(&mut net, &mut pending); // re-INVITE: a1 on hold
        read_msg(&mut net, &mut pending); // 200 for b2
        // the tags the network chose on each dialog
        ua.calls.get_mut(&1).unwrap().remote_tag = Some("ta1".into());
        ua.calls.get_mut(&2).unwrap().remote_tag = Some("tb2".into());
        ua.calls.get_mut(&1).unwrap().reinvite = false;
        // the network's ACKs: both established
        ua.calls.get_mut(&1).unwrap().final_invite = true;
        ua.calls.get_mut(&2).unwrap().final_invite = true;
        ua.merge();
        let mut inv = read_msg(&mut net, &mut pending);
        while !inv.first.contains("conf-factory") {
            inv = read_msg(&mut net, &mut pending); // b2 goes on hold first
        }
        assert!(inv.first.starts_with("INVITE sip:mmtel@conf-factory."), "{}", inv.first);
        let cf = *ua.by_call_id.get(inv.get("call-id").unwrap()).unwrap();
        assert!(ua.calls[&cf].conference && ua.calls[&cf].conf_queue == vec![1, 2] || ua.calls[&cf].conf_queue == vec![2, 1]);
        let cseq = inv.get("cseq").unwrap().split_whitespace().next().unwrap().to_string();
        let ok = format!(
            "SIP/2.0 200 OK\r\nVia: x\r\nFrom: {}\r\nTo: <sip:mmtel@conf-factory.x>;tag=tf\r\nCall-ID: {}\r\nCSeq: {cseq} INVITE\r\nContact: <sip:conf1@focus.example;transport=tcp>;isfocus\r\nContent-Type: application/sdp\r\n",
            inv.get("from").unwrap(),
            inv.get("call-id").unwrap()
        );
        network(&mut ua, &with_body(&ok, answer));
        let ack = read_msg(&mut net, &mut pending);
        assert!(ack.first.starts_with("ACK sip:conf1@focus.example"), "{}", ack.first);
        let refer = read_msg(&mut net, &mut pending);
        assert!(refer.first.starts_with("REFER sip:conf1@focus.example"), "{}", refer.first);
        let first = ua.calls[&cf].conf_queue.clone();
        let rt = refer.get("refer-to").unwrap().to_string();
        let who = if first == vec![2] { (&"a1", "ta1", 1) } else { (&"b2", "tb2", 2) };
        let ltag = ua.calls[&who.2].local_tag.clone();
        assert!(rt.starts_with("<sip:+1555000") && rt.contains(";user=phone?Replaces="), "{rt}");
        assert!(rt.contains(&format!("Replaces={}%3Bto-tag%3D{}%3Bfrom-tag%3D{ltag}>", who.0, who.1)), "{rt}");
        // accepted: the next one goes
        let rcseq = refer.get("cseq").unwrap().split_whitespace().next().unwrap().to_string();
        network(&mut ua, &format!("SIP/2.0 202 Accepted\r\nVia: x\r\nFrom: {}\r\nTo: {}\r\nCall-ID: {}\r\nCSeq: {rcseq} REFER\r\nContent-Length: 0\r\n\r\n", refer.get("from").unwrap(), refer.get("to").unwrap(), refer.get("call-id").unwrap()));
        let refer2 = read_msg(&mut net, &mut pending);
        assert!(refer2.first.starts_with("REFER ") && refer2.get("refer-to") != refer.get("refer-to"));
        assert!(ua.calls[&cf].conf_queue.is_empty());
        for c in ua.calls.values_mut() {
            if let Some(m) = c.media.as_mut() {
                m.stop();
            }
        }
    }

    /// The emergency instance without a registration: an INVITE to the service URN, no
    /// sec-agree, no service or identity asked for, the position by value, a sos Contact
    #[test]
    fn unregistered_emergency_invite() {
        let (mut ua, mut net, _ev) = harness("sos");
        ua.emergency = true;
        ua.registered = false;
        ua.sos_unregistered = true;
        ua.server = None;
        ua.location = Some(crate::loc::Fix { lat: 1.0, lon: 2.0, radius_m: 30.0, time: String::new(), method: "GPS".into() });
        std::fs::write(crate::modem::EMERGENCY_LIST, "").ok(); // no network list: 911 by rule
        ua.dial("911");
        let mut pending = vec![];
        let inv = read_msg(&mut net, &mut pending);
        assert!(inv.first.starts_with("INVITE urn:service:sos SIP/2.0"), "{}", inv.first);
        assert!(inv.get("to").unwrap().contains("urn:service:sos"));
        assert!(inv.get("from").unwrap().contains("anonymous@anonymous.invalid"));
        assert!(inv.get("require").is_none() && inv.get("security-verify").is_none());
        assert!(inv.get("p-preferred-service").is_none() && inv.get("p-preferred-identity").is_none());
        assert!(inv.get("contact").unwrap().contains(";sos>"));
        assert_eq!(inv.get("geolocation"), Some("<cid:loc@titanpocket>"));
        assert!(inv.get("content-type").unwrap().starts_with("multipart/mixed;boundary="));
        let body = String::from_utf8_lossy(&inv.body);
        assert!(body.contains("application/sdp") && body.contains("application/pidf+xml") && body.contains("<gml:pos>"));
        assert!(ua.calls[&1].sos);
    }

    #[test]
    fn message_summary() {
        let b = "Messages-Waiting: yes\r\nMessage-Account: sip:voicemail@ims.example.org\r\nVoice-Message: 2/8 (0/1)\r\n";
        let s = parse_message_summary(b);
        assert!(s.waiting);
        assert_eq!((s.new, s.old), (2, 8));
        assert_eq!(s.account.as_deref(), Some("sip:voicemail@ims.example.org"));
        assert_eq!(parse_message_summary("Messages-Waiting: no\r\n"), MessageSummary::default());
    }

    #[test]
    fn ussi_menu_session() {
        let (mut ua, mut net, mut ev) = harness("menu");
        let mut pending = vec![];
        ua.ussd_start("*#100#");
        let inv = read_msg(&mut net, &mut pending);
        assert_eq!(inv.first, "INVITE sip:*%23100%23;phone-context=ims.mnc001.mcc001.3gppnetwork.org@ims.mnc001.mcc001.3gppnetwork.org;user=dialstring SIP/2.0");
        assert_eq!(inv.get("recv-info"), Some("g.3gpp.ussd"));
        assert!(inv.get("content-type").unwrap().starts_with("multipart/mixed;boundary="));
        assert!(inv.get("accept").unwrap().contains("application/vnd.3gpp.ussd+xml"));
        assert_eq!(ussd::parse(&inv).unwrap().text.as_deref(), Some("*#100#"));
        assert!(String::from_utf8_lossy(&inv.body).contains("m=audio 0 "));
        assert_eq!(str_field(&read_event(&mut ev), "state"), "sent");

        let cid = ua.ussd.unwrap();
        let (call_id, ltag) = (ua.calls[&cid].call_id.clone(), ua.calls[&cid].local_tag.clone());
        let to_us = format!("<sip:u@ims.mnc001.mcc001.3gppnetwork.org>;tag={ltag}");
        let them = "<sip:*%23100%23;phone-context=ims.mnc001.mcc001.3gppnetwork.org@ims.mnc001.mcc001.3gppnetwork.org;user=dialstring>";
        network(&mut ua, &format!(
            "SIP/2.0 200 OK\r\nVia: SIP/2.0/TCP [::1]:4;branch=z9hG4bK1\r\nFrom: {to_us}\r\nTo: {them};tag=as1\r\nCall-ID: {call_id}\r\n\
             CSeq: 1 INVITE\r\nContact: <sip:ussi@[::1]:5070>\r\nRecord-Route: <sip:scscf.test;lr>\r\nRecv-Info: g.3gpp.ussd\r\nContent-Length: 0\r\n\r\n"));
        let ack = read_msg(&mut net, &mut pending);
        assert_eq!(ack.first, "ACK sip:ussi@[::1]:5070 SIP/2.0");
        assert_eq!(ack.get("cseq"), Some("1 ACK"));
        assert_eq!(ack.get("route"), Some("<sip:scscf.test;lr>"));

        // the network asks
        let xml = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n<ussd-data><language>en</language><ussd-string>1 Balance&#10;2 Data</ussd-string><anyExt><UnstructuredSS-Request/></anyExt></ussd-data>";
        network(&mut ua, &with_body(&format!(
            "INFO sip:u@[::1]:4 SIP/2.0\r\nVia: SIP/2.0/TCP [::1]:5070;branch=z9hG4bK2\r\nFrom: {them};tag=as1\r\nTo: {to_us}\r\nCall-ID: {call_id}\r\n\
             CSeq: 7 INFO\r\nInfo-Package: g.3gpp.ussd\r\nContent-Type: application/vnd.3gpp.ussd+xml\r\nContent-Disposition: Info-Package\r\n"), xml));
        let ok = read_msg(&mut net, &mut pending);
        assert_eq!((ok.status, ok.get("cseq")), (Some(200), Some("7 INFO")));
        let e = read_event(&mut ev);
        assert_eq!((str_field(&e, "state").as_str(), str_field(&e, "text").as_str()), ("request", "1 Balance\n2 Data"));

        // our answer
        ua.ussd_reply("1");
        let info = read_msg(&mut net, &mut pending);
        assert_eq!(info.first, "INFO sip:ussi@[::1]:5070 SIP/2.0");
        assert_eq!(info.get("cseq"), Some("2 INFO"));
        assert_eq!(info.get("info-package"), Some("g.3gpp.ussd"));
        assert_eq!(info.get("content-disposition"), Some("Info-Package"));
        assert_eq!(ussd::parse(&info).unwrap().text.as_deref(), Some("1"));
        assert_eq!(str_field(&read_event(&mut ev), "state"), "sent");
        network(&mut ua, &format!("SIP/2.0 200 OK\r\nVia: x\r\nFrom: {to_us}\r\nTo: {them};tag=as1\r\nCall-ID: {call_id}\r\nCSeq: 2 INFO\r\nContent-Length: 0\r\n\r\n"));

        // the network's last word
        let xml = "<ussd-data><language>en</language><ussd-string>Balance: $5.00 &amp; 1 GB</ussd-string></ussd-data>";
        network(&mut ua, &with_body(&format!(
            "BYE sip:u@[::1]:4 SIP/2.0\r\nVia: SIP/2.0/TCP [::1]:5070;branch=z9hG4bK3\r\nFrom: {them};tag=as1\r\nTo: {to_us}\r\nCall-ID: {call_id}\r\n\
             CSeq: 8 BYE\r\nContent-Type: application/vnd.3gpp.ussd+xml\r\n"), xml));
        let ok = read_msg(&mut net, &mut pending);
        assert_eq!((ok.status, ok.get("cseq")), (Some(200), Some("8 BYE")));
        let e = read_event(&mut ev);
        assert_eq!((str_field(&e, "state").as_str(), str_field(&e, "text").as_str()), ("done", "Balance: $5.00 & 1 GB"));
        assert!(ua.ussd.is_none());
        assert!(ua.calls.values().all(|c| c.state == "ended"));

        // an error with the network's own words: the words are shown
        ua.ussd_start("#225#");
        read_msg(&mut net, &mut pending);
        read_event(&mut ev);
        let call_id = ua.calls[&ua.ussd.unwrap()].call_id.clone();
        let xml = "<ussd-data><language>en</language><ussd-string>Service not available</ussd-string><error-code>1</error-code></ussd-data>";
        network(&mut ua, &with_body(&format!(
            "BYE sip:u@[::1]:4 SIP/2.0\r\nVia: SIP/2.0/TCP [::1]:5070;branch=z9hG4bK4\r\nFrom: <x>;tag=as2\r\nTo: <y>;tag=z\r\nCall-ID: {call_id}\r\n\
             CSeq: 9 BYE\r\nContent-Type: application/vnd.3gpp.ussd+xml\r\n"), xml));
        read_msg(&mut net, &mut pending);
        let e = read_event(&mut ev);
        assert_eq!((str_field(&e, "state").as_str(), str_field(&e, "text").as_str()), ("failed", "Service not available"));
    }

    #[test]
    fn ussi_refused_and_cancelled() {
        let (mut ua, mut net, mut ev) = harness("refused");
        let mut pending = vec![];
        ua.ussd_start("#225#");
        read_msg(&mut net, &mut pending);
        read_event(&mut ev);
        let call_id = ua.calls[&ua.ussd.unwrap()].call_id.clone();
        network(&mut ua, &format!("SIP/2.0 404 Not Found\r\nVia: x\r\nFrom: <a>;tag=1\r\nTo: <b>;tag=2\r\nCall-ID: {call_id}\r\nCSeq: 1 INVITE\r\nContent-Length: 0\r\n\r\n"));
        let ack = read_msg(&mut net, &mut pending);
        assert_eq!((ack.method(), ack.get("cseq")), ("ACK", Some("1 ACK")));
        let e = read_event(&mut ev);
        assert_eq!(str_field(&e, "state"), "failed");
        assert!(str_field(&e, "text").contains("no USSD over IMS"));
        assert!(ua.ussd.is_none());

        // cancelled before an answer, and a second code replacing a first
        ua.ussd_start("*1#");
        read_msg(&mut net, &mut pending);
        read_event(&mut ev);
        ua.ussd_start("*2#");
        let cancel = read_msg(&mut net, &mut pending);
        assert_eq!((cancel.method(), cancel.get("cseq")), ("CANCEL", Some("1 CANCEL")));
        assert_eq!(str_field(&read_event(&mut ev), "state"), "ended");
        let inv = read_msg(&mut net, &mut pending);
        assert_eq!(ussd::parse(&inv).unwrap().text.as_deref(), Some("*2#"));
        read_event(&mut ev);
        ua.ussd_cancel(None);
        assert_eq!(read_msg(&mut net, &mut pending).method(), "CANCEL");
        assert_eq!(str_field(&read_event(&mut ev), "state"), "ended");

        // not a code, an answer with no question
        ua.ussd_start("12345");
        assert_eq!(str_field(&read_event(&mut ev), "state"), "failed");
        ua.ussd_reply("1");
        assert_eq!(str_field(&read_event(&mut ev), "state"), "failed");
        // a USSD session is not a call
        ua.ussd_start("*3#");
        read_msg(&mut net, &mut pending);
        read_event(&mut ev);
        assert!(!ua.calls.values().any(|c| c.state != "ended" && !c.ussd));
    }

    #[test]
    fn reg_event_ours_or_not() {
        let me: std::net::Ipv6Addr = "2001:db8::5".parse().unwrap();
        let doc = |reg: &str, c1: &str, c2: &str| {
            format!(
                "<reginfo><registration aor=\"sip:u@x\" id=\"r\" state=\"{reg}\">\
                 <contact id=\"1\" state=\"{c1}\" event=\"unregistered\"><uri>sip:u@[2001:db8::5]:6100</uri></contact>\
                 <contact id=\"2\" state=\"{c2}\" event=\"registered\"><uri>sip:u@[2001:db8:0::5]:6200;transport=tcp</uri></contact>\
                 </registration></reginfo>"
            )
        };
        // an earlier run's contact (port 6100) terminated, ours (6200) active: carry on
        assert!(!reg_ended(&doc("active", "terminated", "active"), me, 6200));
        // ours terminated, or the whole registration
        assert!(reg_ended(&doc("active", "active", "terminated"), me, 6200));
        assert!(reg_ended(&doc("terminated", "terminated", "terminated"), me, 6200));
    }
}
