//! titan-about: About, on the Settings page (titan-ui). Two tabs:
//! - Phone: pOSidian's wordmark (gen-logo.py's, data/: drawn without its water, the water
//!   painted on by titan-splash's water.rs, here logo_water; tapped 67 times in a row, the water moves), the
//!   system (os-release), the device (the device tree's model), the processor, the
//!   kernel, memory and storage, read where they're kept (/etc, /proc, /sys).
//! - Licenses: every open source project the phone is built from, searchable; a tap shows its
//!   license texts. pOSidian's own programs, the kernel and the Rust libraries linked into the
//!   apps come from licenses.json (gen-licenses.py, at the image's build: beside this program,
//!   else /usr/local/share/titan/licenses), with each plug-in's own in plugins/NAME.json beside
//!   it, in the same form (docs/plugins.md); Debian's packages from the phone itself,
//!   each one's /usr/share/doc/PACKAGE/copyright, for the packages dpkg has installed (or
//!   debian/PACKAGE beside licenses.json, for an image that dropped them). A license
//!   named but not shipped as a text comes from /usr/share/common-licenses where Debian has it.

use gtk::prelude::*;
use gtk::{gio, glib};
use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    rc::Rc,
};
#[path = "../../titan-splash/src/water.rs"]
mod logo_water;

use titan_ui::{
    app,
    frame::{self, AppWindow},
    nav::NavSlider,
    scroll, theme, water,
};

const PHONE_ICON: &str = "M8 3h8a1 1 0 0 1 1 1v16a1 1 0 0 1-1 1H8a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1zM11 18h2";
const DOC_ICON: &str = "M6 3h8l4 4v14H6zM14 3v4h4M9 12h6M9 16h6";
const TABS: [(&str, &str); 2] = [("Phone", PHONE_ICON), ("Licenses", DOC_ICON)];
const DATA_DIRS: [&str; 1] = ["/usr/local/share/titan/licenses"];
const COMMON: &str = "/usr/share/common-licenses";
const DOC: &str = "/usr/share/doc";
const DPKG_STATUS: &str = "/var/lib/dpkg/status";
const DEBIAN: &str = "Debian packages";
/// pOSidian's wordmark for dark backgrounds without the water in its O, and that water's numbers
/// (userspace/debian/branding/gen-logo.py; render.sh copies them here); the SVG drawn by
/// gdk-pixbuf's SVG loader, the water by water.rs
const WORDMARK_DRY: &[u8] = include_bytes!("../data/posidian-wordmark-dark-dry.svg");
const WORDMARK_WATER: &str = include_str!("../data/posidian-wordmark-water.json");
/// taps in a row on the wordmark that set its water moving, each within TAP_GAP of the last
const TAPS: u32 = 67;
const TAP_GAP: std::time::Duration = std::time::Duration::from_millis(1500);
/// the wordmark's height on the Phone tab, px
const WORDMARK_H: i32 = 84;
/// the most of one text shown (a few copyright files run to megabytes)
const MAX_TEXT: usize = 512 * 1024;

const CSS: &str = "
.about .value { font-size: 18px; color: rgba(255, 255, 255, 0.85); }
.about .note { font-size: 16px; color: rgba(255, 255, 255, 0.75); }
.about .os { font-size: 30px; font-weight: 700; color: white; }
.about .osver { font-size: 17px; color: rgba(255, 255, 255, 0.8); }
.about .lname { font-size: 19px; color: white; }
.about .lmeta { font-size: 15px; color: rgba(255, 255, 255, 0.70); }
.about .count { font-size: 15px; color: rgba(255, 255, 255, 0.70); }
.about listview { background: transparent; }
.about listview row { min-height: 64px; padding: 4px 14px; border-radius: 14px; }
.about listview row:active { background: rgba(127, 217, 255, 0.16); }
.about entry { min-height: 50px; font-size: 18px; }
.about textview.text, .about textview.text text { font-family: monospace; font-size: 13px; background: transparent; color: white; }
";

// ---- the phone ----

fn read(p: impl AsRef<Path>) -> String {
    std::fs::read_to_string(p).unwrap_or_default()
}

/// KEY=value lines, quotes taken off (os-release)
fn parse_os_release(s: &str) -> HashMap<String, String> {
    s.lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_string(), v.trim().trim_matches('"').trim_matches('\'').to_string()))
        .collect()
}

/// a /proc/meminfo field, in bytes
fn meminfo(s: &str, key: &str) -> Option<u64> {
    let l = s.lines().find(|l| l.split(':').next() == Some(key))?;
    let kb: u64 = l.split(':').nth(1)?.split_whitespace().next()?.parse().ok()?;
    Some(kb * 1024)
}

