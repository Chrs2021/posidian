//! Spotify: its Web API for browsing (from here, on worker threads) and its Web Playback SDK for
//! playing (in the player's page, Chromium with Widevine, as a Spotify Connect device the app
//! starts things on through the Web API).
//!
//! Spotify lets only Premium accounts use either: the SDK needs Premium, and since February 2026
//! a developer app in Development Mode needs a Premium owner (one app each, five users). So it's
//! the user's own app, like Apple Music's key: its Client ID in `spotify.json` in the app's
//! config folder (`{"client_id": "…"}`), with `http://127.0.0.1/callback` as a redirect URI (a
//! loopback address may take any port: the bridge's). Without a Client ID nothing of Spotify
//! shows in the app.
//!
//! Sign-in: OAuth's authorization code with PKCE (no client secret), in the Web app; the answer
//! comes back to the bridge's /callback. The tokens are kept in `spotify-token.json` (0600).

use crate::Item;
use base64::Engine as _;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    io::Read,
    path::PathBuf,
    sync::Mutex,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const ACCOUNTS: &str = "https://accounts.spotify.com";
const API: &str = "https://api.spotify.com/v1";
const SCOPES: &str = "streaming user-read-email user-read-private user-read-playback-state user-modify-playback-state \
                      user-library-read playlist-read-private playlist-read-collaborative user-read-recently-played";

fn dir() -> PathBuf {
    crate::token::config_dir()
}

/// the user's developer app, if they've set one up
pub fn client_id() -> Option<String> {
    let v: Value = serde_json::from_slice(&std::fs::read(dir().join("spotify.json")).ok()?).ok()?;
    let id = v["client_id"].as_str()?.trim().to_string();
    (id.len() >= 16 && id.chars().all(|c| c.is_ascii_alphanumeric())).then_some(id)
}

pub(crate) fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

pub(crate) fn b64url(b: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

pub(crate) fn random(n: usize) -> Vec<u8> {
    let mut b = vec![0u8; n];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        let _ = f.read_exact(&mut b);
    }
    b
}

pub fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect()
}

/// a sign-in under way: what the answer must carry back
pub struct Pending {
    pub verifier: String,
    pub state: String,
    pub redirect: String,
}

/// the page to sign in on, and what to check the answer against
pub fn authorize(client_id: &str, redirect: &str) -> (String, Pending) {
    let verifier = b64url(&random(48));
    let state = b64url(&random(16));
    let challenge = b64url(&Sha256::digest(verifier.as_bytes()));
    let url = format!(
        "{ACCOUNTS}/authorize?response_type=code&client_id={}&scope={}&redirect_uri={}&state={}&code_challenge_method=S256&code_challenge={}",
        enc(client_id),
        enc(SCOPES),
        enc(redirect),
        enc(&state),
        challenge
    );
    (url, Pending { verifier, state, redirect: redirect.to_string() })
}

/// the query of the callback: (code, state), or Spotify's error
pub fn callback_params(query: &str) -> Result<(String, String), String> {
    let mut code = None;
    let mut state = None;
    let mut error = None;
    for kv in query.split('&') {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        let v = unescape(v);
        match k {
            "code" => code = Some(v),
            "state" => state = Some(v),
            "error" => error = Some(v),
            _ => {}
        }
    }
    if let Some(e) = error {
        return Err(if e == "access_denied" { "Sign-in was cancelled".into() } else { e });
    }
    Ok((code.ok_or("no code")?, state.ok_or("no state")?))
}

fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => {
                match u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or(""), 16) {
                    Ok(x) => {
                        out.push(x);
                        i += 2;
                    }
                    Err(_) => out.push(b'%'),
                }
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[derive(Clone, Debug, Default)]
struct Tokens {
    access: String,
    refresh: String,
    /// when the access token runs out, s since the epoch
    expires: u64,
}

fn token_path() -> PathBuf {
    dir().join("spotify-token.json")
}

