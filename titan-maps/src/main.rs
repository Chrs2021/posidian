//! titan-maps: a map with the phone on it, on titan-ui (the Rust port of the Python titan-maps in
//! the overlay).
//!
//! OpenStreetMap's raster tiles, edge to edge under the floating header; the GPS fix from gpsd
//! (titan-gnss-open feeds it) as a dot, its accuracy as a circle, and where the phone points
//! (titan_ui::sensors::Heading, the compass's tilt-compensated heading, to true north once the
//! declination is known) as a cone from the dot. Drag pans, pinch or +/- zoom, a double tap
//! zooms in; the target button goes back to the fix and follows it.
//!
//! The GPS button switches the receiver (titan-location, as Location and Compass do; off by
//! default: it drains the battery).
//!
//! Tiles (docs/desktop.md, "Maps"): only the ones on screen are fetched, two connections at
//! most, with our own User-Agent, cached on disk in ~/.cache/titan-maps for as long as the server
//! says and at least 7 days, then revalidated (If-None-Match); a stale tile is shown meanwhile.
//! Without a network the cache is the map; without a tile, a coarser one stretched.
//! ~/.config/titan-maps.json can set "tile_url", "user_agent" (add a contact) and "attribution".

use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{cairo, gdk, gdk_pixbuf, gio, glib, graphene};
use std::{
    cell::{Cell, OnceCell, RefCell},
    collections::{HashMap, HashSet, VecDeque},
    io::{Read, Write},
    net::TcpStream,
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Condvar, Mutex},
    time::{Duration, Instant},
};
use titan_ui::{
    app, assets,
    frame::AppWindow,
    glass::GlassButton,
    sensors::{self, Heading},
    text::Texts,
    theme,
    water::{rect, rgba, round_half_even, rrect},
};

const TITAN_LOCATION: &str = "/usr/local/bin/titan-location";
const GPSD: &str = "127.0.0.1:2947";
/// titan-cellloc's coarse position from the cell towers: shown while GPS has no fix (and the
/// last fix is missing, or far from it: the phone moved), as titan-gnss-open seeds its search
const CELLLOC: &str = "/run/titan-cellloc.json";
const CELL_FRESH: f64 = 1800.0; // s: an older estimate isn't shown
const MOVED: f64 = 30000.0; // m
const POINTS: [&str; 16] = ["N", "NNE", "NE", "ENE", "E", "ESE", "SE", "SSE", "S", "SSW", "SW", "WSW", "W", "WNW", "NW", "NNW"];
const TILE: f64 = 256.0;
const ZMIN: f64 = 2.0;
const ZMAX: f64 = 19.0;
const EARTH: f64 = 40075016.686; // m, the equator: one world width
const DEFAULT_URL: &str = "https://tile.openstreetmap.org/{z}/{x}/{y}.png";
const DEFAULT_UA: &str = "titan-maps/1.0 (Unihertz Titan Pocket; Debian 12 phone; disk cache)";
const DEFAULT_CREDIT: &str = "© OpenStreetMap contributors";
const CACHE_MAX: u64 = 300 << 20; // bytes on disk; the oldest go first
const FRESH_MIN: f64 = 7.0 * 86400.0; // s: a tile is kept at least this long
const MEM_TILES: usize = 160; // decoded tiles kept (~256 KB each on the GPU)
const CONNECTIONS: usize = 2; // the OSM tile policy's limit
const STALE: f64 = 10.0; // s without a fix: the dot greys
const BLUE: &str = "#2A7DE1";
const GREY: &str = "#8A94A6";
const LAND: &str = "#F2EFE9"; // OSM's land colour: no tile yet

const CSS: &str = "
/* the header floats over a bright map: dark glass, so its text reads */
.titan-header { background-image: linear-gradient(180deg, rgba(34, 44, 70, 0.88),
                                  rgba(14, 20, 40, 0.84)); }
.map-readout { background: rgba(14, 20, 40, 0.80); border-radius: 18px;
               padding: 8px 16px; }
.map-big { font-size: 22px; font-weight: bold; color: #FFFFFF; }
.map-small { font-size: 15px; color: rgba(255, 255, 255, 0.80); }
.map-warn { font-size: 15px; color: #FFD24A; }
.map-credit { font-size: 12px; color: #222222; background: rgba(255, 255, 255, 0.72);
              border-radius: 6px; padding: 1px 6px; }
";

const TARGET: &str = "M12 4.5a7.5 7.5 0 1 0 0 15a7.5 7.5 0 1 0 0-15zM12 1.5v4M12 18.5v4M1.5 12h4\
                      M18.5 12h4M12 10a2 2 0 1 0 0 4a2 2 0 1 0 0-4z";

type Json = serde_json::Value;
type Key = (u32, u32, u32);

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/root".into()))
}

fn now_s() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

fn load_json(p: &Path) -> Option<Json> {
    serde_json::from_slice(&std::fs::read(p).ok()?).ok()
}

/// written 0600 (the view and the last fix stay on the phone)
fn save_json(p: &Path, data: &Json) {
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let tmp = PathBuf::from(format!("{}.tmp", p.display()));
    let ok = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)
        .and_then(|mut f| f.write_all(data.to_string().as_bytes()));
    if ok.is_ok() {
        let _ = std::fs::rename(&tmp, p);
    }
}

struct Conf {
    tile_url: String,
    user_agent: String,
    attribution: String,
}

fn load_conf() -> Conf {
    let c = load_json(&home().join(".config/titan-maps.json")).unwrap_or(Json::Null);
    let s = |k: &str, d: &str| c.get(k).and_then(|v| v.as_str()).unwrap_or(d).to_string();
    Conf { tile_url: s("tile_url", DEFAULT_URL), user_agent: s("user_agent", DEFAULT_UA), attribution: s("attribution", DEFAULT_CREDIT) }
}

fn location_on() -> bool {
    let Ok(mut c) = std::process::Command::new(TITAN_LOCATION)
        .arg("status")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
    else {
        return false;
    };
    let t = Instant::now();
    loop {
        match c.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if t.elapsed() < Duration::from_secs(5) => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = c.kill();
                let _ = c.wait();
                return false;
            }
        }
    }
    let mut out = String::new();
    c.stdout.take().map(|mut s| s.read_to_string(&mut out));
    out.trim() == "on"
}

// ---- Web Mercator: the world is 0..1 across and down ----

fn project(lat: f64, lon: f64) -> (f64, f64) {
    let s = lat.clamp(-85.06, 85.06).to_radians().sin();
    ((lon + 180.0) / 360.0, 0.5 - ((1.0 + s) / (1.0 - s)).ln() / (4.0 * std::f64::consts::PI))
}

fn latitude(y: f64) -> f64 {
    (std::f64::consts::PI * (1.0 - 2.0 * y)).sinh().atan().to_degrees()
}

