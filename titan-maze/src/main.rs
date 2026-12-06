//! titan-maze: tilt the phone to roll a drop of water through a maze, on titan-ui (the Rust port
//! of the Python titan-maze in the overlay).
//!
//! A test of the motion sensors as much as a game. The tilt comes from the gyroscope and the
//! accelerometer together (a complementary filter: the gyro turns the gravity vector at 100 Hz,
//! the accelerometer pulls it back toward what it measures, time constant ~1 s), so the drop
//! answers a turn at once and still settles level. The Sensors view shows what each sensor
//! reports, its rate, and the tilt from the accelerometer alone next to the fused one.
//!
//! - Reach the glowing ring. Each level is bigger; from level 3 there are holes that send the
//!   drop back to the start.
//! - Level: takes the way you hold the phone now as flat.
//! - Hard knocks on a wall buzz the vibration motor.
//! - Keys: arrows or WASD tilt too (no sensors needed), R restart, N next level, L level,
//!   H sensors, Esc quit.
//!
//! Best times per level: ~/.local/share/titan-maze/best.json.

use gtk::prelude::*;
use gtk::{cairo, gdk, glib, pango};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashMap, HashSet},
    f64::consts::PI,
    rc::Rc,
    time::Instant,
};
use titan_ui::{
    app, assets,
    frame::AppWindow,
    glass::GlassButton,
    sensors::{self, GyroBias, Sensor, V3},
    vibrator,
};

const N: u8 = 1;
const E: u8 = 2;
const S: u8 = 4;
const W: u8 = 8;
const DIRS: [(u8, i32, i32, u8); 4] = [(N, 0, -1, S), (E, 1, 0, W), (S, 0, 1, N), (W, -1, 0, E)];
const BALL_R: f64 = 0.29; // cells
const WALL_H: f64 = 0.07; // half the wall's thickness, cells
const HOLE_R: f64 = 0.34;
const A_PX: f64 = 420.0; // px/s² per m/s² of downhill gravity
const DAMP: f64 = 0.7; // rolling loss, 1/s
const BOUNCE: f64 = 0.38;
const VMAX_PX: f64 = 1500.0;
const MIN_CELL: f64 = 34.0;
const ALPHA_FUSED: f64 = 0.02; // accelerometer weight per sample with the gyro
const ALPHA_ACC: f64 = 0.25; // ... without it
const ACCENT: (f64, f64, f64) = (1.0, 0.824, 0.29);

type Cellp = (i32, i32);

fn best_path() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/root".into())).join(".local/share/titan-maze/best.json")
}

/// a unit vector; straight up for a zero one
fn unit(v: V3) -> V3 {
    sensors::norm(&v).unwrap_or([0.0, 0.0, 1.0])
}

/// how far a gravity unit vector is from the screen facing up
fn tilt_deg(g: &V3) -> f64 {
    g[2].clamp(-1.0, 1.0).acos().to_degrees()
}

fn fmt_time(t: f64) -> String {
    format!("{}:{:04.1}", t as i64 / 60, t % 60.0)
}

/// a small random-number source (xorshift), seeded from the clock: mazes only need variety
struct Rng(Cell<u64>);

impl Rng {
    fn new() -> Self {
        let s = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64);
        Rng(Cell::new(s | 1))
    }
    fn below(&self, n: usize) -> usize {
        let mut x = self.0.get();
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0.set(x);
        ((x >> 11) % n as u64) as usize
    }
    fn shuffle<T>(&self, v: &mut [T]) {
        for i in (1..v.len()).rev() {
            v.swap(i, self.below(i + 1));
        }
    }
}

// ---- the maze ----

struct Maze {
    cols: i32,
    rows: i32,
    walls: Vec<Vec<u8>>,
    goal: Cellp,
    path: HashSet<Cellp>,
    holes: Vec<Cellp>,
}

impl Maze {
    fn new(cols: i32, rows: i32, holes: i32, rng: &Rng) -> Self {
        let mut m = Maze {
            cols,
            rows,
            walls: vec![vec![N | E | S | W; rows as usize]; cols as usize],
            goal: (0, 0),
            path: HashSet::new(),
            holes: Vec::new(),
        };
        m.carve(rng);
        let (order, dist, prev) = m.bfs((0, 0));
        // the farthest cell (the first of them in the search's order)
        let far = order.iter().map(|c| dist[c]).max().unwrap_or(0);
        m.goal = *order.iter().find(|c| dist[c] == far).unwrap();
        let mut c = Some(m.goal);
        while let Some(x) = c {
            m.path.insert(x);
            c = prev[&x];
        }
        m.holes = m.pick_holes(holes, &order, &dist, rng);
        m
    }

    fn w(&self, x: i32, y: i32) -> u8 {
        self.walls[x as usize][y as usize]
    }

    fn carve(&mut self, rng: &Rng) {
        let mut seen = HashSet::from([(0, 0)]);
        let mut stack = vec![(0, 0)];
        while let Some(&(x, y)) = stack.last() {
            let nxt: Vec<(u8, i32, i32, u8)> = DIRS
                .iter()
                .filter(|(_, dx, dy, _)| {
                    let (nx, ny) = (x + dx, y + dy);
                    (0..self.cols).contains(&nx) && (0..self.rows).contains(&ny) && !seen.contains(&(nx, ny))
                })
                .map(|&(b, dx, dy, ob)| (b, x + dx, y + dy, ob))
                .collect();
            if nxt.is_empty() {
                stack.pop();
                continue;
            }
            let (b, nx, ny, ob) = nxt[rng.below(nxt.len())];
            self.walls[x as usize][y as usize] &= !b;
            self.walls[nx as usize][ny as usize] &= !ob;
            seen.insert((nx, ny));
            stack.push((nx, ny));
        }
    }

    fn open_dirs(&self, x: i32, y: i32) -> Vec<Cellp> {
        DIRS.iter().filter(|(b, ..)| self.w(x, y) & b == 0).map(|(_, dx, dy, _)| (x + dx, y + dy)).collect()
    }

