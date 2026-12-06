//! CTAP 2 commands (CTAP 2.1 §6) and the PIN/UV auth protocols 1 and 2 (§6.5).

use ciborium::value::{Integer, Value};
use sha2::{Digest, Sha256};

pub const GET_INFO: u8 = 0x04;
pub const MAKE_CREDENTIAL: u8 = 0x01;
pub const GET_ASSERTION: u8 = 0x02;
pub const CLIENT_PIN: u8 = 0x06;
pub const GET_NEXT_ASSERTION: u8 = 0x08;
pub const SELECTION: u8 = 0x0B;

/// CTAP status codes the client acts on
pub mod status {
    pub const OK: u8 = 0x00;
    pub const INVALID_COMMAND: u8 = 0x01;
    pub const CREDENTIAL_EXCLUDED: u8 = 0x19;
    pub const UNSUPPORTED_ALGORITHM: u8 = 0x26;
    pub const OPERATION_DENIED: u8 = 0x27;
    pub const KEEPALIVE_CANCEL: u8 = 0x2D;
    pub const NO_CREDENTIALS: u8 = 0x2E;
    pub const USER_ACTION_TIMEOUT: u8 = 0x2F;
    pub const PIN_INVALID: u8 = 0x31;
    pub const PIN_BLOCKED: u8 = 0x32;
    pub const PIN_AUTH_INVALID: u8 = 0x33;
    pub const PIN_AUTH_BLOCKED: u8 = 0x34;
    pub const PIN_NOT_SET: u8 = 0x35;
    pub const PIN_REQUIRED: u8 = 0x36;
    pub const UV_BLOCKED: u8 = 0x3C;
}

pub fn int(i: i64) -> Value {
    Value::Integer(Integer::from(i))
}

pub fn text(s: &str) -> Value {
    Value::Text(s.to_string())
}

/// a map with integer keys, in the order given (ascending: CTAP's canonical order)
pub fn imap(entries: Vec<(i64, Value)>) -> Value {
    Value::Map(entries.into_iter().map(|(k, v)| (int(k), v)).collect())
}

pub fn encode(cmd: u8, params: Option<&Value>) -> Vec<u8> {
    let mut out = vec![cmd];
    if let Some(p) = params {
        ciborium::into_writer(p, &mut out).expect("CBOR into a Vec");
    }
    out
}

/// an answer: Ok(CBOR value, or Null for none) or Err(status)
pub fn decode(answer: &[u8]) -> Result<Value, u8> {
    match answer.split_first() {
        None => Err(0x7F),
        Some((&s, _)) if s != status::OK => Err(s),
        Some((_, rest)) if rest.is_empty() => Ok(Value::Null),
        Some((_, rest)) => ciborium::from_reader(rest).map_err(|_| 0x7F),
    }
}

/// an integer-keyed map's entry
pub fn get(v: &Value, key: i64) -> Option<&Value> {
    v.as_map()?.iter().find(|(k, _)| k.as_integer() == Some(Integer::from(key))).map(|(_, v)| v)
}

/// a text-keyed map's entry
pub fn get_t<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.as_map()?.iter().find(|(k, _)| k.as_text() == Some(key)).map(|(_, v)| v)
}

pub fn as_u64(v: &Value) -> Option<u64> {
    v.as_integer().and_then(|i| u64::try_from(i).ok())
}

/// what authenticatorGetInfo says
#[derive(Debug, Default, Clone)]
pub struct Info {
    pub versions: Vec<String>,
    pub options: Vec<(String, bool)>,
    pub pin_protocols: Vec<u64>,
}

impl Info {
    pub fn parse(v: &Value) -> Info {
        let versions = get(v, 1).and_then(|a| a.as_array()).map(|a| a.iter().filter_map(|x| x.as_text().map(str::to_string)).collect()).unwrap_or_default();
        let options = get(v, 4)
            .and_then(|m| m.as_map())
            .map(|m| m.iter().filter_map(|(k, v)| Some((k.as_text()?.to_string(), v.as_bool()?))).collect())
            .unwrap_or_default();
        let pin_protocols = get(v, 6).and_then(|a| a.as_array()).map(|a| a.iter().filter_map(as_u64).collect()).unwrap_or_default();
        Info { versions, options, pin_protocols }
    }

    /// an option: Some(true/false) when listed
    pub fn option(&self, name: &str) -> Option<bool> {
        self.options.iter().find(|(k, _)| k == name).map(|(_, v)| *v)
    }

    pub fn ctap21(&self) -> bool {
        self.versions.iter().any(|v| v == "FIDO_2_1" || v == "FIDO_2_1_PRE")
    }

    /// the PIN protocol to use: 2 if the key offers it, else 1
    pub fn pin_protocol(&self) -> u64 {
        if self.pin_protocols.contains(&2) { 2 } else { 1 }
    }
}

// ---- PIN/UV auth protocols ----