/// metres (haversine)
fn distance(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> f64 {
    let (p1, p2) = (lat1.to_radians(), lat2.to_radians());
    let h = ((p2 - p1) / 2.0).sin().powi(2) + p1.cos() * p2.cos() * ((lon2 - lon1).to_radians() / 2.0).sin().powi(2);
    2.0 * 6371000.0 * h.sqrt().asin()
}

/// the cells' estimate if recent: (lat, lon, accuracy in m)
fn cell_estimate() -> Option<(f64, f64, f64)> {
    let d = load_json(Path::new(CELLLOC))?;
    let num = |k: &str| d.get(k).and_then(|v| v.as_f64().or_else(|| v.as_str()?.parse().ok()));
    if now_s() - num("time").unwrap_or(0.0) > CELL_FRESH {
        return None;
    }
    let (lat, lon) = (num("lat")?, num("lon")?);
    if lat == 0.0 && lon == 0.0 {
        return None;
    }
    Some((lat, lon, num("accuracy").filter(|a| *a != 0.0).unwrap_or(5000.0)))
}

fn fmt_age(s: f64) -> String {
    if s < 90.0 {
        format!("{} s", s as i64)
    } else if s < 5400.0 {
        format!("{} min", round_half_even(s / 60.0))
    } else if s < 2.0 * 86400.0 {
        format!("{} h", round_half_even(s / 3600.0))
    } else {
        format!("{} days", round_half_even(s / 86400.0))
    }
}

/// an HTTP date ("Wed, 21 Oct 2015 07:28:00 GMT") as Unix seconds
fn http_date(s: &str) -> Option<f64> {
    let p: Vec<&str> = s.split_whitespace().collect();
    if p.len() < 5 {
        return None;
    }
    let day: i32 = p[1].parse().ok()?;
    let mon = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"].iter().position(|m| *m == p[2])? as i32 + 1;
    let year: i32 = p[3].parse().ok()?;
    let t: Vec<i32> = p[4].split(':').filter_map(|x| x.parse().ok()).collect();
    if t.len() != 3 {
        return None;
    }
    glib::DateTime::new(&glib::TimeZone::utc(), year, mon, day, t[0], t[1], t[2] as f64).ok().map(|d| d.to_unix() as f64)
}

// ---- tiles ----

/// what the workers share with the main thread
#[derive(Default)]
struct Shared {
    /// the view's, nearest the middle first
    wanted: Vec<Key>,
    wanted_set: HashSet<Key>,
    /// stand-ins for those: from the disk only
    coarse: Vec<Key>,
    /// not on the disk
    absent: HashSet<Key>,
    /// being read or fetched
    busy: HashSet<Key>,
    /// decoded, in the main thread's memory
    in_mem: HashSet<Key>,
    /// to fetch, with the stale copy's meta
    net: VecDeque<(Key, Json)>,
    /// 404 and the like: not asked again
    gone: HashSet<Key>,
    /// no network: wait before trying again
    offline_until: Option<Instant>,
    /// 403/429: the server says stop
    refused_until: Option<Instant>,
}

struct Pool {
    s: Mutex<Shared>,
    cv: Condvar,
}

/// a decoded tile, ready for a texture on the main thread
struct Decoded {
    bytes: glib::Bytes,
    w: i32,
    h: i32,
    stride: usize,
    alpha: bool,
}

fn decode(data: &[u8]) -> Option<Decoded> {
    let stream = gio::MemoryInputStream::from_bytes(&glib::Bytes::from(data));
    let pb = gdk_pixbuf::Pixbuf::from_stream(&stream, None::<&gio::Cancellable>).ok()?;
    Some(Decoded { bytes: pb.read_pixel_bytes(), w: pb.width(), h: pb.height(), stride: pb.rowstride() as usize, alpha: pb.has_alpha() })
}

fn texture(d: Decoded) -> gdk::Texture {
    let fmt = if d.alpha { gdk::MemoryFormat::R8g8b8a8 } else { gdk::MemoryFormat::R8g8b8 };
    gdk::MemoryTexture::new(d.w, d.h, fmt, &d.bytes, d.stride).upcast()
}

fn cache_dir() -> PathBuf {
    home().join(".cache/titan-maps/tiles")
}

fn tile_path(k: Key) -> PathBuf {
    cache_dir().join(k.0.to_string()).join(k.1.to_string()).join(format!("{}.png", k.2))
}

fn meta_path(k: Key) -> PathBuf {
    tile_path(k).with_extension("json")
}

thread_local! {
    static MAPS: RefCell<std::rc::Weak<Maps>> = RefCell::new(std::rc::Weak::new());
}

/// hand a tile to the main loop (None: none came: the key is free again)
fn deliver(key: Key, d: Option<Decoded>, stale: bool) {
    glib::idle_add_once(move || {
        if let Some(m) = MAPS.with(|w| w.borrow().upgrade()) {
            m.store.deliver(key, d.map(texture), stale);
            m.map.queue_draw();
        }
    });
}

/// the map's tiles: decoded ones in memory, the rest from the disk cache (one thread) or the tile
/// server (CONNECTIONS threads). The view says which it wants (want()); nothing else is fetched.
pub struct TileStore {
    pool: Arc<Pool>,
    mem: RefCell<HashMap<Key, (gdk::Texture, u64)>>,
    clock: Cell<u64>,
}

impl TileStore {
    fn new(conf: &Conf) -> Rc<Self> {
        let pool = Arc::new(Pool { s: Mutex::new(Shared::default()), cv: Condvar::new() });
        let p = pool.clone();
        std::thread::spawn(move || disk_worker(p));
        for _ in 0..CONNECTIONS {
            let (p, url, ua) = (pool.clone(), conf.tile_url.clone(), conf.user_agent.clone());
            std::thread::spawn(move || net_worker(p, url, ua));
        }
        Rc::new(TileStore { pool, mem: RefCell::new(HashMap::new()), clock: Cell::new(0) })
    }

    fn get(&self, key: Key) -> Option<gdk::Texture> {
        let mut mem = self.mem.borrow_mut();
        let e = mem.get_mut(&key)?;
        self.clock.set(self.clock.get() + 1);
        e.1 = self.clock.get();
        Some(e.0.clone())
    }

    fn peek(&self, key: Key) -> Option<gdk::Texture> {
        self.mem.borrow().get(&key).map(|e| e.0.clone())
    }

    /// the tiles the view lacks, most wanted first (replaces the last list), and coarser ones
    /// to stretch over the gaps meanwhile (read from the disk, never fetched)
    fn want(&self, keys: &[Key], coarse: &[Key]) {
        let mut s = self.pool.s.lock().unwrap();
        s.wanted = keys.iter().filter(|k| !s.gone.contains(k)).copied().collect();
        s.wanted_set = s.wanted.iter().copied().collect();
        s.coarse = coarse.iter().filter(|k| !s.absent.contains(k)).copied().collect();
        self.pool.cv.notify_all();
    }

    fn status(&self) -> Option<&'static str> {
        let s = self.pool.s.lock().unwrap();
        let now = Instant::now();
        if s.refused_until.is_some_and(|t| now < t) {
            return Some("The tile server refused: cached map only");
        }
        if s.offline_until.is_some_and(|t| now < t) {
            return Some("Offline: cached map only");
        }
        None
    }

    /// a tile came (stale: shown while it's revalidated, it stays busy)
    fn deliver(&self, key: Key, tex: Option<gdk::Texture>, stale: bool) {
        let mut s = self.pool.s.lock().unwrap();
        if !stale {
            s.busy.remove(&key);
        }
        let Some(tex) = tex else { return };
        let mut mem = self.mem.borrow_mut();
        self.clock.set(self.clock.get() + 1);
        mem.insert(key, (tex, self.clock.get()));
        s.in_mem.insert(key);
        while mem.len() > MEM_TILES {
            let oldest = *mem.iter().min_by_key(|e| e.1.1).unwrap().0;
            mem.remove(&oldest);
            s.in_mem.remove(&oldest);
        }
    }
}

/// a wanted tile nobody's on, or a coarse one
fn next_wanted(s: &mut Shared) -> Option<(Key, bool)> {
    if let Some(k) = s.wanted.iter().find(|k| !s.busy.contains(k) && !s.in_mem.contains(k)).copied() {
        s.busy.insert(k);
        return Some((k, false));
    }
    if let Some(k) = s.coarse.iter().find(|k| !s.busy.contains(k) && !s.in_mem.contains(k) && !s.absent.contains(k)).copied() {
        s.busy.insert(k);
        return Some((k, true));
    }
    None
}

fn disk_worker(pool: Arc<Pool>) {
    unsafe { libc::setpriority(libc::PRIO_PROCESS, libc::gettid() as libc::id_t, 5) };
    prune();
    loop {
        let (key, coarse) = {
            let mut s = pool.s.lock().unwrap();
            loop {
                if let Some(j) = next_wanted(&mut s) {
                    break j;
                }
                s = pool.cv.wait(s).unwrap();
            }
        };
        let path = tile_path(key);
        let meta = load_json(&meta_path(key)).unwrap_or(Json::Null);
        let d = std::fs::read(&path).ok().and_then(|b| {
            let d = decode(&b);
            if d.is_none() {
                let _ = std::fs::remove_file(&path);
            }
            d
        });
        if coarse {
            if d.is_none() {
                pool.s.lock().unwrap().absent.insert(key);
            }
            deliver(key, d, false);
            continue;
        }
        let expires = meta.get("expires").and_then(|e| e.as_f64()).unwrap_or(0.0);
        if d.is_none() || expires < now_s() {
            {
                let mut s = pool.s.lock().unwrap();
                s.busy.insert(key);
                s.net.push_back((key, if d.is_some() { meta } else { Json::Null }));
                pool.cv.notify_all();
            }
            if d.is_some() {
                deliver(key, d, true);
            }
            continue;
        }
        deliver(key, d, false);
    }
}