    /// cells in the order found, their distances, and the way back
    #[allow(clippy::type_complexity)]
    fn bfs(&self, start: Cellp) -> (Vec<Cellp>, HashMap<Cellp, i32>, HashMap<Cellp, Option<Cellp>>) {
        let mut dist = HashMap::from([(start, 0)]);
        let mut prev = HashMap::from([(start, None)]);
        let mut q = vec![start];
        let mut i = 0;
        while i < q.len() {
            let c = q[i];
            i += 1;
            for n in self.open_dirs(c.0, c.1) {
                if !dist.contains_key(&n) {
                    let d = dist[&c] + 1;
                    dist.insert(n, d);
                    prev.insert(n, Some(c));
                    q.push(n);
                }
            }
        }
        (q, dist, prev)
    }

    /// holes off the solution path, away from the start and the goal; dead ends first (where a
    /// careless roll ends)
    fn pick_holes(&self, n: i32, order: &[Cellp], dist: &HashMap<Cellp, i32>, rng: &Rng) -> Vec<Cellp> {
        if n <= 0 {
            return Vec::new();
        }
        let near_goal = |c: &Cellp| (c.0 - self.goal.0).abs() + (c.1 - self.goal.1).abs() > 1;
        let cand: Vec<Cellp> = order.iter().filter(|c| !self.path.contains(c) && dist[c] > 2 && near_goal(c)).copied().collect();
        let mut dead: Vec<Cellp> = cand.iter().filter(|c| self.open_dirs(c.0, c.1).len() == 1).copied().collect();
        let mut rest: Vec<Cellp> = cand.iter().filter(|c| !dead.contains(c)).copied().collect();
        rng.shuffle(&mut dead);
        rng.shuffle(&mut rest);
        // also some next to the path: near misses
        let near: Vec<Cellp> = rest.iter().filter(|c| self.open_dirs(c.0, c.1).iter().any(|x| self.path.contains(x))).copied().collect();
        let mut picks: Vec<Cellp> = Vec::new();
        for c in dead.iter().chain(near.iter()).chain(rest.iter()) {
            if picks.len() >= n as usize {
                break;
            }
            if picks.iter().all(|p| (c.0 - p.0).abs() + (c.1 - p.1).abs() > 1) {
                picks.push(*c);
            }
        }
        picks
    }

    /// the wall segments (cell units) of the cells around (cx, cy)
    fn segments_near(&self, cx: f64, cy: f64) -> Vec<(f64, f64, f64, f64)> {
        let mut out = Vec::new();
        let (x0, y0) = (cx as i32, cy as i32);
        for x in (x0 - 1).max(0)..(x0 + 2).min(self.cols) {
            for y in (y0 - 1).max(0)..(y0 + 2).min(self.rows) {
                let w = self.w(x, y);
                let (fx, fy) = (x as f64, y as f64);
                if w & N != 0 {
                    out.push((fx, fy, fx + 1.0, fy));
                }
                if w & S != 0 {
                    out.push((fx, fy + 1.0, fx + 1.0, fy + 1.0));
                }
                if w & W != 0 {
                    out.push((fx, fy, fx, fy + 1.0));
                }
                if w & E != 0 {
                    out.push((fx + 1.0, fy, fx + 1.0, fy + 1.0));
                }
            }
        }
        out
    }

    /// walls merged into long runs, for drawing
    fn all_segments(&self) -> Vec<(i32, i32, i32, i32)> {
        let mut segs = Vec::new();
        for y in 0..=self.rows {
            // horizontal: the N edge of row y
            let mut run = None;
            for x in 0..=self.cols {
                let on = x < self.cols && ((y < self.rows && self.w(x, y) & N != 0) || (y == self.rows && self.w(x, y - 1) & S != 0));
                match (on, run) {
                    (true, None) => run = Some(x),
                    (false, Some(r)) => {
                        segs.push((r, y, x, y));
                        run = None;
                    }
                    _ => {}
                }
            }
        }
        for x in 0..=self.cols {
            // vertical: the W edge of column x
            let mut run = None;
            for y in 0..=self.rows {
                let on = y < self.rows && ((x < self.cols && self.w(x, y) & W != 0) || (x == self.cols && self.w(x - 1, y) & E != 0));
                match (on, run) {
                    (true, None) => run = Some(y),
                    (false, Some(r)) => {
                        segs.push((x, r, x, y));
                        run = None;
                    }
                    _ => {}
                }
            }
        }
        segs
    }
}

// ---- tilt: gyro + accelerometer ----

struct Tilt {
    acc: Sensor,
    gyro: Sensor,
    /// fused gravity, unit, device axes
    g: Option<V3>,
    /// accelerometer only (smoothed a little)
    g_acc: Option<V3>,
    a_mag: f64,
    /// last gyro rate, rad/s (bias removed)
    w: V3,
    bias: GyroBias,
    gyro_t: Option<f64>,
    /// "flat"
    rf: V3,
    counts: (usize, usize),
    rates: (f64, f64),
    rate_t: Instant,
    on: bool,
}

impl Tilt {
    fn new() -> Self {
        Tilt {
            acc: Sensor::new("acc", 50),
            gyro: Sensor::new("gyro", 100),
            g: None,
            g_acc: None,
            a_mag: 0.0,
            w: [0.0; 3],
            bias: GyroBias::new(),
            gyro_t: None,
            rf: [0.0, 0.0, 1.0],
            counts: (0, 0),
            rates: (0.0, 0.0),
            rate_t: Instant::now(),
            on: false,
        }
    }

    fn start(&mut self) {
        if self.on {
            return;
        }
        self.acc.start();
        self.gyro.start();
        self.gyro_t = None;
        self.on = true;
    }

    fn stop(&mut self) {
        if !self.on {
            return;
        }
        self.acc.stop();
        self.gyro.stop();
        self.bias.save();
        self.on = false;
    }

    fn have(&self) -> bool {
        self.acc.running()
    }