fn load_tokens() -> Option<Tokens> {
    let v: Value = serde_json::from_slice(&std::fs::read(token_path()).ok()?).ok()?;
    let refresh = v["refresh_token"].as_str()?.to_string();
    Some(Tokens { access: v["access_token"].as_str().unwrap_or("").into(), refresh, expires: v["expires"].as_u64().unwrap_or(0) })
}

fn save_tokens(t: &Tokens) {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    let _ = std::fs::create_dir_all(dir());
    let p = token_path();
    let tmp = p.with_extension("part");
    let body = json!({ "access_token": t.access, "refresh_token": t.refresh, "expires": t.expires }).to_string();
    let ok = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp).and_then(|mut f| f.write_all(body.as_bytes()));
    if ok.is_ok() {
        let _ = std::fs::rename(&tmp, &p);
    }
}

pub fn signed_in() -> bool {
    load_tokens().is_some()
}

pub fn sign_out() {
    let _ = std::fs::remove_file(token_path());
}

pub(crate) fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(10)).timeout(Duration::from_secs(30)).user_agent("titan-music/0.1").build()
}

/// a response's JSON body (at most 8 MB)
pub(crate) fn json_of(r: ureq::Response) -> Result<Value, String> {
    let mut b = Vec::new();
    r.into_reader().take(8 << 20).read_to_end(&mut b).map_err(|e| e.to_string())?;
    serde_json::from_slice(&b).map_err(|e| format!("a bad answer: {e}"))
}

fn error_text(e: ureq::Error) -> String {
    match e {
        ureq::Error::Status(code, r) => {
            let body: Value = json_of(r).unwrap_or(Value::Null);
            let msg = body["error"]["message"].as_str().or(body["error_description"].as_str()).or(body["error"].as_str()).unwrap_or("").to_string();
            match code {
                401 => "Not signed in to Spotify".into(),
                403 if msg.to_ascii_lowercase().contains("premium") => "Needs Spotify Premium".into(),
                404 if msg.to_ascii_lowercase().contains("device") => "The player isn't connected to Spotify".into(),
                429 => "Spotify: too many requests, try again soon".into(),
                _ if msg.is_empty() => format!("Spotify answered {code}"),
                _ => format!("Spotify: {msg}"),
            }
        }
        e => format!("Spotify: {e}"),
    }
}

fn token_request(form: &[(&str, &str)]) -> Result<Tokens, String> {
    let r = agent().post(&format!("{ACCOUNTS}/api/token")).send_form(form).map_err(error_text)?;
    let v = json_of(r)?;
    let access = v["access_token"].as_str().ok_or("no access token")?.to_string();
    Ok(Tokens {
        access,
        refresh: v["refresh_token"].as_str().unwrap_or("").to_string(),
        expires: now() + v["expires_in"].as_u64().unwrap_or(3600).saturating_sub(60),
    })
}

/// the sign-in's code for tokens, kept
pub fn exchange(client_id: &str, code: &str, p: &Pending) -> Result<(), String> {
    let t = token_request(&[
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", &p.redirect),
        ("client_id", client_id),
        ("code_verifier", &p.verifier),
    ])?;
    if t.refresh.is_empty() {
        return Err("Spotify gave no refresh token".into());
    }
    save_tokens(&t);
    *TOKENS.lock().unwrap() = Some(t);
    Ok(())
}

static TOKENS: Mutex<Option<Tokens>> = Mutex::new(None);

/// a valid access token, refreshed when it's run out (for the API here and the page's SDK)
pub fn access_token() -> Result<String, String> {
    let mut g = TOKENS.lock().unwrap();
    if g.is_none() {
        *g = load_tokens();
    }
    let Some(t) = g.clone() else { return Err("Not signed in to Spotify".into()) };
    if !t.access.is_empty() && t.expires > now() {
        return Ok(t.access);
    }
    let id = client_id().ok_or("No Spotify Client ID")?;
    let mut n = token_request(&[("grant_type", "refresh_token"), ("refresh_token", &t.refresh), ("client_id", &id)]).inspect_err(|e| {
        if e.contains("invalid_grant") || e.contains("revoked") {
            sign_out();
        }
    })?;
    // Spotify may rotate the refresh token
    if n.refresh.is_empty() {
        n.refresh = t.refresh;
    }
    save_tokens(&n);
    let access = n.access.clone();
    *g = Some(n);
    Ok(access)
}

