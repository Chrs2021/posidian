//! The segmented navigation (titan_water4.NavSlider): a glass track with a pill over the chosen
//! tab, a glass vial of clear liquid (the VIAL shader): the window's wallpaper shows through it
//! as it is, under a light tint, and bends in a refracting outline. The pill's two edges are
//! springs, the trailing one soft, so it stretches as it travels: stretched it squashes and
//! necks in the middle like a liquid bridge, and its liquid, a fixed volume, no longer fills it:
//! the surface shows, tilts as the pill speeds up and slows down (the liquid lags), and sloshes
//! level again with a wave. Pressed it squashes; dragged it follows the finger with a rubber
//! band past the ends and, let go, the throw's momentum picks the tab. Left/Right switch from
//! the keyboard. Emits "changed" (the tab's index).

use gtk::{gdk, glib, prelude::*, subclass::prelude::*};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    f64::consts::PI,
};

use crate::{
    gl::Layer,
    glass::{Vial, push_vial},
    paint,
    physics::Spring,
    springy::{self, Ticker},
    text::{INK, Texts},
    water::{self, ACCENT, rect, rgba, round_half_even, rrect},
};

const H: f64 = 58.0;
const PAD: f64 = 5.0;
// the liquid: its surface's slope per px/s² of the pill's acceleration (at most TILT_MAX), the
// wave's height per px/s of its speed (at most WAVE_MAX px)
const TILT_PER: f64 = 0.00005;
const TILT_MAX: f64 = 0.45;
const WAVE_PER: f64 = 1.0 / 220.0;
const WAVE_MAX: f64 = 3.5;

/// a drag: where it began, the pill's left edge then, whether it moved, the last x and time
/// (µs), the speed (px/s)
#[derive(Clone, Copy)]
pub struct Drag {
    x0: f64,
    left0: f64,
    moved: bool,
    lx: f64,
    lt: i64,
    vel: f64,
}

mod imp {
    use super::*;
    use glib::subclass::Signal;
    use std::sync::OnceLock;

    pub struct NavSlider {
        pub tabs: RefCell<Vec<(String, String)>>,
        pub index: Cell<usize>,
        pub accent: RefCell<String>,
        pub look: Cell<(f64, f64, f64)>, // tint, rim, bend
        pub backdrop: RefCell<Option<(gdk::Texture, gtk::Window)>>,
        pub icons: RefCell<HashMap<(usize, bool), (gdk::Texture, i32)>>,
        pub l: RefCell<Spring>,
        pub rt: RefCell<Spring>,
        pub sq: RefCell<Spring>,
        pub tilt: RefCell<Spring>, // the liquid's surface: it sloshes
        pub wave: RefCell<Spring>,
        pub phase: Cell<f64>,
        pub vc: Cell<f64>, // the pill's speed, for its acceleration
        pub nd: Cell<Option<Drag>>,
        pub laid: Cell<Option<i32>>,
        pub texts: Texts,
        pub ticker: Ticker,
    }

