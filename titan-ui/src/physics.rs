//! The water's physics (titan_water4: Spring, Membrane, fourier), ported number for number;
//! tests/golden.json (from tests/golden.py, run against the Python) holds trajectories both must
//! follow.

use std::f64::consts::PI;

pub const N: usize = 40; // membrane points
pub const HARMONICS: usize = 9; // Fourier terms the shader gets: 1 + 2 * 9 = 19 floats
pub const SIZE: f64 = 150.0; // the droplet widget, as on the board
pub const R: f64 = 54.0; // the droplet's radius at rest
pub const MARGIN: f64 = 32.0; // drawn outside the widget: bulges and the shadow
pub const CLAMP_IN: f64 = -0.45;
pub const CLAMP_OUT: f64 = 0.35;
pub const SLOSH_SHIFT: f64 = 7.0;
pub const SLOSH_STRETCH: f64 = 4.0;
pub const SLOSH_SQUASH: f64 = 2.0;
pub const TILT_LIGHT: f64 = 0.7;
pub const TILT_SHIFT: f64 = 6.0;
pub const LEAN: f64 = 0.132;
pub const LEAN_TAPER: f64 = 0.35;
pub const LEAN_SHIFT: f64 = 0.072;
pub const LEAN_MIN_R: f64 = 24.0;

fn ang(k: usize) -> f64 {
    k as f64 * (2.0 * PI / N as f64)
}

/// how far a droplet of radius r sits downhill of its place (px, x y)
pub fn lean_shift(up: (f64, f64), r: f64) -> (f64, f64) {
    let k = LEAN_SHIFT * r.max(LEAN_MIN_R);
    (-up.0 * k, -up.1 * k)
}

/// the skin's Fourier series: [mean, a1, b1, ... aH, bH]
pub fn fourier(o: &[f64; N]) -> [f64; 1 + 2 * HARMONICS] {
    let mut f = [0.0; 1 + 2 * HARMONICS];
    f[0] = o.iter().map(|v| v * (1.0 / N as f64)).sum();
    for n in 1..=HARMONICS {
        let (mut a, mut b) = (0.0, 0.0);
        for (k, v) in o.iter().enumerate() {
            a += (n as f64 * ang(k)).cos() * (2.0 / N as f64) * v;
            b += (n as f64 * ang(k)).sin() * (2.0 / N as f64) * v;
        }
        f[2 * n - 1] = a;
        f[2 * n] = b;
    }
    f
}

/// a mass on a damped spring: x moves toward t; k stiffness, c damping (per unit mass);
/// resting within eps (the board's)
#[derive(Debug, Clone)]
pub struct Spring {
    pub x: f64,
    pub t: f64,
    pub v: f64,
    pub k: f64,
    pub c: f64,
    pub eps: f64,
}

impl Spring {
    pub fn new(x: f64, k: f64, c: f64, eps: f64) -> Self {
        Spring { x, t: x, v: 0.0, k, c, eps }
    }

    pub fn step(&mut self, dt: f64) {
        self.v += (self.k * (self.t - self.x) - self.c * self.v) * dt;
        self.x += self.v * dt;
    }

    pub fn resting(&self) -> bool {
        (self.t - self.x).abs() < self.eps && self.v.abs() < self.eps * 10.0
    }

    pub fn snap(&mut self, x: Option<f64>) {
        if let Some(x) = x {
            self.t = x;
        }
        self.x = self.t;
        self.v = 0.0;
    }
}

/// a press on the skin: (angle, depth, sigma, spread)
pub type Poke = (f64, f64, f64, f64);

/// The droplet's skin: N radial offsets (fractions of R) on springs, coupled to their neighbours
/// like surface tension, damped (the board's numbers: K 150 + 200 t, T 700 + 2200 t, D 9,
/// tension t = 0.5). The springs pull toward a rest shape: round, or leaning downhill when the
/// phone is tilted (set_lean).
#[derive(Debug, Clone)]
pub struct Membrane {
    pub o: [f64; N],
    pub v: [f64; N],
    pub lo: f64,
    pub hi: f64,
    pub poke: Option<Poke>,
    pub k: f64,
    pub t: f64,
    pub d: f64,
    /// the phone's motion felt by the water (Slosh), m/s²
    pub ext: (f64, f64, f64),
    pub rest: [f64; N],
    lrest: [f64; N],
    lean: (f64, f64),
    poke_cache: Option<(Poke, [f64; N])>,
    ext_cache: Option<((f64, f64, f64), [f64; N])>,
}

