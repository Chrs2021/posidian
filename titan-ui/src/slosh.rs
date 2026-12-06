//! The accelerometer for the water (titan_water4.Slosh): a low-pass of the readings tracks
//! gravity (so tilting slowly, or holding the phone tilted, does nothing); what's left is the
//! phone's own motion, and the water feels its opposite (it lags behind). That motion is
//! low-passed first (MOTION_HZ, two poles): a tremor (4-12 Hz) is filtered out while a
//! deliberate move (below ~3 Hz) comes through. Below the dead zone (m/s²) what's left does
//! nothing, so a resting hand doesn't make the drops shiver either; gain scales the rest. Each
//! droplet takes it a little differently, so they don't move in step. The low-pass is also the
//! tilt: it swings the droplets' light, shifts the view through their lenses and leans them
//! downhill (set_tilt). TITAN_WATER_TILT="x,y" holds the tilt there instead (the screen's up,
//! for screenshots on a phone lying flat).
//!
//! The sensor runs only while started: an AppWindow starts it while it's the active window, and
//! it pauses while the screen is off. The water widgets attach themselves to their window's
//! Slosh when realized (adopt_on_realize).

use gtk::{glib, prelude::*};
use std::{
    cell::RefCell,
    f64::consts::PI,
    rc::{Rc, Weak},
    time::Duration,
};

use crate::{
    droplet::Droplet,
    glass::GlassButton,
    physics::Membrane,
    radio::WaterRadio,
    sensors::{self, Source},
    slider::WaterSlider,
};

const GRAVITY_TAU: f64 = 0.4; // s: the low-pass that follows gravity and slow tilts
const MOTION_HZ: f64 = 2.5; // the motion's low-pass: deliberate moves pass, tremor doesn't
const LIMIT: f64 = 8.0; // m/s² felt at most

/// a widget that leans with the tilt
pub trait Tilt {
    /// the screen's "up" (x right, y down): 0 lying flat, 1 standing on an edge
    fn set_tilt(&self, ux: f64, uy: f64);
    /// already leaning (TITAN_WATER_TILT): its skins at their rest shapes, no animation
    fn settle(&self) {}
    /// the phone's motion felt by its water, m/s² (only a droplet's skin feels it)
    fn feel(&self, _f: (f64, f64, f64)) {}
}

/// a skin settled at its rest shape
pub fn settle(m: &mut Membrane) {
    m.o = m.rest;
}

fn tilt_of(w: &gtk::Widget) -> Option<Box<dyn Tilt>> {
    if let Some(d) = w.downcast_ref::<Droplet>() {
        return Some(Box::new(d.clone()));
    }
    if let Some(b) = w.downcast_ref::<GlassButton>() {
        return Some(Box::new(b.clone()));
    }
    if let Some(s) = w.downcast_ref::<WaterSlider>() {
        return Some(Box::new(s.clone()));
    }
    if let Some(r) = w.downcast_ref::<WaterRadio>() {
        return Some(Box::new(r.clone()));
    }
    None
}

struct Inner {
    gain: f64,
    deadzone: f64,
    drops: Vec<(glib::WeakRef<gtk::Widget>, f64)>,
    sensor: Option<Source>,
    watch: Option<glib::SourceId>,
    timer: Option<glib::SourceId>,
    g: Option<[f64; 3]>,
    t: f64,
    up: (f64, f64),
    m1: [f64; 3], // the motion low-pass, two first-order stages
    m2: [f64; 3],
    fixed: Option<(f64, f64)>,
}

pub struct Slosh(RefCell<Inner>);

impl Slosh {
    pub fn new(gain: f64, deadzone: f64) -> Rc<Self> {
        let fixed = std::env::var("TITAN_WATER_TILT").ok().and_then(|v| {
            let (x, y) = v.split_once(',')?;
            Some((x.trim().parse().ok()?, y.trim().parse().ok()?))
        });
        Rc::new(Slosh(RefCell::new(Inner {
            gain,
            deadzone,
            drops: Vec::new(),
            sensor: None,
            watch: None,
            timer: None,
            g: None,
            t: 0.0,
            up: (0.0, 0.0),
            m1: [0.0; 3],
            m2: [0.0; 3],
            fixed,
        })))
    }