fn next_net(s: &mut Shared) -> Option<(Key, Json)> {
    let now = Instant::now();
    if s.offline_until.is_some_and(|t| now < t) || s.refused_until.is_some_and(|t| now < t) {
        return None;
    }
    while let Some((key, meta)) = s.net.pop_front() {
        if s.wanted_set.contains(&key) || !meta.is_null() {
            return Some((key, meta));
        }
        s.busy.remove(&key); // scrolled past: not fetched
    }
    None
}

fn net_worker(pool: Arc<Pool>, url: String, ua: String) {
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(10)).user_agent(&ua).build();
    loop {
        let (key, meta) = {
            let mut s = pool.s.lock().unwrap();
            loop {
                if let Some(j) = next_net(&mut s) {
                    break j;
                }
                let until = [s.offline_until, s.refused_until].into_iter().flatten().max();
                s = match until.map(|t| t.saturating_duration_since(Instant::now())) {
                    Some(d) if !d.is_zero() => pool.cv.wait_timeout(s, d).unwrap().0,
                    _ => pool.cv.wait(s).unwrap(),
                };
            }
        };
        match fetch(&agent, &url, key, &meta, &pool) {
            Ok(d) => deliver(key, d, false),
            Err(()) => {
                // no network: again when back
                let mut s = pool.s.lock().unwrap();
                s.offline_until = Some(Instant::now() + Duration::from_secs(20));
                s.net.push_back((key, meta));
            }
        }
    }
}

/// one tile from the server; its texture (None: no change, or none); Err: no network
fn fetch(agent: &ureq::Agent, url: &str, key: Key, meta: &Json, pool: &Pool) -> Result<Option<Decoded>, ()> {
    let u = url.replace("{z}", &key.0.to_string()).replace("{x}", &key.1.to_string()).replace("{y}", &key.2.to_string());
    let mut req = agent.get(&u);
    if let Some(e) = meta.get("etag").and_then(|v| v.as_str()) {
        req = req.set("If-None-Match", e);
    }
    if let Some(m) = meta.get("modified").and_then(|v| v.as_str()) {
        req = req.set("If-Modified-Since", m);
    }
    let resp = match req.call() {
        Ok(r) => r,
        Err(ureq::Error::Status(code, r)) => {
            let mut s = pool.s.lock().unwrap();
            if code == 403 || code == 429 {
                let body = r.into_string().unwrap_or_default();
                eprintln!("titan-maps: the tile server answered {code}: {}", body.chars().take(200).collect::<String>());
                s.refused_until = Some(Instant::now() + Duration::from_secs(300));
            } else if code >= 500 {
                s.offline_until = Some(Instant::now() + Duration::from_secs(30));
            } else {
                s.gone.insert(key);
            }
            return Ok(None);
        }
        Err(_) => return Err(()),
    };
    let status = resp.status();
    if status != 200 && status != 304 {
        pool.s.lock().unwrap().gone.insert(key);
        return Ok(None);
    }
    let max_age = max_age(resp.header("Cache-Control"), resp.header("Expires"));
    let new = serde_json::json!({
        "expires": now_s() + FRESH_MIN.max(max_age),
        "etag": resp.header("ETag").map(str::to_string).or_else(|| meta.get("etag").and_then(|v| v.as_str()).map(str::to_string)),
        "modified": resp.header("Last-Modified").map(str::to_string).or_else(|| meta.get("modified").and_then(|v| v.as_str()).map(str::to_string)),
    });
    let mut d = None;
    if status == 200 {
        let mut data = Vec::new();
        if resp.into_reader().take(4 << 20).read_to_end(&mut data).is_err() {
            return Err(());
        }
        d = decode(&data);
        if d.is_none() {
            return Ok(None);
        }
        let path = tile_path(key);
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = path.with_extension("png.tmp");
        if std::fs::write(&tmp, &data).is_ok() && std::fs::rename(&tmp, &path).is_ok() {
            pool.s.lock().unwrap().absent.remove(&key);
        }
    }
    save_json(&meta_path(key), &new);
    Ok(d)
}

fn max_age(cache_control: Option<&str>, expires: Option<&str>) -> f64 {
    for part in cache_control.unwrap_or("").split(',') {
        if let Some((k, v)) = part.trim().split_once('=') {
            if k == "max-age" && !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()) {
                return v.parse().unwrap_or(0.0);
            }
        }
    }
    expires.and_then(http_date).map_or(0.0, |t| t - now_s())
}

/// keep the disk cache under CACHE_MAX: the least recently used go
fn prune() {
    fn walk(d: &Path, out: &mut Vec<(i64, u64, PathBuf)>) {
        let Ok(rd) = std::fs::read_dir(d) else { return };
        for e in rd.flatten() {
            let p = e.path();
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                walk(&p, out);
            } else if let Ok(m) = std::fs::metadata(&p) {
                use std::os::unix::fs::MetadataExt;
                out.push((m.atime().max(m.mtime()), m.len(), p));
            }
        }
    }
    let mut files = Vec::new();
    walk(&cache_dir(), &mut files);
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    if total <= CACHE_MAX {
        return;
    }
    files.sort();
    for (_, size, p) in files {
        if total as f64 <= CACHE_MAX as f64 * 0.8 {
            break;
        }
        if std::fs::remove_file(&p).is_ok() {
            total -= size;
        }
    }
}

// ---- the map ----

fn to_texture(surf: cairo::ImageSurface) -> gdk::Texture {
    surf.flush();
    let (w, h, stride) = (surf.width(), surf.height(), surf.stride() as usize);
    let data = surf.take_data().map(|d| d.to_vec()).unwrap_or_default();
    gdk::MemoryTexture::new(w, h, gdk::MemoryFormat::B8g8r8a8Premultiplied, &glib::Bytes::from_owned(data), stride).upcast()
}

/// the position's dot: white ring, coloured middle, soft shadow (2x)
fn marker_texture(colour: &str) -> (gdk::Texture, f64) {
    let surf = cairo::ImageSurface::create(cairo::Format::ARgb32, 52, 52).expect("a surface");
    {
        let cr = cairo::Context::new(&surf).expect("a context");
        cr.scale(2.0, 2.0);
        for (r, a) in [(12.5, 0.10), (11.5, 0.16)] {
            cr.arc(13.0, 14.0, r, 0.0, 2.0 * std::f64::consts::PI);
            cr.set_source_rgba(0.0, 0.0, 0.0, a);
            let _ = cr.fill();
        }
        cr.arc(13.0, 13.0, 10.5, 0.0, 2.0 * std::f64::consts::PI);
        cr.set_source_rgb(1.0, 1.0, 1.0);
        let _ = cr.fill();
        let c = |i: usize| u8::from_str_radix(&colour[i..i + 2], 16).unwrap_or(0) as f64 / 255.0;
        cr.arc(13.0, 13.0, 7.5, 0.0, 2.0 * std::f64::consts::PI);
        cr.set_source_rgb(c(1), c(3), c(5));
        let _ = cr.fill();
    }
    (to_texture(surf), 26.0)
}

