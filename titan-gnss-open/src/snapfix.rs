//! Snapshot ("coarse-time") fixes from the chip's whole-chip code phases
//! (tools/gnss/snapfix.py, which this follows step for step; docs/gnss-open.md
//! "How a fix is made").
//!
//! Each record gives its satellite's transmit time modulo 1 ms; the records
//! of one batch share a receiver clock bias. From a rough position each
//! satellite's whole milliseconds are resolved against the batch's first,
//! and a least-squares solution over the batches of a window finds the
//! position, one time error for all, and each batch's bias (eliminated from
//! the normal equations).

use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::eph::{self, ecef, ecef_latlon, nearest, Eph, Key, Table, C, F1, OMEGA_E};

pub const MS: f64 = C * 1e-3; // one millisecond of range, m
pub const F_REL: f64 = -4.442807633e-10; // relativistic clock term, s/m^0.5

/// a measurement: the satellite and its transmit time modulo 1 ms, in m
pub type Meas = (Key, f64);
/// a batch: its time (GPS s) and measurements
pub type Set = (f64, Vec<Meas>);

pub type Res<T> = Result<T, String>;

/// satellite clock offset (s) at GPS seconds t, relativity included (GPS,
/// BeiDou: polynomial, relativity and group delay; GLONASS: -tau_n and gamma_n)
pub fn sat_clock(e: &Eph, t: f64) -> f64 {
    let tk = t - e.t_toe;
    if e.sys == 'R' {
        return e.mtaun + e.gamma * tk;
    }
    let a = e.sqrta * e.sqrta;
    let n = (eph::MU / (a * a * a)).sqrt() + e.dn;
    let m = e.m0 + n * tk;
    let mut ek = m;
    for _ in 0..10 {
        ek = m + e.e * ek.sin();
    }
    e.af0 + e.af1 * tk + e.af2 * tk * tk + F_REL * e.e * e.sqrta * ek.sin() - e.tgd
}

/// the atmosphere: Klobuchar alpha0-3, beta0-3 (None: no ionosphere); the
/// troposphere is always on
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Atmo {
    pub iono: Option<[f64; 8]>,
}

fn carrier(e: &Eph) -> f64 {
    match e.sys {
        'R' => 1602e6 + e.k as f64 * 562500.0,
        'C' => 1561.098e6,
        _ => F1,
    }
}

/// L1 ionospheric delay (s), IS-GPS-200 20.3.3.5.2.5; angles in radians
pub fn klobuchar(k: &[f64; 8], lat: f64, lon: f64, el: f64, az: f64, t: f64) -> f64 {
    let sc = std::f64::consts::PI;
    let (phu, lmu, e) = (lat / sc, lon / sc, el / sc);
    let psi = 0.0137 / (e + 0.11) - 0.022;
    let phi = (phu + psi * az.cos()).clamp(-0.416, 0.416);
    let lam = lmu + psi * az.sin() / (phi * sc).cos();
    let phm = phi + 0.064 * ((lam - 1.617) * sc).cos();
    let tl = (4.32e4 * lam + t).rem_euclid(86400.0);
    let f = 1.0 + 16.0 * (0.53 - e).powi(3);
    let amp = (0..4).map(|i| k[i] * phm.powi(i as i32)).sum::<f64>().max(0.0);
    let per = (0..4).map(|i| k[4 + i] * phm.powi(i as i32)).sum::<f64>().max(72000.0);
    let x = 2.0 * sc * (tl - 50400.0) / per;
    f * (5e-9 + if x.abs() < 1.57 { amp * (1.0 - x * x / 2.0 + x.powi(4) / 24.0) } else { 0.0 })
}

