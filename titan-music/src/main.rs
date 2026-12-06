//! titan-music: Apple Music, YouTube Music and Spotify for the Titan Pocket (GTK 4, titan-ui).
//! One service at a time (the header's button picks it; the choice is kept in `service`); each
//! plays in the same windowless Chromium, so one profile holds the sign-ins:
//! - Apple Music: below.
//! - YouTube Music: YouTube's embedded player in this app's page, YouTube's Data API from here
//!   (youtube.rs), signed in with the accounts' Google OAuth client (as Calendar is).
//! - Spotify: its Web Playback SDK in this app's page, its Web API from here (spotify.rs); shown
//!   only once the user's own Spotify developer app (its Client ID) is set up.
//!
//! The music plays in a player the app starts: MusicKit JS v3 in Chromium (titan-music-player,
//! as the browser user, on Chromium's headless Ozone platform: no window, but audio to the
//! default PipeWire sink), whose Widevine CDM decrypts Apple's streams. The app drives it over
//! a bridge on 127.0.0.1 (bridge.rs, player.html): browsing (the Apple Music API through
//! MusicKit, so the player holds the only sign-in), the queue, play, pause, skip and seek, and
//! the player reports what plays.
//!
//! Signing in needs two things. The developer token is signed here with the user's own MusicKit
//! key (token.rs; their Apple Developer account). The user token comes from signing in with an
//! Apple ID once, in a Chromium window on the player's profile (titan-music-player --visible);
//! MusicKit keeps it there.
//!
//! What plays is on the lock screen (with its buttons; nowplaying.rs) and on a Home pill.
//! The music stops when the window closes. Keys: Space play/pause, S search, N next,
//! P previous, Esc back.

mod art;
mod bridge;
mod nowplaying;
mod spotify;
mod token;
mod youtube;

use bridge::Bridge;
use gtk::{gdk, glib, pango, prelude::*};
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    os::unix::process::CommandExt,
    process::{Child, Command, Stdio},
    rc::{Rc, Weak},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use titan_ui::{
    app, assets,
    frame::{self, AppWindow},
    glass::GlassButton,
    nav::NavSlider,
    slider::WaterSlider,
    theme, water,
};

const PLAYER: &str = "/usr/local/bin/titan-music-player";
const PAGE: &str = include_str!("player.html");
/// the player has this long to load MusicKit and report, s
const READY_S: u32 = 60;

