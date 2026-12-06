//! Hybrid (caBLE v2): a passkey on a phone (an iPhone's iCloud Keychain, an Android phone's),
//! reached by a QR code, as Chrome and Safari offer it. From Chromium's device/fido/cable
//! (v2_handshake, noise, fido_tunnel_device), read 2026-11-24:
//!
//! 1. We show a QR code: "FIDO:/" and the digits of a CBOR map holding a fresh P-256 identity
//!    public key (compressed), a 16-byte secret, the domain count, the time, and "mc"/"ga".
//! 2. The phone scans it and advertises over Bluetooth LE: 20 bytes of service data (UUID
//!    0xFFF9, or Google's 0xFDE2), an AES block and a 4-byte HMAC tag under keys derived from
//!    the secret. Only a phone that saw the QR can make one; hearing it proves it is near.
//! 3. The decrypted advert names a tunnel server and a routing ID; we connect to
//!    wss://<server>/cable/connect/<routing>/<tunnel id> and run Noise KNpsk0 with the phone
//!    (the PSK from the secret and the advert), then CTAP 2 inside it. The server sees only
//!    ciphertext.

use crate::ctap::{self, Info};
use aes::cipher::{BlockDecrypt, KeyInit};
use aes_gcm::aead::{Aead, Payload};
use ciborium::value::Value;
use hmac::Mac;
use p256::elliptic_curve::sec1::ToEncodedPoint;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tungstenite::{Message, WebSocket, client::IntoClientRequest, stream::MaybeTlsStream};

/// tunnel servers by assigned ID (Google's, Apple's)
pub const ASSIGNED_DOMAINS: [&str; 2] = ["cable.ua5v.com", "cable.auth.com"];
/// the WebSocket subprotocol (Chromium's kCableWebSocketProtocol)
pub const SUBPROTOCOL: &str = "fido.cable";
const UUID_FIDO: &str = "0000fff9-0000-1000-8000-00805f9b34fb";
const UUID_GOOGLE: &str = "0000fde2-0000-1000-8000-00805f9b34fb";
const KIND_EID_KEY: u32 = 1;
const KIND_TUNNEL_ID: u32 = 2;
const KIND_PSK: u32 = 3;

/// HKDF-SHA256: secret as the key material, the nonce as salt, the kind (u32, little-endian)
/// as info
pub fn derive(secret: &[u8], salt: &[u8], kind: u32, n: usize) -> Vec<u8> {
    let hk = hkdf::Hkdf::<Sha256>::new(Some(salt), secret);
    let mut out = vec![0u8; n];
    hk.expand(&kind.to_le_bytes(), &mut out).expect("HKDF length");
    out
}

/// bytes as QR digits: 7-byte chunks as little-endian numbers, 17 digits each; a last partial
/// chunk of n bytes in 3, 5, 8, 10, 13 or 15 digits
pub fn digits(b: &[u8]) -> String {
    const WIDTHS: [usize; 7] = [0, 3, 5, 8, 10, 13, 15];
    let mut out = String::new();
    for c in b.chunks(7) {
        let mut v = [0u8; 8];
        v[..c.len()].copy_from_slice(c);
        let w = if c.len() == 7 { 17 } else { WIDTHS[c.len()] };
        out += &format!("{:0w$}", u64::from_le_bytes(v), w = w);
    }
    out
}

/// the QR code's text for a request ("mc" create, "ga" get)
pub fn qr_text(identity: &p256::PublicKey, secret: &[u8; 16], kind: &str, now: u64) -> String {
    let point = identity.to_encoded_point(true);
    let map = ctap::imap(vec![
        (0, Value::Bytes(point.as_bytes().to_vec())),
        (1, Value::Bytes(secret.to_vec())),
        (2, ctap::int(ASSIGNED_DOMAINS.len() as i64)),
        (3, ctap::int(now as i64)),
        (4, Value::Bool(false)), // no linking: nothing is kept between sign-ins
        (5, ctap::text(kind)),
    ]);
    let mut cbor = Vec::new();
    ciborium::into_writer(&map, &mut cbor).expect("CBOR into a Vec");
    format!("FIDO:/{}", digits(&cbor))
}

