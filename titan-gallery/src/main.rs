//! titan-gallery: the photo gallery for the Titan Pocket, on titan-ui (the Rust port of the
//! Python titan-gallery in the overlay).
//!
//! - Grid: every JPEG/PNG under ~/Pictures (the Camera app saves into ~/Pictures/Camera) and
//!   ~/Documents/Received (AirDrop), newest first, four square thumbnails per row.
//! - Selecting: hold a photo (or tap Select): it's picked and taps pick or unpick more; the
//!   header counts them and offers Select all and Delete (to the trash, after asking). Back or
//!   Escape ends it. Thumbnails are made on a worker thread and cached in ~/.cache/titan-gallery
//!   (keyed by path, size and mtime, as the Python app's); new and removed files show up by
//!   themselves (a file monitor on each folder).
//! - Viewer: tap a thumbnail. It goes full screen (titan-comp hides the top bar; a swipe down
//!   from the top brings the bar back a moment), and a single tap on the photo hides or shows
//!   its caption, QR chips and toolbar. The photo fits the window; swipe or Left/Right for the
//!   previous/next one, pinch or double-tap to zoom, drag to pan when zoomed. The toolbar has
//!   back, previous, next, info and delete; delete asks first and moves the photo to the trash,
//!   it isn't erased: on the SD card (where ~/Pictures is, see titan-usb-storage) the card's own
//!   .Trash-0, reached through /media/sdcard since GIO won't trash on the ~/Pictures bind mount;
//!   elsewhere ~/.local/share/Trash.
//! - QR codes: a background thread scans every photo once (newest first; the one being viewed
//!   jumps the queue), QR only, with libzbar: at 2000 px on the long side, then at full size if
//!   that finds nothing (the Python app used zxing-cpp at full size first). Results are cached in
//!   ~/.cache/titan-gallery/qr.json by path and mtime. Grid tiles of photos with codes get a "QR"
//!   badge; the viewer shows each code as a chip (what it holds; Copy, Open for web links, and
//!   NFC, which shares the code as a tag another phone reads through the NFC app's Share mode,
//!   `titan-nfc-gui --share-qr`: nothing opens or goes out without a tap).
//! - Share: the viewer's share button, or Share while picking, opens the share sheet
//!   (titan-share; AirDrop) with the photo(s).
//! - titan-gallery PATH opens the viewer on that photo.
//!
//! Keys: Left/Right previous/next, Escape/Backspace back to the grid, Delete delete, I info,
//! +/- zoom. On the grid: Escape ends selecting (or closes), Delete deletes the picked photos.

mod zbar;

use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, gdk_pixbuf, gio, glib, graphene, pango};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use titan_ui::{
    app, assets,
    frame::{self, AppWindow},
    glass::GlassButton,
    nav::NavSlider,
    theme, water,
    water::round_half_even,
};

const EXTENSIONS: [&str; 3] = [".jpg", ".jpeg", ".png"];
const COLUMNS: u32 = 4; // the design's grid: 4 across, 3 px apart
const THUMB: i32 = 177; // px, square (4 across 720 px)
const ZOOM_MAX: f64 = 4.0;
const ZOOM_STEPS: [f64; 3] = [1.0, 2.0, 4.0];
const SWIPE_MIN: f64 = 300.0; // px/s for a page swipe
const QR_FIRST_SIZE: usize = 2000; // px, long side of the first QR pass
const BROWSER: &str = "/usr/local/bin/titan-chromium";
/// the NFC app (titan-nfc-gui): $TITAN_NFC_GUI, else a deployed one before the image's
const NFC_APPS: [&str; 2] = ["/var/local/titan-apps/titan-nfc-gui", "/usr/local/bin/titan-nfc-gui"];
const TOOL_H: i32 = 68; // px, the viewer's toolbar buttons (round)
const TAP_MS: u64 = 260; // a single tap waits this long for a second (the double tap's zoom)
const TOOL_ICON: i32 = 28; // px, their icons (GlassButton draws 22)
const HEAD_H: i32 = 52; // px, the header's buttons (the design's 46)

const CSS: &str = "
/* selecting: a ring on every photo, white with a check when picked */
.pick { min-width: 34px; min-height: 34px; border-radius: 19px;
        border: 2px solid rgba(255,255,255,0.92); background-color: rgba(0,0,0,0.28);
        color: #141821; font-size: 20px; font-weight: bold; text-shadow: none;
        box-shadow: 0 2px 6px rgba(0,0,0,0.45); }
.pick.on { background-color: #FFFFFF; }
.grid { background: #0B0D12; }
.thumb { background: #1B1E26; }
.empty { color: rgba(255, 255, 255, 0.78); font-size: 20px; }
.viewer { background: black; }
.bar { background: #0B0D12; padding: 10px 14px; }
.caption { color: #d0d0d0; background: rgba(0,0,0,0.55); border-radius: 8px;
           padding: 4px 10px; font-size: 16px; }
.info { color: white; background: rgba(0,0,0,0.75); border-radius: 10px;
        padding: 10px 14px; font-size: 17px; }
.qrbadge { color: #141821; background: #FFD24A; border-radius: 6px; padding: 1px 6px;
           font-size: 12px; font-weight: bold; text-shadow: none; }
.qr { background: rgba(16,16,18,0.82); border-radius: 14px; padding: 6px 8px 6px 10px;
      border: 2px solid rgba(255,255,255,0.15); }
.qrkind { color: #141821; background: #FFD24A; border-radius: 6px; padding: 0 6px;
          font-size: 13px; font-weight: bold; text-shadow: none; }
.qrtext { color: white; font-size: 16px; }
";

const QR_ICON: &str = "M4 4h6v6H4zM14 4h6v6h-6zM4 14h6v6H4zM14 14h2.5v2.5H14zM18 18h2v2h-2zM14 19h1M19 14h1";
const PREV: &str = "M6.5 6v12M18 6.5l-8 5.5 8 5.5z";
const NEXT: &str = "M17.5 6v12M6 6.5l8 5.5-8 5.5z";

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/root".into()))
}

fn pictures() -> PathBuf {
    home().join("Pictures")
}

/// the folders shown: ~/Pictures, and AirDrop's ~/Documents/Received
fn roots() -> [PathBuf; 2] {
    [pictures(), home().join("Documents/Received")]
}

fn cache_dir() -> PathBuf {
    std::env::var("XDG_CACHE_HOME").map(PathBuf::from).unwrap_or_else(|_| home().join(".cache")).join("titan-gallery")
}

fn qr_cache() -> PathBuf {
    cache_dir().join("qr.json")
}

fn basename(p: &str) -> String {
    Path::new(p).file_name().unwrap_or_default().to_string_lossy().into_owned()
}

/// The same file through another mount of its filesystem, or None. ~/Pictures is a bind mount
/// of the SD card's Pictures folder (titan-usb-storage), and GIO refuses to trash there; through
/// the card's own mount point (/media/sdcard) it uses the card's trash, .Trash-0. From
/// /proc/self/mountinfo: the mount holding path, then another mount of the same device whose
/// root contains that mount's root.
fn same_file_elsewhere(path: &str) -> Option<String> {
    let text = std::fs::read_to_string("/proc/self/mountinfo").ok()?;
    let mounts: Vec<Vec<&str>> = text.lines().map(|l| l.split_whitespace().collect()).filter(|m: &Vec<&str>| m.len() > 4).collect();
    let real = std::fs::canonicalize(path).ok()?.to_string_lossy().into_owned();
    let mut best: Option<&Vec<&str>> = None;
    for m in &mounts {
        let mp = m[4];
        if real == mp || real.starts_with(&format!("{}/", mp.trim_end_matches('/'))) {
            if best.is_none_or(|b| mp.len() > b[4].len()) {
                best = Some(m);
            }
        }
    }
    let best = best?;
    let (dev, root, mp) = (best[2], best[3], best[4]);
    let rel = Path::new(&real).strip_prefix(mp).ok()?;
    let inner = Path::new(root).join(rel).to_string_lossy().replace("//", "/");
    for m in &mounts {
        if std::ptr::eq(m, best) || m[2] != dev {
            continue;
        }
        let r = format!("{}/", m[3].trim_end_matches('/'));
        if inner == m[3] || inner.starts_with(&r) || m[3] == "/" {
            let rel = Path::new(&inner).strip_prefix(m[3]).ok()?;
            let other = Path::new(m[4]).join(rel);
            if other.exists() {
                return Some(other.to_string_lossy().into_owned());
            }
        }
    }
    None
}

/// open the share sheet (titan-share) with these photos
fn share(paths: &[String]) {
    if paths.is_empty() {
        return;
    }
    use std::os::unix::process::CommandExt;
    let _ = std::process::Command::new("/usr/local/bin/titan-share").args(paths).process_group(0).spawn();
}

/// move a photo to the trash; through the card's own mount when GIO refuses the bind mount
fn trash(path: &str) -> Result<(), glib::Error> {
    match gio::File::for_path(path).trash(None::<&gio::Cancellable>) {
        Ok(()) => Ok(()),
        Err(e) => match same_file_elsewhere(path) {
            Some(other) => gio::File::for_path(other).trash(None::<&gio::Cancellable>),
            None => Err(e),
        },
    }
}

/// (path, mtime) of every photo under the folders, newest first
fn find_photos() -> Vec<(String, f64)> {
    fn walk(dir: &Path, out: &mut Vec<(String, f64)>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let p = e.path();
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                walk(&p, out);
            } else if EXTENSIONS.iter().any(|x| name.to_lowercase().ends_with(x)) {
                if let Ok(md) = std::fs::metadata(&p) {
                    let mt = md.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0.0, |d| d.as_secs_f64());
                    out.push((p.to_string_lossy().into_owned(), mt));
                }
            }
        }
    }
    let mut found = Vec::new();
    for r in roots() {
        walk(&r, &mut found);
    }
    found.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    found
}