/// GET an API path ("/me/playlists?limit=50")
pub fn get(path: &str) -> Result<Value, String> {
    let t = access_token()?;
    let r = agent().get(&format!("{API}{path}")).set("Authorization", &format!("Bearer {t}")).call().map_err(error_text)?;
    json_of(r)
}

/// PUT to an API path, with a JSON body or none
pub fn put(path: &str, body: Option<Value>) -> Result<Value, String> {
    let t = access_token()?;
    let req = agent().put(&format!("{API}{path}")).set("Authorization", &format!("Bearer {t}"));
    let r = match body {
        Some(b) => req.set("Content-Type", "application/json").send_string(&b.to_string()),
        None => req.set("Content-Length", "0").call(),
    }
    .map_err(error_text)?;
    Ok(json_of(r).unwrap_or(Value::Null))
}

/// start something on the player (the page's Connect device): a context (album, playlist) at a
/// track, or a list of tracks
pub fn play(device: &str, context: Option<&str>, uris: &[String], offset: usize, shuffle: bool) -> Result<Value, String> {
    let d = enc(device);
    put(&format!("/me/player/shuffle?state={shuffle}&device_id={d}"), None).ok();
    let body = match context {
        Some(c) => json!({ "context_uri": c, "offset": { "position": offset } }),
        None => json!({ "uris": uris, "offset": { "position": offset.min(uris.len().saturating_sub(1)) } }),
    };
    put(&format!("/me/player/play?device_id={d}"), Some(body))
}

fn largest_image(v: &Value) -> Option<String> {
    let imgs = v["images"].as_array()?;
    imgs.iter().max_by_key(|i| i["width"].as_u64().unwrap_or(0)).or(imgs.first()).and_then(|i| i["url"].as_str()).map(str::to_string)
}

fn names(v: &Value) -> String {
    v.as_array().map(|a| a.iter().filter_map(|x| x["name"].as_str()).collect::<Vec<_>>().join(", ")).unwrap_or_default()
}

/// one object of the API as an item: a track, an album, a playlist
pub fn item(v: &Value) -> Option<Item> {
    let id = v["id"].as_str()?.to_string();
    let title = v["name"].as_str().unwrap_or("").to_string();
    let uri = v["uri"].as_str().unwrap_or("").to_string();
    Some(match v["type"].as_str()? {
        "track" => Item {
            kind: "sp-track".into(),
            id,
            title,
            subtitle: names(&v["artists"]),
            art: largest_image(&v["album"]),
            secs: v["duration_ms"].as_u64().map(|ms| ms / 1000),
            extra: uri,
        },
        "album" => Item {
            kind: "sp-album".into(),
            id,
            title,
            subtitle: crate::join_dot(&["Album", &names(&v["artists"])]),
            art: largest_image(v),
            secs: None,
            extra: uri,
        },
        "playlist" => Item {
            kind: "sp-playlist".into(),
            id,
            title,
            subtitle: crate::join_dot(&["Playlist", v["owner"]["display_name"].as_str().unwrap_or("")]),
            art: largest_image(v),
            secs: None,
            extra: uri,
        },
        _ => return None,
    })
}

/// a page of the API (`items`, each the object or wrapping it as `track`, `item` or `album`) as
/// items, each once
pub fn items(page: &Value) -> Vec<Item> {
    let list = page["items"].as_array().or(page.as_array());
    let mut out: Vec<Item> = Vec::new();
    for e in list.into_iter().flatten() {
        let o = [&e["item"], &e["track"], &e["album"]].into_iter().find(|x| x.is_object()).unwrap_or(e);
        if let Some(it) = item(o)
            && !out.iter().any(|x| x.id == it.id)
        {
            out.push(it);
        }
    }
    out
}