/// the heading: a wedge width degrees wide, pointing up, fading out (2x)
fn cone_texture(width: f64) -> (gdk::Texture, f64) {
    let radius = 120.0;
    let px = (2.0 * radius * 2.0) as i32;
    let surf = cairo::ImageSurface::create(cairo::Format::ARgb32, px, px).expect("a surface");
    {
        let cr = cairo::Context::new(&surf).expect("a context");
        cr.scale(2.0, 2.0);
        let g = cairo::RadialGradient::new(radius, radius, 0.0, radius, radius, radius);
        g.add_color_stop_rgba(0.0, 0.16, 0.49, 0.88, 0.85);
        g.add_color_stop_rgba(0.6, 0.16, 0.49, 0.88, 0.42);
        g.add_color_stop_rgba(1.0, 0.16, 0.49, 0.88, 0.0);
        let a = (width / 2.0).to_radians();
        let half = std::f64::consts::PI / 2.0;
        cr.move_to(radius, radius);
        cr.arc(radius, radius, radius, -half - a, -half + a);
        cr.close_path();
        let _ = cr.set_source(&g);
        let _ = cr.fill();
    }
    (to_texture(surf), 2.0 * radius)
}

/// the position on the map
#[derive(Clone, Debug)]
pub struct Fix {
    x: f64,
    y: f64,
    lat: f64,
    acc: Option<f64>,
    live: bool,
    cells: bool,
}

mod view_imp {
    use super::*;

    pub struct MapView {
        pub store: OnceCell<Rc<TileStore>>,
        pub cx: Cell<f64>,
        pub cy: Cell<f64>,
        pub zoom: Cell<f64>,
        pub fix: RefCell<Option<Fix>>,
        /// degrees, true (or magnetic) north
        pub heading: Cell<Option<f64>>,
        pub cone_w: Cell<f64>,
        pub cone_dim: Cell<bool>,
        pub last_want: RefCell<Option<(Vec<Key>, Vec<Key>)>>,
        pub markers: OnceCell<[(gdk::Texture, f64); 2]>,
        pub cones: RefCell<HashMap<i32, (gdk::Texture, f64)>>,
        pub texts: Texts,
    }