/// a tunnel server's domain from its ID: 0 and 1 assigned, 2..255 invalid, others hashed
pub fn domain(id: u16) -> Option<String> {
    if (id as usize) < ASSIGNED_DOMAINS.len() {
        return Some(ASSIGNED_DOMAINS[id as usize].to_string());
    }
    if id < 256 {
        return None;
    }
    let mut buf = b"caBLEv2 tunnel server domain".to_vec();
    buf.extend_from_slice(&id.to_le_bytes());
    buf.push(0);
    let d = Sha256::digest(&buf);
    let mut r = u64::from_le_bytes(d[..8].try_into().unwrap());
    let tld = ["com", "org", "net", "info"][(r & 3) as usize];
    r >>= 2;
    let alphabet = b"abcdefghijklmnopqrstuvwxyz234567";
    let mut label = String::new();
    while r != 0 {
        label.push(alphabet[(r & 31) as usize] as char);
        r >>= 5;
    }
    Some(format!("cable.{label}.{tld}"))
}

/// an advert, checked and decrypted with the EID key (32 bytes AES, 32 bytes HMAC): its
/// 16-byte plaintext (reserved 0, nonce 10, routing ID 3, domain ID u16 little-endian)
pub fn decrypt_advert(eid_key: &[u8], advert: &[u8]) -> Option<[u8; 16]> {
    if advert.len() != 20 || eid_key.len() != 64 {
        return None;
    }
    let mut m = <hmac::Hmac<Sha256> as Mac>::new_from_slice(&eid_key[32..]).ok()?;
    m.update(&advert[..16]);
    m.verify_truncated_left(&advert[16..20]).ok()?;
    let cipher = aes::Aes256::new_from_slice(&eid_key[..32]).ok()?;
    let mut block = aes::Block::clone_from_slice(&advert[..16]);
    cipher.decrypt_block(&mut block);
    let pt: [u8; 16] = block.into();
    if pt[0] != 0 {
        return None;
    }
    domain(u16::from_le_bytes([pt[14], pt[15]]))?;
    Some(pt)
}

/// why an advert isn't ours, for the log (no bytes of it)
fn advert_reason(eid_key: &[u8], advert: &[u8]) -> &'static str {
    if advert.len() != 20 {
        return "length";
    }
    let mut m = <hmac::Hmac<Sha256> as Mac>::new_from_slice(&eid_key[32..]).unwrap();
    m.update(&advert[..16]);
    if m.verify_truncated_left(&advert[16..20]).is_err() {
        return "tag (another session's, or a key mismatch)";
    }
    let cipher = aes::Aes256::new_from_slice(&eid_key[..32]).unwrap();
    let mut block = aes::Block::clone_from_slice(&advert[..16]);
    cipher.decrypt_block(&mut block);
    if block[0] != 0 {
        return "reserved byte";
    }
    if domain(u16::from_le_bytes([block[14], block[15]])).is_none() {
        return "unknown tunnel server";
    }
    "ours"
}

/// the FIDO service data in BlueZ's device list (its cache included)
fn fido_adverts(om: &zbus::blocking::Proxy) -> Result<Vec<Vec<u8>>, String> {
    let objs: Objects = om.call("GetManagedObjects", &()).map_err(|e| format!("BlueZ: {e}"))?;
    let mut out = Vec::new();
    for ifaces in objs.values() {
        let Some(sd) = ifaces.get("org.bluez.Device1").and_then(|p| p.get("ServiceData")) else { continue };
        let Ok(Ok(sd)) = sd.try_clone().map(HashMap::<String, zvariant::OwnedValue>::try_from) else { continue };
        for uuid in [UUID_GOOGLE, UUID_FIDO] {
            if let Some(Ok(Ok(bytes))) = sd.get(uuid).map(|v| v.try_clone().map(Vec::<u8>::try_from)) {
                out.push(bytes);
            }
        }
    }
    Ok(out)
}

// ---- Noise (KNpsk0, P-256, AES-GCM, SHA-256) ----

struct Noise {
    ck: [u8; 32],
    h: [u8; 32],
    k: [u8; 32],
    n: u32,
}

impl Noise {
    fn new(name: &[u8]) -> Noise {
        let mut ck = [0u8; 32];
        ck[..name.len()].copy_from_slice(name);
        Noise { ck, h: ck, k: [0; 32], n: 0 }
    }