fn thumb_path(path: &str, mtime: f64) -> PathBuf {
    use sha1::Digest;
    let key = format!("{path}\0{}\0{THUMB}", mtime as i64);
    let h = sha1::Sha1::digest(key.as_bytes());
    cache_dir().join(format!("{}.png", h.iter().map(|b| format!("{b:02x}")).collect::<String>()))
}

/// a THUMB x THUMB centre crop, from the cache or made now
fn make_thumb(path: &str, mtime: f64) -> Option<gdk_pixbuf::Pixbuf> {
    let cached = thumb_path(path, mtime);
    if cached.exists() {
        if let Ok(p) = gdk_pixbuf::Pixbuf::from_file(&cached) {
            return Some(p);
        }
    }
    let (_, w, h) = gdk_pixbuf::Pixbuf::file_info(path)?;
    if w == 0 || h == 0 {
        return None;
    }
    let scale = THUMB as f64 / w.min(h) as f64;
    let (sw, sh) = (
        THUMB.max(round_half_even(w as f64 * scale) as i32),
        THUMB.max(round_half_even(h as f64 * scale) as i32),
    );
    let pix = gdk_pixbuf::Pixbuf::from_file_at_scale(path, sw, sh, true).ok()?;
    let pix = pix.apply_embedded_orientation().unwrap_or(pix);
    let (x, y) = ((pix.width() - THUMB) / 2, (pix.height() - THUMB) / 2);
    let pix = pix.new_subpixbuf(x.max(0), y.max(0), THUMB.min(pix.width()), THUMB.min(pix.height())).copy()?;
    if std::fs::create_dir_all(cache_dir()).is_ok() {
        let tmp = cached.with_extension("png.tmp");
        if pix.savev(&tmp, "png", &[]).is_ok() {
            let _ = std::fs::rename(&tmp, &cached);
        }
    }
    Some(pix)
}

/// a pixbuf as 8-bit luma, every step-th pixel and line: (bytes, w, h)
fn pixbuf_gray(pix: &gdk_pixbuf::Pixbuf, step: usize) -> (Vec<u8>, usize, usize) {
    let (n, rs) = (pix.n_channels() as usize, pix.rowstride() as usize);
    let (w, h) = (pix.width() as usize, pix.height() as usize);
    let bytes = pix.read_pixel_bytes();
    let (gw, gh) = (w.div_ceil(step), h.div_ceil(step));
    let mut g = Vec::with_capacity(gw * gh);
    for y in (0..h).step_by(step) {
        let row = &bytes[y * rs..];
        for x in (0..w).step_by(step) {
            let p = &row[x * n..];
            g.push(((p[0] as u16 * 77 + p[1] as u16 * 150 + p[2] as u16 * 29) >> 8) as u8);
        }
    }
    (g, gw, gh)
}

/// the QR codes in a photo: zbar at QR_FIRST_SIZE on the long side, then at full size
fn scan_photo(scanner: &mut zbar::Scanner, path: &str) -> Vec<String> {
    let Ok(pix) = gdk_pixbuf::Pixbuf::from_file(path) else { return Vec::new() };
    let long = pix.width().max(pix.height()) as usize;
    let step = long.div_ceil(QR_FIRST_SIZE).max(1);
    let (g, w, h) = pixbuf_gray(&pix, step);
    let mut codes = scanner.scan_gray(&g, w, h);
    if codes.is_empty() && step > 1 {
        let (g, w, h) = pixbuf_gray(&pix, 1);
        codes = scanner.scan_gray(&g, w, h);
    }
    let mut seen = HashSet::new();
    codes.retain(|c| seen.insert(c.clone()));
    codes
}