    impl Default for NavSlider {
        fn default() -> Self {
            NavSlider {
                tabs: RefCell::new(Vec::new()),
                index: Cell::new(0),
                accent: RefCell::new(ACCENT.into()),
                look: Cell::new((0.35, 9.0, 7.0)),
                backdrop: RefCell::new(None),
                icons: RefCell::new(HashMap::new()),
                l: RefCell::new(Spring::new(0.0, 260.0, 22.0, 0.05)),
                rt: RefCell::new(Spring::new(0.0, 260.0, 22.0, 0.05)),
                sq: RefCell::new(Spring::new(0.0, 320.0, 16.0, 0.001)),
                tilt: RefCell::new(Spring::new(0.0, 90.0, 5.0, 0.002)),
                wave: RefCell::new(Spring::new(0.0, 40.0, 6.0, 0.02)),
                phase: Cell::new(0.0),
                vc: Cell::new(0.0),
                nd: Cell::new(None),
                laid: Cell::new(None),
                texts: Texts::default(),
                ticker: Ticker::default(),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for NavSlider {
        const NAME: &'static str = "TitanNavSlider";
        type Type = super::NavSlider;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for NavSlider {
        fn signals() -> &'static [Signal] {
            static S: OnceLock<Vec<Signal>> = OnceLock::new();
            S.get_or_init(|| vec![Signal::builder("changed").param_types([i32::static_type()]).build()])
        }

        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_focusable(true);
            let drag = gtk::GestureDrag::new();
            let w = obj.downgrade();
            drag.connect_drag_begin(move |_, x, _| {
                if let Some(n) = w.upgrade() {
                    n.on_begin(x);
                }
            });
            let w = obj.downgrade();
            drag.connect_drag_update(move |_, dx, _| {
                if let Some(n) = w.upgrade() {
                    n.on_update(dx);
                }
            });
            let w = obj.downgrade();
            drag.connect_drag_end(move |_, _, _| {
                if let Some(n) = w.upgrade() {
                    n.on_end();
                }
            });
            obj.add_controller(drag);
            let keys = gtk::EventControllerKey::new();
            let w = obj.downgrade();
            keys.connect_key_pressed(move |_, keyval, _, _| {
                let Some(n) = w.upgrade() else { return glib::Propagation::Proceed };
                let d = match keyval.name().as_deref() {
                    Some("Right") => 1,
                    Some("Left") => -1,
                    _ => return glib::Propagation::Proceed,
                };
                n.select(n.imp().index.get() as i64 + d, 0.0);
                glib::Propagation::Stop
            });
            obj.add_controller(keys);
            obj.connect_realize(|n| {
                if n.imp().backdrop.borrow().is_none()
                    && let Some(bd) = water::window_backdrop(n)
                {
                    n.imp().backdrop.replace(Some(bd));
                }
            });
            water::follow_position(&*obj);
        }
    }

    impl WidgetImpl for NavSlider {
        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            if orientation == gtk::Orientation::Horizontal {
                return (120 * self.tabs.borrow().len() as i32, 686, -1, -1);
            }
            (H as i32, H as i32, -1, -1)
        }

        fn snapshot(&self, s: &gtk::Snapshot) {
            self.obj().draw(s);
        }
    }
}

glib::wrapper! {
    pub struct NavSlider(ObjectSubclass<imp::NavSlider>) @extends gtk::Widget;
}

impl NavSlider {
    /// tabs: (name, 24-unit stroke path), the index chosen
    pub fn new(tabs: &[(&str, &str)], index: usize) -> Self {
        let n: Self = glib::Object::new();
        n.imp().tabs.replace(tabs.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect());
        n.imp().index.set(index);
        n
    }

    pub fn with_accent(self, accent: &str) -> Self {
        self.imp().accent.replace(accent.into());
        self
    }

    /// the vial's look: the tint over what shows through (0.35), the refracting outline's width
    /// and its bend at the edge, px (9, 7)
    pub fn with_look(self, tint: f64, rim: f64, bend: f64) -> Self {
        self.imp().look.set((tint, rim, bend));
        self
    }

    pub fn index(&self) -> usize {
        self.imp().index.get()
    }

    pub fn connect_changed<F: Fn(&Self, usize) + 'static>(&self, f: F) -> glib::SignalHandlerId {
        self.connect_local("changed", false, move |v| {
            f(&v[0].get::<Self>().unwrap(), v[1].get::<i32>().unwrap() as usize);
            None
        })
    }

    /// what's behind it (the window's wallpaper): it shows through the vial, bent at its rim
    pub fn set_backdrop<W: IsA<gtk::Window>>(&self, texture: &gdk::Texture, window: &W) {
        self.imp().backdrop.replace(Some((texture.clone(), window.clone().upcast())));
        self.queue_draw();
    }

