//! Low light: a burst merged into one frame. In the dark the exposure stays short (an unsteady
//! hand blurs longer ones: ae_max_us in the driver) and the gain goes up, and with it the noise;
//! averaging N frames of the same scene cuts the noise by up to sqrt(N) without a longer
//! exposure. The frames move between each other with the hand, so each is aligned to the
//! reference (the sharpest of the burst) before it is added:
//!
//! - globally: the luma's shift found coarse to fine over a pyramid (1/8 to full size);
//! - locally: per TILE x TILE tile, a small search around that (the hand also turns the phone a
//!   little, which shifts the corners differently from the middle); the tiles' shifts are
//!   interpolated between their centres, so every pixel gets its own sub-pixel shift, sampled
//!   bilinearly;
//! - robustly: each frame is weighed per BLOCK x BLOCK block by how well it matches the
//!   reference there, against the noise expected between two frames: what moved (a person, a
//!   branch) or didn't align is left out instead of ghosting. The weights are interpolated
//!   between blocks so there are no edges.
//!
//! On packed YUYV frames as the pipeline gives them; luma at full resolution, chroma at its own
//! (half across). Rows go to as many threads as there are CPUs.

use crate::pipeline::Frame;

pub const TILE: usize = 64; // local alignment tiles, px
const BLOCK: usize = 16; // robustness weights, px
const LEVELS: u32 = 4; // pyramid: full, 1/2, 1/4, 1/8
const COARSE_R: i32 = 12; // search at 1/8: +-96 px at full size
const FINE_R: i32 = 2; // refining at each finer level
const LOCAL_R: i32 = 3; // per tile, around the global shift, px

/// a luma plane
#[derive(Clone)]
struct Plane {
    w: usize,
    h: usize,
    v: Vec<u16>,
}

impl Plane {
    fn of(f: &Frame) -> Plane {
        let (w, h) = (f.w as usize, f.h as usize);
        let mut v = vec![0u16; w * h];
        for y in 0..h {
            let row = &f.data[y * f.stride..y * f.stride + 2 * w];
            for x in 0..w {
                v[y * w + x] = row[2 * x] as u16;
            }
        }
        Plane { w, h, v }
    }

    fn half(&self) -> Plane {
        let (w, h) = (self.w / 2, self.h / 2);
        let mut v = vec![0u16; w * h];
        for y in 0..h {
            for x in 0..w {
                let i = 2 * y * self.w + 2 * x;
                v[y * w + x] = (self.v[i] + self.v[i + 1] + self.v[i + self.w] + self.v[i + self.w + 1] + 2) / 4;
            }
        }
        Plane { w, h, v }
    }

    #[inline]
    fn at(&self, x: usize, y: usize) -> u16 {
        self.v[y * self.w + x]
    }
}

fn pyramid(f: &Frame) -> Vec<Plane> {
    let mut p = vec![Plane::of(f)];
    for _ in 1..LEVELS {
        let n = p.last().unwrap().half();
        p.push(n);
    }
    p
}

/// mean absolute difference of `b` shifted by (dx, dy) against `a` over a rectangle (every
/// `step`th pixel); None if the rectangle falls outside `b`
fn sad(a: &Plane, b: &Plane, rect: (usize, usize, usize, usize), dx: i32, dy: i32, step: usize) -> Option<u64> {
    let (x0, y0, x1, y1) = rect;
    let (bx0, by0) = (x0 as i32 + dx, y0 as i32 + dy);
    let (bx1, by1) = (x1 as i32 + dx, y1 as i32 + dy);
    if bx0 < 0 || by0 < 0 || bx1 > b.w as i32 || by1 > b.h as i32 {
        return None;
    }
    let mut s = 0u64;
    let mut y = y0;
    while y < y1 {
        let ra = &a.v[y * a.w..];
        let rb = &b.v[(y as i32 + dy) as usize * b.w..];
        let mut x = x0;
        while x < x1 {
            s += (ra[x] as i32 - rb[(x as i32 + dx) as usize] as i32).unsigned_abs() as u64;
            x += step;
        }
        y += step;
    }
    Some(s)
}

/// the best (dx, dy) within +-r around (cx, cy)
fn search(a: &Plane, b: &Plane, rect: (usize, usize, usize, usize), cx: i32, cy: i32, r: i32, step: usize) -> (i32, i32) {
    let mut best = (u64::MAX, cx, cy);
    for dy in cy - r..=cy + r {
        for dx in cx - r..=cx + r {
            if let Some(s) = sad(a, b, rect, dx, dy, step) {
                // ties: the smaller move
                let s = s * 64 + ((dx - cx).abs() + (dy - cy).abs()) as u64;
                if s < best.0 {
                    best = (s, dx, dy);
                }
            }
        }
    }
    (best.1, best.2)
}