    fn update(&mut self) {
        if !self.on {
            return;
        }
        let gyro = self.gyro.read();
        let acc = self.acc.read();
        self.counts.1 += gyro.len();
        self.counts.0 += acc.len();
        let settled = self.gyro.started.is_none_or(|s| s.elapsed().as_secs_f64() > sensors::GYRO_SETTLE);
        for (ts, w, _) in gyro {
            if !settled {
                continue;
            }
            self.bias.feed(ts, w);
            let w = self.bias.correct(w);
            self.w = w;
            if let (Some(gt), Some(g)) = (self.gyro_t, self.g) {
                let dt = (ts - gt).clamp(0.0, 0.05);
                // a fixed world vector seen from a turning device: dg = -w x g dt
                let c = sensors::cross(&w, &g);
                self.g = Some(unit([g[0] - c[0] * dt, g[1] - c[1] * dt, g[2] - c[2] * dt]));
            }
            self.gyro_t = Some(ts);
        }
        let fused = self.gyro.running()
            && settled
            && self.bias.learned
            && self.gyro.last.is_some_and(|l| l.elapsed().as_secs_f64() < 0.5);
        for (_, a, _) in acc {
            self.a_mag = sensors::len(&a);
            let u = unit(a);
            self.g_acc = Some(match self.g_acc {
                None => u,
                Some(o) => unit(sensors::smooth(&Some(o), &u, 0.3)),
            });
            self.g = Some(match self.g {
                None => u,
                Some(o) => unit(sensors::smooth(&Some(o), &u, if fused { ALPHA_FUSED } else { ALPHA_ACC })),
            });
        }
        let dt = self.rate_t.elapsed().as_secs_f64();
        if dt >= 1.0 {
            self.rates = (self.counts.0 as f64 / dt, self.counts.1 as f64 / dt);
            self.counts = (0, 0);
            self.rate_t = Instant::now();
        }
    }

    fn level_here(&mut self) {
        if let Some(g) = self.g {
            self.rf = g;
        }
    }

    /// gravity along the screen, m/s², screen axes (x right, y down)
    fn downhill(&self) -> (f64, f64) {
        match self.g {
            None => (0.0, 0.0),
            Some(g) => (-(g[0] - self.rf[0]) * 9.81, (g[1] - self.rf[1]) * 9.81),
        }
    }
}

// ---- the game ----

#[derive(PartialEq)]
enum Play {
    Play,
    Won,
}

struct Game {
    level: i32,
    maze: Option<Maze>,
    /// counts mazes: the drawn layer is the current one's
    serial: u64,
    best: BTreeMap<i32, f64>,
    state: Play,
    elapsed: f64,
    state_t: f64,
    new_best: bool,
    t: f64,
    x: f64,
    y: f64,
    vx: f64,
    vy: f64,
    squash: f64,
    squash_ang: f64,
    fall: Option<(f64, f64, f64)>,
    rng: Rng,
}

impl Game {
    fn new() -> Self {
        let best = std::fs::read(best_path())
            .ok()
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
            .and_then(|v| v.as_object().cloned())
            .map(|o| o.iter().filter_map(|(k, v)| Some((k.parse().ok()?, v.as_f64()?))).collect())
            .unwrap_or_default();
        Game {
            level: 1,
            maze: None,
            serial: 0,
            best,
            state: Play::Play,
            elapsed: 0.0,
            state_t: 0.0,
            new_best: false,
            t: 0.0,
            x: 0.5,
            y: 0.5,
            vx: 0.0,
            vy: 0.0,
            squash: 0.0,
            squash_ang: 0.0,
            fall: None,
            rng: Rng::new(),
        }
    }

    fn save_best(&self) {
        let p = best_path();
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let m: serde_json::Map<String, serde_json::Value> = self.best.iter().map(|(k, v)| (k.to_string(), (*v).into())).collect();
        let tmp = p.with_extension("json.tmp");
        if std::fs::write(&tmp, serde_json::Value::Object(m).to_string()).is_ok() {
            let _ = std::fs::rename(&tmp, &p);
        }
    }

    fn dims(&self, w: f64, h: f64) -> (i32, i32) {
        let maxc = 5.max((w / MIN_CELL) as i32);
        let cols = maxc.min(5 + 2 * self.level);
        let rows = 3.max(((h / MIN_CELL) as i32).min(titan_ui::water::round_half_even(cols as f64 * h / w) as i32));
        (cols, rows)
    }

    fn new_level(&mut self, w: f64, h: f64) {
        let (cols, rows) = self.dims(w, h);
        let holes = if self.level < 3 { 0 } else { (2 + (self.level - 3) * 2).min(cols * rows / 8) };
        self.maze = Some(Maze::new(cols, rows, holes, &self.rng));
        self.serial += 1;
        self.reset_ball();
        self.state = Play::Play;
        self.elapsed = 0.0;
        self.state_t = 0.0;
    }

    fn reset_ball(&mut self) {
        (self.x, self.y) = (0.5, 0.5);
        (self.vx, self.vy) = (0.0, 0.0);
        (self.squash, self.squash_ang) = (0.0, 0.0);
        self.fall = None;
    }

