//! Home (Weston's `struct home`, ported call for call, the CPU look: docs/desktop.md, "Home
//! screen"): the status bar's room (the panel is our top bar, above), 12 px, the glance row (the
//! flip clock and the date; up to two glance pills on the right), 12 px, the apps four by three
//! a page straight on the wallpaper, 14 px. (There was a clear glass panel under the grid and a
//! hint bar under it, "Type a letter to open" and "Sym Settings"; both went 2026-11-21: glass
//! on glass, and a bar that looked like a search field and wasn't.) Tiles and pills are water
//! that dents under the finger; pages are faces of a cube turning on a spring; a letter opens
//! its app, Sym the Settings page. Everything at rest is drawn once into caches (Cairo); a
//! frame composites them on the GPU as textures (gpu.rs) and draws live, in small Cairo nodes,
//! only what the finger deforms, a card mid-flip and the page cube's sides. A layer surface on the top
//! layer, the whole screen, the keyboard while it shows; it fades in rising 60 px (260 ms).

use gtk::{
    cairo::{self, Context, Format, ImageSurface},
    gdk, gio, glib, graphene,
    prelude::*,
    subclass::prelude::*,
};
use std::{
    cell::{Cell, RefCell},
    f64::consts::PI,
    rc::Rc,
    time::Duration,
};

use crate::{
    config::{self, App},
    gpu::{self, Textures},
    draw::{self, FONT, baseline, font, keycap, rounded_rect, set_rgb_a, shadow, stop_rgb_a, svg_icon, text_draw, text_width},
    flip::{self, Geom},
    layer::{self, Edge, Keyboard, Layer},
    water::Water,
};

const TOP: f64 = crate::panel::PANEL_H as f64; // the panel
const DOTS_LINGER: f64 = 600.0; // ms the page dots stay after the pages stop
const DOTS_DROP: f64 = -0.5; // the dots' centre below the grid's bottom (-6.5 until 2026-11-23)
const COLS: usize = 4;
const ROWS: usize = 3;
const PER_PAGE: usize = COLS * ROWS;
const ANIM_MS: f64 = 260.0;
const SLOP: f64 = 12.0; // px a press may travel before it's a swipe
const SHADOW: f64 = 40.0; // room around a cached tile for its shadow
const ACCENT: u32 = 0xFFD24A;
const CUBE_EYE: f64 = 2.0;
const CUBE_FADE: f64 = 0.08; // the panel has cleared this far into a turn (of a page)
/// an app's icon on its tile, px
const ICON: f64 = 72.0;
const TILE_DEPTH: f64 = 22.0; // a tile stands this far out of the panel: its side shows turning
const TILE_LAYERS: usize = 14; // the side drawn as this many slices
const DROP_FLARE: f64 = 9.0; // the meniscus spreads this far onto the panel
const DROP_NECK: f64 = 5.0; // and draws in this much before the drop swells
/// the config's watch waits this long for a change to settle, and a busy Home this long to retry
const APPS_SETTLE_MS: u64 = 400;
const APPS_RETRY_MS: u64 = 1000;
const FLIP_GEOM: Geom = Geom { w: 104.0, h: 80.0, r: 14.0, font: 64.0 };

/// how the design draws an app; matched on the name's start or the command's file name
pub struct Style {
    pub matches: &'static str,
    pub label: &'static str,
    pub key: char,
    pub settings: bool,
    pub top: u32,
    pub bottom: u32,
    pub icon: &'static str,
}

macro_rules! style {
    ($m:expr, $l:expr, $k:expr, $s:expr, $t:expr, $b:expr, $i:expr) => {
        Style { matches: $m, label: $l, key: $k, settings: $s != 0, top: $t, bottom: $b, icon: $i }
    };
}

pub const STYLES: &[Style] = &[
    style!("camera|titan-camera-gui", "Camera", 'c', 0, 0x5B6B82, 0x2E3A4E, "M4 8h3l2-3h6l2 3h3v11H4zM15.5 13a3.5 3.5 0 1 1-7 0a3.5 3.5 0 0 1 7 0z"),
    style!("photos|titan-gallery", "Photos", 'p', 0, 0xFFB347, 0xFF6F61, "M3 7a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2v10a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2zM4 18l5-5 4 4 3-3 4 4"),
    style!("radio|titan-radio-gui", "Radio", 'r', 0, 0xFF7AB6, 0xC2337A, "M3 10a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2zM7 8l10-5M15 12.5h3M15 15.5h3M11.5 14a2.5 2.5 0 1 1-5 0a2.5 2.5 0 0 1 5 0z"),
    style!("music|titan-music", "Music", 'q', 0, 0xFF5C8A, 0xB0185A, "M9 18V6l11-2v12M9 18a3 3 0 1 1-6 0a3 3 0 0 1 6 0zM20 16a3 3 0 1 1-6 0a3 3 0 0 1 6 0z"),
    style!("clock|titan-clock", "Clock", '0', 0, 0xFFB45C, 0xD9662A, "M12 21a8 8 0 1 0 0-16a8 8 0 0 0 0 16zM12 9v4l2.5 2M4 6l3-3M20 6l-3-3"),
    style!("muse", "Muse", 'm', 0, 0x9B7BFF, 0x5A3FD6, "M4 5h16v11H9l-5 4z"),
    style!("messages|titan-messages", "Messages", 'e', 0, 0x5BE08A, 0x1E9E5A, "M4 6a2 2 0 0 1 2-2h12a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2h-7l-5 4v-4H6a2 2 0 0 1-2-2zM8 9h8M8 12h5"),
    style!("mail|titan-mail", "Mail", 'h', 0, 0x5AA9FF, 0x2A5BD7, "M3 6h18v12H3zM3 7l9 6 9-6"),
    style!("notes|titan-notes", "Notes", '3', 0, 0xFFD54F, 0xE89A00, "M6 3h9l4 4v14H6zM15 3v4h4M9 11h7M9 14h7M9 17h4"),
    style!("web|titan-web|chromium|titan-chromium", "Web", 'w', 0, 0x4FC3FF, 0x1F6FE0, "M21 12a9 9 0 1 1-18 0a9 9 0 0 1 18 0zM3 12h18M12 3c3 3 3 15 0 18M12 3c-3 3-3 15 0 18"),
    style!("terminal|foot|weston-terminal", "Terminal", 't', 0, 0x3B4250, 0x14181F, "M3 6a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2v12a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2zM7 9l3 3-3 3M12 15h5"),
    style!("remote|titan-remote", "Remote", 'i', 0, 0xFF8A5B, 0xD9472B, "M8 4a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2v16a2 2 0 0 1-2 2h-4a2 2 0 0 1-2-2zM10.5 12h3M10.5 15h3M10.5 18h3M12 7v.01"),
    style!("thunderbird|titan-thunderbird", "Thunderbird", '1', 0, 0x6A8CFF, 0x2B3FA8, "M3 7h13v10H3zM3 8l6.5 4.5L16 8M18 9l3 3-3 3M21 12h-5"),
    style!("nfc|titan-nfc-gui", "NFC", 'n', 0, 0x44E0C0, 0x128F7E, "M4 17V7l7 10V7M15 8.5a6 6 0 0 1 0 7M18 6a10 10 0 0 1 0 12"),
    style!("location|titan-location-gui", "Location", 'l', 0, 0x7BE07B, 0x2E9E4F, "M12 21s7-6.5 7-12a7 7 0 0 0-14 0c0 5.5 7 12 7 12zM14.5 9a2.5 2.5 0 1 1-5 0a2.5 2.5 0 0 1 5 0z"),
    style!("compass|titan-compass", "Compass", 'o', 0, 0x5AD1E0, 0x1E7FA8, "M21 12a9 9 0 1 1-18 0a9 9 0 0 1 18 0zM12 5.5l2.6 6.5-2.6 6.5-2.6-6.5zM9.4 12h5.2"),
    style!("calendar|titan-calendar", "Calendar", 'y', 0, 0xFF8E8E, 0xD6455A, "M4 6.5a2 2 0 0 1 2-2h12a2 2 0 0 1 2 2V19a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2zM4 10h16M8.5 3v3M15.5 3v3M8 14h2M14 14h2M8 17.5h2"),
    style!("maps|titan-maps", "Maps", 'g', 0, 0x6CCB8F, 0x247A8C, "M3 6.5l6-2.5 6 2.5 6-2.5v13l-6 2.5-6-2.5-6 2.5zM9 4v13M15 6.5v13"),
    style!("maze|titan-maze", "Maze", 'a', 0, 0xB6E05A, 0x5E9A1F, "M4 4h16v16H4zM9 4v6M4 15h6M14 9v11M14 9h3M6.5 6.5v.01M17.5 17v.01"),
    style!("recorder|titan-recorder", "Recorder", 'v', 0, 0xFF8A7A, 0xD6453A, "M9 5a3 3 0 0 1 6 0v6a3 3 0 0 1-6 0zM5.5 11a6.5 6.5 0 0 0 13 0M12 17.5V21M8.5 21h7"),
    style!("sound|titan-mixer", "Sound", 's', 1, 0xFF6B8B, 0xD12E5A, "M4 9h4l5-4v14l-5-4H4zM17 9a4 4 0 0 1 0 6M19.5 6.5a8 8 0 0 1 0 11"),
    style!("display|titan-wallpaper", "Display", 'd', 1, 0xFFD54A, 0xE89B12, "M16 12a4 4 0 1 1-8 0a4 4 0 0 1 8 0zM12 2.5v2M12 19.5v2M2.5 12h2M19.5 12h2M5.3 5.3l1.4 1.4M17.3 17.3l1.4 1.4M5.3 18.7l1.4-1.4M17.3 6.7l1.4-1.4"),
    style!("wi-fi|wifi|titan-wifi-gui", "Wi-Fi", 'f', 1, 0x4FD1FF, 0x1A8CC7, "M2 9a15 15 0 0 1 20 0M5 12.5a10 10 0 0 1 14 0M8.5 16a5 5 0 0 1 7 0M12 19.5v.01"),
    style!("accounts|titan-accounts", "Accounts", '2', 1, 0x8FA2FF, 0x4B57C9, "M15 8a3 3 0 1 1-6 0a3 3 0 0 1 6 0zM6.5 18a5.5 5.5 0 0 1 11 0M4 4h16v16H4z"),
    style!("bluetooth|titan-bluetooth", "Bluetooth", 'j', 1, 0x6FA0FF, 0x2F4FD6, "M7 7l10 10-5 4V3l5 4L7 17"),
    style!("time zone|timezone|titan-timezone", "Time zone", 'z', 1, 0x9AA7FF, 0x4F5BD5, "M21 12a9 9 0 1 1-18 0a9 9 0 0 1 18 0zM12 7v5l3 2"),
    style!("screen lock|titan-lock-settings", "Screen lock", '4', 1, 0xF2C94C, 0xB07A16, "M6 11h12v10H6zM8.5 11V7.5a3.5 3.5 0 0 1 7 0V11M12 15v2"),
    style!("vpn|titan-vpn", "VPN", 'x', 1, 0x6FA8FF, 0x2F5BD6, "M12 3l7 2.8v5.4c0 4.6-3 8-7 9.8c-4-1.8-7-5.2-7-9.8V5.8zM12 10v4"),
    style!("battery|titan-battery-gui", "Battery", 'b', 1, 0x8BE36A, 0x3F9E2E, "M3 8a2 2 0 0 1 2-2h12a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2zM21 10v4M7 9.5v5M10.5 9.5v5"),
    style!("usb drive|titan-storage-gui", "USB drive", 'u', 1, 0x7FD0A8, 0x2E8F64, "M7 10h10v9a2 2 0 0 1-2 2H9a2 2 0 0 1-2-2zM9 10V3h6v7M11 5.5v.01M13 5.5v.01"),
    style!("input|keyboard|titan-input", "Input", 'k', 1, 0x8E9AAE, 0x4A5466, "M3 7h18v10H3zM6 10h1M9 10h1M12 10h1M15 10h1M18 10h0M7 14h10"),
];

/// the tile that opens the Settings page
const SETTINGS_STYLE: Style = style!(
    "",
    "Settings",
    ',',
    0,
    0xA0A8B8,
    0x5E6678,
    "M15 12a3 3 0 1 1-6 0a3 3 0 0 1 6 0zM12 3v3M12 18v3M3 12h3M18 12h3M5.6 5.6l2.1 2.1M16.3 16.3l2.1 2.1M5.6 18.4l2.1-2.1M16.3 7.7l2.1-2.1"
);

/// home-wallpaper: CSS-style layers, drawn bottom first: (rx, ry, cx, cy, colour, stop)
struct Wall {
    name: &'static str,
    angle: f64,
    lin: [u32; 3],
    mid: f64,
    radial: [(f64, f64, f64, f64, u32, f64); 3],
}

const WALLS: &[Wall] = &[
    Wall { name: "aurora", angle: 160.0, lin: [0x10204A, 0x1B3F8F, 0x23125C], mid: 0.5, radial: [(1.2, 0.8, 0.1, 0.0, 0x2BD9C3, 0.55), (0.9, 0.7, 1.0, 0.2, 0x7B5CFF, 0.60), (1.1, 0.9, 0.6, 1.0, 0xFF6FA8, 0.60)] },
    Wall { name: "lagoon", angle: 180.0, lin: [0x0B3B5C, 0x0E6A8F, 0x0B2F4A], mid: 0.6, radial: [(1.0, 0.7, 0.0, 1.0, 0x00C2D1, 0.60), (0.9, 0.8, 1.0, 0.0, 0x6EE7B7, 0.55), (0.8, 0.6, 0.7, 0.7, 0x2563EB, 0.70)] },
    Wall { name: "dusk", angle: 180.0, lin: [0x3A1C5E, 0x6B2A6E, 0x24123F], mid: 0.55, radial: [(1.1, 0.7, 0.5, 0.0, 0xFFB36B, 0.60), (0.9, 0.8, 0.0, 0.8, 0xFF5E7E, 0.60), (0.9, 0.8, 1.0, 0.9, 0x6D4AFF, 0.60)] },
];