    fn seg(&self) -> f64 {
        (self.width() as f64 - 2.0 * PAD) / self.imp().tabs.borrow().len() as f64
    }

    /// hold the pill between its edges, nothing moving (screenshots, tests): left and right
    /// edges (px), the squash, the liquid's slope, wave (px) and phase
    pub fn hold(&self, left: f64, right: f64, sq: f64, tilt: f64, wave: f64, phase: f64) {
        let imp = self.imp();
        imp.laid.set(Some(self.width())); // don't snap back to the tab
        imp.l.borrow_mut().x = left;
        imp.rt.borrow_mut().x = right;
        imp.sq.borrow_mut().x = sq;
        imp.tilt.borrow_mut().x = tilt;
        imp.wave.borrow_mut().x = wave;
        imp.phase.set(phase);
        self.queue_draw();
    }

    /// go to tab i (from code, a tap or the keys); vel: a throw's speed
    pub fn select(&self, i: i64, vel: f64) {
        let imp = self.imp();
        let i = i.clamp(0, imp.tabs.borrow().len() as i64 - 1) as usize;
        let seg = self.seg();
        let target = PAD + i as f64 * seg;
        {
            let (mut l, mut r) = (imp.l.borrow_mut(), imp.rt.borrow_mut());
            let right = target > l.x;
            l.t = target;
            r.t = target + seg;
            // the leading edge springs first, the trailing edge follows (soft: the pill
            // stretches, pulled out like a drop of liquid)
            (l.k, r.k) = if right { (75.0, 260.0) } else { (260.0, 75.0) };
            (l.c, r.c) = if right { (11.0, 22.0) } else { (22.0, 11.0) };
            if vel != 0.0 {
                l.v = vel;
                r.v = vel;
            }
        }
        if i != imp.index.get() {
            imp.index.set(i);
            self.emit_by_name::<()>("changed", &[&(i as i32)]);
        }
        self.kick();
    }

    fn on_begin(&self, x: f64) {
        self.grab_focus();
        let imp = self.imp();
        imp.nd.set(Some(Drag { x0: x, left0: imp.l.borrow().x, moved: false, lx: x, lt: glib::monotonic_time(), vel: 0.0 }));
        imp.sq.borrow_mut().t = 1.0;
        self.kick();
    }

    fn on_update(&self, dx: f64) {
        let imp = self.imp();
        let Some(mut nd) = imp.nd.get() else { return };
        let (x, now) = (nd.x0 + dx, glib::monotonic_time());
        if !nd.moved && dx.abs() < 6.0 {
            return;
        }
        nd.moved = true;
        let seg = self.seg();
        let mut raw = nd.left0 + dx;
        let (lo, hi) = (PAD, self.width() as f64 - PAD - seg);
        if raw < lo {
            raw = lo - (lo - raw) * 0.3;
        }
        if raw > hi {
            raw = hi + (raw - hi) * 0.3;
        }
        nd.vel = 0.6 * nd.vel + 0.4 * (x - nd.lx) / ((now - nd.lt) as f64 / 1e6).max(4e-3);
        nd.lx = x;
        nd.lt = now;
        imp.nd.set(Some(nd));
        // the edges chase the finger: the leading edge stiff, the trailing soft
        let right = nd.vel >= 0.0;
        let (mut l, mut r) = (imp.l.borrow_mut(), imp.rt.borrow_mut());
        l.t = raw;
        r.t = raw + seg;
        (l.k, r.k) = if right { (150.0, 900.0) } else { (900.0, 150.0) };
        (l.c, r.c) = if right { (18.0, 50.0) } else { (50.0, 18.0) };
        drop((l, r));
        self.kick();
    }

