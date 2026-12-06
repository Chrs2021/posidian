//! Cairo drawing shared by Home and the lock screen, ported call for call from Weston's shell
//! client (titan-weston.patch, clients/desktop-shell.c: draw_rounded_rect, box_blur,
//! home_shadow, home_inset, svg_path, home_svg_icon, home_font, home_text_*, home_keycap,
//! draw_icon), so the new shell draws exactly what Weston's did.

use gtk::cairo::{self, Context, Format, ImageSurface};
use std::f64::consts::PI;

pub const FONT: &str = "Atkinson Hyperlegible";
pub const MONO: &str = "IBM Plex Mono SmBld";

pub fn rounded_rect(cr: &Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -PI / 2.0, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, PI / 2.0);
    cr.arc(x + r, y + h - r, r, PI / 2.0, PI);
    cr.arc(x + r, y + r, r, PI, 3.0 * PI / 2.0);
    cr.close_path();
}

fn chans(rgb: u32) -> (f64, f64, f64) {
    (((rgb >> 16) & 0xff) as f64 / 255.0, ((rgb >> 8) & 0xff) as f64 / 255.0, (rgb & 0xff) as f64 / 255.0)
}

pub fn set_rgb_a(cr: &Context, rgb: u32, a: f64) {
    let (r, g, b) = chans(rgb);
    cr.set_source_rgba(r, g, b, a);
}

pub fn stop_rgb_a(p: &cairo::Gradient, at: f64, rgb: u32, a: f64) {
    let (r, g, b) = chans(rgb);
    p.add_color_stop_rgba(at, r, g, b, a);
}

/// box blur, `passes` times (3 is close to a Gaussian): every channel of an A8 (bpp 1) or
/// ARGB32 (bpp 4) image
pub fn box_blur(px: &mut [u8], w: usize, h: usize, stride: usize, bpp: usize, r: i32, passes: i32) {
    if r < 1 {
        return;
    }
    let n = w.max(h);
    let (mut line, mut out) = (vec![0u8; n], vec![0u8; n]);
    let win = (2 * r + 1) as i32;
    let clamp = |i: i64, len: usize| i.clamp(0, len as i64 - 1) as usize;
    for _ in 0..passes {
        for k in 0..bpp {
            for y in 0..h {
                let row = y * stride + k;
                for x in 0..w {
                    line[x] = px[row + x * bpp];
                }
                let mut sum: i32 = 0;
                for i in -r..=r {
                    sum += line[clamp(i as i64, w)] as i32;
                }
                for x in 0..w {
                    out[x] = (sum / win) as u8;
                    sum += line[clamp(x as i64 + r as i64 + 1, w)] as i32;
                    sum -= line[clamp(x as i64 - r as i64, w)] as i32;
                }
                for x in 0..w {
                    px[row + x * bpp] = out[x];
                }
            }
            for x in 0..w {
                let col = x * bpp + k;
                for y in 0..h {
                    line[y] = px[col + y * stride];
                }
                let mut sum: i32 = 0;
                for i in -r..=r {
                    sum += line[clamp(i as i64, h)] as i32;
                }
                for y in 0..h {
                    out[y] = (sum / win) as u8;
                    sum += line[clamp(y as i64 + r as i64 + 1, h)] as i32;
                    sum -= line[clamp(y as i64 - r as i64, h)] as i32;
                }
                for y in 0..h {
                    px[col + y * stride] = out[y];
                }
            }
        }
    }
}

/// the box radius whose three passes blur like a Gaussian of this sigma
pub fn blur_radius(sigma: f64) -> i32 {
    (((4.0 * sigma * sigma + 1.0).sqrt() - 1.0) / 2.0).round() as i32
}

/// blur an image surface in place (it must have no other users)
pub fn blur_surface(s: &mut ImageSurface, bpp: usize, r: i32, passes: i32) {
    s.flush();
    let (w, h, stride) = (s.width() as usize, s.height() as usize, s.stride() as usize);
    if let Ok(mut d) = s.data() {
        box_blur(&mut d, w, h, stride, bpp, r, passes);
    }
}