fn human_bytes(n: u64) -> String {
    match n {
        n if n >= 1 << 30 => format!("{:.1} GB", n as f64 / (1u64 << 30) as f64),
        n if n >= 1 << 20 => format!("{:.0} MB", n as f64 / (1u64 << 20) as f64),
        n => format!("{} KB", n.div_ceil(1024)),
    }
}

/// free and total bytes of the file system at `path`
fn disk(path: &str) -> Option<(u64, u64)> {
    let c = std::ffi::CString::new(path).ok()?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
        return None;
    }
    let f = s.f_frsize as u64;
    Some((s.f_bavail as u64 * f, s.f_blocks as u64 * f))
}

fn cpus() -> usize {
    std::thread::available_parallelism().map(|n| n.get()).unwrap_or(0)
}

/// the phone's facts, as (label, value) rows
fn phone_rows() -> Vec<(&'static str, String)> {
    let os = parse_os_release(&read("/etc/os-release"));
    let mut rows = Vec::new();
    let model = read("/proc/device-tree/model").trim_end_matches('\0').trim().to_string();
    rows.push(("Device", if model.is_empty() { "Unihertz Titan Pocket".into() } else { model }));
    let n = cpus();
    rows.push(("Processor", if n > 0 { format!("MediaTek Helio P70 (MT6771), {n} cores") } else { "MediaTek Helio P70 (MT6771)".into() }));
    let mi = read("/proc/meminfo");
    if let Some(m) = meminfo(&mi, "MemTotal") {
        rows.push(("Memory", human_bytes(m)));
    }
    if let Some((free, total)) = disk("/home").or_else(|| disk("/")) {
        rows.push(("Storage", format!("{} free of {}", human_bytes(free), human_bytes(total))));
    }
    let k = read("/proc/sys/kernel/osrelease").trim().to_string();
    if !k.is_empty() {
        rows.push(("Kernel", format!("Linux {k}")));
    }
    let kv = read("/proc/sys/kernel/version").trim().to_string();
    if !kv.is_empty() {
        rows.push(("Kernel build", kv));
    }
    let deb = read("/etc/debian_version").trim().to_string();
    if !deb.is_empty() {
        rows.push(("Debian", deb));
    }
    for (key, label) in [("IMAGE_VERSION", "Image"), ("BUILD_ID", "Build")] {
        if let Some(v) = os.get(key).filter(|v| !v.is_empty()) {
            rows.push((label, v.clone()));
        }
    }
    rows
}

// ---- the licenses ----

#[derive(Clone, Debug, Default)]
struct Entry {
    group: String,
    name: String,
    version: String,
    license: String,
    note: String,
    url: String,
    /// (file name, text id in licenses.json)
    files: Vec<(String, String)>,
    /// /usr/share/common-licenses names that hold its license's text
    common: Vec<String>,
    /// a Debian package's copyright file, read when it's opened
    path: Option<PathBuf>,
}

impl Entry {
    fn meta(&self) -> String {
        let lic = if self.license.is_empty() { "see its copyright file" } else { self.license.as_str() };
        if self.version.is_empty() { format!("{lic} · {}", self.group) } else { format!("{} · {lic} · {}", self.version, self.group) }
    }

    fn matches(&self, q: &str) -> bool {
        q.is_empty() || [&self.name, &self.license, &self.group, &self.version].iter().any(|s| s.to_lowercase().contains(q))
    }
}

/// licenses.json beside this program, else the image's
fn data_file() -> Option<PathBuf> {
    // the program's own path (argv[0] when /proc isn't there to say)
    let exe = std::env::current_exe().ok().or_else(|| std::env::args().next().map(PathBuf::from).filter(|p| p.is_absolute()));
    let beside = exe.and_then(|e| e.parent().map(|d| d.join("licenses/licenses.json")));
    beside.into_iter().chain(DATA_DIRS.iter().map(|d| Path::new(d).join("licenses.json"))).find(|p| p.exists())
}

/// the plug-ins' license lists (plugins/NAME.json), in name order
fn plugin_bundles(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    v.sort();
    v
}

/// a program installed on this phone (where the image puts ours)
fn installed(bin: &str) -> bool {
    ["/usr/local/bin", "/usr/local/sbin", "/usr/local/libexec"].iter().any(|d| Path::new(d).join(bin).exists())
}

