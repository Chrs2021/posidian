//! Painting with Cairo into textures (titan_water4.wallpaper_texture, icon_texture, _svg_path,
//! _arc, Wallpaper; titan_ui4.wallpaper_texture), drawn exactly as the Python does so the two
//! libraries match pixel for pixel.

use gtk::{cairo, gdk, gdk_pixbuf, glib, graphene, prelude::*, subclass::prelude::*};
use std::f64::consts::PI;

use crate::{assets, theme};

/// "#RRGGBB" -> (r, g, b) in 0..1
pub fn rgb(spec: &str) -> (f64, f64, f64) {
    let h = spec.trim_start_matches('#');
    let c = |i: usize| u8::from_str_radix(h.get(i..i + 2).unwrap_or("00"), 16).unwrap_or(0) as f64 / 255.0;
    (c(0), c(2), c(4))
}

/// a Cairo ARGB32 surface as a texture (premultiplied BGRA in memory, as Cairo keeps it)
fn texture_of(surf: cairo::ImageSurface) -> gdk::Texture {
    let (w, h, stride) = (surf.width(), surf.height(), surf.stride() as usize);
    surf.flush();
    let data = surf.take_data().expect("the surface is ours alone").to_vec();
    gdk::MemoryTexture::new(w, h, gdk::MemoryFormat::B8g8r8a8Premultiplied, &glib::Bytes::from_owned(data), stride)
        .upcast()
}

/// A board wallpaper ("aurora", "lagoon", "dusk") as a texture: CSS radial gradients (ellipses
/// sized in % of the box) over a linear one
pub fn wallpaper_texture(name: &str, w: i32, h: i32) -> gdk::Texture {
    let r = assets::wallpapers().get(name).or_else(|| assets::wallpapers().get("aurora")).expect("wallpapers.json");
    let surf = cairo::ImageSurface::create(cairo::Format::ARgb32, w, h).expect("a surface");
    {
        let cr = cairo::Context::new(&surf).expect("a context");
        let (wf, hf) = (w as f64, h as f64);
        let a = (r.angle - 90.0).to_radians();
        let (dx, dy) = (a.cos(), a.sin());
        let half = (dx.abs() * wf + dy.abs() * hf) / 2.0;
        let lg = cairo::LinearGradient::new(wf / 2.0 - dx * half, hf / 2.0 - dy * half, wf / 2.0 + dx * half, hf / 2.0 + dy * half);
        for (off, col) in &r.base {
            let (cr_, cg, cb) = rgb(col);
            lg.add_color_stop_rgb(*off, cr_, cg, cb);
        }
        let _ = cr.set_source(&lg);
        let _ = cr.paint();
        // CSS paints the first wash on top
        for (rx, ry, x, y, col, stop) in r.washes.iter().rev() {
            let (cr_, cg, cb) = rgb(col);
            let _ = cr.save();
            cr.translate(x * wf, y * hf);
            cr.scale(rx * wf, ry * hf);
            let rg = cairo::RadialGradient::new(0.0, 0.0, 0.0, 0.0, 0.0, 1.0);
            rg.add_color_stop_rgba(0.0, cr_, cg, cb, 1.0);
            rg.add_color_stop_rgba(*stop, cr_, cg, cb, 0.0);
            let _ = cr.set_source(&rg);
            let _ = cr.paint();
            let _ = cr.restore();
        }
    }
    texture_of(surf)
}

/// The Home wallpaper as a texture, w x h (an image cropped to fill), as titan_ui4's
pub fn home_texture(w: i32, h: i32) -> gdk::Texture {
    match theme::home_wallpaper() {
        theme::HomeWallpaper::Image(path) => {
            if let Ok(pb) = gdk_pixbuf::Pixbuf::from_file(&path) {
                let k = (w as f64 / pb.width() as f64).max(h as f64 / pb.height() as f64);
                let sw = w.max((pb.width() as f64 * k).round() as i32);
                let sh = h.max((pb.height() as f64 * k).round() as i32);
                if let Some(pb) = pb.scale_simple(sw, sh, gdk_pixbuf::InterpType::Bilinear) {
                    let pb = pb.new_subpixbuf((sw - w) / 2, (sh - h) / 2, w, h);
                    return gdk::Texture::for_pixbuf(&pb);
                }
            }
            wallpaper_texture("aurora", w, h)
        }
        theme::HomeWallpaper::Color(v) => {
            let px = [(v >> 16 & 255) as u8, (v >> 8 & 255) as u8, (v & 255) as u8];
            let data: Vec<u8> = px.iter().copied().cycle().take((w * h * 3) as usize).collect();
            gdk::MemoryTexture::new(w, h, gdk::MemoryFormat::R8g8b8, &glib::Bytes::from_owned(data), (w * 3) as usize)
                .upcast()
        }
        theme::HomeWallpaper::Wall(name) => wallpaper_texture(&name, w, h),
    }
}