/// ionospheric + tropospheric delay (m) on the path rx -> satellite (d, r)
fn atmosphere(atmo: &Atmo, e: &Eph, rx: &[f64; 3], d: &[f64; 3], r: f64, t: f64) -> f64 {
    let (lat, lon) = ecef_latlon(rx);
    let h = eph::norm(rx) - eph::norm(&ecef(lat, lon, 0.0));
    let (la, lo) = (lat.to_radians(), lon.to_radians());
    let en = [
        -lo.sin() * d[0] + lo.cos() * d[1],
        -la.sin() * lo.cos() * d[0] - la.sin() * lo.sin() * d[1] + la.cos() * d[2],
        la.cos() * lo.cos() * d[0] + la.cos() * lo.sin() * d[1] + la.sin() * d[2],
    ];
    let el = (en[2] / r).clamp(-1.0, 1.0).asin();
    if el <= 0.05 {
        return 0.0;
    }
    let mut out = 0.0;
    if let Some(k) = &atmo.iono {
        out += klobuchar(k, la, lo, el, en[0].atan2(en[1]), t) * C * (F1 / carrier(e)).powi(2);
    }
    let hk = (h / 1000.0).clamp(-0.5, 9.0);
    let p = 1013.25 * (1.0 - 2.2557e-5 * hk * 1000.0).powf(5.2568); // hPa, standard atmosphere
    let zhd = 0.0022768 * p / (1.0 - 0.00266 * (2.0 * la).cos() - 0.00028 * hk);
    out += (zhd + 0.1) * 1.001 / (0.002001 + el.sin().powi(2)).sqrt();
    out
}

/// Satellite positions and clocks come from a table per ephemeris, one
/// entry every KNOT s, interpolated (cubic, through four entries): good to
/// well under a millimetre, and GLONASS's integration is costly
pub const KNOT: f64 = 4.0;

fn knot(e: &Eph, k: i64) -> Res<[f64; 4]> {
    if let Some(v) = e.knots.borrow().get(&k) {
        return Ok(*v);
    }
    let t = k as f64 * KNOT;
    let p = eph::position_any(e, t)?;
    let v = [p[0], p[1], p[2], sat_clock(e, t)];
    let mut tab = e.knots.borrow_mut();
    if tab.len() > 2000 {
        tab.clear();
    }
    tab.insert(k, v);
    Ok(v)
}

/// (x, y, z, clock s) of e's satellite at GPS seconds t (ECEF of that moment)
pub fn sat_state(e: &Eph, t: f64) -> Res<[f64; 4]> {
    let k = (t / KNOT).floor();
    let x = t / KNOT - k;
    let k = k as i64;
    let (p0, p1, p2, p3) = (knot(e, k - 1)?, knot(e, k)?, knot(e, k + 1)?, knot(e, k + 2)?);
    let w0 = -x * (x - 1.0) * (x - 2.0) / 6.0;
    let w1 = (x + 1.0) * (x - 1.0) * (x - 2.0) / 2.0;
    let w2 = -(x + 1.0) * x * (x - 2.0) / 2.0;
    let w3 = (x + 1.0) * x * (x - 1.0) / 6.0;
    let mut o = [0.0; 4];
    for i in 0..4 {
        o[i] = w0 * p0[i] + w1 * p1[i] + w2 * p2[i] + w3 * p3[i];
    }
    Ok(o)
}

/// (range m as the atmosphere makes it look, unit vector rx->sat, range rate
/// m/s, sat clock s) for a signal received at GPS seconds t_rx at rx
pub fn predict(atmo: &Atmo, e: &Eph, t_rx: f64, rx: &[f64; 3]) -> Res<(f64, [f64; 3], f64, f64)> {
    let mut tau = 0.075;
    let mut d = [0.0; 3];
    let mut r = 0.0;
    for _ in 0..3 {
        let s = sat_state(e, t_rx - tau)?;
        let th = OMEGA_E * tau;
        let s = [s[0] * th.cos() + s[1] * th.sin(), -s[0] * th.sin() + s[1] * th.cos(), s[2]];
        d = [s[0] - rx[0], s[1] - rx[1], s[2] - rx[2]];
        r = eph::norm(&d);
        tau = r / C;
    }
    let s2 = sat_state(e, t_rx + 0.5 - tau)?;
    let s1 = sat_state(e, t_rx - 0.5 - tau)?;
    let v = [s2[0] - s1[0], s2[1] - s1[1], s2[2] - s1[2]];
    let u = [d[0] / r, d[1] / r, d[2] / r];
    let rr = r + atmosphere(atmo, e, rx, &d, r, t_rx);
    Ok((rr, u, v[0] * u[0] + v[1] * u[1] + v[2] * u[2], sat_state(e, t_rx - tau)?[3]))
}