/// licenses.json's entries in its order, and its texts: those of what's installed (an entry's
/// "when" programs, a Rust library's "users" and theirs; gen-licenses.py)
fn parse_bundle(json: &str) -> Result<(Vec<Entry>, HashMap<String, String>), String> {
    parse_bundle_with(json, &installed)
}

fn parse_bundle_with(json: &str, installed: &dyn Fn(&str) -> bool) -> Result<(Vec<Entry>, HashMap<String, String>), String> {
    let v: serde_json::Value = serde_json::from_str(json).map_err(|e| e.to_string())?;
    let s = |v: &serde_json::Value, k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
    let strs = |v: Option<&serde_json::Value>| -> Vec<String> {
        v.and_then(|x| x.as_array()).into_iter().flatten().filter_map(|x| x.as_str().map(str::to_string)).collect()
    };
    let mut out = Vec::new();
    for g in v.get("groups").and_then(|g| g.as_array()).ok_or("no groups")? {
        let group = s(g, "name");
        for i in g.get("items").and_then(|i| i.as_array()).into_iter().flatten() {
            // an optional program's entry: only with the program
            let when = strs(i.get("when"));
            if !when.is_empty() && !when.iter().any(|b| installed(b)) {
                continue;
            }
            let mut note = s(i, "note");
            if let Some(users) = i.get("users").and_then(|u| u.as_array()) {
                // (a user without programs is a library of ours: always there)
                let here: Vec<String> = users
                    .iter()
                    .filter(|u| {
                        let bins = strs(u.get("bins"));
                        bins.is_empty() || bins.iter().any(|b| installed(b))
                    })
                    .map(|u| s(u, "name"))
                    .collect();
                if here.is_empty() {
                    continue;
                }
                note = format!("In {}.", here.join(", "));
            }
            out.push(Entry {
                group: group.clone(),
                name: s(i, "name"),
                version: s(i, "version"),
                license: s(i, "license"),
                note,
                url: s(i, "url"),
                files: i
                    .get("files")
                    .and_then(|f| f.as_array())
                    .into_iter()
                    .flatten()
                    .map(|f| (s(f, "file"), s(f, "text")))
                    .collect(),
                common: i
                    .get("common")
                    .and_then(|c| c.as_array())
                    .into_iter()
                    .flatten()
                    .filter_map(|c| c.as_str().map(str::to_string))
                    .collect(),
                path: None,
            });
        }
    }
    let texts = v
        .get("texts")
        .and_then(|t| t.as_object())
        .map(|o| o.iter().map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_string())).collect())
        .unwrap_or_default();
    Ok((out, texts))
}

/// dpkg's installed packages: name -> version
fn parse_dpkg_status(s: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for para in s.split("\n\n") {
        let (mut name, mut ver, mut installed) = ("", "", false);
        for l in para.lines() {
            if let Some(v) = l.strip_prefix("Package: ") {
                name = v.trim();
            } else if let Some(v) = l.strip_prefix("Version: ") {
                ver = v.trim();
            } else if let Some(v) = l.strip_prefix("Status: ") {
                installed = v.trim().ends_with(" installed");
            }
        }
        if installed && !name.is_empty() {
            out.insert(name.to_string(), ver.to_string());
        }
    }
    out
}

/// the licenses a Debian copyright file names (its machine-readable `License:` lines), in order
fn copyright_licenses(s: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for l in s.lines() {
        if let Some(v) = l.strip_prefix("License:") {
            let v = v.trim();
            if !v.is_empty() && !out.iter().any(|o| o == v) {
                out.push(v.to_string());
            }
        }
    }
    out
}

/// "A, B, C and 4 more"
fn license_summary(l: &[String]) -> String {
    match l.len() {
        0 => String::new(),
        1..=3 => l.join(", "),
        n => format!("{} and {} more", l[..3].join(", "), n - 3),
    }
}

/// Debian's packages, from the phone (on a worker thread: ~1000 small files); `extra` is a
/// folder of PACKAGE files for the ones whose /usr/share/doc copyright isn't there
fn debian_entries(extra: Option<PathBuf>) -> Vec<Entry> {
    let mut out = Vec::new();
    for (name, version) in parse_dpkg_status(&read(DPKG_STATUS)) {
        let pkg = name.split(':').next().unwrap_or(&name).to_string();
        let path = Some(Path::new(DOC).join(&pkg).join("copyright"))
            .filter(|p| p.exists())
            .or_else(|| extra.as_ref().map(|d| d.join(&pkg)).filter(|p| p.exists()));
        let Some(path) = path else { continue };
        // the first 64 KB name the licenses; some files are far longer
        let head = {
            use std::io::Read;
            let mut b = Vec::new();
            if let Ok(f) = std::fs::File::open(&path) {
                let _ = f.take(64 * 1024).read_to_end(&mut b);
            }
            String::from_utf8_lossy(&b).into_owned()
        };
        out.push(Entry {
            group: DEBIAN.into(),
            name: pkg,
            version,
            license: license_summary(&copyright_licenses(&head)),
            path: Some(path),
            ..Default::default()
        });
    }
    out
}