    fn mix_hash(&mut self, d: &[u8]) {
        let mut s = Sha256::new();
        s.update(self.h);
        s.update(d);
        self.h = s.finalize().into();
    }

    fn hkdf(&self, ikm: &[u8], n: usize) -> Vec<u8> {
        let mut out = vec![0u8; n];
        hkdf::Hkdf::<Sha256>::new(Some(&self.ck), ikm).expand(&[], &mut out).expect("HKDF length");
        out
    }

    fn mix_key(&mut self, ikm: &[u8]) {
        let o = self.hkdf(ikm, 64);
        self.ck.copy_from_slice(&o[..32]);
        self.k.copy_from_slice(&o[32..]);
        self.n = 0;
    }

    fn mix_key_and_hash(&mut self, ikm: &[u8]) {
        let o = self.hkdf(ikm, 96);
        self.ck.copy_from_slice(&o[..32]);
        self.mix_hash(&o[32..64]);
        self.k.copy_from_slice(&o[64..]);
        self.n = 0;
    }

    fn nonce(&self) -> [u8; 12] {
        let mut x = [0u8; 12];
        x[..4].copy_from_slice(&self.n.to_be_bytes());
        x
    }

    fn encrypt_and_hash(&mut self, pt: &[u8]) -> Vec<u8> {
        let g = aes_gcm::Aes256Gcm::new_from_slice(&self.k).unwrap();
        let ct = g.encrypt(&self.nonce().into(), Payload { msg: pt, aad: &self.h }).expect("AES-GCM");
        self.n += 1;
        self.mix_hash(&ct);
        ct
    }

    fn decrypt_and_hash(&mut self, ct: &[u8]) -> Option<Vec<u8>> {
        let g = aes_gcm::Aes256Gcm::new_from_slice(&self.k).unwrap();
        let pt = g.decrypt(&self.nonce().into(), Payload { msg: ct, aad: &self.h }).ok()?;
        self.n += 1;
        self.mix_hash(ct);
        Some(pt)
    }

    fn split(&self) -> ([u8; 32], [u8; 32]) {
        let o = self.hkdf(&[], 64);
        (o[..32].try_into().unwrap(), o[32..].try_into().unwrap())
    }
}

const PROTOCOL_NAME: &[u8] = b"Noise_KNpsk0_P256_AESGCM_SHA256";

fn uncompressed(k: &p256::PublicKey) -> Vec<u8> {
    k.to_encoded_point(false).as_bytes().to_vec()
}

fn dh(secret: &p256::SecretKey, peer: &p256::PublicKey) -> Vec<u8> {
    p256::ecdh::diffie_hellman(secret.to_nonzero_scalar(), peer.as_affine()).raw_secret_bytes().to_vec()
}

/// the initiator's half of KNpsk0: its first message, and the state to finish with
fn handshake_start(identity: &p256::SecretKey, psk: &[u8]) -> (Noise, p256::SecretKey, Vec<u8>) {
    let mut ns = Noise::new(PROTOCOL_NAME);
    ns.mix_hash(&[1]); // the KNpsk0 prologue
    ns.mix_hash(&uncompressed(&identity.public_key()));
    ns.mix_key_and_hash(psk);
    let e = p256::SecretKey::random(&mut rand_core::OsRng);
    let e_pub = uncompressed(&e.public_key());
    ns.mix_hash(&e_pub);
    ns.mix_key(&e_pub);
    let tag = ns.encrypt_and_hash(&[]);
    let mut msg = e_pub;
    msg.extend(tag);
    (ns, e, msg)
}

/// the responder's answer (81 bytes): the traffic keys (write, read)
fn handshake_finish(mut ns: Noise, identity: &p256::SecretKey, e: &p256::SecretKey, resp: &[u8]) -> Option<([u8; 32], [u8; 32])> {
    if resp.len() != 65 + 16 {
        return None;
    }
    let re = p256::PublicKey::from_sec1_bytes(&resp[..65]).ok()?;
    ns.mix_hash(&resp[..65]);
    ns.mix_key(&resp[..65]);
    ns.mix_key(&dh(e, &re));
    ns.mix_key(&dh(identity, &re));
    if !ns.decrypt_and_hash(&resp[65..])?.is_empty() {
        return None;
    }
    Some(ns.split())
}