fn wrap(x: f64) -> f64 {
    (x + MS / 2.0).rem_euclid(MS) - MS / 2.0
}

fn lookup<'a>(eph: &'a Table, key: &Key, t: f64) -> Res<&'a Eph> {
    let l = eph.get(key).filter(|l| !l.is_empty()).ok_or_else(|| format!("no ephemeris for {}{}", key.0, key.1))?;
    Ok(nearest(l, t))
}

/// a batch's predicted ranges less the satellite clocks, unit vectors and
/// range rates; and its measured ranges, whole milliseconds resolved
/// against the first measurement
fn batch_terms(atmo: &Atmo, eph: &Table, t: f64, meas: &[Meas], rx: &[f64; 3]) -> Res<Vec<(f64, [f64; 3], f64, f64)>> {
    let mut pred = Vec::with_capacity(meas.len());
    for (key, _) in meas {
        let e = lookup(eph, key, t)?;
        let (r, u, rate, clk) = predict(atmo, e, t, rx)?;
        pred.push((r - clk * C, u, rate));
    }
    let y: Vec<f64> = meas.iter().map(|(_, m)| (-m).rem_euclid(MS)).collect();
    let base = wrap(y[0] - pred[0].0);
    Ok(pred
        .iter()
        .zip(&y)
        .map(|(&(p, u, rate), &yi)| (p, u, rate, p + wrap(yi - p - base) + base))
        .collect())
}

/// a measurement's weight in the joint solves (1/variance, GPS 1): a
/// GLONASS chip is twice as long, so its code phase is twice as coarse
pub fn weight(key: &Key) -> f64 {
    if key.0 == 'R' {
        0.25
    } else {
        1.0
    }
}

fn rms_of(z: &[f64]) -> f64 {
    (z.iter().map(|x| x * x).sum::<f64>() / z.len() as f64).sqrt()
}

/// One position and one time error for all batches, a clock bias per
/// batch; height = (metres above the ellipsoid, sigma) and clock = (time
/// error, sigma) as measurements. Batches whose residual rms passes `drop`
/// are left out and the rest solved again. Returns (rx, batches used, rms,
/// time error s).
pub fn solve_joint_t(
    atmo: &Atmo, sets: &[Set], eph: &Table, rx0: &[f64; 3], height: Option<(f64, f64)>, clock: Option<(f64, f64)>,
) -> Res<([f64; 3], usize, f64, f64)> {
    let (iters, drop) = (10, 150.0);
    let mut rx = *rx0;
    let mut dt = 0.0;
    let mut b = vec![0.0; sets.len()];
    let mut use_: Vec<usize> = (0..sets.len()).collect();
    let mut per: HashMap<usize, Vec<f64>> = HashMap::new();
    for _ in 0..3 {
        for _ in 0..iters {
            let mut a = [[0.0f64; 4]; 4];
            let mut v = [0.0f64; 4];
            let mut local = Vec::new();
            for &bi in &use_ {
                let (t0, meas) = &sets[bi];
                let terms = batch_terms(atmo, eph, t0 + dt, meas, &rx)?;
                let mut rows = Vec::with_capacity(meas.len());
                let mut zs = Vec::with_capacity(meas.len());
                for &(p, u, rate, full) in &terms {
                    zs.push(full - (p + b[bi]));
                    rows.push([-u[0], -u[1], -u[2], rate]);
                }
                // the batch's bias eliminated: each row's and residual's weighted mean
                let q: Vec<f64> = meas.iter().map(|(k, _)| weight(k)).collect();
                let n: f64 = q.iter().sum();
                let mut mg = [0.0; 4];
                for i in 0..4 {
                    mg[i] = q.iter().zip(&rows).map(|(w, g)| w * g[i]).sum::<f64>() / n;
                }
                let mz = q.iter().zip(&zs).map(|(w, z)| w * z).sum::<f64>() / n;
                for ((w, g), z) in q.iter().zip(&rows).zip(&zs) {
                    let mut gc = [0.0; 4];
                    for i in 0..4 {
                        gc[i] = g[i] - mg[i];
                    }
                    for i in 0..4 {
                        v[i] += w * gc[i] * (z - mz);
                        for j in 0..4 {
                            a[i][j] += w * gc[i] * gc[j];
                        }
                    }
                }
                per.insert(bi, zs);
                local.push((bi, mg, mz));
            }
            if let Some((h0, hs)) = height {
                let nr = eph::norm(&rx);
                let up = [rx[0] / nr, rx[1] / nr, rx[2] / nr];
                let h_now = eph::height(&rx);
                let w = 85.0 / hs;
                let g = [up[0] * w, up[1] * w, up[2] * w, 0.0];
                let z = (h0 - h_now) * w;
                for i in 0..4 {
                    v[i] += g[i] * z;
                    for j in 0..4 {
                        a[i][j] += g[i] * g[j];
                    }
                }
            }
            if let Some((c0, cs)) = clock {
                let w = 85.0 / cs;
                v[3] += w * (c0 - dt) * w;
                a[3][3] += w * w;
            }
            let dg = gauss(&a.iter().map(|r| r.to_vec()).collect::<Vec<_>>(), &v);
            for i in 0..3 {
                rx[i] += dg[i];
            }
            dt += dg[3];
            for (bi, mg, mz) in local {
                b[bi] += mz - (0..4).map(|i| mg[i] * dg[i]).sum::<f64>();
            }
            if (dg[0] * dg[0] + dg[1] * dg[1] + dg[2] * dg[2]).sqrt() < 0.05 {
                break;
            }
        }
        let keep: Vec<usize> = use_.iter().copied().filter(|bi| rms_of(&per[bi]) < drop).collect();
        if keep.len() == use_.len() || keep.len() < 3 {
            break;
        }
        use_ = keep;
    }
    let all: Vec<f64> = use_.iter().flat_map(|bi| per[bi].iter().copied()).collect();
    if all.is_empty() {
        return Err("no measurements".into());
    }
    Ok((rx, use_.len(), rms_of(&all), dt))
}