    impl Default for MapView {
        fn default() -> Self {
            MapView {
                store: OnceCell::new(),
                cx: Cell::new(0.5),
                cy: Cell::new(0.42),
                zoom: Cell::new(3.0),
                fix: RefCell::new(None),
                heading: Cell::new(None),
                cone_w: Cell::new(50.0),
                cone_dim: Cell::new(false),
                last_want: RefCell::new(None),
                markers: OnceCell::new(),
                cones: RefCell::new(HashMap::new()),
                texts: Texts::default(),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for MapView {
        const NAME: &'static str = "TitanMapView";
        type Type = super::MapView;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for MapView {
        fn constructed(&self) {
            self.parent_constructed();
            let w = self.obj();
            w.set_overflow(gtk::Overflow::Hidden);
            w.set_hexpand(true);
            w.set_vexpand(true);
        }
    }

    impl WidgetImpl for MapView {
        fn snapshot(&self, s: &gtk::Snapshot) {
            self.obj().draw(s);
        }
    }
}

glib::wrapper! {
    /// the tiles and what's on them, drawn by the GPU: each tile a texture, the accuracy a
    /// rounded clip, the heading a rotated texture
    pub struct MapView(ObjectSubclass<view_imp::MapView>) @extends gtk::Widget;
}

impl MapView {
    fn new(store: Rc<TileStore>) -> Self {
        let m: Self = glib::Object::new();
        let _ = m.imp().store.set(store);
        let _ = m.imp().markers.set([marker_texture(BLUE), marker_texture(GREY)]);
        m
    }

    fn view(&self) -> (f64, f64, f64) {
        let i = self.imp();
        (i.cx.get(), i.cy.get(), i.zoom.get())
    }

    fn world_at(&self, zoom: f64) -> f64 {
        TILE * 2f64.powf(zoom)
    }

    fn world(&self) -> f64 {
        self.world_at(self.imp().zoom.get())
    }

    fn to_screen(&self, x: f64, y: f64) -> (f64, f64) {
        let (cx, cy, _) = self.view();
        let w = self.world();
        (self.width() as f64 / 2.0 + (x - cx) * w, self.height() as f64 / 2.0 + (y - cy) * w)
    }

    fn from_screen(&self, sx: f64, sy: f64) -> (f64, f64) {
        let (cx, cy, _) = self.view();
        let w = self.world();
        (cx + (sx - self.width() as f64 / 2.0) / w, cy + (sy - self.height() as f64 / 2.0) / w)
    }

    fn set_view(&self, cx: f64, cy: f64, zoom: f64) {
        let i = self.imp();
        i.zoom.set(zoom.clamp(ZMIN, ZMAX));
        i.cx.set(cx.rem_euclid(1.0));
        i.cy.set(cy.clamp(0.0, 1.0));
        self.queue_draw();
    }

    /// the view at zoom with world point (ax, ay) at screen (sx, sy)
    fn anchored(&self, ax: f64, ay: f64, sx: f64, sy: f64, zoom: f64) -> (f64, f64, f64) {
        let zoom = zoom.clamp(ZMIN, ZMAX);
        let w = self.world_at(zoom);
        (ax - (sx - self.width() as f64 / 2.0) / w, ay - (sy - self.height() as f64 / 2.0) / w, zoom)
    }

    fn metres_px(&self, lat: f64) -> f64 {
        self.world() / (EARTH * lat.to_radians().cos())
    }

    fn cone(&self, width: f64) -> (gdk::Texture, f64) {
        self.imp().cones.borrow_mut().entry(width as i32).or_insert_with(|| cone_texture(width)).clone()
    }

    fn draw(&self, s: &gtk::Snapshot) {
        let (ww, hh) = (self.width() as f64, self.height() as f64);
        if ww <= 0.0 || hh <= 0.0 {
            return;
        }
        let i = self.imp();
        let store = i.store.get().unwrap();
        s.append_color(&rgba(LAND, None), &rect(0.0, 0.0, ww, hh));
        let zoom = i.zoom.get();
        let z = round_half_even(zoom).clamp(0.0, ZMAX) as u32;
        let n = 1i64 << z;
        let ts = TILE * 2f64.powf(zoom - z as f64);
        let world = self.world();
        let (ox, oy) = (i.cx.get() * world - ww / 2.0, i.cy.get() * world - hh / 2.0);
        let (x0, x1) = ((ox / ts).floor() as i64, ((ox + ww) / ts).floor() as i64);
        let (y0, y1) = (((oy / ts).floor() as i64).max(0), (((oy + hh) / ts).floor() as i64).min(n - 1));
        let mut missing: Vec<(f64, Key)> = Vec::new();
        let mut coarse: Vec<Key> = Vec::new();
        let (mx, my) = ((ox + ww / 2.0) / ts, (oy + hh / 2.0) / ts);
        for ty in y0..=y1 {
            for tx in x0..=x1 {
                let key = (z, tx.rem_euclid(n) as u32, ty as u32);
                // whole pixels: no seams between tiles
                let (left, top) = (round_half_even(tx as f64 * ts - ox), round_half_even(ty as f64 * ts - oy));
                let r = rect(left, top, round_half_even((tx + 1) as f64 * ts - ox) - left, round_half_even((ty + 1) as f64 * ts - oy) - top);
                if let Some(tex) = store.get(key) {
                    s.append_texture(&tex, &r);
                    continue;
                }
                missing.push(((tx as f64 + 0.5 - mx).powi(2) + (ty as f64 + 0.5 - my).powi(2), key));
                // meanwhile a coarser tile, stretched
                let mut found = false;
                for d in 1..7u32 {
                    if z < d {
                        break;
                    }
                    if let Some(ptex) = store.peek((z - d, (tx.rem_euclid(n) >> d) as u32, (ty >> d) as u32)) {
                        let size = ts * (1u64 << d) as f64;
                        s.push_clip(&r);
                        s.append_texture(&ptex, &rect((tx >> d) as f64 * size - ox, (ty >> d) as f64 * size - oy, size, size));
                        s.pop();
                        found = true;
                        break;
                    }
                }
                if !found {
                    // none in memory: ask the disk for them
                    for d in 1..5u32 {
                        if z >= d {
                            let k = (z - d, (tx.rem_euclid(n) >> d) as u32, (ty >> d) as u32);
                            if !coarse.contains(&k) {
                                coarse.push(k);
                            }
                        }
                    }
                    let c = rgba("#000000", Some(0.06));
                    s.append_color(&c, &rect(r.x() as f64, r.y() as f64, r.width() as f64, 1.0));
                    s.append_color(&c, &rect(r.x() as f64, r.y() as f64, 1.0, r.height() as f64));
                }
            }
        }
        missing.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        let want = (missing.into_iter().map(|m| m.1).collect::<Vec<_>>(), coarse);
        if i.last_want.borrow().as_ref() != Some(&want) {
            store.want(&want.0, &want.1);
            i.last_want.replace(Some(want));
        }
        self.draw_fix(s);
        self.draw_scale(s, hh);
    }

    fn draw_fix(&self, s: &gtk::Snapshot) {
        let i = self.imp();
        let Some(f) = i.fix.borrow().clone() else { return };
        let (mut px, py) = self.to_screen(f.x, f.y);
        // the world wraps: the copy nearest the middle
        let world = self.world();
        px -= round_half_even((px - self.width() as f64 / 2.0) / world) * world;
        let colour = if f.live { BLUE } else { GREY };
        if let Some(acc) = f.acc.filter(|a| *a != 0.0) {
            let r = acc * self.metres_px(f.lat);
            if r > 9.0 {
                let rr = rrect(px - r, py - r, 2.0 * r, 2.0 * r, r);
                s.push_rounded_clip(&rr);
                s.append_color(&rgba(colour, Some(if f.live { 0.16 } else { 0.10 })), &rect(px - r, py - r, 2.0 * r, 2.0 * r));
                s.pop();
                let c = rgba(colour, Some(if f.live { 0.70 } else { 0.45 }));
                s.append_border(&rr, &[1.5; 4], &[c; 4]);
            }
        }
        if let Some(h) = i.heading.get() {
            let (tex, size) = self.cone(i.cone_w.get());
            let dim = i.cone_dim.get() || !f.live;
            s.save();
            s.translate(&graphene::Point::new(px as f32, py as f32));
            s.rotate(h as f32);
            if dim {
                s.push_opacity(0.45);
            }
            s.append_texture(&tex, &rect(-size / 2.0, -size / 2.0, size, size));
            if dim {
                s.pop();
            }
            s.restore();
        }
        let (tex, size) = &i.markers.get().unwrap()[if f.live { 0 } else { 1 }];
        s.append_texture(tex, &rect(px - size / 2.0, py - size / 2.0, *size, *size));
    }

    /// a scale bar, bottom left: the longest round length under 120 px
    fn draw_scale(&self, s: &gtk::Snapshot, hh: f64) {
        let lat = latitude(self.imp().cy.get());
        let mpp = 1.0 / self.metres_px(lat);
        let mut best = None;
        for m in [1u64, 2, 5, 10, 20, 50, 100, 200, 500, 1000, 2000, 5000, 10000, 20000, 50000, 100000, 200000, 500000, 1000000, 2000000] {
            if m as f64 / mpp <= 120.0 {
                best = Some(m);
            }
        }
        let Some(best) = best else { return };
        let w = best as f64 / mpp;
        let (x, y) = (14.0, hh - 104.0);
        let label = if best >= 1000 { format!("{} km", best / 1000) } else { format!("{best} m") };
        let ink = rgba("#222222", Some(0.85));
        s.append_color(&rgba("#FFFFFF", Some(0.7)), &rect(x - 2.0, y - 18.0, w + 4.0, 24.0));
        s.append_color(&ink, &rect(x, y + 2.0, w, 2.0));
        s.append_color(&ink, &rect(x, y - 4.0, 2.0, 8.0));
        s.append_color(&ink, &rect(x + w - 2.0, y - 4.0, 2.0, 8.0));
        self.imp().texts.text(s, self, x + 4.0, y - 17.0, &label, 13, false, "#222222", 0.0, 1.0, false, None);
    }
}

// ---- the app ----

struct Maps {
    win: AppWindow,
    gps_btn: GlassButton,
    centre_btn: RefCell<Option<GlassButton>>,
    store: Rc<TileStore>,
    map: MapView,
    big: gtk::Label,
    small: gtk::Label,
    warn: gtk::Label,
    drag: RefCell<Option<gtk::GestureDrag>>,
    heading: RefCell<Heading>,
    raw_heading: Cell<Option<f64>>,
    saved_dec: RefCell<Option<Json>>,
    paused: Cell<bool>,
    follow: Cell<bool>,
    /// (from (cx, cy, zoom), to, start, seconds)
    anim: Cell<Option<((f64, f64, f64), (f64, f64, f64), Instant, f64)>>,
    drag_from: Cell<Option<(f64, f64)>>,
    /// (zoom at the start, the world point held)
    pinch: Cell<Option<(f64, (f64, f64))>>,
    sock: RefCell<Option<TcpStream>>,
    buf: RefCell<Vec<u8>>,
    tpv: RefCell<Json>,
    sats: Cell<Option<(i64, i64)>>,
    gps_on: Cell<bool>,
    busy: Cell<bool>,
    fix_t: Cell<Option<Instant>>,
    /// the last fix: {"x", "y", "lat", "acc", "time"}
    last: RefCell<Option<Json>>,
    saved_t: Cell<f64>,
    weak: RefCell<std::rc::Weak<Maps>>,
}

fn state_file() -> PathBuf {
    home().join(".local/share/titan-maps/state.json")
}

fn decl_file() -> PathBuf {
    home().join(".local/share/titan-sensors/declination.json")
}

fn f64_of(v: &Json, k: &str) -> Option<f64> {
    v.get(k).and_then(|x| x.as_f64())
}

impl Maps {
    fn new(app: &gtk::Application) -> Rc<Self> {
        let gps_btn = GlassButton::new(Some("GPS")).with_icon(assets::icon("location")).with_height(46).with_text_size(17).with_toggle(false);
        gps_btn.set_tooltip_text(Some("Switch the GPS receiver (as in Location)"));
        let win = AppWindow::new(app, "Maps", Some("GPS off"), None);
        win.header().add_action(&gps_btn);
        win.set_tilt_reader(false);
        theme::add_css(&WidgetExt::display(&win), CSS);
        let conf = load_conf();
        let store = TileStore::new(&conf);
        let map = MapView::new(store.clone());
        let saved_dec = load_json(&decl_file());
        let st = load_json(&state_file()).unwrap_or(Json::Null);
        let view = st.get("view").filter(|v| !v.is_null());
        if let Some(v) = view {
            map.set_view(f64_of(v, "x").unwrap_or(0.5), f64_of(v, "y").unwrap_or(0.42), f64_of(v, "zoom").unwrap_or(3.0));
        }
        let last = st.get("fix").filter(|f| f.is_object()).cloned();
        if let Some(l) = &last {
            let (x, y) = (f64_of(l, "x").unwrap_or(0.5), f64_of(l, "y").unwrap_or(0.5));
            map.imp().fix.replace(Some(Fix { x, y, lat: f64_of(l, "lat").unwrap_or(0.0), acc: f64_of(l, "acc"), live: false, cells: false }));
            if view.is_none() {
                map.set_view(x, y, 15.0);
            }
        } else if view.is_none() {
            if let Some((lat, lon)) = saved_dec.as_ref().and_then(|d| Some((f64_of(d, "lat")?, f64_of(d, "lon")?))) {
                // where the compass last saw a fix
                let (x, y) = project(lat, lon);
                map.set_view(x, y, 12.0);
            }
        }
        let label = |css: &str| theme::label("", &[css], 0.0);
        let m = Rc::new(Maps {
            win,
            gps_btn,
            centre_btn: RefCell::new(None),
            store,
            map,
            big: label("map-big"),
            small: label("map-small"),
            warn: label("map-warn"),
            drag: RefCell::new(None),
            heading: RefCell::new(Heading::new(50)),
            raw_heading: Cell::new(None),
            saved_dec: RefCell::new(saved_dec),
            paused: Cell::new(true),
            follow: Cell::new(true),
            anim: Cell::new(None),
            drag_from: Cell::new(None),
            pinch: Cell::new(None),
            sock: RefCell::new(None),
            buf: RefCell::new(Vec::new()),
            tpv: RefCell::new(serde_json::json!({})),
            sats: Cell::new(None),
            gps_on: Cell::new(false),
            busy: Cell::new(false),
            fix_t: Cell::new(None),
            last: RefCell::new(last),
            saved_t: Cell::new(0.0),
            weak: RefCell::new(std::rc::Weak::new()),
        });
        m.weak.replace(Rc::downgrade(&m));
        MAPS.with(|w| w.replace(Rc::downgrade(&m)));
        m.build(&conf);
        let w = m.me();
        m.gps_btn.connect_clicked(move |b| {
            if let Some(m) = w.upgrade() {
                m.on_gps(b.is_active());
            }
        });
        let w = m.me();
        m.win.connect_close_request(move |_| {
            if let Some(m) = w.upgrade() {
                m.heading.borrow_mut().stop();
                m.sock.replace(None);
                m.save_state();
            }
            glib::Propagation::Proceed
        });
        let w = m.me();
        m.win.connect_is_active_notify(move |_| {
            if let Some(m) = w.upgrade() {
                m.update_pause();
            }
        });
        let w = m.me();
        m.win.add_tick_callback(move |_, _| match w.upgrade() {
            Some(m) => {
                m.on_tick();
                glib::ControlFlow::Continue
            }
            None => glib::ControlFlow::Break,
        });
        Self::every(&m, Duration::from_millis(500), |m| m.update_pause());
        Self::every(&m, Duration::from_secs(3), |m| m.refresh_gps());
        Self::every(&m, Duration::from_secs(2), |m| m.ensure_gpsd());
        Self::every(&m, Duration::from_secs(1), |m| m.show_status());
        m.refresh_gps();
        m.show_status();
        m
    }

    fn me(&self) -> std::rc::Weak<Maps> {
        self.weak.borrow().clone()
    }

    fn every(m: &Rc<Self>, d: Duration, f: fn(&Maps)) {
        let w = Rc::downgrade(m);
        glib::timeout_add_local(d, move || match w.upgrade() {
            Some(m) => {
                f(&m);
                glib::ControlFlow::Continue
            }
            None => glib::ControlFlow::Break,
        });
    }

    // ---- layout ----

    fn build(&self, conf: &Conf) {
        let over = gtk::Overlay::new();
        over.set_child(Some(&self.map));
        // the map edge to edge, the glass header floating over it
        self.win.float_over(&over);
        let tools = gtk::Box::new(gtk::Orientation::Vertical, 10);
        tools.set_halign(gtk::Align::End);
        tools.set_valign(gtk::Align::End);
        tools.set_margin_end(14);
        tools.set_margin_bottom(40);
        let specs: [(&str, &str, fn(&Maps)); 3] = [
            (assets::icon("plus"), "Zoom in (+)", |m| m.zoom_by(1.0, None)),
            (assets::icon("minus"), "Zoom out (-)", |m| m.zoom_by(-1.0, None)),
            (TARGET, "Back to the position, and follow it (C)", |m| m.recentre()),
        ];
        for (icon, tip, f) in specs {
            let b = GlassButton::new(None).with_icon(icon).with_height(58);
            b.set_tooltip_text(Some(tip));
            let w = self.me();
            b.connect_clicked(move |_| {
                if let Some(m) = w.upgrade() {
                    f(&m);
                }
            });
            tools.append(&b);
            self.centre_btn.replace(Some(b));
        }
        over.add_overlay(&tools);
        let bx = gtk::Box::new(gtk::Orientation::Vertical, 1);
        bx.add_css_class("map-readout");
        bx.set_halign(gtk::Align::Start);
        bx.set_valign(gtk::Align::End);
        bx.set_margin_start(14);
        bx.set_margin_bottom(14);
        bx.set_can_target(false);
        for l in [&self.big, &self.small, &self.warn] {
            bx.append(l);
        }
        over.add_overlay(&bx);
        let credit = theme::label(&conf.attribution, &["map-credit"], 0.0);
        credit.set_halign(gtk::Align::End);
        credit.set_valign(gtk::Align::End);
        credit.set_margin_end(14);
        credit.set_margin_bottom(10);
        credit.set_can_target(false);
        over.add_overlay(&credit);

        let drag = gtk::GestureDrag::new();
        let w = self.me();
        drag.connect_drag_begin(move |_, _, _| {
            if let Some(m) = w.upgrade() {
                let (cx, cy, _) = m.map.view();
                m.drag_from.set(Some((cx, cy)));
                m.anim.set(None);
            }
        });
        let w = self.me();
        drag.connect_drag_update(move |_, dx, dy| {
            if let Some(m) = w.upgrade() {
                m.on_drag_update(dx, dy);
            }
        });
        self.map.add_controller(drag.clone());
        self.drag.replace(Some(drag));
        let pinch = gtk::GestureZoom::new();
        pinch.set_propagation_phase(gtk::PropagationPhase::Capture);
        let w = self.me();
        pinch.connect_begin(move |g, _| {
            if let (Some(m), Some((x, y))) = (w.upgrade(), g.bounding_box_center()) {
                m.anim.set(None);
                m.stop_follow();
                m.pinch.set(Some((m.map.view().2, m.map.from_screen(x, y))));
            }
        });
        let w = self.me();
        pinch.connect_scale_changed(move |g, scale| {
            let (Some(m), Some((x, y))) = (w.upgrade(), g.bounding_box_center()) else { return };
            let Some((z0, (ax, ay))) = m.pinch.get() else { return };
            if scale > 0.0 {
                let (cx, cy, z) = m.map.anchored(ax, ay, x, y, z0 + scale.log2());
                m.map.set_view(cx, cy, z);
            }
        });
        let w = self.me();
        pinch.connect_end(move |_, _| {
            if let Some(m) = w.upgrade() {
                m.pinch.set(None);
                // a finger left on the map drags on from here
                let off = m.drag.borrow().as_ref().and_then(|d| d.offset());
                let (cx, cy, _) = m.map.view();
                let wd = m.map.world();
                m.drag_from.set(off.map(|(dx, dy)| (cx + dx / wd, cy + dy / wd)));
            }
        });
        self.map.add_controller(pinch);
        let taps = gtk::GestureClick::new();
        let w = self.me();
        taps.connect_pressed(move |_, n, x, y| {
            if let (Some(m), 2) = (w.upgrade(), n) {
                m.zoom_by(1.0, Some((x, y)));
            }
        });
        self.map.add_controller(taps);
        let wheel = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL | gtk::EventControllerScrollFlags::DISCRETE);
        let w = self.me();
        wheel.connect_scroll(move |_, _, dy| {
            if let Some(m) = w.upgrade() {
                m.zoom_by(-dy * 0.5, None);
            }
            glib::Propagation::Stop
        });
        self.map.add_controller(wheel);
        let keys = gtk::EventControllerKey::new();
        let w = self.me();
        keys.connect_key_pressed(move |_, k, _, _| match w.upgrade() {
            Some(m) => m.on_map_key(k),
            None => glib::Propagation::Proceed,
        });
        self.win.add_controller(keys);
        self.show_follow();
    }

    // ---- moving the map ----

    fn stop_follow(&self) {
        if self.follow.get() {
            self.follow.set(false);
            self.show_follow();
        }
    }

    fn show_follow(&self) {
        if let Some(b) = self.centre_btn.borrow().as_ref() {
            b.set_kind(if self.follow.get() && self.map.imp().fix.borrow().is_some() { "lit" } else { "" });
        }
    }

    fn animate(&self, cx: f64, cy: f64, zoom: f64, secs: f64) {
        let from = self.map.view();
        // the short way round the world
        let cx = from.0 + ((cx - from.0 + 0.5).rem_euclid(1.0) - 0.5);
        self.anim.set(Some((from, (cx, cy, zoom.clamp(ZMIN, ZMAX)), Instant::now(), secs)));
    }

    fn zoom_by(&self, dz: f64, at: Option<(f64, f64)>) {
        let base = self.anim.get().map_or(self.map.view(), |a| a.1);
        let zoom = if dz == 1.0 || dz == -1.0 { round_half_even(base.2 + dz) } else { base.2 + dz };
        let fix = self.map.imp().fix.borrow().clone();
        match (at, self.follow.get(), fix) {
            (_, true, Some(f)) => self.animate(f.x, f.y, zoom, 0.3),
            (None, _, _) => self.animate(base.0, base.1, zoom, 0.3),
            (Some((sx, sy)), _, _) => {
                let (ax, ay) = self.map.from_screen(sx, sy);
                let (cx, cy, z) = self.map.anchored(ax, ay, sx, sy, zoom);
                self.animate(cx, cy, z, 0.3);
            }
        }
    }

    fn recentre(&self) {
        self.follow.set(true);
        self.show_follow();
        let Some(f) = self.map.imp().fix.borrow().clone() else {
            self.big.set_text("No position yet");
            return;
        };
        self.animate(f.x, f.y, self.map.view().2.max(if f.live { 15.0 } else { 13.0 }), 0.45);
    }

    fn on_drag_update(&self, dx: f64, dy: f64) {
        let Some((fx, fy)) = self.drag_from.get() else { return };
        if self.pinch.get().is_some() {
            return;
        }
        if dx.abs() + dy.abs() > 6.0 {
            self.stop_follow();
        }
        let w = self.map.world();
        self.map.set_view(fx - dx / w, fy - dy / w, self.map.view().2);
    }

    fn on_map_key(&self, k: gdk::Key) -> glib::Propagation {
        let name = k.name().map(|n| n.to_string()).unwrap_or_default();
        let (cx, cy, z) = self.map.view();
        let step = 0.25 * self.map.width().min(self.map.height()) as f64 / self.map.world();
        let pan = match name.as_str() {
            "Left" => Some((-step, 0.0)),
            "Right" => Some((step, 0.0)),
            "Up" => Some((0.0, -step)),
            "Down" => Some((0.0, step)),
            _ => None,
        };
        match name.as_str() {
            "plus" | "equal" | "KP_Add" => self.zoom_by(1.0, None),
            "minus" | "KP_Subtract" => self.zoom_by(-1.0, None),
            "c" | "C" | "space" | "Return" => self.recentre(),
            "g" | "G" => {
                self.gps_btn.set_active(!self.gps_btn.is_active());
                self.on_gps(self.gps_btn.is_active());
            }
            _ => match pan {
                Some((dx, dy)) => {
                    self.stop_follow();
                    self.animate(cx + dx, cy + dy, z, 0.15);
                }
                None => return glib::Propagation::Proceed,
            },
        }
        glib::Propagation::Stop
    }

    // ---- running or paused ----

    fn update_pause(&self) {
        let paused = !self.win.is_active() || sensors::screen_off();
        if paused != self.paused.get() {
            self.paused.set(paused);
            if paused {
                self.heading.borrow_mut().stop();
            } else {
                self.heading.borrow_mut().start();
            }
        }
    }

    fn on_tick(&self) {
        if let Some((a, b, t0, secs)) = self.anim.get() {
            let t = (t0.elapsed().as_secs_f64() / secs).min(1.0);
            let e = 1.0 - (1.0 - t).powi(3);
            self.map.set_view(a.0 + (b.0 - a.0) * e, a.1 + (b.1 - a.1) * e, a.2 + (b.2 - a.2) * e);
            if t >= 1.0 {
                self.anim.set(None);
            }
        }
        if self.paused.get() {
            return; // the sensors are off
        }
        let mut hd = self.heading.borrow_mut();
        let Some(mut h) = hd.update() else { return };
        if let Some(dec) = self.declination() {
            h = (h + dec).rem_euclid(360.0);
        }
        let raw = match self.raw_heading.get() {
            None => h,
            Some(o) => (o + 0.18 * ((h - o + 540.0).rem_euclid(360.0) - 180.0)).rem_euclid(360.0),
        };
        self.raw_heading.set(Some(raw));
        let width = if hd.quality() >= 2 { 50.0 } else { 90.0 };
        let dim = hd.disturbed();
        let i = self.map.imp();
        let moved = i.heading.get().is_none_or(|m| ((raw - m + 540.0).rem_euclid(360.0) - 180.0).abs() > 0.5);
        if moved || width != i.cone_w.get() || dim != i.cone_dim.get() {
            i.heading.set(Some(raw));
            i.cone_w.set(width);
            i.cone_dim.set(dim);
            self.map.queue_draw();
        }
    }

    fn save_state(&self) {
        let (cx, cy, z) = self.map.view();
        save_json(&state_file(), &serde_json::json!({"view": {"x": cx, "y": cy, "zoom": z}, "fix": *self.last.borrow()}));
    }

    // ---- the GPS ----

    fn refresh_gps(&self) {
        if self.busy.get() {
            return;
        }
        let on = location_on();
        if on != self.gps_on.get() {
            self.gps_on.set(on);
            if !on {
                self.tpv.replace(serde_json::json!({}));
                self.sats.set(None);
                self.lose_fix();
            }
        }
        self.gps_btn.set_active(on);
    }

    fn on_gps(&self, on: bool) {
        if self.busy.get() {
            return;
        }
        let Ok(child) = std::process::Command::new(TITAN_LOCATION).arg(if on { "on" } else { "off" }).spawn() else { return };
        self.busy.set(true);
        let w = self.me();
        glib::child_watch_add_local(glib::Pid(child.id() as i32), move |_, _| {
            if let Some(m) = w.upgrade() {
                m.busy.set(false);
                m.refresh_gps();
                m.show_status();
            }
        });
        self.show_status();
    }

    fn ensure_gpsd(&self) {
        if self.sock.borrow().is_some() || !self.gps_on.get() {
            return;
        }
        let Ok(addr) = GPSD.parse() else { return };
        let Ok(mut s) = TcpStream::connect_timeout(&addr, Duration::from_secs(2)) else { return };
        if s.write_all(b"?WATCH={\"enable\":true,\"json\":true}\n").is_err() || s.set_nonblocking(true).is_err() {
            return;
        }
        let fd = s.as_raw_fd();
        self.sock.replace(Some(s));
        self.buf.borrow_mut().clear();
        let w = self.me();
        glib::source::unix_fd_add_local(fd, glib::IOCondition::IN | glib::IOCondition::HUP | glib::IOCondition::ERR, move |_, _| match w.upgrade() {
            Some(m) => m.on_gpsd(),
            None => glib::ControlFlow::Break,
        });
    }

    fn on_gpsd(&self) -> glib::ControlFlow {
        let mut data = vec![0u8; 65536];
        let n = match self.sock.borrow_mut().as_mut().map(|s| s.read(&mut data)) {
            Some(Ok(n)) => n,
            Some(Err(e)) if e.kind() == std::io::ErrorKind::WouldBlock => return glib::ControlFlow::Continue,
            _ => 0,
        };
        if n == 0 {
            self.sock.replace(None);
            return glib::ControlFlow::Break;
        }
        self.buf.borrow_mut().extend_from_slice(&data[..n]);
        loop {
            let line = {
                let mut b = self.buf.borrow_mut();
                let Some(i) = b.iter().position(|c| *c == b'\n') else { break };
                b.drain(..=i).collect::<Vec<u8>>()
            };
            let Ok(msg) = serde_json::from_slice::<Json>(&line[..line.len() - 1]) else { continue };
            match msg.get("class").and_then(|c| c.as_str()) {
                Some("TPV") => self.on_tpv(msg),
                Some("SKY") => {
                    if let Some(sats) = msg.get("satellites").and_then(|s| s.as_array()) {
                        let used = sats.iter().filter(|x| x.get("used").and_then(|u| u.as_bool()).unwrap_or(false)).count();
                        self.sats.set(Some((used as i64, sats.len() as i64)));
                    } else if msg.get("uSat").is_some() {
                        let n = |k: &str| msg.get(k).and_then(|v| v.as_i64()).unwrap_or(0);
                        self.sats.set(Some((n("uSat"), n("nSat"))));
                    }
                }
                _ => {}
            }
        }
        glib::ControlFlow::Continue
    }

    fn on_tpv(&self, t: Json) {
        self.tpv.replace(t.clone());
        let mode = t.get("mode").and_then(|m| m.as_i64()).unwrap_or(0);
        let (Some(lat), Some(lon)) = (f64_of(&t, "lat"), f64_of(&t, "lon")) else { return };
        if mode < 2 {
            return;
        }
        let (x, y) = project(lat, lon);
        let acc = f64_of(&t, "eph").filter(|a| *a != 0.0).or_else(|| {
            let m = f64_of(&t, "epx").unwrap_or(0.0).max(f64_of(&t, "epy").unwrap_or(0.0));
            (m != 0.0).then_some(m)
        });
        let first = self.map.imp().fix.borrow().as_ref().is_none_or(|f| !f.live);
        self.map.imp().fix.replace(Some(Fix { x, y, lat, acc, live: true, cells: false }));
        self.fix_t.set(Some(Instant::now()));
        self.last.replace(Some(serde_json::json!({"x": x, "y": y, "lat": lat, "acc": acc, "time": now_s()})));
        if self.follow.get() {
            let z = self.map.view().2;
            self.animate(x, y, if first { z.max(16.0) } else { z }, if first { 0.6 } else { 0.4 });
        }
        self.map.queue_draw();
        self.show_follow();
        self.remember_declination(&t);
        if now_s() - self.saved_t.get() > 30.0 {
            self.saved_t.set(now_s());
            self.save_state();
        }
    }

    fn lose_fix(&self) {
        let mut fix = self.map.imp().fix.borrow_mut();
        if let Some(f) = fix.as_mut().filter(|f| f.live) {
            f.live = false;
            self.map.queue_draw();
        }
    }

    /// east-positive, from gpsd with a fix, else the last fix's (the compass's file)
    fn declination(&self) -> Option<f64> {
        let t = self.tpv.borrow();
        if self.gps_on.get() && t.get("mode").and_then(|m| m.as_i64()).unwrap_or(0) >= 2 {
            if let Some(d) = f64_of(&t, "magvar") {
                return Some(d);
            }
        }
        self.saved_dec.borrow().as_ref().and_then(|d| f64_of(d, "magvar"))
    }

    /// as titan-compass does: true north later without the GPS
    fn remember_declination(&self, t: &Json) {
        let Some(dec) = f64_of(t, "magvar") else { return };
        let old = self.saved_dec.borrow().clone().unwrap_or(Json::Null);
        if (f64_of(&old, "magvar").unwrap_or(999.0) - dec).abs() < 0.05 && now_s() - f64_of(&old, "saved").unwrap_or(0.0) < 3600.0 {
            return;
        }
        let v = serde_json::json!({"magvar": dec, "lat": t.get("lat"), "lon": t.get("lon"), "time": t.get("time"), "saved": now_s()});
        save_json(&decl_file(), &v);
        self.saved_dec.replace(Some(v));
    }

    // ---- the readout ----

    /// the cells' estimate in the marker's place while GPS has no fix: when there's no last fix,
    /// or the phone moved far from it
    fn show_cells(&self) {
        let f = self.map.imp().fix.borrow().clone();
        if f.as_ref().is_some_and(|f| f.live) {
            return;
        }
        let Some((lat, lon, acc)) = cell_estimate() else { return };
        let was_cells = f.as_ref().is_some_and(|f| f.cells);
        if let Some(l) = self.last.borrow().as_ref() {
            if !was_cells {
                let lon_last = f64_of(l, "x").unwrap_or(0.0) * 360.0 - 180.0;
                if distance(f64_of(l, "lat").unwrap_or(0.0), lon_last, lat, lon) <= MOVED.max(3.0 * acc) {
                    return;
                }
            }
        }
        let (x, y) = project(lat, lon);
        self.map.imp().fix.replace(Some(Fix { x, y, lat, acc: Some(acc), live: false, cells: true }));
        if !was_cells && self.follow.get() {
            self.animate(x, y, 12.0, 0.45);
        }
        self.map.queue_draw();
    }

    fn show_status(&self) {
        let stale = self.fix_t.get().is_none_or(|t| t.elapsed().as_secs_f64() > STALE);
        if self.map.imp().fix.borrow().as_ref().is_some_and(|f| f.live) && stale {
            self.lose_fix();
        }
        self.show_cells();
        let f = self.map.imp().fix.borrow().clone();
        let mode = self.tpv.borrow().get("mode").and_then(|m| m.as_i64()).unwrap_or(0);
        let sub = if self.busy.get() {
            "Switching the GPS…".to_string()
        } else if !self.gps_on.get() {
            "GPS off".to_string()
        } else if self.sock.borrow().is_none() {
            "Waiting for gpsd…".to_string()
        } else {
            let mut s = match mode {
                2 => "2D fix",
                3 => "3D fix",
                m if m >= 2 => "?",
                _ => "Searching for satellites…",
            }
            .to_string();
            if let Some((u, n)) = self.sats.get() {
                s += &format!(" · {u} of {n} satellites");
            }
            s
        };
        if self.win.header().subtitle_label().text() != sub {
            self.win.header().set_subtitle(Some(&sub));
        }
        let big = match &f {
            Some(f) if f.live => f.acc.filter(|a| *a != 0.0).map_or("Accuracy unknown".into(), |a| format!("±{a:.0} m")),
            Some(f) if f.cells => format!("\u{2248} ±{:.0} km (cell towers)", (f.acc.unwrap_or(0.0) / 1000.0).max(0.1)),
            _ => match self.last.borrow().as_ref() {
                Some(l) => format!("Last fix {} ago", fmt_age(now_s() - f64_of(l, "time").unwrap_or(now_s()))),
                None => "No position".into(),
            },
        };
        let mut hd = self.heading.borrow_mut();
        let small = match self.map.imp().heading.get() {
            None => if hd.available() { "Compass starting…" } else { "No compass" }.to_string(),
            Some(h) => {
                let mut s = format!(
                    "Facing {} {}° {}",
                    POINTS[((h.rem_euclid(360.0) + 11.25) / 22.5) as usize % 16],
                    round_half_even(h) as i64 % 360,
                    if self.declination().is_some() { "true" } else { "magnetic" }
                );
                if hd.disturbed() {
                    s += " · magnet nearby?";
                } else if hd.quality() < 2 {
                    s += " · calibrate in Compass";
                }
                s
            }
        };
        let warn = self.store.status().unwrap_or("");
        for (lab, text) in [(&self.big, big.as_str()), (&self.small, small.as_str()), (&self.warn, warn)] {
            if lab.text() != text {
                lab.set_text(text);
            }
        }
        self.warn.set_visible(!warn.is_empty());
        self.show_follow();
    }
}

fn main() -> glib::ExitCode {
    app::run("org.titanpocket.maps", Some("titan-maps"), move |a| {
        let m = Maps::new(a);
        let win = m.win.clone();
        win.connect_destroy(move |_| {
            let _ = &m;
        });
        win
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn geometry() {
        let (x, y) = project(0.0, 0.0);
        assert!((x - 0.5).abs() < 1e-12 && (y - 0.5).abs() < 1e-12);
        let (_, y) = project(51.5, -0.12);
        assert!((latitude(y) - 51.5).abs() < 1e-9);
        assert!((distance(0.0, 0.0, 0.0, 1.0) - 111194.9).abs() < 1.0);
        assert_eq!(fmt_age(30.0), "30 s");
        assert_eq!(fmt_age(150.0), "2 min");
        assert_eq!(fmt_age(3.0 * 86400.0), "3 days");
        assert_eq!(http_date("Wed, 21 Oct 2015 07:28:00 GMT"), Some(1445412480.0));
        assert_eq!(max_age(Some("public, max-age=604800"), None), 604800.0);
        assert_eq!(tile_path((3, 4, 5)).file_name().unwrap(), "5.png");
        assert_eq!(meta_path((3, 4, 5)).file_name().unwrap(), "5.json");
    }
}