/// a CSS box-shadow (outer: only outside the box) of a rounded box
pub fn shadow(cr: &Context, x: f64, y: f64, w: f64, hh: f64, r: f64, dy: f64, blur: f64, alpha: f64) {
    let f = if blur > 16.0 { 0.25 } else { 0.5 };
    let pad = blur + 2.0;
    let (sw, sh) = (((w + 2.0 * pad) * f).ceil() as i32, ((hh + 2.0 * pad) * f).ceil() as i32);
    let Ok(mut s) = ImageSurface::create(Format::A8, sw, sh) else { return };
    {
        let c = Context::new(&s).unwrap();
        c.scale(f, f);
        rounded_rect(&c, pad, pad, w, hh, r);
        c.set_source_rgba(0.0, 0.0, 0.0, 1.0);
        let _ = c.fill();
    }
    blur_surface(&mut s, 1, blur_radius(blur / 2.0 * f), 3);
    s.mark_dirty();
    let _ = cr.save();
    cr.rectangle(x - 2.0 * pad, y - 2.0 * pad + dy, w + 4.0 * pad, hh + 4.0 * pad);
    rounded_rect(cr, x, y, w, hh, r);
    cr.set_fill_rule(cairo::FillRule::EvenOdd);
    cr.clip();
    cr.translate(x - pad, y - pad + dy);
    cr.scale(1.0 / f, 1.0 / f);
    cr.set_source_rgba(0.0, 0.0, 0.0, alpha);
    let _ = cr.mask_surface(&s, 0.0, 0.0);
    let _ = cr.restore();
}

/// a CSS inset box-shadow with no blur: a sliver along the top (dy > 0) or the bottom (dy < 0)
pub fn inset(cr: &Context, x: f64, y: f64, w: f64, hh: f64, r: f64, dy: f64, alpha: f64) {
    let _ = cr.save();
    rounded_rect(cr, x, y, w, hh, r);
    cr.clip();
    rounded_rect(cr, x, y, w, hh, r);
    rounded_rect(cr, x, y + dy, w, hh, r);
    cr.set_fill_rule(cairo::FillRule::EvenOdd);
    cr.set_source_rgba(1.0, 1.0, 1.0, alpha);
    let _ = cr.fill();
    let _ = cr.restore();
}

// ---- SVG path data (all commands, absolute and relative) ----

fn svg_num(p: &[u8], i: &mut usize) -> Option<f64> {
    while *i < p.len() && matches!(p[*i], b' ' | b',' | b'\t' | b'\n') {
        *i += 1;
    }
    // strtod: sign, digits, a dot, digits, an exponent
    let start = *i;
    let mut j = *i;
    if j < p.len() && (p[j] == b'+' || p[j] == b'-') {
        j += 1;
    }
    let mut digits = false;
    while j < p.len() && p[j].is_ascii_digit() {
        j += 1;
        digits = true;
    }
    if j < p.len() && p[j] == b'.' {
        j += 1;
        while j < p.len() && p[j].is_ascii_digit() {
            j += 1;
            digits = true;
        }
    }
    if !digits {
        return None;
    }
    if j < p.len() && (p[j] == b'e' || p[j] == b'E') {
        let mut k = j + 1;
        if k < p.len() && (p[k] == b'+' || p[k] == b'-') {
            k += 1;
        }
        if k < p.len() && p[k].is_ascii_digit() {
            while k < p.len() && p[k].is_ascii_digit() {
                k += 1;
            }
            j = k;
        }
    }
    *i = j;
    std::str::from_utf8(&p[start..j]).ok()?.parse().ok()
}

#[allow(clippy::too_many_arguments)]
fn svg_arc(cr: &Context, x1: f64, y1: f64, rx: f64, ry: f64, phi: f64, large: bool, sweep: bool, x2: f64, y2: f64) {
    let (mut rx, mut ry) = (rx.abs(), ry.abs());
    if rx == 0.0 || ry == 0.0 || (x1 == x2 && y1 == y2) {
        cr.line_to(x2, y2);
        return;
    }
    let phi = phi * PI / 180.0;
    let (cp, sp) = (phi.cos(), phi.sin());
    let (dx, dy) = ((x1 - x2) / 2.0, (y1 - y2) / 2.0);
    let x1p = cp * dx + sp * dy;
    let y1p = -sp * dx + cp * dy;
    let lam = x1p * x1p / (rx * rx) + y1p * y1p / (ry * ry);
    if lam > 1.0 {
        rx *= lam.sqrt();
        ry *= lam.sqrt();
    }
    let mut s = (rx * rx * ry * ry - rx * rx * y1p * y1p - ry * ry * x1p * x1p) / (rx * rx * y1p * y1p + ry * ry * x1p * x1p);
    s = s.max(0.0).sqrt();
    if large == sweep {
        s = -s;
    }
    let cxp = s * rx * y1p / ry;
    let cyp = -s * ry * x1p / rx;
    let cx = cp * cxp - sp * cyp + (x1 + x2) / 2.0;
    let cy = sp * cxp + cp * cyp + (y1 + y2) / 2.0;
    let t1 = ((y1p - cyp) / ry).atan2((x1p - cxp) / rx);
    let mut dt = ((-y1p - cyp) / ry).atan2((-x1p - cxp) / rx) - t1;
    if sweep && dt < 0.0 {
        dt += 2.0 * PI;
    } else if !sweep && dt > 0.0 {
        dt -= 2.0 * PI;
    }
    let _ = cr.save();
    cr.translate(cx, cy);
    cr.rotate(phi);
    cr.scale(rx, ry);
    if dt > 0.0 {
        cr.arc(0.0, 0.0, 1.0, t1, t1 + dt);
    } else {
        cr.arc_negative(0.0, 0.0, 1.0, t1, t1 + dt);
    }
    let _ = cr.restore();
}

