//! The accelerometer and gyroscope, for the switcher's bubbles (as titan_sensors.py reads them on
//! Linux 6.12: IIO devices of our SCP driver, "scp-accel" and "scp-gyro"), through titan-sensord
//! when it runs (docs/sensord.md: one owner of each sensor, any number of readers), else read
//! directly, a buffer of their own (titan_sensors::Source). m/s² and rad/s in Android's device
//! axes (x right, y to the top of the screen, z out of it).
//!
//! Motion turns that into what the bubbles feel, as titan_water4.Slosh does for the apps'
//! water (the user has a tremor: it must not make them shiver): gravity is a 0.4 s low-pass of
//! the accelerometer, giving the screen's "up" (at rest it reads gravity's reaction, so up is
//! (x, -y) in screen coordinates, y down); what's left is the phone's own motion, low-passed
//! twice at 2.5 Hz (a tremor's 4-12 Hz is gone, a deliberate move comes through) with a dead
//! zone. The gyroscope's turn about the screen's normal, its drift tracked while it's still, the
//! same low-pass and a dead zone, makes the bubbles lag a twist. TITAN_COMP_TILT="x,y" holds the
//! tilt instead (screenshots; x right, y down, 1 = on edge).

use titan_sensors::Source;

const GRAVITY_TAU: f64 = 0.4;
const MOTION_HZ: f64 = 2.5;
const ACC_DEAD: f64 = 0.6; // m/s²
const GYRO_DEAD: f64 = 0.12; // rad/s
const G: f64 = 9.81;

/// every reading waiting from a source; a source whose server went away is opened again (it
/// then reads the device directly if the server's gone for good)
fn drain(src: &mut Option<Source>, stream: &str, out: &mut Vec<[f64; 3]>) {
    let Some(s) = src.as_mut() else { return };
    match s.read() {
        Some(v) => out.extend(v.into_iter().map(|(_, x)| x)),
        None => *src = Source::open(stream, 50, false),
    }
}

/// a two-pole low-pass, one axis
#[derive(Default, Clone, Copy)]
struct Lp2 {
    a: f64,
    b: f64,
}

impl Lp2 {
    fn step(&mut self, x: f64, dt: f64, hz: f64) -> f64 {
        let k = 1.0 - (-2.0 * std::f64::consts::PI * hz * dt).exp();
        self.a += (x - self.a) * k;
        self.b += (self.a - self.b) * k;
        self.b
    }
}

fn dead(x: f64, zone: f64) -> f64 {
    x.signum() * (x.abs() - zone).max(0.0)
}

#[derive(Default)]
pub struct Motion {
    acc: Option<Source>,
    gyro: Option<Source>,
    g: Option<[f64; 3]>,
    mx: Lp2,
    my: Lp2,
    wz: Lp2,
    bias: f64,
    held: Option<[f64; 2]>,
}

/// What the bubbles feel this frame, in screen coordinates (y down)
pub struct Feel {
    /// the screen's up, from gravity: (0, -1) upright, (0, 0) flat, length up to 1
    pub up: [f64; 2],
    /// the phone's own motion, m/s² (the bubbles feel its opposite)
    pub shove: [f64; 2],
    /// the turn about the screen's normal, rad/s, counter-clockwise as seen
    pub spin: f64,
}

impl Motion {
    pub fn start(&mut self) {
        self.held = std::env::var("TITAN_COMP_TILT").ok().and_then(|v| {
            let (x, y) = v.split_once(',')?;
            Some([x.trim().parse().ok()?, y.trim().parse().ok()?])
        });
        if self.acc.is_none() {
            self.acc = Source::open("acc", 50, false);
        }
        if self.gyro.is_none() {
            self.gyro = Source::open("gyro", 50, false);
        }
    }

    pub fn stop(&mut self) {
        self.acc = None;
        self.gyro = None;
        self.g = None;
    }

    /// hold the tilt (TITAN_COMP_SCRIPT `tilt=x,y`; x right, y down)
    pub fn hold(&mut self, up: [f64; 2]) {
        self.held = Some(up);
    }

    pub fn feel(&mut self, dt: f64) -> Feel {
        let mut f = Feel { up: [0.0, -1.0], shove: [0.0, 0.0], spin: 0.0 };
        let mut samples = Vec::new();
        drain(&mut self.acc, "acc", &mut samples);
        if let Some(&last) = samples.last() {
            let g = self.g.get_or_insert(last);
            let k = 1.0 - (-dt / GRAVITY_TAU).exp();
            for i in 0..3 {
                g[i] += (last[i] - g[i]) * k;
            }
        }
        if let Some(g) = self.g {
            f.up = [g[0] / G, -g[1] / G];
            if let Some(&a) = samples.last() {
                // device x is the screen's x; device y the screen's up
                let mx = dead(self.mx.step(a[0] - g[0], dt, MOTION_HZ), ACC_DEAD);
                let my = dead(self.my.step(-(a[1] - g[1]), dt, MOTION_HZ), ACC_DEAD);
                f.shove = [mx.clamp(-8.0, 8.0), my.clamp(-8.0, 8.0)];
            }
        }
        let mut gs = Vec::new();
        drain(&mut self.gyro, "gyro", &mut gs);
        if let Some(&w) = gs.last() {
            // the drift: followed slowly while the phone is still
            if (w[2] - self.bias).abs() < 0.05 {
                self.bias += (w[2] - self.bias) * (1.0 - (-dt / 3.0).exp());
            }
            f.spin = dead(self.wz.step(w[2] - self.bias, dt, MOTION_HZ), GYRO_DEAD);
        }
        if let Some(h) = self.held {
            f.up = h;
        }
        f
    }
}
