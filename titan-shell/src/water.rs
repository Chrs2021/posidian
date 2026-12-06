//! Water on any rounded box (Weston's `struct water`, ported call for call): the droplet buttons'
//! material, so every Home element keeps the design's size. The membrane is a ring of points
//! about WATER_STEP px apart around the box's outline, each moving along the outline's normal:
//! on a spring to rest (DROP_K), coupled to its neighbours (surface tension, DROP_T scaled to the
//! spacing), damped (DROP_D). A press toward the edge dents it there; a press toward the middle
//! pushes the box down: it spreads and a dimple forms. The look: a clear lens of the brightened
//! wallpaper, a body brighter toward the edge, a rim, a shine up left, a caustic down right and
//! a soft shadow.

use gtk::cairo::{self, Context, Format, ImageSurface};
use std::f64::consts::PI;

use crate::draw::{blur_radius, blur_surface, rounded_rect};

pub const WATER_MAX: usize = 128;
pub const WATER_STEP: f64 = 6.0;
pub const WATER_DROP_R: f64 = 75.0; // the design's droplet
pub const DROP_K: f64 = 250.0;
pub const DROP_T: f64 = 200.0;
pub const DROP_D: f64 = 9.0;
pub const DROP_MAX_IN: f64 = 0.45; // a dent at most this deep (fraction of r)
pub const DROP_MAX_OUT: f64 = 0.35;

#[derive(Default)]
pub struct Water {
    pub w: f64,
    pub h: f64,
    pub r: f64,
    pub big_r: f64,
    pub len: f64,
    pub step: f64,
    pub n: usize,
    pub px: Vec<f64>,
    pub py: Vec<f64>,
    pub nx: Vec<f64>,
    pub ny: Vec<f64>,
    pub o: Vec<f64>,
    pub v: Vec<f64>,
    pub poking: bool,
    pub at: usize,
    pub depth: f64,
    pub sigma: f64,
    pub spread: f64,
    pub moving: bool,
    /// drawn once, reused while the skin moves: the shadow (of the rest shape) and the lens (the
    /// wallpaper it magnifies, with room for bulges)
    pub shadow: Option<ImageSurface>,
    pub lens: Option<ImageSurface>,
    pub lens_ax: f64,
    pub lens_ay: f64,
    /// clear water over a scene nobody frosts (Home's panel over the wallpaper): its shadow only
    /// outside it, so the inside isn't darkened
    pub shadow_outside: bool,
    /// the shine and the caustic faint at rest (a quarter), full as it's pressed (Home's
    /// tiles: twelve bright reflections in a grid read as smudges)
    pub quiet_shine: bool,
}

impl Water {
    /// a rounded box's outline: the point s px along it from the top edge's left end, clockwise,
    /// and the outward normal there
    fn outline_at(&self, mut s: f64) -> (f64, f64, f64, f64) {
        let r = self.r;
        let (sw, sh, arc) = (self.w - 2.0 * r, self.h - 2.0 * r, PI / 2.0 * r);
        let seg = [sw, arc, sh, arc, sw, arc, sh, arc];
        let ccx = [self.w - r, self.w - r, r, r];
        let ccy = [r, self.h - r, self.h - r, r];
        let mut i = 0;
        while i < 7 && s > seg[i] {
            s -= seg[i];
            i += 1;
        }
        if i % 2 == 1 {
            let a = -PI / 2.0 + (i / 2) as f64 * PI / 2.0 + if r > 0.0 { s / r } else { 0.0 };
            let (nx, ny) = (a.cos(), a.sin());
            return (ccx[i / 2] + r * nx, ccy[i / 2] + r * ny, nx, ny);
        }
        match i {
            0 => (r + s, 0.0, 0.0, -1.0),
            2 => (self.w, r + s, 1.0, 0.0),
            4 => (self.w - r - s, self.h, 0.0, 1.0),
            _ => (0.0, self.h - r - s, -1.0, 0.0),
        }
    }

