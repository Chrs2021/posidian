//! The Cells page's map: the towers the phone hears and the phone's last GPS position, on
//! OpenStreetMap's raster tiles (private/phone-apps.md, "Cell towers").
//!
//! Tiles are titan-maps' (its disk cache, ~/.cache/titan-maps/tiles, and its server and
//! User-Agent from ~/.config/titan-maps.json): a tile Maps has is drawn from the cache; a
//! missing one is fetched the way Maps does (two at a time, written back with its expiry), and
//! a coarser one stands in meanwhile. Stale tiles are drawn as they are: Maps revalidates them.
//!
//! The map fits its marks until +/− is used; the target button fits them again. It does not pan
//! by dragging: the page scrolls under the finger. Positions stay in memory, never logged.
use gtk::{cairo, gdk_pixbuf::Pixbuf, gio, glib, prelude::*};
use serde_json::Value;
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    io::Read,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use titan_ui::{assets, glass::GlassButton};

const TILE: f64 = 256.0;
const ZMIN: i32 = 3;
const ZMAX: i32 = 17;
const ZONE: i32 = 15; // the zoom for a single mark
const EARTH: f64 = 40_075_016.686; // m: the equator, one world width
const HEIGHT: i32 = 340;
const BUTTONS_W: f64 = 84.0; // the +/−/fit column on the right: marks fit left of it
const CONNECTIONS: usize = 2; // the OSM tile policy's limit
const FRESH_MIN: u64 = 7 * 86400; // s: as titan-maps
const MEM_TILES: usize = 96;
const TILE_URL: &str = "https://tile.openstreetmap.org/{z}/{x}/{y}.png";
const USER_AGENT: &str = "titan-maps/1.0 (Unihertz Titan Pocket; Debian 12 phone; disk cache)";
const CREDIT: &str = "© OpenStreetMap contributors";

const LAND: (f64, f64, f64) = (0xF2 as f64 / 255.0, 0xEF as f64 / 255.0, 0xE9 as f64 / 255.0);
const SERVING: (f64, f64, f64) = (0.93, 0.35, 0.10);
const NEIGHBOUR: (f64, f64, f64) = (0.52, 0.33, 0.85);
const PHONE: (f64, f64, f64) = (0x2A as f64 / 255.0, 0x7D as f64 / 255.0, 0xE1 as f64 / 255.0);

pub const CSS: &str = "
.map-credit { font-size: 12px; color: #222222; background: rgba(255, 255, 255, 0.72);
              border-radius: 6px; padding: 1px 6px; }
.map-note { font-size: 16px; color: white; background: rgba(14, 20, 40, 0.80);
            border-radius: 12px; padding: 6px 12px; }
";

/// What the map shows: a tower or the phone
#[derive(Debug, Clone, PartialEq)]
pub struct Mark {
    pub lat: f64,
    pub lon: f64,
    pub range: f64, // m: the tower's spread in the database; 0 for the phone
    pub kind: Kind,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Serving,
    Neighbour,
    Phone,
}

/// Web Mercator: the world is 0..1 across and down
pub fn project(lat: f64, lon: f64) -> (f64, f64) {
    let s = lat.clamp(-85.06, 85.06).to_radians().sin();
    ((lon + 180.0) / 360.0, 0.5 - ((1.0 + s) / (1.0 - s)).ln() / (4.0 * std::f64::consts::PI))
}

/// The great-circle distance in metres
pub fn dist(a: (f64, f64), b: (f64, f64)) -> f64 {
    let (la1, lo1, la2, lo2) = (a.0.to_radians(), a.1.to_radians(), b.0.to_radians(), b.1.to_radians());
    let h = ((la2 - la1) / 2.0).sin().powi(2) + la1.cos() * la2.cos() * ((lo2 - lo1) / 2.0).sin().powi(2);
    2.0 * 6_371_000.0 * h.sqrt().asin()
}

