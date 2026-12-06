//! navigator.credentials.create() and .get() for public-key credentials, done by a security key
//! (WebAuthn Level 2 §5.1.3 and §5.1.4, as a browser does them):
//!
//! - the origin comes from the caller (the web view's URI), never from the page; the page must
//!   be a secure context and may only name an RP ID its origin is allowed (rp.rs);
//! - clientDataJSON is built here and only its hash goes to the key;
//! - a key with a PIN is asked for it (through `Ui`), with protocol 2 where the key has it;
//!   a key with its own user verification (a fingerprint on the key) uses that;
//! - several keys: the one touched first is used (authenticatorSelection);
//! - attestation "none" (the default) drops the key's attestation statement, as browsers do.

use crate::ctap::{self, Info, Shared, as_u64, get, imap, int, status, text};
use crate::hid::{self, Device, Found, HidError};
use crate::hybrid;
use crate::rp::{self, Origin, Psl};
use base64::Engine;
use ciborium::value::Value;
use serde_json::{Value as J, json};
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

/// what the user sees and answers, while a request runs (called from the request's thread)
pub trait Ui: Send + Sync {
    /// what to do now ("hold your key to the back of the phone"), naming the site
    fn status(&self, text: &str);
    /// the key's PIN, or None to cancel; `retries`: what the key says is left
    fn pin(&self, rp: &str, retries: Option<u64>, wrong: bool) -> Option<String>;
    /// one of the accounts this key holds for the site, or None to cancel
    fn choose(&self, rp: &str, accounts: &[String]) -> Option<usize>;
    /// a QR code to show (hybrid: a phone scans it), or None to take it away
    fn qr(&self, _text: Option<&str>) {}
}

/// what does the request: a security key (USB, or NFC through the bridge), or a phone
pub enum Auth {
    Key(Device),
    Phone(hybrid::Tunnel),
}

impl Auth {
    fn transports(&self) -> Vec<&'static str> {
        match self {
            Auth::Key(d) if d.found.nfc => vec!["nfc"],
            Auth::Key(_) => vec!["usb"],
            Auth::Phone(_) => vec!["hybrid", "internal"],
        }
    }

    /// what to do now, for the status line
    fn touch(&self, rp: &str) -> String {
        match self {
            Auth::Key(d) if d.found.nfc => format!("Hold your security key to the back of the phone ({rp})"),
            Auth::Key(_) => format!("Touch your security key ({rp})"),
            Auth::Phone(_) => format!("Confirm on your phone ({rp})"),
        }
    }
}

/// hybrid's QR and status lines, through the request's Ui
struct ShowUi<'a>(&'a dyn Ui);

impl hybrid::Show for ShowUi<'_> {
    fn qr(&self, text: Option<&str>) {
        self.0.qr(text);
    }
    fn status(&self, text: &str) {
        self.0.status(text);
    }
}

/// a DOMException for the page
#[derive(Debug, PartialEq)]
pub struct Fail {
    pub name: &'static str,
    pub message: String,
}

fn fail(name: &'static str, message: impl Into<String>) -> Fail {
    Fail { name, message: message.into() }
}

fn not_allowed(m: impl Into<String>) -> Fail {
    fail("NotAllowedError", m)
}