    /// ax, ay: downhill gravity (m/s², screen axes); cell in px; the hardest knock on a wall
    /// (px/s) if it was worth a buzz
    fn step(&mut self, ax: f64, ay: f64, dt: f64, cell: f64) -> Option<f64> {
        let (mut ax, mut ay) = (ax, ay);
        let m = self.maze.as_ref()?;
        let a = A_PX / cell;
        let vmax = VMAX_PX / cell;
        // holes pull at their lip
        for &(hx, hy) in &m.holes {
            let (dx, dy) = (hx as f64 + 0.5 - self.x, hy as f64 + 0.5 - self.y);
            let d = dx.hypot(dy);
            if d < HOLE_R {
                if d < HOLE_R * 0.62 {
                    self.fall = Some((hx as f64 + 0.5, hy as f64 + 0.5, 0.0));
                    return None;
                }
                let pull = 26.0 * (1.0 - d / HOLE_R);
                ax += pull * dx / d.max(1e-6) * cell / A_PX;
                ay += pull * dy / d.max(1e-6) * cell / A_PX;
            }
        }
        self.vx += ax * a * dt;
        self.vy += ay * a * dt;
        let damp = (-DAMP * dt).exp();
        self.vx *= damp;
        self.vy *= damp;
        let mut sp = self.vx.hypot(self.vy);
        if sp > vmax {
            self.vx *= vmax / sp;
            self.vy *= vmax / sp;
            sp = vmax;
        }
        let n = ((sp * dt / 0.12).ceil() as i32).clamp(1, 16);
        let h = dt / n as f64;
        let mut hit: f64 = 0.0;
        for _ in 0..n {
            self.x += self.vx * h;
            self.y += self.vy * h;
            for (x0, y0, x1, y1) in m.segments_near(self.x, self.y) {
                let (sx, sy) = (x1 - x0, y1 - y0);
                let l2 = sx * sx + sy * sy;
                let t = (((self.x - x0) * sx + (self.y - y0) * sy) / l2).clamp(0.0, 1.0);
                let (px, py) = (x0 + t * sx, y0 + t * sy);
                let (dx, dy) = (self.x - px, self.y - py);
                let d = dx.hypot(dy);
                let lim = BALL_R + WALL_H;
                if d < lim && d > 1e-9 {
                    let (nx, ny) = (dx / d, dy / d);
                    self.x = px + nx * lim;
                    self.y = py + ny * lim;
                    let vn = self.vx * nx + self.vy * ny;
                    if vn < 0.0 {
                        self.vx -= (1.0 + BOUNCE) * vn * nx;
                        self.vy -= (1.0 + BOUNCE) * vn * ny;
                        let imp = -vn * cell;
                        if imp > hit {
                            hit = imp;
                            self.squash_ang = ny.atan2(nx);
                        }
                    }
                }
            }
        }
        let knock = if hit > 120.0 {
            self.squash = self.squash.max((hit / 2600.0).min(0.3));
            Some(hit)
        } else {
            None
        };
        self.squash *= (-14.0 * dt).exp();
        let (gx, gy) = m.goal;
        if (gx as f64 + 0.5 - self.x).hypot(gy as f64 + 0.5 - self.y) < 0.3 {
            self.state = Play::Won;
            self.state_t = 0.0;
        }
        knock
    }
}

// ---- drawing ----

#[allow(clippy::too_many_arguments)]
fn text(cr: &cairo::Context, s: &str, x: f64, y: f64, size: i32, align: f64, rgba: (f64, f64, f64, f64), bold: bool, mono: bool) -> (i32, i32) {
    let layout = pangocairo::functions::create_layout(cr);
    let fam = if mono { "Monospace" } else { "Sans" };
    layout.set_font_description(Some(&pango::FontDescription::from_string(&format!("{fam} {}{size}", if bold { "Bold " } else { "" }))));
    layout.set_text(s);
    let (w, h) = layout.pixel_size();
    cr.set_source_rgba(rgba.0, rgba.1, rgba.2, rgba.3);
    cr.move_to(x - w as f64 * align, y);
    pangocairo::functions::show_layout(cr, &layout);
    (w, h)
}

const WHITE: (f64, f64, f64, f64) = (1.0, 1.0, 1.0, 1.0);
const DIM: (f64, f64, f64, f64) = (1.0, 1.0, 1.0, 0.72);

fn rounded(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -PI / 2.0, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, PI / 2.0);
    cr.arc(x + r, y + h - r, r, PI / 2.0, PI);
    cr.arc(x + r, y + r, r, PI, 1.5 * PI);
    cr.close_path();
}

fn panel(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64, a: f64) {
    rounded(cr, x, y, w, h, r);
    cr.set_source_rgba(0.06, 0.09, 0.20, a);
    let _ = cr.fill_preserve();
    cr.set_line_width(1.2);
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.4);
    let _ = cr.stroke();
}

/// the board, holes and walls: drawn once a maze and size
fn build_layer(m: &Maze, w: i32, h: i32, x0: f64, y0: f64, cell: f64) -> Option<cairo::ImageSurface> {
    let surf = cairo::ImageSurface::create(cairo::Format::ARgb32, w, h).ok()?;
    let cr = cairo::Context::new(&surf).ok()?;
    let (bw, bh) = (cell * m.cols as f64, cell * m.rows as f64);
    // the board: a sheet of frosted glass
    let (pad, rr) = (6.0, 18.0);
    for (i, a) in [0.10, 0.07, 0.04].iter().enumerate() {
        let i = i as f64;
        rounded(&cr, x0 - pad - i, y0 - pad + 4.0 + 2.0 * i, bw + 2.0 * pad + 2.0 * i, bh + 2.0 * pad, rr);
        cr.set_source_rgba(0.0, 0.0, 0.0, *a);
        let _ = cr.fill();
    }
    rounded(&cr, x0 - pad, y0 - pad, bw + 2.0 * pad, bh + 2.0 * pad, rr);
    let grad = cairo::LinearGradient::new(0.0, y0, 0.0, y0 + bh);
    grad.add_color_stop_rgba(0.0, 1.0, 1.0, 1.0, 0.13);
    grad.add_color_stop_rgba(1.0, 1.0, 1.0, 1.0, 0.06);
    let _ = cr.set_source(&grad);
    let _ = cr.fill_preserve();
    cr.set_line_width(1.3);
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.45);
    let _ = cr.stroke();
    // the start: a faint dimple
    cr.arc(x0 + 0.5 * cell, y0 + 0.5 * cell, 0.36 * cell, 0.0, 2.0 * PI);
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.08);
    let _ = cr.fill();
    // holes
    for &(hx, hy) in &m.holes {
        let (cx, cy, r) = (x0 + (hx as f64 + 0.5) * cell, y0 + (hy as f64 + 0.5) * cell, HOLE_R * cell);
        let rg = cairo::RadialGradient::new(cx, cy - r * 0.25, 0.0, cx, cy, r);
        rg.add_color_stop_rgba(0.0, 0.0, 0.0, 0.05, 0.92);
        rg.add_color_stop_rgba(0.7, 0.02, 0.03, 0.10, 0.85);
        rg.add_color_stop_rgba(1.0, 0.05, 0.06, 0.16, 0.55);
        cr.arc(cx, cy, r, 0.0, 2.0 * PI);
        let _ = cr.set_source(&rg);
        let _ = cr.fill();
        cr.arc(cx, cy, r, 0.15 * PI, 0.85 * PI);
        cr.set_line_width(1.5);
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.35);
        let _ = cr.stroke();
    }
    // walls: glass rods with a shadow and a lit top
    let segs = m.all_segments();
    let wt = (2.0 * WALL_H * cell).max(3.0);
    cr.set_line_cap(cairo::LineCap::Round);
    let rods = |dx: f64, dy: f64, width: f64, rgba: (f64, f64, f64, f64)| {
        for &(a, b, c, d) in &segs {
            cr.move_to(x0 + a as f64 * cell + dx, y0 + b as f64 * cell + dy);
            cr.line_to(x0 + c as f64 * cell + dx, y0 + d as f64 * cell + dy);
        }
        cr.set_line_width(width);
        cr.set_source_rgba(rgba.0, rgba.1, rgba.2, rgba.3);
        let _ = cr.stroke();
    };
    rods(0.0, wt * 0.6, wt + 1.0, (0.0, 0.0, 0.0, 0.22));
    rods(0.0, 0.0, wt, (0.80, 0.90, 1.0, 0.62));
    rods(0.0, -wt * 0.18, (wt * 0.35).max(1.0), (1.0, 1.0, 1.0, 0.75));
    drop(cr);
    Some(surf)
}