pub fn svg_path(cr: &Context, d: &str) {
    const CMDS: &[u8] = b"MLHVCSQTAZ";
    const NARGS: [usize; 10] = [2, 2, 1, 1, 6, 4, 4, 2, 7, 0];
    let p = d.as_bytes();
    let (mut x, mut y, mut sx, mut sy, mut kx, mut ky) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    let mut a = [0.0f64; 7];
    let (mut cmd, mut last) = (0u8, 0u8);
    let mut i = 0;
    cr.new_path();
    loop {
        while i < p.len() && matches!(p[i], b' ' | b',' | b'\t' | b'\n') {
            i += 1;
        }
        if i >= p.len() {
            break;
        }
        if p[i].is_ascii_alphabetic() {
            cmd = p[i];
            i += 1;
        } else if cmd == 0 {
            return;
        }
        let up = cmd.to_ascii_uppercase();
        let Some(q) = CMDS.iter().position(|c| *c == up) else { return };
        for v in a.iter_mut().take(NARGS[q]) {
            match svg_num(p, &mut i) {
                Some(n) => *v = n,
                None => return,
            }
        }
        let rel = cmd.is_ascii_lowercase();
        let (ox, oy) = if rel { (x, y) } else { (0.0, 0.0) };
        match up {
            b'M' => {
                x = ox + a[0];
                y = oy + a[1];
                cr.move_to(x, y);
                sx = x;
                sy = y;
                cmd = if rel { b'l' } else { b'L' }; // more pairs: lines
            }
            b'L' => {
                x = ox + a[0];
                y = oy + a[1];
                cr.line_to(x, y);
            }
            b'H' => {
                x = ox + a[0];
                cr.line_to(x, y);
            }
            b'V' => {
                y = oy + a[0];
                cr.line_to(x, y);
            }
            b'C' => {
                cr.curve_to(ox + a[0], oy + a[1], ox + a[2], oy + a[3], ox + a[4], oy + a[5]);
                kx = ox + a[2];
                ky = oy + a[3];
                x = ox + a[4];
                y = oy + a[5];
            }
            b'S' => {
                if last != b'C' && last != b'S' {
                    kx = x;
                    ky = y;
                }
                cr.curve_to(2.0 * x - kx, 2.0 * y - ky, ox + a[0], oy + a[1], ox + a[2], oy + a[3]);
                kx = ox + a[0];
                ky = oy + a[1];
                x = ox + a[2];
                y = oy + a[3];
            }
            b'Q' | b'T' => {
                if up == b'Q' {
                    kx = ox + a[0];
                    ky = oy + a[1];
                    a[0] = a[2];
                    a[1] = a[3];
                } else if last == b'Q' || last == b'T' {
                    kx = 2.0 * x - kx;
                    ky = 2.0 * y - ky;
                } else {
                    kx = x;
                    ky = y;
                }
                // the quadratic as a cubic
                cr.curve_to(
                    x + 2.0 / 3.0 * (kx - x),
                    y + 2.0 / 3.0 * (ky - y),
                    ox + a[0] + 2.0 / 3.0 * (kx - ox - a[0]),
                    oy + a[1] + 2.0 / 3.0 * (ky - oy - a[1]),
                    ox + a[0],
                    oy + a[1],
                );
                x = ox + a[0];
                y = oy + a[1];
            }
            b'A' => {
                svg_arc(cr, x, y, a[0], a[1], a[2], a[3] != 0.0, a[4] != 0.0, ox + a[5], oy + a[6]);
                x = ox + a[5];
                y = oy + a[6];
            }
            _ => {
                cr.close_path();
                x = sx;
                y = sy;
            }
        }
        last = up;
    }
}

/// a 24 x 24 SVG stroke icon, `size` px, top left at (x, y), in the current source
pub fn svg_icon(cr: &Context, d: &str, x: f64, y: f64, size: f64, stroke: f64) {
    let _ = cr.save();
    cr.translate(x, y);
    cr.scale(size / 24.0, size / 24.0);
    svg_path(cr, d);
    let _ = cr.restore();
    cr.set_line_width(stroke * size / 24.0);
    cr.set_line_cap(cairo::LineCap::Round);
    cr.set_line_join(cairo::LineJoin::Round);
    let _ = cr.stroke();
}