/// the common-licenses files a license expression's names have, for a library that ships none
fn common_for(license: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (spdx, file) in [
        ("Apache-2.0", "Apache-2.0"),
        ("GPL-2.0", "GPL-2"),
        ("GPL-3.0", "GPL-3"),
        ("LGPL-2.1", "LGPL-2.1"),
        ("LGPL-3.0", "LGPL-3"),
        ("MPL-2.0", "MPL-2.0"),
        ("BSL-1.0", "BSL-1.0"),
        ("CC0-1.0", "CC0-1.0"),
    ] {
        if license.contains(spdx) && !out.iter().any(|o| o == file) {
            out.push(file.to_string());
        }
    }
    out
}

fn shorten(mut t: String) -> String {
    if t.len() > MAX_TEXT {
        let mut cut = MAX_TEXT;
        while !t.is_char_boundary(cut) {
            cut -= 1;
        }
        t.truncate(cut);
        t.push_str("\n\n[…the rest is in the file]");
    }
    t
}

/// an entry's texts, as (heading, text)
fn texts_of(e: &Entry, bundle: &HashMap<String, String>) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = e.files.iter().filter_map(|(f, id)| bundle.get(id).map(|t| (f.clone(), t.clone()))).collect();
    if let Some(p) = &e.path {
        out.push(("copyright".into(), shorten(String::from_utf8_lossy(&std::fs::read(p).unwrap_or_default()).into_owned())));
    }
    let common = if !e.common.is_empty() {
        e.common.clone()
    } else if out.is_empty() {
        common_for(&e.license)
    } else {
        Vec::new()
    };
    for c in common {
        let t = read(Path::new(COMMON).join(&c));
        if !t.is_empty() {
            out.push((c, t));
        }
    }
    out
}

/// the wordmark h px tall: the SVG without its water, drawn sharp at that size by gdk-pixbuf's
/// SVG loader, and the water painted on at a time (0: the still logo)
struct Wordmark {
    w: usize,
    h: usize,
    dry: Vec<u8>,
    waters: Vec<logo_water::Water>,
}

impl Wordmark {
    fn new(h: i32) -> Result<Wordmark, String> {
        let s = gio::MemoryInputStream::from_bytes(&glib::Bytes::from_static(WORDMARK_DRY));
        let p = gtk::gdk_pixbuf::Pixbuf::from_stream_at_scale(&s, -1, h, true, gio::Cancellable::NONE).map_err(|e| e.to_string())?;
        if p.n_channels() != 4 || p.bits_per_sample() != 8 {
            return Err("wordmark: not RGBA".into());
        }
        let (w, h, rs) = (p.width() as usize, p.height() as usize, p.rowstride() as usize);
        let px = p.read_pixel_bytes();
        let mut dry = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            dry.extend_from_slice(&px[y * rs..y * rs + w * 4]);
        }
        let waters = logo_water::Scene::parse(WORDMARK_WATER)?.fit(w as f32, h as f32);
        Ok(Wordmark { w, h, dry, waters })
    }

    fn texture(&self, t: f32) -> gtk::gdk::MemoryTexture {
        let mut px = self.dry.clone();
        for wt in &self.waters {
            wt.paint(&mut px, self.w, self.h, self.w * 4, t);
        }
        gtk::gdk::MemoryTexture::new(self.w as i32, self.h as i32, gtk::gdk::MemoryFormat::R8g8b8a8, &glib::Bytes::from_owned(px), self.w * 4)
    }
}