/// the messages after the handshake: AES-256-GCM, a counter per direction (nonce: 8 zero bytes
/// and the counter, big-endian), padded to 32 bytes with the pad length in the last byte
struct Crypter {
    write: [u8; 32],
    read: [u8; 32],
    wn: u32,
    rn: u32,
}

impl Crypter {
    fn nonce(n: u32) -> [u8; 12] {
        let mut x = [0u8; 12];
        x[8..].copy_from_slice(&n.to_be_bytes());
        x
    }

    fn seal(&mut self, msg: &[u8]) -> Vec<u8> {
        let padded = (msg.len() + 1).div_ceil(32) * 32;
        let pad = padded - msg.len() - 1;
        let mut buf = msg.to_vec();
        buf.resize(padded - 1, 0);
        buf.push(pad as u8);
        let g = aes_gcm::Aes256Gcm::new_from_slice(&self.write).unwrap();
        let ct = g.encrypt(&Self::nonce(self.wn).into(), buf.as_slice()).expect("AES-GCM");
        self.wn += 1;
        ct
    }

    fn open(&mut self, ct: &[u8]) -> Option<Vec<u8>> {
        let g = aes_gcm::Aes256Gcm::new_from_slice(&self.read).unwrap();
        let mut pt = g.decrypt(&Self::nonce(self.rn).into(), ct).ok()?;
        self.rn += 1;
        let pad = *pt.last()? as usize;
        if pad + 1 > pt.len() {
            return None;
        }
        pt.truncate(pt.len() - pad - 1);
        Some(pt)
    }
}

// ---- Bluetooth: the phone's advert ----

type Objects = HashMap<zvariant::OwnedObjectPath, HashMap<String, HashMap<String, zvariant::OwnedValue>>>;

/// Bluetooth is there and powered (else why not, for the card)
pub fn bluetooth_on() -> Result<(), String> {
    let conn = zbus::blocking::Connection::system().map_err(|e| format!("D-Bus: {e}"))?;
    let adapter = zbus::blocking::Proxy::new(&conn, "org.bluez", "/org/bluez/hci0", "org.bluez.Adapter1").map_err(|_| "Bluetooth is off".to_string())?;
    match adapter.get_property::<bool>("Powered") {
        Ok(true) => Ok(()),
        _ => Err("Bluetooth is off, so phones can't be used".into()),
    }
}

/// listen for an advert our EID key opens; its plaintext
fn scan(eid_key: &[u8], stop: &dyn Fn() -> bool, deadline: Instant) -> Result<[u8; 16], String> {
    let conn = zbus::blocking::Connection::system().map_err(|e| format!("D-Bus: {e}"))?;
    let adapter = zbus::blocking::Proxy::new(&conn, "org.bluez", "/org/bluez/hci0", "org.bluez.Adapter1").map_err(|e| format!("BlueZ: {e}"))?;
    let powered: bool = adapter.get_property("Powered").map_err(|_| "no Bluetooth adapter".to_string())?;
    if !powered {
        return Err("Bluetooth is off: turn it on to use a phone".into());
    }
    let mut filter: HashMap<&str, zvariant::Value> = HashMap::new();
    filter.insert("Transport", "le".into());
    filter.insert("DuplicateData", true.into());
    // no UUID filter: BlueZ matches it against a device's advertised service list, and a
    // phone's hybrid advert carries the UUID only as its service data's label
    adapter.call_method("SetDiscoveryFilter", &(filter,)).map_err(|e| format!("BlueZ filter: {e}"))?;
    adapter.call_method("StartDiscovery", &()).map_err(|e| format!("BlueZ scan: {e}"))?;
    let om = zbus::blocking::Proxy::new(&conn, "org.bluez", "/", "org.freedesktop.DBus.ObjectManager").map_err(|e| e.to_string())?;
    // what BlueZ already had cached is an older session's: not looked at again
    let mut seen: HashSet<Vec<u8>> = fido_adverts(&om).unwrap_or_default().into_iter().collect();
    eprintln!("titan-webauthn: hybrid scan: {} FIDO adverts already cached (ignored)", seen.len());
    let mut fresh = 0usize;
    let started = Instant::now();
    let mut reported = Instant::now();
    let result = loop {
        if reported.elapsed() > Duration::from_secs(5) {
            eprintln!("titan-webauthn: hybrid scan {} s: {fresh} new FIDO adverts, none ours yet", started.elapsed().as_secs());
            reported = Instant::now();
        }
        if stop() {
            break Err("cancelled".to_string());
        }
        if Instant::now() > deadline {
            break Err("no phone answered in time".to_string());
        }
        let adverts = match fido_adverts(&om) {
            Ok(a) => a,
            Err(e) => break Err(e),
        };
        let mut found = None;
        for bytes in adverts {
            if !seen.insert(bytes.clone()) {
                continue;
            }
            fresh += 1;
            let why = advert_reason(eid_key, &bytes);
            eprintln!("titan-webauthn: a new FIDO advert ({} bytes, {} s after the QR): {why}", bytes.len(), started.elapsed().as_secs());
            if let Some(pt) = decrypt_advert(eid_key, &bytes) {
                found = Some(pt);
            }
        }
        if let Some(pt) = found {
            break Ok(pt);
        }
        std::thread::sleep(Duration::from_millis(250));
    };
    let _ = adapter.call_method("StopDiscovery", &());
    result
}

