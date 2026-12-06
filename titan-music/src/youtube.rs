//! YouTube Music through YouTube's official interfaces: the YouTube Data API v3 for search and
//! lists (from here, on worker threads), the IFrame Player API for playing (in the player's page,
//! `?svc=youtube`). Nothing drives music.youtube.com: a driven browser looks automated to Google,
//! which then revoked the user's session at every start (2026-11-28, private/titan-music.md).
//!
//! Google's side is the shared accounts' code (titan-account's google module, as Calendar uses
//! it): the user's own OAuth client from Accounts (client.json), the loopback sign-in with PKCE
//! in the phone's browser, refreshing. Music asks for `youtube.readonly` on a token of its own
//! (token-youtube.json in its config folder, 0600), so the accounts' tokens stay as they are.
//! Every API call carries it (no API key); like Calendar's, a call Google refuses (401) is tried
//! once more with a refreshed token. The Google Cloud project behind the client needs the
//! YouTube Data API v3 turned on.
//!
//! The API has a daily quota (10,000 units by default): a search costs 100, a list 1. YouTube
//! Music's own library ("Liked music", its mixes) isn't in the API; YouTube's liked videos are.

use crate::Item;
use serde_json::Value;
use std::{path::PathBuf, sync::atomic::AtomicBool, time::Duration};
use titan_account::google::{self, Client, Error, SignIn, Token};

const API: &str = "https://www.googleapis.com/youtube/v3";
const SCOPES: &str = "openid email https://www.googleapis.com/auth/youtube.readonly";
const ID: &str = "youtube";

fn dir() -> PathBuf {
    crate::token::config_dir()
}

/// the user's OAuth client, the accounts' (Calendar's, Mail's)
pub fn client() -> Option<Client> {
    Client::load(&titan_account::account::config_dir())
}

pub fn signed_in() -> bool {
    Token::load(&dir(), ID).is_some()
}

pub fn sign_out() {
    let _ = std::fs::remove_file(Token::path(&dir(), ID));
}

/// a sign-in: the page to open in the browser; finish() waits for Google's answer
pub fn begin_sign_in() -> Result<SignIn, String> {
    let c = client().ok_or("No Google OAuth client: set up a Google account in Accounts first")?;
    google::begin_sign_in(&c, google::AUTH_URL, "", SCOPES).map_err(|e| e.to_string())
}

pub fn finish_sign_in(s: SignIn, cancel: &AtomicBool) -> Result<(), String> {
    let c = client().ok_or("No Google OAuth client")?;
    let t = google::finish_sign_in(s, &c, google::TOKEN_URL, Duration::from_secs(300), cancel).map_err(|e| text(&e))?;
    std::fs::create_dir_all(dir()).map_err(|e| e.to_string())?;
    t.save(&dir(), ID).map_err(|e| e.to_string())
}

/// Google's errors, for the header
fn text(e: &Error) -> String {
    match e {
        Error::Http(403, m) if m.contains("quota") => "YouTube's daily quota is used up (it resets at midnight Pacific)".into(),
        Error::Http(403, m) if m.contains("has not been used") || m.contains("disabled") => {
            "Turn on the YouTube Data API v3 in the Google Cloud project of your OAuth client".into()
        }
        Error::SignedOut(_) => "Signed out of YouTube".into(),
        Error::Offline(_) => "No connection".into(),
        e => e.to_string(),
    }
}

/// the access token, refreshed when it has a minute or less left, or when `force`d (refused)
fn access(force: bool) -> Result<String, Error> {
    let t = Token::load(&dir(), ID).ok_or_else(|| Error::SignedOut("not signed in".into()))?;
    if !force && t.expires_at - 60 > crate::spotify::now() as i64 {
        return Ok(t.access_token);
    }
    let c = client().ok_or_else(|| Error::SignedOut("no OAuth client".into()))?;
    let n = google::refresh(&c, &t, google::TOKEN_URL)?;
    let _ = n.save(&dir(), ID);
    Ok(n.access_token)
}