/// the wordmark as a picture, its water still until it's tapped TAPS times in a row; then moving
/// (about 30 frames a second, while it's on screen: a tick callback runs only then)
fn wordmark(h: i32) -> Result<gtk::Picture, String> {
    let wm = Rc::new(Wordmark::new(h)?);
    let pic = gtk::Picture::for_paintable(&wm.texture(0.0));
    pic.set_can_shrink(false);
    pic.update_property(&[gtk::accessible::Property::Label("pOSidian")]);
    let taps = Rc::new(RefCell::new((0u32, None::<std::time::Instant>, false)));
    let click = gtk::GestureClick::new();
    let p = pic.clone();
    click.connect_pressed(move |_, _, _, _| {
        let mut st = taps.borrow_mut();
        let now = std::time::Instant::now();
        st.0 = if st.1.is_some_and(|l| now - l <= TAP_GAP) { st.0 + 1 } else { 1 };
        st.1 = Some(now);
        if st.0 < TAPS || st.2 {
            return;
        }
        st.2 = true;
        let (wm, last) = (wm.clone(), RefCell::new(0i64));
        let start = p.frame_clock().map(|c| c.frame_time()).unwrap_or(0);
        p.add_tick_callback(move |p, clock| {
            let now = clock.frame_time();
            if now - *last.borrow() >= 33_000 {
                *last.borrow_mut() = now;
                p.set_paintable(Some(&wm.texture((now - start) as f32 / 1e6)));
            }
            glib::ControlFlow::Continue
        });
    });
    pic.add_controller(click);
    Ok(pic)
}

fn page() -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Vertical, 10);
    b.set_margin_bottom(14);
    b
}

fn note(text: &str) -> gtk::Label {
    let l = theme::label(text, &["note"], 0.0);
    l.set_wrap(true);
    l.set_visible(!text.is_empty());
    l
}

fn value_row(label: &str, value: &str) -> gtk::Box {
    let v = theme::label(value, &["value"], 1.0);
    v.set_hexpand(true);
    v.set_wrap(true);
    frame::row(label, Some(v.upcast_ref()), None)
}

struct About {
    win: AppWindow,
    entries: RefCell<Vec<Entry>>,
    texts: RefCell<HashMap<String, String>>,
    model: gtk::StringList,
    filter: gtk::CustomFilter,
    query: RefCell<String>,
    count: gtk::Label,
    lstack: gtk::Stack,
    detail: gtk::Box,
    nav: NavSlider,
}

