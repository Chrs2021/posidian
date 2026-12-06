//! The MusicKit developer token: a JWT (ES256) signed on the phone with the user's own MusicKit
//! private key, from their Apple Developer account. This app ships with none.
//!
//! The key is the .p8 file Apple lets one download once (`AuthKey_<KEY ID>.p8`, PKCS#8 PEM),
//! kept in config_dir() with the account's team ID (`config.json`: {"team_id": "..."}; a
//! "key_id" there overrides the one in the file's name). The key never leaves the phone: only
//! tokens signed with it do, to the player's page on 127.0.0.1 and from there to Apple.

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use p256::{
    ecdsa::{Signature, SigningKey, signature::Signer},
    pkcs8::DecodePrivateKey,
};
use std::path::{Path, PathBuf};

/// ~/.config/titan-music
pub fn config_dir() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| "/root".into())).join(".config/titan-music")
}
/// a token lasts this long, s (Apple allows up to six months); one is made at each start
pub const TTL: u64 = 12 * 3600;

pub struct Creds {
    pub team: String,
    pub kid: String,
    key: SigningKey,
}

/// what's missing from config_dir(), in words for the setup page
#[derive(Debug, PartialEq)]
pub enum Missing {
    Key,
    Team,
    Bad(String),
}

fn key_file(dir: &Path) -> Option<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "p8"))
        .collect();
    found.sort();
    found.pop()
}

/// the key ID in Apple's file name, AuthKey_ABCDE12345.p8
fn kid_from_name(p: &Path) -> Option<String> {
    let stem = p.file_stem()?.to_str()?;
    let kid = stem.strip_prefix("AuthKey_").unwrap_or(stem);
    (kid.len() == 10 && kid.chars().all(|c| c.is_ascii_alphanumeric())).then(|| kid.to_string())
}

pub fn load(dir: &Path) -> Result<Creds, Missing> {
    let key_path = key_file(dir).ok_or(Missing::Key)?;
    let cfg: serde_json::Value = std::fs::read_to_string(dir.join("config.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let team = cfg["team_id"].as_str().map(str::trim).filter(|t| !t.is_empty()).ok_or(Missing::Team)?.to_string();
    let kid = cfg["key_id"]
        .as_str()
        .map(|s| s.trim().to_string())
        .or_else(|| kid_from_name(&key_path))
        .ok_or_else(|| Missing::Bad(format!("no key ID: name the key AuthKey_<KEY ID>.p8 or set key_id in {}", dir.join("config.json").display())))?;
    let pem = std::fs::read_to_string(&key_path).map_err(|e| Missing::Bad(format!("{}: {e}", key_path.display())))?;
    let key = SigningKey::from_pkcs8_pem(&pem).map_err(|_| Missing::Bad(format!("{} isn't a P-256 private key (PKCS#8 PEM)", key_path.display())))?;
    Ok(Creds { team, kid, key })
}

fn b64(data: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(data)
}

/// a developer token issued at `now` (Unix time, s)
pub fn developer_token(c: &Creds, now: u64) -> String {
    let header = serde_json::json!({ "alg": "ES256", "kid": c.kid, "typ": "JWT" });
    let claims = serde_json::json!({ "iss": c.team, "iat": now, "exp": now + TTL });
    let input = format!("{}.{}", b64(header.to_string().as_bytes()), b64(claims.to_string().as_bytes()));
    // JWS ES256: the signature is r || s, 32 bytes each
    let sig: Signature = c.key.sign(input.as_bytes());
    format!("{input}.{}", b64(&sig.to_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::{
        ecdsa::{VerifyingKey, signature::Verifier},
        pkcs8::{EncodePrivateKey, LineEnding},
    };

    fn creds() -> (Creds, VerifyingKey) {
        let key = SigningKey::from_bytes(&[7u8; 32].into()).unwrap();
        let vk = *key.verifying_key();
        (Creds { team: "TEAM123456".into(), kid: "KEY1234567".into(), key }, vk)
    }

    #[test]
    fn token_verifies() {
        let (c, vk) = creds();
        let t = developer_token(&c, 1_000_000);
        let parts: Vec<&str> = t.split('.').collect();
        assert_eq!(parts.len(), 3);
        let header: serde_json::Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[0]).unwrap()).unwrap();
        assert_eq!(header["alg"], "ES256");
        assert_eq!(header["kid"], "KEY1234567");
        let claims: serde_json::Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap();
        assert_eq!(claims["iss"], "TEAM123456");
        assert_eq!(claims["exp"].as_u64().unwrap() - claims["iat"].as_u64().unwrap(), TTL);
        let sig_bytes = URL_SAFE_NO_PAD.decode(parts[2]).unwrap();
        assert_eq!(sig_bytes.len(), 64);
        let sig = Signature::from_slice(&sig_bytes).unwrap();
        vk.verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &sig).unwrap();
    }

    #[test]
    fn loads_from_dir() {
        let dir = std::env::temp_dir().join(format!("titan-music-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(load(&dir).err(), Some(Missing::Key));
        let key = SigningKey::from_bytes(&[9u8; 32].into()).unwrap();
        let pem = key.to_pkcs8_pem(LineEnding::LF).unwrap();
        std::fs::write(dir.join("AuthKey_ABCDE12345.p8"), pem.as_bytes()).unwrap();
        assert_eq!(load(&dir).err(), Some(Missing::Team));
        std::fs::write(dir.join("config.json"), r#"{"team_id": "TEAM123456"}"#).unwrap();
        let c = load(&dir).unwrap();
        assert_eq!(c.kid, "ABCDE12345");
        assert_eq!(c.team, "TEAM123456");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