fn draw_goal(cr: &cairo::Context, m: &Maze, x0: f64, y0: f64, cell: f64, t: f64) {
    let (gx, gy) = m.goal;
    let (cx, cy) = (x0 + (gx as f64 + 0.5) * cell, y0 + (gy as f64 + 0.5) * cell);
    let pulse = 0.5 + 0.5 * (t * 3.2).sin();
    let r = 0.36 * cell;
    let glow = cairo::RadialGradient::new(cx, cy, r * 0.3, cx, cy, r * (1.5 + 0.2 * pulse));
    glow.add_color_stop_rgba(0.0, ACCENT.0, ACCENT.1, ACCENT.2, 0.0);
    glow.add_color_stop_rgba(0.55, ACCENT.0, ACCENT.1, ACCENT.2, 0.30 + 0.15 * pulse);
    glow.add_color_stop_rgba(1.0, ACCENT.0, ACCENT.1, ACCENT.2, 0.0);
    cr.arc(cx, cy, r * 1.8, 0.0, 2.0 * PI);
    let _ = cr.set_source(&glow);
    let _ = cr.fill();
    cr.arc(cx, cy, r, 0.0, 2.0 * PI);
    cr.set_line_width((0.07 * cell).max(2.0));
    cr.set_source_rgba(ACCENT.0, ACCENT.1, ACCENT.2, 0.95);
    let _ = cr.stroke();
}

fn draw_ball(cr: &cairo::Context, g: &Game, x0: f64, y0: f64, cell: f64, downhill: (f64, f64)) {
    let (mut bx, mut by) = (x0 + g.x * cell, y0 + g.y * cell);
    let r = BALL_R * cell;
    let mut scale: f64 = 1.0;
    if let Some((fx, fy, t)) = g.fall {
        let k: f64 = (t / 0.45).min(1.0);
        bx += (x0 + fx * cell - bx) * (k * 3.0).min(1.0);
        by += (y0 + fy * cell - by) * (k * 3.0).min(1.0);
        scale = (1.0 - k).powf(1.5);
        if scale < 0.02 {
            return;
        }
    }
    let _ = cr.save();
    cr.translate(bx, by);
    // shadow, toward the low side a little
    let (ax, ay) = downhill;
    let (sx, sy) = (0.10 * r + 0.04 * r * ax, 0.22 * r + 0.04 * r * ay);
    let _ = cr.save();
    cr.translate(sx * scale, sy * scale);
    cr.scale(scale, scale * 0.92);
    let rg = cairo::RadialGradient::new(0.0, 0.0, r * 0.4, 0.0, 0.0, r * 1.25);
    rg.add_color_stop_rgba(0.0, 0.0, 0.0, 0.0, 0.35);
    rg.add_color_stop_rgba(1.0, 0.0, 0.0, 0.0, 0.0);
    cr.arc(0.0, 0.0, r * 1.25, 0.0, 2.0 * PI);
    let _ = cr.set_source(&rg);
    let _ = cr.fill();
    let _ = cr.restore();
    // squash on a knock: flatter along the wall's normal
    cr.rotate(g.squash_ang);
    cr.scale(scale * (1.0 - g.squash), scale * (1.0 + g.squash * 0.6));
    cr.rotate(-g.squash_ang);
    // the drop: clear water over the board, a bright rim, a shine
    let body = cairo::RadialGradient::new(-0.25 * r, -0.3 * r, 0.1 * r, 0.0, 0.0, r);
    body.add_color_stop_rgba(0.0, 0.75, 0.95, 1.0, 0.55);
    body.add_color_stop_rgba(0.75, 0.35, 0.70, 0.95, 0.45);
    body.add_color_stop_rgba(1.0, 0.85, 0.97, 1.0, 0.85);
    cr.arc(0.0, 0.0, r, 0.0, 2.0 * PI);
    let _ = cr.set_source(&body);
    let _ = cr.fill();
    cr.arc(0.0, 0.0, r, 0.0, 2.0 * PI);
    cr.set_line_width((r * 0.08).max(1.2));
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.9);
    let _ = cr.stroke();
    let sh = cairo::RadialGradient::new(-0.35 * r, -0.4 * r, 0.0, -0.35 * r, -0.4 * r, 0.42 * r);
    sh.add_color_stop_rgba(0.0, 1.0, 1.0, 1.0, 0.95);
    sh.add_color_stop_rgba(1.0, 1.0, 1.0, 1.0, 0.0);
    cr.arc(-0.35 * r, -0.4 * r, 0.42 * r, 0.0, 2.0 * PI);
    let _ = cr.set_source(&sh);
    let _ = cr.fill();
    let ca = cairo::RadialGradient::new(0.3 * r, 0.42 * r, 0.0, 0.3 * r, 0.42 * r, 0.35 * r);
    ca.add_color_stop_rgba(0.0, 1.0, 1.0, 1.0, 0.45);
    ca.add_color_stop_rgba(1.0, 1.0, 1.0, 1.0, 0.0);
    cr.arc(0.3 * r, 0.42 * r, 0.35 * r, 0.0, 2.0 * PI);
    let _ = cr.set_source(&ca);
    let _ = cr.fill();
    let _ = cr.restore();
}