pub fn b64u(b: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

pub fn unb64u(s: &str) -> Option<Vec<u8>> {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(s.trim_end_matches('=')).ok()
}

fn buf(v: &J, what: &str) -> Result<Vec<u8>, Fail> {
    v.as_str().and_then(unb64u).ok_or_else(|| fail("TypeError", format!("{what} is not a buffer")))
}

/// a page's request (the page script's JSON: {seq, type, publicKey}) for the page at `page_uri`:
/// the reply JSON ({seq, result} or {seq, error: {name, message}})
pub fn handle(request: &str, page_uri: &str, psl: &Psl, ui: &dyn Ui, cancel: &AtomicBool) -> String {
    let req: J = serde_json::from_str(request).unwrap_or(J::Null);
    let seq = req.get("seq").cloned().unwrap_or(J::Null);
    let r = run(&req, page_uri, psl, ui, cancel);
    match r {
        Ok(result) => json!({"seq": seq, "result": result}),
        Err(f) => json!({"seq": seq, "error": {"name": f.name, "message": f.message}}),
    }
    .to_string()
}

fn run(req: &J, page_uri: &str, psl: &Psl, ui: &dyn Ui, cancel: &AtomicBool) -> Result<J, Fail> {
    let origin = Origin::of(page_uri).ok_or_else(|| fail("SecurityError", "not a web page"))?;
    if !origin.secure() {
        return Err(fail("SecurityError", "WebAuthn needs a secure (https) page"));
    }
    let pk = req.get("publicKey").ok_or_else(|| fail("TypeError", "no publicKey options"))?;
    let timeout = Duration::from_millis(pk.get("timeout").and_then(J::as_u64).unwrap_or(120_000).clamp(15_000, 300_000));
    match req.get("type").and_then(J::as_str) {
        Some("create") => create(pk, &origin, psl, ui, cancel, timeout),
        Some("get") => get_assertion(pk, &origin, psl, ui, cancel, timeout),
        _ => Err(fail("NotSupportedError", "unknown request")),
    }
}

fn client_data(kind: &str, challenge: &[u8], origin: &Origin) -> Vec<u8> {
    format!(
        "{{\"type\":{},\"challenge\":{},\"origin\":{},\"crossOrigin\":false}}",
        J::from(kind),
        J::from(b64u(challenge)),
        J::from(origin.serialize())
    )
    .into_bytes()
}

fn rp_id_of(v: Option<&J>, origin: &Origin, psl: &Psl) -> Result<String, Fail> {
    let id = v.and_then(J::as_str).map(str::to_ascii_lowercase).unwrap_or_else(|| origin.host.clone());
    if !rp::rp_id_allowed(&id, origin, psl) {
        return Err(fail("SecurityError", format!("{} may not use the RP ID {id}", origin.host)));
    }
    Ok(id)
}

fn cred_list(v: Option<&J>) -> Result<Vec<(Vec<u8>, Value)>, Fail> {
    let mut out = Vec::new();
    for c in v.and_then(J::as_array).map(Vec::as_slice).unwrap_or(&[]) {
        if c.get("type").and_then(J::as_str).unwrap_or("public-key") != "public-key" {
            continue;
        }
        let id = buf(c.get("id").unwrap_or(&J::Null), "a credential id")?;
        let desc = Value::Map(vec![(text("id"), Value::Bytes(id.clone())), (text("type"), text("public-key"))]);
        out.push((id, desc));
    }
    Ok(out)
}

/// the status a CTAP error means for the page
fn ctap_fail(s: u8, rp: &str) -> Fail {
    match s {
        status::CREDENTIAL_EXCLUDED => fail("InvalidStateError", format!("this key is already registered with {rp}")),
        status::NO_CREDENTIALS => not_allowed(format!("this key holds no passkey for {rp}")),
        status::UNSUPPORTED_ALGORITHM => fail("NotSupportedError", "the key supports none of the site's algorithms"),
        status::KEEPALIVE_CANCEL => fail("NotAllowedError", "cancelled"),
        status::USER_ACTION_TIMEOUT => not_allowed("no key came in time"),
        status::OPERATION_DENIED => not_allowed("the key declined"),
        status::PIN_BLOCKED | status::PIN_AUTH_BLOCKED => not_allowed("the key's PIN is blocked"),
        status::UV_BLOCKED => not_allowed("the key's user verification is blocked"),
        s => fail("UnknownError", format!("the key answered {s:#04x}")),
    }
}

fn hid_fail(e: HidError) -> Fail {
    match e {
        HidError::Cancelled => not_allowed("cancelled"),
        HidError::Timeout => not_allowed("no key came in time"),
        e => fail("UnknownError", e.to_string()),
    }
}

/// one CTAP command on the key or phone; a key's keepalives become status lines
fn call(auth: &mut Auth, req: &[u8], ui: &dyn Ui, rp: &str, cancel: &AtomicBool) -> Result<Value, u8> {
    let dev = match auth {
        Auth::Key(d) => d,
        Auth::Phone(t) => return t.call(req, cancel),
    };
    let nfc = dev.found.nfc;
    let mut ka = |s: u8| {
        if s == 2 {
            ui.status(&if nfc {
                format!("Hold your security key to the back of the phone ({rp})")
            } else {
                format!("Touch your security key ({rp})")
            });
        }
    };
    match dev.cbor(req, cancel, &mut ka) {
        Ok(a) => ctap::decode(&a),
        Err(HidError::Device(_)) | Err(HidError::Io(_)) => Err(0x7F),
        Err(HidError::Timeout) => Err(status::USER_ACTION_TIMEOUT),
        Err(HidError::Cancelled) => Err(status::KEEPALIVE_CANCEL),
    }
}

/// the key side's Ui while the QR code is up: its status lines would hide the QR's, so they
/// go nowhere (the card already says "or hold a security key")
struct Quiet<'a>(&'a dyn Ui);