    fn on_end(&self) {
        let imp = self.imp();
        let Some(nd) = imp.nd.take() else { return };
        let seg = self.seg();
        let i = if nd.moved {
            let rest = imp.l.borrow().x + nd.vel * 0.22; // where momentum would carry it
            round_half_even((rest - PAD) / seg) as i64
        } else {
            ((nd.x0 - PAD) / seg).floor() as i64
        };
        imp.sq.borrow_mut().t = 0.0;
        self.select(i, if nd.moved { nd.vel } else { 0.0 });
    }

    fn kick(&self) {
        springy::kick(self, |n| &n.imp().ticker, |n, dt| {
            let imp = n.imp();
            let moving = imp.nd.get().is_some();
            let springs = springy::step_springs(
                [
                    &mut *imp.l.borrow_mut(),
                    &mut *imp.rt.borrow_mut(),
                    &mut *imp.sq.borrow_mut(),
                    &mut *imp.tilt.borrow_mut(),
                    &mut *imp.wave.borrow_mut(),
                ],
                dt,
            );
            // the liquid lags the pill: speeding up it piles at the back (the surface slopes
            // up toward it), and a wave runs while it moves
            let vc = (imp.l.borrow().v + imp.rt.borrow().v) / 2.0;
            let acc = (vc - imp.vc.get()) / dt.max(1e-3);
            imp.vc.set(vc);
            imp.tilt.borrow_mut().t = (acc * TILT_PER).clamp(-TILT_MAX, TILT_MAX);
            imp.wave.borrow_mut().t = (vc.abs() * WAVE_PER).min(WAVE_MAX);
            imp.phase.set((imp.phase.get() + dt * if vc >= 0.0 { 60.0 } else { -60.0 }).rem_euclid(40.0));
            n.queue_draw();
            moving || springs
        });
    }

    /// the vial: its shape from the edges, the press and the stretch, and how full it is from
    /// its liquid's volume (that of the pill at rest)
    fn draw_pill(&self, s: &gtk::Snapshot, w_all: f64, seg: f64, l: f64, rx: f64) {
        let imp = self.imp();
        let h0 = H - 2.0 * PAD;
        let stretch = ((rx - l) / seg - 1.0).max(0.0);
        let sq = imp.sq.borrow().x;
        let mid = (l + rx) / 2.0;
        let w = (rx - l) * (1.0 + 0.02 * sq);
        let h = h0 * (1.0 - 0.12 * sq) / (1.0 + stretch * 1.2);
        let neck = (stretch * 1.6).min(0.6);
        let area = |w: f64, h: f64, neck: f64| {
            let r = h / 2.0; // a capsule, less what the neck pinches off
            w * h - (4.0 - PI) * r * r - r * neck * (16.0 / 15.0) * (w - h).max(0.0)
        };
        let fill = (area(seg, h0, 0.0) / area(w, h, neck).max(1.0)).clamp(0.3, 1.0);
        let oy = 8.0; // the node starts above, for nothing; below, the shadow
        let bounds = rect(0.0, -oy, w_all, H + oy + 24.0);
        let (tint, rim, bend) = imp.look.get();
        let accent = imp.accent.borrow().clone();
        let backdrop = imp.backdrop.borrow().clone();
        let v = Vial {
            tint,
            rim,
            bend,
            fill,
            slope: imp.tilt.borrow().x,
            phase: imp.phase.get(),
            amp: imp.wave.borrow().x,
            neck,
            accent: Some(&accent),
            upright: false,
        };
        // the shader's middle line is in the node: H / 2 + oy from its top at -oy
        let ok = push_vial(
            s,
            self,
            &bounds,
            mid - w / 2.0,
            mid + w / 2.0,
            H / 2.0,
            h,
            // what shows through: the wallpaper and the track's glass, its lines included (the
            // outline bends them); none given: the shader falls back to alpha over the track
            &{
                let track = rrect(0.0, 0.0, w_all, H, H / 2.0);
                let b = water::wallpaper(self, backdrop.as_ref());
                if b.back.is_some() {
                    b.layer(Layer::Rounded(rgba("#FFFFFF", Some(0.14)), track.clone()))
                        .layer(Layer::Inset(rgba("#FFFFFF", Some(0.55)), track.clone(), 0.0, 1.0))
                        .layer(Layer::Inset(rgba("#000000", Some(0.12)), track.clone(), 0.0, -1.0))
                        .layer(Layer::Border(rgba("#FFFFFF", Some(0.38)), track, 1.0))
                } else {
                    b
                }
            },
            &v,
        );
        if !ok {
            let pill = rrect(mid - w / 2.0, H / 2.0 - h / 2.0, w, h, h / 2.0);
            s.append_outset_shadow(&pill, &rgba("#000000", Some(0.28)), 0.0, 6.0, 0.0, 14.0);
            s.push_rounded_clip(&pill);
            s.append_color(&rgba("#FFFFFF", Some(0.92)), &rect(mid - w / 2.0, H / 2.0 - h / 2.0, w, h));
            s.pop();
        }
    }

