//! Drawing water (titan_water4: shader, uniforms, compiled, push_drop, snapshot_wallpaper,
//! glass_under, SURFACES, rgba, adopt_on_realize): the droplet's GLSL is shared
//! (droplet.glsl), its arguments written exactly as the Python writes them.

use gtk::{gdk, glib, graphene, gsk, prelude::*};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    f64::consts::PI,
    rc::Rc,
};

use crate::{
    assets::asset,
    gl::{self, Behind},
    physics::{self, N, R, TILT_LIGHT, TILT_SHIFT},
};

/// the board's default accent
pub const ACCENT: &str = "#7FD8FF";

/// the surfaces between a widget and the wallpaper, by CSS class: (colour, opacity)
pub const SURFACES: &[(&str, &str, f64)] = &[
    ("water-panel", "#FFFFFF", 0.12),
    ("titan-header", "#FFFFFF", 0.15),
    ("titan-bar", "#FFFFFF", 0.15),
    ("titan-scrim", "#060A18", 0.55),
    ("titan-dialog", "#121830", 0.94),
    ("viewer", "#000000", 1.0),
    ("bar", "#0B0D12", 1.0),
];

/// Python's round(): halves go to the even neighbour (the skin's sample index depends on it)
pub fn round_half_even(x: f64) -> f64 {
    let r = x.round();
    if (x - x.trunc()).abs() == 0.5 { 2.0 * (x / 2.0).round() } else { r }
}

pub fn rgba(spec: &str, alpha: Option<f32>) -> gdk::RGBA {
    let mut c = gdk::RGBA::parse(spec).unwrap_or(gdk::RGBA::WHITE);
    if let Some(a) = alpha {
        c.set_alpha(a);
    }
    c
}

pub fn rect(x: f64, y: f64, w: f64, h: f64) -> graphene::Rect {
    graphene::Rect::new(x as f32, y as f32, w as f32, h as f32)
}

pub fn rrect(x: f64, y: f64, w: f64, h: f64, radius: f64) -> gsk::RoundedRect {
    gsk::RoundedRect::from_rect(rect(x, y, w, h), radius as f32)
}

thread_local! {
    static SHADER: RefCell<Option<gsk::GLShader>> = const { RefCell::new(None) };
    static UNIFORMS: RefCell<Option<(HashMap<String, usize>, usize)>> = const { RefCell::new(None) };
    /// windows and the wallpaper their water refracts (titan_ui4's AppWindow.wall)
    static BACKDROPS: RefCell<Vec<(glib::WeakRef<gtk::Window>, gdk::Texture)>> = const { RefCell::new(Vec::new()) };
}

pub fn shader() -> gsk::GLShader {
    SHADER.with(|s| s.borrow_mut().get_or_insert_with(|| gsk::GLShader::from_bytes(&glib::Bytes::from_owned(asset("droplet.glsl").into_bytes()))).clone())
}

/// a GLShader's uniforms: name -> float index into its argument block, and the block's size
/// in floats (all of ours are vec4s)
pub fn uniforms_of(sh: &gsk::GLShader) -> (HashMap<String, usize>, usize) {
    let mut m = HashMap::new();
    for i in 0..sh.n_uniforms() {
        m.insert(sh.uniform_name(i).to_string(), sh.uniform_offset(i) as usize / 4);
    }
    (m, sh.args_size() / 4)
}

fn uniforms() -> (HashMap<String, usize>, usize) {
    UNIFORMS.with(|u| u.borrow_mut().get_or_insert_with(|| uniforms_of(&shader())).clone())
}

/// whether the shader runs (false: no GL, e.g. GTK's Cairo renderer: then only what GTK draws
/// itself shows)
pub fn compiled<W: IsA<gtk::Widget>>(widget: &W) -> bool {
    gl::available(widget, &shader())
}