impl Default for Membrane {
    fn default() -> Self {
        Membrane::new(0.5, (CLAMP_IN, CLAMP_OUT))
    }
}

impl Membrane {
    pub fn new(tension: f64, clamp: (f64, f64)) -> Self {
        Membrane {
            o: [0.0; N],
            v: [0.0; N],
            lo: clamp.0,
            hi: clamp.1,
            poke: None,
            k: 150.0 + 200.0 * tension,
            t: 700.0 + 2200.0 * tension,
            d: 9.0,
            ext: (0.0, 0.0, 0.0),
            rest: [0.0; N],
            lrest: [0.0; N],
            lean: (0.0, 0.0),
            poke_cache: None,
            ext_cache: None,
        }
    }

    /// L @ x: the springs (-K) and the surface tension (T * 0.11 times the neighbours' Laplacian)
    fn apply_l(&self, x: &[f64; N]) -> [f64; N] {
        let tt = self.t * 0.11;
        let mut out = [0.0; N];
        for k in 0..N {
            out[k] = -self.k * x[k] + tt * (x[(k + N - 1) % N] + x[(k + 1) % N] - 2.0 * x[k]);
        }
        out
    }

    /// lean downhill: (lx, ly) points down the slope on the screen, its length the tilt (0
    /// flat .. 1 on edge). The rest shape bulges toward it and tapers away from it; true if it
    /// changed enough to move the skin
    pub fn set_lean(&mut self, lx: f64, ly: f64) -> bool {
        if (lx - self.lean.0).hypot(ly - self.lean.1) < 0.02 {
            return false;
        }
        self.lean = (lx, ly);
        let t = lx.hypot(ly);
        if t < 1e-3 {
            self.rest = [0.0; N];
        } else {
            for k in 0..N {
                let c = (lx * ang(k).cos() + ly * ang(k).sin()) / t;
                self.rest[k] = LEAN * t * (c + LEAN_TAPER * (2.0 * c * c - 1.0));
            }
        }
        self.lrest = self.apply_l(&self.rest);
        true
    }

    /// finger at (x, y) from the centre, px (the drop's radius): toward the middle the drop is
    /// pushed down (it spreads), toward the rim it's dented there
    pub fn poke_at(&mut self, x: f64, y: f64, radius: f64) {
        let dist = (x.hypot(y) / radius).min(1.0);
        let mut w = ((dist - 0.12) / 0.63).clamp(0.0, 1.0);
        w = w * w * (3.0 - 2.0 * w);
        self.poke = Some((y.atan2(x), (0.12 + 0.26 * dist) * w, 0.55 - 0.18 * dist, 0.14 * (1.0 - w)));
    }

    fn poke_force(&mut self) -> [f64; N] {
        let p = self.poke.expect("a poke");
        if let Some((cp, f)) = self.poke_cache
            && cp == p
        {
            return f;
        }
        let (a0, depth, sigma, spread) = p;
        let mut tgt = [0.0; N];
        for (k, t) in tgt.iter_mut().enumerate() {
            let d = ang(k) - a0;
            let a = d.sin().atan2(d.cos()); // wrapped to -pi..pi
            *t = -depth * (-(a * a) / (2.0 * sigma * sigma)).exp();
        }
        let mean = tgt.iter().sum::<f64>() / N as f64;
        let mut f = [0.0; N];
        for k in 0..N {
            f[k] = self.k * (tgt[k] + (spread - mean));
        }
        self.poke_cache = Some((p, f));
        f
    }

    /// the inertial force on the water along each point's normal (the side it pushes toward
    /// bulges, the other flattens; it stretches the drop along the motion; in and out of the
    /// screen squashes it)
    fn ext_force(&mut self) -> [f64; N] {
        if let Some((ce, f)) = self.ext_cache
            && ce == self.ext
        {
            return f;
        }
        let (fx, fy, fz) = self.ext;
        let fm = fx.hypot(fy);
        let mut f = [0.0; N];
        for (k, out) in f.iter_mut().enumerate() {
            let pr = fx * ang(k).cos() + fy * ang(k).sin();
            let mut force = SLOSH_SHIFT * pr + SLOSH_SQUASH * fz;
            if fm != 0.0 {
                force += SLOSH_STRETCH * (pr * pr / fm - fm / 2.0);
            }
            *out = force;
        }
        self.ext_cache = Some((self.ext, f));
        f
    }