type Aes256CbcEnc = cbc::Encryptor<aes::Aes256>;
type Aes256CbcDec = cbc::Decryptor<aes::Aes256>;

/// the shared secret of one key agreement, and the platform's half to send
pub struct Shared {
    pub protocol: u64,
    secret: Vec<u8>,
    pub platform_key: Value,
}

fn hmac256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    use hmac::Mac;
    let mut m = hmac::Hmac::<Sha256>::new_from_slice(key).expect("any key length");
    m.update(msg);
    m.finalize().into_bytes().into()
}

fn cbc_enc(key: &[u8], iv: &[u8; 16], data: &[u8]) -> Vec<u8> {
    use aes::cipher::{BlockEncryptMut, KeyIvInit, block_padding::NoPadding};
    Aes256CbcEnc::new(key.into(), iv.into()).encrypt_padded_vec_mut::<NoPadding>(data)
}

fn cbc_dec(key: &[u8], iv: &[u8; 16], data: &[u8]) -> Option<Vec<u8>> {
    use aes::cipher::{BlockDecryptMut, KeyIvInit, block_padding::NoPadding};
    if data.len() % 16 != 0 {
        return None;
    }
    Aes256CbcDec::new(key.into(), iv.into()).decrypt_padded_vec_mut::<NoPadding>(data).ok()
}

impl Shared {
    /// ECDH with the key's agreement key (a COSE P-256 key)
    pub fn agree(protocol: u64, key_agreement: &Value) -> Option<Shared> {
        use p256::elliptic_curve::sec1::{FromEncodedPoint, ToEncodedPoint};
        let x = get(key_agreement, -2)?.as_bytes()?;
        let y = get(key_agreement, -3)?.as_bytes()?;
        if x.len() != 32 || y.len() != 32 {
            return None;
        }
        let point = p256::EncodedPoint::from_affine_coordinates(x.as_slice().into(), y.as_slice().into(), false);
        let peer = Option::<p256::PublicKey>::from(p256::PublicKey::from_encoded_point(&point))?;
        let mine = p256::ecdh::EphemeralSecret::random(&mut rand_core::OsRng);
        let z = mine.diffie_hellman(&peer);
        let z = z.raw_secret_bytes();
        let secret = if protocol == 2 {
            let hk = hkdf::Hkdf::<Sha256>::new(Some(&[0u8; 32]), z);
            let mut s = vec![0u8; 64];
            hk.expand(b"CTAP2 HMAC key", &mut s[..32]).ok()?;
            hk.expand(b"CTAP2 AES key", &mut s[32..]).ok()?;
            s
        } else {
            Sha256::digest(z).to_vec()
        };
        let pk = mine.public_key().to_encoded_point(false);
        let platform_key = imap(vec![
            (1, int(2)),   // kty: EC2
            (3, int(-25)), // alg: ECDH-ES + HKDF-256 (as CTAP asks)
            (-1, int(1)),  // crv: P-256
            (-2, Value::Bytes(pk.x()?.to_vec())),
            (-3, Value::Bytes(pk.y()?.to_vec())),
        ]);
        Some(Shared { protocol, secret, platform_key })
    }

    fn aes_key(&self) -> &[u8] {
        if self.protocol == 2 { &self.secret[32..] } else { &self.secret }
    }

    pub fn encrypt(&self, data: &[u8]) -> Vec<u8> {
        if self.protocol == 2 {
            let mut iv = [0u8; 16];
            rand_core::RngCore::fill_bytes(&mut rand_core::OsRng, &mut iv);
            let mut out = iv.to_vec();
            out.extend(cbc_enc(self.aes_key(), &iv, data));
            out
        } else {
            cbc_enc(self.aes_key(), &[0u8; 16], data)
        }
    }

    pub fn decrypt(&self, data: &[u8]) -> Option<Vec<u8>> {
        if self.protocol == 2 {
            let (iv, ct) = data.split_at_checked(16)?;
            cbc_dec(self.aes_key(), iv.try_into().ok()?, ct)
        } else {
            cbc_dec(self.aes_key(), &[0u8; 16], data)
        }
    }
}

/// pinUvAuthParam: HMAC-SHA-256 under the token (protocol 1: its first 16 bytes)
pub fn authenticate(protocol: u64, token: &[u8], msg: &[u8]) -> Vec<u8> {
    let h = hmac256(token, msg);
    if protocol == 2 { h.to_vec() } else { h[..16].to_vec() }
}

/// permissions for a token (CTAP 2.1)
pub const PERM_MC: i64 = 0x01;
pub const PERM_GA: i64 = 0x02;

pub fn client_pin_get_retries(protocol: u64) -> Vec<u8> {
    encode(CLIENT_PIN, Some(&imap(vec![(1, int(protocol as i64)), (2, int(1))])))
}

pub fn client_pin_key_agreement(protocol: u64) -> Vec<u8> {
    encode(CLIENT_PIN, Some(&imap(vec![(1, int(protocol as i64)), (2, int(2))])))
}