fn paint_wall_style(cr: &Context, ws: &Wall, w: f64, hh: f64) {
    let a = ws.angle * PI / 180.0;
    let (dx, dy) = (a.sin(), -a.cos());
    let len = (w * dx).abs() + (hh * dy).abs();
    let p = cairo::LinearGradient::new(w / 2.0 - dx * len / 2.0, hh / 2.0 - dy * len / 2.0, w / 2.0 + dx * len / 2.0, hh / 2.0 + dy * len / 2.0);
    stop_rgb_a(&p, 0.0, ws.lin[0], 1.0);
    stop_rgb_a(&p, ws.mid, ws.lin[1], 1.0);
    stop_rgb_a(&p, 1.0, ws.lin[2], 1.0);
    let _ = cr.set_source(&p);
    let _ = cr.paint();
    for r in ws.radial.iter().rev() {
        // an ellipse: a unit circle under a scaling pattern matrix
        let p = cairo::RadialGradient::new(0.0, 0.0, 0.0, 0.0, 0.0, 1.0);
        stop_rgb_a(&p, 0.0, r.4, 1.0);
        stop_rgb_a(&p, r.5, r.4, 0.0);
        let mut m = cairo::Matrix::identity();
        m.scale(1.0 / (r.0 * w), 1.0 / (r.1 * hh));
        m.translate(-r.2 * w, -r.3 * hh);
        p.set_matrix(m);
        let _ = cr.set_source(&p);
        let _ = cr.paint();
    }
}

/// one of Home's wallpapers by name (`[shell] home-wallpaper`); false if there's none of that name
pub fn paint_named_wall(cr: &Context, name: &str, w: f64, hh: f64) -> bool {
    let Some(ws) = WALLS.iter().find(|s| s.name.eq_ignore_ascii_case(name)) else { return false };
    paint_wall_style(cr, ws, w, hh);
    true
}

/// Home's wallpaper (`[shell] home-wallpaper`, its name lower case): one of WALLS, or "image" (the
/// background-image scaled to cover, else the background-color)
pub fn paint_home_wall(cr: &Context, name: &str, w: f64, h: f64) {
    cr.set_source_rgb(0.06, 0.10, 0.20);
    let _ = cr.paint();
    let image = if name == "image" { config::shell_key("background-image") } else { None };
    if let Some(img) = image.and_then(|p| draw::load_image(&p)) {
        paint_cover(cr, &img, w, h);
    } else if name == "image" {
        // background-color, without an image
        let c = config::shell_key("background-color").and_then(|c| u32::from_str_radix(c.trim_start_matches("0x"), 16).ok()).unwrap_or(0x10204A);
        set_rgb_a(cr, c & 0xFFFFFF, 1.0);
        let _ = cr.paint();
    } else {
        paint_wall_style(cr, WALLS.iter().find(|s| s.name == name).unwrap_or(&WALLS[0]), w, h);
    }
}

/// what water sees of `src` (w x h), CSS's backdrop-filter: blur(4px) (at half size)
/// saturate(210%) brightness(1.14) contrast(1.06)
fn frost(src: &ImageSurface, w: f64, h: f64) -> ImageSurface {
    let (sw, sh) = ((w / 2.0) as i32 + 1, (h / 2.0) as i32 + 1);
    let mut small = ImageSurface::create(Format::Rgb24, sw, sh).unwrap();
    {
        let cr = Context::new(&small).unwrap();
        cr.scale(sw as f64 / w, sh as f64 / h);
        let _ = cr.set_source_surface(src, 0.0, 0.0);
        cr.source().set_filter(cairo::Filter::Good);
        let _ = cr.paint();
    }
    small.flush();
    let stride = small.stride() as usize;
    if let Ok(mut px) = small.data() {
        draw::box_blur(&mut px, sw as usize, sh as usize, stride, 4, draw::blur_radius(4.0 / 2.0), 3);
        for y in 0..sh as usize {
            for x in 0..sw as usize {
                let p = &mut px[y * stride + x * 4..y * stride + x * 4 + 4]; // B G R x
                let l = 0.0722 * p[0] as f64 + 0.7152 * p[1] as f64 + 0.2126 * p[2] as f64;
                for k in 0..3 {
                    let mut c = (l + (p[k] as f64 - l) * 2.1) * 1.14;
                    c = (c - 127.5) * 1.06 + 127.5;
                    p[k] = c.clamp(0.0, 255.0) as u8;
                }
            }
        }
    }
    small.mark_dirty();
    let out = surface(Format::Rgb24, w, h);
    {
        let cr = Context::new(&out).unwrap();
        cr.scale(w / sw as f64, h / sh as f64);
        let _ = cr.set_source_surface(&small, 0.0, 0.0);
        cr.source().set_filter(cairo::Filter::Bilinear);
        cr.source().set_extend(cairo::Extend::Pad);
        let _ = cr.paint();
    }
    out
}

/// an image scaled to cover w x h, centred
pub fn paint_cover(cr: &Context, img: &ImageSurface, w: f64, h: f64) {
    let (iw, ih) = (img.width() as f64, img.height() as f64);
    let s = (w / iw).max(h / ih);
    cr.save().ok();
    cr.translate((w - iw * s) / 2.0, (h - ih * s) / 2.0);
    cr.scale(s, s);
    let _ = cr.set_source_surface(img, 0.0, 0.0);
    cr.source().set_filter(cairo::Filter::Good);
    let _ = cr.paint();
    cr.restore().ok();
}

fn style_of(app: &App) -> Option<&'static Style> {
    let name = app.name.to_lowercase();
    let c = app.command.trim_start();
    let first = c.split([' ', '\t']).next().unwrap_or("");
    let id = first.rsplit('/').next().unwrap_or(first);
    STYLES.iter().find(|st| st.matches.split('|').any(|tok| !tok.is_empty() && (name.starts_with(tok) || id == tok)))
}

fn style_rank(st: Option<&'static Style>) -> usize {
    st.and_then(|s| STYLES.iter().position(|x| std::ptr::eq(x, s))).unwrap_or(STYLES.len())
}

struct Tile {
    app: Option<usize>,
    style: Option<&'static Style>,
    label: String,
    key: char,
    page: usize,
    slot: usize,
    icon: Option<ImageSurface>,
    cache: Option<ImageSurface>,
    content: Option<ImageSurface>,
    wt: Water,
    /// drawn this far from its slot, easing to it (moved by a rearrange)
    off: (f64, f64),
}

/// a tile lifted by a hold: it follows the finger (grabbed at `grab` from its top left), the
/// others make room; held at the panel's edge, the page turns
struct Moving {
    tile: usize,
    grab: (f64, f64),
    at: (f64, f64),
    /// at an edge: which (-1, 1) and since when
    edge: Option<(i64, f64)>,
}

const HOLD_MS: u64 = 500; // a still press this long lifts a tile to move it
const HOLD_SLOP: f64 = 24.0; // px a held finger may wander (a shaky hand)
const LIFT: f64 = 1.08; // a lifted tile is this much bigger
const EDGE: f64 = 44.0; // px from the panel's side where a held tile turns the page
const EDGE_MS: f64 = 650.0;