/// A 24-unit SVG stroke icon (the board's), white (or `color`), with its soft shadow (unless
/// not `shadow`), rasterised once at 2x for the GL renderer to scale: (the texture, its size in
/// px with the padding the shadow needs)
pub fn icon_texture(path_d: &str, size: i32, stroke: f64, color: &str, shadow: bool) -> (gdk::Texture, i32) {
    let (scale, pad) = (2, 6);
    let px = (size + 2 * pad) * scale;
    let surf = cairo::ImageSurface::create(cairo::Format::ARgb32, px, px).expect("a surface");
    {
        let cr = cairo::Context::new(&surf).expect("a context");
        let (r, g, b) = rgb(color);
        let passes: &[bool] = if shadow { &[true, false] } else { &[false] };
        for &under in passes {
            let _ = cr.save();
            cr.scale(scale as f64, scale as f64);
            cr.translate(pad as f64, pad as f64 + if under { 1.0 } else { 0.0 });
            cr.scale(size as f64 / 24.0, size as f64 / 24.0);
            svg_path(&cr, path_d);
            cr.set_line_width(stroke);
            cr.set_line_cap(cairo::LineCap::Round);
            cr.set_line_join(cairo::LineJoin::Round);
            if under {
                cr.set_source_rgba(0.0, 0.0, 0.0, 0.30);
            } else {
                cr.set_source_rgb(r, g, b);
            }
            let _ = cr.stroke();
            let _ = cr.restore();
        }
    }
    (texture_of(surf), size + 2 * pad)
}

/// the tokens of an SVG path: commands and numbers (titan_water4's regex,
/// `[MmLlHhVvCcAaZz]|-?\d*\.?\d+(?:e-?\d+)?`)
fn tokens(d: &str) -> Vec<String> {
    let b = d.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i] as char;
        if "MmLlHhVvCcAaZz".contains(c) {
            out.push(c.to_string());
            i += 1;
            continue;
        }
        let start = i;
        let mut j = i;
        if j < b.len() && b[j] == b'-' {
            j += 1;
        }
        let ds = j;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        let mut ok = j > ds;
        if j < b.len() && b[j] == b'.' && j + 1 < b.len() && b[j + 1].is_ascii_digit() {
            j += 1;
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            ok = true;
        }
        if ok && j < b.len() && b[j] == b'e' {
            let mut k = j + 1;
            if k < b.len() && b[k] == b'-' {
                k += 1;
            }
            if k < b.len() && b[k].is_ascii_digit() {
                while k < b.len() && b[k].is_ascii_digit() {
                    k += 1;
                }
                j = k;
            }
        }
        if ok {
            out.push(d[start..j].to_string());
            i = j;
        } else {
            i += 1;
        }
    }
    out
}

/// the subset of SVG path syntax the board's icons use: M L H V C A Z, absolute and relative
pub fn svg_path(cr: &cairo::Context, d: &str) {
    let toks = tokens(d);
    let mut i = 0;
    let mut cmd = 'M';
    let (mut x, mut y, mut sx, mut sy) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
    let num = |i: &mut usize| -> f64 {
        *i += 1;
        toks.get(*i - 1).and_then(|t| t.parse().ok()).unwrap_or(0.0)
    };
    while i < toks.len() {
        if let Some(c) = toks[i].chars().next().filter(|c| c.is_ascii_alphabetic()) {
            cmd = c;
            i += 1;
            if cmd == 'Z' || cmd == 'z' {
                cr.close_path();
                x = sx;
                y = sy;
                continue;
            }
        }
        let rel = cmd.is_ascii_lowercase();
        match cmd.to_ascii_uppercase() {
            'M' => {
                let (nx, ny) = (num(&mut i), num(&mut i));
                (x, y) = if rel { (x + nx, y + ny) } else { (nx, ny) };
                cr.move_to(x, y);
                (sx, sy) = (x, y);
                cmd = if rel { 'l' } else { 'L' };
            }
            'L' => {
                let (nx, ny) = (num(&mut i), num(&mut i));
                (x, y) = if rel { (x + nx, y + ny) } else { (nx, ny) };
                cr.line_to(x, y);
            }
            'H' => {
                let nx = num(&mut i);
                x = if rel { x + nx } else { nx };
                cr.line_to(x, y);
            }
            'V' => {
                let ny = num(&mut i);
                y = if rel { y + ny } else { ny };
                cr.line_to(x, y);
            }
            'C' => {
                let mut p = [0.0; 6];
                for (j, v) in p.iter_mut().enumerate() {
                    *v = num(&mut i) + if rel { if j % 2 == 0 { x } else { y } } else { 0.0 };
                }
                cr.curve_to(p[0], p[1], p[2], p[3], p[4], p[5]);
                (x, y) = (p[4], p[5]);
            }
            'A' => {
                let (rx, ry, rot) = (num(&mut i), num(&mut i), num(&mut i));
                let (large, sweep) = (num(&mut i) as i32, num(&mut i) as i32);
                let (mut nx, mut ny) = (num(&mut i), num(&mut i));
                if rel {
                    nx += x;
                    ny += y;
                }
                arc(cr, x, y, rx, ry, rot, large, sweep, nx, ny);
                (x, y) = (nx, ny);
            }
            _ => i += 1,
        }
    }
}