    pub fn new(w: f64, h: f64, r: f64) -> Water {
        let mut wt = Water { w, h, r, big_r: w.min(h) / 2.0, ..Default::default() };
        wt.len = 2.0 * (w - 2.0 * r) + 2.0 * (h - 2.0 * r) + 2.0 * PI * r;
        wt.n = ((wt.len / WATER_STEP).round() as usize).clamp(24, WATER_MAX);
        wt.step = wt.len / wt.n as f64;
        for k in 0..wt.n {
            let (x, y, nx, ny) = wt.outline_at(k as f64 * wt.step);
            wt.px.push(x);
            wt.py.push(y);
            wt.nx.push(nx);
            wt.ny.push(ny);
        }
        wt.o = vec![0.0; wt.n];
        wt.v = vec![0.0; wt.n];
        wt
    }

    pub fn free_caches(&mut self) {
        self.shadow = None;
        self.lens = None;
    }

    /// sizes changed: a new outline, at rest
    pub fn fit(&mut self, w: f64, h: f64, r: f64) {
        if self.n > 0 && self.w == w && self.h == h && self.r == r {
            return;
        }
        *self = Water::new(w, h, r);
    }

    pub fn still(&self) -> bool {
        !self.poking && !self.moving && self.o.iter().all(|o| o.abs() <= 0.05)
    }

    /// the outline (at rest: exactly the rounded box), top left at (x, y)
    pub fn path(&self, cr: &Context, x: f64, y: f64) {
        let n = self.n;
        if self.still() || n < 3 {
            rounded_rect(cr, x, y, self.w, self.h, self.r);
            return;
        }
        let px: Vec<f64> = (0..n).map(|k| x + self.px[k] + self.o[k] * self.nx[k]).collect();
        let py: Vec<f64> = (0..n).map(|k| y + self.py[k] + self.o[k] * self.ny[k]).collect();
        // a closed Catmull-Rom curve through the points
        cr.new_sub_path();
        cr.move_to(px[0], py[0]);
        for k in 0..n {
            let (k0, k2, k3) = ((k + n - 1) % n, (k + 1) % n, (k + 2) % n);
            cr.curve_to(
                px[k] + (px[k2] - px[k0]) / 6.0,
                py[k] + (py[k2] - py[k0]) / 6.0,
                px[k2] - (px[k3] - px[k]) / 6.0,
                py[k2] - (py[k3] - py[k]) / 6.0,
                px[k2],
                py[k2],
            );
        }
        cr.close_path();
    }

    /// a finger at (fx, fy) from the box's top left
    pub fn poke(&mut self, fx: f64, fy: f64) {
        let mut best = 1e9;
        let inside = fx >= 0.0 && fx <= self.w && fy >= 0.0 && fy <= self.h;
        for k in 0..self.n {
            let d = (fx - self.px[k]).hypot(fy - self.py[k]);
            if d < best {
                best = d;
                self.at = k;
            }
        }
        // 1 on the edge .. 0 a radius in from it (the middle)
        let dist = if inside { 1.0 - (best / self.big_r).min(1.0) } else { 1.0 };
        let mut w = ((dist - 0.12) / 0.63).clamp(0.0, 1.0);
        w = w * w * (3.0 - 2.0 * w);
        self.poking = true;
        self.moving = true;
        self.depth = (0.12 + 0.26 * dist) * w * self.big_r;
        self.sigma = (0.55 - 0.18 * dist) * self.big_r;
        self.spread = 0.14 * (1.0 - w) * self.big_r;
    }

    /// a quick outward push, as if tapped (a key press)
    pub fn splash(&mut self, amount: f64) {
        for v in self.v.iter_mut() {
            *v += amount * self.big_r;
        }
        self.moving = true;
    }

    /// one step of dt seconds; whether it still moves
    pub fn step(&mut self, dt: f64) -> bool {
        let n = self.n;
        let mut tgt = vec![0.0; n];
        let tension = DROP_T * (11.8 / self.step) * (11.8 / self.step);
        let mut active = self.poking;
        if self.poking {
            let mut mean = 0.0;
            for (k, t) in tgt.iter_mut().enumerate() {
                let mut ds = k as f64 - self.at as f64;
                ds -= n as f64 * (ds / n as f64).round(); // the short way round
                ds *= self.step;
                *t = -self.depth * (-ds * ds / (2.0 * self.sigma * self.sigma)).exp();
                mean += *t;
            }
            mean /= n as f64;
            for t in tgt.iter_mut() {
                *t += self.spread - mean; // keep the volume; pushed down, spread
            }
        }
        for k in 0..n {
            let lap = self.o[(k + n - 1) % n] + self.o[(k + 1) % n] - 2.0 * self.o[k];
            self.v[k] += (DROP_K * (tgt[k] - self.o[k]) - DROP_D * self.v[k] + tension * lap) * dt;
        }
        for k in 0..n {
            self.o[k] += self.v[k] * dt;
            self.o[k] = self.o[k].clamp(-DROP_MAX_IN * self.big_r, DROP_MAX_OUT * self.big_r);
            if self.o[k].abs() > 0.0008 * self.big_r || self.v[k].abs() > 0.002 * self.big_r {
                active = true;
            }
        }
        if !active {
            self.o.iter_mut().for_each(|o| *o = 0.0);
            self.v.iter_mut().for_each(|v| *v = 0.0);
        }
        self.moving = active;
        active
    }