impl Ui for Quiet<'_> {
    fn status(&self, _: &str) {}
    fn pin(&self, rp: &str, retries: Option<u64>, wrong: bool) -> Option<String> {
        self.0.pin(rp, retries, wrong)
    }
    fn choose(&self, rp: &str, accounts: &[String]) -> Option<usize> {
        self.0.choose(rp, accounts)
    }
}

/// what does the request, and what it says of itself (getInfo): a phone through the QR code
/// (hybrid) and the security keys (USB, NFC) are tried at once; the first to answer is used and
/// the other stopped. Without Bluetooth, keys only.
fn obtain(kind: &str, ui: &dyn Ui, rp: &str, cancel: &AtomicBool, timeout: Duration) -> Result<(Auth, Info), Fail> {
    let key_stop = AtomicBool::new(false);
    let phone_stop = AtomicBool::new(false);
    let done = AtomicBool::new(false);
    let won: std::sync::Mutex<Option<(Auth, Info)>> = std::sync::Mutex::new(None);
    hid::wake_nfc_bridge();
    let phone_ok = hybrid::bluetooth_on();
    ui.status(&if phone_ok.is_ok() {
        format!("Scan the QR code with your phone's camera, or hold a security key to the back of this phone ({rp})")
    } else {
        format!("Hold your security key to the back of the phone, or insert it ({rp})")
    });
    let (key_r, phone_r) = std::thread::scope(|sc| {
        // a cancel stops both
        sc.spawn(|| {
            while !done.load(Ordering::SeqCst) {
                if cancel.load(Ordering::SeqCst) {
                    key_stop.store(true, Ordering::SeqCst);
                    phone_stop.store(true, Ordering::SeqCst);
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        let key = sc.spawn(|| -> Result<(), Fail> {
            let quiet = Quiet(ui);
            let d = pick(&quiet, rp, &key_stop, timeout)?;
            let mut a = Auth::Key(d);
            let info = call(&mut a, &ctap::encode(ctap::GET_INFO, None), &quiet, rp, &key_stop).map_err(|s| ctap_fail(s, rp))?;
            let mut w = won.lock().unwrap();
            if w.is_none() && !key_stop.load(Ordering::SeqCst) {
                *w = Some((a, Info::parse(&info)));
                phone_stop.store(true, Ordering::SeqCst);
            }
            Ok(())
        });
        let phone = sc.spawn(|| -> Result<(), String> {
            phone_ok.clone()?;
            let stop = || phone_stop.load(Ordering::SeqCst);
            let t = hybrid::connect(kind, &ShowUi(ui), &stop, timeout)?;
            let info = t.info();
            let mut w = won.lock().unwrap();
            if w.is_none() && !phone_stop.load(Ordering::SeqCst) {
                *w = Some((Auth::Phone(t), info));
                key_stop.store(true, Ordering::SeqCst);
            }
            Ok(())
        });
        let p = phone.join().unwrap_or(Err("the phone side failed".into()));
        if let Err(e) = &p {
            if !phone_stop.load(Ordering::SeqCst) && won.lock().unwrap().is_none() {
                // the phone's way failed on its own (no Bluetooth, a bad handshake): keys still go
                ui.qr(None);
                ui.status(&format!("{e}. Hold your security key to the back of the phone, or insert it ({rp})"));
            }
        }
        let k = key.join().unwrap_or(Err(fail("UnknownError", "the key side failed")));
        done.store(true, Ordering::SeqCst);
        (k, p)
    });
    ui.qr(None);
    if let Some(w) = won.into_inner().unwrap() {
        return Ok(w);
    }
    if cancel.load(Ordering::SeqCst) {
        return Err(not_allowed("cancelled"));
    }
    match (key_r, phone_r) {
        (Err(k), Err(p)) if k.message.contains("in time") => Err(not_allowed(format!("no key or phone came in time ({p})"))),
        (Err(k), _) => Err(k),
        (_, Err(p)) => Err(not_allowed(p)),
        _ => Err(not_allowed("cancelled")),
    }
}

/// the key to use: the only one, or the one touched first of several; waits for one to come
fn pick(ui: &dyn Ui, rp: &str, cancel: &AtomicBool, timeout: Duration) -> Result<Device, Fail> {
    let end = Instant::now() + timeout;
    let mut told = false;
    loop {
        if cancel.load(Ordering::SeqCst) {
            return Err(not_allowed("cancelled"));
        }
        if Instant::now() > end {
            return Err(not_allowed("no key came in time"));
        }
        let found = hid::list();
        match found.len() {
            0 => {
                if !told {
                    ui.status(&format!("Insert your security key, or hold it to the back of the phone ({rp})"));
                    told = true;
                }
                std::thread::sleep(Duration::from_millis(300));
            }
            1 => return Device::open(&found[0]).map_err(hid_fail),
            _ => {
                ui.status(&format!("Touch the security key to use, or hold it to the back of the phone ({rp})"));
                return select_by_touch(found, cancel);
            }
        }
    }
}

/// each key asked for a touch at once; the first to answer wins, the rest are cancelled
fn select_by_touch(found: Vec<Found>, cancel: &AtomicBool) -> Result<Device, Fail> {
    let (tx, rx) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    for f in found {
        let (tx, stop) = (tx.clone(), stop.clone());
        std::thread::spawn(move || {
            let Ok(mut d) = Device::open(&f) else { return };
            let info = d.cbor(&ctap::encode(ctap::GET_INFO, None), &stop, &mut |_| {}).ok().and_then(|a| ctap::decode(&a).ok()).map(|v| Info::parse(&v));
            let req = if info.is_some_and(|i| i.ctap21()) {
                ctap::encode(ctap::SELECTION, None)
            } else {
                // CTAP 2.0: a makeCredential with an empty pinAuth waits for a touch, then fails
                ctap::encode(
                    ctap::MAKE_CREDENTIAL,
                    Some(&imap(vec![
                        (1, Value::Bytes(vec![0; 32])),
                        (2, Value::Map(vec![(text("id"), text(".dummy"))])),
                        (3, Value::Map(vec![(text("id"), Value::Bytes(vec![1])), (text("name"), text("dummy"))])),
                        (4, Value::Array(vec![Value::Map(vec![(text("alg"), int(-7)), (text("type"), text("public-key"))])])),
                        (8, Value::Bytes(vec![])),
                        (9, int(1)),
                    ])),
                )
            };
            match d.cbor(&req, &stop, &mut |_| {}) {
                Ok(a) if a.first() != Some(&status::KEEPALIVE_CANCEL) => {
                    let _ = tx.send(d);
                }
                _ => {}
            }
        });
    }
    drop(tx);
    loop {
        match rx.recv_timeout(Duration::from_millis(150)) {
            Ok(d) => {
                stop.store(true, Ordering::SeqCst);
                return Ok(d);
            }
            Err(mpsc::RecvTimeoutError::Timeout) if cancel.load(Ordering::SeqCst) => {
                stop.store(true, Ordering::SeqCst);
                return Err(not_allowed("cancelled"));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(not_allowed("no key answered")),
        }
    }
}

/// user verification for this request: a token (with its protocol), or the uv option, or none
enum Verified {
    Token(u64, Vec<u8>),
    BuiltIn,
    No,
}

/// get the user verified as the site asks ("required", "preferred" (default), "discouraged")
fn verify(dev: &mut Auth, info: &Info, want: &str, perm: i64, rp: &str, ui: &dyn Ui, cancel: &AtomicBool) -> Result<Verified, Fail> {
    let pin_set = info.option("clientPin") == Some(true);
    let uv = info.option("uv") == Some(true);
    let wanted = match want {
        "required" => true,
        "discouraged" => false,
        _ => pin_set || uv,
    };
    if !wanted {
        return Ok(Verified::No);
    }
    let protocol = info.pin_protocol();
    let with_perm = info.ctap21() && info.option("pinUvAuthToken") == Some(true);
    let agree = |dev: &mut Auth| -> Result<Shared, Fail> {
        let ka = call(dev, &ctap::client_pin_key_agreement(protocol), ui, rp, cancel).map_err(|s| ctap_fail(s, rp))?;
        get(&ka, 1).and_then(|k| Shared::agree(protocol, k)).ok_or_else(|| fail("UnknownError", "the key's key agreement failed"))
    };
    if uv && with_perm {
        ui.status(&format!("Verify yourself on your security key ({rp})"));
        let sh = agree(dev)?;
        match call(dev, &ctap::client_pin_token_with_uv(&sh, perm, rp), ui, rp, cancel) {
            Ok(a) => return ctap::token_of(&sh, &a).map(|t| Verified::Token(protocol, t)).ok_or_else(|| fail("UnknownError", "no token")),
            Err(s) if pin_set && (s == status::UV_BLOCKED || s == 0x3F) => {} // fall back to the PIN
            Err(s) => return Err(ctap_fail(s, rp)),
        }
    } else if uv && !pin_set {
        return Ok(Verified::BuiltIn);
    }
    if !pin_set {
        return if want == "required" { Err(not_allowed("this key has no PIN: set one first")) } else { Ok(Verified::No) };
    }
    let mut wrong = false;
    loop {
        let retries = call(dev, &ctap::client_pin_get_retries(protocol), ui, rp, cancel).ok().and_then(|v| get(&v, 3).and_then(as_u64));
        let Some(pin) = ui.pin(rp, retries, wrong) else {
            return Err(not_allowed("cancelled"));
        };
        if pin.chars().count() < 4 || pin.len() > 63 {
            wrong = true;
            continue;
        }
        let sh = agree(dev)?;
        let perms = with_perm.then_some((perm, rp));
        match call(dev, &ctap::client_pin_token_with_pin(&sh, &pin, perms), ui, rp, cancel) {
            Ok(a) => return ctap::token_of(&sh, &a).map(|t| Verified::Token(protocol, t)).ok_or_else(|| fail("UnknownError", "no token")),
            Err(status::PIN_INVALID) => wrong = true,
            Err(s) => return Err(ctap_fail(s, rp)),
        }
    }
}

/// authData's parts: flags, and for a new credential its id and COSE public key
struct AuthData {
    flags: u8,
    cred_id: Option<Vec<u8>>,
    cose_key: Option<Value>,
}

fn parse_auth_data(a: &[u8]) -> Option<AuthData> {
    let flags = *a.get(32)?;
    if flags & 0x40 == 0 {
        return Some(AuthData { flags, cred_id: None, cose_key: None });
    }
    let n = u16::from_be_bytes([*a.get(53)?, *a.get(54)?]) as usize;
    let cred_id = a.get(55..55 + n)?.to_vec();
    let cose_key: Value = ciborium::from_reader(a.get(55 + n..)?).ok()?;
    Some(AuthData { flags, cred_id: Some(cred_id), cose_key: Some(cose_key) })
}

/// the credential's public key as SubjectPublicKeyInfo (ES256, EdDSA), and its algorithm
fn spki(cose: &Value) -> (Option<Vec<u8>>, Option<i64>) {
    let alg = get(cose, 3).and_then(|v| v.as_integer()).and_then(|i| i64::try_from(i).ok());
    let x = get(cose, -2).and_then(Value::as_bytes);
    let der = match (alg, x, get(cose, -3).and_then(Value::as_bytes)) {
        (Some(-7), Some(x), Some(y)) if x.len() == 32 && y.len() == 32 => {
            let mut d = hex("3059301306072a8648ce3d020106082a8648ce3d030107034200");
            d.push(0x04);
            d.extend_from_slice(x);
            d.extend_from_slice(y);
            Some(d)
        }
        (Some(-8), Some(x), _) if x.len() == 32 => {
            let mut d = hex("302a300506032b6570032100");
            d.extend_from_slice(x);
            Some(d)
        }
        _ => None,
    };
    (der, alg)
}

fn hex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

fn create(pk: &J, origin: &Origin, psl: &Psl, ui: &dyn Ui, cancel: &AtomicBool, timeout: Duration) -> Result<J, Fail> {
    let rp = pk.get("rp").ok_or_else(|| fail("TypeError", "no rp"))?;
    let rp_id = rp_id_of(rp.get("id"), origin, psl)?;
    let rp_name = rp.get("name").and_then(J::as_str).unwrap_or(&rp_id).to_string();
    let challenge = buf(pk.get("challenge").unwrap_or(&J::Null), "challenge")?;
    let user = pk.get("user").ok_or_else(|| fail("TypeError", "no user"))?;
    let user_id = buf(user.get("id").unwrap_or(&J::Null), "user.id")?;
    if user_id.is_empty() || user_id.len() > 64 {
        return Err(fail("TypeError", "user.id must be 1 to 64 bytes"));
    }
    let mut algs: Vec<i64> = pk
        .get("pubKeyCredParams")
        .and_then(J::as_array)
        .map(|a| a.iter().filter(|p| p.get("type").and_then(J::as_str) == Some("public-key")).filter_map(|p| p.get("alg").and_then(J::as_i64)).collect())
        .unwrap_or_default();
    if algs.is_empty() {
        algs = vec![-7, -257];
    }
    let exclude = cred_list(pk.get("excludeCredentials"))?;
    let sel = pk.get("authenticatorSelection");
    let rk_pref = sel
        .and_then(|s| s.get("residentKey").and_then(J::as_str).map(str::to_string))
        .unwrap_or_else(|| if sel.and_then(|s| s.get("requireResidentKey")).and_then(J::as_bool) == Some(true) { "required".into() } else { "discouraged".into() });
    let uv_pref = sel.and_then(|s| s.get("userVerification")).and_then(J::as_str).unwrap_or("preferred").to_string();
    let attestation = pk.get("attestation").and_then(J::as_str).unwrap_or("none").to_string();
    let want_cred_props = pk.get("extensions").and_then(|e| e.get("credProps")).and_then(J::as_bool) == Some(true);

    let cd = client_data("webauthn.create", &challenge, origin);
    let cd_hash: Vec<u8> = Sha256::digest(&cd).to_vec();
    let (mut dev, info) = obtain("mc", ui, &rp_id, cancel, timeout)?;
    let rk = match rk_pref.as_str() {
        "required" => true,
        "preferred" => info.option("rk") == Some(true),
        _ => false,
    };
    if rk && info.option("rk") != Some(true) {
        return Err(not_allowed("this key can't hold passkeys (discoverable credentials)"));
    }
    let verified = verify(&mut dev, &info, &uv_pref, ctap::PERM_MC, &rp_id, ui, cancel)?;
    ui.status(&dev.touch(&rp_id));
    let mut options = vec![];
    if rk {
        options.push((text("rk"), Value::Bool(true)));
    }
    if matches!(verified, Verified::BuiltIn) {
        options.push((text("uv"), Value::Bool(true)));
    }
    let user_map = {
        let mut m = vec![(text("id"), Value::Bytes(user_id.clone()))];
        if let Some(n) = user.get("name").and_then(J::as_str) {
            m.push((text("name"), text(n)));
        }
        if let Some(n) = user.get("displayName").and_then(J::as_str) {
            m.push((text("displayName"), text(n)));
        }
        Value::Map(m)
    };
    let mut params = vec![
        (1, Value::Bytes(cd_hash.clone())),
        (2, Value::Map(vec![(text("id"), text(&rp_id)), (text("name"), text(&rp_name))])),
        (3, user_map),
        (4, Value::Array(algs.iter().map(|a| Value::Map(vec![(text("alg"), int(*a)), (text("type"), text("public-key"))])).collect())),
    ];
    if !exclude.is_empty() {
        params.push((5, Value::Array(exclude.iter().map(|e| e.1.clone()).collect())));
    }
    if !options.is_empty() {
        params.push((7, Value::Map(options)));
    }
    if let Verified::Token(p, t) = &verified {
        params.push((8, Value::Bytes(ctap::authenticate(*p, t, &cd_hash))));
        params.push((9, int(*p as i64)));
    }
    let att = call(&mut dev, &ctap::encode(ctap::MAKE_CREDENTIAL, Some(&imap(params))), ui, &rp_id, cancel).map_err(|s| ctap_fail(s, &rp_id))?;
    let fmt = get(&att, 1).and_then(Value::as_text).unwrap_or("none").to_string();
    let auth_data = get(&att, 2).and_then(Value::as_bytes).cloned().ok_or_else(|| fail("UnknownError", "no authData"))?;
    let att_stmt = get(&att, 3).cloned().unwrap_or(Value::Map(vec![]));
    let ad = parse_auth_data(&auth_data).ok_or_else(|| fail("UnknownError", "bad authData"))?;
    let cred_id = ad.cred_id.clone().ok_or_else(|| fail("UnknownError", "no credential in authData"))?;
    // attestation "none": the statement is dropped, the AAGUID kept (as Chrome does)
    let (fmt, att_stmt) = if attestation == "none" { ("none".to_string(), Value::Map(vec![])) } else { (fmt, att_stmt) };
    let mut att_obj = Vec::new();
    ciborium::into_writer(&Value::Map(vec![(text("fmt"), text(&fmt)), (text("attStmt"), att_stmt), (text("authData"), Value::Bytes(auth_data.clone()))]), &mut att_obj)
        .map_err(|_| fail("UnknownError", "CBOR"))?;
    let (pub_der, alg) = ad.cose_key.as_ref().map(spki).unwrap_or((None, None));
    let mut ext = json!({});
    if want_cred_props {
        ext["credProps"] = json!({"rk": rk});
    }
    Ok(json!({
        "id": b64u(&cred_id),
        "rawId": b64u(&cred_id),
        "type": "public-key",
        "authenticatorAttachment": "cross-platform",
        "response": {
            "clientDataJSON": b64u(&cd),
            "attestationObject": b64u(&att_obj),
            "authenticatorData": b64u(&auth_data),
            "publicKey": pub_der.map(|d| b64u(&d)),
            "publicKeyAlgorithm": alg,
            "transports": dev.transports(),
        },
        "clientExtensionResults": ext,
    }))
}

fn get_assertion(pk: &J, origin: &Origin, psl: &Psl, ui: &dyn Ui, cancel: &AtomicBool, timeout: Duration) -> Result<J, Fail> {
    let rp_id = rp_id_of(pk.get("rpId"), origin, psl)?;
    let challenge = buf(pk.get("challenge").unwrap_or(&J::Null), "challenge")?;
    let allow = cred_list(pk.get("allowCredentials"))?;
    let uv_pref = pk.get("userVerification").and_then(J::as_str).unwrap_or("preferred").to_string();
    let cd = client_data("webauthn.get", &challenge, origin);
    let cd_hash: Vec<u8> = Sha256::digest(&cd).to_vec();
    let (mut dev, info) = obtain("ga", ui, &rp_id, cancel, timeout)?;
    let verified = verify(&mut dev, &info, &uv_pref, ctap::PERM_GA, &rp_id, ui, cancel)?;
    ui.status(&dev.touch(&rp_id));
    let mut options = vec![(text("up"), Value::Bool(true))];
    if matches!(verified, Verified::BuiltIn) {
        options.push((text("uv"), Value::Bool(true)));
    }
    let mut params = vec![(1, text(&rp_id)), (2, Value::Bytes(cd_hash.clone()))];
    if !allow.is_empty() {
        params.push((3, Value::Array(allow.iter().map(|a| a.1.clone()).collect())));
    }
    params.push((5, Value::Map(options)));
    if let Verified::Token(p, t) = &verified {
        params.push((6, Value::Bytes(ctap::authenticate(*p, t, &cd_hash))));
        params.push((7, int(*p as i64)));
    }
    let first = call(&mut dev, &ctap::encode(ctap::GET_ASSERTION, Some(&imap(params))), ui, &rp_id, cancel).map_err(|s| ctap_fail(s, &rp_id))?;
    let mut all = vec![first.clone()];
    let n = get(&first, 5).and_then(as_u64).unwrap_or(1).min(32);
    for _ in 1..n {
        match call(&mut dev, &ctap::encode(ctap::GET_NEXT_ASSERTION, None), ui, &rp_id, cancel) {
            Ok(a) => all.push(a),
            Err(_) => break,
        }
    }
    let chosen = if all.len() > 1 {
        let names: Vec<String> = all
            .iter()
            .map(|a| {
                let u = get(a, 4);
                let name = u.and_then(|u| ctap::get_t(u, "name")).and_then(Value::as_text);
                let display = u.and_then(|u| ctap::get_t(u, "displayName")).and_then(Value::as_text);
                match (display, name) {
                    (Some(d), Some(n)) if d != n => format!("{d} ({n})"),
                    (Some(x), _) | (None, Some(x)) => x.to_string(),
                    _ => "an account".into(),
                }
            })
            .collect();
        let i = ui.choose(&rp_id, &names).ok_or_else(|| not_allowed("cancelled"))?;
        all.swap_remove(i.min(all.len() - 1))
    } else {
        all.remove(0)
    };
    let cred_id = get(&chosen, 1)
        .and_then(|c| ctap::get_t(c, "id"))
        .and_then(Value::as_bytes)
        .cloned()
        .or_else(|| (allow.len() == 1).then(|| allow[0].0.clone()))
        .ok_or_else(|| fail("UnknownError", "no credential id"))?;
    let auth_data = get(&chosen, 2).and_then(Value::as_bytes).cloned().ok_or_else(|| fail("UnknownError", "no authData"))?;
    let signature = get(&chosen, 3).and_then(Value::as_bytes).cloned().ok_or_else(|| fail("UnknownError", "no signature"))?;
    let user_handle = get(&chosen, 4).and_then(|u| ctap::get_t(u, "id")).and_then(Value::as_bytes).map(|b| b64u(b));
    let _ = parse_auth_data(&auth_data).map(|a| a.flags);
    Ok(json!({
        "id": b64u(&cred_id),
        "rawId": b64u(&cred_id),
        "type": "public-key",
        "authenticatorAttachment": "cross-platform",
        "response": {
            "clientDataJSON": b64u(&cd),
            "authenticatorData": b64u(&auth_data),
            "signature": b64u(&signature),
            "userHandle": user_handle,
        },
        "clientExtensionResults": {},
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NoUi;
    impl Ui for NoUi {
        fn status(&self, _: &str) {}
        fn pin(&self, _: &str, _: Option<u64>, _: bool) -> Option<String> {
            None
        }
        fn choose(&self, _: &str, _: &[String]) -> Option<usize> {
            None
        }
    }

    #[test]
    fn client_data_and_checks() {
        let o = Origin::of("https://login.example.com/x").unwrap();
        let cd = String::from_utf8(client_data("webauthn.get", &[1, 2, 3], &o)).unwrap();
        assert_eq!(cd, r#"{"type":"webauthn.get","challenge":"AQID","origin":"https://login.example.com","crossOrigin":false}"#);
        let psl = Psl::parse("com\n");
        let stop = AtomicBool::new(false);
        // an insecure page, a foreign RP ID, no options: refused before any key is touched
        let r: J = serde_json::from_str(&handle(r#"{"seq":1,"type":"get","publicKey":{"challenge":"AQID"}}"#, "http://example.com/", &psl, &NoUi, &stop)).unwrap();
        assert_eq!(r["error"]["name"], "SecurityError");
        assert_eq!(r["seq"], 1);
        let r: J = serde_json::from_str(&handle(r#"{"seq":2,"type":"get","publicKey":{"challenge":"AQID","rpId":"evil.com"}}"#, "https://example.com/", &psl, &NoUi, &stop)).unwrap();
        assert_eq!(r["error"]["name"], "SecurityError");
        let r: J = serde_json::from_str(&handle(r#"{"seq":3,"type":"get"}"#, "https://example.com/", &psl, &NoUi, &stop)).unwrap();
        assert_eq!(r["error"]["name"], "TypeError");
        // cancelled while waiting for a key
        let stop = AtomicBool::new(true);
        let r: J = serde_json::from_str(&handle(r#"{"seq":4,"type":"get","publicKey":{"challenge":"AQID"}}"#, "https://example.com/", &psl, &NoUi, &stop)).unwrap();
        assert_eq!(r["error"]["name"], "NotAllowedError");
    }

    #[test]
    fn auth_data_and_spki() {
        // rpIdHash, flags AT|UP, counter, AAGUID, id length 2, id, COSE ES256 key
        let mut a = vec![0u8; 32];
        a.push(0x41);
        a.extend_from_slice(&[0, 0, 0, 1]);
        a.extend_from_slice(&[0u8; 16]);
        a.extend_from_slice(&[0, 2, 0xAB, 0xCD]);
        let cose = imap(vec![(1, int(2)), (3, int(-7)), (-1, int(1)), (-2, Value::Bytes(vec![1; 32])), (-3, Value::Bytes(vec![2; 32]))]);
        ciborium::into_writer(&cose, &mut a).unwrap();
        let ad = parse_auth_data(&a).unwrap();
        assert_eq!(ad.cred_id.unwrap(), vec![0xAB, 0xCD]);
        let (der, alg) = spki(&ad.cose_key.unwrap());
        assert_eq!(alg, Some(-7));
        let der = der.unwrap();
        assert_eq!(der.len(), 91);
        assert_eq!(&der[..2], &[0x30, 0x59]);
        assert_eq!(der[26], 0x04);
        // b64url both ways
        assert_eq!(unb64u(&b64u(&[0xFB, 0xFF])).unwrap(), vec![0xFB, 0xFF]);
    }
}