fn draw_hud(cr: &cairo::Context, t: &Tilt, w: f64, h: f64) {
    let (pw, ph) = ((w - 24.0).min(560.0), 216.0);
    let (x, y) = ((w - pw) / 2.0, h - ph - 10.0);
    panel(cr, x, y, pw, ph, 16.0, 0.55);
    let tx = x + 16.0;
    if !t.have() {
        text(cr, "No accelerometer (/dev/m_acc_misc): use the arrow keys", tx, y + 16.0, 13, 0.0, DIM, false, false);
        return;
    }
    let mut ly = y + 12.0;
    let g = t.g_acc.unwrap_or([0.0, 0.0, 1.0]);
    text(cr, "Accelerometer", tx, ly, 13, 0.0, WHITE, true, false);
    text(cr, &format!("{:5.1} Hz", t.rates.0), x + pw - 16.0, ly, 12, 1.0, DIM, false, true);
    ly += 22.0;
    text(cr, &format!("|a| {:5.2} m/s²   tilt {:4.1}°", t.a_mag, tilt_deg(&g)), tx, ly, 12, 0.0, DIM, false, true);
    ly += 28.0;
    text(cr, "Gyroscope", tx, ly, 13, 0.0, WHITE, true, false);
    let gr = if t.gyro.running() { format!("{:5.1} Hz", t.rates.1) } else { "not found".into() };
    text(cr, &gr, x + pw - 16.0, ly, 12, 1.0, DIM, false, true);
    ly += 24.0;
    // rates as bars around zero, ±180 °/s full scale
    let bw = (pw - 32.0 - 2.0 * 12.0) / 3.0;
    for (i, (name, v)) in ["x", "y", "z"].iter().zip(t.w.iter()).enumerate() {
        let dps = v.to_degrees();
        let bx = tx + i as f64 * (bw + 12.0);
        cr.rectangle(bx, ly + 18.0, bw, 8.0);
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.12);
        let _ = cr.fill();
        let k = (dps / 180.0).clamp(-1.0, 1.0);
        let mid = bx + bw / 2.0;
        cr.rectangle(mid.min(mid + k * bw / 2.0), ly + 18.0, k.abs() * bw / 2.0, 8.0);
        cr.set_source_rgba(ACCENT.0, ACCENT.1, ACCENT.2, 0.9);
        let _ = cr.fill();
        text(cr, &format!("{name} {dps:+6.1}°/s"), bx, ly, 12, 0.0, DIM, false, true);
    }
    ly += 34.0;
    let b = &t.bias;
    let state = if b.still {
        "still: learning"
    } else if b.learned {
        "learned"
    } else {
        "hold still"
    };
    let d = b.b.map(f64::to_degrees);
    text(cr, &format!("bias {:+5.1} {:+5.1} {:+5.1} °/s  {state}", d[0], d[1], d[2]), tx, ly, 11, 0.0, DIM, false, true);
    ly += 24.0;
    text(cr, "Tilt", tx, ly, 13, 0.0, WHITE, true, false);
    ly += 22.0;
    let fused = t.g.unwrap_or([0.0, 0.0, 1.0]);
    let (ax, ay) = t.downhill();
    text(
        cr,
        &format!("fused {:4.1}°   accel only {:4.1}°   downhill {ax:+5.2} {ay:+5.2}", tilt_deg(&fused), tilt_deg(&g)),
        tx,
        ly,
        12,
        0.0,
        DIM,
        false,
        true,
    );
}

struct MazeApp {
    win: AppWindow,
    hud_btn: GlassButton,
    area: gtk::DrawingArea,
    tilt: RefCell<Tilt>,
    game: RefCell<Game>,
    keys: RefCell<HashSet<gdk::Key>>,
    hud: Cell<bool>,
    layer: RefCell<Option<(cairo::ImageSurface, (i32, i32, u64))>>,
    last_frame: Cell<Option<f64>>,
    last_knock: Cell<Option<Instant>>,
    paused: Cell<bool>,
}