const CSS: &str = "
.title { font-size: 21px; }
.detail { font-size: 16px; color: rgba(255, 255, 255, 0.78); }
.message { font-size: 19px; }
.empty { font-size: 18px; color: rgba(255, 255, 255, 0.70); }
.bigname { font-size: 26px; font-weight: bold; }
.nptitle { font-size: 25px; font-weight: bold; }
.npartist { font-size: 20px; color: rgba(255, 255, 255, 0.85); }
.time { font-size: 16px; color: rgba(255, 255, 255, 0.78); }
.num { font-size: 16px; color: rgba(255, 255, 255, 0.6); min-width: 28px; }
.error { color: #FF6B7A; }
.art { border-radius: 10px; background: rgba(255, 255, 255, 0.10); }
entry.search { min-height: 58px; font-size: 22px; }
list row { min-height: 76px; padding: 0 10px; }
";

// 24-unit stroke icons the theme doesn't have
const ICON_NEXT: &str = "M5 5l10 7-10 7zM19 5v14";
const ICON_PREV: &str = "M19 5L9 12l10 7zM5 5v14";
const ICON_LISTEN: &str = "M4 15v-3a8 8 0 0 1 16 0v3M4 15h3v6H5.5A1.5 1.5 0 0 1 4 19.5zM20 15h-3v6h1.5a1.5 1.5 0 0 0 1.5-1.5z";
const ICON_LIBRARY: &str = "M4 4h4v16H4zM10 4h4v16h-4zM16.5 5.2l3.4-.9 3 15.4-3.4.9z";
const ICON_PLAYING: &str = "M9 18V6l11-2v12M9 18a3 3 0 1 1-6 0a3 3 0 0 1 6 0zM20 16a3 3 0 1 1-6 0a3 3 0 0 1 6 0z";
/// the navigation's sections, in order: their pages
const TAB_PAGES: [&str; 4] = ["home", "library", "search", "playing"];
/// the header's button: the services
const ICON_SERVICES: &str = "M4 8h13M13 4l4 4-4 4M20 16H7M11 12l-4 4 4 4";
const ICON_SHUFFLE: &str = "M3 7h4l10 10h4M3 17h4l3-3M14 10l3-3h4M18 4l3 3-3 3M18 14l3 3-3 3";

/// something to play or open: in Apple Music a song, an album, a playlist, a station (catalog or
/// library; kinds as Apple's API names them); `sp-…` Spotify's (spotify.rs), `yt-…` YouTube
/// Music's (ytm.rs)
#[derive(Clone, Debug, PartialEq)]
struct Item {
    kind: String,
    id: String,
    title: String,
    subtitle: String,
    art: Option<String>,
    secs: Option<u64>,
    /// Spotify: the URI; YouTube Music: the list a song plays in, a playlist's or mix's ID
    extra: String,
}

impl Item {
    fn from_resource(v: &Value) -> Option<Item> {
        let kind = v["type"].as_str()?.to_string();
        let id = v["id"].as_str()?.to_string();
        let a = &v["attributes"];
        let title = a["name"].as_str().unwrap_or("").to_string();
        let artist = a["artistName"].as_str().or(a["curatorName"].as_str()).unwrap_or("");
        let subtitle = match kind.as_str() {
            "songs" | "library-songs" => artist.to_string(),
            "albums" | "library-albums" => join_dot(&["Album", artist]),
            "playlists" | "library-playlists" => join_dot(&["Playlist", artist]),
            "stations" => "Station".to_string(),
            "artists" | "music-videos" | "library-artists" => return None,
            _ => artist.to_string(),
        };
        Some(Item {
            kind,
            id,
            title,
            subtitle,
            art: a["artwork"]["url"].as_str().map(str::to_string),
            secs: a["durationInMillis"].as_u64().map(|ms| ms / 1000),
            extra: String::new(),
        })
    }

    fn is_song(&self) -> bool {
        self.kind.ends_with("songs") || self.kind == "sp-track" || self.kind == "yt-song"
    }

    fn is_collection(&self) -> bool {
        self.kind.ends_with("albums")
            || self.kind.ends_with("playlists")
            || matches!(self.kind.as_str(), "sp-album" | "sp-playlist" | "sp-liked" | "yt-album" | "yt-playlist")
    }

    /// what MusicKit's setQueue takes for it
    fn queue(&self) -> Value {
        let key = if self.kind.ends_with("albums") {
            "album"
        } else if self.kind.ends_with("playlists") {
            "playlist"
        } else if self.kind == "stations" {
            "station"
        } else {
            "song"
        };
        json!({ key: self.id })
    }

    /// the API path of a collection's tracks
    fn tracks_path(&self) -> Option<String> {
        Some(match self.kind.as_str() {
            "albums" => format!("/v1/catalog/{{{{storefrontId}}}}/albums/{}/tracks", self.id),
            "playlists" => format!("/v1/catalog/{{{{storefrontId}}}}/playlists/{}/tracks", self.id),
            "library-albums" => format!("/v1/me/library/albums/{}/tracks", self.id),
            "library-playlists" => format!("/v1/me/library/playlists/{}/tracks", self.id),
            _ => return None,
        })
    }
}

fn join_dot(parts: &[&str]) -> String {
    parts.iter().filter(|p| !p.is_empty()).copied().collect::<Vec<_>>().join(" · ")
}

fn items(data: &Value) -> Vec<Item> {
    data["data"].as_array().map(|a| a.iter().filter_map(Item::from_resource).collect()).unwrap_or_default()
}

fn clock(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

fn now_nanos() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
}

fn now_s() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn label(text: &str, css: &[&str], xalign: f32) -> gtk::Label {
    theme::label(text, css, xalign)
}

fn wrapped(text: &str, css: &[&str]) -> gtk::Label {
    let l = label(text, css, 0.0);
    l.set_wrap(true);
    l.set_wrap_mode(pango::WrapMode::WordChar);
    l
}

fn ellipsized(text: &str, css: &[&str]) -> gtk::Label {
    let l = label(text, css, 0.0);
    l.set_ellipsize(pango::EllipsizeMode::End);
    l
}

/// a square picture for artwork, px wide
fn art_picture(px: i32) -> gtk::Picture {
    let p = gtk::Picture::new();
    p.set_content_fit(gtk::ContentFit::Cover);
    p.set_size_request(px, px);
    p.set_can_shrink(true);
    p.set_halign(gtk::Align::Center);
    p.set_valign(gtk::Align::Center);
    p.add_css_class("art");
    p.set_overflow(gtk::Overflow::Hidden);
    p
}

fn clear(b: &impl IsA<gtk::Widget>) {
    while let Some(c) = b.as_ref().first_child() {
        c.unparent();
    }
}

fn clear_list(lb: &gtk::ListBox) {
    while let Some(c) = lb.first_child() {
        lb.remove(&c);
    }
}

/// YouTube Music and Spotify are paused (the user, 2026-11-28: Apple Music is the one service
/// that works honestly here): their code stays, Music offers Apple Music alone and the header's
/// service button is hidden. private/titan-music.md
const OTHERS_PAUSED: bool = true;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Svc {
    Apple,
    YouTube,
    Spotify,
}

impl Svc {
    fn name(self) -> &'static str {
        match self {
            Svc::Apple => "Apple Music",
            Svc::YouTube => "YouTube Music",
            Svc::Spotify => "Spotify",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Svc::Apple => "apple",
            Svc::YouTube => "youtube",
            Svc::Spotify => "spotify",
        }
    }

    /// the services to pick from: Spotify only with the user's own developer app
    fn offered() -> Vec<Svc> {
        let mut v = vec![Svc::Apple];
        if OTHERS_PAUSED {
            return v;
        }
        v.push(Svc::YouTube);
        if spotify::client_id().is_some() {
            v.push(Svc::Spotify);
        }
        v
    }

    /// the one picked last; at first Apple Music if its key is there, else YouTube Music
    fn saved() -> Svc {
        let k = std::fs::read_to_string(token::config_dir().join("service")).unwrap_or_default();
        let offered = Svc::offered();
        match offered.iter().find(|s| s.key() == k.trim()) {
            Some(s) => *s,
            None => Svc::Apple,
        }
    }

    fn save(self) {
        let _ = std::fs::create_dir_all(token::config_dir());
        let _ = std::fs::write(token::config_dir().join("service"), self.key());
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Phase {
    /// no key or team ID yet (Apple Music)
    Setup,
    Starting,
    /// the player runs, without an Apple ID
    SignIn,
    /// the sign-in window is open
    SigningIn,
    Ready,
    Failed,
}

type Reply = Box<dyn FnOnce(&Rc<Music>, Result<Value, String>)>;

/// a question for the service: Apple's API path and parameters (through MusicKit), Spotify's
/// API path, YouTube's Data API path
enum Query {
    Apple(String, Value),
    Spotify(String),
    YouTube(String),
}

/// the pages of lists
#[derive(Clone, Copy)]
enum Which {
    Home,
    Library,
    Search,
}

struct Music {
    win: AppWindow,
    svc: Cell<Svc>,
    /// a YouTube sign-in under way (set: give up)
    yt_cancel: RefCell<Option<std::sync::Arc<std::sync::atomic::AtomicBool>>>,
    /// Spotify: the page's Connect device, a sign-in under way
    sp_device: RefCell<Option<String>>,
    sp_pending: RefCell<Option<spotify::Pending>>,
    svc_list: gtk::Box,
    bridge: Bridge,
    art: art::Art,
    stack: gtk::Stack,
    history: RefCell<Vec<String>>,
    phase: Cell<Phase>,
    token: RefCell<Option<String>>,
    child: RefCell<Option<Child>>,
    /// counts player starts, so a stale start's timeout does nothing
    generation: Cell<u32>,
    pending: RefCell<HashMap<u64, Reply>>,
    next_id: Cell<u64>,
    textures: RefCell<HashMap<String, gdk::Texture>>,
    waiting: RefCell<HashMap<String, Vec<glib::WeakRef<gtk::Picture>>>>,
    nav: NavSlider,
    lib_lists: gtk::Box,
    lib_items: RefCell<Vec<Vec<Item>>>,
    // the setup page
    setup_title: gtk::Label,
    setup_text: gtk::Label,
    setup_btn: GlassButton,
    // home
    mini: gtk::Box,
    mini_art: gtk::Picture,
    mini_title: gtk::Label,
    mini_artist: gtk::Label,
    mini_toggle: GlassButton,
    home_lists: gtk::Box,
    home_items: RefCell<Vec<Vec<Item>>>,
    // a collection
    col_item: RefCell<Option<Item>>,
    col_art: gtk::Picture,
    col_title: gtk::Label,
    col_sub: gtk::Label,
    col_msg: gtk::Label,
    col_tracks: gtk::ListBox,
    col_data: RefCell<Vec<Item>>,
    col_play: GlassButton,
    col_shuffle: GlassButton,
    // search
    search_entry: gtk::Entry,
    search_msg: gtk::Label,
    search_results: gtk::Box,
    search_items: RefCell<Vec<Vec<Item>>>,
    search_seq: Cell<u64>,
    search_timer: RefCell<Option<glib::SourceId>>,
    // now playing
    np_art: gtk::Picture,
    np_title: gtk::Label,
    np_artist: gtk::Label,
    np_pos: WaterSlider,
    np_time: gtk::Label,
    np_count: gtk::Label,
    np_toggle: GlassButton,
    np_prev: GlassButton,
    np_next: GlassButton,
    np_dur: Rc<Cell<f64>>,
    /// the slider was moved by the player, not a finger
    np_setting: Cell<bool>,
    seek_timer: RefCell<Option<glib::SourceId>>,
    playing: Cell<bool>,
    item_id: RefCell<Option<String>>,
    /// the artwork template of what plays
    item_art: RefCell<Option<String>>,
    /// what the lock screen and Home were last told
    told: RefCell<Option<nowplaying::Now>>,
    pill: RefCell<String>,
    glance: RefCell<titan_glance::Client>,
}

thread_local! {
    static APP: RefCell<Weak<Music>> = RefCell::new(Weak::new());
}

/// run f with the app on GTK's thread (from the bridge's and the artwork's threads)
fn on_main<F: FnOnce(&Rc<Music>) + Send + 'static>(f: F) {
    glib::MainContext::default().invoke(move || {
        if let Some(m) = APP.with(|a| a.borrow().upgrade()) {
            f(&m);
        }
    });
}

/// a list of items: a row each (artwork, title, subtitle)
fn item_list(items: &[Item], m: &Rc<Music>, numbered: bool) -> gtk::ListBox {
    let lb = gtk::ListBox::new();
    lb.set_selection_mode(gtk::SelectionMode::None);
    lb.set_activate_on_single_click(true);
    fill_list(&lb, items, m, numbered);
    lb
}

fn fill_list(lb: &gtk::ListBox, items: &[Item], m: &Rc<Music>, numbered: bool) {
    clear_list(lb);
    for (i, it) in items.iter().enumerate() {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        row.set_margin_top(6);
        row.set_margin_bottom(6);
        if numbered {
            let n = label(&(i + 1).to_string(), &["num"], 1.0);
            n.set_valign(gtk::Align::Center);
            row.append(&n);
        } else {
            let pic = art_picture(56);
            if let Some(a) = &it.art {
                m.load_art(&pic, a, 112);
            }
            row.append(&pic);
        }
        let texts = gtk::Box::new(gtk::Orientation::Vertical, 2);
        texts.set_hexpand(true);
        texts.set_valign(gtk::Align::Center);
        texts.append(&ellipsized(&it.title, &["title"]));
        if !it.subtitle.is_empty() {
            texts.append(&ellipsized(&it.subtitle, &["detail"]));
        }
        row.append(&texts);
        if let Some(s) = it.secs {
            let t = label(&clock(s as f64), &["time"], 1.0);
            t.set_valign(gtk::Align::Center);
            row.append(&t);
        }
        lb.append(&row);
    }
}

impl Music {
    fn new(application: &gtk::Application) -> Rc<Music> {
        let win = AppWindow::new(application, "Music", Some(" "), None);
        theme::add_css(&WidgetExt::display(&win), CSS);
        let nav = NavSlider::new(
            &[("Listen", ICON_LISTEN), ("Library", ICON_LIBRARY), ("Search", assets::icon("search")), ("Playing", ICON_PLAYING)],
            0,
        );
        nav.set_margin_bottom(8);
        nav.set_visible(false);
        win.body().append(&nav);

        let bridge = Bridge::start(
            |name| {
                // Spotify's SDK asks for its token (refreshed here when it has run out)
                if name == "sp-token" {
                    return spotify::access_token().ok().map(|t| ("text/plain", t.into_bytes()));
                }
                if name == "session.json" {
                    let body = std::fs::read(session_path()).unwrap_or_else(|_| b"{}".to_vec());
                    return Some(("application/json", body));
                }
                if name != "player.html" {
                    return None;
                }
                // the token, made on GTK's thread, waits in TOKEN_FOR_PAGE
                let token = TOKEN_FOR_PAGE.lock().unwrap().clone();
                Some(("text/html; charset=utf-8", PAGE.replace("%%DEVELOPER_TOKEN%%", &token).into_bytes()))
            },
            |v| on_main(move |m| m.on_up(v)),
        )
        .expect("a port on 127.0.0.1");
        let art = art::Art::new(|url, bytes| on_main(move |m| m.art_arrived(url, bytes)));

        // setup: what's missing, and one button
        let spage = gtk::Box::new(gtk::Orientation::Vertical, 14);
        spage.set_margin_bottom(16);
        let (p, inner) = water::panel((16, 18, 16, 18), 12);
        let setup_title = wrapped("", &["bigname"]);
        let setup_text = wrapped("", &["message"]);
        setup_text.set_selectable(false);
        inner.append(&setup_title);
        inner.append(&setup_text);
        spage.append(&p);
        let setup_btn = GlassButton::new(Some("")).with_height(66).with_text_size(21).with_kind("suggested");
        spage.append(&setup_btn);
        let setup_page = frame::scroll(&spage, water::ACCENT);

        // home: what plays, then the lists
        let hpage = gtk::Box::new(gtk::Orientation::Vertical, 12);
        hpage.set_margin_bottom(16);
        let (mini, mini_inner) = water::panel((10, 12, 10, 12), 0);
        let mrow = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        let mini_art = art_picture(64);
        let mtexts = gtk::Box::new(gtk::Orientation::Vertical, 2);
        mtexts.set_hexpand(true);
        mtexts.set_valign(gtk::Align::Center);
        let mini_title = ellipsized("", &["title"]);
        let mini_artist = ellipsized("", &["detail"]);
        mtexts.append(&mini_title);
        mtexts.append(&mini_artist);
        let mini_toggle = GlassButton::new(None).with_icon(assets::icon("play")).with_height(62);
        mini_toggle.set_size_request(76, -1);
        mrow.append(&mini_art);
        mrow.append(&mtexts);
        mrow.append(&mini_toggle);
        mini_inner.append(&mrow);
        mini.set_visible(false);
        hpage.append(&mini);
        let home_lists = gtk::Box::new(gtk::Orientation::Vertical, 10);
        hpage.append(&home_lists);
        let home_page = frame::scroll(&hpage, water::ACCENT);

        // the library: playlists, albums
        let lpage = gtk::Box::new(gtk::Orientation::Vertical, 12);
        lpage.set_margin_bottom(16);
        let lib_lists = gtk::Box::new(gtk::Orientation::Vertical, 10);
        lpage.append(&lib_lists);
        let lib_page = frame::scroll(&lpage, water::ACCENT);

        // a collection: its picture and name, Play and Shuffle, the tracks
        let cpage = gtk::Box::new(gtk::Orientation::Vertical, 12);
        cpage.set_margin_bottom(16);
        let (p, inner) = water::panel((14, 16, 14, 16), 10);
        let top = gtk::Box::new(gtk::Orientation::Horizontal, 16);
        let col_art = art_picture(120);
        let names = gtk::Box::new(gtk::Orientation::Vertical, 4);
        names.set_hexpand(true);
        names.set_valign(gtk::Align::Center);
        let col_title = wrapped("", &["bigname"]);
        let col_sub = wrapped("", &["detail"]);
        names.append(&col_title);
        names.append(&col_sub);
        top.append(&col_art);
        top.append(&names);
        inner.append(&top);
        let btns = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        btns.set_homogeneous(true);
        let col_play = GlassButton::new(Some("Play")).with_icon(assets::icon("play")).with_height(62).with_text_size(20).with_kind("suggested");
        let col_shuffle = GlassButton::new(Some("Shuffle")).with_icon(ICON_SHUFFLE).with_height(62).with_text_size(20);
        btns.append(&col_play);
        btns.append(&col_shuffle);
        inner.append(&btns);
        cpage.append(&p);
        let col_msg = wrapped("", &["empty"]);
        col_msg.set_margin_start(8);
        cpage.append(&col_msg);
        let (p, inner) = water::panel((4, 0, 4, 0), 0);
        let col_tracks = gtk::ListBox::new();
        col_tracks.set_selection_mode(gtk::SelectionMode::None);
        col_tracks.set_activate_on_single_click(true);
        inner.append(&col_tracks);
        cpage.append(&p);
        let col_page = frame::scroll(&cpage, water::ACCENT);

        // search
        let qpage = gtk::Box::new(gtk::Orientation::Vertical, 12);
        qpage.set_margin_bottom(16);
        let search_entry = gtk::Entry::new();
        search_entry.add_css_class("search");
        search_entry.set_placeholder_text(Some("Songs, albums, playlists"));
        search_entry.set_input_hints(gtk::InputHints::NO_SPELLCHECK);
        qpage.append(&search_entry);
        let search_msg = wrapped("", &["empty"]);
        search_msg.set_margin_start(8);
        qpage.append(&search_msg);
        let search_results = gtk::Box::new(gtk::Orientation::Vertical, 10);
        qpage.append(&search_results);
        let search_page = frame::scroll(&qpage, water::ACCENT);

        // now playing: the artwork, the names, where it is, the buttons
        let npage = gtk::Box::new(gtk::Orientation::Vertical, 10);
        npage.set_margin_bottom(12);
        let np_art = art_picture(260);
        np_art.set_margin_top(4);
        npage.append(&np_art);
        let np_title = ellipsized("", &["nptitle"]);
        np_title.set_xalign(0.5);
        let np_artist = ellipsized("", &["npartist"]);
        np_artist.set_xalign(0.5);
        npage.append(&np_title);
        npage.append(&np_artist);
        let np_dur = Rc::new(Cell::new(0.0));
        let d = np_dur.clone();
        let np_pos = WaterSlider::with("", 0.0, 0.0, 100.0, 0.1, Some(Box::new(move |v| clock(v / 100.0 * d.get()))));
        npage.append(&np_pos);
        let trow = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        let np_time = label("", &["time"], 0.0);
        np_time.set_hexpand(true);
        let np_count = label("", &["time"], 1.0);
        trow.append(&np_time);
        trow.append(&np_count);
        trow.set_margin_start(8);
        trow.set_margin_end(8);
        npage.append(&trow);
        let crow = gtk::Box::new(gtk::Orientation::Horizontal, 14);
        crow.set_homogeneous(true);
        let np_prev = GlassButton::new(None).with_icon(ICON_PREV).with_height(72);
        let np_toggle = GlassButton::new(None).with_icon(assets::icon("play")).with_height(72).with_kind("suggested");
        let np_next = GlassButton::new(None).with_icon(ICON_NEXT).with_height(72);
        crow.append(&np_prev);
        crow.append(&np_toggle);
        crow.append(&np_next);
        npage.append(&crow);
        let np_page = frame::scroll(&npage, water::ACCENT);

        // the services: one button each
        let vpage = gtk::Box::new(gtk::Orientation::Vertical, 14);
        vpage.set_margin_bottom(16);
        vpage.append(&frame::section("Play from"));
        let svc_list = gtk::Box::new(gtk::Orientation::Vertical, 12);
        vpage.append(&svc_list);
        let svc_page = frame::scroll(&vpage, water::ACCENT);
        let svc_btn = frame::round_button(ICON_SERVICES, 46.0, Some("Services"));
        win.header().add_action(&svc_btn);
        svc_btn.set_visible(Svc::offered().len() > 1);

        let stack = gtk::Stack::new();
        stack.set_transition_type(gtk::StackTransitionType::SlideLeftRight);
        stack.set_vexpand(true);
        stack.add_named(&setup_page, Some("setup"));
        stack.add_named(&home_page, Some("home"));
        stack.add_named(&lib_page, Some("library"));
        stack.add_named(&col_page, Some("collection"));
        stack.add_named(&search_page, Some("search"));
        stack.add_named(&np_page, Some("playing"));
        stack.add_named(&svc_page, Some("services"));
        win.body().append(&stack);

        let m = Rc::new(Music {
            win,
            svc: Cell::new(Svc::saved()),
            yt_cancel: RefCell::new(None),
            sp_device: RefCell::new(None),
            sp_pending: RefCell::new(None),
            svc_list,
            bridge,
            art,
            stack,
            history: RefCell::new(Vec::new()),
            phase: Cell::new(Phase::Setup),
            token: RefCell::new(None),
            child: RefCell::new(None),
            generation: Cell::new(0),
            pending: RefCell::new(HashMap::new()),
            next_id: Cell::new(1),
            textures: RefCell::new(HashMap::new()),
            waiting: RefCell::new(HashMap::new()),
            nav,
            lib_lists,
            lib_items: RefCell::new(Vec::new()),
            setup_title,
            setup_text,
            setup_btn,
            mini,
            mini_art,
            mini_title,
            mini_artist,
            mini_toggle,
            home_lists,
            home_items: RefCell::new(Vec::new()),
            col_item: RefCell::new(None),
            col_art,
            col_title,
            col_sub,
            col_msg,
            col_tracks,
            col_data: RefCell::new(Vec::new()),
            col_play,
            col_shuffle,
            search_entry,
            search_msg,
            search_results,
            search_items: RefCell::new(Vec::new()),
            search_seq: Cell::new(0),
            search_timer: RefCell::new(None),
            np_art,
            np_title,
            np_artist,
            np_pos,
            np_time,
            np_count,
            np_toggle,
            np_prev,
            np_next,
            np_dur,
            np_setting: Cell::new(false),
            seek_timer: RefCell::new(None),
            playing: Cell::new(false),
            item_id: RefCell::new(None),
            item_art: RefCell::new(None),
            told: RefCell::new(None),
            pill: RefCell::new(String::new()),
            glance: RefCell::new(titan_glance::Client::new()),
        });
        if let Err(e) = nowplaying::listen(|c| on_main(move |m| m.command(&c))) {
            eprintln!("titan-music: {}: {e}", nowplaying::CTL);
        }
        APP.with(|a| *a.borrow_mut() = Rc::downgrade(&m));
        let w = Rc::downgrade(&m);
        svc_btn.connect_clicked(move |_| {
            if let Some(m) = w.upgrade() {
                m.open_services();
            }
        });
        m.wire();
        m.begin();
        m
    }

    fn wire(self: &Rc<Self>) {
        macro_rules! weak {
            ($this:expr, $m:ident, |$($a:pat_param),*| $body:expr) => {{
                let w = Rc::downgrade($this);
                move |$($a),*| {
                    if let Some($m) = w.upgrade() {
                        $body;
                    }
                }
            }};
        }
        self.nav.connect_changed(weak!(self, m, |_, i| m.go(TAB_PAGES[i.min(TAB_PAGES.len() - 1)])));
        self.setup_btn.connect_clicked(weak!(self, m, |_| m.setup_action()));
        self.mini_toggle.connect_clicked(weak!(self, m, |_| m.command("toggle")));
        let tap = gtk::GestureClick::new();
        tap.connect_released(weak!(self, m, |_, _, _, _| m.go("playing")));
        self.mini.add_controller(tap);
        self.col_play.connect_clicked(weak!(self, m, |_| m.play_collection(0, false)));
        self.col_shuffle.connect_clicked(weak!(self, m, |_| m.play_collection(0, true)));
        self.col_tracks.connect_row_activated(weak!(self, m, |_, row| m.play_collection(row.index().max(0) as usize, false)));
        self.np_toggle.connect_clicked(weak!(self, m, |_| m.command("toggle")));
        self.np_prev.connect_clicked(weak!(self, m, |_| m.command("prev")));
        self.np_next.connect_clicked(weak!(self, m, |_| m.command("next")));
        self.np_pos.connect_value_changed(weak!(self, m, |_, v| m.seek_soon(v)));
        self.search_entry.connect_changed(weak!(self, m, |_| m.search_soon(600)));
        self.search_entry.connect_activate(weak!(self, m, |_| m.search_soon(0)));
        self.win.header().set_on_back(weak!(self, m, | | m.back()));

        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed({
            let w = Rc::downgrade(self);
            move |_, keyval, _, _| {
                let Some(m) = w.upgrade() else { return glib::Propagation::Proceed };
                if m.page() == "search" || m.phase.get() != Phase::Ready {
                    return glib::Propagation::Proceed;
                }
                match keyval.to_unicode().map(|c| c.to_ascii_lowercase()) {
                    Some(' ') => m.command("toggle"),
                    Some('s') => m.open_search(),
                    Some('n') => m.command("next"),
                    Some('p') => m.command("prev"),
                    _ => return glib::Propagation::Proceed,
                }
                glib::Propagation::Stop
            }
        });
        self.win.add_controller(keys);
    }

    // ---- pages ----

    fn page(&self) -> String {
        self.stack.visible_child_name().map(|s| s.to_string()).unwrap_or_default()
    }

    /// show a page, remembering the one it came from
    fn go(&self, name: &str) {
        let cur = self.page();
        if cur == name {
            return;
        }
        let tab = TAB_PAGES.iter().position(|p| *p == name);
        if tab.is_some() {
            // a section: the top of its own history
            self.history.borrow_mut().clear();
        } else if !cur.is_empty() && cur != "setup" {
            let mut h = self.history.borrow_mut();
            h.retain(|p| p != name);
            h.push(cur);
        }
        self.show_page(name);
        if name == "search" {
            self.search_entry.grab_focus();
        }
    }

    /// a page, and the navigation's pill on its section (an album stays under the one it came
    /// from)
    fn show_page(&self, name: &str) {
        self.stack.set_visible_child_name(name);
        self.nav.set_visible(self.phase.get() == Phase::Ready);
        if let Some(i) = TAB_PAGES.iter().position(|p| *p == name)
            && self.nav.index() != i
        {
            self.nav.select(i as i64, 0.0);
        }
    }

    fn back(self: &Rc<Self>) {
        // the services, opened from the setup page (not in the history)
        if self.page() == "services" && self.history.borrow().is_empty() {
            if self.phase.get() == Phase::Ready {
                self.show_page("home");
            } else {
                self.stack.set_visible_child_name("setup");
                self.nav.set_visible(false);
            }
            return;
        }
        let prev = self.history.borrow_mut().pop();
        match prev {
            Some(p) if self.phase.get() == Phase::Ready => self.show_page(&p),
            // a section other than Listen: back to Listen; Listen: the window closes
            None if self.phase.get() == Phase::Ready && self.page() != "home" => self.go("home"),
            _ => {
                self.win.close();
            }
        }
    }

    /// the header's line: a message, or the service when there's none
    fn status(&self, text: &str) {
        self.win.header().set_subtitle(Some(if text.trim().is_empty() { self.svc.get().name() } else { text }));
    }

    // ---- the services ----

    fn open_services(self: &Rc<Self>) {
        clear(&self.svc_list);
        for s in Svc::offered() {
            let b = GlassButton::new(Some(s.name())).with_height(66).with_text_size(21);
            let b = if s == self.svc.get() { b.with_kind("suggested") } else { b };
            let w = Rc::downgrade(self);
            b.connect_clicked(move |_| {
                if let Some(m) = w.upgrade() {
                    m.pick(s);
                }
            });
            self.svc_list.append(&b);
        }
        self.go("services");
    }

    fn pick(self: &Rc<Self>, s: Svc) {
        if s == self.svc.get() && self.phase.get() != Phase::Failed {
            self.back();
            return;
        }
        s.save();
        self.svc.set(s);
        self.history.borrow_mut().clear();
        self.begin();
    }

    /// what the last service showed, gone
    fn clear_lists(self: &Rc<Self>) {
        for b in [&self.home_lists, &self.lib_lists, &self.search_results] {
            clear(b);
        }
        for l in [&self.home_items, &self.lib_items, &self.search_items] {
            l.borrow_mut().clear();
        }
        self.search_entry.set_text("");
        *self.item_id.borrow_mut() = None;
        self.show_state(&json!({ "playing": false, "item": null }));
    }

    fn show_setup(&self, title: &str, text: &str, button: Option<&str>) {
        self.setup_title.set_text(title);
        self.setup_text.set_text(text);
        match button {
            Some(b) => {
                self.setup_btn.set_label(Some(b));
                self.setup_btn.set_visible(true);
            }
            None => self.setup_btn.set_visible(false),
        }
        self.history.borrow_mut().clear();
        self.stack.set_visible_child_name("setup");
        self.nav.set_visible(false);
    }

    // ---- the player ----

    /// the service's player, after what it needs first
    fn begin(self: &Rc<Self>) {
        self.kill_child();
        *self.sp_device.borrow_mut() = None;
        self.clear_lists();
        match self.svc.get() {
            Svc::Apple => self.begin_apple(),
            Svc::YouTube => self.begin_youtube(),
            Svc::Spotify => self.begin_spotify(),
        }
    }

    /// Apple Music: the credentials, then the player
    fn begin_apple(self: &Rc<Self>) {
        let dir = token::config_dir();
        match token::load(&dir) {
            Ok(c) => {
                let t = token::developer_token(&c, now_s());
                *TOKEN_FOR_PAGE.lock().unwrap() = t.clone();
                *self.token.borrow_mut() = Some(t);
                self.start_player(false);
            }
            Err(missing) => {
                self.phase.set(Phase::Setup);
                self.status("Setup");
                let how = format!(
                    "This app plays Apple Music with your own MusicKit key from your Apple Developer account.\n\n\
                     1. In Certificates, Identifiers & Profiles, make a Media ID with MusicKit, then a key with \
                     Media Services for it, and download AuthKey_<KEY ID>.p8.\n\
                     2. Copy it into {dir} on this phone.\n\
                     3. Put your team ID there in config.json: {{\"team_id\": \"ABCDE12345\"}}.",
                    dir = dir.display()
                );
                let (title, text) = match missing {
                    token::Missing::Key => ("A MusicKit key is needed".to_string(), how),
                    token::Missing::Team => ("Your team ID is needed".to_string(), how),
                    token::Missing::Bad(e) => ("The key can't be used".to_string(), format!("{e}\n\n{how}")),
                };
                self.show_setup(&title, &text, Some("Check again"));
            }
        }
    }

    fn setup_action(self: &Rc<Self>) {
        if let Some(c) = self.yt_cancel.borrow_mut().take() {
            c.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        match self.phase.get() {
            Phase::Setup | Phase::SigningIn | Phase::Failed => self.begin(),
            Phase::SignIn => self.sign_in(),
            _ => {}
        }
    }

    /// Spotify: signed in, then the player
    fn begin_spotify(self: &Rc<Self>) {
        if !spotify::signed_in() {
            self.phase.set(Phase::SignIn);
            self.status(" ");
            self.show_setup(
                "Sign in to Spotify",
                "Sign in once with your Spotify account. Spotify plays outside its own apps only with Spotify Premium. It opens in the Web app.",
                Some("Sign in"),
            );
            return;
        }
        self.start_player(false);
    }

    /// start the player (stopping one that runs): without a window, or with one to sign in
    fn start_player(self: &Rc<Self>, visible: bool) {
        self.kill_child();
        self.bridge.clear();
        self.fail_pending("the player restarted");
        let generation = self.generation.get() + 1;
        self.generation.set(generation);
        let url = match (self.svc.get(), visible) {
            (Svc::YouTube, _) => format!("{}?svc=youtube", self.bridge.url("player.html")),
            (Svc::Spotify, _) => format!("{}?svc=spotify", self.bridge.url("player.html")),
            (Svc::Apple, true) => format!("{}?signin", self.bridge.url("player.html")),
            (Svc::Apple, false) => self.bridge.url("player.html"),
        };
        let mut c = Command::new(PLAYER);
        if visible {
            c.arg("--visible");
        }
        c.arg(&url).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        unsafe {
            c.pre_exec(|| {
                // the player stops if this app dies
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                Ok(())
            });
        }
        match c.spawn() {
            Ok(child) => {
                let pid = glib::Pid(child.id() as i32);
                *self.child.borrow_mut() = Some(child);
                let w = Rc::downgrade(self);
                glib::child_watch_add_local(pid, move |_, _| {
                    if let Some(m) = w.upgrade() {
                        m.player_exited(generation);
                    }
                });
            }
            Err(e) => {
                self.phase.set(Phase::Failed);
                self.show_setup("The player didn't start", &format!("{PLAYER}: {e}"), Some("Try again"));
                return;
            }
        }
        if visible {
            self.phase.set(Phase::SigningIn);
            self.status("Signing in");
            self.show_setup(
                "Sign in with your Apple ID",
                "A window opens: tap Sign in to Apple Music there and sign in. Music comes back here when you're done.",
                Some("Cancel"),
            );
        } else {
            self.phase.set(Phase::Starting);
            self.status("Starting the player");
            let what = match self.svc.get() {
                Svc::Spotify => "Loading Spotify's player…",
                Svc::YouTube => "Loading YouTube's player…",
                Svc::Apple => "Loading Apple's MusicKit…",
            };
            self.show_setup("Starting the player", what, None);
            let w = Rc::downgrade(self);
            glib::timeout_add_seconds_local_once(READY_S, move || {
                if let Some(m) = w.upgrade()
                    && m.generation.get() == generation
                    && m.phase.get() == Phase::Starting
                {
                    m.failed("The player didn't answer. Is the phone online?");
                }
            });
        }
    }

    fn failed(self: &Rc<Self>, why: &str) {
        self.publish(None);
        self.phase.set(Phase::Failed);
        self.status("Stopped");
        self.show_setup("Music stopped", why, Some("Try again"));
    }

    fn player_exited(self: &Rc<Self>, generation: u32) {
        if self.generation.get() != generation {
            return;
        }
        self.child.borrow_mut().take();
        match self.phase.get() {
            // the sign-in window was closed: back to the player
            Phase::SigningIn => self.begin(),
            Phase::Ready | Phase::Starting | Phase::SignIn => self.failed("The player quit."),
            _ => {}
        }
    }

    fn kill_child(&self) {
        // a newer generation: the old child's exit is ignored
        self.generation.set(self.generation.get() + 1);
        if self.child.borrow_mut().take().is_some() {
            let _ = Command::new(PLAYER).arg("--stop").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
        }
    }

    fn stop_player(&self) {
        self.kill_child();
        self.publish(None);
        nowplaying::unlisten();
    }

    fn sign_in(self: &Rc<Self>) {
        match self.svc.get() {
            Svc::Spotify => self.sp_sign_in(),
            Svc::YouTube => self.yt_sign_in(),
            Svc::Apple => self.start_player(true),
        }
    }

    /// Spotify's sign-in in the Web app; it comes back to the bridge's /callback
    fn sp_sign_in(self: &Rc<Self>) {
        let Some(id) = spotify::client_id() else { return };
        let redirect = format!("http://127.0.0.1:{}/callback", self.bridge.port);
        let (url, pending) = spotify::authorize(&id, &redirect);
        *self.sp_pending.borrow_mut() = Some(pending);
        let web = std::env::var("TITAN_WEB_APP").unwrap_or_else(|_| "/usr/local/bin/titan-webkit".into());
        if let Err(e) = Command::new(&web).arg(&url).stdin(Stdio::null()).spawn() {
            self.show_setup("The Web app didn't open", &format!("{web}: {e}"), Some("Sign in"));
            return;
        }
        self.phase.set(Phase::SigningIn);
        self.status("Signing in");
        self.show_setup("Sign in to Spotify", "Sign in in the Web app, then come back here.", Some("Cancel"));
    }

    fn sp_callback(self: &Rc<Self>, query: &str) {
        let Some(p) = self.sp_pending.borrow_mut().take() else { return };
        let again = |m: &Rc<Music>, why: &str| {
            m.phase.set(Phase::SignIn);
            m.status(" ");
            m.show_setup("Spotify didn't sign in", why, Some("Sign in"));
        };
        let (code, state) = match spotify::callback_params(query) {
            Ok(x) => x,
            Err(e) => return again(self, &e),
        };
        if state != p.state {
            return again(self, "The answer wasn't for this sign-in. Try again.");
        }
        let Some(id) = spotify::client_id() else { return };
        self.status("Signing in");
        self.work(move || spotify::exchange(&id, &code, &p).map(|_| Value::Null), move |m, r| match r {
            Ok(_) if m.svc.get() == Svc::Spotify => m.begin(),
            Ok(_) => {}
            Err(e) => again(m, &e),
        });
    }

    // ---- YouTube Music ----

    /// the accounts' Google client, signed in, then the player
    fn begin_youtube(self: &Rc<Self>) {
        if youtube::client().is_none() {
            self.phase.set(Phase::Setup);
            self.status("Setup");
            self.show_setup(
                "A Google account is needed",
                "YouTube Music signs in with the same Google OAuth client as Calendar and Mail. Set up a Google account in Accounts first, \
                 and turn on the YouTube Data API v3 in that client's Google Cloud project.",
                Some("Check again"),
            );
            return;
        }
        if !youtube::signed_in() {
            self.phase.set(Phase::SignIn);
            self.status(" ");
            self.show_setup(
                "Sign in to YouTube",
                "Sign in once with your Google account so Music can search YouTube and list your playlists. It opens in the browser.",
                Some("Sign in"),
            );
            return;
        }
        self.start_player(false);
    }

    /// Google's sign-in in the browser (as Accounts does it); it comes back to a listener of its own
    fn yt_sign_in(self: &Rc<Self>) {
        let s = match youtube::begin_sign_in() {
            Ok(s) => s,
            Err(e) => {
                self.show_setup("YouTube didn't sign in", &e, Some("Sign in"));
                return;
            }
        };
        let browser = std::env::var("TITAN_MAIL_BROWSER").unwrap_or_else(|_| "/usr/local/bin/titan-chromium".into());
        if let Err(e) = Command::new(&browser).arg(&s.url).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
            self.show_setup("The browser didn't open", &format!("{browser}: {e}"), Some("Sign in"));
            return;
        }
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        *self.yt_cancel.borrow_mut() = Some(cancel.clone());
        self.phase.set(Phase::SigningIn);
        self.status("Signing in");
        self.show_setup("Sign in to YouTube", "Sign in in the browser, then come back here.", Some("Cancel"));
        self.work(move || youtube::finish_sign_in(s, &cancel).map(|_| Value::Null), |m, r| {
            m.yt_cancel.borrow_mut().take();
            if m.svc.get() != Svc::YouTube || m.phase.get() != Phase::SigningIn {
                return;
            }
            match r {
                Ok(_) => m.begin(),
                Err(e) => {
                    m.phase.set(Phase::SignIn);
                    m.status(" ");
                    m.show_setup("YouTube didn't sign in", &e, Some("Sign in"));
                }
            }
        });
    }

    /// play videos (from `index`), or a playlist of YouTube's (from `index`)
    fn yt_play(self: &Rc<Self>, videos: Vec<String>, list: Option<String>, index: usize, shuffle: bool) {
        self.play(json!({ "videos": videos, "list": list, "index": index }), shuffle);
    }

    fn sp_play(self: &Rc<Self>, context: Option<String>, uris: Vec<String>, offset: usize, shuffle: bool) {
        let Some(dev) = self.sp_device.borrow().clone() else {
            self.status("Spotify's player isn't ready");
            return;
        };
        self.status("Loading");
        self.work(move || spotify::play(&dev, context.as_deref(), &uris, offset, shuffle), |m, r| match r {
            Ok(_) => m.status(" "),
            Err(e) => m.status(&short_error(&e)),
        });
    }

    /// work on a thread (the network), its answer to f on GTK's
    fn work<W, F>(&self, w: W, f: F)
    where
        W: FnOnce() -> Result<Value, String> + Send + 'static,
        F: FnOnce(&Rc<Music>, Result<Value, String>) + 'static,
    {
        let id = self.next_id.get();
        self.next_id.set(id + 1);
        self.pending.borrow_mut().insert(id, Box::new(f));
        std::thread::spawn(move || {
            let r = w();
            on_main(move |m| {
                let f = m.pending.borrow_mut().remove(&id);
                if let Some(f) = f {
                    f(m, r);
                }
            });
        });
    }

    /// a message from the page
    fn on_up(self: &Rc<Self>, v: Value) {
        match v["type"].as_str().unwrap_or("") {
            "ready" => {
                if self.phase.get() != Phase::Starting {
                    return;
                }
                save_session(&v["storage"]);
                if v["authorized"].as_bool() == Some(true) {
                    self.ready();
                } else {
                    self.phase.set(Phase::SignIn);
                    self.status("Not signed in");
                    self.show_setup(
                        "Sign in to Apple Music",
                        "Sign in once with the Apple ID that has your Apple Music subscription. It opens in a browser window.",
                        Some("Sign in"),
                    );
                }
            }
            "signed-in" => {
                save_session(&v["storage"]);
                if self.phase.get() == Phase::SigningIn {
                    // the window says "Signed in" for a moment, then the player takes over
                    self.status("Signed in");
                    let w = Rc::downgrade(self);
                    glib::timeout_add_seconds_local_once(2, move || {
                        if let Some(m) = w.upgrade()
                            && m.phase.get() == Phase::SigningIn
                        {
                            m.start_player(false);
                        }
                    });
                }
            }
            "sp-ready" => {
                if self.phase.get() == Phase::Starting && self.svc.get() == Svc::Spotify {
                    *self.sp_device.borrow_mut() = v["device"].as_str().map(str::to_string);
                    self.ready();
                }
            }
            "yt-ready" => {
                if self.phase.get() == Phase::Starting && self.svc.get() == Svc::YouTube {
                    self.ready();
                }
            }
            "sp-auth" => {
                if self.svc.get() == Svc::Spotify {
                    spotify::sign_out();
                    self.kill_child();
                    self.phase.set(Phase::SignIn);
                    self.status(" ");
                    self.show_setup("Sign in to Spotify again", v["error"].as_str().unwrap_or("Spotify ended the sign-in."), Some("Sign in"));
                }
            }
            "callback" => self.sp_callback(v["query"].as_str().unwrap_or("")),
            "signin-error" => self.status(&format!("Sign-in failed: {}", v["error"].as_str().unwrap_or(""))),
            "auth" => {
                save_session(&v["storage"]);
                if v["authorized"].as_bool() == Some(false) && self.phase.get() == Phase::Ready {
                    self.phase.set(Phase::SignIn);
                    self.status("Signed out");
                    self.show_setup("Signed out", "Sign in again to play.", Some("Sign in"));
                }
            }
            "fatal" => self.failed(v["error"].as_str().unwrap_or("MusicKit failed")),
            "error" => self.status(&short_error(v["error"].as_str().unwrap_or("error"))),
            "reply" => {
                let id = v["id"].as_u64().unwrap_or(0);
                let f = self.pending.borrow_mut().remove(&id);
                if let Some(f) = f {
                    let r = if v["ok"].as_bool() == Some(true) { Ok(v["data"].clone()) } else { Err(v["error"].as_str().unwrap_or("error").to_string()) };
                    f(self, r);
                }
            }
            "state" => self.show_state(&v),
            _ => {}
        }
    }

    fn ready(self: &Rc<Self>) {
        self.phase.set(Phase::Ready);
        self.status(" ");
        self.history.borrow_mut().clear();
        self.show_page("home");
        self.load_home();
        self.load_library();
    }

    fn fail_pending(self: &Rc<Self>, why: &str) {
        let pending: Vec<Reply> = self.pending.borrow_mut().drain().map(|(_, f)| f).collect();
        for f in pending {
            f(self, Err(why.to_string()));
        }
    }

    /// a command for the player that wants an answer
    fn ask<F: FnOnce(&Rc<Music>, Result<Value, String>) + 'static>(&self, mut cmd: Value, f: F) {
        let id = self.next_id.get();
        self.next_id.set(id + 1);
        cmd["id"] = json!(id);
        self.pending.borrow_mut().insert(id, Box::new(f));
        self.bridge.send(cmd);
    }

    fn api<F: FnOnce(&Rc<Music>, Result<Value, String>) + 'static>(&self, path: &str, params: Value, f: F) {
        self.ask(json!({ "op": "api", "path": path, "params": params }), f);
    }

    fn command(self: &Rc<Self>, op: &str) {
        if self.phase.get() != Phase::Ready {
            return;
        }
        self.bridge.send(json!({ "op": op }));
    }

    fn seek_to(self: &Rc<Self>, t: f64) {
        self.bridge.send(json!({ "op": "seek", "time": t }));
    }

    // ---- artwork ----

    fn load_art(&self, pic: &gtk::Picture, template: &str, px: u32) {
        let url = art::sized(template, px);
        if let Some(t) = self.textures.borrow().get(&url) {
            pic.set_paintable(Some(t));
            return;
        }
        pic.set_paintable(None::<&gdk::Paintable>);
        let mut w = self.waiting.borrow_mut();
        let list = w.entry(url.clone()).or_default();
        let first = list.is_empty();
        list.push(pic.downgrade());
        if first {
            self.art.get(&url);
        }
    }

    fn art_arrived(&self, url: String, bytes: Vec<u8>) {
        let Ok(t) = gdk::Texture::from_bytes(&glib::Bytes::from_owned(bytes)) else { return };
        for p in self.waiting.borrow_mut().remove(&url).unwrap_or_default() {
            if let Some(p) = p.upgrade() {
                p.set_paintable(Some(&t));
            }
        }
        let mut cache = self.textures.borrow_mut();
        if cache.len() > 400 {
            cache.clear();
        }
        cache.insert(url, t);
        drop(cache);
        // the lock screen's copy of the artwork is there now
        if self.told.borrow().as_ref().is_some_and(|n| n.art.is_none()) {
            let n = self.told.borrow().clone().unwrap();
            self.publish(Some((&n.title, &n.artist, n.playing)));
        }
    }

    /// tell the lock screen (NOW) and Home (a pill) what plays, when that changes; None: nothing
    fn publish(&self, what: Option<(&str, &str, bool)>) {
        let Some((title, artist, playing)) = what else {
            if self.told.borrow_mut().take().is_some() {
                nowplaying::remove();
            }
            if !std::mem::take(&mut *self.pill.borrow_mut()).is_empty() {
                self.glance.borrow_mut().clear("music");
            }
            return;
        };
        // the artwork the mini player fetched (128 px), once it's on disk
        let art = self.item_art.borrow().as_deref().map(|t| art::cache_path(&art::sized(t, 128))).filter(|p| p.exists()).map(|p| p.display().to_string());
        let now = nowplaying::Now { title: title.into(), artist: artist.into(), playing, art };
        if self.told.borrow().as_ref() != Some(&now) {
            nowplaying::write(&now);
            *self.told.borrow_mut() = Some(now);
        }
        let text = if playing { join_dot(&[title, artist]) } else { join_dot(&["Paused", title]) };
        let text: String = text.chars().take(80).collect();
        let mut g = self.glance.borrow_mut();
        if *self.pill.borrow() != text {
            g.post("music", titan_glance::Pill::new(&text).app("titan-music").label("Music").priority(20));
            *self.pill.borrow_mut() = text;
        } else {
            g.tick(); // the shell restarted: post again
        }
    }

    // ---- home ----

    /// Listen: what played lately, what was added lately (YouTube Music: its home)
    fn load_home(self: &Rc<Self>) {
        let sections = match self.svc.get() {
            Svc::Apple => vec![
                ("Recently played", Query::Apple("/v1/me/recent/played".into(), json!({ "limit": 10 }))),
                ("Recently added", Query::Apple("/v1/me/library/recently-added".into(), json!({ "limit": 10 }))),
            ],
            Svc::Spotify => vec![("Recently played", Query::Spotify("/me/player/recently-played?limit=30".into()))],
            Svc::YouTube => vec![("Popular music", Query::YouTube(youtube::chart_path().into())), ("Liked", Query::YouTube(youtube::liked_path().into()))],
        };
        self.load_sections(Which::Home, sections);
    }

    /// Library: the playlists, the albums
    fn load_library(self: &Rc<Self>) {
        let sections = match self.svc.get() {
            Svc::Apple => vec![
                ("Playlists", Query::Apple("/v1/me/library/playlists".into(), json!({ "limit": 100 }))),
                ("Albums", Query::Apple("/v1/me/library/albums".into(), json!({ "limit": 100 }))),
            ],
            Svc::Spotify => vec![("Playlists", Query::Spotify("/me/playlists?limit=50".into())), ("Albums", Query::Spotify("/me/albums?limit=50".into()))],
            Svc::YouTube => vec![("Playlists", Query::YouTube(youtube::playlists_path().into()))],
        };
        self.load_sections(Which::Library, sections);
    }

    fn holder(&self, w: Which) -> &gtk::Box {
        match w {
            Which::Home => &self.home_lists,
            Which::Library => &self.lib_lists,
            Which::Search => &self.search_results,
        }
    }

    fn store(&self, w: Which) -> &RefCell<Vec<Vec<Item>>> {
        match w {
            Which::Home => &self.home_items,
            Which::Library => &self.lib_items,
            Which::Search => &self.search_items,
        }
    }

    /// ask the service; the answer as (title, items) sections
    fn query<F: FnOnce(&Rc<Music>, Result<Vec<(String, Vec<Item>)>, String>) + 'static>(self: &Rc<Self>, q: Query, f: F) {
        match q {
            // Listen's and the library's: what opens or plays as a whole
            Query::Apple(path, params) => self.api(&path, params, move |m, r| {
                f(m, r.map(|data| vec![(String::new(), items(&data).into_iter().filter(|it| it.is_collection() || it.kind == "stations").collect())]))
            }),
            Query::Spotify(path) => {
                let p = path.clone();
                self.work(move || spotify::get(&p), move |m, r| {
                    f(
                        m,
                        r.map(|data| {
                            let mut l = spotify::items(&data);
                            if path.starts_with("/me/playlists") {
                                l.insert(0, spotify::liked());
                            }
                            vec![(String::new(), l)]
                        }),
                    )
                })
            }
            Query::YouTube(path) => {
                let p = path.clone();
                self.work(move || youtube::get(&p), move |m, r| {
                    f(
                        m,
                        r.map(|data| {
                            let mut l = youtube::items(&data);
                            if path == youtube::playlists_path() {
                                l.insert(0, youtube::liked());
                            }
                            vec![(String::new(), l)]
                        }),
                    )
                })
            }
        }
    }

    /// a titled list in `holder`; its rows open or play their items
    fn add_section(self: &Rc<Self>, holder: &gtk::Box, which: Which, title: &str, list: Vec<Item>) {
        if list.is_empty() {
            return;
        }
        if !title.is_empty() {
            holder.append(&frame::section(title));
        }
        let (p, inner) = water::panel((4, 0, 4, 0), 0);
        let lb = item_list(&list, self, false);
        let slot = self.store(which).borrow().len();
        self.store(which).borrow_mut().push(list);
        let w = Rc::downgrade(self);
        lb.connect_row_activated(move |_, row| {
            if let Some(m) = w.upgrade() {
                let it = m.store(which).borrow().get(slot).and_then(|l| l.get(row.index().max(0) as usize).cloned());
                if let Some(it) = it {
                    m.open_item(&it);
                }
            }
        });
        inner.append(&lb);
        holder.append(&p);
    }

    /// a page of sections (Listen's, or the library's), a box each request, in order, filled as
    /// the answers come (an answer may hold several: YouTube Music's shelves)
    fn load_sections(self: &Rc<Self>, which: Which, sections: Vec<(&str, Query)>) {
        clear(self.holder(which));
        self.store(which).borrow_mut().clear();
        for (title, q) in sections {
            let sec = gtk::Box::new(gtk::Orientation::Vertical, 8);
            self.holder(which).append(&sec);
            let title = title.to_string();
            self.query(q, move |m, r| {
                // cleared meanwhile (another service)
                if sec.parent().is_none() {
                    return;
                }
                match r {
                    Ok(list) => {
                        let one = list.len() == 1;
                        for (t, items) in list {
                            let t = if t.is_empty() || (one && !title.is_empty()) { title.clone() } else { t };
                            m.add_section(&sec, which, &t, items);
                        }
                    }
                    Err(e) => m.status(&short_error(&e)),
                }
            });
        }
    }

    /// a tapped item: a collection opens, the rest play
    fn open_item(self: &Rc<Self>, it: &Item) {
        if it.is_collection() {
            self.open_collection(it);
            return;
        }
        match it.kind.as_str() {
            "sp-track" => self.sp_play(None, vec![it.extra.clone()], 0, false),
            "yt-video" => self.yt_play(vec![it.id.clone()], None, 0, false),
            _ => self.play(it.queue(), false),
        }
        self.go("playing");
    }

    // ---- a collection ----

    fn open_collection(self: &Rc<Self>, it: &Item) {
        *self.col_item.borrow_mut() = Some(it.clone());
        self.col_title.set_text(&it.title);
        self.col_sub.set_text(&it.subtitle);
        self.col_art.set_paintable(None::<&gdk::Paintable>);
        if let Some(a) = &it.art {
            self.load_art(&self.col_art, a, 240);
        }
        clear_list(&self.col_tracks);
        self.col_data.borrow_mut().clear();
        self.col_msg.set_text("Loading…");
        self.col_msg.set_visible(true);
        self.go("collection");
        let want = it.id.clone();
        let show = move |m: &Rc<Music>, r: Result<Vec<Item>, String>| {
            if m.col_item.borrow().as_ref().map(|c| &c.id) != Some(&want) {
                return;
            }
            match r {
                Ok(list) => {
                    m.col_msg.set_visible(list.is_empty());
                    m.col_msg.set_text("Nothing to play here.");
                    let numbered = m.col_item.borrow().as_ref().is_some_and(|c| c.kind.contains("album"));
                    fill_list(&m.col_tracks, &list, m, numbered);
                    *m.col_data.borrow_mut() = list;
                }
                Err(e) => m.col_msg.set_text(&short_error(&e)),
            }
        };
        let q = match self.svc.get() {
            Svc::Apple => {
                let Some(path) = it.tracks_path() else { return };
                self.api(&path, json!({ "limit": 100 }), move |m, r| show(m, r.map(|data| items(&data).into_iter().filter(Item::is_song).collect())));
                return;
            }
            Svc::Spotify => match spotify::tracks_path(it) {
                Some(p) => Query::Spotify(p),
                None => return,
            },
            Svc::YouTube => match youtube::tracks_path(it) {
                Some(p) => Query::YouTube(p),
                None => return,
            },
        };
        self.query(q, move |m, r| show(m, r.map(|secs| secs.into_iter().flat_map(|(_, l)| l).filter(Item::is_song).collect())));
    }

    fn play_collection(self: &Rc<Self>, index: usize, shuffle: bool) {
        let Some(it) = self.col_item.borrow().clone() else { return };
        let tracks = self.col_data.borrow().clone();
        // shuffled from the top: from anywhere
        let start = if shuffle && index == 0 && !tracks.is_empty() { (now_nanos() as usize) % tracks.len() } else { index };
        match self.svc.get() {
            Svc::Apple => {
                let mut q = it.queue();
                if index > 0 || !shuffle {
                    q["startWith"] = json!(index);
                }
                self.play(q, shuffle);
            }
            Svc::Spotify => {
                let context = (it.kind != "sp-liked").then(|| it.extra.clone());
                let uris = tracks.iter().map(|t| t.extra.clone()).collect();
                self.sp_play(context, uris, start, shuffle);
            }
            Svc::YouTube => {
                // a playlist of YouTube's plays as itself; the liked videos as the list shown
                let list = (it.kind == "yt-playlist").then(|| it.id.clone());
                let videos = if list.is_some() { Vec::new() } else { tracks.iter().map(|t| t.id.clone()).collect() };
                self.yt_play(videos, list, start, shuffle);
            }
        }
        self.go("playing");
    }

    fn play(self: &Rc<Self>, queue: Value, shuffle: bool) {
        self.status("Loading");
        self.ask(json!({ "op": "queue", "queue": queue, "shuffle": shuffle }), |m, r| match r {
            Ok(_) => m.status(" "),
            Err(e) => m.status(&short_error(&e)),
        });
    }

    // ---- search ----

    fn open_search(self: &Rc<Self>) {
        if self.phase.get() == Phase::Ready {
            self.go("search");
        }
    }

    fn search_soon(self: &Rc<Self>, ms: u64) {
        if let Some(t) = self.search_timer.borrow_mut().take() {
            t.remove();
        }
        let w = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(Duration::from_millis(ms), move || {
            if let Some(m) = w.upgrade() {
                m.search_timer.borrow_mut().take();
                m.search();
            }
        });
        *self.search_timer.borrow_mut() = Some(id);
    }

    fn search(self: &Rc<Self>) {
        let term = self.search_entry.text().trim().to_string();
        let seq = self.search_seq.get() + 1;
        self.search_seq.set(seq);
        clear(&self.search_results);
        self.search_items.borrow_mut().clear();
        if term.chars().count() < 2 {
            self.search_msg.set_text("");
            return;
        }
        self.search_msg.set_text("Searching…");
        if self.svc.get() != Svc::Apple {
            let q = match self.svc.get() {
                Svc::Spotify => Query::Spotify(spotify::search_path(&term)),
                _ => Query::YouTube(youtube::search_path(&term)),
            };
            let holder = gtk::Box::new(gtk::Orientation::Vertical, 10);
            self.search_results.append(&holder);
            let svc = self.svc.get();
            let term2 = term.clone();
            let done = move |m: &Rc<Music>, r: Result<Vec<(String, Vec<Item>)>, String>| {
                if m.search_seq.get() != seq {
                    return;
                }
                match r {
                    Ok(secs) => {
                        m.search_msg.set_text(if secs.is_empty() { "Nothing found yet." } else { "" });
                        for (t, l) in secs {
                            m.add_section(&holder, Which::Search, &t, l);
                        }
                    }
                    Err(e) => m.search_msg.set_text(&short_error(&e)),
                }
            };
            // a search's answer is by kind
            drop(q);
            if svc == Svc::Spotify {
                self.work(move || spotify::get(&spotify::search_path(&term2)), move |m, r| done(m, r.map(|v| spotify::search_sections(&v))));
            } else {
                self.work(move || youtube::get(&youtube::search_path(&term2)), move |m, r| done(m, r.map(|v| youtube::search_sections(&v))));
            }
            return;
        }
        // the catalog first, then the library
        let requests: [(&str, Value, [(&str, &str); 3]); 2] = [
            (
                "/v1/catalog/{{storefrontId}}/search",
                json!({ "term": term, "types": "songs,albums,playlists", "limit": 10 }),
                [("songs", "Songs"), ("albums", "Albums"), ("playlists", "Playlists")],
            ),
            (
                "/v1/me/library/search",
                json!({ "term": term, "types": "library-songs,library-albums,library-playlists", "limit": 10 }),
                [("library-songs", "Your songs"), ("library-albums", "Your albums"), ("library-playlists", "Your playlists")],
            ),
        ];
        let mut boxes = Vec::new();
        for _ in 0..requests.len() {
            let b = gtk::Box::new(gtk::Orientation::Vertical, 10);
            self.search_results.append(&b);
            boxes.push(b);
        }
        for ((path, params, kinds), holder) in requests.into_iter().zip(boxes) {
            self.api(path, params, move |m, r| {
                if m.search_seq.get() != seq {
                    return;
                }
                match r {
                    Ok(data) => {
                        m.search_msg.set_text("");
                        for (kind, title) in kinds {
                            let list = items(&data["results"][kind]);
                            if list.is_empty() {
                                continue;
                            }
                            holder.append(&frame::section(title));
                            let (p, inner) = water::panel((4, 0, 4, 0), 0);
                            let lb = item_list(&list, m, false);
                            let slot = m.search_items.borrow().len();
                            m.search_items.borrow_mut().push(list);
                            let w = Rc::downgrade(m);
                            lb.connect_row_activated(move |_, row| {
                                if let Some(m) = w.upgrade() {
                                    let it = m.search_items.borrow().get(slot).and_then(|l| l.get(row.index().max(0) as usize).cloned());
                                    if let Some(it) = it {
                                        m.open_item(&it);
                                    }
                                }
                            });
                            inner.append(&lb);
                            holder.append(&p);
                        }
                        if m.search_items.borrow().is_empty() && m.search_msg.text().is_empty() {
                            m.search_msg.set_text("Nothing found yet.");
                        }
                    }
                    Err(e) => m.search_msg.set_text(&short_error(&e)),
                }
            });
        }
    }

    // ---- now playing ----

    fn show_state(self: &Rc<Self>, v: &Value) {
        let playing = v["playing"].as_bool().unwrap_or(false);
        self.playing.set(playing);
        let icon = assets::icon(if playing { "pause" } else { "play" });
        self.np_toggle.set_icon(Some(icon));
        self.mini_toggle.set_icon(Some(icon));
        let item = &v["item"];
        if item.is_null() {
            self.publish(None);
            self.mini.set_visible(false);
            self.np_title.set_text("Nothing playing");
            self.np_artist.set_text("");
            self.np_time.set_text("");
            self.np_count.set_text("");
            return;
        }
        let title = item["title"].as_str().unwrap_or("");
        let artist = item["artist"].as_str().unwrap_or("");
        self.mini.set_visible(true);
        self.mini_title.set_text(title);
        self.mini_artist.set_text(artist);
        self.np_title.set_text(title);
        self.np_artist.set_text(&join_dot(&[artist, item["album"].as_str().unwrap_or("")]));
        let id = item["id"].as_str().map(str::to_string);
        *self.item_art.borrow_mut() = item["artwork"].as_str().map(str::to_string);
        self.publish(Some((title, artist, playing)));
        if *self.item_id.borrow() != id {
            *self.item_id.borrow_mut() = id;
            match item["artwork"].as_str() {
                Some(a) => {
                    self.load_art(&self.mini_art, a, 128);
                    self.load_art(&self.np_art, a, 520);
                }
                None => {
                    self.mini_art.set_paintable(None::<&gdk::Paintable>);
                    self.np_art.set_paintable(None::<&gdk::Paintable>);
                }
            }
        }
        let (t, d) = (v["time"].as_f64().unwrap_or(0.0), v["duration"].as_f64().unwrap_or(0.0));
        self.np_dur.set(d);
        self.np_time.set_text(&format!("{} / {}", clock(t), clock(d)));
        if !self.np_pos.held() && self.seek_timer.borrow().is_none() {
            self.np_setting.set(true);
            self.np_pos.set_value(if d > 0.0 { (t / d * 100.0).clamp(0.0, 100.0) } else { 0.0 }, false, false);
            self.np_setting.set(false);
        }
        let (pos, len) = (v["position"].as_i64().unwrap_or(-1), v["length"].as_i64().unwrap_or(0));
        self.np_count.set_text(&if pos >= 0 && len > 1 { format!("{} of {len}", pos + 1) } else { String::new() });
    }

    /// a finger moved the position: seek once it rests
    fn seek_soon(self: &Rc<Self>, pct: f64) {
        if self.np_setting.get() {
            return;
        }
        if let Some(t) = self.seek_timer.borrow_mut().take() {
            t.remove();
        }
        let w = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(Duration::from_millis(350), move || {
            if let Some(m) = w.upgrade() {
                m.seek_timer.borrow_mut().take();
                let d = m.np_dur.get();
                if d > 0.0 && m.phase.get() == Phase::Ready {
                    m.seek_to(pct / 100.0 * d);
                }
            }
        });
        *self.seek_timer.borrow_mut() = Some(id);
    }
}

