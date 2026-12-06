//! A droplet's membrane (Weston's `struct drop`, drop_step, drop_path and draw_droplet, ported
//! call for call): DROP_N points around the rim, each on a spring (DROP_K) to its rest shape,
//! coupled to its neighbours (DROP_T, surface tension), damped (DROP_D). A poke dents it (the
//! rest bulges, keeping the volume) or, pushed in the middle, spreads it. The lock screen's
//! bubble is one, pulled outward.

use gtk::cairo::{self, Context};
use std::f64::consts::PI;

use crate::water::{DROP_D, DROP_K, DROP_MAX_IN, DROP_MAX_OUT, DROP_T};

pub const DROP_N: usize = 40;

#[derive(Clone)]
pub struct Drop {
    /// radial offset (fraction of r), speed
    pub o: [f64; DROP_N],
    pub v: [f64; DROP_N],
    pub poking: bool,
    /// where, how deep, how wide the dent
    pub ang: f64,
    pub depth: f64,
    pub sigma: f64,
    /// pushed down in the middle: it spreads
    pub spread: f64,
    /// how far it may bulge (0: DROP_MAX_OUT)
    pub max_out: f64,
}

impl Default for Drop {
    fn default() -> Drop {
        Drop { o: [0.0; DROP_N], v: [0.0; DROP_N], poking: false, ang: 0.0, depth: 0.0, sigma: 0.0, spread: 0.0, max_out: 0.0 }
    }
}

impl Drop {
    /// the rim's radius (a fraction of r) that way
    pub fn rim(&self, ang: f64) -> f64 {
        let a = (ang % (2.0 * PI) + 2.0 * PI) % (2.0 * PI);
        1.0 + self.o[(a / (2.0 * PI) * DROP_N as f64).round() as usize % DROP_N]
    }

    /// one step of dt seconds; whether it still moves
    pub fn step(&mut self, dt: f64) -> bool {
        let mut tgt = [0.0; DROP_N];
        let mut active = self.poking;
        if self.poking {
            let mut mean = 0.0;
            for (k, t) in tgt.iter_mut().enumerate() {
                let a = 2.0 * PI * k as f64 / DROP_N as f64 - self.ang;
                let a = a.sin().atan2(a.cos());
                *t = -self.depth * (-a * a / (2.0 * self.sigma * self.sigma)).exp();
                mean += *t;
            }
            mean /= DROP_N as f64;
            for t in tgt.iter_mut() {
                // keep the volume; pushed down, spread
                *t += self.spread - mean;
            }
        }
        for k in 0..DROP_N {
            let lap = self.o[(k + DROP_N - 1) % DROP_N] + self.o[(k + 1) % DROP_N] - 2.0 * self.o[k];
            self.v[k] += (DROP_K * (tgt[k] - self.o[k]) - DROP_D * self.v[k] + DROP_T * lap) * dt;
        }
        let max_out = if self.max_out > 0.0 { self.max_out } else { DROP_MAX_OUT };
        for k in 0..DROP_N {
            self.o[k] += self.v[k] * dt;
            self.o[k] = self.o[k].clamp(-DROP_MAX_IN, max_out);
            if self.o[k].abs() > 0.0008 || self.v[k].abs() > 0.002 {
                active = true;
            }
        }
        active
    }

    /// the membrane as a closed Catmull-Rom curve around (cx, cy)
    pub fn path(&self, cr: &Context, cx: f64, cy: f64, r: f64) {
        let mut px = [0.0; DROP_N];
        let mut py = [0.0; DROP_N];
        for k in 0..DROP_N {
            let a = 2.0 * PI * k as f64 / DROP_N as f64;
            px[k] = cx + r * (1.0 + self.o[k]) * a.cos();
            py[k] = cy + r * (1.0 + self.o[k]) * a.sin();
        }
        cr.move_to(px[0], py[0]);
        for k in 0..DROP_N {
            let (k0, k2, k3) = ((k + DROP_N - 1) % DROP_N, (k + 1) % DROP_N, (k + 2) % DROP_N);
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

    /// the droplet: a clear body, a brighter rim, a highlight up left and a caustic down right
    pub fn draw(&self, cr: &Context, cx: f64, cy: f64, r: f64) {
        // how far it is pushed down, 0..1
        let z = (self.o.iter().sum::<f64>() / DROP_N as f64 / 0.14).clamp(0.0, 1.0);

        self.path(cr, cx, cy, r);
        let p = cairo::RadialGradient::new(cx, cy, r * 0.2, cx, cy, r);
        p.add_color_stop_rgba(0.0, 1.0, 1.0, 1.0, 0.04);
        p.add_color_stop_rgba(0.72, 1.0, 1.0, 1.0, 0.09);
        p.add_color_stop_rgba(1.0, 1.0, 1.0, 1.0, 0.32);
        let _ = cr.set_source(&p);
        let _ = cr.fill_preserve();
        cr.set_line_width(1.2);
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.58);
        let _ = cr.stroke();

        // pushed down: a dimple in the middle with a bright ring around it
        if z > 0.01 {
            let dr = r * (1.0 + z * 0.14) * 0.85;
            let p = cairo::RadialGradient::new(cx, cy, 0.0, cx, cy, dr);
            p.add_color_stop_rgba(0.0, 0.0, 0.0, 0.0, 0.26 * z);
            p.add_color_stop_rgba(0.5, 0.0, 0.0, 0.0, 0.07 * z);
            p.add_color_stop_rgba(0.72, 1.0, 1.0, 1.0, 0.16 * z);
            p.add_color_stop_rgba(1.0, 1.0, 1.0, 1.0, 0.0);
            cr.arc(cx, cy, dr, 0.0, 2.0 * PI);
            let _ = cr.set_source(&p);
            let _ = cr.fill();
        }

        // highlight up left and caustic down right ride on the membrane; a pushed-down drop is
        // flatter: the highlight shrinks and moves out
        let a = -2.3;
        let mut f = self.rim(a);
        let hx = cx + r * f * (0.55 + 0.15 * z) * a.cos();
        let hy = cy + r * f * (0.55 + 0.15 * z) * a.sin();
        f *= 1.0 - 0.35 * z;
        let p = cairo::RadialGradient::new(hx, hy, 0.0, hx, hy, 0.30 * r * f);
        p.add_color_stop_rgba(0.0, 1.0, 1.0, 1.0, 0.9);
        p.add_color_stop_rgba(1.0, 1.0, 1.0, 1.0, 0.0);
        cr.arc(hx, hy, 0.30 * r * f, 0.0, 2.0 * PI);
        let _ = cr.set_source(&p);
        let _ = cr.fill();

        let a: f64 = 0.95;
        let f = self.rim(a);
        let hx = cx + r * f * 0.62 * a.cos();
        let hy = cy + r * f * 0.62 * a.sin();
        let p = cairo::RadialGradient::new(hx, hy, 0.0, hx, hy, 0.34 * r * f);
        p.add_color_stop_rgba(0.0, 1.0, 1.0, 1.0, 0.38);
        p.add_color_stop_rgba(1.0, 1.0, 1.0, 1.0, 0.0);
        cr.arc(hx, hy, 0.34 * r * f, 0.0, 2.0 * PI);
        let _ = cr.set_source(&p);
        let _ = cr.fill();
    }
}