    fn live(&self) -> Vec<(Box<dyn Tilt>, f64)> {
        let mut i = self.0.borrow_mut();
        i.drops.retain(|(w, _)| w.upgrade().is_some());
        i.drops.iter().filter_map(|(w, k)| w.upgrade().and_then(|w| tilt_of(&w)).map(|t| (t, *k))).collect()
    }

    pub fn detach<W: IsA<gtk::Widget>>(&self, w: &W) {
        let w = w.upcast_ref::<gtk::Widget>();
        self.0.borrow_mut().drops.retain(|(d, _)| d.upgrade().is_some_and(|d| &d != w));
    }

    pub fn attach<W: IsA<gtk::Widget>>(&self, w: &W) {
        let widget = w.upcast_ref::<gtk::Widget>();
        let Some(t) = tilt_of(widget) else { return };
        let (up, fixed) = {
            let mut i = self.0.borrow_mut();
            if i.drops.iter().any(|(d, _)| d.upgrade().is_some_and(|d| &d == widget)) {
                return;
            }
            i.drops.push((widget.downgrade(), glib::random_double_range(0.85, 1.15)));
            if let Some(f) = i.fixed {
                i.up = f;
            }
            (i.up, i.fixed)
        };
        if up != (0.0, 0.0) {
            t.set_tilt(up.0, up.1);
        }
        if fixed.is_some() {
            // already leaning: with the screen off (screenshots) no frame ticks, and the skins
            // would never get there
            t.settle();
        }
    }

    pub fn start(self: &Rc<Self>) -> bool {
        {
            let i = self.0.borrow();
            if i.sensor.is_some() || i.fixed.is_some() {
                return true;
            }
        }
        if sensors::screen_off() {
            self.idle_timer();
            return false;
        }
        let Some(s) = sensors::accel(50) else { return false };
        let fd = s.fd();
        let w = Rc::downgrade(self);
        let watch = glib::source::unix_fd_add_local(fd, glib::IOCondition::IN | glib::IOCondition::HUP, move |_, _| match w.upgrade() {
            Some(sl) if sl.on_data() => glib::ControlFlow::Continue,
            Some(sl) => {
                // the server went away: the timer opens the sensor again (directly, if need be)
                let mut i = sl.0.borrow_mut();
                i.watch = None;
                i.sensor = None;
                glib::ControlFlow::Break
            }
            None => glib::ControlFlow::Break,
        });
        {
            let mut i = self.0.borrow_mut();
            i.sensor = Some(s);
            i.g = None;
            i.watch = Some(watch);
        }
        self.idle_timer();
        true
    }

    pub fn stop(&self) {
        {
            let mut i = self.0.borrow_mut();
            if let Some(t) = i.timer.take() {
                t.remove();
            }
            if let Some(w) = i.watch.take() {
                w.remove();
            }
            i.sensor = None;
        }
        self.feel(0.0, 0.0, 0.0);
    }

    fn idle_timer(self: &Rc<Self>) {
        if self.0.borrow().timer.is_some() {
            return;
        }
        let w: Weak<Self> = Rc::downgrade(self);
        let id = glib::timeout_add_local(Duration::from_millis(600), move || match w.upgrade() {
            Some(sl) => {
                sl.on_timer();
                glib::ControlFlow::Continue
            }
            None => glib::ControlFlow::Break,
        });
        self.0.borrow_mut().timer = Some(id);
    }

    /// off while the screen is, on again after
    fn on_timer(self: &Rc<Self>) {
        let running = self.0.borrow().sensor.is_some();
        // keep the timer itself through stop() and start()
        let timer = self.0.borrow_mut().timer.take();
        if sensors::screen_off() {
            if running {
                self.stop();
            }
        } else if !running {
            self.start();
        }
        if timer.is_some() {
            self.0.borrow_mut().timer = timer;
        }
    }