    pub fn reset(&mut self) {
        self.o.iter_mut().for_each(|o| *o = 0.0);
        self.v.iter_mut().for_each(|v| *v = 0.0);
        self.poking = false;
        self.moving = false;
    }

    /// how far it is pushed down, 0..1
    pub fn down(&self) -> f64 {
        let mean: f64 = self.o.iter().sum::<f64>();
        (mean / self.n as f64 / (0.14 * self.big_r)).clamp(0.0, 1.0)
    }

    /// what floats inside drifts away from a dent and squeezes a little: the drift (px), scale
    pub fn drift(&self) -> (f64, f64, f64) {
        let (mut sx, mut sy, mut m) = (0.0, 0.0, 0.0);
        for k in 0..self.n {
            sx += self.o[k] * self.nx[k];
            sy += self.o[k] * self.ny[k];
            m += self.o[k].abs();
        }
        let n = self.n as f64;
        // the droplet's 40 points and 5 % of r, for any n
        (sx / n * 40.0 * 0.05, sy / n * 40.0 * 0.05, (1.0 - m / n / self.big_r * 0.6) * (1.0 - 0.12 * self.down()))
    }

    /// the skin at angle `ang` of the box seen as a stretched circle, pulled toward the middle by
    /// f (on big boxes by at most the droplet's size): where, and how far out the skin is there
    fn rim(&self, x: f64, y: f64, ang: f64, mut f: f64) -> (f64, f64, f64) {
        let (cx, cy) = (self.w / 2.0, self.h / 2.0);
        let (ex, ey) = (cx + cx * ang.cos(), cy + cy * ang.sin());
        let mut best = 1e9;
        let mut at = 0;
        for k in 0..self.n {
            let d = (self.px[k] - ex).hypot(self.py[k] - ey);
            if d < best {
                best = d;
                at = k;
            }
        }
        let gx = self.px[at] + self.o[at] * self.nx[at] - cx;
        let gy = self.py[at] + self.o[at] * self.ny[at] - cy;
        let d = gx.hypot(gy);
        if d > WATER_DROP_R {
            f = 1.0 - (1.0 - f) * WATER_DROP_R / d;
        }
        (x + cx + gx * f, y + cy + gy * f, 1.0 + self.o[at] / self.big_r)
    }

    /// the body's brightening toward the edge: white where the box's outside, blurred by sigma,
    /// reaches in (at reduced size f)
    fn glow(&self, cr: &Context, x: f64, y: f64, sigma: f64, alpha: f64, f: f64) {
        let (fx, fy) = (x - x.floor(), y - y.floor());
        let pad = (3.0 * sigma).ceil() as i32 + 2;
        let sw = ((self.w + 2.0 * pad as f64) * f).ceil() as i32 + 1;
        let sh = ((self.h + 2.0 * pad as f64) * f).ceil() as i32 + 1;
        let Ok(mut s) = ImageSurface::create(Format::A8, sw, sh) else { return };
        {
            let c = Context::new(&s).unwrap();
            c.set_source_rgba(0.0, 0.0, 0.0, 1.0);
            let _ = c.paint();
            c.set_operator(cairo::Operator::Clear);
            c.scale(f, f);
            self.path(&c, pad as f64 + fx, pad as f64 + fy);
            let _ = c.fill();
        }
        blur_surface(&mut s, 1, blur_radius(sigma * f), 3);
        s.mark_dirty();
        let _ = cr.save(); // inside the caller's clip
        cr.set_source_rgba(1.0, 1.0, 1.0, alpha);
        cr.translate(x.floor() - pad as f64, y.floor() - pad as f64);
        cr.scale(1.0 / f, 1.0 / f);
        let _ = cr.mask_surface(&s, 0.0, 0.0);
        let _ = cr.restore();
    }

