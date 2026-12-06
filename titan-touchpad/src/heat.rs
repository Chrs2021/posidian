//! The heat map: a grid over the pad (square cells, CELL_MM on a side) that touches warm.
//!
//! A cell's heat is in seconds of a finger resting on it: a resting finger adds its dwell time
//! under a Gaussian footprint (peak 1, SIGMA_MM), and a moving one also PER_MM for each mm it
//! travels, spread along its path, so a quick swipe still leaves a trail. The map fades by a
//! factor per frame (exp(-dt / tau)); shown, heat h is 1 - exp(-h / SATURATE) through COLOURS.

/// a cell's side
pub const CELL_MM: f64 = 0.5;
/// the footprint's standard deviation (a fingertip's contact is ~8 mm across)
pub const SIGMA_MM: f64 = 2.5;
/// heat a moving finger leaves per mm, besides its dwell
pub const PER_MM: f64 = 0.04;
/// the heat (s) shown at 63 % of the scale
pub const SATURATE: f32 = 1.2;
/// heat below this is gone
const FLOOR: f32 = 1e-4;

pub struct Heat {
    pub w: usize,
    pub h: usize,
    cells: Vec<f32>,
    /// the footprint: (2r + 1)^2 weights, peak 1
    kernel: Vec<f32>,
    radius: i32,
}

impl Heat {
    /// a map over a surface this many mm across
    pub fn new(width_mm: f64, height_mm: f64) -> Heat {
        let w = (width_mm / CELL_MM).ceil().clamp(8.0, 400.0) as usize;
        let h = (height_mm / CELL_MM).ceil().clamp(8.0, 400.0) as usize;
        let sigma = SIGMA_MM / CELL_MM;
        let radius = (3.0 * sigma).ceil() as i32;
        let mut kernel = Vec::new();
        for dy in -radius..=radius {
            for dx in -radius..=radius {
                kernel.push((-((dx * dx + dy * dy) as f64) / (2.0 * sigma * sigma)).exp() as f32);
            }
        }
        Heat { w, h, cells: vec![0.0; w * h], kernel, radius }
    }

    pub fn get(&self, x: usize, y: usize) -> f32 {
        self.cells[y * self.w + x]
    }

    /// the hottest cell
    pub fn max(&self) -> f32 {
        self.cells.iter().copied().fold(0.0, f32::max)
    }

    pub fn total(&self) -> f64 {
        self.cells.iter().map(|&c| c as f64).sum()
    }

    pub fn clear(&mut self) {
        self.cells.fill(0.0);
    }

    /// add `amount` under the footprint centred on the cell at (u, v), fractions of the surface
    /// (off the surface: nothing)
    pub fn splat(&mut self, u: f64, v: f64, amount: f32) {
        if !(0.0..=1.0).contains(&u) || !(0.0..=1.0).contains(&v) {
            return;
        }
        // cell i covers [i, i + 1) / w
        let cx = ((u * self.w as f64) as i32).min(self.w as i32 - 1);
        let cy = ((v * self.h as f64) as i32).min(self.h as i32 - 1);
        let r = self.radius;
        let side = (2 * r + 1) as usize;
        for dy in -r..=r {
            let y = cy + dy;
            if y < 0 || y >= self.h as i32 {
                continue;
            }
            for dx in -r..=r {
                let x = cx + dx;
                if x < 0 || x >= self.w as i32 {
                    continue;
                }
                let k = self.kernel[(dy + r) as usize * side + (dx + r) as usize];
                self.cells[y as usize * self.w + x as usize] += amount * k;
            }
        }
    }

    /// A finger's step from `from` to `to` (fractions of the surface) after resting `dwell` s:
    /// dwell + PER_MM per mm moved, spread in cell-sized steps along the way (`from` itself
    /// was warmed by the step before). Without `from`, the finger just landed at `to`.
    pub fn stroke(&mut self, from: Option<(f64, f64)>, to: (f64, f64), dwell: f64) {
        let Some(from) = from else {
            self.splat(to.0, to.1, dwell as f32);
            return;
        };
        let (dx, dy) = ((to.0 - from.0) * self.w as f64 * CELL_MM, (to.1 - from.1) * self.h as f64 * CELL_MM);
        let mm = dx.hypot(dy);
        let steps = (mm / CELL_MM).ceil().max(1.0) as usize;
        let each = ((dwell + mm * PER_MM) / steps as f64) as f32;
        for i in 1..=steps {
            let t = i as f64 / steps as f64;
            self.splat(from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t, each);
        }
    }

    /// multiply every cell by `factor` (fading)
    pub fn fade(&mut self, factor: f32) {
        for c in &mut self.cells {
            *c *= factor;
            if *c < FLOOR {
                *c = 0.0;
            }
        }
    }

    /// the map as a Cairo ARGB32 image (premultiplied, native-endian words), `stride` bytes a row
    pub fn to_argb(&self, stride: usize) -> Vec<u8> {
        let mut out = vec![0u8; stride * self.h];
        for y in 0..self.h {
            for x in 0..self.w {
                let [r, g, b, a] = colour(shown(self.get(x, y)));
                let pm = |c: f32| (c * a * 255.0).round() as u32;
                let px = (((a * 255.0).round() as u32) << 24) | (pm(r) << 16) | (pm(g) << 8) | pm(b);
                let o = y * stride + x * 4;
                out[o..o + 4].copy_from_slice(&px.to_ne_bytes());
            }
        }
        out
    }
}