// ---- the tunnel ----

fn tls_config() -> Arc<rustls::ClientConfig> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    Arc::new(rustls::ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions().expect("TLS versions").with_root_certificates(roots).with_no_client_auth())
}

fn hex_upper(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect()
}

type Ws = WebSocket<MaybeTlsStream<TcpStream>>;

fn ws_connect(domain: &str, routing: &[u8], tunnel_id: &[u8]) -> Result<Ws, String> {
    let url = format!("wss://{domain}/cable/connect/{}/{}", hex_upper(routing), hex_upper(tunnel_id));
    let mut req = url.into_client_request().map_err(|e| e.to_string())?;
    req.headers_mut().insert("Sec-WebSocket-Protocol", SUBPROTOCOL.parse().unwrap());
    let addr = (domain, 443).to_socket_addrs().map_err(|e| format!("{domain}: {e}"))?.next().ok_or("no address")?;
    let tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(10)).map_err(|e| format!("{domain}: {e}"))?;
    tcp.set_read_timeout(Some(Duration::from_millis(250))).ok();
    let (ws, _) = tungstenite::client_tls_with_config(req, tcp, None, Some(tungstenite::Connector::Rustls(tls_config()))).map_err(|e| format!("tunnel: {e}"))?;
    Ok(ws)
}

/// the next binary message
fn ws_recv(ws: &mut Ws, stop: &dyn Fn() -> bool, deadline: Instant) -> Result<Vec<u8>, String> {
    loop {
        if stop() {
            return Err("cancelled".into());
        }
        if Instant::now() > deadline {
            return Err("the phone stopped answering".into());
        }
        match ws.read() {
            Ok(Message::Binary(b)) => return Ok(b.to_vec()),
            Ok(Message::Close(_)) => return Err("the phone closed the connection".into()),
            Ok(_) => {}
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(e) => return Err(format!("tunnel: {e}")),
        }
    }
}

/// a phone at the other end of the tunnel: an authenticator
pub struct Tunnel {
    ws: Ws,
    c: Crypter,
    /// 1: messages carry a type byte; 0: the old framing
    revision: u8,
    /// its getInfo (answered here, as Chromium does)
    info: Vec<u8>,
}

impl Tunnel {
    pub fn info(&self) -> Info {
        ctap::decode(&[&[0u8][..], &self.info].concat()).map(|v| Info::parse(&v)).unwrap_or_default()
    }