/// the apps' order on Home, by ID, one a line: TITAN_SHELL_ORDER, else
/// $XDG_CONFIG_HOME/titan-home-order (~/.config)
fn order_path() -> std::path::PathBuf {
    if let Ok(p) = std::env::var("TITAN_SHELL_ORDER") {
        return p.into();
    }
    std::env::var("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".config"))
        .join("titan-home-order")
}

fn load_order() -> std::collections::HashMap<String, usize> {
    std::fs::read_to_string(order_path()).unwrap_or_default().lines().map(str::trim).filter(|l| !l.is_empty()).enumerate().map(|(i, l)| (l.to_string(), i)).collect()
}

#[derive(Default)]
struct Pill {
    text: String,
    label: String,
    /// the app a tap opens (an index into the apps)
    open: Option<usize>,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    cache: Option<ImageSurface>,
    wt: Water,
}

const LAUNCH_SCALE: f64 = 1.8; // an opening app's tile hovers this much bigger, mid-screen
const LAUNCH_FLOAT_MS: f64 = 380.0; // its float there (titan-comp's expand waits for it)
const LAUNCH_BACK_MS: f64 = 300.0; // given up on: back into its slot
const LAUNCH_GIVE_UP_MS: f64 = 10_000.0;
const LAUNCH_MAPPED_MS: f64 = 1500.0; // drawn but never expanded (an older titan-comp): Home goes

/// an app opening from its tile: the tile floats up to the middle, enlarged, and hovers until
/// titan-comp has grown the app's window out of it (launch.rs there)
struct Launching {
    tile: usize,
    img: ImageSurface,
    /// titan-comp turns the card now (`flipping`): the lifted tile isn't drawn
    flipped: bool,
    /// the tile's top left in its slot
    from: (f64, f64),
    start: f64,
    /// floating back (given up), since
    back: Option<f64>,
    /// the app's first frame came (`mapped`), at
    mapped_at: Option<f64>,
    /// Home dimmed behind it (not when it floats home from an app's close: Home wasn't then)
    dim: bool,
}

const TRANS_MS: f64 = 400.0; // the unlock transition (800 until 2026-11-15: it felt drawn out)
const TRANS_LAND: f64 = 0.8; // of it: the cards land, then squash

/// the lock screen as it was when it unlocked (lock.rs): its background without the cards,
/// where its cards were and how big
pub struct Trans {
    back: ImageSurface,
    from: [(f64, f64); 2],
    geom: Geom,
    start: f64,
    base: Option<ImageSurface>,
}

fn smooth(a: f64, b: f64, t: f64) -> f64 {
    let t = ((t - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn now_ms() -> f64 {
    glib::monotonic_time() as f64 / 1000.0
}

fn surface(fmt: Format, w: f64, h: f64) -> ImageSurface {
    ImageSurface::create(fmt, w.ceil().max(1.0) as i32, h.ceil().max(1.0) as i32).unwrap()
}

pub struct Home {
    apps: Vec<App>,
    width: f64,
    height: f64,
    pub progress: f64,
    anim_from: f64,
    anim_to: f64,
    anim_start: f64,
    animating: bool,
    wall_name: String,
    wall: Option<ImageSurface>,
    wall_water: Option<ImageSurface>,
    /// a tile held and being moved (hold to rearrange)
    moving: Option<Moving>,
    /// apps closing back into their tiles (titan-comp's close.rs): (its serial, the tile, since)
    /// The tile is hidden until the app lands in it
    docking: Vec<(u32, usize, f64)>,
    layer: Option<ImageSurface>,
    back: Option<ImageSurface>,
    clock_surf: Option<ImageSurface>,
    clock_ok: bool,
    clock_text: String,
    layer_ok: bool,
    tiles_ok: bool,
    pills_ok: bool,
    tiles: Vec<Tile>,
    npages: usize,
    settings_page: Option<usize>,
    pills: Vec<Pill>,
    grid_x: f64,
    grid_y: f64,
    grid_w: f64,
    grid_h: f64,
    cell_w: f64,
    cell_h: f64,
    glance_bottom: f64,
    scroll: f64,
    scroll_v: f64,
    /// the page dots' opacity (0-1): up while a swipe turns the pages, gone at rest
    dots: f64,
    /// when the pages last moved (ms): the dots linger DOTS_LINGER after
    dots_at: f64,
    page: usize,
    press: Option<usize>,
    press_pill: Option<usize>,
    swiping: bool,
    x0: f64,
    y0: f64,
    scroll0: f64,
    last_x: f64,
    last_y: f64,
    last_t: f64,
    swipe_v: f64,
    shown: [String; 2],
    old: [String; 2],
    flip_start: [f64; 2],
    card: [Option<ImageSurface>; 2],
    card_x: [f64; 2],
    card_y: f64,
    clock_ticks: u32,
    /// the clock's date without the cards' shadows (the unlock transition's)
    clock_date: Option<ImageSurface>,
    /// unlocking: the lock screen's clock falling into this one (unlock_transition)
    trans: Option<Trans>,
    /// an app opening from its tile (the launch transition)
    launching: Option<Launching>,
    /// the pills apps posted (glance.rs)
    pub posted: Option<crate::glance::Shared>,
}

impl Home {
    fn new() -> Home {
        let mut h = Home {
            apps: config::apps(),
            width: 0.0,
            height: 0.0,
            progress: 0.0,
            anim_from: 0.0,
            anim_to: 0.0,
            anim_start: 0.0,
            animating: false,
            wall_name: String::new(),
            wall: None,
            wall_water: None,
            moving: None,
            docking: Vec::new(),
            layer: None,
            back: None,
            clock_surf: None,
            clock_ok: false,
            clock_text: String::new(),
            layer_ok: false,
            tiles_ok: false,
            pills_ok: false,
            tiles: Vec::new(),
            npages: 1,
            settings_page: None,
            pills: Vec::new(),
            grid_x: 0.0,
            grid_y: 0.0,
            grid_w: 0.0,
            grid_h: 0.0,
            cell_w: 0.0,
            cell_h: 0.0,
            glance_bottom: 0.0,
            scroll: 0.0,
            scroll_v: 0.0,
            dots: 0.0,
            dots_at: 0.0,
            page: 0,
            press: None,
            press_pill: None,
            swiping: false,
            x0: 0.0,
            y0: 0.0,
            scroll0: 0.0,
            last_x: 0.0,
            last_y: 0.0,
            last_t: 0.0,
            swipe_v: 0.0,
            shown: [String::new(), String::new()],
            old: [String::new(), String::new()],
            flip_start: [0.0; 2],
            card: [None, None],
            card_x: [0.0; 2],
            card_y: 0.0,
            clock_ticks: 0,
            clock_date: None,
            trans: None,
            launching: None,
            posted: None,
        };
        h.read_config();
        h.build_tiles();
        h
    }

    // ---- the wallpaper ----

    /// The apps from the config again: the tiles built anew if they changed (whether they did).
    /// Only while nothing holds a tile's or an app's index (busy()).
    fn set_apps(&mut self, apps: Vec<App>) -> bool {
        if apps == self.apps {
            return false;
        }
        self.apps = apps;
        self.build_tiles();
        self.tiles_ok = false;
        self.pills_ok = false;
        self.read_glance(); // the pills' apps are indices too
        true
    }

    /// a tile or an app is held by index: a press, a move, a launch, a dock, the unlock
    fn busy(&self) -> bool {
        self.press.is_some() || self.press_pill.is_some() || self.moving.is_some() || self.swiping || self.launching.is_some() || self.trans.is_some() || !self.docking.is_empty()
    }

    fn read_config(&mut self) {
        self.wall_name = config::shell_key("home-wallpaper").unwrap_or_else(|| "aurora".into()).to_lowercase();
    }

    /// the wallpaper at the output size (scaled to cover), and a copy as the water sees it
    fn load_wallpaper(&mut self) {
        if let Some(w) = &self.wall
            && w.width() as f64 == self.width
            && w.height() as f64 == self.height
        {
            return;
        }
        let (w, h) = (self.width, self.height);
        let wall = surface(Format::Rgb24, w, h);
        paint_home_wall(&Context::new(&wall).unwrap(), &self.wall_name, w, h);
        // the water's view of it (the pills', the hint bar's)
        let ww = frost(&wall, w, h);
        self.wall = Some(wall);
        self.wall_water = Some(ww);
    }

    // ---- the apps ----

    /// order the apps the way the design does: its apps first in its order, then the others in
    /// config order, then a Settings tile, then the Settings page
    fn build_tiles(&mut self) {
        let mut main_t: Vec<Tile> = Vec::new();
        let mut set_t: Vec<Tile> = Vec::new();
        for (i, a) in self.apps.iter().enumerate() {
            let st = style_of(a);
            let is_settings = if a.settings >= 0 { a.settings != 0 } else { st.is_some_and(|s| s.settings) };
            let icon = if st.is_none() { a.icon.as_deref().and_then(draw::load_image) } else { None };
            let t = Tile {
                app: Some(i),
                style: st,
                label: st.map_or(a.name.clone(), |s| s.label.to_string()),
                key: st.map_or('\0', |s| s.key),
                page: 0,
                slot: 0,
                icon,
                cache: None,
                content: None,
                wt: Water::default(),
                off: (0.0, 0.0),
            };
            if is_settings { set_t.push(t) } else { main_t.push(t) }
        }
        // stable sorts by the design's order, then the order the user set (apps not in it after)
        main_t.sort_by_key(|t| style_rank(t.style));
        set_t.sort_by_key(|t| style_rank(t.style));
        let saved = load_order();
        if !saved.is_empty() {
            let at = |t: &Tile| t.app.and_then(|a| saved.get(&app_id_of(&self.apps[a])).copied()).unwrap_or(usize::MAX);
            main_t.sort_by_key(at);
            set_t.sort_by_key(at);
        }
        let mut used = [false; 128];
        for t in main_t.iter().chain(set_t.iter()) {
            if t.key != '\0' {
                used[t.key as usize] = true;
            }
        }
        // apps the design doesn't know: the first free letter of the name
        for t in main_t.iter_mut() {
            if t.key != '\0' {
                continue;
            }
            for c in t.label.chars() {
                let k = c.to_ascii_lowercase();
                if k.is_ascii_lowercase() && !used[k as usize] {
                    t.key = k;
                    used[k as usize] = true;
                    break;
                }
            }
        }
        let (mut slot, mut page) = (0, 0);
        self.tiles.clear();
        for mut t in main_t {
            t.page = page;
            t.slot = slot;
            self.tiles.push(t);
            slot += 1;
            if slot == PER_PAGE {
                slot = 0;
                page += 1;
            }
        }
        self.settings_page = None;
        if !set_t.is_empty() {
            self.tiles.push(Tile {
                app: None,
                style: Some(&SETTINGS_STYLE),
                label: SETTINGS_STYLE.label.into(),
                key: SETTINGS_STYLE.key,
                page,
                slot,
                icon: None,
                cache: None,
                content: None,
                wt: Water::default(),
                off: (0.0, 0.0),
            });
            let sp = page + 1;
            self.settings_page = Some(sp);
            for (i, mut t) in set_t.into_iter().enumerate() {
                t.page = sp + i / PER_PAGE;
                t.slot = i % PER_PAGE;
                self.tiles.push(t);
            }
        }
        self.npages = self.tiles.last().map_or(1, |t| t.page + 1);
        if self.page >= self.npages {
            self.page = 0;
        }
    }

    fn tile_pos(&self, t: &Tile) -> (f64, f64) {
        (
            self.grid_x + 13.0 + (t.slot % COLS) as f64 * (self.cell_w + 10.0) + t.page as f64 * self.grid_w + self.scroll,
            self.grid_y + 13.0 + (t.slot / COLS) as f64 * (self.cell_h + 10.0),
        )
    }

    // ---- the cube ----

    /// a face point s px from the face's middle, turned phi: x from the cube's middle (in
    /// perspective) and the scale there
    fn cube_project(half: f64, s: f64, phi: f64) -> (f64, f64) {
        Self::cube_project_at(half, s, 0.0, phi)
    }

    /// the same, e px off the face along its normal (toward the eye at rest; the tiles stand
    /// out of the face, their tops at e = TILE_DEPTH while turning)
    fn cube_project_at(half: f64, s: f64, e: f64, phi: f64) -> (f64, f64) {
        let eye = CUBE_EYE * 2.0 * half;
        let z = half - (half + e) * phi.cos() + s * phi.sin();
        let k = eye / (eye + z);
        (((half + e) * phi.sin() + s * phi.cos()) * k, k)
    }

    /// a hanging drop's side: how far out of the tile's outline it is (px) u of the way from
    /// the panel (0) to the tile's face (1): the meniscus spread on the panel (flare px), a
    /// neck, the body swelling back to the outline and rounding into the face
    fn drop_profile(u: f64, flare: f64) -> f64 {
        let smooth = |a: f64, b: f64, t: f64| {
            let t = t.clamp(0.0, 1.0);
            a + (b - a) * t * t * (3.0 - 2.0 * t)
        };
        if u < 0.35 {
            smooth(flare, -DROP_NECK, u / 0.35)
        } else if u < 0.82 {
            smooth(-DROP_NECK, 0.0, (u - 0.35) / 0.47)
        } else {
            0.0
        }
    }

    fn cube_fit(&self) -> f64 {
        let half = self.grid_w / 2.0;
        let pos = -self.scroll / self.grid_w;
        let f = pos - pos.floor();
        let (a, b) = (-f * PI / 2.0, (1.0 - f) * PI / 2.0);
        let (xl, _) = Self::cube_project(half, -half, a);
        let (xr, _) = Self::cube_project(half, half, b);
        let (_, kn) = Self::cube_project(half, half, a);
        1f64.min((half / xl.abs().max(xr.abs())).min(1.0 / kn))
    }

    /// the tile's box on the turning cube, e px off its face, and how lit its face is; None:
    /// out of view
    fn tile_cube(&self, t: &Tile, fit: f64, e: f64) -> Option<(f64, f64, f64, f64, f64)> {
        let half = self.grid_w / 2.0;
        let cx = self.grid_x + half;
        let cy = self.grid_y + self.grid_h / 2.0;
        let phi = (t.page as f64 + self.scroll / self.grid_w) * PI / 2.0;
        let left = 13.0 + (t.slot % COLS) as f64 * (self.cell_w + 10.0) - half;
        let top = self.grid_y + 13.0 + (t.slot / COLS) as f64 * (self.cell_h + 10.0);
        if phi.abs() >= PI / 2.0 - 0.01 {
            return None;
        }
        let (xl, _) = Self::cube_project_at(half, left, e, phi);
        let (xr, _) = Self::cube_project_at(half, left + self.cell_w, e, phi);
        let (_, km) = Self::cube_project_at(half, left + self.cell_w / 2.0, e, phi);
        let w = fit * (xr - xl);
        (w >= 0.5).then_some((cx + fit * xl, cy + fit * km * (top - cy), w, fit * km * self.cell_h, 0.3 + 0.7 * phi.cos()))
    }

    fn cube_turning(&self) -> bool {
        let pos = -self.scroll / self.grid_w;
        self.grid_w > 0.0 && (pos - pos.round()).abs() > 0.001
    }

    // ---- tiles and pills ----

    /// a tile with its top left at (x, y): clear water on the clear panel (the wallpaper itself
    /// seen through both, no frosted copy baked in), and floating in it the content
    fn draw_tile(&mut self, i: usize, cr: &Context, x: f64, y: f64) {
        let (w, hh) = (self.cell_w, self.cell_h);
        let t = &mut self.tiles[i];
        t.wt.fit(w, hh, 22.0);
        t.wt.shadow_outside = true;
        t.wt.quiet_shine = true;
        t.wt.draw_clear(cr, x, y, 0.0);
        let (dx, dy, sc) = t.wt.drift();
        if let Some(c) = &t.content {
            // what floats in the water drifts away from a dent and squeezes
            let _ = cr.save();
            cr.translate(x + w / 2.0 + dx, y + hh / 2.0 + dy);
            cr.scale(sc, sc);
            cr.translate(-w / 2.0 - SHADOW, -hh / 2.0 - SHADOW);
            let _ = cr.set_source_surface(c, 0.0, 0.0);
            let _ = cr.paint();
            let _ = cr.restore();
        }
    }

    /// the icon, the name and the key cap, at rest, top left of the tile at (x, y)
    fn draw_tile_content(&self, t: &Tile, cr: &Context, x: f64, y: f64) {
        let (w, hh) = (self.cell_w, self.cell_h);
        let key = t.key.to_ascii_uppercase().to_string();
        font(cr, FONT, true, 16.0);
        let lh = cr.font_extents().unwrap().height();
        // the icon ICON px (was 46: most of the tile was empty glass), the design's shapes
        // scaled with it
        let s = ICON / 46.0;
        let top = y + (hh - (ICON + 10.0 + lh)) / 2.0;
        let (ix, iy) = (x + (w - ICON) / 2.0, top);
        let r = 14.0 * s;
        let (c0, c1) = t.style.map_or((0x7A8597, 0x454E5E), |s| (s.top, s.bottom));
        let _ = cr.save();
        shadow(cr, ix, iy, ICON, ICON, r, 3.0 * s, 8.0 * s, 0.28);
        rounded_rect(cr, ix, iy, ICON, ICON, r);
        let g = cairo::LinearGradient::new(0.0, iy, 0.0, iy + ICON);
        stop_rgb_a(&g, 0.0, c0, 1.0);
        stop_rgb_a(&g, 1.0, c1, 1.0);
        let _ = cr.set_source(&g);
        let _ = cr.fill();
        let _ = cr.save();
        rounded_rect(cr, ix, iy, ICON, ICON, r);
        cr.clip();
        // inset 0 -6px 10px rgba(0,0,0,.18): a shade along the bottom
        let g = cairo::LinearGradient::new(0.0, iy + ICON - 18.0 * s, 0.0, iy + ICON);
        g.add_color_stop_rgba(0.0, 0.0, 0.0, 0.0, 0.0);
        g.add_color_stop_rgba(1.0, 0.0, 0.0, 0.0, 0.18);
        let _ = cr.set_source(&g);
        let _ = cr.paint();
        // wet: a small shine up left
        let (gx, gy) = (ix + 13.0 * s, iy + 11.0 * s);
        let g = cairo::RadialGradient::new(gx, gy, 0.0, gx, gy, 11.0 * s);
        g.add_color_stop_rgba(0.0, 1.0, 1.0, 1.0, 0.45);
        g.add_color_stop_rgba(1.0, 1.0, 1.0, 1.0, 0.0);
        let _ = cr.set_source(&g);
        let _ = cr.paint();
        let _ = cr.restore();
        draw::inset(cr, ix, iy, ICON, ICON, r, 1.0, 0.6);
        if let Some(st) = t.style {
            cr.set_source_rgb(1.0, 1.0, 1.0);
            svg_icon(cr, st.icon, ix + 10.0 * s, iy + 10.0 * s, 26.0 * s, 2.0 * s.sqrt());
        } else if let Some(icon) = &t.icon {
            draw::draw_icon(cr, icon, ix + ICON / 2.0, iy + ICON / 2.0, 30.0 * s, 1.0);
        }
        let _ = cr.restore();

        font(cr, FONT, true, 16.0);
        text_draw(cr, &t.label, x + (w - text_width(cr, &t.label, 0.0)) / 2.0, baseline(cr, top + ICON + 10.0, lh), 0.0, 1.0, 1.0, 2.0, 0.4);
        if t.key != '\0' {
            keycap(cr, &key, x + w - 1.0 - 8.0 - 22.0, y + 1.0 + 8.0, 22.0, 22.0);
        }
    }

    fn render_tile(&mut self, i: usize) {
        let (cw, ch) = (self.cell_w.ceil() + 2.0 * SHADOW, self.cell_h.ceil() + 2.0 * SHADOW);
        let content = surface(Format::ARgb32, cw, ch);
        {
            let cr = Context::new(&content).unwrap();
            self.draw_tile_content(&self.tiles[i], &cr, SHADOW, SHADOW);
        }
        self.tiles[i].content = Some(content);
        let cache = surface(Format::ARgb32, cw, ch);
        self.tiles[i].wt.reset();
        self.tiles[i].wt.free_caches();
        {
            let cr = Context::new(&cache).unwrap();
            self.draw_tile(i, &cr, SHADOW, SHADOW);
        }
        self.tiles[i].cache = Some(cache);
    }

    /// a glance pill with its top left at (x, y): water, the accent dot, the text, the app
    fn draw_pill(&mut self, i: usize, cr: &Context, x: f64, y: f64) {
        let ww = self.wall_water.clone().unwrap();
        let pl = &mut self.pills[i];
        pl.wt.fit(pl.w, pl.h, 23.0);
        pl.wt.draw(cr, &ww, x, y, pl.x, pl.y);
        let (dx, dy, _) = pl.wt.drift();
        let (x, y) = (x + dx, y + dy);
        // the accent dot and its glow
        let (cx, cy) = (x + 14.0 + 4.5, y + pl.h / 2.0);
        let g = cairo::RadialGradient::new(cx, cy, 4.5, cx, cy, 4.5 + 8.0);
        stop_rgb_a(&g, 0.0, ACCENT, 0.7);
        stop_rgb_a(&g, 1.0, ACCENT, 0.0);
        let _ = cr.set_source(&g);
        cr.arc(cx, cy, 4.5 + 8.0, 0.0, 2.0 * PI);
        let _ = cr.fill();
        set_rgb_a(cr, ACCENT, 1.0);
        cr.arc(cx, cy, 4.5, 0.0, 2.0 * PI);
        let _ = cr.fill();
        font(cr, FONT, true, 16.0);
        let base = baseline(cr, y, pl.h);
        text_draw(cr, &pl.text, x + 33.0, base, 0.0, 1.0, 1.0, 2.0, 0.4);
        font(cr, FONT, false, 16.0);
        let tw = text_width(cr, &pl.label, 0.0);
        text_draw(cr, &pl.label, x + pl.w - 14.0 - tw, base, 0.0, 0.85, 1.0, 2.0, 0.35);
    }

    fn render_pill(&mut self, i: usize) {
        let (w, h) = (self.pills[i].w.ceil() + 2.0 * SHADOW, self.pills[i].h.ceil() + 2.0 * SHADOW);
        let cache = surface(Format::ARgb32, w, h);
        self.pills[i].wt.reset();
        self.pills[i].wt.free_caches();
        {
            let cr = Context::new(&cache).unwrap();
            self.draw_pill(i, &cr, SHADOW, SHADOW);
        }
        self.pills[i].cache = Some(cache);
    }

    /// the app whose command's file name is `id`
    fn app_by_id(&self, id: &str) -> Option<usize> {
        self.apps.iter().position(|a| app_id_of(a) == id)
    }

    /// the pills now: the built-in sources (unread texts 30, Muse 10) and what apps (the radio, 20)
    /// posted (titan-glance), highest priority first, the first two; whether they changed
    fn read_glance(&mut self) -> bool {
        let home = std::env::var("HOME").unwrap_or_else(|_| "/root".into());
        // (priority, text, label, the app it opens)
        let mut now: Vec<(i64, String, String, Option<usize>)> = Vec::new();
        let by_key = |h: &Home, k: char| h.tile_by_key(k).and_then(|t| h.tiles[t].app);
        // unread texts: titan-call-watch's count (no sender, no words)
        if let Ok(info) = std::fs::read_to_string("/run/titan-lockinfo")
            && let Some(n) = format!("\n{info}").split("\nunread=").nth(1).and_then(|r| r.lines().next()).and_then(|v| v.trim().parse::<i64>().ok())
            && n > 0
        {
            now.push((30, if n == 1 { "1 new message".into() } else { format!("{n} new messages") }, "Messages".into(), by_key(self, 'e')));
        }
        // replies in pocket-muse's inbox after the offset it has shown
        let off: u64 = std::fs::read_to_string(format!("{home}/.local/share/pocket-muse/inbox.offset")).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0);
        if let Ok(data) = std::fs::read(format!("{home}/.local/share/pocket-muse/inbox.jsonl")) {
            let n = data.iter().skip(off as usize).filter(|b| **b == b'\n').count();
            if n > 0 {
                now.push((10, format!("{n} new {}", if n == 1 { "reply" } else { "replies" }), "Muse".into(), by_key(self, 'm')));
            }
        }
        // what apps posted: the label is theirs, else the app's tile name
        if let Some(store) = &self.posted {
            for p in store.borrow().now() {
                let open = p.app.as_deref().and_then(|id| self.app_by_id(id));
                let label = p.label.clone().or_else(|| open.and_then(|a| self.tiles.iter().find(|t| t.app == Some(a))).map(|t| t.label.clone())).unwrap_or_default();
                now.push((p.priority, p.text.clone(), label, open));
            }
        }
        now.sort_by(|a, b| b.0.cmp(&a.0)); // stable: the built-in ones first among equals
        now.truncate(2);
        let changed = now.len() != self.pills.len() || now.iter().zip(&self.pills).any(|(a, b)| a.1 != b.text || a.2 != b.label);
        if changed {
            self.pills = now.into_iter().map(|(_, text, label, open)| Pill { text, label, open, ..Default::default() }).collect();
            self.pills_ok = false;
        } else {
            for (p, n) in self.pills.iter_mut().zip(now) {
                p.open = n.3;
            }
        }
        changed
    }

    // ---- layout and the static layer ----

    /// the design's column: status bar, 12, glance row, 12, the grid (the rest), 14
    fn layout(&mut self, cr: &Context) {
        font(cr, FONT, true, 20.0);
        let fe = cr.font_extents().unwrap();
        let left = 80.0 + 2.0 + fe.height(); // clock, gap, date
        let row = left.max(46.0 * 2.0 + 8.0); // or two pills
        self.glance_bottom = TOP + 12.0 + 6.0 + row;
        self.grid_x = 14.0;
        self.grid_w = self.width - 28.0;
        self.grid_y = self.glance_bottom + 12.0;
        self.grid_h = self.height - 14.0 - self.grid_y;
        self.cell_w = (self.grid_w - 26.0 - (COLS - 1) as f64 * 10.0) / COLS as f64;
        self.cell_h = (self.grid_h - 26.0 - (ROWS - 1) as f64 * 10.0) / ROWS as f64;
    }

    /// the glance pills, stacked up from the bottom of the glance row
    fn place_pills(&mut self) {
        let n = self.pills.len() as f64;
        for (i, pl) in self.pills.iter_mut().enumerate() {
            pl.w = 272.0;
            pl.h = 46.0;
            pl.x = self.width - 14.0 - 10.0 - pl.w;
            pl.y = self.glance_bottom - (n * 54.0 - 8.0) + i as f64 * 54.0;
        }
    }

    fn render_card(&mut self, i: usize) {
        let s = surface(Format::ARgb32, FLIP_GEOM.w, FLIP_GEOM.h);
        {
            let cr = Context::new(&s).unwrap();
            flip::card_face(&cr, &FLIP_GEOM, &self.shown[i], 0.0, 0.0, 0);
        }
        self.card[i] = Some(s);
    }

    /// the cards, at rest from their caches or mid-flip
    fn snap_cards(&mut self, s: &gtk::Snapshot, tex: &mut Textures) {
        let now = now_ms();
        for i in 0..2 {
            if self.flip_start[i] > 0.0 {
                let t = (now - self.flip_start[i]) / flip::FLIP_MS;
                if t < 1.0 {
                    // the flaps lean out of the card as they fold: room around it
                    let m = (0.3 * FLIP_GEOM.w).ceil();
                    let cr = gpu::cairo(s, self.card_x[i] - m, self.card_y - m, FLIP_GEOM.w + 2.0 * m, FLIP_GEOM.h + 2.0 * m);
                    flip::card_flipping(&cr, &FLIP_GEOM, &self.shown[i], &self.old[i], self.card_x[i], self.card_y, t);
                    continue;
                }
                self.flip_start[i] = 0.0;
                self.render_card(i);
            }
            if self.card[i].is_none() {
                self.render_card(i);
            }
            gpu::image(s, tex, self.card[i].as_ref().unwrap(), self.card_x[i], self.card_y, 1.0);
        }
    }

    fn clock_format() -> String {
        if let Some(t) = flip::test_time() {
            return t;
        }
        glib::DateTime::now_local()
            .ok()
            .and_then(|n| n.format(if flip::h24() { "%H:%M" } else { "%-I:%M" }).ok())
            .map(|s| s.to_string())
            .unwrap_or_default()
    }

    /// the clock (the cards' shadows; the cards are drawn over the back) and the date,
    /// bottom-aligned with the pills
    fn render_clock(&mut self) {
        let s = surface(Format::ARgb32, self.width, self.glance_bottom.ceil() + 20.0);
        self.clock_text = Self::clock_format();
        let date = match std::env::var("TITAN_SHELL_DATE") {
            Ok(d) => d,
            Err(_) => glib::DateTime::now_local().ok().and_then(|n| n.format("%A, %B %-d").ok()).map(|s| s.to_string()).unwrap_or_default(),
        };
        {
            let cr = Context::new(&s).unwrap();
            font(&cr, FONT, true, 20.0);
            let fe = cr.font_extents().unwrap();
            let top = self.glance_bottom - (80.0 + 2.0 + fe.height());
            if self.shown[0].is_empty() {
                // the first time: no flip
                self.shown = flip::time();
                for i in 0..2 {
                    self.render_card(i);
                }
            }
            self.card_y = top;
            self.card_x = [24.0, 24.0 + FLIP_GEOM.w + 10.0];
            for i in 0..2 {
                shadow(&cr, self.card_x[i], top, FLIP_GEOM.w, FLIP_GEOM.h, FLIP_GEOM.r, 6.0, 14.0, 0.4);
            }
            font(&cr, FONT, true, 20.0);
            text_draw(&cr, &date, 24.0, baseline(&cr, top + 82.0, fe.height()), 0.0, 1.0, 1.0, 2.0, 0.35);
        }
        let d = surface(Format::ARgb32, self.width, self.glance_bottom.ceil() + 20.0);
        {
            let cr = Context::new(&d).unwrap();
            font(&cr, FONT, true, 20.0);
            let fe = cr.font_extents().unwrap();
            text_draw(&cr, &date, 24.0, baseline(&cr, self.card_y + 82.0, fe.height()), 0.0, 1.0, 1.0, 2.0, 0.35);
        }
        self.clock_date = Some(d);
        self.clock_surf = Some(s);
        self.clock_ok = true;
    }

    /// the wallpaper, the layer and the clock as one opaque surface
    fn compose_back(&mut self) {
        let back = surface(Format::Rgb24, self.width, self.height);
        {
            let cr = Context::new(&back).unwrap();
            cr.set_operator(cairo::Operator::Source);
            let _ = cr.set_source_surface(self.wall.as_ref().unwrap(), 0.0, 0.0);
            let _ = cr.paint();
            cr.set_operator(cairo::Operator::Over);
            let _ = cr.set_source_surface(self.layer.as_ref().unwrap(), 0.0, 0.0);
            let _ = cr.paint();
            if let Some(c) = &self.clock_surf {
                let _ = cr.set_source_surface(c, 0.0, 0.0);
                let _ = cr.paint();
            }
        }
        self.back = Some(back);
    }

    fn render_base(&mut self) {
        let layer = surface(Format::ARgb32, self.width, self.height);
        let cr = Context::new(&layer).unwrap();
        self.layout(&cr);
        // the clock and the pills are drawn on their own
        self.clock_ok = false;
        self.pills_ok = false;
        drop(cr);
        self.layer = Some(layer);
        self.layer_ok = true;
    }

    /// everything drawn once (layout, layer, clock, back, caches), for this size
    fn prepare(&mut self, w: f64, h: f64) -> bool {
        if w <= 0.0 {
            return false;
        }
        if w != self.width || h != self.height {
            self.layer_ok = false;
            self.tiles_ok = false;
            self.pills_ok = false;
        }
        self.width = w;
        self.height = h;
        self.load_wallpaper();
        if !self.layer_ok || !self.clock_ok {
            if !self.layer_ok {
                self.render_base();
            }
            self.render_clock();
            self.compose_back();
        }
        if !self.tiles_ok {
            for i in 0..self.tiles.len() {
                self.render_tile(i);
            }
            self.tiles_ok = true;
        }
        if !self.pills_ok {
            self.place_pills();
            for i in 0..self.pills.len() {
                self.render_pill(i);
            }
            self.pills_ok = true;
        }
        true
    }

    /// a picture laid on a face in perspective, e px off it: its left edge s0 px from the
    /// face's middle, its top at y0 (screen px at rest), sw by sh px. Cairo has no projective
    /// transform, so it goes in `strips` upright strips, each its own affine map: exact
    /// across the strip, scaled for its middle's depth and sheared so the picture's middle
    /// row follows the face's slant (the strips meet within a pixel at its top and bottom).
    #[allow(clippy::too_many_arguments)]
    fn paint_on_face(&self, cr: &Context, pic: &cairo::Surface, s0: f64, y0: f64, sw: f64, sh: f64, phi: f64, fit: f64, e: f64, strips: usize, alpha: f64) {
        let half = self.grid_w / 2.0;
        let cx = self.grid_x + half;
        let cy = self.grid_y + self.grid_h / 2.0;
        let yc = y0 + sh / 2.0 - cy; // the picture's middle row, from the face's
        for i in 0..strips {
            let a = s0 + sw * i as f64 / strips as f64;
            let b = s0 + sw * (i + 1) as f64 / strips as f64;
            let sm = (a + b) / 2.0;
            let (xa, ka) = Self::cube_project_at(half, a, e, phi);
            let (xb, kb) = Self::cube_project_at(half, b, e, phi);
            let (_, km) = Self::cube_project_at(half, sm, e, phi);
            if xb - xa < 0.05 {
                continue;
            }
            let k1 = (kb - ka) / (b - a);
            let xx = fit * (xb - xa) / (b - a);
            let m = cairo::Matrix::new(
                xx,
                fit * k1 * yc,
                0.0,
                fit * km,
                cx + fit * xa - xx * (a - s0),
                cy + fit * (km * (y0 - cy) + k1 * (s0 - sm) * yc),
            );
            let _ = cr.save();
            cr.transform(m);
            cr.set_antialias(cairo::Antialias::None);
            cr.rectangle(a - s0, 0.0, b - a, sh);
            cr.clip();
            let _ = cr.set_source_surface(pic, 0.0, 0.0);
            let _ = cr.paint_with_alpha(alpha);
            let _ = cr.restore();
        }
    }

    /// a rounded box on a face, e px off it (face px: s from the face's middle, y on screen
    /// at rest), as a path
    #[allow(clippy::too_many_arguments)]
    fn face_rounded_path(&self, cr: &Context, s: f64, y: f64, w: f64, h: f64, r: f64, phi: f64, fit: f64, e: f64) {
        let half = self.grid_w / 2.0;
        let cx = self.grid_x + half;
        let cy = self.grid_y + self.grid_h / 2.0;
        let r = r.min(w / 2.0).min(h / 2.0).max(0.0);
        let corners = [(s + w - r, y + r, -PI / 2.0), (s + w - r, y + h - r, 0.0), (s + r, y + h - r, PI / 2.0), (s + r, y + r, PI)];
        cr.new_path();
        for (ccx, ccy, a0) in corners {
            for k in 0..=6 {
                let a = a0 + PI / 2.0 * k as f64 / 6.0;
                let (px, py) = (ccx + r * a.cos(), ccy + r * a.sin());
                let (x, kk) = Self::cube_project_at(half, px, e, phi);
                cr.line_to(cx + fit * x, cy + fit * kk * (py - cy));
            }
        }
        cr.close_path();
    }

    /// the page dots, one row in the grid's bottom padding, the page nearest the scroll lit;
    /// shown only while the pages move (dots)
    fn snap_dots(&self, s: &gtk::Snapshot) {
        if self.npages < 2 || self.dots <= 0.0 {
            return;
        }
        let pos = -self.scroll / self.grid_w;
        let cx = self.grid_x + self.grid_w / 2.0 - (self.npages - 1) as f64 * 7.0;
        for i in 0..self.npages {
            let near = (1.0 - (pos - i as f64).abs()).max(0.0);
            let a = ((0.4 + 0.5 * near) * self.dots) as f32;
            gpu::dot(s, cx + i as f64 * 14.0, self.grid_y + self.grid_h + DOTS_DROP, 2.5 + near, gdk::RGBA::new(1.0, 1.0, 1.0, a));
        }
    }

    /// a face's tiles, raised: each a square drop sitting on the panel, held by surface tension,
    /// standing `depth` px out of it toward the eye (TILE_DEPTH, grown in as the turn starts, so
    /// nothing jumps), so a turn shows its profile: a meniscus spread on the panel (`flare` px,
    /// growing in as the panel clears), a neck, the body. The side is slices from the panel out
    /// (each one replaces what's under it: no alpha piles up), clear water brightening toward
    /// the face, and a rim, cut away under the face (clear glass: the side would show through
    /// as milk); the farthest tiles first.
    fn draw_cube_tiles(&mut self, cr: &Context, page: usize, fit: f64, flare: f64, depth: f64) {
        let half = self.grid_w / 2.0;
        let phi = (page as f64 + self.scroll / self.grid_w) * PI / 2.0;
        let (cw, ch) = (self.cell_w, self.cell_h);
        let mut order: Vec<(f64, usize)> = (0..self.tiles.len())
            .filter(|&i| {
                self.tiles[i].page == page
                    && self.tiles[i].cache.is_some()
                    && !self.launching.as_ref().is_some_and(|l| l.tile == i)
                    && !self.moving.as_ref().is_some_and(|m| m.tile == i)
                    && !self.docking_hides(i)
            })
            .map(|i| {
                let s = 13.0 + (self.tiles[i].slot % COLS) as f64 * (cw + 10.0) + cw / 2.0 - half;
                (s * phi.sin(), i)
            })
            .collect();
        order.sort_by(|a, b| b.0.total_cmp(&a.0));
        for (_, i) in order {
            let Some((x, y, w, hh, lit)) = self.tile_cube(&self.tiles[i], fit, depth) else { continue };
            // the tile in the face's own px
            let left = 13.0 + (self.tiles[i].slot % COLS) as f64 * (cw + 10.0) - half;
            let top = self.grid_y + 13.0 + (self.tiles[i].slot / COLS) as f64 * (ch + 10.0);
            // the group only as big as the tile, its side and its shadow
            let (x0, y0, x1, y1) = match self.tile_cube(&self.tiles[i], fit, 0.0) {
                Some((bx, by, bw, bh, _)) => (x.min(bx), y.min(by), (x + w).max(bx + bw), (y + hh).max(by + bh)),
                None => (x, y, x + w, y + hh),
            };
            let m = (SHADOW + DROP_FLARE) * w / cw;
            let _ = cr.save();
            cr.rectangle((x0 - m).floor(), (y0 - m).floor(), (x1 - x0 + 2.0 * m).ceil() + 1.0, (y1 - y0 + 2.0 * m).ceil() + 1.0);
            cr.clip();
            cr.push_group();
            // the side, slice by slice from the panel out
            cr.set_operator(cairo::Operator::Source);
            for j in 0..TILE_LAYERS {
                let u = j as f64 / TILE_LAYERS as f64; // 0 at the panel, toward 1 at the face
                let out = Self::drop_profile(u, flare);
                let (rw, rh) = (cw + 2.0 * out, ch + 2.0 * out);
                if rw < 1.0 || rh < 1.0 {
                    continue;
                }
                self.face_rounded_path(cr, left - out, top - out, rw, rh, 22.0 + out, phi, fit, depth * u);
                if u < 0.35 {
                    // the meniscus: a thin film, clearer toward its edge on the panel
                    cr.set_source_rgba(1.0, 1.0, 1.0, 0.06 + 0.14 * u / 0.35);
                } else {
                    // the drop brighter toward its face, brightest just under it where the
                    // curve catches the light
                    let shine = (1.0 - ((u - 0.84) / 0.1).powi(2)).max(0.0);
                    cr.set_source_rgba(1.0, 1.0, 1.0, 0.18 + 0.30 * u.powf(1.5) + 0.18 * shine);
                }
                let _ = cr.fill_preserve();
                if j + 1 == TILE_LAYERS {
                    // the rim, where the side turns into the face
                    cr.set_source_rgba(1.0, 1.0, 1.0, 0.55);
                    cr.set_line_width(1.2 * w / cw);
                    let _ = cr.stroke();
                }
                cr.new_path();
            }
            // the face is clear glass: the side doesn't show through it (only where it sticks
            // out past the face, turning)
            cr.set_operator(cairo::Operator::Clear);
            self.face_rounded_path(cr, left, top, cw, ch, 22.0, phi, fit, depth);
            let _ = cr.fill();
            cr.set_operator(cairo::Operator::Over);
            // the face, as at rest, in perspective
            let live;
            let pic: &cairo::Surface = if !self.tiles[i].wt.still() {
                let sfc = surface(Format::ARgb32, cw.ceil() + 2.0 * SHADOW, ch.ceil() + 2.0 * SHADOW);
                {
                    let c = Context::new(&sfc).unwrap();
                    self.draw_tile(i, &c, SHADOW, SHADOW);
                }
                live = sfc;
                &live
            } else {
                self.tiles[i].cache.as_ref().unwrap()
            };
            self.paint_on_face(cr, pic, left - SHADOW, top - SHADOW, cw + 2.0 * SHADOW, ch + 2.0 * SHADOW, phi, fit, depth, 8, 1.0);
            let _ = cr.pop_group_to_source();
            let _ = cr.paint_with_alpha(lit);
            let _ = cr.restore();
        }
    }

    /// between pages: the two faces in view, the far one first
    fn draw_cube(&mut self, cr: &Context) {
        let fit = self.cube_fit();
        let pos = -self.scroll / self.grid_w;
        let first = pos.floor() as i64;
        for f in 0..2 {
            let page = first + if (pos - first as f64 > 0.5) == (f == 0) { 0 } else { 1 };
            let phi = (page as f64 - pos) * PI / 2.0;
            if page < 0 || page as usize >= self.npages || phi.abs() >= PI / 2.0 - 0.01 {
                continue;
            }
            // as the turn starts the tiles stand out as drops, their sides showing (back as it
            // settles)
            let clear = (1.0 - (pos - pos.round()).abs() / CUBE_FADE).clamp(0.0, 1.0);
            self.draw_cube_tiles(cr, page as usize, fit, DROP_FLARE * (1.0 - clear), TILE_DEPTH * (1.0 - clear));
        }
    }

    /// the water: pills, tiles, the dots
    fn snap_water(&mut self, s: &gtk::Snapshot, tex: &mut Textures) {
        // water at rest from its cache; what the finger moves, live, in a node of its own
        for i in 0..self.pills.len() {
            let (x, y, w, h) = (self.pills[i].x, self.pills[i].y, self.pills[i].w, self.pills[i].h);
            if !self.pills[i].wt.still() {
                let cr = gpu::cairo(s, x - SHADOW, y - SHADOW, w + 2.0 * SHADOW, h + 2.0 * SHADOW);
                self.draw_pill(i, &cr, x, y);
            } else if let Some(c) = &self.pills[i].cache {
                gpu::image(s, tex, c, x.round() - SHADOW, y.round() - SHADOW, 1.0);
            }
        }
        if self.cube_turning() {
            // the turning faces: their tiles' sides are paths (Cairo), from the grid's top
            // (and what stands out of it) down
            let top = self.grid_y - SHADOW - DROP_FLARE - TILE_DEPTH;
            let cr = gpu::cairo(s, 0.0, top, self.width, self.height - top);
            self.draw_cube(&cr);
            drop(cr);
            self.snap_dots(s);
            self.snap_moving(s, tex);
            return;
        }
        // the tiles slide out at the grid's sides, so the next page doesn't peek in at the
        // screen's edge; their shadows have room below
        s.push_clip(&gpu::rect(self.grid_x, self.grid_y - SHADOW, self.grid_w, self.grid_h + 2.0 * SHADOW));
        let (cw, ch) = (self.cell_w, self.cell_h);
        for i in 0..self.tiles.len() {
            let (x, y) = self.tile_pos(&self.tiles[i]);
            if x > self.width || x + cw < 0.0 || self.tiles[i].cache.is_none() {
                continue;
            }
            if self.launching.as_ref().is_some_and(|l| l.tile == i) || self.moving.as_ref().is_some_and(|m| m.tile == i) || self.docking_hides(i) {
                continue; // lifted out: it floats (snap_launch, snap_moving); its app closing into it
            }
            let (x, y) = ((x + self.tiles[i].off.0).round(), (y + self.tiles[i].off.1).round()); // whole pixels: a plain copy
            if !self.tiles[i].wt.still() {
                let cr = gpu::cairo(s, x - SHADOW, y - SHADOW, cw + 2.0 * SHADOW, ch + 2.0 * SHADOW);
                self.draw_tile(i, &cr, x, y);
            } else {
                gpu::image(s, tex, self.tiles[i].cache.as_ref().unwrap(), x - SHADOW, y - SHADOW, 1.0);
            }
        }
        s.pop();
        self.snap_dots(s);
        self.snap_moving(s, tex);
    }

    /// a frame: shown or hidden by fading in while rising from below; shown, a plain copy of the
    /// static back, the cards, the water
    fn snapshot(&mut self, s: &gtk::Snapshot, tex: &mut Textures, w: f64, h: f64) {
        if !self.prepare(w, h) {
            return;
        }
        if self.trans.is_some() {
            self.snap_trans(s, tex);
            return;
        }
        let t = self.progress;
        let off = ((1.0 - t) * 60.0).round();
        if t < 1.0 {
            s.push_opacity(t);
            gpu::image(s, tex, self.wall.as_ref().unwrap(), 0.0, 0.0, 1.0);
            s.save();
            s.translate(&graphene::Point::new(0.0, off as f32));
            gpu::image(s, tex, self.layer.as_ref().unwrap(), 0.0, 0.0, 1.0);
            gpu::image(s, tex, self.clock_surf.as_ref().unwrap(), 0.0, 0.0, 1.0);
            self.snap_cards(s, tex);
            self.snap_water(s, tex);
            s.restore();
        } else {
            gpu::image(s, tex, self.back.as_ref().unwrap(), 0.0, 0.0, 1.0);
            self.snap_cards(s, tex);
            self.snap_water(s, tex);
        }
        self.snap_launch(s, tex);
        if t < 1.0 {
            s.pop();
        }
    }

    /// where an opening app's tile hovers: mid-screen, LAUNCH_SCALE bigger (x, y, w, h)
    fn launch_rect(&self) -> (f64, f64, f64, f64) {
        let (w, h) = (self.cell_w * LAUNCH_SCALE, self.cell_h * LAUNCH_SCALE);
        ((self.width - w) / 2.0, (self.height - h) / 2.0, w, h)
    }

    /// the floating tile now: its middle, scale, how high it is (0 in its slot .. 1 hovering),
    /// and whether it's still on its way (or back)
    fn launch_pose(&self, now: f64) -> Option<(f64, f64, f64, f64, bool)> {
        let l = self.launching.as_ref()?;
        let (x0, y0) = (l.from.0 + self.cell_w / 2.0, l.from.1 + self.cell_h / 2.0);
        let (x1, y1) = (self.width / 2.0, self.height / 2.0);
        let mut moving = true;
        let u = match l.back {
            Some(b) => 1.0 - ((now - b) / LAUNCH_BACK_MS).min(1.0),
            None => {
                let u = ((now - l.start) / LAUNCH_FLOAT_MS).min(1.0);
                moving = u < 1.0;
                u
            }
        };
        let e = u * u * (3.0 - 2.0 * u);
        // up off the screen toward the eye and over to the middle: a little bigger mid-flight
        let mut scale = 1.0 + (LAUNCH_SCALE - 1.0) * e + 0.12 * (PI * e).sin();
        let (mut x, mut y) = (x0 + (x1 - x0) * e, y0 + (y1 - y0) * e);
        if l.back.is_none() && !moving {
            // hovering: a slow bob
            let b = (now - l.start - LAUNCH_FLOAT_MS) / 1000.0 * PI * 2.0 / 1.6;
            y += 3.0 * b.sin();
            scale *= 1.0 + 0.008 * (b + 0.7).sin();
            x += 0.0;
        }
        Some((x, y, scale, e, moving))
    }

    /// the opening app's tile, over Home dimmed behind it
    fn snap_launch(&mut self, s: &gtk::Snapshot, tex: &mut Textures) {
        let now = now_ms();
        let Some((x, y, scale, e, _)) = self.launch_pose(now) else { return };
        let l = self.launching.as_ref().unwrap();
        if l.dim {
            s.append_color(&gdk::RGBA::new(0.02, 0.03, 0.08, (0.45 * e) as f32), &gpu::rect(0.0, 0.0, self.width, self.height));
        }
        let (w, h) = (self.cell_w * scale, self.cell_h * scale);
        // its shadow on Home, further down and softer the higher it is
        gpu::shadow(s, x - w / 2.0, y - h / 2.0, w, h, 22.0 * scale, 6.0 + 28.0 * e, 14.0 + 36.0 * e, 0.35);
        if l.flipped {
            // titan-comp's card is the tile now
            return;
        }
        s.save();
        s.translate(&graphene::Point::new(x as f32, y as f32));
        s.scale(scale as f32, scale as f32);
        gpu::image(s, tex, &l.img, -self.cell_w / 2.0 - SHADOW, -self.cell_h / 2.0 - SHADOW, 1.0);
        s.restore();
    }

    /// Unlocking onto Home: the lock screen's background (everything but its cards) fades out
    /// over Home, and its two cards fall into Home's clock: from 300 x 250 at the lock's place
    /// to 104 x 80 at Home's on a gravity curve (slow, then plunging), landing with a small
    /// squash; their shadows go from the lock's to Home's on the way. The cards are drawn at
    /// each size (flip::card_face), so they stay sharp, and land as Home's own.
    fn snap_trans(&mut self, s: &gtk::Snapshot, tex: &mut Textures) {
        let now = now_ms();
        let (w, h) = (self.width, self.height);
        if self.trans.as_ref().unwrap().base.is_none() {
            // Home without its cards' shadows
            let base = surface(Format::Rgb24, w, h);
            {
                let c = Context::new(&base).unwrap();
                c.set_operator(cairo::Operator::Source);
                let _ = c.set_source_surface(self.wall.as_ref().unwrap(), 0.0, 0.0);
                let _ = c.paint();
                c.set_operator(cairo::Operator::Over);
                let _ = c.set_source_surface(self.layer.as_ref().unwrap(), 0.0, 0.0);
                let _ = c.paint();
                if let Some(d) = &self.clock_date {
                    let _ = c.set_source_surface(d, 0.0, 0.0);
                    let _ = c.paint();
                }
            }
            self.trans.as_mut().unwrap().base = Some(base);
        }
        let tr = self.trans.as_mut().unwrap();
        if tr.start == 0.0 {
            tr.start = now; // from Home's first frame after the unlock
        }
        let t = ((now - tr.start) / TRANS_MS).clamp(0.0, 1.0);
        gpu::image(s, tex, tr.base.as_ref().unwrap(), 0.0, 0.0, 1.0);
        self.snap_water(s, tex);
        let tr = self.trans.as_ref().unwrap();
        // the lock's background, fading as the cards fall
        let fade = 1.0 - smooth(0.0, 0.55, t);
        gpu::image(s, tex, &tr.back, 0.0, 0.0, fade);
        // the cards: gravity to the landing, then a squash; drawn at each size (sharp)
        let u = (t / TRANS_LAND).min(1.0);
        let e = u * u;
        let squash = if t > TRANS_LAND { 1.0 - 0.06 * (PI * (t - TRANS_LAND) / (1.0 - TRANS_LAND)).sin() } else { 1.0 };
        let lerp = |a: f64, b: f64| a + (b - a) * e;
        let fg = tr.geom;
        for i in 0..2 {
            let (fx, fy) = tr.from[i];
            let cx = lerp(fx + fg.w / 2.0, self.card_x[i] + FLIP_GEOM.w / 2.0);
            let cy = lerp(fy + fg.h / 2.0, self.card_y + FLIP_GEOM.h / 2.0);
            let g = Geom {
                w: lerp(fg.w, FLIP_GEOM.w) * squash,
                h: lerp(fg.h, FLIP_GEOM.h) * squash,
                r: lerp(fg.r, FLIP_GEOM.r) * squash,
                font: lerp(fg.font, FLIP_GEOM.font) * squash,
            };
            let (x, y) = (cx - g.w / 2.0, cy - g.h / 2.0);
            gpu::shadow(s, x, y, g.w, g.h, g.r, lerp(14.0, 6.0), lerp(30.0, 14.0), lerp(0.45, 0.4));
            let cr = gpu::cairo(s, x - 2.0, y - 2.0, g.w + 4.0, g.h + 4.0);
            flip::card_face(&cr, &g, &self.shown[i], x, y, 0);
        }
        if t >= 1.0 {
            self.trans = None;
        }
    }

    // ---- input ----

    fn hit(&self, x: f64, y: f64) -> Option<usize> {
        if x < self.grid_x || x > self.grid_x + self.grid_w || y < self.grid_y || y > self.grid_y + self.grid_h {
            return None;
        }
        self.tiles.iter().position(|t| {
            let (tx, ty) = self.tile_pos(t);
            x >= tx && x < tx + self.cell_w && y >= ty && y < ty + self.cell_h
        })
    }

    fn hit_pill(&self, x: f64, y: f64) -> Option<usize> {
        self.pills.iter().position(|p| x >= p.x && x < p.x + p.w && y >= p.y && y < p.y + p.h)
    }

    /// the finger dents (or pushes down) the water it's on; off the element by more than SLOP,
    /// it lets go and the press won't open anything
    fn poke(&mut self, x: f64, y: f64) {
        let (ex, ey) = if let Some(i) = self.press {
            self.tile_pos(&self.tiles[i])
        } else if let Some(i) = self.press_pill {
            (self.pills[i].x, self.pills[i].y)
        } else {
            return;
        };
        let swiping = self.swiping;
        let wt = if let Some(i) = self.press { &mut self.tiles[i].wt } else { &mut self.pills[self.press_pill.unwrap()].wt };
        if wt.n == 0 {
            return;
        }
        if swiping {
            // a page swipe: the tile at rest again (drawn from its cache)
            wt.reset();
            self.press = None;
            self.press_pill = None;
        } else if x < ex - SLOP || y < ey - SLOP || x > ex + wt.w + SLOP || y > ey + wt.h + SLOP {
            wt.poking = false;
            self.press = None;
            self.press_pill = None;
        } else {
            wt.poke(x - ex, y - ey);
        }
    }

    fn press(&mut self, x: f64, y: f64) {
        if self.launching.is_some() {
            return;
        }
        self.x0 = x;
        self.y0 = y;
        self.last_x = x;
        self.last_y = y;
        self.last_t = now_ms();
        self.swipe_v = 0.0;
        self.scroll0 = self.scroll;
        self.swiping = false;
        self.press_pill = self.hit_pill(x, y);
        self.press = if self.press_pill.is_none() { self.hit(x, y) } else { None };
        self.poke(x, y);
    }

    fn drag(&mut self, x: f64, y: f64) {
        if self.moving.is_some() {
            self.last_x = x;
            self.last_y = y;
            self.move_to(x, y);
            return;
        }
        let now = now_ms();
        self.swipe_v = 0.6 * self.swipe_v + 0.4 * (x - self.last_x) / (now - self.last_t).max(4.0) * 1000.0;
        self.last_x = x;
        self.last_y = y;
        self.last_t = now;
        if !self.swiping && (x - self.x0).abs() > SLOP && (x - self.x0).abs() > (y - self.y0).abs() && self.npages > 1 && y >= self.grid_y && self.press_pill.is_none() {
            self.swiping = true;
            self.x0 = x; // no jump at the slop
            self.scroll0 = self.scroll;
        }
        self.poke(x, y);
        if self.swiping {
            // follows the finger; past the ends it gives, like rubber
            let mut s = self.scroll0 + (x - self.x0);
            let lo = -((self.npages - 1) as f64) * self.grid_w;
            if s > 0.0 {
                s *= 0.35;
            } else if s < lo {
                s = lo + (s - lo) * 0.35;
            }
            self.scroll = s;
            self.scroll_v = self.swipe_v;
        }
    }

    /// a release: what to open (a tile's app index, or the Settings page)
    fn release(&mut self, x: f64, y: f64) -> Option<Open> {
        if self.moving.is_some() {
            self.end_move();
            return None;
        }
        let (i, pill) = (self.press.take(), self.press_pill.take());
        if let Some(i) = i {
            self.tiles[i].wt.poking = false; // springs back, ripples
        }
        if let Some(p) = pill {
            self.pills[p].wt.poking = false;
        }
        if self.swiping {
            self.swiping = false;
            // a flick goes one page on; else the nearest page
            let pos = -self.scroll / self.grid_w;
            let mut page = pos.round() as i64;
            if self.swipe_v < -350.0 && pos > self.page as f64 - 0.5 {
                page = self.page as i64 + 1;
            } else if self.swipe_v > 350.0 && pos < self.page as f64 + 0.5 {
                page = self.page as i64 - 1;
            }
            return Some(Open::Page(page));
        }
        if let Some(p) = pill
            && self.hit_pill(x, y) == Some(p)
            && let Some(a) = self.pills[p].open
        {
            return Some(Open::App(a));
        }
        i.map(|i| self.tile_open(i))
    }

    // ---- hold to rearrange ----

    /// the tiles a tile moves among: the apps before the Settings tile, or the settings page's
    fn section(&self, i: usize) -> std::ops::Range<usize> {
        let k = self.tiles.iter().position(|t| t.app.is_none()).unwrap_or(self.tiles.len());
        if i < k { 0..k } else { k + 1..self.tiles.len() }
    }

    /// a hold's timer ran out: still on its tile and still, it lifts
    fn try_hold(&mut self, i: usize) -> bool {
        if self.press != Some(i) || self.swiping || self.tiles[i].app.is_none() || self.launching.is_some() {
            return false;
        }
        if (self.last_x - self.x0).hypot(self.last_y - self.y0) > HOLD_SLOP {
            return false;
        }
        let (tx, ty) = self.tile_pos(&self.tiles[i]);
        self.tiles[i].wt.reset();
        self.press = None;
        self.moving = Some(Moving { tile: i, grab: (self.last_x - tx, self.last_y - ty), at: (self.last_x, self.last_y), edge: None });
        true
    }

    /// the held tile at (x, y): the slot under its middle on the page shown takes it
    fn move_to(&mut self, x: f64, y: f64) {
        let Some(m) = self.moving.as_mut() else { return };
        m.at = (x, y);
        let (i, grab) = (m.tile, m.grab);
        let sec = self.section(i);
        let first_page = self.tiles[sec.start].page;
        let last_page = self.tiles[sec.end - 1].page;
        if self.page < first_page || self.page > last_page {
            return;
        }
        let (cx, cy) = (x - grab.0 + self.cell_w / 2.0, y - grab.1 + self.cell_h / 2.0);
        let col = ((cx - self.grid_x - 8.0) / (self.cell_w + 10.0)).floor().clamp(0.0, (COLS - 1) as f64) as usize;
        let row = ((cy - self.grid_y - 8.0) / (self.cell_h + 10.0)).floor().clamp(0.0, (ROWS - 1) as f64) as usize;
        let k = (self.page - first_page) * PER_PAGE + row * COLS + col;
        let to = (sec.start + k).min(sec.end - 1);
        if to != i {
            self.reorder(i, to);
            if let Some(m) = self.moving.as_mut() {
                m.tile = to;
            }
        }
    }

    /// tile `from` to index `to` in its section, the others shifting along: their slots anew, each
    /// drawn from where it was, easing to where it goes
    fn reorder(&mut self, from: usize, to: usize) {
        let sec = self.section(from);
        let was: Vec<(Option<usize>, (f64, f64))> = self.tiles.iter().map(|t| (t.app, self.tile_pos(t))).collect();
        let t = self.tiles.remove(from);
        self.tiles.insert(to, t);
        let first_page = if sec.start == 0 { 0 } else { self.settings_page.unwrap_or(0) };
        for (k, idx) in sec.clone().enumerate() {
            self.tiles[idx].page = first_page + k / PER_PAGE;
            self.tiles[idx].slot = k % PER_PAGE;
        }
        if sec.start == 0 && sec.end < self.tiles.len() {
            // the Settings tile stays after the apps
            let k = sec.end - sec.start;
            self.tiles[sec.end].page = k / PER_PAGE;
            self.tiles[sec.end].slot = k % PER_PAGE;
        }
        for idx in sec {
            let app = self.tiles[idx].app;
            if let Some((_, (ox, oy))) = was.iter().find(|w| w.0 == app && app.is_some()) {
                let (nx, ny) = self.tile_pos(&self.tiles[idx]);
                let t = &mut self.tiles[idx];
                t.off = (t.off.0 + ox - nx, t.off.1 + oy - ny);
            }
        }
    }

    /// let go: the tile settles into its slot, the order is kept
    fn end_move(&mut self) {
        let Some(m) = self.moving.take() else { return };
        let (tx, ty) = self.tile_pos(&self.tiles[m.tile]);
        // from where it hangs (its middle stays put as it shrinks back)
        self.tiles[m.tile].off = (m.at.0 - m.grab.0 - tx, m.at.1 - m.grab.1 - ty);
        let ids: Vec<String> = self.tiles.iter().filter_map(|t| t.app).map(|a| app_id_of(&self.apps[a])).collect();
        let p = order_path();
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let tmp = p.with_extension("tmp");
        if std::fs::write(&tmp, ids.join("\n") + "\n").and_then(|_| std::fs::rename(&tmp, &p)).is_err() {
            eprintln!("titan-shell: {}: can't write the apps' order", p.display());
        }
    }

    /// held at the panel's side: after EDGE_MS the page turns (again after as long)
    fn edge_turn(&mut self, now: f64) {
        let Some(m) = self.moving.as_ref() else { return };
        let x = m.at.0;
        let side = if x < self.grid_x + EDGE { -1 } else if x > self.grid_x + self.grid_w - EDGE { 1 } else { 0 };
        let sec = self.section(m.tile);
        let (lo, hi) = (self.tiles[sec.start].page as i64, self.tiles[sec.end - 1].page as i64);
        let next = self.page as i64 + side;
        if side == 0 || next < lo || next > hi {
            self.moving.as_mut().unwrap().edge = None;
            return;
        }
        match m.edge {
            Some((s, since)) if s == side => {
                if now - since > EDGE_MS {
                    self.go_page(next);
                    self.moving.as_mut().unwrap().edge = Some((side, now));
                    let at = self.moving.as_ref().unwrap().at;
                    self.move_to(at.0, at.1);
                }
            }
            _ => self.moving.as_mut().unwrap().edge = Some((side, now)),
        }
    }

    /// the held tile, over everything, a little bigger
    fn snap_moving(&self, s: &gtk::Snapshot, tex: &mut Textures) {
        let Some(m) = &self.moving else { return };
        let Some(c) = &self.tiles[m.tile].cache else { return };
        let (x, y) = (m.at.0 - m.grab.0, m.at.1 - m.grab.1);
        s.save();
        s.translate(&graphene::Point::new((x + self.cell_w / 2.0) as f32, (y + self.cell_h / 2.0) as f32));
        s.scale(LIFT as f32, LIFT as f32);
        gpu::image(s, tex, c, -self.cell_w / 2.0 - SHADOW, -self.cell_h / 2.0 - SHADOW, 1.0);
        s.restore();
    }

    // ---- apps closing into their tiles ----

    /// the tile of a closing app, by its names (its app_id, its command line's file names): a
    /// tile's ID is its command's file name, or that with "titan-" before it (titan-chromium
    /// runs chromium)
    fn tile_of(&self, names: &[&str]) -> Option<usize> {
        self.tiles.iter().position(|t| {
            let Some(a) = t.app else { return false };
            let id = app_id_of(&self.apps[a]);
            names.iter().any(|n| n.eq_ignore_ascii_case(&id) || id.eq_ignore_ascii_case(&format!("titan-{n}")))
        })
    }

    /// `closing N NAME...`: where its tile is on the page Home shows (off the screen for
    /// another page), hidden until it lands; None: no tile
    /// the tile's picture without its shadow, for titan-comp's flip (its flip.rs): raw pixels in
    /// the runtime directory ("TTL1", width, height, stride, then Cairo's ARGB32 rows); the path
    fn export_tile(&self, i: usize, tag: &str) -> Option<String> {
        let cache = self.tiles[i].cache.as_ref()?;
        let (w, h) = (self.cell_w.round().max(1.0) as i32, self.cell_h.round().max(1.0) as i32);
        let mut out = ImageSurface::create(Format::ARgb32, w, h).ok()?;
        {
            let cr = Context::new(&out).ok()?;
            cr.set_source_surface(cache, -SHADOW, -SHADOW).ok()?;
            cr.paint().ok()?;
        }
        out.flush();
        let stride = out.stride() as u32;
        let data = out.data().ok()?;
        let dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/run/user/0".into());
        let path = format!("{dir}/titan-tile-{tag}.bgra");
        let mut buf = Vec::with_capacity(16 + data.len());
        buf.extend_from_slice(b"TTL1");
        for v in [w as u32, h as u32, stride] {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        buf.extend_from_slice(&data);
        std::fs::write(&path, buf).ok()?;
        Some(path)
    }

    fn closing(&mut self, serial: u32, names: &[&str]) -> Option<(f64, f64, f64, f64, Option<String>)> {
        let i = self.tile_of(names)?;
        let t = &self.tiles[i];
        let x = self.grid_x + 13.0 + (t.slot % COLS) as f64 * (self.cell_w + 10.0) + (t.page as f64 - self.page as f64) * self.grid_w;
        let y = self.grid_y + 13.0 + (t.slot / COLS) as f64 * (self.cell_h + 10.0);
        // with its picture, titan-comp lands the app where a launching tile hovers, mid-screen, and
        // turns it over into the icon there (its flip.rs); `docked N 1` floats it back into its
        // slot from there (float_home). Without one, into the slot itself as before
        let img = self.export_tile(i, &serial.to_string());
        self.docking.retain(|d| d.1 != i);
        self.docking.push((serial, i, now_ms()));
        match img {
            Some(p) => {
                let (cx, cy, cw, ch) = self.launch_rect();
                Some((cx, cy, cw, ch, Some(p)))
            }
            None => Some((x, y, self.cell_w, self.cell_h, None)),
        }
    }

    /// `docked N 0|1`: the tile shows again, splashing if the app landed in it
    /// returns true if the tile now floats back into its slot from mid-screen (it landed there)
    fn docked(&mut self, serial: u32, landed: bool) -> bool {
        let Some(k) = self.docking.iter().position(|d| d.0 == serial) else { return false };
        let (_, i, _) = self.docking.remove(k);
        if landed && self.tiles[i].wt.n > 0 {
            self.tiles[i].wt.splash(0.7);
        }
        if landed && self.launching.is_none() {
            // landed where a launching tile hovers (`closing` answered that): from there, home
            if let Some(img) = self.tiles[i].cache.clone() {
                let from = self.tile_pos(&self.tiles[i]);
                let now = now_ms();
                self.launching = Some(Launching { tile: i, img, flipped: false, from, start: now - LAUNCH_FLOAT_MS, back: Some(now), mapped_at: None, dim: false });
                return true;
            }
        }
        false
    }

    fn docking_hides(&self, i: usize) -> bool {
        // (2 s at most: a lost `docked`)
        self.docking.iter().any(|d| d.1 == i && now_ms() - d.2 < 2000.0)
    }

    fn tile_open(&self, i: usize) -> Open {
        match self.tiles[i].app {
            Some(a) => Open::App(a),
            None => Open::Page(self.settings_page.unwrap_or(0) as i64),
        }
    }

    fn tile_by_key(&self, key: char) -> Option<usize> {
        self.tiles.iter().position(|t| t.key == key)
    }

    fn go_page(&mut self, page: i64) {
        self.page = page.clamp(0, self.npages as i64 - 1) as usize;
    }

    /// one physics frame: the water of every poked or rippling tile and pill, and the page
    /// scroll's spring; whether anything still moves
    fn phys(&mut self, dt: f64) -> bool {
        let dt = dt.min(0.033);
        let mut step = 0.0;
        while step < dt {
            let sdt = 0.004f64.min(dt - step);
            for t in self.tiles.iter_mut() {
                if t.wt.n > 0 && (t.wt.moving || t.wt.poking) {
                    t.wt.step(sdt);
                }
            }
            for p in self.pills.iter_mut() {
                if p.wt.n > 0 && (p.wt.moving || p.wt.poking) {
                    p.wt.step(sdt);
                }
            }
            if !self.swiping {
                let target = -(self.page as f64) * self.grid_w;
                self.scroll_v += (180.0 * (target - self.scroll) - 26.0 * self.scroll_v) * sdt;
                self.scroll += self.scroll_v * sdt;
            }
            step += 0.004;
        }
        // moved tiles ease to their slots
        let k = (-dt * 14.0).exp();
        for t in self.tiles.iter_mut() {
            if t.off != (0.0, 0.0) {
                t.off = (t.off.0 * k, t.off.1 * k);
                if t.off.0.abs() < 0.5 && t.off.1.abs() < 0.5 {
                    t.off = (0.0, 0.0);
                }
            }
        }
        self.edge_turn(now_ms());
        let mut busy = self.tiles.iter().any(|t| t.wt.moving || t.wt.poking || t.off != (0.0, 0.0))
            || self.pills.iter().any(|p| p.wt.moving || p.wt.poking)
            || self.moving.is_some();
        if !self.swiping {
            let target = -(self.page as f64) * self.grid_w;
            if (self.scroll - target).abs() > 0.3 || self.scroll_v.abs() > 2.0 {
                busy = true;
            } else {
                self.scroll = target;
                self.scroll_v = 0.0;
            }
        } else {
            busy = true;
        }
        // the dots: in fast (80 ms) while the pages move, out slowly (250 ms) DOTS_LINGER after
        let now = now_ms();
        if self.swiping || self.cube_turning() {
            self.dots_at = now;
        }
        let want = if now - self.dots_at < DOTS_LINGER { 1.0 } else { 0.0 };
        if self.dots != want {
            let k = (-dt / if want > self.dots { 0.08 } else { 0.25 }).exp();
            self.dots = want + (self.dots - want) * k;
            if (self.dots - want).abs() < 0.01 {
                self.dots = want;
            }
            busy = true;
        } else if want > 0.0 {
            busy = true; // until the linger runs out
        }
        busy
    }

    /// The cards and the date set to now at once, no flip: unlocking (before Home's first frame,
    /// so the cards that fall in already read the time) and showing Home. The second's timer can
    /// lag behind the clock, by a whole sleep's worth after a suspend (its monotonic clock
    /// stops), which showed the time from before the lock, then flipped.
    fn clock_sync(&mut self) {
        if self.shown[0].is_empty() {
            return; // not drawn yet: render_clock starts them at the time
        }
        let hm = flip::time();
        for i in 0..2 {
            if hm[i] != self.shown[i] || self.flip_start[i] > 0.0 {
                self.old[i] = hm[i].clone();
                self.shown[i] = hm[i].clone();
                self.flip_start[i] = 0.0;
                self.render_card(i);
            }
        }
        if Self::clock_format() != self.clock_text {
            self.clock_ok = false; // the date drawn again too
        }
    }

    /// a new minute or new glance data (every second); whether to redraw, and whether a card
    /// started flipping
    fn clock_tick(&mut self, shown: bool) -> (bool, bool) {
        if Self::clock_format() != self.clock_text {
            self.clock_ok = false; // a new minute (the date)
        }
        let hm = flip::time();
        let mut flips = false;
        for i in 0..2 {
            if hm[i] == self.shown[i] || self.flip_start[i] > 0.0 || self.shown[i].is_empty() {
                continue;
            }
            self.old[i] = std::mem::replace(&mut self.shown[i], hm[i].clone());
            if shown {
                self.flip_start[i] = now_ms();
                flips = true;
            } else {
                self.render_card(i); // hidden: just the new card
            }
        }
        if !shown {
            return (false, flips);
        }
        self.clock_ticks += 1;
        if self.clock_ticks % 5 == 0 {
            self.read_glance();
        }
        (!self.clock_ok || !self.pills_ok, flips)
    }
}

/// what a press opens
enum Open {
    App(usize),
    Page(i64),
}

/// the app's ID: its command's file name (titan-camera-gui)
fn app_id_of(app: &App) -> String {
    let first = app.command.split_whitespace().next().unwrap_or("");
    first.rsplit('/').next().unwrap_or(first).to_string()
}

fn app_launch(app: &App) {
    use std::os::unix::process::CommandExt;
    let mut c = std::process::Command::new("/bin/sh");
    c.arg("-c").arg(&app.command);
    unsafe {
        c.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    if let Err(e) = c.spawn() {
        eprintln!("titan-shell: {}: {e}", app.command);
    }
}

// ---- the widget and the window ----

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct HomeView {
        pub home: RefCell<Option<super::Home>>,
        pub tex: RefCell<Textures>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for HomeView {
        const NAME: &'static str = "TitanHomeView";
        type Type = super::HomeView;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for HomeView {}

    impl WidgetImpl for HomeView {
        fn snapshot(&self, s: &gtk::Snapshot) {
            let obj = self.obj();
            let (w, h) = (obj.width() as f64, obj.height() as f64);
            let mut tex = self.tex.borrow_mut();
            if let Some(home) = self.home.borrow_mut().as_mut() {
                home.snapshot(s, &mut tex, w, h);
            }
            tex.sweep();
        }
    }
}

glib::wrapper! {
    pub struct HomeView(ObjectSubclass<imp::HomeView>) @extends gtk::Widget;
}

/// Home's window and its timers
pub struct HomeWindow {
    pub win: gtk::ApplicationWindow,
    view: HomeView,
    anim: RefCell<Option<glib::SourceId>>,
    phys: RefCell<Option<glib::SourceId>>,
    flip: RefCell<Option<glib::SourceId>>,
    trans_timer: RefCell<Option<glib::SourceId>>,
    launch_timer: RefCell<Option<glib::SourceId>>,
    /// a press on a tile: held still HOLD_MS, it lifts to be moved
    hold: RefCell<Option<glib::SourceId>>,
    phys_last: Cell<f64>,
    /// titan-comp, when it runs; the app being brought forward (its ID and index)
    link: RefCell<Option<Rc<crate::comp::Link>>>,
    activating: RefCell<Option<(String, usize)>>,
    /// the config files watched for new apps, and the read after a change settles
    monitors: RefCell<Vec<gio::FileMonitor>>,
    apps_timer: RefCell<Option<glib::SourceId>>,
}

impl HomeWindow {
    fn with<R>(&self, f: impl FnOnce(&mut Home) -> R) -> R {
        f(self.view.imp().home.borrow_mut().as_mut().unwrap())
    }

    fn redraw(&self) {
        self.view.queue_draw();
    }

    /// shown or hidden over ANIM_MS, easing out; hidden, the window unmaps
    fn animate(self: &Rc<Self>, to: f64) {
        eprintln!("titan-shell: home: {} (window {})", if to > 0.0 { "showing" } else { "hiding" }, if self.win.is_visible() { "shown" } else { "hidden" });
        if to > 0.0 {
            self.win.set_visible(true);
        }
        self.with(|h| {
            h.anim_from = h.progress;
            h.anim_to = to;
            h.anim_start = now_ms();
            h.animating = true;
        });
        if self.anim.borrow().is_some() {
            return;
        }
        let me = Rc::downgrade(self);
        let id = glib::timeout_add_local(Duration::from_millis(16), move || {
            let Some(hw) = me.upgrade() else { return glib::ControlFlow::Break };
            let done = hw.with(|h| {
                let t = (now_ms() - h.anim_start) / ANIM_MS;
                if t >= 1.0 {
                    h.progress = h.anim_to;
                    h.animating = false;
                    true
                } else {
                    let t = 1.0 - (1.0 - t).powi(3); // ease out
                    h.progress = h.anim_from + (h.anim_to - h.anim_from) * t;
                    false
                }
            });
            hw.redraw();
            if done {
                hw.anim.replace(None);
                if hw.with(|h| h.progress == 0.0) {
                    hw.with(|h| {
                        h.tiles.iter_mut().for_each(|t| t.wt.reset());
                        h.pills.iter_mut().for_each(|p| p.wt.reset());
                    });
                    hw.win.set_visible(false);
                }
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
        self.anim.replace(Some(id));
    }

    pub fn show(self: &Rc<Self>) {
        self.with(|h| {
            h.read_glance();
            h.launching = None;
            h.clock_sync();
        });
        self.animate(1.0);
    }

    /// Unlocking: if Home is what shows (no app over it), the lock screen's clock falls into
    /// Home's (draw_trans); false if Home isn't showing (titan-comp then drops the lock screen
    /// down its shaft instead). `back` is the lock screen without its cards; `from` where its
    /// cards were, `geom` their size.
    pub fn unlock_transition(self: &Rc<Self>, back: ImageSurface, from: [(f64, f64); 2], geom: Geom) -> bool {
        if !self.win.is_visible() || self.with(|h| h.progress < 1.0 || h.animating) {
            return false;
        }
        self.with(|h| {
            h.clock_sync();
            h.trans = Some(Trans { back, from, geom, start: 0.0, base: None });
        });
        self.redraw();
        if self.trans_timer.borrow().is_none() {
            let me = Rc::downgrade(self);
            let id = glib::timeout_add_local(Duration::from_millis(16), move || {
                let Some(hw) = me.upgrade() else { return glib::ControlFlow::Break };
                hw.redraw();
                if hw.with(|h| h.trans.is_none()) {
                    hw.trans_timer.replace(None);
                    return glib::ControlFlow::Break;
                }
                glib::ControlFlow::Continue
            });
            self.trans_timer.replace(Some(id));
        }
        true
    }

    pub fn hide(self: &Rc<Self>) {
        self.animate(0.0);
    }

    pub fn toggle(self: &Rc<Self>) {
        if self.win.is_visible() && self.with(|h| h.progress > 0.5) { self.hide() } else { self.show() }
    }

    /// the wallpaper (or anything over it) may have changed: everything drawn again
    pub fn reload(self: &Rc<Self>) {
        self.with(|h| {
            h.read_config();
            h.wall = None;
            h.wall_water = None;
            h.layer_ok = false;
            h.tiles_ok = false;
            h.pills_ok = false;
        });
        self.redraw();
        self.reload_apps();
    }

    /// Read the apps again (an app added to or taken from the config): the tiles change only if
    /// they did. While a tile or an app is held by index (a press, a move, a launch, an app being
    /// brought forward), it waits for that to end.
    pub fn reload_apps(self: &Rc<Self>) {
        if let Some(t) = self.apps_timer.take() {
            t.remove();
        }
        if self.activating.borrow().is_some() || self.with(|h| h.busy()) {
            self.reload_apps_in(APPS_RETRY_MS);
            return;
        }
        let apps = config::apps();
        let n = apps.len();
        if self.with(|h| h.set_apps(apps)) {
            eprintln!("titan-shell: home: the apps changed ({n})");
            self.redraw();
        }
    }

    fn reload_apps_in(self: &Rc<Self>, ms: u64) {
        let me = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(Duration::from_millis(ms), move || {
            if let Some(hw) = me.upgrade() {
                hw.apps_timer.replace(None);
                hw.reload_apps();
            }
        });
        if let Some(old) = self.apps_timer.replace(Some(id)) {
            old.remove();
        }
    }

    /// Watch the config files (config::watched()): a write, a new file, a file replaced or
    /// removed reads the apps again once it has been quiet APPS_SETTLE_MS (an editor's save
    /// and `>>` both come as several events).
    fn watch_config(self: &Rc<Self>) {
        for path in config::watched() {
            let file = gio::File::for_path(&path);
            let m = match file.monitor_file(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE) {
                Ok(m) => m,
                Err(e) => {
                    eprintln!("titan-shell: home: not watching {}: {e}", path.display());
                    continue;
                }
            };
            let me = Rc::downgrade(self);
            m.connect_changed(move |_, _, _, event| {
                use gio::FileMonitorEvent as E;
                if matches!(event, E::AttributeChanged | E::PreUnmount | E::Unmounted) {
                    return;
                }
                if let Some(hw) = me.upgrade() {
                    hw.reload_apps_in(APPS_SETTLE_MS);
                }
            });
            self.monitors.borrow_mut().push(m);
        }
    }

    fn phys_start(self: &Rc<Self>) {
        if self.phys.borrow().is_some() {
            return;
        }
        self.phys_last.set(now_ms());
        let me = Rc::downgrade(self);
        let id = glib::timeout_add_local(Duration::from_millis(16), move || {
            let Some(hw) = me.upgrade() else { return glib::ControlFlow::Break };
            let now = now_ms();
            let dt = (now - hw.phys_last.get()) / 1000.0;
            hw.phys_last.set(now);
            let busy = hw.with(|h| h.phys(dt));
            hw.redraw();
            if busy {
                glib::ControlFlow::Continue
            } else {
                hw.phys.replace(None);
                glib::ControlFlow::Break
            }
        });
        self.phys.replace(Some(id));
    }

    fn open(self: &Rc<Self>, what: Open) {
        match what {
            Open::App(a) => {
                // brought forward if it runs (titan-comp answers whether), else started. Home
                // stays until the app is there (`activated ID 1`, or its first frame: `mapped`),
                // so nothing of the app behind shows meanwhile; without titan-comp (Weston) it
                // steps aside at once, as before. Opened from its tile, the tile floats up to the
                // middle and the app grows out of it (start_launch; titan-comp's launch.rs).
                let id = self.with(|h| app_id_of(&h.apps[a]));
                if self.link.borrow().is_some() {
                    self.start_launch(a, &id);
                }
                let asked = self.link.borrow().as_ref().is_some_and(|l| l.send(&format!("activate {id}")));
                if asked {
                    self.activating.replace(Some((id, a)));
                } else {
                    self.with(|h| app_launch(&h.apps[a]));
                    self.hide();
                }
            }
            Open::Page(p) => {
                self.with(|h| h.go_page(p));
                self.phys_start();
                self.redraw();
            }
        }
    }

    /// an app opening from its tile: the tile lifts, titan-comp is told where it hovers
    fn start_launch(self: &Rc<Self>, app: usize, id: &str) {
        let found = self.with(|h| {
            let i = h.tiles.iter().position(|t| t.app == Some(app) && t.page == h.page)
                .or_else(|| h.tiles.iter().position(|t| t.app == Some(app)))?;
            let img = h.tiles[i].cache.clone()?;
            let from = h.tile_pos(&h.tiles[i]);
            h.launching = Some(Launching { tile: i, img, flipped: false, from, start: now_ms(), back: None, mapped_at: None, dim: true });
            Some((h.launch_rect(), h.export_tile(i, "launch")))
        });
        let Some(((x, y, w, hh), img)) = found else { return };
        if let Some(l) = self.link.borrow().as_ref() {
            // the tile's picture too: titan-comp turns it over into the app (its flip.rs)
            let img = img.map(|p| format!(" {p}")).unwrap_or_default();
            l.send(&format!("launch {id} {x:.0} {y:.0} {w:.0} {hh:.0}{img}"));
        }
        self.launch_timer_start();
    }

    /// the floating tile's clock: on its way, hovering, or back into its slot (`launching`)
    fn launch_timer_start(self: &Rc<Self>) {
        if self.launch_timer.borrow().is_some() {
            return;
        }
        let me = Rc::downgrade(self);
        let id = glib::timeout_add_local(Duration::from_millis(16), move || {
            let Some(hw) = me.upgrade() else { return glib::ControlFlow::Break };
            hw.redraw();
            let now = now_ms();
            let (gone, give_up, hide) = hw.with(|h| match h.launching.as_ref() {
                None => (true, false, false),
                Some(l) => match l.back {
                    Some(b) => {
                        if now - b >= LAUNCH_BACK_MS {
                            h.launching = None;
                            (true, false, false)
                        } else {
                            (false, false, false)
                        }
                    }
                    None => (
                        false,
                        now - l.start > LAUNCH_GIVE_UP_MS,
                        l.mapped_at.is_some_and(|m| now - m > LAUNCH_MAPPED_MS),
                    ),
                },
            });
            if give_up {
                // nothing came: back into its slot
                hw.with(|h| h.launching.as_mut().unwrap().back = Some(now));
            }
            if hide {
                hw.hide_now();
            }
            if gone {
                hw.launch_timer.replace(None);
                hw.redraw();
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
        self.launch_timer.replace(Some(id));
    }

    /// Home away at once (the opened app has grown over it)
    fn hide_now(self: &Rc<Self>) {
        eprintln!("titan-shell: home: hidden at once");
        if let Some(id) = self.anim.take() {
            id.remove();
        }
        self.with(|h| {
            h.launching = None;
            h.progress = 0.0;
            h.animating = false;
            h.anim_to = 0.0;
            h.tiles.iter_mut().for_each(|t| t.wt.reset());
            h.pills.iter_mut().for_each(|p| p.wt.reset());
        });
        self.win.set_visible(false);
    }

    /// what titan-comp says
    fn comp_event(self: &Rc<Self>, line: &str) {
        // (in the journal: what Home was told, and whether it was up)
        let (vis, progress, to) = (self.win.is_visible(), self.with(|h| h.progress), self.with(|h| h.anim_to));
        eprintln!("titan-shell: home: event {line:?} (window {}, progress {progress:.2} -> {to:.0})", if vis { "shown" } else { "hidden" });
        let mut w = line.split_whitespace();
        match (w.next(), w.next(), w.next()) {
            (Some("home" | "no-windows"), _, _) => self.show(),
            // no windows and no Home at titan-comp's end: Home's window made again
            (Some("home-gone"), _, _) => {
                self.hide_now();
                self.show();
            }
            (Some("idle" | "lock"), _, _) => {} // the lock screen's (lock.rs)
            (Some("fullscreen"), _, _) => {}   // quick settings' (comp::note_event)
            // a new app window: Home steps aside (unless it's the one asked for, already going)
            (Some("mapped"), _, _) => {
                if self.with(|h| h.launching.is_some()) {
                    // the opening app grows out of its tile first (`expanded`); a fallback if not
                    self.with(|h| {
                        if let Some(l) = h.launching.as_mut() {
                            l.mapped_at.get_or_insert(now_ms());
                        }
                    });
                } else if self.win.is_visible() && self.with(|h| h.anim_to != 0.0) {
                    self.hide();
                }
            }
            (Some("expanded"), _, _) => self.hide_now(),
            // titan-comp turns the opening app's card over (its flip.rs): the lifted tile goes
            (Some("flipping"), _, _) => {
                self.with(|h| {
                    if let Some(l) = h.launching.as_mut() {
                        l.flipped = true;
                    }
                });
                self.redraw();
            }
            // a sideways swipe on the QWERTY touchpad (titan-comp's pad.rs): a page, as Left
            // and Right do; not while a tile or the page is held by a finger
            (Some("pad-page"), Some(dir), _) => {
                if self.win.is_visible() && !self.with(|h| h.busy()) {
                    let p = self.with(|h| h.page as i64 + if dir == "next" { 1 } else { -1 });
                    self.open(Open::Page(p));
                }
            }
            // an app closing: titan-comp shrinks its last frame into its tile (close.rs)
            (Some("closing"), Some(n), _) => {
                let Ok(serial) = n.parse::<u32>() else { return };
                let names: Vec<&str> = line.split_whitespace().skip(2).collect();
                let at = self.with(|h| h.closing(serial, &names));
                let reply = match at {
                    Some((x, y, w, h, img)) => {
                        let img = img.map(|p| format!(" {p}")).unwrap_or_default();
                        format!("dock {serial} {x:.1} {y:.1} {w:.1} {h:.1}{img}")
                    }
                    None => format!("dock {serial} none"),
                };
                if let Some(l) = self.link.borrow().as_ref() {
                    l.send(&reply);
                }
                self.redraw();
            }
            (Some("docked"), Some(n), landed) => {
                if let Ok(serial) = n.parse::<u32>() {
                    if self.with(|h| h.docked(serial, landed == Some("1"))) {
                        self.launch_timer_start();
                    }
                    self.phys_start();
                    self.redraw();
                }
            }
            // picked in the switcher (which covers the screen while its app grows back): the
            // app, not Home, is what's left when it closes
            (Some("raised"), _, _) => {
                if self.win.is_visible() {
                    self.hide_now();
                }
            }
            (Some("activated"), Some(id), Some(found)) => {
                let pending = self.activating.take();
                if let Some((want, a)) = pending
                    && want == id
                {
                    if found == "0" {
                        // not running: started; Home steps aside at its first frame (`mapped`)
                        self.with(|h| app_launch(&h.apps[a]));
                    } else if self.with(|h| h.launching.is_none()) {
                        // raised: it's there now (from its tile: it grows out of it first)
                        self.hide();
                    }
                }
            }
            _ => eprintln!("titan-shell: from titan-comp: {line:?}"),
        }
    }

    fn key(self: &Rc<Self>, keyval: gdk::Key, code: u32) -> bool {
        if !self.win.is_visible() || self.with(|h| h.progress < 0.5) {
            return false;
        }
        if self.with(|h| h.launching.is_some()) {
            return true; // an app is opening
        }
        const KEY_COMPOSE: u32 = 127 + 8; // Sym, as an X keycode
        const KEY_BACK: u32 = 158 + 8;
        let name = keyval.name().map(|n| n.to_string()).unwrap_or_default();
        if code == KEY_COMPOSE && self.with(|h| h.settings_page.is_some()) {
            let p = self.with(|h| if h.page >= h.settings_page.unwrap() { 0 } else { h.settings_page.unwrap() as i64 });
            self.open(Open::Page(p));
        } else if code == KEY_BACK || name == "Escape" || name == "BackSpace" {
            self.open(Open::Page(0));
        } else if name == "Left" || name == "Right" {
            let p = self.with(|h| h.page as i64 + if name == "Right" { 1 } else { -1 });
            self.open(Open::Page(p));
        } else if let Some(c) = keyval.to_unicode().filter(|c| c.is_ascii())
            && let Some(t) = self.with(|h| h.tile_by_key(c.to_ascii_lowercase()))
        {
            // the tile's water jumps as if tapped
            self.with(|h| h.tiles[t].wt.splash(1.2));
            self.phys_start();
            let o = self.with(|h| h.tile_open(t));
            self.open(o);
        } else {
            return false;
        }
        true
    }
}

pub fn home(app: &gtk::Application) -> Rc<HomeWindow> {
    let win = gtk::ApplicationWindow::new(app);
    win.set_title(Some("titan-home"));
    // the whole screen, over apps, under the top bar (on the overlay layer)
    layer::init(&win, Layer::Top, "titan-home", &[Edge::Top, Edge::Bottom, Edge::Left, Edge::Right], -1, Keyboard::Exclusive);
    win.set_default_size(720, 720);
    let view: HomeView = glib::Object::new();
    view.set_hexpand(true);
    view.set_vexpand(true);
    view.imp().home.replace(Some(Home::new()));
    win.set_child(Some(&view));
    let hw = Rc::new(HomeWindow {
        win: win.clone(),
        view: view.clone(),
        anim: RefCell::new(None),
        phys: RefCell::new(None),
        flip: RefCell::new(None),
        trans_timer: RefCell::new(None),
        launch_timer: RefCell::new(None),
        hold: RefCell::new(None),
        phys_last: Cell::new(0.0),
        link: RefCell::new(None),
        activating: RefCell::new(None),
        monitors: RefCell::new(Vec::new()),
        apps_timer: RefCell::new(None),
    });
    hw.watch_config();
    // apps' pills: a change reads them again
    let me = Rc::downgrade(&hw);
    let store = crate::glance::serve(move || {
        if let Some(hw) = me.upgrade()
            && hw.with(|h| h.read_glance())
        {
            hw.redraw();
        }
    });
    hw.with(|h| h.posted = Some(store));
    let me = Rc::downgrade(&hw);
    let link = crate::comp::Link::new(move |line| {
        crate::comp::note_event(line);
        if let Some(hw) = me.upgrade() {
            hw.comp_event(line);
        }
    });
    crate::comp::set_link(&link);
    hw.link.replace(Some(link));

    // touch and the pointer: press, drag, release
    let drag = gtk::GestureDrag::new();
    let me = Rc::downgrade(&hw);
    drag.connect_drag_begin(move |_, x, y| {
        let Some(hw) = me.upgrade() else { return };
        if hw.with(|h| h.progress < 1.0) {
            return;
        }
        let pressed = hw.with(|h| {
            h.press(x, y);
            h.press.filter(|&i| h.tiles[i].app.is_some())
        });
        if let Some(id) = hw.hold.take() {
            id.remove();
        }
        if let Some(i) = pressed {
            let me = Rc::downgrade(&hw);
            let id = glib::timeout_add_local_once(Duration::from_millis(HOLD_MS), move || {
                let Some(hw) = me.upgrade() else { return };
                hw.hold.replace(None);
                if hw.with(|h| h.try_hold(i)) {
                    // a tick: it's lifted, move it
                    if std::path::Path::new("/usr/local/bin/titan-vibrate").exists()
                        && let Ok(mut c) = std::process::Command::new("/usr/local/bin/titan-vibrate").arg("tick").stdin(std::process::Stdio::null()).spawn()
                    {
                        std::thread::spawn(move || c.wait());
                    }
                    hw.phys_start();
                    hw.redraw();
                }
            });
            hw.hold.replace(Some(id));
        }
        hw.phys_start();
    });
    let me = Rc::downgrade(&hw);
    drag.connect_drag_update(move |g, dx, dy| {
        let Some(hw) = me.upgrade() else { return };
        let Some((x0, y0)) = g.start_point() else { return };
        hw.with(|h| h.drag(x0 + dx, y0 + dy));
        hw.phys_start();
        hw.redraw();
    });
    let me = Rc::downgrade(&hw);
    drag.connect_drag_end(move |_, _, _| {
        let Some(hw) = me.upgrade() else { return };
        if let Some(id) = hw.hold.take() {
            id.remove();
        }
        let what = hw.with(|h| {
            let (x, y) = (h.last_x, h.last_y);
            h.release(x, y)
        });
        hw.phys_start();
        if let Some(w) = what {
            hw.open(w);
        }
    });
    view.add_controller(drag);
    let keys = gtk::EventControllerKey::new();
    let me = Rc::downgrade(&hw);
    keys.connect_key_pressed(move |_, keyval, code, _| {
        let Some(hw) = me.upgrade() else { return glib::Propagation::Proceed };
        if hw.key(keyval, code) { glib::Propagation::Stop } else { glib::Propagation::Proceed }
    });
    win.add_controller(keys);

    // the clock and the glance pills, every second; the cards' flips at 60 fps
    let me = Rc::downgrade(&hw);
    glib::timeout_add_local(Duration::from_secs(1), move || {
        let Some(hw) = me.upgrade() else { return glib::ControlFlow::Break };
        let shown = hw.win.is_visible() && hw.with(|h| h.progress > 0.0);
        let (redraw, flips) = hw.with(|h| h.clock_tick(shown));
        if redraw {
            hw.redraw();
        }
        if flips && hw.flip.borrow().is_none() {
            let me2 = Rc::downgrade(&hw);
            let id = glib::timeout_add_local(Duration::from_millis(16), move || {
                let Some(hw) = me2.upgrade() else { return glib::ControlFlow::Break };
                hw.redraw();
                if hw.with(|h| h.flip_start.iter().all(|f| *f == 0.0)) {
                    hw.flip.replace(None);
                    return glib::ControlFlow::Break;
                }
                glib::ControlFlow::Continue
            });
            hw.flip.replace(Some(id));
        }
        glib::ControlFlow::Continue
    });
    hw
}