impl About {
    fn new(app: &gtk::Application) -> Rc<Self> {
        let win = AppWindow::new(app, "About", Some(" "), None);
        theme::add_css(&WidgetExt::display(&win), CSS);
        win.body().add_css_class("about");
        let nav = NavSlider::new(&TABS, 0);
        let stack = gtk::Stack::new();
        stack.set_transition_type(gtk::StackTransitionType::Crossfade);
        stack.set_vexpand(true);

        // ---- Phone ----
        let ph = page();
        let os = parse_os_release(&read("/etc/os-release"));
        let (p, inner) = water::panel((16, 18, 16, 18), 4);
        // the wordmark, or the system's name where the SVG can't be drawn
        let name = match wordmark(WORDMARK_H) {
            Ok(pic) => {
                // in a row, so it's measured at its own width (a Picture alone in the column
                // would be stretched to the column's width, its height with it)
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
                row.set_halign(gtk::Align::Start);
                row.set_margin_bottom(6);
                row.append(&pic);
                inner.append(&row);
                String::new()
            }
            Err(_) => {
                let name = os.get("NAME").cloned().unwrap_or_else(|| "pOSidian".into());
                inner.append(&theme::label(&name, &["os"], 0.0));
                name
            }
        };
        let ver = os.get("PRETTY_NAME").cloned().unwrap_or_default();
        if !ver.is_empty() && ver != name {
            inner.append(&theme::label(&ver, &["osver"], 0.0));
        }
        ph.append(&p);
        let (p, inner) = water::panel((10, 18, 12, 18), 6);
        for (l, v) in phone_rows() {
            inner.append(&value_row(l, &v));
        }
        ph.append(&p);
        let (p, inner) = water::panel((12, 18, 12, 18), 6);
        inner.append(&note(
            "pOSidian is free software: its apps and services are under the GNU GPL, and it's built from the open source projects under Licenses. Device firmware is MediaTek's and isn't open source.",
        ));
        ph.append(&p);
        stack.add_named(&frame::scroll(&ph, water::ACCENT), Some(TABS[0].0));

        // ---- Licenses: a search and the list, or one entry's texts ----
        let lic = gtk::Box::new(gtk::Orientation::Vertical, 8);
        let search = gtk::SearchEntry::new();
        search.set_placeholder_text(Some("Search projects and licenses"));
        lic.append(&search);
        let count = theme::label("Reading the licenses…", &["count"], 0.0);
        count.set_margin_start(6);
        lic.append(&count);
        let model = gtk::StringList::new(&[]);
        let filter = gtk::CustomFilter::new(|_| true);
        let filtered = gtk::FilterListModel::new(Some(model.clone()), Some(filter.clone()));
        let sel = gtk::NoSelection::new(Some(filtered));
        let factory = gtk::SignalListItemFactory::new();
        let list = gtk::ListView::new(Some(sel), Some(factory.clone()));
        list.set_single_click_activate(true);
        let (over, _, _) = scroll::water_scroll(&list, water::ACCENT);
        over.set_vexpand(true);
        let (p, inner) = water::panel((4, 0, 4, 0), 0);
        p.set_vexpand(true);
        inner.set_vexpand(true);
        inner.append(&over);
        lic.append(&p);
        let detail = page();
        let lstack = gtk::Stack::new();
        lstack.set_transition_type(gtk::StackTransitionType::SlideLeftRight);
        lstack.set_vexpand(true);
        lstack.add_named(&lic, Some("list"));
        lstack.add_named(&frame::scroll(&detail, water::ACCENT), Some("detail"));
        stack.add_named(&lstack, Some(TABS[1].0));

        win.body().append(&nav);
        win.body().append(&stack);

        let a = Rc::new(About {
            win,
            entries: RefCell::new(Vec::new()),
            texts: RefCell::new(HashMap::new()),
            model,
            filter,
            query: RefCell::new(String::new()),
            count,
            lstack,
            detail,
            nav,
        });

        // a row: the project's name, then its version, license and group
        let w = Rc::downgrade(&a);
        factory.connect_setup(|_, item| {
            let item = item.downcast_ref::<gtk::ListItem>().unwrap();
            let v = gtk::Box::new(gtk::Orientation::Vertical, 2);
            v.set_valign(gtk::Align::Center);
            let n = theme::label("", &["lname"], 0.0);
            n.set_ellipsize(gtk::pango::EllipsizeMode::End);
            let m = theme::label("", &["lmeta"], 0.0);
            m.set_ellipsize(gtk::pango::EllipsizeMode::End);
            v.append(&n);
            v.append(&m);
            item.set_child(Some(&v));
        });
        factory.connect_bind(move |_, item| {
            let item = item.downcast_ref::<gtk::ListItem>().unwrap();
            let (Some(a), Some(s)) = (w.upgrade(), item.item().and_downcast::<gtk::StringObject>()) else { return };
            let Ok(i) = s.string().parse::<usize>() else { return };
            let es = a.entries.borrow();
            let Some(e) = es.get(i) else { return };
            let v = item.child().and_downcast::<gtk::Box>().unwrap();
            let n = v.first_child().and_downcast::<gtk::Label>().unwrap();
            let m = n.next_sibling().and_downcast::<gtk::Label>().unwrap();
            n.set_text(&e.name);
            m.set_text(&e.meta());
        });
        let w = Rc::downgrade(&a);
        a.filter.set_filter_func(move |o| {
            let Some(a) = w.upgrade() else { return true };
            let Some(i) = o.downcast_ref::<gtk::StringObject>().and_then(|s| s.string().parse::<usize>().ok()) else { return false };
            let q = a.query.borrow();
            a.entries.borrow().get(i).is_some_and(|e| e.matches(&q))
        });
        let w = Rc::downgrade(&a);
        search.connect_search_changed(move |s| {
            if let Some(a) = w.upgrade() {
                a.query.replace(s.text().trim().to_lowercase());
                a.filter.changed(gtk::FilterChange::Different);
                a.show_count();
            }
        });
        let w = Rc::downgrade(&a);
        list.connect_activate(move |lv, pos| {
            let Some(a) = w.upgrade() else { return };
            let Some(s) = lv.model().and_then(|m| m.item(pos)).and_downcast::<gtk::StringObject>() else { return };
            if let Ok(i) = s.string().parse::<usize>() {
                a.open(i);
            }
        });
        let st = stack.clone();
        let w = Rc::downgrade(&a);
        a.nav.connect_changed(move |_, i| {
            st.set_visible_child_name(TABS[i].0);
            if let Some(a) = w.upgrade() {
                a.header_for_tab();
            }
        });
        let w = Rc::downgrade(&a);
        a.win.header().set_on_back(move || {
            if let Some(a) = w.upgrade() {
                if a.nav.index() == 1 && a.lstack.visible_child_name().as_deref() == Some("detail") {
                    a.lstack.set_visible_child_name("list");
                    a.header_for_tab();
                } else {
                    a.win.close();
                }
            }
        });
        a.header_for_tab();
        a.load();
        a
    }

    fn header_for_tab(&self) {
        let h = self.win.header();
        h.set_title("About");
        h.set_subtitle(Some(if self.nav.index() == 0 { "This phone" } else { "Open source licenses" }));
    }