/// The marks in a report: the towers with a site, the phone's last position
pub fn marks(r: &Value) -> Vec<Mark> {
    let mut m = vec![];
    for c in r.get("cells").and_then(Value::as_array).into_iter().flatten() {
        let Some(s) = c.get("site") else { continue };
        let (Some(lat), Some(lon)) = (s.get("lat").and_then(Value::as_f64), s.get("lon").and_then(Value::as_f64)) else { continue };
        let serving = c.get("serving").and_then(Value::as_bool) == Some(true);
        m.push(Mark { lat, lon, range: s.get("range").and_then(Value::as_f64).unwrap_or(0.0), kind: if serving { Kind::Serving } else { Kind::Neighbour } });
    }
    if let Some(p) = r.get("phone") {
        if let (Some(lat), Some(lon)) = (p.get("lat").and_then(Value::as_f64), p.get("lon").and_then(Value::as_f64)) {
            m.push(Mark { lat, lon, range: 0.0, kind: Kind::Phone });
        }
    }
    m
}

/// The centre (world 0..1) and the zoom that show every mark in w × h pixels with a margin
pub fn fit(marks: &[Mark], w: f64, h: f64) -> Option<((f64, f64), i32)> {
    let pts: Vec<(f64, f64)> = marks.iter().map(|m| project(m.lat, m.lon)).collect();
    let (x0, x1) = pts.iter().map(|p| p.0).fold((f64::MAX, f64::MIN), |(a, b), x| (a.min(x), b.max(x)));
    let (y0, y1) = pts.iter().map(|p| p.1).fold((f64::MAX, f64::MIN), |(a, b), y| (a.min(y), b.max(y)));
    if pts.is_empty() {
        return None;
    }
    let c = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
    let (dx, dy) = (x1 - x0, y1 - y0);
    if dx < 1e-9 && dy < 1e-9 {
        return Some((c, ZONE));
    }
    // the largest zoom whose world fits the spread in the view less 60 px each side
    let z = ((w - 120.0).max(40.0) / (dx * TILE)).log2().min(((h - 120.0).max(40.0) / (dy * TILE)).log2());
    Some((c, (z.floor() as i32).clamp(ZMIN, ZMAX)))
}

// ---- tiles ----

type Key = (i32, i64, i64);

struct Conf {
    url: String,
    agent: String,
    credit: String,
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/root".into()))
}