/// where `f` has the reference's content: f(x + dx, y + dy) ~ ref(x, y), at full size
fn global_shift(rp: &[Plane], fp: &[Plane]) -> (i32, i32) {
    let (mut dx, mut dy) = (0i32, 0i32);
    for l in (0..LEVELS as usize).rev() {
        let (a, b) = (&rp[l], &fp[l]);
        let top = l == LEVELS as usize - 1;
        let r = if top { COARSE_R } else { FINE_R };
        // the middle of the frame, inside the search's reach
        let m = (r + dx.abs().max(dy.abs())) as usize + 2;
        let rect = (m.max(a.w / 8), m.max(a.h / 8), a.w - m.max(a.w / 8), a.h - m.max(a.h / 8));
        let step = if l == 0 { 4 } else if l == 1 { 2 } else { 1 };
        let (x, y) = search(a, b, rect, dx, dy, r, step);
        (dx, dy) = (x, y);
        if l > 0 {
            dx *= 2;
            dy *= 2;
        }
    }
    (dx, dy)
}

/// per tile (row-major, tiles across x down) shift, around the global one
fn local_shifts(r: &Plane, f: &Plane, g: (i32, i32)) -> (usize, usize, Vec<(i32, i32)>) {
    let (tx, ty) = (r.w.div_ceil(TILE), r.h.div_ceil(TILE));
    let mut out = vec![g; tx * ty];
    for j in 0..ty {
        for i in 0..tx {
            let rect = (i * TILE, j * TILE, ((i + 1) * TILE).min(r.w), ((j + 1) * TILE).min(r.h));
            if rect.2 - rect.0 < TILE / 2 || rect.3 - rect.1 < TILE / 2 {
                continue;
            }
            // flat tiles say nothing about the shift: keep the global one there
            let mut lo = u16::MAX;
            let mut hi = 0;
            for y in (rect.1..rect.3).step_by(4) {
                for x in (rect.0..rect.2).step_by(4) {
                    lo = lo.min(r.at(x, y));
                    hi = hi.max(r.at(x, y));
                }
            }
            if hi - lo < 12 {
                continue;
            }
            out[j * tx + i] = search(r, f, rect, g.0, g.1, LOCAL_R, 2);
        }
    }
    (tx, ty, out)
}

/// the noise's standard deviation in the reference's luma: the median absolute difference of
/// horizontal neighbours (texture lifts it a little; the median keeps edges out)
fn noise_sigma(r: &Plane) -> f32 {
    let mut d: Vec<u16> = Vec::with_capacity(r.w * r.h / 64);
    for y in (0..r.h).step_by(7) {
        for x in (0..r.w - 1).step_by(7) {
            d.push((r.at(x, y) as i32 - r.at(x + 1, y) as i32).unsigned_abs() as u16);
        }
    }
    if d.is_empty() {
        return 2.0;
    }
    let mid = d.len() / 2;
    let m = *d.select_nth_unstable(mid).1 as f32;
    // MAD of a difference of two: sigma * sqrt(2) * 0.6745
    (m / (0.6745 * std::f32::consts::SQRT_2)).max(1.0)
}

/// bilinear interpolation over a grid of values at cell centres (cell size `c`)
#[inline]
fn grid_at(gw: usize, gh: usize, c: usize, x: f32, y: f32, get: impl Fn(usize, usize) -> (f32, f32)) -> (f32, f32) {
    let fx = (x / c as f32 - 0.5).clamp(0.0, (gw - 1) as f32);
    let fy = (y / c as f32 - 0.5).clamp(0.0, (gh - 1) as f32);
    let (i, j) = (fx as usize, fy as usize);
    let (i1, j1) = ((i + 1).min(gw - 1), (j + 1).min(gh - 1));
    let (u, v) = (fx - i as f32, fy - j as f32);
    let (a, b, cc, d) = (get(i, j), get(i1, j), get(i, j1), get(i1, j1));
    let l = |p: f32, q: f32, r: f32, s: f32| (p * (1.0 - u) + q * u) * (1.0 - v) + (r * (1.0 - u) + s * u) * v;
    (l(a.0, b.0, cc.0, d.0), l(a.1, b.1, cc.1, d.1))
}