/// heat as a fraction of the scale, 0..1
pub fn shown(heat: f32) -> f32 {
    1.0 - (-heat / SATURATE).exp()
}

/// the scale: (position, r, g, b, alpha); cold is clear, then blue, cyan, yellow, orange, red,
/// white-hot
const COLOURS: [(f32, [f32; 4]); 7] = [
    (0.00, [0.10, 0.20, 1.00, 0.00]),
    (0.12, [0.15, 0.35, 1.00, 0.55]),
    (0.30, [0.00, 0.85, 1.00, 0.80]),
    (0.50, [0.70, 1.00, 0.25, 0.88]),
    (0.68, [1.00, 0.78, 0.10, 0.93]),
    (0.85, [1.00, 0.30, 0.12, 0.96]),
    (1.00, [1.00, 0.92, 0.85, 1.00]),
];

/// a point on the scale (t 0..1) as straight (r, g, b, a), 0..1
pub fn colour(t: f32) -> [f32; 4] {
    let t = t.clamp(0.0, 1.0);
    for w in COLOURS.windows(2) {
        let ((t0, c0), (t1, c1)) = (w[0], w[1]);
        if t <= t1 {
            let f = (t - t0) / (t1 - t0);
            return std::array::from_fn(|i| c0[i] + (c1[i] - c0[i]) * f);
        }
    }
    COLOURS[COLOURS.len() - 1].1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pad() -> Heat {
        Heat::new(65.45, 27.69)
    }

    #[test]
    fn size() {
        let h = pad();
        assert_eq!((h.w, h.h), (131, 56));
    }

    #[test]
    fn splat_peaks_where_it_lands() {
        let mut h = pad();
        h.splat(0.5, 0.5, 1.0);
        let (cx, cy) = (65, 28);
        assert!((h.get(cx, cy) - 1.0).abs() < 1e-6);
        assert_eq!(h.max(), h.get(cx, cy));
        // symmetric, and falling off
        assert!((h.get(cx - 3, cy) - h.get(cx + 3, cy)).abs() < 1e-6);
        assert!(h.get(cx + 3, cy) < h.get(cx + 1, cy));
        assert_eq!(h.get(0, 0), 0.0);
    }

    #[test]
    fn splat_at_the_edge_is_clipped() {
        let mut h = pad();
        h.splat(0.0, 1.0, 2.0);
        assert!((h.get(0, h.h - 1) - 2.0).abs() < 1e-6);
        h.splat(5.0, -5.0, 1.0); // off the pad: nothing, and no panic
        assert!((h.max() - 2.0).abs() < 1e-6);
    }

    #[test]
    fn stroke_leaves_a_trail() {
        let mut h = pad();
        h.stroke(Some((0.2, 0.5)), (0.8, 0.5), 0.01);
        let y = 28;
        // warm all along the way, cold above it
        for x in [30, 50, 70, 90, 104] {
            assert!(h.get(x, y) > 0.03, "x {x}: {}", h.get(x, y));
        }
        assert_eq!(h.get(65, 0), 0.0);
        // the heat added is (dwell + PER_MM * mm) footprints
        let mm = 0.6 * 65.5;
        let footprint: f64 = h.kernel.iter().map(|&k| k as f64).sum();
        assert!((h.total() / footprint - (0.01 + PER_MM * mm)).abs() < 0.01);
    }

    #[test]
    fn resting_finger_warms_its_spot() {
        let mut h = pad();
        let mut at = None;
        for _ in 0..100 {
            h.stroke(at, (0.3, 0.6), 0.01);
            at = Some((0.3, 0.6));
        }
        assert!((h.max() - 1.0).abs() < 0.01, "1 s rest is 1 s of heat: {}", h.max());
    }

    #[test]
    fn fade_and_clear() {
        let mut h = pad();
        h.splat(0.5, 0.5, 1.0);
        h.fade(0.5);
        assert!((h.max() - 0.5).abs() < 1e-6);
        h.fade(1e-5);
        assert_eq!(h.max(), 0.0, "tiny heat goes to zero");
        h.splat(0.5, 0.5, 1.0);
        h.clear();
        assert_eq!(h.total(), 0.0);
    }

    #[test]
    fn scale() {
        assert_eq!(colour(0.0)[3], 0.0, "cold is clear");
        assert_eq!(colour(1.0), [1.0, 0.92, 0.85, 1.0]);
        assert_eq!(colour(7.0), colour(1.0));
        let mut last = -1.0;
        for i in 0..=100 {
            let a = colour(i as f32 / 100.0)[3];
            assert!(a >= last, "alpha rises with heat");
            last = a;
        }
        assert_eq!(shown(0.0), 0.0);
        assert!((shown(SATURATE) - 0.632).abs() < 0.001);
    }

    #[test]
    fn image() {
        let mut h = pad();
        let stride = h.w * 4;
        assert!(h.to_argb(stride).iter().all(|&b| b == 0), "a cold map is clear");
        h.splat(0.5, 0.5, 100.0);
        let img = h.to_argb(stride);
        let o = 28 * stride + 65 * 4;
        let px = u32::from_ne_bytes(img[o..o + 4].try_into().unwrap());
        assert_eq!(px >> 24, 255, "white-hot is opaque");
        assert!((px >> 16 & 0xff) >= (px & 0xff), "and red over blue");
    }
}