    /// false when the sensor's gone (the server stopped)
    fn on_data(&self) -> bool {
        let readings = match self.0.borrow_mut().sensor.as_mut().map(|s| s.read()) {
            Some(Some(r)) => r,
            Some(None) => return false,
            None => return true,
        };
        for (t, [x, y, z]) in readings {
            let (up, felt) = {
                let mut i = self.0.borrow_mut();
                let Some(mut g) = i.g else {
                    i.g = Some([x, y, z]);
                    i.t = t;
                    i.m1 = [0.0; 3];
                    i.m2 = [0.0; 3];
                    continue;
                };
                let dt = (t - i.t).clamp(0.0, 0.1);
                i.t = t;
                let a = dt / (GRAVITY_TAU + dt);
                for (k, v) in [x, y, z].into_iter().enumerate() {
                    g[k] += a * (v - g[k]);
                }
                i.g = Some(g);
                // the motion on the screen (x right, y down), tremor filtered out
                let b = 1.0 - (-2.0 * PI * MOTION_HZ * dt).exp();
                for (k, v) in [x - g[0], -(y - g[1]), z - g[2]].into_iter().enumerate() {
                    i.m1[k] += b * (v - i.m1[k]);
                    i.m2[k] += b * (i.m1[k] - i.m2[k]);
                }
                let [mx, my, mz] = i.m2;
                let m = (mx * mx + my * my + mz * mz).sqrt();
                let felt = if m <= i.deadzone {
                    (0.0, 0.0, 0.0)
                } else {
                    let k = i.gain * (m - i.deadzone).min(LIMIT) / m;
                    (-mx * k, -my * k, -mz * k)
                };
                (g, felt)
            };
            self.tilt(up);
            self.feel(felt.0, felt.1, felt.2);
        }
        true
    }

    /// the screen's "up" (x right, y down) from the low-passed gravity: its in-plane part, 0
    /// lying flat, 1 standing on an edge; the drops lean when it moved
    fn tilt(&self, g: [f64; 3]) {
        let (mut ux, mut uy) = (g[0] / 9.81, -g[1] / 9.81);
        let n = ux.hypot(uy);
        if n > 1.0 {
            ux /= n;
            uy /= n;
        }
        {
            let mut i = self.0.borrow_mut();
            if (ux - i.up.0).hypot(uy - i.up.1) <= 0.004 {
                return;
            }
            i.up = (ux, uy);
        }
        for (d, _) in self.live() {
            d.set_tilt(ux, uy);
        }
    }

    fn feel(&self, fx: f64, fy: f64, fz: f64) {
        for (d, j) in self.live() {
            d.feel((fx * j, fy * j, fz * j));
        }
    }
}

thread_local! {
    /// windows and their Slosh (AppWindow registers its own)
    static WINDOWS: RefCell<Vec<(glib::WeakRef<gtk::Window>, Rc<Slosh>)>> = const { RefCell::new(Vec::new()) };
}

pub fn register<W: IsA<gtk::Window>>(window: &W, slosh: &Rc<Slosh>) {
    WINDOWS.with(|ws| {
        let mut ws = ws.borrow_mut();
        ws.retain(|(w, _)| w.upgrade().is_some());
        ws.push((window.upcast_ref::<gtk::Window>().downgrade(), slosh.clone()));
    });
}

fn of_window<W: IsA<gtk::Widget>>(w: &W) -> Option<Rc<Slosh>> {
    let win = w.root()?.downcast::<gtk::Window>().ok()?;
    WINDOWS.with(|ws| ws.borrow().iter().find(|(x, _)| x.upgrade().is_some_and(|x| x == win)).map(|(_, s)| s.clone()))
}

/// when the widget is realized, its window's Slosh (an AppWindow's) gives it the phone's tilt;
/// unrealized, it lets go
pub fn adopt_on_realize<W: IsA<gtk::Widget>>(w: &W) {
    w.connect_realize(|w| {
        if let Some(s) = of_window(w) {
            s.attach(w);
        }
    });
    w.connect_unrealize(|w| {
        if let Some(s) = of_window(w) {
            s.detach(w);
        }
    });
}