impl MazeApp {
    fn new(app: &gtk::Application) -> Rc<Self> {
        let level_btn = GlassButton::new(Some("Level")).with_height(46).with_text_size(16);
        level_btn.set_tooltip_text(Some("Hold the phone as you like, then tap: that is flat (L)"));
        let hud_btn = GlassButton::new(Some("Sensors")).with_height(46).with_text_size(16).with_toggle(false);
        let new_btn = GlassButton::new(None).with_icon(assets::icon("refresh")).with_height(46);
        new_btn.set_tooltip_text(Some("Restart (R)"));
        // the maze reads the accelerometer itself: no water tilt
        let win = AppWindow::new(app, "Maze", Some("Level 1"), None);
        win.header().add_action(&level_btn);
        win.header().add_action(&hud_btn);
        win.header().add_action(&new_btn);
        win.set_tilt_reader(false);
        let area = gtk::DrawingArea::new();
        area.set_vexpand(true);
        area.set_margin_bottom(10);
        win.body().append(&area);
        let m = Rc::new(MazeApp {
            win,
            hud_btn,
            area,
            tilt: RefCell::new(Tilt::new()),
            game: RefCell::new(Game::new()),
            keys: RefCell::new(HashSet::new()),
            hud: Cell::new(false),
            layer: RefCell::new(None),
            last_frame: Cell::new(None),
            last_knock: Cell::new(None),
            paused: Cell::new(false),
        });
        let w = Rc::downgrade(&m);
        level_btn.connect_clicked(move |_| {
            if let Some(m) = w.upgrade() {
                m.tilt.borrow_mut().level_here();
            }
        });
        let w = Rc::downgrade(&m);
        m.hud_btn.connect_toggled(move |_, on| {
            if let Some(m) = w.upgrade() {
                m.hud.set(on);
                m.area.queue_draw();
            }
        });
        let w = Rc::downgrade(&m);
        new_btn.connect_clicked(move |_| {
            if let Some(m) = w.upgrade() {
                m.restart();
            }
        });
        let w = Rc::downgrade(&m);
        m.win.connect_close_request(move |_| {
            if let Some(m) = w.upgrade() {
                m.tilt.borrow_mut().stop();
            }
            glib::Propagation::Proceed
        });
        let w = Rc::downgrade(&m);
        m.area.set_draw_func(move |_, cr, width, height| {
            if let Some(m) = w.upgrade() {
                m.on_draw(cr, width, height);
            }
        });
        let tap = gtk::GestureClick::new();
        let w = Rc::downgrade(&m);
        tap.connect_pressed(move |_, _, _, _| {
            if let Some(m) = w.upgrade() {
                let won = {
                    let g = m.game.borrow();
                    g.maze.is_some() && g.state == Play::Won
                };
                if won {
                    m.next_level();
                }
            }
        });
        m.area.add_controller(tap);
        let keys = gtk::EventControllerKey::new();
        let w = Rc::downgrade(&m);
        keys.connect_key_pressed(move |_, k, _, _| match w.upgrade() {
            Some(m) => m.on_key(k),
            None => glib::Propagation::Proceed,
        });
        let w = Rc::downgrade(&m);
        keys.connect_key_released(move |_, k, _, _| {
            if let Some(m) = w.upgrade() {
                m.keys.borrow_mut().remove(&k);
            }
        });
        m.win.add_controller(keys);
        let w = Rc::downgrade(&m);
        m.win.connect_is_active_notify(move |_| {
            if let Some(m) = w.upgrade() {
                m.update_pause();
            }
        });
        let w = Rc::downgrade(&m);
        m.area.add_tick_callback(move |_, clock| match w.upgrade() {
            Some(m) => {
                m.on_tick(clock);
                glib::ControlFlow::Continue
            }
            None => glib::ControlFlow::Break,
        });
        let w = Rc::downgrade(&m);
        glib::timeout_add_local(std::time::Duration::from_millis(500), move || match w.upgrade() {
            Some(m) => {
                m.update_pause();
                glib::ControlFlow::Continue
            }
            None => glib::ControlFlow::Break,
        });
        m
    }

    // ---- running or paused ----

    fn update_pause(&self) {
        let paused = !self.win.is_active() || sensors::screen_off();
        if paused != self.paused.get() {
            self.paused.set(paused);
            self.last_frame.set(None);
            if paused {
                self.tilt.borrow_mut().stop();
            } else {
                self.tilt.borrow_mut().start();
            }
            self.area.queue_draw();
        }
    }

    // ---- input ----

    fn restart(&self) {
        let (w, h) = (self.area.width() as f64, self.area.height() as f64);
        self.game.borrow_mut().new_level(w, h);
        self.layer.replace(None);
    }

    fn next_level(&self) {
        self.game.borrow_mut().level += 1;
        self.restart();
    }

    fn on_key(&self, k: gdk::Key) -> glib::Propagation {
        let ch = k.to_unicode().map(|c| c.to_ascii_lowercase());
        match ch {
            Some('r') => self.restart(),
            Some('n') => self.next_level(),
            Some('l') => self.tilt.borrow_mut().level_here(),
            Some('h') => self.hud_btn.set_active(!self.hud_btn.is_active()),
            _ => {
                self.keys.borrow_mut().insert(k);
                return glib::Propagation::Proceed;
            }
        }
        glib::Propagation::Stop
    }

    fn key_tilt(&self) -> (f64, f64) {
        use gdk::Key as K;
        let keys = self.keys.borrow();
        let any = |ks: &[K]| ks.iter().any(|k| keys.contains(k));
        let (mut ax, mut ay) = (0.0, 0.0);
        if any(&[K::Left, K::a, K::A]) {
            ax -= 2.5;
        }
        if any(&[K::Right, K::d, K::D]) {
            ax += 2.5;
        }
        if any(&[K::Up, K::w, K::W]) {
            ay -= 2.5;
        }
        if any(&[K::Down, K::s, K::S]) {
            ay += 2.5;
        }
        (ax, ay)
    }

    fn knock(&self, impact: f64) {
        if self.last_knock.get().is_some_and(|t| t.elapsed().as_secs_f64() < 0.09) {
            return;
        }
        self.last_knock.set(Some(Instant::now()));
        vibrator::pulse(if impact < 600.0 { 25 } else { 40 });
    }

    // ---- the frame ----

    /// (x0, y0, cell) of the maze in the drawing area
    fn board(&self) -> (f64, f64, f64) {
        let (w, h) = (self.area.width() as f64, self.area.height() as f64);
        let g = self.game.borrow();
        let Some(m) = g.maze.as_ref() else { return (0.0, 0.0, 1.0) };
        let cell = (w / m.cols as f64).min(h / m.rows as f64);
        ((w - cell * m.cols as f64) / 2.0, (h - cell * m.rows as f64) / 2.0, cell)
    }

