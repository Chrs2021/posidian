//! The derived streams, computed once in the server for every client (the filters
//! titan_water4.Slosh and titan-comp each ran for themselves; the user has a tremor, so motion
//! must pass deliberate moves and not a shake):
//!
//! - gravity: a 0.4 s low-pass of the accelerometer; its screen form is the screen's up (x
//!   right, y down: (g_x, -g_y) / 9.81, at most 1 long).
//! - motion: what's left, the phone's own motion, low-passed twice at 2.5 Hz (a tremor's
//!   4-12 Hz is gone, a move below ~3 Hz comes through); below a 0.6 m/s² dead zone nothing,
//!   above it the excess, at most 8 m/s² (Slosh's numbers).
//! - spin: the gyroscope's turn about the screen's normal, its drift followed while the phone is
//!   still, the same low-pass and a 0.12 rad/s dead zone (titan-comp's).

use std::f64::consts::PI;

pub const G: f64 = 9.81;
pub const GRAVITY_TAU: f64 = 0.4;
pub const MOTION_HZ: f64 = 2.5;
pub const MOTION_DEAD: f64 = 0.6;
pub const MOTION_LIMIT: f64 = 8.0;
pub const SPIN_DEAD: f64 = 0.12;
pub const DRIFT_TAU: f64 = 3.0;

/// the time step between two samples, s (0 for the first; never more than 0.1)
fn step(last: &mut Option<u64>, t: u64) -> f64 {
    let dt = match *last {
        Some(l) => (t.saturating_sub(l) as f64 / 1e9).min(0.1),
        None => 0.0,
    };
    *last = Some(t);
    dt
}

/// gravity and motion from the accelerometer
#[derive(Default)]
pub struct Accel {
    last: Option<u64>,
    g: Option<[f64; 3]>,
    m1: [f64; 3],
    m2: [f64; 3],
}

/// one accelerometer sample's derived values
pub struct AccelOut {
    pub gravity: [f64; 3],
    /// the screen's up: x right, y down, length <= 1
    pub up: [f64; 2],
    /// the motion, device axes
    pub motion: [f64; 3],
    /// the motion on the screen (x right, y down)
    pub motion_screen: [f64; 2],
}

impl Accel {
    pub fn reset(&mut self) {
        *self = Accel::default();
    }

    pub fn feed(&mut self, t: u64, a: [f64; 3]) -> AccelOut {
        let dt = step(&mut self.last, t);
        let g = self.g.get_or_insert(a);
        let k = dt / (GRAVITY_TAU + dt);
        for i in 0..3 {
            g[i] += k * (a[i] - g[i]);
        }
        let g = *g;
        let (mut ux, mut uy) = (g[0] / G, -g[1] / G);
        let n = ux.hypot(uy);
        if n > 1.0 {
            ux /= n;
            uy /= n;
        }
        // the motion on the screen (x right, y down; z out), tremor filtered out
        let b = 1.0 - (-2.0 * PI * MOTION_HZ * dt).exp();
        for (i, v) in [a[0] - g[0], -(a[1] - g[1]), a[2] - g[2]].into_iter().enumerate() {
            self.m1[i] += b * (v - self.m1[i]);
            self.m2[i] += b * (self.m1[i] - self.m2[i]);
        }
        let [mx, my, mz] = self.m2;
        let m = (mx * mx + my * my + mz * mz).sqrt();
        let k = if m <= MOTION_DEAD { 0.0 } else { (m - MOTION_DEAD).min(MOTION_LIMIT) / m };
        let (sx, sy, sz) = (mx * k, my * k, mz * k);
        AccelOut { gravity: g, up: [ux, uy], motion: [sx, -sy, sz], motion_screen: [sx, sy] }
    }
}

#[derive(Default)]
pub struct Spin {
    last: Option<u64>,
    bias: f64,
    a: f64,
    b: f64,
}

impl Spin {
    pub fn reset(&mut self) {
        *self = Spin::default();
    }

    /// the turn about the screen's normal (rad/s, counter-clockwise as seen)
    pub fn feed(&mut self, t: u64, w: [f64; 3]) -> f64 {
        let dt = step(&mut self.last, t);
        // the drift: followed slowly while the phone is still
        if (w[2] - self.bias).abs() < 0.05 {
            self.bias += (w[2] - self.bias) * (1.0 - (-dt / DRIFT_TAU).exp());
        }
        let k = 1.0 - (-2.0 * PI * MOTION_HZ * dt).exp();
        self.a += (w[2] - self.bias - self.a) * k;
        self.b += (self.a - self.b) * k;
        self.b.signum() * (self.b.abs() - SPIN_DEAD).max(0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// held still and tilted: gravity settles on it, no motion
    #[test]
    fn still_tilted() {
        let mut f = Accel::default();
        let a = [0.4 * G, 0.6 * G, (1.0f64 - 0.16 - 0.36).sqrt() * G];
        let mut out = None;
        for i in 0..500 {
            out = Some(f.feed(i * 20_000_000, a));
        }
        let o = out.unwrap();
        assert!((o.up[0] - 0.4).abs() < 1e-9 && (o.up[1] + 0.6).abs() < 1e-9);
        assert_eq!(o.motion, [0.0; 3]);
    }

    /// a tremor (8 Hz, 1.5 m/s²) is filtered under the dead zone; a deliberate move (1 Hz,
    /// 3 m/s²) comes through
    #[test]
    fn tremor_and_move() {
        let peak = |hz: f64, amp: f64| {
            let mut f = Accel::default();
            let mut max: f64 = 0.0;
            for i in 0..500u64 {
                let t = i as f64 * 0.02;
                let x = amp * (2.0 * PI * hz * t).sin();
                let o = f.feed(i * 20_000_000, [x, 0.0, G]);
                if i > 100 {
                    max = max.max(o.motion_screen[0].abs());
                }
            }
            max
        };
        assert_eq!(peak(8.0, 1.5), 0.0);
        assert!(peak(1.0, 3.0) > 1.0);
    }

    /// a still gyroscope's drift is learned away; a turn shows
    #[test]
    fn spin_drift() {
        let mut s = Spin::default();
        let mut last = 1.0;
        for i in 0..1000u64 {
            last = s.feed(i * 20_000_000, [0.0, 0.0, 0.03]);
        }
        assert_eq!(last, 0.0);
        for i in 1000..1100u64 {
            last = s.feed(i * 20_000_000, [0.0, 0.0, 1.0]);
        }
        assert!(last > 0.5);
    }
}