    /// the body (fill 3 %, 34 % at the edge)
    fn body(&self, cr: &Context, x: f64, y: f64) {
        let cap = self.big_r.min(WATER_DROP_R);
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.03);
        let _ = cr.paint();
        self.glow(cr, x, y, 0.14 * cap, 0.62, if self.still() { 0.5 } else { 0.25 });
    }

    /// drop-shadow(0 12px 14px rgba(0,0,0,.30)) of the body
    fn draw_shadow(&mut self, cr: &Context, x: f64, y: f64) {
        let (sigma, dy, f) = (7.0, 12.0, 0.5);
        let pad = (3.0f64 * sigma).ceil() as i32 + 2;
        if let Some(s) = &self.shadow {
            cr.set_source_rgba(0.0, 0.0, 0.0, 0.30);
            let _ = cr.mask_surface(s, x.floor() - pad as f64, y.floor() - pad as f64 + dy);
            return;
        }
        let sw = ((self.w + 2.0 * pad as f64) * f).ceil() as i32 + 1;
        let sh = ((self.h + 2.0 * pad as f64) * f).ceil() as i32 + 1;
        let Ok(mut s) = ImageSurface::create(Format::A8, sw, sh) else { return };
        {
            let c = Context::new(&s).unwrap();
            c.scale(f, f);
            rounded_rect(&c, pad as f64, pad as f64, self.w, self.h, self.r);
            c.set_source_rgba(0.0, 0.0, 0.0, 0.2);
            let _ = c.fill_preserve();
            c.set_line_width(1.3);
            c.set_source_rgba(0.0, 0.0, 0.0, 0.62);
            let _ = c.stroke();
        }
        blur_surface(&mut s, 1, blur_radius(sigma * f), 3);
        s.mark_dirty();
        // scaled up once, so drawing it is a plain mask
        let Ok(big) = ImageSurface::create(Format::A8, (sw as f64 / f) as i32, (sh as f64 / f) as i32) else { return };
        {
            let c = Context::new(&big).unwrap();
            c.scale(1.0 / f, 1.0 / f);
            let _ = c.set_source_surface(&s, 0.0, 0.0);
            let _ = c.paint();
        }
        self.shadow = Some(big);
        self.draw_shadow(cr, x, y);
    }

    /// a soft white spot, stretched along a long box like its highlights
    fn spot(&self, cr: &Context, x: f64, y: f64, rad: f64, alpha: f64) {
        let aspect = (self.w.max(self.h) / self.w.min(self.h)).min(4.0);
        let (sx, sy) = if self.w >= self.h { (aspect.sqrt(), 1.0) } else { (1.0, aspect.sqrt()) };
        let _ = cr.save();
        cr.translate(x, y);
        cr.scale(sx, sy);
        let p = cairo::RadialGradient::new(0.0, 0.0, 0.0, 0.0, 0.0, rad);
        p.add_color_stop_rgba(0.0, 1.0, 1.0, 1.0, alpha);
        p.add_color_stop_rgba(1.0, 1.0, 1.0, 1.0, 0.0);
        cr.arc(0.0, 0.0, rad, 0.0, 2.0 * PI);
        let _ = cr.set_source(&p);
        let _ = cr.fill();
        let _ = cr.restore();
    }

    /// a box of water at (x, y) over the wallpaper's water view `wall_water`, seen from (ax, ay)
    /// (where it sits at rest, so a moving copy shows the same water)
    #[allow(clippy::too_many_arguments)]
    pub fn draw(&mut self, cr: &Context, wall_water: &ImageSurface, x: f64, y: f64, ax: f64, ay: f64) {
        // a clear lens: the brightened wallpaper, magnified 4 % (drawn once for where the water
        // sits, then copied)
        let b = (DROP_MAX_OUT * self.big_r).ceil() as i32 + 2; // room for a bulge
        if self.lens.is_none() || self.lens_ax != ax || self.lens_ay != ay {
            let lens = ImageSurface::create(Format::Rgb24, self.w.ceil() as i32 + 2 * b, self.h.ceil() as i32 + 2 * b).unwrap();
            {
                let c = Context::new(&lens).unwrap();
                c.translate(b as f64 + self.w / 2.0, b as f64 + self.h / 2.0);
                c.scale(1.04, 1.04);
                c.translate(-(ax + self.w / 2.0), -(ay + self.h / 2.0));
                let _ = c.set_source_surface(wall_water, 0.0, 0.0);
                c.source().set_extend(cairo::Extend::Pad);
                let _ = c.paint();
            }
            self.lens = Some(lens);
            self.lens_ax = ax;
            self.lens_ay = ay;
        }
        self.draw_with(cr, x, y, Some(b), 0.0);
    }

    /// the same water with no lens of its own: over a surface the compositor frosts (blur.rs in
    /// titan-comp), what's behind is the lens. Lit 0..1: toggled on, lit white water
    pub fn draw_clear(&mut self, cr: &Context, x: f64, y: f64, lit: f64) {
        self.draw_with(cr, x, y, None, lit);
    }

    fn draw_with(&mut self, cr: &Context, x: f64, y: f64, lens: Option<i32>, lit: f64) {
        let z = self.down();
        let cap = self.big_r.min(WATER_DROP_R);
        if self.shadow_outside {
            let _ = cr.save();
            let (cx, cy, cw, ch) = cr.clip_extents().unwrap_or((x - 100.0, y - 100.0, x + self.w + 100.0, y + self.h + 100.0));
            cr.rectangle(cx, cy, cw - cx, ch - cy);
            self.path(cr, x, y);
            cr.set_fill_rule(cairo::FillRule::EvenOdd);
            cr.clip();
            cr.set_fill_rule(cairo::FillRule::Winding);
            self.draw_shadow(cr, x, y);
            let _ = cr.restore();
        } else {
            self.draw_shadow(cr, x, y);
        }
        // everything inside the skin under one clip
        let _ = cr.save();
        self.path(cr, x, y);
        cr.clip();
        if let (Some(b), Some(l)) = (lens, self.lens.as_ref()) {
            let _ = cr.set_source_surface(l, x.floor() - b as f64, y.floor() - b as f64);
            let _ = cr.paint();
        }
        if lit > 0.0 {
            let g = cairo::LinearGradient::new(0.0, y, 0.0, y + self.h);
            g.add_color_stop_rgba(0.0, 1.0, 1.0, 1.0, 0.92 * lit);
            g.add_color_stop_rgba(1.0, 0.88, 0.93, 1.0, 0.76 * lit);
            let _ = cr.set_source(&g);
            let _ = cr.paint();
        }
        self.body(cr, x, y);
        // pushed down: a dimple in the middle with a bright ring around it
        if z > 0.01 {
            let p = cairo::RadialGradient::new(0.0, 0.0, 0.0, 0.0, 0.0, 1.0);
            p.add_color_stop_rgba(0.0, 0.0, 0.0, 0.0, 0.26 * z);
            p.add_color_stop_rgba(0.5, 0.0, 0.0, 0.0, 0.07 * z);
            p.add_color_stop_rgba(0.72, 1.0, 1.0, 1.0, 0.16 * z);
            p.add_color_stop_rgba(1.0, 1.0, 1.0, 1.0, 0.0);
            let mut m = cairo::Matrix::identity();
            m.scale(1.0 / (self.w / 2.0 * 0.85 * (1.0 + 0.14 * z)), 1.0 / (self.h / 2.0 * 0.85 * (1.0 + 0.14 * z)));
            m.translate(-(x + self.w / 2.0), -(y + self.h / 2.0));
            p.set_matrix(m);
            let _ = cr.set_source(&p);
            let _ = cr.paint();
        }
        let _ = cr.restore();

        // the rim
        self.path(cr, x, y);
        cr.set_line_width(1.3);
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.62);
        let _ = cr.stroke();

        // the shine up left (flatter when pushed down) and the caustic down right ride on the
        // skin
        let k = if self.quiet_shine { 0.25 + 0.75 * z.min(1.0) } else { 1.0 };
        let (hx, hy, sw) = self.rim(x, y, -2.3, 0.55 + 0.15 * z);
        self.spot(cr, hx, hy, 0.30 * cap * sw * (1.0 - 0.35 * z), 0.95 * k);
        let (hx, hy, sw) = self.rim(x, y, 0.95, 0.62);
        self.spot(cr, hx, hy, 0.34 * cap * sw, 0.45 * k);
    }
}