/// Draw a water droplet with the shader, in the widget's coordinates: centre (cx, cy) and radius
/// in px; o the skin (N offsets, fractions of the radius; None for a still circle); up the tilt
/// (the screen's up, 0 flat .. 1 on edge); bounds the node, big enough for bulges and the shadow;
/// behind what's behind it, in the same coordinates (it shows through, bent in the outline);
/// tint the opacity of the light tint over it, its accent coming in toward the bottom; dyed: a
/// droplet of the accent itself. False when the shader isn't available.
#[allow(clippy::too_many_arguments)]
pub fn push_drop<W: IsA<gtk::Widget>>(
    s: &gtk::Snapshot,
    widget: &W,
    bounds: &graphene::Rect,
    cx: f64,
    cy: f64,
    radius: f64,
    o: Option<&[f64; N]>,
    up: (f64, f64),
    behind: &Behind,
    tint: f64,
    accent: Option<&str>,
    dyed: bool,
) -> bool {
    if !compiled(widget) {
        return false;
    }
    let still = [0.0; N];
    let o = o.unwrap_or(&still);
    let f = physics::fourier(o);
    let mean = f[0];
    let z = (mean / 0.14).clamp(0.0, 1.0);
    let (lcx, lcy) = (cx - bounds.x() as f64, cy - bounds.y() as f64);
    let on_rim = |a: f64, frac: f64| {
        let k = (round_half_even(a.rem_euclid(2.0 * PI) / (2.0 * PI) * N as f64) as usize) % N;
        let r = radius * (1.0 + o[k]) * frac;
        (lcx + r * a.cos(), lcy + r * a.sin(), 1.0 + o[k])
    };
    // the shine up left; tilted, the light moves toward the edge that's up
    let (ux, uy) = up;
    let w = ux.hypot(uy).min(1.0) * TILT_LIGHT;
    let lx = (-2.3f64).cos() * (1.0 - w) + ux * TILT_LIGHT;
    let ly = (-2.3f64).sin() * (1.0 - w) + uy * TILT_LIGHT;
    let la = if lx != 0.0 || ly != 0.0 { ly.atan2(lx) } else { -2.3 };
    let (hx, hy, hf) = on_rim(la, 0.55 + 0.15 * z);
    let acc = rgba(accent.unwrap_or(ACCENT), None);
    let (u, size) = uniforms();
    let mut a = vec![0f32; size];
    for i in 0..4 {
        let k = u[&format!("u_f{i}")];
        for j in 0..4 {
            a[k + j] = f[4 * i + j] as f32;
        }
    }
    let k = u["u_f4"];
    for j in 0..3 {
        a[k + j] = f[16 + j] as f32;
    }
    a[k + 3] = (-ux * TILT_SHIFT * radius / R) as f32;
    let k = u["u_geo"];
    a[k..k + 4].copy_from_slice(&[lcx as f32, lcy as f32, radius as f32, z as f32]);
    let k = u["u_shine"];
    a[k..k + 4].copy_from_slice(&[
        hx as f32,
        hy as f32,
        (radius * 0.30 * hf * (1.0 - 0.35 * z)) as f32,
        if dyed { -tint } else { tint } as f32,
    ]);
    let k = u["u_caustic"];
    a[k..k + 4].copy_from_slice(&[acc.red(), acc.green(), acc.blue(), (-uy * TILT_SHIFT * radius / R) as f32]);
    gl::push(s, widget, &shader(), bounds, &a, behind)
}

/// a glass panel (a pool of water) holding controls in a column: the panel, and the box inside
/// its padding (top, right, bottom, left) where they go (titan_water4.panel; the board's
/// padding is (6, 18, 8, 18))
pub fn panel(padding: (i32, i32, i32, i32), spacing: i32) -> (gtk::Box, gtk::Box) {
    let p = gtk::Box::new(gtk::Orientation::Vertical, spacing);
    p.add_css_class("water-panel");
    let inner = gtk::Box::new(gtk::Orientation::Vertical, spacing);
    let (t, r, b, l) = padding;
    inner.set_margin_top(t);
    inner.set_margin_end(r);
    inner.set_margin_bottom(b);
    inner.set_margin_start(l);
    p.append(&inner);
    (p, inner)
}