    /// a CTAP 2 request (command byte and CBOR): the answer, or a CTAP status on failure
    pub fn call(&mut self, req: &[u8], cancel: &AtomicBool) -> Result<Value, u8> {
        if req == [ctap::GET_INFO] {
            return ctap::decode(&[&[0u8][..], &self.info].concat());
        }
        let msg = if self.revision >= 1 { [&[1u8][..], req].concat() } else { req.to_vec() };
        let ct = self.c.seal(&msg);
        self.ws.send(Message::Binary(ct.into())).map_err(|_| 0x7F)?;
        let deadline = Instant::now() + Duration::from_secs(180);
        loop {
            let stop = || cancel.load(Ordering::SeqCst);
            let frame = match ws_recv(&mut self.ws, &stop, deadline) {
                Ok(f) => f,
                Err(_) if cancel.load(Ordering::SeqCst) => return Err(ctap::status::KEEPALIVE_CANCEL),
                Err(_) => return Err(ctap::status::USER_ACTION_TIMEOUT),
            };
            let pt = self.c.open(&frame).ok_or(0x7Fu8)?;
            if self.revision == 0 {
                return ctap::decode(&pt);
            }
            match pt.first() {
                Some(1) | Some(3) => return ctap::decode(&pt[1..]),
                Some(2) => continue, // an update (linking info): not kept
                _ => return Err(0x7F), // shutdown, or nonsense
            }
        }
    }
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        if self.revision >= 1 {
            let ct = self.c.seal(&[0]);
            let _ = self.ws.send(Message::Binary(ct.into()));
        }
        let _ = self.ws.close(None);
        let _ = self.ws.flush();
    }
}

/// what hybrid shows and asks while it connects
pub trait Show {
    fn qr(&self, text: Option<&str>);
    fn status(&self, text: &str);
}