fn call(path: &str, token: &str) -> Result<Value, Error> {
    match crate::spotify::agent().get(&format!("{API}{path}")).set("Authorization", &format!("Bearer {token}")).call() {
        Ok(r) => crate::spotify::json_of(r).map_err(Error::Other),
        Err(ureq::Error::Status(code, r)) => {
            let v = crate::spotify::json_of(r).unwrap_or(Value::Null);
            Err(Error::Http(code, v["error"]["message"].as_str().unwrap_or("").to_string()))
        }
        Err(ureq::Error::Transport(t)) => Err(Error::Offline(t.to_string())),
    }
}

/// GET an API path ("/search?part=snippet&q=…"), once more with a new token if it's refused
pub fn get(path: &str) -> Result<Value, String> {
    let r = match call(path, &access(false).map_err(|e| text(&e))?) {
        Err(Error::Http(401, _)) => call(path, &access(true).map_err(|e| text(&e))?),
        r => r,
    };
    r.map_err(|e| {
        if matches!(e, Error::SignedOut(_)) {
            sign_out();
        }
        text(&e)
    })
}

use crate::spotify::enc;

pub fn search_path(term: &str) -> String {
    format!("/search?part=snippet&type=video,playlist&maxResults=25&q={}", enc(term))
}

/// Listen: the music chart (and the liked videos)
pub fn chart_path() -> &'static str {
    "/videos?part=snippet&chart=mostPopular&videoCategoryId=10&maxResults=25"
}

pub fn liked_path() -> &'static str {
    "/videos?part=snippet&myRating=like&maxResults=50"
}

pub fn playlists_path() -> &'static str {
    "/playlists?part=snippet,contentDetails&mine=true&maxResults=50"
}

/// the liked videos, a collection of their own (played as a list of videos)
pub fn liked() -> Item {
    Item { kind: "yt-liked".into(), id: "liked".into(), title: "Liked videos".into(), subtitle: "Playlist".into(), art: None, secs: None, extra: String::new() }
}

pub fn tracks_path(it: &Item) -> Option<String> {
    match it.kind.as_str() {
        "yt-playlist" => Some(format!("/playlistItems?part=snippet&maxResults=50&playlistId={}", enc(&it.id))),
        "yt-liked" => Some(liked_path().to_string()),
        _ => None,
    }
}

/// the API's titles come HTML-escaped
fn unhtml(s: &str) -> String {
    s.replace("&quot;", "\"").replace("&#39;", "'").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}

/// "Artist - Topic" (YouTube's auto-made music channels) as the artist
fn channel(s: &str) -> String {
    unhtml(s.strip_suffix(" - Topic").unwrap_or(s))
}

fn thumb(snippet: &Value) -> Option<String> {
    let t = &snippet["thumbnails"];
    ["high", "medium", "standard", "default"].iter().find_map(|k| t[*k]["url"].as_str()).map(str::to_string)
}

fn video(id: &str, s: &Value) -> Option<Item> {
    let title = unhtml(s["title"].as_str().unwrap_or(""));
    // a deleted or private video in a playlist
    if id.is_empty() || matches!(title.as_str(), "Deleted video" | "Private video") {
        return None;
    }
    let ch = s["videoOwnerChannelTitle"].as_str().or(s["channelTitle"].as_str()).unwrap_or("");
    Some(Item { kind: "yt-video".into(), id: id.into(), title, subtitle: channel(ch), art: thumb(s), secs: None, extra: String::new() })
}

fn playlist(id: &str, s: &Value, count: Option<u64>) -> Item {
    let n = count.map(|n| format!("{n} videos")).unwrap_or_default();
    Item {
        kind: "yt-playlist".into(),
        id: id.into(),
        title: unhtml(s["title"].as_str().unwrap_or("")),
        subtitle: crate::join_dot(&["Playlist", &channel(s["channelTitle"].as_str().unwrap_or("")), &n]),
        art: thumb(s),
        secs: None,
        extra: id.into(),
    }
}