/// one frame's alignment to the reference
struct Aligned<'a> {
    f: &'a Frame,
    tx: usize,
    ty: usize,
    shift: Vec<(i32, i32)>,
    /// per BLOCK x BLOCK block: how much it counts (0-1)
    bw: usize,
    bh: usize,
    weight: Vec<f32>,
}

impl Aligned<'_> {
    #[inline]
    fn shift_at(&self, x: f32, y: f32) -> (f32, f32) {
        grid_at(self.tx, self.ty, TILE, x, y, |i, j| {
            let s = self.shift[j * self.tx + i];
            (s.0 as f32, s.1 as f32)
        })
    }

    #[inline]
    fn weight_at(&self, x: f32, y: f32) -> f32 {
        grid_at(self.bw, self.bh, BLOCK, x, y, |i, j| (self.weight[j * self.bw + i], 0.0)).0
    }
}

/// the byte at YUYV offset `c` (0 luma, 1 U, 3 V) sampled bilinearly at (x, y) of `f`, in that
/// component's own grid (luma: px; chroma: pairs); None outside
#[inline]
fn sample(f: &Frame, c: usize, x: f32, y: f32) -> Option<f32> {
    let (gw, step) = if c == 0 { (f.w as usize, 2) } else { (f.w as usize / 2, 4) };
    if x < 0.0 || y < 0.0 || x > (gw - 1) as f32 || y > (f.h - 1) as f32 {
        return None;
    }
    let (i, j) = (x as usize, y as usize);
    let (i1, j1) = ((i + 1).min(gw - 1), (j + 1).min(f.h as usize - 1));
    let (u, v) = (x - i as f32, y - j as f32);
    let p = |i: usize, j: usize| f.data[j * f.stride + i * step + c] as f32;
    Some((p(i, j) * (1.0 - u) + p(i1, j) * u) * (1.0 - v) + (p(i, j1) * (1.0 - u) + p(i1, j1) * u) * v)
}

/// how much a frame counts per block: 1 where its difference from the reference is what noise
/// alone gives, falling to 0 at twice that
fn block_weights(r: &Frame, a: &Aligned, sigma: f32) -> (usize, usize, Vec<f32>) {
    let (w, h) = (r.w as usize, r.h as usize);
    let (bw, bh) = (w.div_ceil(BLOCK), h.div_ceil(BLOCK));
    // E|x - y| for two frames' independent noise: 2 sigma / sqrt(pi)
    let e = 1.128 * sigma;
    let mut out = vec![0.0f32; bw * bh];
    for j in 0..bh {
        for i in 0..bw {
            let (mut s, mut n) = (0.0f32, 0u32);
            for y in (j * BLOCK..((j + 1) * BLOCK).min(h)).step_by(2) {
                for x in (i * BLOCK..((i + 1) * BLOCK).min(w)).step_by(2) {
                    let (dx, dy) = a.shift_at(x as f32, y as f32);
                    if let Some(v) = sample(a.f, 0, x as f32 + dx, y as f32 + dy) {
                        s += (v - r.data[y * r.stride + 2 * x] as f32).abs();
                        n += 1;
                    }
                }
            }
            if n > 0 {
                let d = s / n as f32;
                out[j * bw + i] = ((3.0 * e - d) / (1.5 * e)).clamp(0.0, 1.0);
            }
        }
    }
    (bw, bh, out)
}