/// Show a QR code, wait for the phone's advert, open the tunnel, shake hands: the phone as an
/// authenticator. `kind`: "mc" (create) or "ga" (get).
pub fn connect(kind: &str, show: &dyn Show, stop: &dyn Fn() -> bool, timeout: Duration) -> Result<Tunnel, String> {
    let deadline = Instant::now() + timeout;
    let identity = p256::SecretKey::random(&mut rand_core::OsRng);
    let mut secret = [0u8; 16];
    rand_core::RngCore::fill_bytes(&mut rand_core::OsRng, &mut secret);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    show.qr(Some(&qr_text(&identity.public_key(), &secret, kind, now)));
    show.status("Scan the QR code with your phone's camera, then keep the phones close (Bluetooth)");
    let eid_key = derive(&secret, &[], KIND_EID_KEY, 64);
    let advert = scan(&eid_key, stop, deadline);
    show.qr(None);
    let advert = advert?;
    show.status("Connecting to your phone…");
    let routing = &advert[11..14];
    let dom = domain(u16::from_le_bytes([advert[14], advert[15]])).ok_or("unknown tunnel server")?;
    let tunnel_id = derive(&secret, &[], KIND_TUNNEL_ID, 16);
    let psk = derive(&secret, &advert, KIND_PSK, 32);
    let mut ws = ws_connect(&dom, routing, &tunnel_id)?;
    let (ns, e, first) = handshake_start(&identity, &psk);
    ws.send(Message::Binary(first.into())).map_err(|e| format!("tunnel: {e}"))?;
    // the server may signal the phone's arrival with a one-byte message first
    let resp = loop {
        let m = ws_recv(&mut ws, stop, deadline)?;
        if m.len() != 1 {
            break m;
        }
    };
    let (write, read) = handshake_finish(ns, &identity, &e, &resp).ok_or("the phone's handshake didn't check out")?;
    let mut c = Crypter { write, read, wn: 0, rn: 0 };
    let first = ws_recv(&mut ws, stop, deadline)?;
    let pt = c.open(&first).ok_or("the phone's first message didn't decrypt")?;
    let mut cur = std::io::Cursor::new(pt.as_slice());
    let v: Value = ciborium::from_reader(&mut cur).map_err(|_| "the phone's first message isn't CBOR")?;
    let revision = if cur.position() as usize == pt.len() { 1 } else { 0 };
    if let Some(f) = ctap::get(&v, 3).and_then(Value::as_array) {
        if !f.iter().any(|x| x.as_text() == Some("ctap")) {
            return Err("the phone offers no passkeys".into());
        }
    }
    let info = ctap::get(&v, 1).and_then(Value::as_bytes).cloned().ok_or("the phone sent no getInfo")?;
    show.status("Confirm on your phone");
    Ok(Tunnel { ws, c, revision, info })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qr_digits() {
        assert_eq!(digits(&[1]), "001");
        assert_eq!(digits(&[0xFF, 0xFF]), "65535");
        // a full chunk: 7 bytes little-endian, 17 digits
        assert_eq!(digits(&[1, 0, 0, 0, 0, 0, 0]), "00000000000000001");
        assert_eq!(digits(&[0xFF; 7]), format!("{:017}", (1u64 << 56) - 1));
        assert_eq!(digits(&[0; 8]).len(), 17 + 3);
        let k = p256::SecretKey::random(&mut rand_core::OsRng).public_key();
        let t = qr_text(&k, &[7; 16], "ga", 1_700_000_000);
        assert!(t.starts_with("FIDO:/") && t[6..].bytes().all(|b| b.is_ascii_digit()));
    }

    #[test]
    fn domains() {
        assert_eq!(domain(0).as_deref(), Some("cable.ua5v.com"));
        assert_eq!(domain(1).as_deref(), Some("cable.auth.com"));
        assert_eq!(domain(2), None);
        assert_eq!(domain(255), None);
        let d = domain(256).unwrap();
        assert!(d.starts_with("cable.") && ["com", "org", "net", "info"].iter().any(|t| d.ends_with(t)));
    }

    #[test]
    fn advert_round_trip() {
        let secret = [3u8; 16];
        let key = derive(&secret, &[], KIND_EID_KEY, 64);
        let mut pt = [0u8; 16];
        pt[1..11].copy_from_slice(&[9; 10]);
        pt[11..14].copy_from_slice(&[1, 2, 3]);
        pt[14..16].copy_from_slice(&1u16.to_le_bytes());
        // the phone's side: encrypt the block, tag it
        use aes::cipher::BlockEncrypt;
        let mut block = aes::Block::clone_from_slice(&pt);
        aes::Aes256::new_from_slice(&key[..32]).unwrap().encrypt_block(&mut block);
        let mut m = <hmac::Hmac<Sha256> as Mac>::new_from_slice(&key[32..]).unwrap();
        m.update(&block);
        let mut advert = block.to_vec();
        advert.extend_from_slice(&m.finalize().into_bytes()[..4]);
        assert_eq!(decrypt_advert(&key, &advert), Some(pt));
        let mut bad = advert.clone();
        bad[19] ^= 1;
        assert_eq!(decrypt_advert(&key, &bad), None);
        assert_eq!(decrypt_advert(&derive(&[4; 16], &[], KIND_EID_KEY, 64), &advert), None);
    }

    /// the responder's side of KNpsk0, to check ours against: both must reach the same keys
    #[test]
    fn knpsk0_both_sides() {
        let identity = p256::SecretKey::random(&mut rand_core::OsRng);
        let psk = [5u8; 32];
        let (ns_i, e_i, msg) = handshake_start(&identity, &psk);
        // responder: knows the initiator's static key (from the QR)
        let mut r = Noise::new(PROTOCOL_NAME);
        r.mix_hash(&[1]);
        r.mix_hash(&uncompressed(&identity.public_key()));
        r.mix_key_and_hash(&psk);
        let re_i = p256::PublicKey::from_sec1_bytes(&msg[..65]).unwrap();
        r.mix_hash(&msg[..65]);
        r.mix_key(&msg[..65]);
        assert_eq!(r.decrypt_and_hash(&msg[65..]).unwrap(), Vec::<u8>::new());
        let e_r = p256::SecretKey::random(&mut rand_core::OsRng);
        let e_r_pub = uncompressed(&e_r.public_key());
        r.mix_hash(&e_r_pub);
        r.mix_key(&e_r_pub);
        r.mix_key(&dh(&e_r, &re_i)); // ee
        r.mix_key(&dh(&e_r, &identity.public_key())); // se
        let tag = r.encrypt_and_hash(&[]);
        let mut resp = e_r_pub;
        resp.extend(tag);
        let (w_i, rd_i) = handshake_finish(ns_i, &identity, &e_i, &resp).unwrap();
        let (k1, k2) = r.split();
        assert_eq!(w_i, k1); // the initiator writes with k1, reads with k2
        assert_eq!(rd_i, k2);
        // and the messages after it
        let mut ci = Crypter { write: w_i, read: rd_i, wn: 0, rn: 0 };
        let mut cr = Crypter { write: k2, read: k1, wn: 0, rn: 0 };
        let ct = ci.seal(b"hello phone");
        assert_eq!(ct.len(), 32 + 16);
        assert_eq!(cr.open(&ct).unwrap(), b"hello phone");
        assert_eq!(ci.open(&cr.seal(&[1, 0, 0xA0])).unwrap(), vec![1, 0, 0xA0]);
    }
}