/// "Liked Songs", a collection of its own
pub fn liked() -> Item {
    Item { kind: "sp-liked".into(), id: "liked".into(), title: "Liked Songs".into(), subtitle: "Playlist".into(), art: None, secs: None, extra: String::new() }
}

/// the path of a collection's tracks
pub fn tracks_path(it: &Item) -> Option<String> {
    Some(match it.kind.as_str() {
        "sp-album" => format!("/albums/{}/tracks?limit=50", enc(&it.id)),
        "sp-playlist" => format!("/playlists/{}/items?limit=100", enc(&it.id)),
        "sp-liked" => "/me/tracks?limit=50".into(),
        _ => return None,
    })
}

pub fn search_path(term: &str) -> String {
    format!("/search?q={}&type=track,album,playlist&limit=10", enc(term))
}

/// a search's answer: (title, items) by kind
pub fn search_sections(v: &Value) -> Vec<(String, Vec<Item>)> {
    [("tracks", "Songs"), ("albums", "Albums"), ("playlists", "Playlists")]
        .into_iter()
        .map(|(k, t)| (t.to_string(), items(&v[k])))
        .filter(|(_, l)| !l.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_and_callback() {
        let (url, p) = authorize("0123456789abcdef0123456789abcdef", "http://127.0.0.1:4567/callback");
        assert!(url.starts_with("https://accounts.spotify.com/authorize?response_type=code&client_id=0123456789abcdef"));
        assert!(url.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A4567%2Fcallback"));
        assert!(url.contains(&format!("code_challenge={}", b64url(&Sha256::digest(p.verifier.as_bytes())))));
        assert!(p.verifier.len() >= 43);
        let (c, s) = callback_params(&format!("code=AQB%2Fx-y&state={}", p.state)).unwrap();
        assert_eq!((c.as_str(), s.as_str()), ("AQB/x-y", p.state.as_str()));
        assert_eq!(callback_params("error=access_denied&state=x").unwrap_err(), "Sign-in was cancelled");
    }

    #[test]
    fn items_of_pages() {
        let recent = json!({ "items": [
            { "track": { "type": "track", "id": "t1", "name": "Song", "uri": "spotify:track:t1", "duration_ms": 200500,
                "artists": [ { "name": "A" }, { "name": "B" } ],
                "album": { "images": [ { "url": "https://i.scdn.co/image/small", "width": 64 }, { "url": "https://i.scdn.co/image/big", "width": 640 } ] } } },
            { "track": { "type": "track", "id": "t1", "name": "Song again", "uri": "spotify:track:t1" } }
        ] });
        let l = items(&recent);
        assert_eq!(l.len(), 1, "played twice, listed once");
        assert_eq!((l[0].subtitle.as_str(), l[0].secs, l[0].art.as_deref()), ("A, B", Some(200), Some("https://i.scdn.co/image/big")));
        // a playlist's items since February 2026 (`item`), and the albums the user saved
        let pl = json!({ "items": [ { "item": { "type": "track", "id": "t2", "name": "X", "uri": "spotify:track:t2" } }, { "item": null } ] });
        assert_eq!(items(&pl)[0].id, "t2");
        let saved = json!({ "items": [ { "album": { "type": "album", "id": "a1", "name": "LP", "uri": "spotify:album:a1", "artists": [ { "name": "C" } ] } } ] });
        assert_eq!(items(&saved)[0].subtitle, "Album · C");
        let search = json!({ "tracks": { "items": [] }, "playlists": { "items": [ null, { "type": "playlist", "id": "p1", "name": "Mix", "owner": { "display_name": "me" } } ] } });
        let s = search_sections(&search);
        assert_eq!((s.len(), s[0].0.as_str(), s[0].1[0].subtitle.as_str()), (1, "Playlists", "Playlist · me"));
    }
}