fn load_conf() -> Conf {
    let v: Value = std::fs::read_to_string(home().join(".config/titan-maps.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null);
    let get = |k: &str, d: &str| v.get(k).and_then(Value::as_str).unwrap_or(d).to_string();
    Conf { url: get("tile_url", TILE_URL), agent: get("user_agent", USER_AGENT), credit: get("attribution", CREDIT) }
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// What a fetch came back with
enum Got {
    Tile(Vec<u8>, String), // the PNG and its cache record
    Gone,                  // the server has no such tile
    Refused,               // 403/429: the server asks us to stop
    Offline,
}

/// One tile from the server (a worker thread)
fn fetch(url: String, agent: String) -> Got {
    let r = ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(10)).timeout(Duration::from_secs(20)).user_agent(&agent).build().get(&url).call();
    match r {
        Ok(r) => {
            let max_age = r.header("Cache-Control").and_then(|c| c.split(',').find_map(|p| p.trim().strip_prefix("max-age=")?.parse::<u64>().ok())).unwrap_or(0);
            let etag = r.header("ETag").map(String::from);
            let modified = r.header("Last-Modified").map(String::from);
            let mut data = vec![];
            if r.into_reader().take(1 << 20).read_to_end(&mut data).is_err() || !data.starts_with(b"\x89PNG") {
                return Got::Offline;
            }
            let meta = serde_json::json!({ "expires": now() + max_age.max(FRESH_MIN), "etag": etag, "modified": modified });
            Got::Tile(data, meta.to_string())
        }
        Err(ureq::Error::Status(403 | 429, _)) => Got::Refused,
        Err(ureq::Error::Status(c, _)) if c >= 500 => Got::Offline,
        Err(ureq::Error::Status(..)) => Got::Gone,
        Err(_) => Got::Offline,
    }
}

struct Tiles {
    conf: Conf,
    dir: PathBuf,
    mem: HashMap<Key, (Option<Pixbuf>, u64)>, // decoded (None: not on disk), and when last used
    busy: HashSet<Key>,
    gone: HashSet<Key>,
    pause_until: Option<Instant>, // offline or refused: no fetching till then
    used: u64,
    allow_net: bool,
}

impl Tiles {
    fn path(&self, (z, x, y): Key) -> PathBuf {
        self.dir.join(z.to_string()).join(x.to_string()).join(format!("{y}.png"))
    }

    /// The tile if it's in memory or on disk; looks once on disk
    fn get(&mut self, k: Key) -> Option<Pixbuf> {
        self.used += 1;
        let used = self.used;
        if let Some(e) = self.mem.get_mut(&k) {
            e.1 = used;
            return e.0.clone();
        }
        let pb = Pixbuf::from_file(self.path(k)).ok();
        if self.mem.len() >= MEM_TILES {
            // the least recently used half goes
            let mut ages: Vec<u64> = self.mem.values().map(|e| e.1).collect();
            ages.sort_unstable();
            let cut = ages[ages.len() / 2];
            self.mem.retain(|_, e| e.1 > cut);
        }
        self.mem.insert(k, (pb.clone(), used));
        pb
    }

    /// The tile, or a coarser one with the part of it that covers this one (source x, y, size)
    fn best(&mut self, (z, x, y): Key) -> Option<(Pixbuf, f64, f64, f64)> {
        if let Some(p) = self.get((z, x, y)) {
            return Some((p, 0.0, 0.0, TILE));
        }
        for up in 1..=4 {
            if z - up < 0 {
                break;
            }
            let k = (z - up, x >> up, y >> up);
            if let Some(p) = self.mem.get(&k).and_then(|e| e.0.clone()).or_else(|| self.get(k)) {
                let size = TILE / (1 << up) as f64;
                let mask = (1i64 << up) - 1;
                return Some((p, (x & mask) as f64 * size, (y & mask) as f64 * size, size));
            }
        }
        None
    }

    fn wants_fetch(&self, k: Key) -> bool {
        self.allow_net
            && !self.busy.contains(&k)
            && !self.gone.contains(&k)
            && self.busy.len() < CONNECTIONS
            && self.pause_until.is_none_or(|t| Instant::now() >= t)
            && self.mem.get(&k).is_some_and(|e| e.0.is_none())
    }
}

pub struct TowerMap {
    pub root: gtk::Overlay,
    area: gtk::DrawingArea,
    note: gtk::Label,
    tiles: Rc<RefCell<Tiles>>,
    marks: RefCell<Vec<Mark>>,
    center: Cell<(f64, f64)>,
    zoom: Cell<i32>,
    fitted: Cell<bool>, // follows the marks until +/− is used
}

fn round_button(icon: &str) -> GlassButton {
    let b = GlassButton::new(None).with_icon(assets::icon(icon)).with_height(64);
    b.set_size_request(64, 64);
    b
}

impl TowerMap {
    pub fn new() -> Rc<TowerMap> {
        let conf = load_conf();
        let credit = gtk::Label::new(Some(&conf.credit));
        let dir = std::env::var("TITAN_MAP_TILES").map(PathBuf::from).unwrap_or_else(|_| home().join(".cache/titan-maps/tiles"));
        let allow_net = std::env::var_os("TITAN_MAP_OFFLINE").is_none();
        let tiles = Rc::new(RefCell::new(Tiles { conf, dir, mem: HashMap::new(), busy: HashSet::new(), gone: HashSet::new(), pause_until: None, used: 0, allow_net }));

        let area = gtk::DrawingArea::new();
        area.set_content_height(HEIGHT);
        area.set_hexpand(true);
        let root = gtk::Overlay::new();
        root.set_child(Some(&area));
        root.set_overflow(gtk::Overflow::Hidden);
        root.add_css_class("map-frame");

        credit.add_css_class("map-credit");
        credit.set_halign(gtk::Align::End);
        credit.set_valign(gtk::Align::End);
        credit.set_margin_end(6);
        credit.set_margin_bottom(4);
        root.add_overlay(&credit);

        let note = gtk::Label::new(None);
        note.add_css_class("map-note");
        note.set_wrap(true);
        note.set_halign(gtk::Align::Start);
        note.set_valign(gtk::Align::Start);
        note.set_margin_start(10);
        note.set_margin_top(10);
        note.set_margin_end(90);
        note.set_visible(false);
        root.add_overlay(&note);

        let buttons = gtk::Box::new(gtk::Orientation::Vertical, 10);
        buttons.set_halign(gtk::Align::End);
        buttons.set_valign(gtk::Align::Start);
        buttons.set_margin_top(10);
        buttons.set_margin_end(10);
        let (zin, zout, fitb) = (round_button("plus"), round_button("minus"), round_button("location"));
        buttons.append(&zin);
        buttons.append(&zout);
        buttons.append(&fitb);
        root.add_overlay(&buttons);

        let map = Rc::new(TowerMap { root, area, note, tiles, marks: RefCell::default(), center: Cell::new((0.5, 0.5)), zoom: Cell::new(ZMIN), fitted: Cell::new(true) });
        let w = Rc::downgrade(&map);
        map.area.set_draw_func(move |_, cr, width, height| {
            if let Some(m) = w.upgrade() {
                m.draw(cr, width as f64, height as f64);
            }
        });
        for (b, dz) in [(&zin, 1), (&zout, -1)] {
            let w = Rc::downgrade(&map);
            b.connect_clicked(move |_| {
                if let Some(m) = w.upgrade() {
                    m.fitted.set(false);
                    m.zoom.set((m.zoom.get() + dz).clamp(ZMIN, ZMAX));
                    m.area.queue_draw();
                }
            });
        }
        let w = Rc::downgrade(&map);
        fitb.connect_clicked(move |_| {
            if let Some(m) = w.upgrade() {
                m.fitted.set(true);
                m.refit();
            }
        });
        let w = Rc::downgrade(&map);
        map.area.connect_resize(move |_, _, _| {
            if let Some(m) = w.upgrade() {
                m.refit();
            }
        });
        map
    }

    /// The marks to show, and what to say over the map
    pub fn set(&self, marks: Vec<Mark>, note: Option<&str>) {
        self.note.set_visible(note.is_some());
        self.note.set_text(note.unwrap_or(""));
        if *self.marks.borrow() != marks {
            *self.marks.borrow_mut() = marks;
            self.refit();
        }
    }

    fn refit(&self) {
        if self.fitted.get() {
            let (w, h) = (self.area.width().max(300) as f64, self.area.height().max(HEIGHT) as f64);
            if let Some((c, z)) = fit(&self.marks.borrow(), w - BUTTONS_W, h) {
                // centred in the part left of the buttons
                let world = TILE * (1i64 << z) as f64;
                self.center.set((c.0 + BUTTONS_W / 2.0 / world, c.1));
                self.zoom.set(z);
            }
        }
        self.area.queue_draw();
    }

    fn draw(self: Rc<Self>, cr: &cairo::Context, w: f64, h: f64) {
        cr.set_source_rgb(LAND.0, LAND.1, LAND.2);
        let _ = cr.paint();
        let marks = self.marks.borrow();
        if marks.is_empty() {
            return;
        }
        let z = self.zoom.get();
        let n = 1i64 << z;
        let world = TILE * n as f64;
        let (cx, cy) = self.center.get();
        let (left, top) = (cx * world - w / 2.0, cy * world - h / 2.0);
        let to_screen = |lat: f64, lon: f64| {
            let (x, y) = project(lat, lon);
            (x * world - left, y * world - top)
        };

        // the tiles, most central first for the fetches
        let mut keys = vec![];
        for ty in (top / TILE).floor() as i64..=((top + h) / TILE).floor() as i64 {
            for tx in (left / TILE).floor() as i64..=((left + w) / TILE).floor() as i64 {
                if (0..n).contains(&ty) {
                    keys.push((tx, ty));
                }
            }
        }
        let mid = ((left + w / 2.0) / TILE, (top + h / 2.0) / TILE);
        keys.sort_by(|a, b| {
            let d = |k: &(i64, i64)| (k.0 as f64 + 0.5 - mid.0).powi(2) + (k.1 as f64 + 0.5 - mid.1).powi(2);
            d(a).total_cmp(&d(b))
        });
        let mut fetches = vec![];
        {
            let mut t = self.tiles.borrow_mut();
            for &(tx, ty) in &keys {
                let k = (z, tx.rem_euclid(n), ty);
                let (sx, sy) = (tx as f64 * TILE - left, ty as f64 * TILE - top);
                if let Some((pb, ox, oy, size)) = t.best(k) {
                    let _ = cr.save();
                    cr.rectangle(sx, sy, TILE, TILE);
                    cr.clip();
                    let s = TILE / size;
                    cr.translate(sx, sy);
                    cr.scale(s, s);
                    cr.set_source_pixbuf(&pb, -ox, -oy);
                    let _ = cr.paint();
                    let _ = cr.restore();
                }
                if t.wants_fetch(k) {
                    t.busy.insert(k);
                    fetches.push(k);
                }
            }
        }
        for k in fetches {
            self.clone().start_fetch(k);
        }

        // the towers' spread, then the line from the phone to the serving tower, then the marks
        let m_per_px = |lat: f64| EARTH * lat.to_radians().cos() / world;
        for m in marks.iter().filter(|m| m.kind != Kind::Phone && m.range > 0.0) {
            let (x, y) = to_screen(m.lat, m.lon);
            let r = (m.range / m_per_px(m.lat)).min(w.max(h) * 2.0);
            let c = if m.kind == Kind::Serving { SERVING } else { NEIGHBOUR };
            cr.arc(x, y, r, 0.0, std::f64::consts::TAU);
            cr.set_source_rgba(c.0, c.1, c.2, 0.12);
            let _ = cr.fill_preserve();
            cr.set_source_rgba(c.0, c.1, c.2, 0.45);
            cr.set_line_width(1.5);
            let _ = cr.stroke();
        }
        let phone = marks.iter().find(|m| m.kind == Kind::Phone);
        if let (Some(p), Some(s)) = (phone, marks.iter().find(|m| m.kind == Kind::Serving)) {
            let (a, b) = (to_screen(p.lat, p.lon), to_screen(s.lat, s.lon));
            cr.move_to(a.0, a.1);
            cr.line_to(b.0, b.1);
            cr.set_source_rgba(0.1, 0.1, 0.1, 0.7);
            cr.set_line_width(2.5);
            cr.set_dash(&[8.0, 6.0], 0.0);
            let _ = cr.stroke();
            cr.set_dash(&[], 0.0);
        }
        // neighbours under the serving tower, the phone on top
        let order = |k: Kind| match k {
            Kind::Neighbour => 0,
            Kind::Serving => 1,
            Kind::Phone => 2,
        };
        let mut sorted: Vec<&Mark> = marks.iter().collect();
        sorted.sort_by_key(|m| order(m.kind));
        for m in sorted {
            let (x, y) = to_screen(m.lat, m.lon);
            match m.kind {
                Kind::Phone => {
                    cr.arc(x, y, 11.0, 0.0, std::f64::consts::TAU);
                    cr.set_source_rgb(1.0, 1.0, 1.0);
                    let _ = cr.fill();
                    cr.arc(x, y, 8.0, 0.0, std::f64::consts::TAU);
                    cr.set_source_rgb(PHONE.0, PHONE.1, PHONE.2);
                    let _ = cr.fill();
                }
                k => tower(cr, x, y, if k == Kind::Serving { SERVING } else { NEIGHBOUR }, if k == Kind::Serving { 1.25 } else { 0.95 }),
            }
        }
    }

    fn start_fetch(self: Rc<Self>, k: Key) {
        let (url, agent) = {
            let t = self.tiles.borrow();
            (t.conf.url.replace("{z}", &k.0.to_string()).replace("{x}", &k.1.to_string()).replace("{y}", &k.2.to_string()), t.conf.agent.clone())
        };
        glib::MainContext::default().spawn_local(async move {
            let got = gio::spawn_blocking(move || fetch(url, agent)).await.unwrap_or(Got::Offline);
            {
                let mut t = self.tiles.borrow_mut();
                t.busy.remove(&k);
                match got {
                    Got::Tile(data, meta) => {
                        let path = t.path(k);
                        let tmp = path.with_extension("png.tmp");
                        let ok = path.parent().is_some_and(|d| std::fs::create_dir_all(d).is_ok()) && std::fs::write(&tmp, &data).is_ok() && std::fs::rename(&tmp, &path).is_ok();
                        if ok {
                            let _ = std::fs::write(path.with_extension("json"), meta);
                        }
                        let pb = gio::MemoryInputStream::from_bytes(&glib::Bytes::from_owned(data));
                        let pb = Pixbuf::from_stream(&pb, gio::Cancellable::NONE).ok();
                        let used = t.used;
                        t.mem.insert(k, (pb, used));
                    }
                    Got::Gone => {
                        t.gone.insert(k);
                    }
                    Got::Refused => t.pause_until = Some(Instant::now() + Duration::from_secs(300)),
                    Got::Offline => t.pause_until = Some(Instant::now() + Duration::from_secs(20)),
                }
            }
            self.area.queue_draw();
        });
    }
}

/// A mast with its signal arcs, standing on (x, y)
fn tower(cr: &cairo::Context, x: f64, y: f64, c: (f64, f64, f64), s: f64) {
    let _ = cr.save();
    cr.translate(x, y);
    cr.scale(s, s);
    // a disc under it, so it reads on any tile
    cr.arc(0.0, -14.0, 16.0, 0.0, std::f64::consts::TAU);
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.85);
    let _ = cr.fill();
    cr.move_to(0.0, -22.0);
    cr.line_to(-7.0, 0.0);
    cr.move_to(0.0, -22.0);
    cr.line_to(7.0, 0.0);
    cr.move_to(-4.5, -8.0);
    cr.line_to(4.5, -8.0);
    cr.set_source_rgb(c.0, c.1, c.2);
    cr.set_line_width(3.0);
    cr.set_line_cap(cairo::LineCap::Round);
    let _ = cr.stroke();
    // the signal: two arcs each side of the top
    let pi = std::f64::consts::PI;
    for r in [6.5, 11.0] {
        cr.new_sub_path();
        cr.arc(0.0, -22.0, r, -0.6, 0.6);
        cr.new_sub_path();
        cr.arc(0.0, -22.0, r, pi - 0.6, pi + 0.6);
    }
    let _ = cr.stroke();
    cr.arc(0.0, -22.0, 3.0, 0.0, std::f64::consts::TAU);
    let _ = cr.fill();
    let _ = cr.restore();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projection_and_fit() {
        let (x, y) = project(0.0, 0.0);
        assert!((x - 0.5).abs() < 1e-12 && (y - 0.5).abs() < 1e-12);
        assert!(project(60.0, 0.0).1 < 0.5);
        // made-up places
        let one = [Mark { lat: 10.0, lon: 20.0, range: 0.0, kind: Kind::Phone }];
        assert_eq!(fit(&one, 700.0, 340.0).unwrap().1, ZONE);
        let two = [Mark { lat: 10.0, lon: 20.0, range: 500.0, kind: Kind::Serving }, Mark { lat: 10.01, lon: 20.01, range: 0.0, kind: Kind::Phone }];
        let (c, z) = fit(&two, 700.0, 340.0).unwrap();
        let world = TILE * (1i64 << z) as f64;
        let (a, b) = (project(10.0, 20.0), project(10.01, 20.01));
        assert!(((a.1 - b.1).abs() * world) <= 340.0 - 120.0 + 1e-9);
        assert!(((a.1 - b.1).abs() * world * 2.0) > 340.0 - 120.0, "the next zoom would not fit");
        assert!((c.0 - (a.0 + b.0) / 2.0).abs() < 1e-12);
        assert!(fit(&[], 700.0, 340.0).is_none());
        assert!((dist((10.0, 20.0), (10.01, 20.0)) - 1112.0).abs() < 2.0);
    }

    #[test]
    fn marks_from_report() {
        let r: Value = serde_json::from_str(
            r#"{"cells":[{"serving":true,"site":{"lat":1.5,"lon":2.5,"range":800,"how":"cell"}},{"serving":false},{"serving":false,"site":{"lat":1.6,"lon":2.4,"range":0,"how":"pci"}}],
                "phone":{"lat":1.55,"lon":2.45,"age":30}}"#,
        )
        .unwrap();
        let m = marks(&r);
        assert_eq!(m.len(), 3);
        assert_eq!((m[0].kind, m[0].range), (Kind::Serving, 800.0));
        assert_eq!(m[1].kind, Kind::Neighbour);
        assert_eq!(m[2].kind, Kind::Phone);
    }
}
