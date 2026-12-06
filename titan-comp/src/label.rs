//! Text for the switcher's bubbles: an app's name, as the lock screen's bubble carries a caller's
//! number. Rasterized with fontdue in the shell's face (Atkinson Hyperlegible Bold), white with a
//! soft dark shadow, premultiplied RGBA; shortened with "…" to fit the width it's given.

use std::sync::OnceLock;

const FONTS: &[&str] = &[
    "/usr/local/share/fonts/atkinson-hyperlegible/AtkinsonHyperlegible-Bold.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
];

fn font() -> Option<&'static fontdue::Font> {
    static FONT: OnceLock<Option<fontdue::Font>> = OnceLock::new();
    FONT.get_or_init(|| {
        let env = std::env::var("TITAN_COMP_FONT").ok();
        let home = std::env::var("HOME")
            .ok()
            .map(|h| format!("{h}/.local/share/fonts/AtkinsonHyperlegible-Bold.ttf"));
        for path in env.iter().chain(home.iter()).map(String::as_str).chain(FONTS.iter().copied()) {
            if let Ok(data) = std::fs::read(path)
                && let Ok(f) = fontdue::Font::from_bytes(data, fontdue::FontSettings::default())
            {
                return Some(f);
            }
        }
        tracing::warn!("label: no font found");
        None
    })
    .as_ref()
}

fn width(f: &fontdue::Font, text: &str, px: f32) -> f32 {
    text.chars().map(|c| f.metrics(c, px).advance_width).sum()
}

/// `text` at `px` pixels, at most `max_w` wide: (premultiplied RGBA, width, height)
pub fn render(text: &str, px: f32, max_w: u32) -> Option<(Vec<u8>, u32, u32)> {
    let f = font()?;
    let mut t: String = text.trim().to_string();
    if t.is_empty() {
        return None;
    }
    if width(f, &t, px) > max_w as f32 - 4.0 {
        while !t.is_empty() && width(f, &format!("{t}…"), px) > max_w as f32 - 4.0 {
            t.pop();
        }
        t = format!("{}…", t.trim_end());
    }
    let lm = f.horizontal_line_metrics(px)?;
    let (w, h) = ((width(f, &t, px).ceil() as u32 + 4).max(1), (lm.new_line_size.ceil() as u32 + 4).max(1));
    // coverage, then a shadow (offset 1 px down, blurred a little) under white text
    let mut cov = vec![0f32; (w * h) as usize];
    let mut x = 2.0f32;
    let base = 2.0 + lm.ascent;
    for c in t.chars() {
        let (m, bitmap) = f.rasterize(c, px);
        let gx = (x + m.xmin as f32).round() as i32;
        let gy = (base - m.height as f32 - m.ymin as f32).round() as i32;
        for row in 0..m.height {
            for col in 0..m.width {
                let (px_x, px_y) = (gx + col as i32, gy + row as i32);
                if px_x >= 0 && px_y >= 0 && (px_x as u32) < w && (px_y as u32) < h {
                    let i = (px_y as u32 * w + px_x as u32) as usize;
                    cov[i] = cov[i].max(bitmap[row * m.width + col] as f32 / 255.0);
                }
            }
        }
        x += m.advance_width;
    }
    let mut out = vec![0u8; (w * h * 4) as usize];
    for yy in 0..h as i32 {
        for xx in 0..w as i32 {
            let get = |dx: i32, dy: i32| {
                let (sx, sy) = (xx + dx, yy + dy);
                if sx < 0 || sy < 0 || sx >= w as i32 || sy >= h as i32 { 0.0 } else { cov[(sy as u32 * w + sx as u32) as usize] }
            };
            let shadow = (get(0, -1) * 0.5 + get(-1, -1) * 0.25 + get(1, -1) * 0.25) * 0.55;
            let a = get(0, 0);
            // white over the shadow, premultiplied
            let alpha = a + shadow * (1.0 - a);
            let v = a; // white's premultiplied channels
            let i = ((yy as u32 * w + xx as u32) * 4) as usize;
            out[i] = (v * 255.0) as u8;
            out[i + 1] = (v * 255.0) as u8;
            out[i + 2] = (v * 255.0) as u8;
            out[i + 3] = (alpha * 255.0) as u8;
        }
    }
    Some((out, w, h))
}