/// a page of the API as items: search results, videos, playlists, playlist items
pub fn items(page: &Value) -> Vec<Item> {
    let mut out: Vec<Item> = Vec::new();
    for e in page["items"].as_array().into_iter().flatten() {
        let s = &e["snippet"];
        let it = match (e["kind"].as_str().unwrap_or(""), &e["id"]) {
            ("youtube#searchResult", id) => match id["kind"].as_str() {
                Some("youtube#video") => video(id["videoId"].as_str().unwrap_or(""), s),
                Some("youtube#playlist") => id["playlistId"].as_str().map(|p| playlist(p, s, None)),
                _ => None,
            },
            ("youtube#video", Value::String(id)) => video(id, s),
            ("youtube#playlistItem", _) => video(s["resourceId"]["videoId"].as_str().unwrap_or(""), s),
            ("youtube#playlist", Value::String(id)) => Some(playlist(id, s, e["contentDetails"]["itemCount"].as_u64())),
            _ => None,
        };
        if let Some(it) = it
            && !out.iter().any(|x| x.kind == it.kind && x.id == it.id)
        {
            out.push(it);
        }
    }
    out
}

/// a search's answer by kind
pub fn search_sections(v: &Value) -> Vec<(String, Vec<Item>)> {
    let (videos, lists): (Vec<Item>, Vec<Item>) = items(v).into_iter().partition(|i| i.kind == "yt-video");
    [("Videos", videos), ("Playlists", lists)].into_iter().filter(|(_, l)| !l.is_empty()).map(|(t, l)| (t.to_string(), l)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pages_as_items() {
        let search = json!({ "items": [
            { "kind": "youtube#searchResult", "id": { "kind": "youtube#video", "videoId": "v1" },
              "snippet": { "title": "Rock &amp; Roll", "channelTitle": "Someone - Topic",
                           "thumbnails": { "default": { "url": "https://i.ytimg.com/vi/v1/default.jpg" }, "high": { "url": "https://i.ytimg.com/vi/v1/hqdefault.jpg" } } } },
            { "kind": "youtube#searchResult", "id": { "kind": "youtube#playlist", "playlistId": "PL1" },
              "snippet": { "title": "Mix", "channelTitle": "Me" } },
            { "kind": "youtube#searchResult", "id": { "kind": "youtube#channel", "channelId": "UC1" }, "snippet": { "title": "A channel" } }
        ] });
        let s = search_sections(&search);
        assert_eq!(s.len(), 2);
        let v = &s[0].1[0];
        assert_eq!((v.title.as_str(), v.subtitle.as_str(), v.art.as_deref()), ("Rock & Roll", "Someone", Some("https://i.ytimg.com/vi/v1/hqdefault.jpg")));
        assert_eq!((s[1].0.as_str(), s[1].1[0].id.as_str(), s[1].1[0].subtitle.as_str()), ("Playlists", "PL1", "Playlist · Me"));
        let items_page = json!({ "items": [
            { "kind": "youtube#playlistItem", "snippet": { "title": "Song", "videoOwnerChannelTitle": "Band", "resourceId": { "videoId": "v2" } } },
            { "kind": "youtube#playlistItem", "snippet": { "title": "Deleted video", "resourceId": { "videoId": "v3" } } }
        ] });
        let l = items(&items_page);
        assert_eq!((l.len(), l[0].id.as_str(), l[0].subtitle.as_str()), (1, "v2", "Band"));
        let mine = json!({ "items": [ { "kind": "youtube#playlist", "id": "PL2", "snippet": { "title": "Gym", "channelTitle": "Me" }, "contentDetails": { "itemCount": 12 } } ] });
        assert_eq!(items(&mine)[0].subtitle, "Playlist · Me · 12 videos");
    }

    #[test]
    fn errors_read() {
        assert!(text(&Error::Http(403, "YouTube Data API v3 has not been used in project 1 before or it is disabled".into())).starts_with("Turn on"));
        assert!(text(&Error::Http(403, "The request cannot be completed because you have exceeded your quota.".into())).contains("quota"));
    }
}