pub fn font(cr: &Context, face: &str, bold: bool, size: f64) {
    cr.select_font_face(face, cairo::FontSlant::Normal, if bold { cairo::FontWeight::Bold } else { cairo::FontWeight::Normal });
    cr.set_font_size(size);
}

/// the text's advance width with extra letter spacing
pub fn text_width(cr: &Context, text: &str, spacing: f64) -> f64 {
    cr.text_extents(text).map(|e| e.x_advance()).unwrap_or(0.0) + spacing * text.len() as f64
}

/// text in the current font at baseline (x, y), with letter spacing and a CSS text-shadow (0 dy
/// blur, black at shadow_alpha)
#[allow(clippy::too_many_arguments)]
pub fn text_draw(cr: &Context, text: &str, x: f64, y: f64, spacing: f64, alpha: f64, dy: f64, blur: f64, shadow_alpha: f64) {
    let font = cr.scaled_font();
    let Ok((mut glyphs, _)) = font.text_to_glyphs(0.0, 0.0, text) else { return };
    for (i, g) in glyphs.iter_mut().enumerate() {
        g.set_x(g.x() + i as f64 * spacing);
    }
    if shadow_alpha > 0.0 {
        let pad = blur + 2.0;
        if let Ok(ext) = cr.glyph_extents(&glyphs) {
            let (sw, sh) = ((ext.width() + 2.0 * pad).ceil() as i32, (ext.height() + 2.0 * pad).ceil() as i32);
            if let Ok(mut s) = ImageSurface::create(Format::A8, sw.max(1), sh.max(1)) {
                {
                    let c = Context::new(&s).unwrap();
                    c.set_scaled_font(&font);
                    c.translate(pad - ext.x_bearing(), pad - ext.y_bearing());
                    let _ = c.show_glyphs(&glyphs);
                }
                blur_surface(&mut s, 1, blur_radius(blur / 2.0), 3);
                s.mark_dirty();
                cr.set_source_rgba(0.0, 0.0, 0.0, shadow_alpha);
                let _ = cr.mask_surface(&s, x + ext.x_bearing() - pad, y + ext.y_bearing() - pad + dy);
            }
        }
    }
    for g in glyphs.iter_mut() {
        g.set_x(g.x() + x);
        g.set_y(g.y() + y);
    }
    cr.set_source_rgba(1.0, 1.0, 1.0, alpha);
    let _ = cr.show_glyphs(&glyphs);
}

/// the baseline that centres the current font's line box in [y, y + hh]
pub fn baseline(cr: &Context, y: f64, hh: f64) -> f64 {
    let fe = cr.font_extents().unwrap();
    y + (hh - (fe.ascent() + fe.descent())) / 2.0 + fe.ascent()
}

/// a key cap: white, rounded, dark mono text; its width
pub fn keycap(cr: &Context, label: &str, x: f64, y: f64, w: f64, hh: f64) -> f64 {
    font(cr, MONO, false, 12.0);
    let tw = text_width(cr, label, 0.0);
    let w = if w <= 0.0 { tw + 14.0 } else { w };
    rounded_rect(cr, x, y, w, hh, 7.0);
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.85);
    let _ = cr.fill();
    set_rgb_a(cr, 0x141821, 1.0);
    cr.move_to(x + (w - tw) / 2.0, baseline(cr, y, hh));
    let _ = cr.show_text(label);
    w
}

/// an icon scaled to `size`, centred on (cx, cy)
pub fn draw_icon(cr: &Context, icon: &ImageSurface, cx: f64, cy: f64, size: f64, alpha: f64) {
    let (iw, ih) = (icon.width() as f64, icon.height() as f64);
    let scale = size / iw.max(ih);
    let _ = cr.save();
    cr.translate(cx - iw * scale / 2.0, cy - ih * scale / 2.0);
    cr.scale(scale, scale);
    let _ = cr.set_source_surface(icon, 0.0, 0.0);
    cr.source().set_filter(cairo::Filter::Good);
    let _ = cr.paint_with_alpha(alpha);
    let _ = cr.restore();
}

/// an image file (PNG, JPEG, ... through GDK's loaders) as a Cairo surface
pub fn load_image(path: &str) -> Option<ImageSurface> {
    use gtk::gdk::prelude::{TextureExt, TextureExtManual};
    let tex = gtk::gdk::Texture::from_filename(path).ok()?;
    let (w, h) = (tex.width(), tex.height());
    let mut s = ImageSurface::create(Format::ARgb32, w, h).ok()?;
    let stride = s.stride() as usize;
    {
        // GDK's default download format is Cairo's ARGB32 (premultiplied, native order)
        let mut d = s.data().ok()?;
        tex.download(&mut d, stride);
    }
    s.mark_dirty();
    Some(s)
}