/// the wallpaper a window's water refracts (titan_ui4's AppWindow does this for its own)
pub fn set_window_backdrop<W: IsA<gtk::Window>>(window: &W, texture: &gdk::Texture) {
    BACKDROPS.with(|b| {
        let mut b = b.borrow_mut();
        b.retain(|(w, _)| w.upgrade().is_some_and(|w| &w != window.upcast_ref()));
        b.push((window.upcast_ref::<gtk::Window>().downgrade(), texture.clone()));
    });
}

/// Redraw a widget whenever it moves in its window. The water widgets draw the slice of the
/// wallpaper behind them (snapshot_wallpaper: where they are, at the time they're drawn), but
/// GTK keeps a widget's drawing when only its position changes: a page sliding in (Gtk.Stack)
/// kept the slices from mid-slide, off the screen, so its glass buttons showed empty until
/// touched; scrolled, the bend was a little off. Looked at once per frame that has a layout
/// (the frame clock's "layout"), from realize to unrealize.
pub fn follow_position<W: IsA<gtk::Widget>>(widget: &W) {
    let held: Rc<RefCell<Option<(gdk::FrameClock, glib::SignalHandlerId)>>> = Rc::default();
    let h = held.clone();
    widget.connect_realize(move |w| {
        let Some(clock) = w.frame_clock() else { return };
        let last = Cell::new((f32::NAN, f32::NAN));
        let ww = w.downgrade();
        let id = clock.connect_layout(move |_| {
            let Some(w) = ww.upgrade() else { return };
            let Some(root) = w.root() else { return };
            let Some(p) = w.compute_point(&root, &graphene::Point::new(0.0, 0.0)) else { return };
            if last.get() != (p.x(), p.y()) {
                last.set((p.x(), p.y()));
                w.queue_draw();
            }
        });
        if let Some((c, old)) = h.replace(Some((clock, id))) {
            c.disconnect(old);
        }
    });
    widget.connect_unrealize(move |_| {
        if let Some((c, id)) = held.take() {
            c.disconnect(id);
        }
    });
}

/// the backdrop of the window a widget is in, if it has one: (texture, window)
pub fn window_backdrop<W: IsA<gtk::Widget>>(widget: &W) -> Option<(gdk::Texture, gtk::Window)> {
    let win = widget.root()?.downcast::<gtk::Window>().ok()?;
    BACKDROPS.with(|b| {
        b.borrow()
            .iter()
            .find(|(w, _)| w.upgrade().is_some_and(|w| w == win))
            .map(|(_, t)| (t.clone(), win.clone()))
    })
}

/// the surfaces between a widget and the wallpaper, from the wallpaper up
pub fn glass_under<W: IsA<gtk::Widget>>(widget: &W) -> Vec<(&'static str, f64)> {
    let mut layers = Vec::new();
    let mut w = widget.parent();
    while let Some(p) = w {
        for (cls, colour, alpha) in SURFACES {
            if p.has_css_class(cls) {
                layers.push((*colour, *alpha));
            }
        }
        w = p.parent();
    }
    layers.reverse();
    layers
}

/// the window's wallpaper behind a widget, where it lies in the widget's coordinates, as what its
/// water refracts. Nothing without a backdrop.
pub fn wallpaper<W: IsA<gtk::Widget>>(widget: &W, backdrop: Option<&(gdk::Texture, gtk::Window)>) -> Behind {
    let Some((tex, win)) = backdrop else { return Behind::default() };
    let Some(pt) = widget.compute_point(win, &graphene::Point::new(0.0, 0.0)) else { return Behind::default() };
    Behind::texture(tex.clone(), rect(-pt.x() as f64, -pt.y() as f64, win.width() as f64, win.height() as f64))
}

/// the wallpaper behind a widget and the glass surfaces between them (SURFACES)
pub fn wallpaper_and_glass<W: IsA<gtk::Widget>>(widget: &W, backdrop: Option<&(gdk::Texture, gtk::Window)>) -> Behind {
    let mut b = wallpaper(widget, backdrop);
    if b.back.is_some() {
        for (colour, alpha) in glass_under(widget) {
            b = b.layer(gl::Layer::Fill(rgba(colour, Some(alpha as f32))));
        }
    }
    b
}