fn session_path() -> std::path::PathBuf {
    token::config_dir().join("session.json")
}

/// keep the page's copy of MusicKit's sign-in (its storage), private to root; nothing when the
/// page sent none (not signed in)
fn save_session(storage: &Value) {
    let has_local = storage["local"].as_object().is_some_and(|o| !o.is_empty());
    if !has_local {
        return;
    }
    let p = session_path();
    let tmp = p.with_extension("part");
    let ok = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp).and_then(|mut f| {
            use std::io::Write;
            f.write_all(storage.to_string().as_bytes())
        })
    };
    if ok.is_ok() {
        let _ = std::fs::rename(&tmp, &p);
    }
}

/// MusicKit's errors, shorter for the header
fn short_error(e: &str) -> String {
    let e = e.trim();
    match e {
        "UNAUTHORIZED_ERROR" | "AUTHORIZATION_ERROR" => "Not signed in".into(),
        "CONTENT_RESTRICTED" => "Not available in your region".into(),
        "SUBSCRIPTION_ERROR" => "Needs an Apple Music subscription".into(),
        _ if e.chars().count() > 60 => format!("{}…", e.chars().take(60).collect::<String>()),
        _ => e.to_string(),
    }
}

/// the developer token for the page the bridge serves (its threads can't reach GTK's)
static TOKEN_FOR_PAGE: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

