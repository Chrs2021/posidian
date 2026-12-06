//! The flip clock's cards (Weston's flip_card_face, flip_flap, flip_card_flipping, flip_time),
//! shared by Home (104 x 80) and the lock screen (300 x 250): dark glass, the digits, a hinge
//! with a pin at each end. When a number changes, the old top half folds down over the hinge,
//! darkening and speeding up; then the new bottom half unfolds and lands with a small bounce.

use gtk::{cairo::Context, glib};
use std::f64::consts::PI;

use crate::draw::{FONT, font, inset, rounded_rect};

pub const FLIP_MS: f64 = 700.0;

#[derive(Clone, Copy)]
pub struct Geom {
    pub w: f64,
    pub h: f64,
    pub r: f64,
    pub font: f64,
}

/// one card's face; `half` 0 the whole card, 1 the top half only, 2 the bottom half only
pub fn card_face(cr: &Context, fg: &Geom, text: &str, x: f64, y: f64, half: u8) {
    let (w, h) = (fg.w, fg.h);
    let mid = y + h / 2.0;
    let k = h / 250.0;
    let _ = cr.save();
    if half == 1 {
        cr.rectangle(x - 2.0, y - 2.0, w + 4.0, h / 2.0 + 2.0);
        cr.clip();
    } else if half == 2 {
        cr.rectangle(x - 2.0, mid, w + 4.0, h / 2.0 + 2.0);
        cr.clip();
    }
    rounded_rect(cr, x, y, w, h, fg.r);
    let g = gtk::cairo::LinearGradient::new(0.0, y, 0.0, y + h);
    g.add_color_stop_rgba(0.0, 0.17, 0.21, 0.36, 0.86);
    g.add_color_stop_rgba(0.5, 0.12, 0.15, 0.28, 0.88);
    g.add_color_stop_rgba(0.5, 0.09, 0.11, 0.22, 0.92);
    g.add_color_stop_rgba(1.0, 0.07, 0.09, 0.18, 0.94);
    let _ = cr.set_source(&g);
    let _ = cr.fill_preserve();
    cr.set_line_width(1.0);
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.22);
    let _ = cr.stroke();
    inset(cr, x, y, w, h, fg.r, 1.0, 0.35);

    font(cr, FONT, true, fg.font);
    if let Ok(ext) = cr.text_extents("00") {
        cr.move_to(x + (w - ext.x_advance()) / 2.0, mid - ext.y_bearing() / 2.0 - 6.0 * k);
    }
    cr.set_source_rgba(0.96, 0.97, 1.0, 1.0);
    let _ = cr.show_text(text);

    // the hinge: a dark gap and a pin at each end
    let gap = (3.0 * k).max(1.5);
    cr.rectangle(x, mid - gap / 2.0, w, gap);
    cr.set_source_rgba(0.02, 0.03, 0.08, 0.9);
    let _ = cr.fill();
    let (px, pr) = ((6.0 * k).max(3.0), (5.0 * k).max(1.8));
    cr.arc(x + px, mid, pr, 0.0, 2.0 * PI);
    cr.arc(x + w - px, mid, pr, 0.0, 2.0 * PI);
    cr.set_source_rgba(0.02, 0.03, 0.08, 1.0);
    let _ = cr.fill();
    let _ = cr.restore();
}

/// a half card folding about the hinge: scale 1 flat, 0 edge on
#[allow(clippy::too_many_arguments)]
fn flap(cr: &Context, fg: &Geom, text: &str, x: f64, y: f64, half: u8, scale: f64, shade: f64) {
    let mid = y + fg.h / 2.0;
    if scale < 0.02 {
        return;
    }
    let _ = cr.save();
    cr.translate(0.0, mid);
    cr.scale(1.0, scale);
    cr.translate(0.0, -mid);
    card_face(cr, fg, text, x, y, half);
    if shade > 0.01 {
        cr.rectangle(x, if half == 1 { y } else { mid }, fg.w, fg.h / 2.0);
        cr.set_source_rgba(0.0, 0.0, 0.0, shade);
        let _ = cr.fill();
    }
    let _ = cr.restore();
}

/// a card t (0..1) into its flip from old to shown
#[allow(clippy::too_many_arguments)]
pub fn card_flipping(cr: &Context, fg: &Geom, shown: &str, old: &str, x: f64, y: f64, t: f64) {
    // behind the flaps: the new top half, the old bottom half
    card_face(cr, fg, shown, x, y, 1);
    card_face(cr, fg, old, x, y, 2);
    if t < 0.5 {
        // the old top half falls (speeding up)
        let u = t / 0.5;
        flap(cr, fg, old, x, y, 1, 1.0 - u * u, 0.5 * u);
    } else {
        // the new bottom half lands (slowing, a little bounce)
        let u = (t - 0.5) / 0.5;
        let mut e = 1.0 - (1.0 - u).powi(3);
        e += 0.04 * (u * PI).sin() * (1.0 - u);
        flap(cr, fg, shown, x, y, 2, e.min(1.0), 0.45 * (1.0 - u));
    }
}

/// `[shell] clock-format`: 24 h for minutes-24h and seconds-24h (Weston's default: 12 h)
pub fn h24() -> bool {
    matches!(crate::config::shell_key("clock-format").as_deref(), Some("minutes-24h" | "seconds-24h"))
}

/// TITAN_SHELL_TIME, for screenshots and tests: "HH:MM", or a file's path (starting with /) whose
/// text is that, read each time, so a test can move the clock on
pub fn test_time() -> Option<String> {
    let t = std::env::var("TITAN_SHELL_TIME").ok()?;
    if t.starts_with('/') { std::fs::read_to_string(&t).ok().map(|s| s.trim_end_matches('\n').to_string()) } else { Some(t) }
}

/// hours and minutes as the cards show them: " 9", not "09", on 12 h (TITAN_SHELL_TIME holds
/// them: test_time)
pub fn time() -> [String; 2] {
    if let Some(t) = test_time()
        && let Some((h, m)) = t.split_once(':')
    {
        return [h.to_string(), m.to_string()];
    }
    let Ok(now) = glib::DateTime::now_local() else { return ["--".into(), "--".into()] };
    let mut h = now.format(if h24() { "%H" } else { "%I" }).map(|s| s.to_string()).unwrap_or_default();
    if !h24() && h.starts_with('0') {
        h.replace_range(0..1, " ");
    }
    [h, now.format("%M").map(|s| s.to_string()).unwrap_or_default()]
}