/// SVG endpoint arc -> Cairo (circular arcs suffice for the icons)
#[allow(clippy::too_many_arguments)]
fn arc(cr: &cairo::Context, x1: f64, y1: f64, rx: f64, ry: f64, _phi: f64, fa: i32, fs: i32, x2: f64, y2: f64) {
    if rx == 0.0 || ry == 0.0 {
        cr.line_to(x2, y2);
        return;
    }
    let (dx, dy) = ((x1 - x2) / 2.0, (y1 - y2) / 2.0);
    let d2 = dx * dx + dy * dy;
    let r = rx.max(d2.sqrt());
    let h = (r * r - d2).max(0.0).sqrt();
    let (mx, my) = ((x1 + x2) / 2.0, (y1 + y2) / 2.0);
    let ln = if d2.sqrt() == 0.0 { 1.0 } else { d2.sqrt() };
    let (ux, uy) = (-dy / ln, dx / ln);
    let sgn = if fa != fs { -1.0 } else { 1.0 };
    let (cx, cy) = (mx + sgn * h * ux, my + sgn * h * uy);
    let a1 = (y1 - cy).atan2(x1 - cx);
    let a2 = (y2 - cy).atan2(x2 - cx);
    if fs != 0 {
        cr.arc(cx, cy, r, a1, a2);
    } else {
        cr.arc_negative(cx, cy, r, a1, a2);
    }
    let _ = PI;
}

// ---- the Wallpaper widget: draws a texture filling it; a window's root ----

mod imp {
    use super::*;
    use std::cell::RefCell;

    #[derive(Default)]
    pub struct Wallpaper {
        pub texture: RefCell<Option<gdk::Texture>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Wallpaper {
        const NAME: &'static str = "TitanWallpaper";
        type Type = super::Wallpaper;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for Wallpaper {}

    impl WidgetImpl for Wallpaper {
        fn snapshot(&self, s: &gtk::Snapshot) {
            let w = self.obj();
            if let Some(t) = self.texture.borrow().as_ref() {
                s.append_texture(t, &graphene::Rect::new(0.0, 0.0, w.width() as f32, w.height() as f32));
            }
        }
    }
}

glib::wrapper! {
    pub struct Wallpaper(ObjectSubclass<imp::Wallpaper>) @extends gtk::Widget;
}

impl Wallpaper {
    pub fn new(texture: &gdk::Texture) -> Self {
        let w: Self = glib::Object::new();
        w.imp().texture.replace(Some(texture.clone()));
        w
    }

    pub fn texture(&self) -> Option<gdk::Texture> {
        self.imp().texture.borrow().clone()
    }
}

#[cfg(test)]
mod tests {
    use super::tokens;

    #[test]
    fn tokens_as_the_python_regex() {
        assert_eq!(tokens("M11 4a7 7 0 1 0 0 14zM20 20l-4-4"), ["M", "11", "4", "a", "7", "7", "0", "1", "0", "0", "14", "z", "M", "20", "20", "l", "-4", "-4"]);
        assert_eq!(tokens("M5 12h.01M12 12h.01"), ["M", "5", "12", "h", ".01", "M", "12", "12", "h", ".01"]);
        assert_eq!(tokens("M19.5 12a7.5 7.5 0 1 1-2.2-5.3"), ["M", "19.5", "12", "a", "7.5", "7.5", "0", "1", "1", "-2.2", "-5.3"]);
    }
}