    fn show_count(&self) {
        let q = self.query.borrow();
        let es = self.entries.borrow();
        let n = es.iter().filter(|e| e.matches(&q)).count();
        let deb = es.iter().filter(|e| e.group == DEBIAN).count();
        self.count.set_text(&if q.is_empty() {
            format!("{} projects: {} of them Debian's packages", es.len(), deb)
        } else {
            format!("{n} of {}", es.len())
        });
    }

    /// the bundled list at once, Debian's packages after a worker reads them
    fn load(self: &Rc<Self>) {
        let mut note = String::new();
        let data = data_file();
        let extra = data.as_ref().and_then(|p| p.parent()).map(|d| d.join("debian"));
        let plugins = data.as_ref().and_then(|p| p.parent()).map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from(DATA_DIRS[0])).join("plugins");
        match data.map(|p| (std::fs::read_to_string(&p), p)) {
            Some((Ok(j), _)) => match parse_bundle(&j) {
                Ok((e, t)) => {
                    self.entries.replace(e);
                    self.texts.replace(t);
                }
                Err(e) => note = format!("licenses.json: {e}"),
            },
            Some((Err(e), p)) => note = format!("{}: {e}", p.display()),
            None => note = "pOSidian's own list of licenses isn't installed".into(),
        }
        // the plug-ins' (docs/plugins.md), after pOSidian's own
        for f in plugin_bundles(&plugins) {
            match std::fs::read_to_string(&f).map_err(|e| e.to_string()).and_then(|j| parse_bundle(&j)) {
                Ok((e, t)) => {
                    self.entries.borrow_mut().extend(e);
                    self.texts.borrow_mut().extend(t);
                }
                Err(e) => note = format!("{}: {e}", f.display()),
            }
        }
        self.refill();
        if note.is_empty() {
            self.show_count();
        } else {
            self.count.set_text(&note);
        }
        let w = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            if let Ok(deb) = gio::spawn_blocking(move || debian_entries(extra)).await
                && let Some(a) = w.upgrade()
            {
                a.entries.borrow_mut().extend(deb);
                a.refill();
                if note.is_empty() {
                    a.show_count();
                }
            }
        });
    }

    fn refill(&self) {
        let n = self.entries.borrow().len();
        let have = self.model.n_items() as usize;
        let add: Vec<String> = (have..n).map(|i| i.to_string()).collect();
        let add: Vec<&str> = add.iter().map(String::as_str).collect();
        self.model.splice(have as u32, 0, &add);
    }

    /// one entry's page: what it is, then its license texts
    fn open(&self, i: usize) {
        let Some(e) = self.entries.borrow().get(i).cloned() else { return };
        while let Some(c) = self.detail.first_child() {
            self.detail.remove(&c);
        }
        let (p, inner) = water::panel((10, 18, 12, 18), 6);
        if !e.version.is_empty() {
            inner.append(&value_row("Version", &e.version));
        }
        inner.append(&value_row("License", if e.license.is_empty() { "see its copyright file" } else { &e.license }));
        inner.append(&value_row("Part of", &e.group));
        if !e.url.is_empty() {
            inner.append(&value_row("Source", &e.url));
        }
        if !e.note.is_empty() {
            inner.append(&note(&e.note));
        }
        self.detail.append(&p);
        let texts = texts_of(&e, &self.texts.borrow());
        if texts.is_empty() && e.group != "Not open source" {
            let (p, inner) = water::panel((12, 18, 12, 18), 6);
            inner.append(&note("It ships no license text of its own; its license is named above."));
            self.detail.append(&p);
        }
        for (head, t) in texts {
            let (p, inner) = water::panel((10, 14, 12, 14), 6);
            inner.append(&frame::section(&head));
            let tv = gtk::TextView::new();
            tv.set_editable(false);
            tv.set_cursor_visible(false);
            tv.set_wrap_mode(gtk::WrapMode::WordChar);
            tv.add_css_class("text");
            tv.buffer().set_text(&t);
            inner.append(&tv);
            self.detail.append(&p);
        }
        let h = self.win.header();
        h.set_title(&e.name);
        h.set_subtitle(Some(&e.group));
        self.lstack.set_visible_child_name("detail");
    }
}