    /// advance; true while it still moves
    pub fn step(&mut self, dt: f64) -> bool {
        let mut acc = self.apply_l(&self.o);
        for k in 0..N {
            acc[k] -= self.lrest[k];
            acc[k] -= self.d * self.v[k];
        }
        let mut active = false;
        if self.poke.is_some() {
            let f = self.poke_force();
            for k in 0..N {
                acc[k] += f[k];
            }
            active = true;
        }
        if self.ext != (0.0, 0.0, 0.0) {
            let f = self.ext_force();
            for k in 0..N {
                acc[k] += f[k];
            }
            active = true;
        }
        let (mut omax, mut omin, mut vmax, mut vmin) = (f64::MIN, f64::MAX, f64::MIN, f64::MAX);
        for k in 0..N {
            self.v[k] += acc[k] * dt;
            self.o[k] += self.v[k] * dt;
            self.o[k] = self.o[k].min(self.hi).max(self.lo);
            let off = self.o[k] - self.rest[k];
            omax = omax.max(off);
            omin = omin.min(off);
            vmax = vmax.max(self.v[k]);
            vmin = vmin.min(self.v[k]);
        }
        active || omax > 0.0008 || omin < -0.0008 || vmax > 0.002 || vmin < -0.002
    }

    pub fn offset(&self, a: f64) -> f64 {
        let k = (crate::water::round_half_even(a.rem_euclid(2.0 * PI) / (2.0 * PI) * N as f64) as usize) % N;
        self.o[k]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn golden() -> serde_json::Value {
        serde_json::from_str(include_str!("../tests/golden.json")).expect("tests/golden.json")
    }

    fn close(a: f64, b: f64, what: &str) {
        assert!((a - b).abs() < 1e-9, "{what}: rust {a} python {b}");
    }

    #[test]
    fn spring_as_python() {
        let g = golden();
        let mut s = Spring::new(0.0, 200.0, 19.0, 0.001);
        s.t = 1.0;
        for (i, want) in g["spring"].as_array().unwrap().iter().enumerate() {
            s.step(1.0 / 120.0);
            close(s.x, want[0].as_f64().unwrap(), &format!("spring x, step {i}"));
            close(s.v, want[1].as_f64().unwrap(), &format!("spring v, step {i}"));
        }
    }

    #[test]
    fn membrane_as_python() {
        let g = golden();
        for case in g["membrane"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let mut m = Membrane::default();
            if let Some(l) = case["lean"].as_array() {
                m.set_lean(l[0].as_f64().unwrap(), l[1].as_f64().unwrap());
            }
            if let Some(p) = case["poke"].as_array() {
                m.poke_at(p[0].as_f64().unwrap(), p[1].as_f64().unwrap(), R);
            }
            if let Some(e) = case["ext"].as_array() {
                m.ext = (e[0].as_f64().unwrap(), e[1].as_f64().unwrap(), e[2].as_f64().unwrap());
            }
            let release = case["release_at"].as_u64().unwrap_or(u64::MAX) as usize;
            for (i, frame) in case["frames"].as_array().unwrap().iter().enumerate() {
                if i == release {
                    m.poke = None;
                    m.ext = (0.0, 0.0, 0.0);
                }
                let moving = m.step(1.0 / 60.0);
                assert_eq!(moving, frame["moving"].as_bool().unwrap(), "{name}: moving, frame {i}");
                for (k, want) in frame["o"].as_array().unwrap().iter().enumerate() {
                    close(m.o[k], want.as_f64().unwrap(), &format!("{name}: o[{k}], frame {i}"));
                }
                for (k, want) in frame["f"].as_array().unwrap().iter().enumerate() {
                    close(fourier(&m.o)[k], want.as_f64().unwrap(), &format!("{name}: fourier[{k}], frame {i}"));
                }
            }
        }
    }
}