/// unit east, north, up vectors (ECEF) at rx
pub fn enu_basis(rx: &[f64; 3]) -> [[f64; 3]; 3] {
    let (lat, lon) = ecef_latlon(rx);
    let (la, lo) = (lat.to_radians(), lon.to_radians());
    [
        [-lo.sin(), lo.cos(), 0.0],
        [-la.sin() * lo.cos(), -la.sin() * lo.sin(), la.cos()],
        [la.cos() * lo.cos(), la.cos() * lo.sin(), la.sin()],
    ]
}

fn dot(a: &[f64; 3], b: &[f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// As solve_joint_t for a phone moving at a steady velocity over the window:
/// rx(t) = rx + v (t - tm). v_sigma (50, 2) m/s horizontal and vertical
/// holds the velocity near 0 as a prior. Returns (rx at tm, v, batches used,
/// rms, time error, sigma of the horizontal speed).
pub fn solve_joint_tv(
    atmo: &Atmo, sets: &[Set], eph: &Table, rx0: &[f64; 3], tm: f64, height: Option<(f64, f64)>,
) -> Res<([f64; 3], [f64; 3], usize, f64, f64, f64)> {
    const N: usize = 7;
    let (iters, drop, v_sigma) = (10, 150.0, (50.0, 2.0));
    let mut rx = *rx0;
    let mut vel = [0.0; 3];
    let mut dt = 0.0;
    let mut b = vec![0.0; sets.len()];
    let mut use_: Vec<usize> = (0..sets.len()).collect();
    let mut per: HashMap<usize, Vec<f64>> = HashMap::new();
    let mut a = vec![vec![0.0f64; N]; N];
    for _ in 0..3 {
        for _ in 0..iters {
            a = vec![vec![0.0f64; N]; N];
            let mut v = vec![0.0f64; N];
            let mut local = Vec::new();
            for &bi in &use_ {
                let (t0, meas) = &sets[bi];
                let tau = t0 - tm;
                let here = [rx[0] + vel[0] * tau, rx[1] + vel[1] * tau, rx[2] + vel[2] * tau];
                let terms = batch_terms(atmo, eph, t0 + dt, meas, &here)?;
                let mut rows = Vec::with_capacity(meas.len());
                let mut zs = Vec::with_capacity(meas.len());
                for &(p, u, rate, full) in &terms {
                    zs.push(full - (p + b[bi]));
                    rows.push([-u[0], -u[1], -u[2], -u[0] * tau, -u[1] * tau, -u[2] * tau, rate]);
                }
                let q: Vec<f64> = meas.iter().map(|(k, _)| weight(k)).collect();
                let n: f64 = q.iter().sum();
                let mut mg = [0.0; N];
                for i in 0..N {
                    mg[i] = q.iter().zip(&rows).map(|(w, g)| w * g[i]).sum::<f64>() / n;
                }
                let mz = q.iter().zip(&zs).map(|(w, z)| w * z).sum::<f64>() / n;
                for ((w, g), z) in q.iter().zip(&rows).zip(&zs) {
                    let mut gc = [0.0; N];
                    for i in 0..N {
                        gc[i] = g[i] - mg[i];
                    }
                    for i in 0..N {
                        v[i] += w * gc[i] * (z - mz);
                        for j in 0..N {
                            a[i][j] += w * gc[i] * gc[j];
                        }
                    }
                }
                per.insert(bi, zs);
                local.push((bi, mg, mz));
            }
            let [east, north, up] = enu_basis(&rx);
            let prior = |g: [f64; N], z: f64, a: &mut Vec<Vec<f64>>, v: &mut Vec<f64>| {
                for i in 0..N {
                    v[i] += g[i] * z;
                    for j in 0..N {
                        a[i][j] += g[i] * g[j];
                    }
                }
            };
            if let Some((h0, hs)) = height {
                let h_now = eph::height(&rx);
                let w = 85.0 / hs;
                prior([up[0] * w, up[1] * w, up[2] * w, 0.0, 0.0, 0.0, 0.0], (h0 - h_now) * w, &mut a, &mut v);
            }
            for (axis, sg) in [(east, v_sigma.0), (north, v_sigma.0), (up, v_sigma.1)] {
                let w = 85.0 / sg;
                prior([0.0, 0.0, 0.0, axis[0] * w, axis[1] * w, axis[2] * w, 0.0], -dot(&axis, &vel) * w, &mut a, &mut v);
            }
            let dg = gauss(&a, &v);
            for i in 0..3 {
                rx[i] += dg[i];
                vel[i] += dg[3 + i];
            }
            dt += dg[6];
            for (bi, mg, mz) in local {
                b[bi] += mz - (0..N).map(|i| mg[i] * dg[i]).sum::<f64>();
            }
            let n3 = |s: &[f64]| (s[0] * s[0] + s[1] * s[1] + s[2] * s[2]).sqrt();
            if n3(&dg[..3]) < 0.05 && n3(&dg[3..6]) < 0.01 {
                break;
            }
        }
        let keep: Vec<usize> = use_.iter().copied().filter(|bi| rms_of(&per[bi]) < drop).collect();
        if keep.len() == use_.len() || keep.len() < 3 {
            break;
        }
        use_ = keep;
    }
    let all: Vec<f64> = use_.iter().flat_map(|bi| per[bi].iter().copied()).collect();
    if all.is_empty() {
        return Err("no measurements".into());
    }
    let rms_all = rms_of(&all);
    // the horizontal speed's sigma: the velocity block of A's inverse, scaled by the fit
    let cols: Vec<Vec<f64>> = (0..N)
        .map(|j| gauss(&a, &(0..N).map(|i| if i == j { 1.0 } else { 0.0 }).collect::<Vec<_>>()))
        .collect();
    let [east, north, _] = enu_basis(&rx);
    let mut var = 0.0;
    for axis in [east, north] {
        for i in 0..3 {
            for k in 0..3 {
                var += axis[i] * axis[k] * cols[3 + k][3 + i];
            }
        }
    }
    let sig_v = (var.max(0.0) / 2.0).sqrt() * rms_all.max(30.0);
    let sig_v = if sig_v.is_finite() { sig_v } else { f64::INFINITY };
    Ok((rx, vel, use_.len(), rms_all, dt, sig_v))
}

/// {satellite: (mean residual m, count)} at a solution: each batch's
/// residuals less their mean (its clock bias). A satellite whose mean stays
/// well off zero is biased (a reflected signal), not noisy.
pub fn sat_bias(atmo: &Atmo, sets: &[Set], eph: &Table, rx: &[f64; 3], dt: f64) -> Res<Vec<(Key, f64, usize)>> {
    let mut acc: Vec<(Key, Vec<f64>)> = Vec::new();
    for (t0, meas) in sets {
        let terms = batch_terms(atmo, eph, t0 + dt, meas, rx)?;
        let z: Vec<f64> = terms.iter().map(|&(p, _, _, full)| full - p).collect();
        let mz = z.iter().sum::<f64>() / z.len() as f64;
        for ((key, _), zi) in meas.iter().zip(&z) {
            match acc.iter_mut().find(|(k, _)| k == key) {
                Some((_, l)) => l.push(zi - mz),
                None => acc.push((*key, vec![zi - mz])),
            }
        }
    }
    Ok(acc.into_iter().map(|(k, v)| (k, v.iter().sum::<f64>() / v.len() as f64, v.len())).collect())
}

/// solve_joint_t, then leave out the satellite with the largest steady bias
/// while one passes 120 m, as long as three batches keep four satellites.
/// Returns (rx, batches, rms, dt, dropped satellites).
pub fn solve_robust(
    atmo: &Atmo, sets: &[Set], eph: &Table, rx0: &[f64; 3], height: Option<(f64, f64)>,
) -> Res<([f64; 3], usize, f64, f64, Vec<Key>)> {
    let (limit, min_sats) = (120.0, 4);
    let mut dropped = Vec::new();
    let mut sets: Vec<Set> = sets.to_vec();
    let (mut rx, mut used, mut rms, mut dt) = solve_joint_t(atmo, &sets, eph, rx0, height, None)?;
    loop {
        let bias = sat_bias(atmo, &sets, eph, &rx, dt)?;
        // the largest |bias| (ties: the larger key, as Python's max over tuples)
        let mut worst: Option<(f64, Key)> = None;
        for (k, b, n) in &bias {
            if *n >= 5 {
                let c = (b.abs(), *k);
                if worst.map_or(true, |w| c.0 > w.0 || (c.0 == w.0 && c.1 > w.1)) {
                    worst = Some(c);
                }
            }
        }
        let Some((wb, wk)) = worst else { break };
        if wb < limit {
            break;
        }
        let trial: Vec<Set> = sets
            .iter()
            .map(|(t, m)| (*t, m.iter().filter(|x| x.0 != wk).cloned().collect::<Vec<_>>()))
            .filter(|s| s.1.len() >= min_sats)
            .collect();
        if trial.len() < 3 {
            break;
        }
        sets = trial;
        dropped.push(wk);
        (rx, used, rms, dt) = solve_joint_t(atmo, &sets, eph, &rx, height, None)?;
    }
    Ok((rx, used, rms, dt, dropped))
}

/// A 29 record's measurement time within the millisecond, as metres to add
/// to its code phase: byte 25 counts 1/128 ms
pub fn tag_shift(pl: &[u8]) -> f64 {
    (pl[25] & 0x7f) as f64 / 128.0 * MS
}

pub const QUICK_WINDOW: f64 = 20.0; // s of batches in a quick fix
pub const MOVING_SIGMAS: f64 = 4.0; // a velocity is taken when its horizontal speed is this many sigmas
pub const MOVING_MIN: f64 = 2.0; // ... and this many m/s
pub const QUICK_CLOCK: f64 = 0.05; // s: how well the time error is held in one
pub const MAX_DT: f64 = 10.0; // s: a full fix's time error past this, on a synced clock, is false

/// the satellites a fix rule counts: those in two batches or more, less one
/// for each constellation past the first (each has its own clock bias)
pub fn counted(sets: &[Set]) -> usize {
    let mut seen: BTreeMap<Key, usize> = BTreeMap::new();
    for (_, l) in sets {
        for (k, _) in l {
            *seen.entry(*k).or_default() += 1;
        }
    }
    let held: Vec<Key> = seen.into_iter().filter(|(_, n)| *n >= 2).map(|(k, _)| k).collect();
    let systems: BTreeSet<char> = held.iter().map(|k| k.0).collect();
    (held.len() as i64 - (systems.len() as i64 - 1).max(0)) as usize
}

/// the measurement times with three equations or more past the clock biases
pub fn epochs(sets: &[Set]) -> usize {
    let gap = 0.3;
    let mut s: Vec<&Set> = sets.iter().collect();
    s.sort_by(|a, b| a.0.total_cmp(&b.0));
    let (mut out, mut cur, mut last) = (0usize, 0i64, None::<f64>);
    for (t, l) in s {
        if last.map_or(true, |x| t - x > gap) {
            out += (cur >= 3) as usize;
            cur = 0;
        }
        cur += l.len() as i64 - 1;
        last = Some(*t);
    }
    out + (cur >= 3) as usize
}

fn dist(a: &[f64; 3], b: &[f64; 3]) -> f64 {
    eph::norm(&[a[0] - b[0], a[1] - b[1], a[2] - b[2]])
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Full,
    Quick,
}

#[derive(Clone, Debug)]
pub struct Fix {
    pub rx: [f64; 3],
    pub used: usize,
    pub rms: f64,
    pub sats: BTreeSet<Key>,
    pub kind: Kind,
    pub dt: f64,
    pub vel: Option<[f64; 3]>,
}

/// The fix rule's options (the daemon passes the same every time)
pub struct Rule {
    pub window: f64,
    pub height: Option<(f64, f64)>,
    pub quick: bool,
    pub clock: f64,
    pub motion: bool,
    pub min_batch: usize,
    pub max_dt: Option<f64>,
}

/// The daemon's fix rule (snapfix.fix_from) over batches [(ms, measurements)]
/// at log time ms. Full: the batches of the last window s with min_batch
/// satellites, five satellites counted, three epochs, residuals within 120 m
/// after solve_robust, within 200 km of the seed; with motion a steady
/// velocity too when the horizontal speed is clearly not zero. Quick (only
/// if asked, with no full fix): four satellites counted in the last
/// QUICK_WINDOW s, the height and the time error held.
pub fn fix_from(
    atmo: &Atmo, batches: &[(i64, &Vec<Meas>)], ms: i64, t_start: f64, eph: &Table, seed: &[f64; 3], rule: &Rule,
) -> Res<Option<Fix>> {
    let recent: Vec<Set> = batches
        .iter()
        .filter(|(b_ms, l)| ((ms - b_ms) as f64) < rule.window * 1000.0 && l.len() >= rule.min_batch)
        .map(|(b_ms, l)| (t_start + *b_ms as f64 / 1000.0, (*l).clone()))
        .collect();
    let all_sats = |s: &[Set]| -> BTreeSet<Key> { s.iter().flat_map(|(_, l)| l.iter().map(|m| m.0)).collect() };
    if counted(&recent) >= 5 && epochs(&recent) >= 3 {
        let (rx, used, rms, dt, dropped) = solve_robust(atmo, &recent, eph, seed, rule.height)?;
        let sats: BTreeSet<Key> = all_sats(&recent).into_iter().filter(|k| !dropped.contains(k)).collect();
        if rule.max_dt.is_some_and(|m| dt.abs() > m) {
            return Ok(None);
        }
        if rule.motion && used >= 3 && rms <= 120.0 {
            let tm = recent.iter().map(|s| s.0).fold(f64::NEG_INFINITY, f64::max);
            let kept: Vec<Set> = recent
                .iter()
                .map(|(t, l)| (*t, l.iter().filter(|x| !dropped.contains(&x.0)).cloned().collect::<Vec<_>>()))
                .filter(|(_, l)| l.len() >= rule.min_batch)
                .collect();
            if kept.len() >= 3 {
                let (mx, vel, mused, mrms, mdt, sig) = solve_joint_tv(atmo, &kept, eph, &rx, tm, rule.height)?;
                let [east, north, _] = enu_basis(&mx);
                let speed = dot(&east, &vel).hypot(dot(&north, &vel));
                if speed > (MOVING_SIGMAS * sig).max(MOVING_MIN)
                    && mrms <= 120.0
                    && dist(&mx, seed) <= 200e3
                    && rule.max_dt.map_or(true, |m| mdt.abs() <= m)
                {
                    return Ok(Some(Fix { rx: mx, used: mused, rms: mrms, sats, kind: Kind::Full, dt: mdt, vel: Some(vel) }));
                }
            }
        }
        if used >= 3 && rms <= 120.0 && dist(&rx, seed) <= 200e3 {
            return Ok(Some(Fix { rx, used, rms, sats, kind: Kind::Full, dt, vel: None }));
        }
        return Ok(None);
    }
    if !rule.quick || rule.height.is_none() {
        return Ok(None);
    }
    let now = t_start + ms as f64 / 1000.0;
    let recent: Vec<Set> = recent.into_iter().filter(|(t, _)| now - t < QUICK_WINDOW).collect();
    if counted(&recent) < 4 || epochs(&recent) < 3 {
        return Ok(None);
    }
    let (rx, used, rms, dt) = solve_joint_t(atmo, &recent, eph, seed, rule.height, Some((rule.clock, QUICK_CLOCK)))?;
    if used < 3 || rms > 120.0 || dist(&rx, seed) > 200e3 {
        return Ok(None);
    }
    Ok(Some(Fix { rx, used, rms, sats: all_sats(&recent), kind: Kind::Quick, dt, vel: None }))
}

/// Gauss-Jordan with partial pivoting (a zero pivot gives 0)
pub fn gauss(a: &[Vec<f64>], v: &[f64]) -> Vec<f64> {
    let n = v.len();
    let mut a: Vec<Vec<f64>> = a.to_vec();
    let mut v = v.to_vec();
    for i in 0..n {
        let mut p = i;
        for r in i + 1..n {
            if a[r][i].abs() > a[p][i].abs() {
                p = r;
            }
        }
        a.swap(i, p);
        v.swap(i, p);
        if a[i][i] == 0.0 {
            continue;
        }
        for r in 0..n {
            if r != i && a[r][i] != 0.0 {
                let f = a[r][i] / a[i][i];
                for c in 0..n {
                    a[r][c] -= f * a[i][c];
                }
                v[r] -= f * v[i];
            }
        }
    }
    (0..n).map(|i| if a[i][i] != 0.0 { v[i] / a[i][i] } else { 0.0 }).collect()
}

/// the ephemeris key of a record's satellite: a GLONASS record names a
/// frequency channel (k + 8) and a BeiDou one its PRN modulo 32, so the
/// satellite highest above the horizon is taken; None if there's none
pub fn identify(sat: (char, i32), gnss: &Table, t: f64, rx: &[f64; 3], lat: f64, lon: f64) -> Option<Key> {
    let cands: Vec<Key> = match sat.0 {
        'G' => vec![('G', sat.1)],
        'C' => vec![('C', sat.1), ('C', sat.1 + 32)],
        _ => gnss.iter().filter(|(k, l)| k.0 == 'R' && !l.is_empty() && l[0].k == sat.1 - 8).map(|(k, _)| *k).collect(),
    };
    let mut best: Option<(f64, Key)> = None;
    for k in cands {
        let Some(l) = gnss.get(&k).filter(|l| !l.is_empty()) else { continue };
        let Ok((_, el)) = eph::look_any(nearest(l, t), t, rx, lat, lon) else { continue };
        if el > 0.0 && best.map_or(true, |b| el > b.0) {
            best = Some((el, k));
        }
    }
    best.map(|b| b.1)
}

/// east, north, up of an ECEF difference at (lat, lon)
pub fn enu(d: &[f64; 3], lat: f64, lon: f64) -> [f64; 3] {
    let (la, lo) = (lat.to_radians(), lon.to_radians());
    [
        -lo.sin() * d[0] + lo.cos() * d[1],
        -la.sin() * lo.cos() * d[0] - la.sin() * lo.sin() * d[1] + la.cos() * d[2],
        la.cos() * lo.cos() * d[0] + la.cos() * lo.sin() * d[1] + la.sin() * d[2],
    ]
}