/// The burst merged into one frame: `frames[reference]` (the sharpest) with the others aligned
/// to it and averaged in where they match. A frame of another size is left out.
pub fn merge(frames: &[Frame], reference: usize) -> Frame {
    let r = &frames[reference];
    let (w, h) = (r.w as usize, r.h as usize);
    let rp = pyramid(r);
    let sigma = noise_sigma(&rp[0]);
    let others: Vec<&Frame> =
        frames.iter().enumerate().filter(|(i, f)| *i != reference && f.w == r.w && f.h == r.h).map(|(_, f)| f).collect();
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).min(8);

    // align each frame (one thread each)
    let mut aligned: Vec<Aligned> = std::thread::scope(|sc| {
        let hs: Vec<_> = others
            .iter()
            .map(|f| {
                let rp = &rp;
                sc.spawn(move || {
                    let fp = pyramid(f);
                    let g = global_shift(rp, &fp);
                    let (tx, ty, shift) = local_shifts(&rp[0], &fp[0], g);
                    Aligned { f, tx, ty, shift, bw: 0, bh: 0, weight: Vec::new() }
                })
            })
            .collect();
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    std::thread::scope(|sc| {
        for a in aligned.iter_mut() {
            sc.spawn(move || {
                let (bw, bh, wt) = block_weights(r, a, sigma);
                (a.bw, a.bh, a.weight) = (bw, bh, wt);
            });
        }
    });

    // add them up, rows split across threads
    let stride = 2 * w;
    let mut out = vec![0u8; stride * h];
    let rows = h.div_ceil(threads);
    std::thread::scope(|sc| {
        for (k, chunk) in out.chunks_mut(rows * stride).enumerate() {
            let aligned = &aligned;
            sc.spawn(move || {
                for (ly, row) in chunk.chunks_mut(stride).enumerate() {
                    let y = k * rows + ly;
                    let src = &r.data[y * r.stride..];
                    for p in 0..w / 2 {
                        // luma: both pixels of the pair; chroma: the pair
                        let mut acc = [src[4 * p] as f32, src[4 * p + 1] as f32, src[4 * p + 2] as f32, src[4 * p + 3] as f32];
                        let mut wsum = [1.0f32; 4];
                        for a in aligned {
                            let xc = (2 * p) as f32 + 0.5;
                            let wt = a.weight_at(xc, y as f32);
                            if wt <= 0.0 {
                                continue;
                            }
                            let (dx, dy) = a.shift_at(xc, y as f32);
                            for (q, c, x) in [(0usize, 0usize, (2 * p) as f32), (2, 0, (2 * p) as f32 + 1.0)] {
                                if let Some(v) = sample(a.f, c, x + dx, y as f32 + dy) {
                                    acc[q] += wt * v;
                                    wsum[q] += wt;
                                }
                            }
                            for q in [1usize, 3] {
                                if let Some(v) = sample(a.f, q, p as f32 + dx / 2.0, y as f32 + dy) {
                                    acc[q] += wt * v;
                                    wsum[q] += wt;
                                }
                            }
                        }
                        for q in 0..4 {
                            row[4 * p + q] = (acc[q] / wsum[q]).round().clamp(0.0, 255.0) as u8;
                        }
                    }
                }
            });
        }
    });
    Frame { w: r.w, h: r.h, stride, data: out }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> f32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 40) as f32 / (1u64 << 24) as f32
        }
        /// roughly normal, sd 1
        fn gauss(&mut self) -> f32 {
            (0..12).map(|_| self.next()).sum::<f32>() - 6.0
        }
    }

    /// a textured scene: luma at any point (smooth stripes and blobs), chroma slowly varying
    fn scene(x: f32, y: f32) -> (f32, f32, f32) {
        let l = 120.0
            + 40.0 * (x * 0.031).sin() * (y * 0.023).cos()
            + 25.0 * (x * 0.11 + y * 0.07).sin()
            + 30.0 * ((x - 180.0).hypot(y - 120.0) * 0.09).cos();
        (l, 128.0 + 20.0 * (x * 0.01).sin(), 128.0 + 20.0 * (y * 0.013).cos())
    }

    /// the scene seen shifted by (sx, sy) (frame(x, y) = scene(x - sx, y - sy)), with noise
    fn frame(w: u32, h: u32, sx: f32, sy: f32, noise: f32, rng: &mut Rng) -> Frame {
        let stride = w as usize * 2;
        let mut data = vec![0u8; stride * h as usize];
        for y in 0..h as usize {
            for p in 0..w as usize / 2 {
                let x = 2 * p;
                let (l0, u, v) = scene(x as f32 - sx, y as f32 - sy);
                let (l1, _, _) = scene(x as f32 + 1.0 - sx, y as f32 - sy);
                let q = &mut data[y * stride + 4 * p..y * stride + 4 * p + 4];
                q[0] = (l0 + noise * rng.gauss()).round().clamp(0.0, 255.0) as u8;
                q[1] = (u + noise * rng.gauss()).round().clamp(0.0, 255.0) as u8;
                q[2] = (l1 + noise * rng.gauss()).round().clamp(0.0, 255.0) as u8;
                q[3] = (v + noise * rng.gauss()).round().clamp(0.0, 255.0) as u8;
            }
        }
        Frame { w, h, stride, data }
    }

    /// luma error against the clean scene inside a margin
    fn luma_rms(f: &Frame, m: usize) -> f32 {
        let (mut s, mut n) = (0.0f64, 0u64);
        for y in m..f.h as usize - m {
            for x in m..f.w as usize - m {
                let d = f.data[y * f.stride + 2 * x] as f32 - scene(x as f32, y as f32).0;
                s += (d * d) as f64;
                n += 1;
            }
        }
        (s / n as f64).sqrt() as f32
    }

    #[test]
    fn finds_the_shift() {
        let mut rng = Rng(7);
        let r = frame(640, 480, 0.0, 0.0, 3.0, &mut rng);
        let f = frame(640, 480, 37.0, -21.0, 3.0, &mut rng);
        // f(x + 37, y - 21) = scene(x, y) = r(x, y)
        assert_eq!(global_shift(&pyramid(&r), &pyramid(&f)), (37, -21));
    }

    #[test]
    fn merging_cuts_the_noise() {
        let mut rng = Rng(11);
        let shifts = [(0.0, 0.0), (5.0, 3.0), (-8.0, 2.0), (12.0, -6.0), (-3.0, -9.0), (7.0, 7.0)];
        let frames: Vec<Frame> = shifts.iter().map(|&(x, y)| frame(512, 384, x, y, 8.0, &mut rng)).collect();
        let one = luma_rms(&frames[0], 24);
        let m = merge(&frames, 0);
        let merged = luma_rms(&m, 24);
        eprintln!("rms one {one:.2} merged {merged:.2}");
        assert!(merged < one / 1.8, "rms {one} -> {merged}");
    }

    #[test]
    fn what_moved_does_not_ghost() {
        let mut rng = Rng(5);
        let mut frames: Vec<Frame> = (0..6).map(|i| frame(512, 384, i as f32, 0.0, 4.0, &mut rng)).collect();
        // a bright square only in frame 3, where the reference has the scene
        let f = &mut frames[3];
        for y in 100..160 {
            for x in 200..260 {
                f.data[y * f.stride + 2 * x] = 255;
            }
        }
        let m = merge(&frames, 0);
        // inside the square's middle the result stays near the scene (a ghost would add ~+20)
        let (mut s, mut n) = (0.0f32, 0);
        for y in 110..150 {
            for x in 207..250 {
                s += m.data[y * m.stride + 2 * x] as f32 - scene(x as f32, y as f32).0;
                n += 1;
            }
        }
        let bias = s / n as f32;
        assert!(bias.abs() < 6.0, "ghost: mean bias {bias}");
    }

    /// the scene turned by `a` radians about the middle, then shifted, with noise
    fn turned(w: u32, h: u32, a: f32, sx: f32, sy: f32, noise: f32, rng: &mut Rng) -> Frame {
        let mut f = frame(w, h, 0.0, 0.0, 0.0, rng);
        let (cx, cy) = (w as f32 / 2.0, h as f32 / 2.0);
        let (c, s) = (a.cos(), a.sin());
        for y in 0..h as usize {
            for x in 0..w as usize {
                let (u, v) = (x as f32 - sx - cx, y as f32 - sy - cy);
                let l = scene(c * u + s * v + cx, -s * u + c * v + cy).0;
                f.data[y * f.stride + 2 * x] = (l + noise * rng.gauss()).round().clamp(0.0, 255.0) as u8;
            }
        }
        f
    }

    #[test]
    fn follows_a_slight_turn() {
        // 0.3 degrees about the middle: +-1.7 px at this size's corners (a 16 MP frame: +-12)
        let mut rng = Rng(9);
        let mut frames = vec![frame(640, 480, 0.0, 0.0, 6.0, &mut rng)];
        for i in 1..6 {
            frames.push(turned(640, 480, 0.0052 * i as f32 / 5.0, 4.0 * i as f32, -3.0 * i as f32, 6.0, &mut rng));
        }
        let one = luma_rms(&frames[0], 32);
        let merged = luma_rms(&merge(&frames, 0), 32);
        eprintln!("turned: rms one {one:.2} merged {merged:.2}");
        assert!(merged < one / 1.6, "rms {one} -> {merged}");
    }

    #[test]
    #[ignore]
    fn timing() {
        for (w, h) in [(2336u32, 1752u32), (4672, 3504)] {
            let mut rng = Rng(1);
            let frames: Vec<Frame> = (0..6).map(|i| frame(w, h, i as f32 * 3.0, 0.0, 6.0, &mut rng)).collect();
            let t = std::time::Instant::now();
            let _ = merge(&frames, 0);
            eprintln!("{w}x{h}: {:.2} s", t.elapsed().as_secs_f64());
        }
    }

    #[test]
    fn noise_estimate() {
        let mut rng = Rng(3);
        let f = frame(512, 384, 0.0, 0.0, 6.0, &mut rng);
        let s = noise_sigma(&Plane::of(&f));
        assert!((4.5..9.0).contains(&s), "sigma {s}");
    }
}