/// (kind, what to show, URL to open)
fn qr_describe(text: &str) -> (&'static str, String, Option<String>) {
    let t = text.trim();
    let lower = t.to_lowercase();
    if (lower.starts_with("http://") || lower.starts_with("https://")) && !t.chars().any(char::is_whitespace) {
        let rest = &t[t.find("://").unwrap() + 3..];
        if !rest.is_empty() {
            let rest = rest.split('#').next().unwrap();
            let (rest, query) = match rest.split_once('?') {
                Some((a, q)) => (a, q),
                None => (rest, ""),
            };
            let (netloc, path) = match rest.find('/') {
                Some(i) => (&rest[..i], &rest[i..]),
                None => (rest, ""),
            };
            let q = if query.is_empty() { String::new() } else { format!("?{query}") };
            return ("LINK", format!("{netloc}{}{q}", path.trim_end_matches('/')), Some(t.to_string()));
        }
    }
    if t.len() >= 5 && t.is_char_boundary(5) && t[..5].eq_ignore_ascii_case("WIFI:") {
        // the S: field, at the start or after a ';' (fields may escape ';' with '\')
        let body = &t[5..];
        let mut fields = Vec::new();
        let mut cur = String::new();
        let mut esc = false;
        for c in body.chars() {
            if esc {
                cur.push('\\');
                cur.push(c);
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == ';' {
                fields.push(std::mem::take(&mut cur));
            } else {
                cur.push(c);
            }
        }
        fields.push(cur);
        let ssid = fields.iter().find(|f| f.len() >= 2 && f[..2].eq_ignore_ascii_case("S:")).map(|f| {
            let mut out = String::new();
            let mut it = f[2..].chars();
            while let Some(c) = it.next() {
                if c == '\\' {
                    if let Some(n) = it.next() {
                        out.push(n);
                    }
                } else {
                    out.push(c);
                }
            }
            out
        });
        return ("WI-FI", format!("Network \u{201c}{}\u{201d}", ssid.as_deref().unwrap_or("?")), None);
    }
    for (prefix, kind) in [("mailto:", "EMAIL"), ("tel:", "PHONE"), ("geo:", "PLACE"), ("BEGIN:VCARD", "CONTACT"), ("BEGIN:VEVENT", "EVENT")] {
        if t.len() >= prefix.len() && t.is_char_boundary(prefix.len()) && t[..prefix.len()].eq_ignore_ascii_case(prefix) {
            return (kind, t[prefix.len()..].trim().to_string(), None);
        }
    }
    ("TEXT", t.split_whitespace().collect::<Vec<_>>().join(" "), None)
}

// ---- the viewer's photo ----

mod view_imp {
    use super::*;

    #[derive(Default)]
    pub struct PhotoView {
        /// decoded at the view's size: (texture, w, h)
        pub fit: RefCell<Option<(gdk::Texture, f64, f64)>>,
        /// at full size, once zoomed
        pub full: RefCell<Option<gdk::Texture>>,
        pub zoom: Cell<f64>,
        /// the image's centre from the view's, px
        pub pan: Cell<(f64, f64)>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PhotoView {
        const NAME: &'static str = "TitanGalleryPhotoView";
        type Type = super::PhotoView;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for PhotoView {
        fn constructed(&self) {
            self.parent_constructed();
            self.zoom.set(1.0);
            let w = self.obj();
            w.set_overflow(gtk::Overflow::Hidden);
            w.add_css_class("viewer");
        }
    }

    impl WidgetImpl for PhotoView {
        fn snapshot(&self, s: &gtk::Snapshot) {
            let obj = self.obj();
            let Some((x, y, w, h, _)) = obj.placed(None, None) else { return };
            let fit = self.fit.borrow();
            let full = self.full.borrow();
            let tex = match (&*full, self.zoom.get() > 1.0) {
                (Some(f), true) => f.clone(),
                _ => fit.as_ref().unwrap().0.clone(),
            };
            s.append_texture(&tex, &graphene::Rect::new(x as f32, y as f32, w as f32, h as f32));
        }
    }
}

glib::wrapper! {
    /// the viewer's photo, drawn by the GPU: fitted, or zoomed (1..4 x the fit) around a point
    /// and panned; the full-size photo is loaded when it's first zoomed
    pub struct PhotoView(ObjectSubclass<view_imp::PhotoView>) @extends gtk::Widget;
}

impl PhotoView {
    fn new() -> Self {
        glib::Object::new()
    }

    fn set_photo(&self, fit: Option<(gdk::Texture, f64, f64)>) {
        let imp = self.imp();
        imp.fit.replace(fit);
        imp.full.replace(None);
        imp.zoom.set(1.0);
        imp.pan.set((0.0, 0.0));
        self.queue_draw();
    }

    fn zoom(&self) -> f64 {
        self.imp().zoom.get()
    }

    /// where the image is drawn: x, y, w, h, and the pan kept within bounds
    #[allow(clippy::type_complexity)]
    fn placed(&self, zoom: Option<f64>, pan: Option<(f64, f64)>) -> Option<(f64, f64, f64, f64, (f64, f64))> {
        let imp = self.imp();
        let fit = imp.fit.borrow();
        let (_, fw, fh) = fit.as_ref()?;
        let zoom = zoom.unwrap_or(imp.zoom.get());
        let (px, py) = pan.unwrap_or(imp.pan.get());
        let (ww, hh) = (self.width() as f64, self.height() as f64);
        let k = (ww / fw).min(hh / fh) * zoom;
        let (w, h) = (fw * k, fh * k);
        // never pan the image off: its edges stay outside the view (or centred)
        let px = if w <= ww { 0.0 } else { px.clamp(-(w - ww) / 2.0, (w - ww) / 2.0) };
        let py = if h <= hh { 0.0 } else { py.clamp(-(h - hh) / 2.0, (h - hh) / 2.0) };
        Some(((ww - w) / 2.0 + px, (hh - h) / 2.0 + py, w, h, (px, py)))
    }

    /// zoom relative to the fit, keeping (cx, cy) in place
    fn set_zoom(&self, zoom: f64, cx: Option<f64>, cy: Option<f64>) {
        let Some((x, y, w, h, _)) = self.placed(None, None) else { return };
        let imp = self.imp();
        let zoom = zoom.clamp(1.0, ZOOM_MAX);
        let (ww, hh) = (self.width() as f64, self.height() as f64);
        let (cx, cy) = (cx.unwrap_or(ww / 2.0), cy.unwrap_or(hh / 2.0));
        let (u, v) = ((cx - x) / w, (cy - y) / h); // the point under the finger, in the image
        let k = zoom / imp.zoom.get();
        let (nw, nh) = (w * k, h * k);
        let pan = (cx - u * nw - (ww - nw) / 2.0, cy - v * nh - (hh - nh) / 2.0);
        imp.zoom.set(zoom);
        if let Some(p) = self.placed(None, Some(pan)) {
            imp.pan.set(p.4);
        }
        self.queue_draw();
    }

    fn pan(&self) -> (f64, f64) {
        self.imp().pan.get()
    }

    fn move_by(&self, start: (f64, f64), dx: f64, dy: f64) {
        if let Some(p) = self.placed(None, Some((start.0 + dx, start.1 + dy))) {
            self.imp().pan.set(p.4);
        }
        self.queue_draw();
    }
}

// ---- the gallery ----

/// the QR cache: path -> (mtime, codes)
type QrMap = HashMap<String, (i64, Vec<String>)>;

struct Tile {
    overlay: gtk::Overlay,
    mtime: f64,
    img: gtk::Picture,
    has_thumb: Cell<bool>,
    badge: gtk::Label,
    pick: gtk::Label,
}

thread_local! {
    /// the window, for the worker threads' results (delivered on the main loop)
    static GALLERY: RefCell<std::rc::Weak<Gallery>> = RefCell::new(std::rc::Weak::new());
}

fn with_gallery(f: impl FnOnce(&Rc<Gallery>)) {
    if let Some(g) = GALLERY.with(|g| g.borrow().upgrade()) {
        f(&g);
    }
}

struct Gallery {
    win: AppWindow,
    select_btn: GlassButton,
    all_btn: GlassButton,
    del_btn: GlassButton,
    share_btn: GlassButton,
    stack: gtk::Stack,
    flow: gtk::FlowBox,
    empty: gtk::Label,
    view: PhotoView,
    caption: gtk::Label,
    info: gtk::Label,
    qr_box: gtk::Box,
    /// the viewer's toolbar, and whether it, the caption and the chips show (set_chrome)
    bar: gtk::Box,
    chrome: Cell<bool>,
    tap_timer: RefCell<Option<glib::SourceId>>,
    photos: RefCell<Vec<(String, f64)>>,
    selecting: Cell<bool>,
    selected: RefCell<HashSet<String>>,
    tiles: RefCell<HashMap<String, Tile>>,
    by_widget: RefCell<HashMap<gtk::Widget, String>>,
    index: Cell<usize>,
    monitors: RefCell<Vec<gio::FileMonitor>>,
    generation: Arc<AtomicU64>,
    refresh_pending: RefCell<Option<glib::SourceId>>,
    qr: Arc<Mutex<QrMap>>,
    qr_queue: Option<Arc<(Mutex<VecDeque<(String, f64)>>, Condvar)>>,
    filter: Cell<usize>,
    held: Cell<bool>,
    pinch_start: Cell<f64>,
    drag_from: Cell<(f64, f64)>,
    weak: RefCell<std::rc::Weak<Gallery>>,
}

const FILTERS: [&str; 3] = ["all", "camera", "qr"];

impl Gallery {
    fn new(app: &gtk::Application, start: Option<String>) -> Rc<Self> {
        let select_btn = GlassButton::new(Some("Select")).with_height(HEAD_H).with_text_size(18);
        let all_btn = GlassButton::new(Some("All")).with_height(HEAD_H).with_text_size(18);
        let del_btn = GlassButton::new(None).with_icon(assets::icon("trash")).with_height(HEAD_H).with_kind("destructive").with_icon_px(24);
        del_btn.set_tooltip_text(Some("Delete the picked photos"));
        let share_btn = GlassButton::new(None).with_icon(assets::icon("share")).with_height(HEAD_H).with_icon_px(24);
        share_btn.set_tooltip_text(Some("Share the picked photos"));
        let win = AppWindow::new(app, "Photos", Some(" "), None);
        for b in [&select_btn, &all_btn, &share_btn, &del_btn] {
            win.header().add_action(b);
        }
        theme::add_css(&WidgetExt::display(&win), CSS);
        // the header's back droplet at the buttons' size (the shared header makes a 46 px one)
        win.header().set_back_size(HEAD_H as f64);

        let stack = gtk::Stack::new();
        stack.set_transition_type(gtk::StackTransitionType::Crossfade);
        stack.set_transition_duration(120);
        // the design's photo frame: the grid edge to edge, the glass header and the filter
        // floating over it
        win.float_over(&stack);
        let flow = gtk::FlowBox::new();
        flow.set_valign(gtk::Align::Start);
        flow.set_max_children_per_line(COLUMNS);
        flow.set_min_children_per_line(COLUMNS);
        flow.set_homogeneous(true);
        flow.set_selection_mode(gtk::SelectionMode::None);
        flow.set_activate_on_single_click(true);
        flow.set_row_spacing(3);
        flow.set_column_spacing(3);
        // room to scroll the first and last rows out from under the floating header and filter
        flow.set_margin_top(84);
        flow.set_margin_bottom(84);
        let empty = theme::label("No photos yet.\nThe Camera app saves into ~/Pictures/Camera.", &["empty"], 0.5);
        empty.set_justify(gtk::Justification::Center);
        empty.set_vexpand(true);
        let grid = gtk::Box::new(gtk::Orientation::Vertical, 0);
        grid.add_css_class("grid");
        grid.append(&flow);
        grid.append(&empty);
        let fr = gtk::Overlay::new();
        fr.set_child(Some(&frame::scroll(&grid, water::ACCENT)));
        let nav = NavSlider::new(&[("All", assets::icon("photo")), ("Camera", assets::icon("camera")), ("With QR", QR_ICON)], 0);
        nav.set_size_request(470, -1);
        nav.set_halign(gtk::Align::Center);
        nav.set_valign(gtk::Align::End);
        nav.set_margin_bottom(16);
        fr.add_overlay(&nav);
        stack.add_named(&fr, Some("grid"));

        // viewer page: the photo, its caption, info and QR chips, a toolbar
        let page = gtk::Box::new(gtk::Orientation::Vertical, 0);
        page.add_css_class("viewer");
        stack.add_named(&page, Some("viewer"));
        let overlay = gtk::Overlay::new();
        overlay.set_vexpand(true);
        page.append(&overlay);
        let view = PhotoView::new();
        overlay.set_child(Some(&view));
        let caption = theme::label("", &["caption"], 0.5);
        caption.set_halign(gtk::Align::Center);
        caption.set_valign(gtk::Align::Start);
        caption.set_margin_top(8);
        caption.set_ellipsize(pango::EllipsizeMode::Middle);
        overlay.add_overlay(&caption);
        let info = theme::label("", &["info"], 0.0);
        info.set_halign(gtk::Align::Center);
        info.set_valign(gtk::Align::Center);
        info.set_visible(false);
        overlay.add_overlay(&info);
        let qr_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
        qr_box.set_valign(gtk::Align::End);
        qr_box.set_halign(gtk::Align::Fill);
        qr_box.set_margin_start(10);
        qr_box.set_margin_end(10);
        qr_box.set_margin_bottom(10);
        overlay.add_overlay(&qr_box);
        let bar = gtk::Box::new(gtk::Orientation::Horizontal, 16);
        bar.add_css_class("bar");
        page.append(&bar);
        // the caption below the bar, or at the top in full screen
        let c = caption.downgrade();
        frame::on_inset(&win, move |inset| {
            if let Some(c) = c.upgrade() {
                c.set_margin_top(8 + inset);
            }
        });

        let qr: QrMap = std::fs::read(qr_cache())
            .ok()
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
            .and_then(|v| v.as_object().cloned())
            .map(|o| {
                o.into_iter()
                    .filter_map(|(k, v)| {
                        let a = v.as_array()?;
                        let codes = a.get(1)?.as_array()?.iter().filter_map(|c| c.as_str().map(str::to_string)).collect();
                        Some((k, (a.first()?.as_i64()?, codes)))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let qr = Arc::new(Mutex::new(qr));
        let qr_queue = zbar::available().then(|| Arc::new((Mutex::new(VecDeque::new()), Condvar::new())));

        let g = Rc::new(Gallery {
            win,
            select_btn,
            all_btn,
            del_btn,
            share_btn,
            stack,
            flow,
            empty,
            view,
            caption,
            info,
            qr_box,
            bar: bar.clone(),
            chrome: Cell::new(true),
            tap_timer: RefCell::new(None),
            photos: RefCell::new(Vec::new()),
            selecting: Cell::new(false),
            selected: RefCell::new(HashSet::new()),
            tiles: RefCell::new(HashMap::new()),
            by_widget: RefCell::new(HashMap::new()),
            index: Cell::new(0),
            monitors: RefCell::new(Vec::new()),
            generation: Arc::new(AtomicU64::new(0)),
            refresh_pending: RefCell::new(None),
            qr: qr.clone(),
            qr_queue: qr_queue.clone(),
            filter: Cell::new(0),
            held: Cell::new(false),
            pinch_start: Cell::new(1.0),
            drag_from: Cell::new((0.0, 0.0)),
            weak: RefCell::new(std::rc::Weak::new()),
        });
        g.weak.replace(Rc::downgrade(&g));
        GALLERY.with(|x| x.replace(Rc::downgrade(&g)));
        if let Some(q) = qr_queue {
            std::thread::spawn(move || qr_worker(q, qr));
        }
        g.connect(&nav, &bar);
        g.rescan();
        g.show_count();
        if let Some(s) = start {
            let abs = std::path::absolute(&s).map(|p| p.to_string_lossy().into_owned()).unwrap_or(s);
            if let Some(i) = g.photos.borrow().iter().position(|(p, _)| *p == abs) {
                let w = g.me();
                glib::idle_add_local_once(move || {
                    if let Some(g) = w.upgrade() {
                        g.open_viewer(i);
                    }
                });
            }
        }
        g
    }

    fn me(&self) -> std::rc::Weak<Gallery> {
        self.weak.borrow().clone()
    }

    /// signals, gestures, the toolbar
    fn connect(&self, nav: &NavSlider, bar: &gtk::Box) {
        macro_rules! on {
            ($obj:expr, $sig:ident, |$g:ident $(, $a:tt)*| $body:expr) => {{
                let w = self.me();
                $obj.$sig(move |$($a),*| {
                    if let Some($g) = w.upgrade() {
                        $body;
                    }
                });
            }};
        }
        on!(self.select_btn, connect_clicked, |g, _| g.start_selecting());
        on!(self.all_btn, connect_clicked, |g, _| g.select_all());
        on!(self.del_btn, connect_clicked, |g, _| g.delete_selected());
        on!(self.share_btn, connect_clicked, |g, _| {
            let mut v: Vec<String> = g.selected.borrow().iter().cloned().collect();
            v.sort();
            share(&v)
        });
        let w = self.me();
        self.win.header().set_on_back(move || {
            if let Some(g) = w.upgrade() {
                g.go_back();
            }
        });
        let keys = gtk::EventControllerKey::new();
        let w = self.me();
        keys.connect_key_pressed(move |_, k, _, _| match w.upgrade() {
            Some(g) => g.on_key(k),
            None => glib::Propagation::Proceed,
        });
        self.win.add_controller(keys);
        let w = self.me();
        self.flow.set_filter_func(move |child| match (w.upgrade(), child.child()) {
            (Some(g), Some(c)) => g.by_widget.borrow().get(&c).is_none_or(|p| {
                let mt = g.tiles.borrow().get(p).map_or(0.0, |t| t.mtime);
                g.shown(p, mt)
            }),
            _ => true,
        });
        on!(self.flow, connect_child_activated, |g, _, child| g.on_tile(child));
        // hold a photo to start picking photos
        let hold = gtk::GestureLongPress::new();
        let w = self.me();
        hold.connect_pressed(move |gest, x, y| {
            if let Some(g) = w.upgrade() {
                g.on_hold(gest, x, y);
            }
        });
        self.flow.add_controller(hold);
        on!(nav, connect_changed, |g, _, i| g.on_filter(i));

        let tools: [(&str, fn(&Gallery)); 4] = [
            (assets::icon("back"), |g| g.close_viewer()),
            (PREV, |g| g.step(-1)),
            (NEXT, |g| g.step(1)),
            (assets::icon("info"), |g| g.toggle_info(false)),
        ];
        for (icon, f) in tools {
            let b = GlassButton::new(None).with_icon(icon).with_height(TOOL_H).with_icon_px(TOOL_ICON);
            on!(b, connect_clicked, |g, _| f(&g));
            bar.append(&b);
        }
        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        bar.append(&spacer);
        let b = GlassButton::new(None).with_icon(assets::icon("share")).with_height(TOOL_H).with_icon_px(TOOL_ICON);
        b.set_tooltip_text(Some("Share"));
        on!(b, connect_clicked, |g, _| share(&g.current().into_iter().collect::<Vec<_>>()));
        bar.append(&b);
        let b = GlassButton::new(None).with_icon(assets::icon("trash")).with_height(TOOL_H).with_kind("destructive").with_icon_px(TOOL_ICON);
        on!(b, connect_clicked, |g, _| g.delete_current());
        bar.append(&b);

        // gestures: swipe pages, pinch zooms, double-tap steps the zoom, drag pans
        let swipe = gtk::GestureSwipe::new();
        on!(swipe, connect_swipe, |g, _, vx, vy| g.on_swipe(vx, vy));
        self.view.add_controller(swipe);
        let pinch = gtk::GestureZoom::new();
        on!(pinch, connect_begin, |g, _, _| g.pinch_start.set(g.view.zoom()));
        let w = self.me();
        pinch.connect_scale_changed(move |gest, scale| {
            if let Some(g) = w.upgrade() {
                let c = gest.bounding_box_center();
                g.set_zoom(g.pinch_start.get() * scale, c.map(|c| c.0), c.map(|c| c.1));
            }
        });
        pinch.set_propagation_phase(gtk::PropagationPhase::Capture);
        self.view.add_controller(pinch);
        let taps = gtk::GestureClick::new();
        on!(taps, connect_pressed, |g, _, n, x, y| {
            if n == 2 {
                // a double tap: not the single tap's toggle
                if let Some(id) = g.tap_timer.take() {
                    id.remove();
                }
                let z = g.view.zoom();
                let next = ZOOM_STEPS.iter().copied().find(|s| *s > z + 0.01).unwrap_or(1.0);
                g.set_zoom(next, Some(x), Some(y));
            }
        });
        // a single tap (no second one within TAP_MS, no drag: GestureClick stops on a move)
        // hides or shows the caption, chips and toolbar
        on!(taps, connect_released, |g, _, n, _, _| {
            if n == 1 {
                if let Some(id) = g.tap_timer.take() {
                    id.remove();
                }
                let w = g.me();
                let id = glib::timeout_add_local_once(Duration::from_millis(TAP_MS), move || {
                    if let Some(g) = w.upgrade() {
                        g.tap_timer.replace(None);
                        g.set_chrome(!g.chrome.get());
                    }
                });
                g.tap_timer.replace(Some(id));
            }
        });
        self.view.add_controller(taps);
        let drag = gtk::GestureDrag::new();
        on!(drag, connect_drag_begin, |g, _, _, _| g.drag_from.set(g.view.pan()));
        on!(drag, connect_drag_update, |g, _, dx, dy| {
            if g.view.zoom() > 1.0 {
                g.view.move_by(g.drag_from.get(), dx, dy);
            }
        });
        self.view.add_controller(drag);
    }

    // ---- the photo list ----

    /// a grid tile: the thumbnail (filled in later), the QR badge, the pick mark
    fn make_tile(&self, mtime: f64) -> Tile {
        let overlay = gtk::Overlay::new();
        let img = gtk::Picture::new();
        img.set_content_fit(gtk::ContentFit::Cover);
        img.set_can_shrink(true);
        img.set_size_request(THUMB, THUMB);
        img.add_css_class("thumb");
        overlay.set_child(Some(&img));
        let badge = theme::label("QR", &["qrbadge"], 0.0);
        badge.set_halign(gtk::Align::End);
        badge.set_valign(gtk::Align::Start);
        badge.set_margin_top(6);
        badge.set_margin_end(6);
        badge.set_visible(false);
        overlay.add_overlay(&badge);
        let pick = theme::label("", &["pick"], 0.5);
        pick.set_halign(gtk::Align::Start);
        pick.set_valign(gtk::Align::Start);
        pick.set_margin_top(8);
        pick.set_margin_start(8);
        pick.set_visible(false);
        overlay.add_overlay(&pick);
        Tile { overlay, mtime, img, has_thumb: Cell::new(false), badge, pick }
    }

    /// bring the grid up to date, in place: tiles of photos that went are taken out, new ones go
    /// in at their place, the rest stay as they are (no reflow, the scroll position kept)
    fn rescan(&self) {
        self.refresh_pending.replace(None);
        let photos = find_photos();
        if photos == *self.photos.borrow() {
            return;
        }
        self.photos.replace(photos.clone());
        let serial = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let now: HashMap<&str, f64> = photos.iter().map(|(p, m)| (p.as_str(), *m)).collect();
        {
            let mut tiles = self.tiles.borrow_mut();
            let gone: Vec<String> = tiles.iter().filter(|(p, t)| now.get(p.as_str()) != Some(&t.mtime)).map(|(p, _)| p.clone()).collect();
            for p in gone {
                if let Some(t) = tiles.remove(&p) {
                    if let Some(child) = t.overlay.parent() {
                        self.flow.remove(&child);
                    }
                    self.by_widget.borrow_mut().remove(t.overlay.upcast_ref::<gtk::Widget>());
                }
            }
        }
        let mut pending = Vec::new();
        for (i, (path, mtime)) in photos.iter().enumerate() {
            let has = self.tiles.borrow().contains_key(path);
            if !has {
                let t = self.make_tile(*mtime);
                self.flow.insert(&t.overlay, i as i32);
                self.by_widget.borrow_mut().insert(t.overlay.clone().upcast(), path.clone());
                self.tiles.borrow_mut().insert(path.clone(), t);
                pending.push((path.clone(), *mtime));
            } else if !self.tiles.borrow()[path].has_thumb.get() {
                // its thumbnail was still to come from a scan that this one replaces
                pending.push((path.clone(), *mtime));
            }
            let codes = self.qr_codes(path, *mtime);
            self.tiles.borrow()[path].badge.set_visible(codes.is_some_and(|c| !c.is_empty()));
        }
        let keep: HashSet<String> = self.tiles.borrow().keys().cloned().collect();
        self.selected.borrow_mut().retain(|p| keep.contains(p)); // deleted elsewhere: no longer picked
        self.show_picks();
        let unscanned: Vec<(String, f64)> = photos.iter().filter(|(p, m)| self.qr_codes(p, *m).is_none()).cloned().collect();
        self.qr_enqueue(unscanned, false);
        self.empty.set_visible(photos.is_empty());
        self.win.set_title(Some(&if photos.is_empty() { "Photos".to_string() } else { format!("Photos ({})", photos.len()) }));
        self.show_count();
        if !pending.is_empty() {
            let generation = self.generation.clone();
            std::thread::spawn(move || thumb_worker(pending, serial, generation));
        }
        self.watch();
        if self.stack.visible_child_name().as_deref() == Some("viewer") {
            if photos.is_empty() {
                self.close_viewer();
            } else {
                self.index.set(self.index.get().min(photos.len() - 1));
                self.show_photo();
            }
        }
    }

    // ---- QR codes ----

    /// the cached codes of a photo, or None if not scanned yet
    fn qr_codes(&self, path: &str, mtime: f64) -> Option<Vec<String>> {
        self.qr.lock().unwrap().get(path).filter(|e| e.0 == mtime as i64).map(|e| e.1.clone())
    }

    fn qr_enqueue(&self, items: Vec<(String, f64)>, first: bool) {
        let Some(q) = &self.qr_queue else { return };
        let mut queue = q.0.lock().unwrap();
        queue.retain(|it| !items.iter().any(|x| x.0 == it.0 && x.1 == it.1));
        if first {
            for it in items.into_iter().rev() {
                queue.push_front(it);
            }
        } else {
            queue.extend(items);
        }
        q.1.notify_one();
    }

    fn qr_done(&self, path: String, mtime: f64, codes: Vec<String>) {
        let live: HashSet<String> = self.photos.borrow().iter().map(|(p, _)| p.clone()).collect();
        let snapshot = {
            let mut qr = self.qr.lock().unwrap();
            qr.insert(path.clone(), (mtime as i64, codes.clone()));
            qr.retain(|p, _| live.contains(p));
            serde_json::Value::Object(qr.iter().map(|(p, (m, c))| (p.clone(), serde_json::json!([m, c]))).collect())
        };
        if std::fs::create_dir_all(cache_dir()).is_ok() {
            let tmp = qr_cache().with_extension("json.tmp");
            if std::fs::write(&tmp, snapshot.to_string()).is_ok() {
                let _ = std::fs::rename(&tmp, qr_cache());
            }
        }
        if let Some(t) = self.tiles.borrow().get(&path).filter(|t| t.mtime == mtime) {
            t.badge.set_visible(!codes.is_empty());
        }
        if FILTERS[self.filter.get()] == "qr" {
            self.flow.invalidate_filter();
            self.show_count();
        }
        if self.current().as_deref() == Some(path.as_str()) && self.stack.visible_child_name().as_deref() == Some("viewer") {
            self.show_qr();
        }
    }

    /// the viewed photo's codes as chips (scanning it first if needed)
    fn show_qr(&self) {
        while let Some(c) = self.qr_box.first_child() {
            self.qr_box.remove(&c);
        }
        let Some((path, mtime)) = self.photos.borrow().get(self.index.get()).cloned() else { return };
        match self.qr_codes(&path, mtime) {
            None => self.qr_enqueue(vec![(path, mtime)], true),
            Some(codes) => {
                for text in codes.iter().take(3) {
                    self.qr_box.append(&self.qr_chip(text));
                }
            }
        }
    }

    fn qr_chip(&self, text: &str) -> gtk::Box {
        let (kind, shown, url) = qr_describe(text);
        let chip = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        chip.add_css_class("qr");
        let badge = theme::label(&format!("QR · {kind}"), &["qrkind"], 0.0);
        badge.set_valign(gtk::Align::Center);
        chip.append(&badge);
        let lab = theme::label(&shown, &["qrtext"], 0.0);
        lab.set_wrap(true);
        lab.set_wrap_mode(pango::WrapMode::WordChar);
        lab.set_ellipsize(pango::EllipsizeMode::End);
        lab.set_lines(2);
        lab.set_hexpand(true);
        chip.append(&lab);
        if let Some(url) = url {
            let b = GlassButton::new(Some("Open")).with_height(50).with_text_size(17).with_kind("suggested");
            b.set_valign(gtk::Align::Center);
            let w = self.me();
            b.connect_clicked(move |_| {
                if let Some(g) = w.upgrade() {
                    g.qr_open(&url);
                }
            });
            chip.append(&b);
        }
        let b = GlassButton::new(Some("Copy")).with_height(50).with_text_size(17);
        b.set_valign(gtk::Align::Center);
        let (w, t) = (self.me(), text.to_string());
        b.connect_clicked(move |_| {
            if let Some(g) = w.upgrade() {
                WidgetExt::display(&g.win).clipboard().set_text(&t);
                g.note("Copied");
            }
        });
        chip.append(&b);
        // NFC: the NFC app shares the code's content as a tag another phone reads
        let app = std::env::var("TITAN_NFC_GUI").ok().or_else(|| NFC_APPS.iter().find(|p| Path::new(p).exists()).map(|p| p.to_string()));
        if let Some(app) = app {
            let b = GlassButton::new(Some("NFC")).with_height(50).with_text_size(17);
            b.set_valign(gtk::Align::Center);
            let (w, t) = (self.me(), text.to_string());
            b.connect_clicked(move |_| {
                if let Some(g) = w.upgrade() {
                    g.qr_nfc(&app, &t);
                }
            });
            chip.append(&b);
        }
        chip
    }

    /// share a code by NFC: the NFC app, in its Share mode, for a minute
    fn qr_nfc(&self, app: &str, text: &str) {
        use std::os::unix::process::CommandExt;
        match std::process::Command::new(app)
            .args(["--share-qr", text])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .process_group(0)
            .spawn()
        {
            Ok(_) => self.note("Sharing by NFC…"),
            Err(e) => self.note(&format!("Can't share: {e}")),
        }
    }

    fn qr_open(&self, url: &str) {
        use std::os::unix::process::CommandExt;
        match std::process::Command::new(BROWSER)
            .arg(url)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .process_group(0)
            .spawn()
        {
            Ok(_) => self.note("Opening link…"),
            Err(e) => self.note(&format!("Can't open: {e}")),
        }
    }

    /// a short message in the caption
    fn note(&self, text: &str) {
        let old = self.caption.text().to_string();
        self.caption.set_text(text);
        let (c, t) = (self.caption.clone(), text.to_string());
        glib::timeout_add_local_once(Duration::from_millis(1200), move || {
            if c.text() == t {
                c.set_text(&old);
            }
        });
    }

    fn set_thumb(&self, path: &str, mtime: f64, pix: &gdk_pixbuf::Pixbuf) {
        // still right for the tile, whichever scan asked for it
        if let Some(t) = self.tiles.borrow().get(path).filter(|t| t.mtime == mtime) {
            t.img.set_paintable(Some(&gdk::Texture::for_pixbuf(pix)));
            t.has_thumb.set(true);
        }
    }

    /// file monitors on the folders and every folder below
    fn watch(&self) {
        for m in self.monitors.borrow_mut().drain(..) {
            m.cancel();
        }
        fn dirs(d: &Path, out: &mut Vec<PathBuf>) {
            if let Ok(rd) = std::fs::read_dir(d) {
                for e in rd.flatten() {
                    if e.file_type().is_ok_and(|t| t.is_dir()) && !e.file_name().to_string_lossy().starts_with('.') {
                        out.push(e.path());
                        dirs(&e.path(), out);
                    }
                }
            }
        }
        let mut all: Vec<PathBuf> = roots().into_iter().filter(|r| r.is_dir()).collect();
        for r in roots() {
            dirs(&r, &mut all);
        }
        for d in all {
            let Ok(m) = gio::File::for_path(&d).monitor_directory(gio::FileMonitorFlags::NONE, None::<&gio::Cancellable>) else { continue };
            let w = self.me();
            m.connect_changed(move |_, _, _, _| {
                if let Some(g) = w.upgrade() {
                    g.on_changed();
                }
            });
            self.monitors.borrow_mut().push(m);
        }
    }

    fn on_changed(&self) {
        // a photo being written fires several events: rescan once it settles
        if let Some(id) = self.refresh_pending.take() {
            id.remove();
        }
        let w = self.me();
        let id = glib::timeout_add_local_once(Duration::from_millis(600), move || {
            if let Some(g) = w.upgrade() {
                g.refresh_pending.replace(None);
                g.rescan();
            }
        });
        self.refresh_pending.replace(Some(id));
    }

    // ---- the filter (All, Camera, With QR) ----

    fn shown(&self, path: &str, mtime: f64) -> bool {
        match FILTERS[self.filter.get()] {
            "camera" => Path::new(path).parent() == Some(pictures().join("Camera").as_path()),
            "qr" => self.qr_codes(path, mtime).is_some_and(|c| !c.is_empty()),
            _ => true,
        }
    }

    fn on_filter(&self, i: usize) {
        self.filter.set(i);
        self.flow.invalidate_filter();
        if self.selecting.get() {
            self.show_picks();
        } else {
            self.show_count();
        }
    }

    fn shown_set(&self) -> HashSet<String> {
        self.photos.borrow().iter().filter(|(p, m)| self.shown(p, *m)).map(|(p, _)| p.clone()).collect()
    }

    fn show_count(&self) {
        if self.selecting.get() {
            return; // the header says what's picked
        }
        let n = self.shown_set().len();
        let where_ = ["All photos", "Camera", "With QR codes"][self.filter.get()];
        self.win.header().set_subtitle(Some(&format!("{where_} · {n} photo{}", if n == 1 { "" } else { "s" })));
    }

    // ---- selecting (hold a photo, or Select) ----

    fn on_hold(&self, gesture: &gtk::GestureLongPress, x: f64, y: f64) {
        let Some(child) = self.flow.child_at_pos(x as i32, y as i32) else { return };
        // the hold is ours: the flow box doesn't also take it as a tap
        gesture.set_state(gtk::EventSequenceState::Claimed);
        self.held.set(true);
        let _ = std::process::Command::new("titan-vibrate")
            .arg("tick")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map(|mut c| std::thread::spawn(move || c.wait()));
        let Some(path) = child.child().and_then(|c| self.by_widget.borrow().get(&c).cloned()) else { return };
        if !self.selecting.get() {
            self.start_selecting();
        }
        self.selected.borrow_mut().insert(path);
        self.show_picks();
    }

    fn start_selecting(&self) {
        self.selecting.set(true);
        self.show_picks();
    }

    fn stop_selecting(&self) {
        self.selecting.set(false);
        self.selected.borrow_mut().clear();
        self.show_picks();
    }

    fn select_all(&self) {
        let shown = self.shown_set();
        {
            let mut sel = self.selected.borrow_mut();
            if shown.is_subset(&sel) {
                sel.retain(|p| !shown.contains(p)); // all picked already: none
            } else {
                sel.extend(shown);
            }
        }
        self.show_picks();
    }

    /// the header's back button, Esc: out of the viewer, out of selecting, or close
    fn go_back(&self) {
        if self.stack.visible_child_name().as_deref() == Some("viewer") {
            self.close_viewer();
        } else if self.selecting.get() {
            self.stop_selecting();
        } else {
            self.win.close();
        }
    }

    /// the tiles' pick marks and the header, for the selection
    fn show_picks(&self) {
        let selecting = self.selecting.get();
        let sel = self.selected.borrow().clone();
        for (path, t) in self.tiles.borrow().iter() {
            let on = sel.contains(path);
            t.pick.set_visible(selecting);
            t.pick.set_text(if on { "✓" } else { "" });
            if on {
                t.pick.add_css_class("on");
            } else {
                t.pick.remove_css_class("on");
            }
            t.img.set_opacity(if on { 0.6 } else { 1.0 });
        }
        self.select_btn.set_visible(!selecting);
        self.all_btn.set_visible(selecting);
        self.del_btn.set_visible(selecting);
        self.del_btn.set_sensitive(!sel.is_empty());
        self.share_btn.set_visible(selecting);
        self.share_btn.set_sensitive(!sel.is_empty());
        if selecting {
            let n = sel.len();
            let shown = self.shown_set();
            self.all_btn.set_label(Some(if !shown.is_empty() && shown.is_subset(&sel) { "None" } else { "All" }));
            self.win.header().set_title(&if n > 0 { format!("{n} selected") } else { "Select photos".into() });
            self.win.header().set_subtitle(Some("Tap photos to pick them"));
        } else {
            self.win.header().set_title("Photos");
            self.show_count();
        }
    }

    fn delete_selected(&self) {
        let mut paths: Vec<String> = self.selected.borrow().iter().cloned().collect();
        if paths.is_empty() {
            return;
        }
        paths.sort();
        let n = paths.len();
        let w = self.me();
        self.win.confirm(
            &format!("Delete {n} photo{}?", if n == 1 { "" } else { "s" }),
            if n > 1 { "They go to the trash." } else { "It goes to the trash." },
            "Delete",
            true,
            move || {
                let Some(g) = w.upgrade() else { return };
                let failed = paths.iter().filter(|p| trash(p).is_err()).count();
                g.stop_selecting();
                g.rescan();
                if failed > 0 {
                    g.win.header().set_subtitle(Some(&format!("{failed} could not be deleted")));
                }
            },
        );
    }

    fn on_tile(&self, child: &gtk::FlowBoxChild) {
        if self.held.get() {
            // the end of a hold, not a tap
            self.held.set(false);
            return;
        }
        let Some(path) = child.child().and_then(|c| self.by_widget.borrow().get(&c).cloned()) else { return };
        if self.selecting.get() {
            {
                let mut sel = self.selected.borrow_mut();
                if !sel.remove(&path) {
                    sel.insert(path);
                }
            }
            self.show_picks();
            return;
        }
        let i = self.photos.borrow().iter().position(|(p, _)| *p == path);
        if let Some(i) = i {
            self.open_viewer(i);
        }
    }

    // ---- viewer ----

    fn open_viewer(&self, index: usize) {
        self.index.set(index);
        self.stack.set_visible_child_name("viewer");
        self.win.show_header(false); // the photo gets the whole screen
        // and the bar's strip too (titan-comp hides the bar; Weston ignores it)
        if frame::edge_top() > 0 {
            self.win.fullscreen();
        }
        self.set_chrome(true);
        self.info.set_visible(false);
        self.show_photo();
    }

    fn close_viewer(&self) {
        self.stack.set_visible_child_name("grid");
        self.win.show_header(true);
        if frame::edge_top() > 0 {
            self.win.unfullscreen();
        }
        self.set_chrome(true);
        self.view.set_photo(None);
    }

    /// the viewer's caption, QR chips and toolbar shown or hidden (a single tap); the photo
    /// fills what the toolbar leaves
    fn set_chrome(&self, on: bool) {
        self.chrome.set(on);
        self.caption.set_visible(on);
        self.qr_box.set_visible(on); // (empty, it shows nothing)
        self.bar.set_visible(on);
    }

    fn step(&self, d: i64) {
        let n = self.photos.borrow().len() as i64;
        if n == 0 {
            return;
        }
        self.index.set((self.index.get() as i64 + d).rem_euclid(n) as usize);
        self.show_photo();
    }

    fn current(&self) -> Option<String> {
        self.photos.borrow().get(self.index.get()).map(|p| p.0.clone())
    }

    fn show_photo(&self) {
        let Some(path) = self.current() else { return };
        let w = self.view.width().max(720);
        let h = self.view.height().max(600);
        let pix = gdk_pixbuf::Pixbuf::from_file_at_scale(&path, w, h, true).map(|p| p.apply_embedded_orientation().unwrap_or(p));
        let pix = match pix {
            Ok(p) => p,
            Err(e) => {
                self.view.set_photo(None);
                self.caption.set_text(&format!("{}: {}", basename(&path), e.message()));
                return;
            }
        };
        self.view.set_photo(Some((gdk::Texture::for_pixbuf(&pix), pix.width() as f64, pix.height() as f64)));
        self.caption.set_text(&format!("{}  ·  {} / {}", basename(&path), self.index.get() + 1, self.photos.borrow().len()));
        self.show_qr();
        if self.info.is_visible() {
            self.toggle_info(true);
        }
    }

    /// zoom relative to the fitted size, keeping (cx, cy) in place; the full-size photo is
    /// decoded the first time
    fn set_zoom(&self, zoom: f64, cx: Option<f64>, cy: Option<f64>) {
        let Some(path) = self.current() else { return };
        if self.view.imp().fit.borrow().is_none() {
            return;
        }
        if zoom > 1.0 && self.view.imp().full.borrow().is_none() {
            match gdk_pixbuf::Pixbuf::from_file(&path) {
                Ok(p) => {
                    let p = p.apply_embedded_orientation().unwrap_or(p);
                    self.view.imp().full.replace(Some(gdk::Texture::for_pixbuf(&p)));
                }
                Err(_) => return,
            }
        }
        self.view.set_zoom(zoom, cx, cy);
    }

    fn on_swipe(&self, vx: f64, vy: f64) {
        if self.view.zoom() > 1.0 || vx.abs() < SWIPE_MIN || vx.abs() < vy.abs() {
            return;
        }
        self.step(if vx > 0.0 { -1 } else { 1 });
    }

    fn toggle_info(&self, update: bool) {
        if self.info.is_visible() && !update {
            self.info.set_visible(false);
            return;
        }
        let Some(path) = self.current() else { return };
        let (Ok(md), Some((_, w, h))) = (std::fs::metadata(&path), gdk_pixbuf::Pixbuf::file_info(&path)) else { return };
        let mt = md.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64);
        let when = glib::DateTime::from_unix_local(mt).and_then(|d| d.format("%Y-%m-%d %H:%M")).map_or(String::new(), |s| s.to_string());
        let dir = Path::new(&path).parent().map_or(String::new(), |d| d.to_string_lossy().replace(&home().to_string_lossy().into_owned(), "~"));
        self.info.set_text(&format!("{}\n{w} × {h}  ·  {:.1} MB\n{when}\n{dir}", basename(&path), md.len() as f64 / 1e6));
        self.info.set_visible(true);
    }

    fn delete_current(&self) {
        let Some(path) = self.current() else { return };
        let w = self.me();
        let p = path.clone();
        self.win.confirm(&format!("Delete {}?", basename(&path)), "It goes to the trash.", "Delete", true, move || {
            let Some(g) = w.upgrade() else { return };
            if let Err(e) = trash(&p) {
                g.caption.set_text(&format!("Delete failed: {}", e.message()));
                return;
            }
            g.rescan();
        });
    }

    // ---- keys ----

    fn on_key(&self, k: gdk::Key) -> glib::Propagation {
        let name = k.name().map(|n| n.to_string()).unwrap_or_default();
        if self.stack.visible_child_name().as_deref() != Some("viewer") {
            if name == "Delete" && self.selecting.get() {
                self.delete_selected();
                return glib::Propagation::Stop;
            }
            return glib::Propagation::Proceed;
        }
        match name.as_str() {
            "Left" => self.step(-1),
            "Right" => self.step(1),
            "BackSpace" => self.close_viewer(),
            "Delete" => self.delete_current(),
            "i" | "I" => self.toggle_info(false),
            "plus" | "equal" | "KP_Add" => self.set_zoom(self.view.zoom() * 2.0, None, None),
            "minus" | "KP_Subtract" => self.set_zoom(self.view.zoom() / 2.0, None, None),
            _ => return glib::Propagation::Proceed,
        }
        glib::Propagation::Stop
    }
}

/// thumbnails on a worker thread, handed to the main loop one by one; a newer scan's
/// generation ends an older run (it asks for what's left)
fn thumb_worker(jobs: Vec<(String, f64)>, serial: u64, generation: Arc<AtomicU64>) {
    for (path, mtime) in jobs {
        if generation.load(Ordering::SeqCst) != serial {
            return;
        }
        if let Some(pix) = make_thumb(&path, mtime) {
            let bytes = pix.read_pixel_bytes();
            let (w, h, rs, alpha) = (pix.width(), pix.height(), pix.rowstride(), pix.has_alpha());
            glib::idle_add_once(move || {
                let pix = gdk_pixbuf::Pixbuf::from_bytes(&bytes, gdk_pixbuf::Colorspace::Rgb, alpha, 8, w, h, rs);
                with_gallery(|g| g.set_thumb(&path, mtime, &pix));
            });
        }
    }
}

/// scans every photo queued, newest first (the viewed one jumps the queue), at low priority
fn qr_worker(q: Arc<(Mutex<VecDeque<(String, f64)>>, Condvar)>, done: Arc<Mutex<QrMap>>) {
    unsafe { libc::setpriority(libc::PRIO_PROCESS, libc::gettid() as libc::id_t, 10) };
    let Some(mut scanner) = zbar::Scanner::new() else { return };
    loop {
        let (path, mtime) = {
            let mut queue = q.0.lock().unwrap();
            loop {
                if let Some(it) = queue.pop_front() {
                    break it;
                }
                queue = q.1.wait(queue).unwrap();
            }
        };
        let scanned = done.lock().unwrap().get(&path).is_some_and(|e| e.0 == mtime as i64);
        if scanned || !Path::new(&path).exists() {
            continue;
        }
        let codes = scan_photo(&mut scanner, &path);
        glib::idle_add_once(move || with_gallery(|g| g.qr_done(path, mtime, codes)));
    }
}

fn main() -> glib::ExitCode {
    let start = std::env::args().nth(1);
    app::run("org.titanpocket.gallery", Some("titan-gallery"), move |a| {
        let g = Gallery::new(a, start.clone());
        let win = g.win.clone();
        win.connect_destroy(move |_| {
            let _ = &g;
        });
        win
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qr_kinds() {
        assert_eq!(qr_describe("https://example.com/a/b/?x=1#f"), ("LINK", "example.com/a/b?x=1".into(), Some("https://example.com/a/b/?x=1#f".into())));
        assert_eq!(qr_describe("HTTP://Example.com").1, "Example.com");
        assert_eq!(qr_describe("WIFI:T:WPA;S:My\\;Net;P:pw;;").1, "Network \u{201c}My;Net\u{201d}");
        assert_eq!(qr_describe("wifi:S:Cafe;T:nopass;;").0, "WI-FI");
        assert_eq!(qr_describe("mailto:a@b.c"), ("EMAIL", "a@b.c".into(), None));
        assert_eq!(qr_describe("BEGIN:VCARD\nFN:X\nEND:VCARD").0, "CONTACT");
        assert_eq!(qr_describe("  hello \n world ").1, "hello world");
        assert_eq!(qr_describe("https://a b").0, "TEXT");
        // the Python app's cache key: sha1("path\0mtime\0177")
        let p = thumb_path("/root/Pictures/a.jpg", 1700000000.7);
        assert_eq!(p.extension().unwrap(), "png");
        assert_eq!(p.file_stem().unwrap(), "f36f6c4863a54e7ecc8c489986411a7faf4ac9b4");
    }
}