    fn icon(&self, i: usize, dark: bool) -> (gdk::Texture, i32) {
        let imp = self.imp();
        imp.icons
            .borrow_mut()
            .entry((i, dark))
            .or_insert_with(|| paint::icon_texture(&imp.tabs.borrow()[i].1, 20, 2.2, if dark { INK } else { "#FFFFFF" }, !dark))
            .clone()
    }

    fn draw(&self, s: &gtk::Snapshot) {
        let imp = self.imp();
        let w = self.width() as f64;
        let seg = self.seg();
        if imp.laid.get() != Some(self.width()) {
            // first layout, or resized: rest on the tab
            imp.laid.set(Some(self.width()));
            let i = imp.index.get() as f64;
            imp.l.borrow_mut().snap(Some(PAD + i * seg));
            imp.rt.borrow_mut().snap(Some(PAD + (i + 1.0) * seg));
        }
        let track = rrect(0.0, 0.0, w, H, H / 2.0);
        s.append_outset_shadow(&track, &rgba("#000000", Some(0.25)), 0.0, 10.0, 0.0, 26.0);
        s.push_rounded_clip(&track);
        s.append_color(&rgba("#FFFFFF", Some(0.14)), &rect(0.0, 0.0, w, H));
        s.pop();
        s.append_inset_shadow(&track, &rgba("#FFFFFF", Some(0.55)), 0.0, 1.0, 0.0, 0.0);
        s.append_inset_shadow(&track, &rgba("#000000", Some(0.12)), 0.0, -1.0, 0.0, 0.0);
        let c = rgba("#FFFFFF", Some(0.38));
        s.append_border(&track, &[1.0; 4], &[c, c, c, c]);

        // the pill: its edges are two springs; stretched, it squashes and necks
        let l = imp.l.borrow().x;
        let rx = imp.rt.borrow().x.max(l + 40.0);
        self.draw_pill(s, w, seg, l, rx);

        // the tabs: dark where the pill covers more than half of one
        let names: Vec<String> = imp.tabs.borrow().iter().map(|t| t.0.clone()).collect();
        for (i, name) in names.iter().enumerate() {
            let a = PAD + i as f64 * seg;
            let dark = ((a + seg).min(rx) - a.max(l)) / seg > 0.5;
            let (tex, isz) = self.icon(i, dark);
            let isz = isz as f64;
            let (tw, th) = imp.texts.size(self, name, 18, true);
            let x0 = a + (seg - (20.0 + 8.0 + tw as f64)) / 2.0;
            s.append_texture(&tex, &rect(x0 - (isz - 20.0) / 2.0, (H - isz) / 2.0, isz, isz));
            imp.texts.text(s, self, x0 + 28.0, (H - th as f64) / 2.0, name, 18, true, if dark { INK } else { "#FFFFFF" }, 0.0, 1.0, !dark, None);
        }
    }
}