fn main() -> glib::ExitCode {
    app::run("org.titanpocket.about", Some("titan-about"), move |a| {
        let s = About::new(a);
        let win = s.win.clone();
        // the window keeps its state alive
        win.connect_destroy(move |_| {
            let _ = &s;
        });
        win
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn optional_entries_only_when_installed() {
        let j = r#"{"groups":[{"name":"Built from source","items":[{"name":"An emulator","license":"GPL-2.0","when":["titan-example"],"files":[]},{"name":"Linux","license":"GPL-2.0","files":[]}]},{"name":"Rust libraries","items":[{"name":"a","license":"MIT","note":"In titan-example.","users":[{"name":"titan-example","bins":["titan-example"]}],"files":[]},{"name":"b","license":"MIT","users":[{"name":"titan-ui","bins":[]},{"name":"titan-example","bins":["titan-example"]}],"files":[]}]}],"texts":{}}"#;
        let names = |inst: bool| -> Vec<(String, String)> {
            let f = move |b: &str| inst && b == "titan-example";
            parse_bundle_with(j, &f).unwrap().0.into_iter().map(|e| (e.name, e.note)).collect()
        };
        let without = names(false);
        assert_eq!(without.iter().map(|e| e.0.as_str()).collect::<Vec<_>>(), ["Linux", "b"]);
        assert_eq!(without[1].1, "In titan-ui.");
        let with = names(true);
        assert_eq!(with.iter().map(|e| e.0.as_str()).collect::<Vec<_>>(), ["An emulator", "Linux", "a", "b"]);
        assert_eq!(with[3].1, "In titan-ui, titan-example.");
    }

    #[test]
    fn os_release_and_meminfo() {
        let o = parse_os_release("NAME=\"pOSidian\"\nPRETTY_NAME=\"pOSidian (Debian 13)\"\nID=debian\n");
        assert_eq!(o["NAME"], "pOSidian");
        assert_eq!(o["PRETTY_NAME"], "pOSidian (Debian 13)");
        assert_eq!(meminfo("MemTotal:        5833228 kB\nMemFree: 1 kB\n", "MemTotal"), Some(5833228 * 1024));
        assert_eq!(meminfo("MemFree: 1 kB\n", "MemTotal"), None);
        assert_eq!(human_bytes(6 << 30), "6.0 GB");
        assert_eq!(human_bytes(812 << 20), "812 MB");
    }

    #[test]
    fn dpkg_and_copyright() {
        let st = "Package: a\nStatus: install ok installed\nVersion: 1.0\n\nPackage: b\nStatus: deinstall ok config-files\nVersion: 2\n\nPackage: c:arm64\nStatus: install ok installed\nVersion: 3\n";
        let m = parse_dpkg_status(st);
        assert_eq!(m.len(), 2);
        assert_eq!(m["a"], "1.0");
        assert!(m.contains_key("c:arm64"));
        let c = "Format: https://www.debian.org/doc/packaging-manuals/copyright-format/1.0/\n\nFiles: *\nLicense: LGPL-2.1+\n\nFiles: x\nLicense: MIT\n\nLicense: LGPL-2.1+\n On Debian systems...\n";
        assert_eq!(copyright_licenses(c), vec!["LGPL-2.1+", "MIT"]);
        assert_eq!(license_summary(&["A".into(), "B".into(), "C".into(), "D".into(), "E".into()]), "A, B, C and 2 more");
        assert_eq!(license_summary(&[]), "");
    }

    #[test]
    fn bundle() {
        let j = r#"{"groups":[{"name":"Rust libraries","items":[{"name":"serde","version":"1.0","license":"MIT OR Apache-2.0","files":[{"file":"LICENSE-MIT","text":"t1"}]},{"name":"x","version":"2","license":"Apache-2.0","files":[]}]},{"name":"pOSidian","items":[{"name":"apps","license":"GPL-2.0-or-later","common":["GPL-2"],"files":[]}]}],"texts":{"t1":"MIT text"}}"#;
        let (e, t) = parse_bundle(j).unwrap();
        assert_eq!(e.len(), 3);
        assert_eq!(e[0].files, vec![("LICENSE-MIT".to_string(), "t1".to_string())]);
        assert_eq!(e[2].common, vec!["GPL-2"]);
        assert_eq!(e[0].meta(), "1.0 · MIT OR Apache-2.0 · Rust libraries");
        assert!(e[0].matches("apache"));
        assert!(!e[0].matches("gpl"));
        let tx = texts_of(&e[0], &t);
        assert_eq!(tx, vec![("LICENSE-MIT".to_string(), "MIT text".to_string())]);
        assert_eq!(common_for("Apache-2.0 WITH LLVM-exception OR MIT"), vec!["Apache-2.0"]);
        assert!(parse_bundle("{}").is_err());
        assert_eq!(shorten("é".repeat(MAX_TEXT)).len() < MAX_TEXT + 64, true);
    }
}