/// a token from the PIN: getPinUvAuthTokenUsingPinWithPermissions (0x09) on CTAP 2.1 keys,
/// getPinToken (0x05) on CTAP 2.0 ones
pub fn client_pin_token_with_pin(sh: &Shared, pin: &str, permissions: Option<(i64, &str)>) -> Vec<u8> {
    let hash = Sha256::digest(pin.as_bytes());
    let enc = sh.encrypt(&hash[..16]);
    let mut m = vec![(1, int(sh.protocol as i64)), (2, int(if permissions.is_some() { 9 } else { 5 })), (3, sh.platform_key.clone()), (6, Value::Bytes(enc))];
    if let Some((perm, rp)) = permissions {
        m.push((9, int(perm)));
        m.push((10, text(rp)));
    }
    encode(CLIENT_PIN, Some(&imap(m)))
}

/// a token from the key's own user verification (a fingerprint on the key):
/// getPinUvAuthTokenUsingUvWithPermissions (0x06)
pub fn client_pin_token_with_uv(sh: &Shared, permissions: i64, rp: &str) -> Vec<u8> {
    encode(
        CLIENT_PIN,
        Some(&imap(vec![(1, int(sh.protocol as i64)), (2, int(6)), (3, sh.platform_key.clone()), (9, int(permissions)), (10, text(rp))])),
    )
}

/// the token out of a clientPin answer
pub fn token_of(sh: &Shared, answer: &Value) -> Option<Vec<u8>> {
    sh.decrypt(get(answer, 2)?.as_bytes()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cbor_and_info() {
        let req = encode(CLIENT_PIN, Some(&imap(vec![(1, int(2)), (2, int(1))])));
        assert_eq!(req, vec![0x06, 0xA2, 0x01, 0x02, 0x02, 0x01]);
        assert_eq!(decode(&[0x31]), Err(0x31));
        assert_eq!(decode(&[0x00]), Ok(Value::Null));
        // {1: ["FIDO_2_0", "FIDO_2_1"], 4: {"clientPin": true, "rk": true}, 6: [2, 1]}
        let v = imap(vec![
            (1, Value::Array(vec![text("FIDO_2_0"), text("FIDO_2_1")])),
            (4, Value::Map(vec![(text("clientPin"), Value::Bool(true)), (text("rk"), Value::Bool(true))])),
            (6, Value::Array(vec![int(2), int(1)])),
        ]);
        let mut bytes = vec![0x00];
        ciborium::into_writer(&v, &mut bytes).unwrap();
        let info = Info::parse(&decode(&bytes).unwrap());
        assert!(info.ctap21());
        assert_eq!(info.option("clientPin"), Some(true));
        assert_eq!(info.option("uv"), None);
        assert_eq!(info.pin_protocol(), 2);
    }

    #[test]
    fn pin_protocols_agree_both_ways() {
        // the "authenticator" side: its own P-256 key; both sides must reach the same secret
        use p256::elliptic_curve::sec1::ToEncodedPoint;
        for protocol in [1u64, 2] {
            let auth = p256::ecdh::EphemeralSecret::random(&mut rand_core::OsRng);
            let ap = auth.public_key().to_encoded_point(false);
            let cose = imap(vec![(1, int(2)), (3, int(-25)), (-1, int(1)), (-2, Value::Bytes(ap.x().unwrap().to_vec())), (-3, Value::Bytes(ap.y().unwrap().to_vec()))]);
            let sh = Shared::agree(protocol, &cose).unwrap();
            // the authenticator's view of Z, from the platform key it was sent
            let px = get(&sh.platform_key, -2).unwrap().as_bytes().unwrap().clone();
            let py = get(&sh.platform_key, -3).unwrap().as_bytes().unwrap().clone();
            let pp = p256::EncodedPoint::from_affine_coordinates(px.as_slice().into(), py.as_slice().into(), false);
            use p256::elliptic_curve::sec1::FromEncodedPoint;
            let platform = p256::PublicKey::from_encoded_point(&pp).unwrap();
            let z = auth.diffie_hellman(&platform);
            let theirs = if protocol == 2 {
                let hk = hkdf::Hkdf::<Sha256>::new(Some(&[0u8; 32]), z.raw_secret_bytes());
                let mut s = vec![0u8; 64];
                hk.expand(b"CTAP2 HMAC key", &mut s[..32]).unwrap();
                hk.expand(b"CTAP2 AES key", &mut s[32..]).unwrap();
                s
            } else {
                Sha256::digest(z.raw_secret_bytes()).to_vec()
            };
            assert_eq!(sh.secret, theirs, "protocol {protocol}");
            let token = [7u8; 32];
            assert_eq!(sh.decrypt(&sh.encrypt(&token)).unwrap(), token);
            assert_eq!(authenticate(protocol, &token, b"x").len(), if protocol == 2 { 32 } else { 16 });
        }
    }
}