fn main() -> glib::ExitCode {
    app::run("org.titanpocket.music", Some("titan-music"), |a| {
        let m = Music::new(a);
        let win = m.win.clone();
        // the window keeps the app (its callbacks hold weak references); closing stops the music
        win.connect_close_request(move |_| {
            m.stop_player();
            glib::Propagation::Proceed
        });
        win
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_resources() {
        let v = json!({ "data": [
            { "id": "1440", "type": "albums", "attributes": { "name": "An Album", "artistName": "Someone",
              "artwork": { "url": "https://is1-ssl.mzstatic.com/x/{w}x{h}bb.jpg" } } },
            { "id": "p.abc", "type": "library-playlists", "attributes": { "name": "Mine" } },
            { "id": "i.xyz", "type": "library-songs", "attributes": { "name": "Tune", "artistName": "Band", "durationInMillis": 201500 } },
            { "id": "9", "type": "artists", "attributes": { "name": "Skipped" } },
            { "id": "ra.1", "type": "stations", "attributes": { "name": "Radio" } }
        ]});
        let l = items(&v);
        assert_eq!(l.len(), 4);
        assert_eq!(l[0].subtitle, "Album · Someone");
        assert!(l[0].is_collection());
        assert_eq!(l[0].queue(), json!({ "album": "1440" }));
        assert_eq!(l[0].tracks_path().unwrap(), "/v1/catalog/{{storefrontId}}/albums/1440/tracks");
        assert_eq!(l[1].subtitle, "Playlist");
        assert_eq!(l[1].tracks_path().unwrap(), "/v1/me/library/playlists/p.abc/tracks");
        assert_eq!(l[2].secs, Some(201));
        assert!(l[2].is_song());
        assert_eq!(l[2].queue(), json!({ "song": "i.xyz" }));
        assert_eq!(l[3].queue(), json!({ "station": "ra.1" }));
    }

    #[test]
    fn formats() {
        assert_eq!(clock(0.0), "0:00");
        assert_eq!(clock(201.9), "3:21");
        assert_eq!(join_dot(&["", "B"]), "B");
        assert_eq!(short_error("UNAUTHORIZED_ERROR"), "Not signed in");
    }

    #[test]
    fn page_has_token_slot() {
        assert!(PAGE.contains("%%DEVELOPER_TOKEN%%"));
    }
}