    fn on_tick(&self, clock: &gdk::FrameClock) {
        if self.area.width() < 50 || self.area.height() < 50 {
            return;
        }
        if self.game.borrow().maze.is_none() {
            self.restart();
            self.update_pause();
        }
        if self.paused.get() {
            return;
        }
        let now = clock.frame_time() as f64 / 1e6;
        let dt = self.last_frame.get().map_or(0.0, |l| (now - l).min(0.05));
        self.last_frame.set(Some(now));
        let (ax, ay) = {
            let mut t = self.tilt.borrow_mut();
            t.update();
            t.downhill()
        };
        let (kx, ky) = self.key_tilt();
        let (ax, ay) = (ax + kx, ay + ky);
        let (_, _, cell) = self.board();
        let sub = {
            let mut g = self.game.borrow_mut();
            if g.state == Play::Play {
                if let Some((fx, fy, t)) = g.fall {
                    g.fall = Some((fx, fy, t + dt));
                    if t + dt > 0.45 {
                        g.reset_ball();
                    }
                } else if dt > 0.0 {
                    g.elapsed += dt;
                    if let Some(hit) = g.step(ax, ay, dt, cell) {
                        self.knock(hit);
                    }
                    if g.state == Play::Won {
                        let lvl = g.level;
                        let prev = g.best.get(&lvl).copied();
                        g.new_best = prev.is_none_or(|p| g.elapsed < p);
                        if g.new_best {
                            let e = g.elapsed;
                            g.best.insert(lvl, e);
                            g.save_best();
                        }
                    }
                }
            } else {
                g.state_t += dt;
            }
            g.t = now;
            format!(
                "Level {} · {}{}",
                g.level,
                fmt_time(g.elapsed),
                g.best.get(&g.level).map_or(String::new(), |b| format!("  ·  best {}", fmt_time(*b)))
            )
        };
        if self.win.header().subtitle_label().text() != sub {
            self.win.header().set_subtitle(Some(&sub));
        }
        self.area.queue_draw();
    }

    fn on_draw(&self, cr: &cairo::Context, w: i32, h: i32) {
        let (x0, y0, cell) = self.board();
        let g = self.game.borrow();
        let Some(m) = g.maze.as_ref() else { return };
        let key = (w, h, g.serial);
        let stale = self.layer.borrow().as_ref().is_none_or(|(_, k)| *k != key);
        if stale {
            self.layer.replace(build_layer(m, w, h, x0, y0, cell).map(|s| (s, key)));
        }
        if let Some((surf, _)) = self.layer.borrow().as_ref() {
            let _ = cr.set_source_surface(surf, 0.0, 0.0);
            let _ = cr.paint();
        }
        draw_goal(cr, m, x0, y0, cell, g.t);
        draw_ball(cr, &g, x0, y0, cell, self.tilt.borrow().downhill());
        let (w, h) = (w as f64, h as f64);
        if g.state == Play::Won {
            let k = (g.state_t / 0.3).min(1.0);
            let (pw, ph) = (380.0, 130.0);
            panel(cr, (w - pw) / 2.0, (h - ph) / 2.0, pw, ph, 22.0, 0.7 * k);
            text(cr, &format!("Level {} done", g.level), w / 2.0, (h - ph) / 2.0 + 18.0, 20, 0.5, (1.0, 1.0, 1.0, k), true, false);
            let line = fmt_time(g.elapsed) + if g.new_best { "  ·  new best" } else { "" };
            let col = if g.new_best { (ACCENT.0, ACCENT.1, ACCENT.2, k) } else { (1.0, 1.0, 1.0, 0.8 * k) };
            text(cr, &line, w / 2.0, (h - ph) / 2.0 + 56.0, 16, 0.5, col, false, false);
            text(cr, "Tap for the next level", w / 2.0, (h - ph) / 2.0 + 92.0, 13, 0.5, (1.0, 1.0, 1.0, 0.65 * k), false, false);
        } else if self.paused.get() {
            panel(cr, (w - 220.0) / 2.0, (h - 60.0) / 2.0, 220.0, 60.0, 20.0, 0.6);
            text(cr, "Paused", w / 2.0, (h - 60.0) / 2.0 + 16.0, 17, 0.5, WHITE, true, false);
        }
        if self.hud.get() {
            draw_hud(cr, &self.tilt.borrow(), w, h);
        }
    }
}

fn main() -> glib::ExitCode {
    app::run("org.titanpocket.maze", Some("titan-maze"), move |a| {
        let m = MazeApp::new(a);
        let win = m.win.clone();
        win.connect_destroy(move |_| {
            let _ = &m;
        });
        win
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mazes() {
        let rng = Rng::new();
        for level in 1..8 {
            let (cols, rows) = (5 + 2 * level, 4 + level);
            let holes = if level < 3 { 0 } else { (2 + (level - 3) * 2).min(cols * rows / 8) };
            let m = Maze::new(cols, rows, holes, &rng);
            // a perfect maze: every cell reachable from the start
            let (order, dist, _) = m.bfs((0, 0));
            assert_eq!(order.len() as i32, cols * rows);
            assert_eq!(dist[&m.goal], *dist.values().max().unwrap());
            assert!(m.path.contains(&(0, 0)) && m.path.contains(&m.goal));
            assert_eq!(m.holes.len() as i32, holes.min(m.holes.len() as i32));
            for h in &m.holes {
                assert!(!m.path.contains(h));
            }
            // the outer walls stand
            assert!(m.all_segments().contains(&(0, 0, cols, 0)));
        }
        assert_eq!(fmt_time(65.25), "1:05.2");
        assert_eq!(fmt_time(5.0), "0:05.0");
    }

    #[test]
    fn ball_rolls_and_stops_at_walls() {
        let mut g = Game::new();
        g.level = 1;
        g.new_level(600.0, 500.0);
        for _ in 0..200 {
            g.step(-9.0, -9.0, 0.016, 60.0); // into the top-left corner
        }
        assert!(g.x >= BALL_R + WALL_H - 1e-9 && g.y >= BALL_R + WALL_H - 1e-9);
        assert!(g.x < 0.5 && g.y < 0.5);
    }
}
