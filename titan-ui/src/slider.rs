//! The slider (titan_water4.WaterSlider): a label and its value over a water channel, the level
//! lit in the accent, and a droplet for a thumb (the water shader, refracting the channel). The
//! thumb is a spring that lags the finger a little, and let go it glides on with the flick's
//! momentum and settles, bouncing off the ends. Its skin is a membrane: the gap to the finger and
//! its speed pull it into a teardrop toward where it's going, and when it stops it wobbles back;
//! it swells while held. While it moves a bubble shows the value. Left/Right (Up/Down) step 5.
//! Emits "value-changed" (lo..hi) as the value it shows changes.

use gtk::{gdk, glib, graphene, gsk, prelude::*, subclass::prelude::*};
use std::{
    cell::{Cell, RefCell},
    f64::consts::PI,
};

use crate::{
    gl::Layer,
    physics::{self, Membrane, Spring, CLAMP_IN, N},
    slosh::{self, Tilt},
    springy::{self, Ticker},
    text::{INK, Texts},
    water::{self, ACCENT, rect, rgba, round_half_even, rrect},
};

pub const LABEL: f64 = 29.0; // the label row (8 px padding, 17 px text)
pub const AREA: f64 = 48.0; // the track area below it
const THUMB: f64 = 17.0;
// the pull on the thumb's skin: per thumb radius of gap to the finger, and per thumb radius a
// second of speed; at most PULL_MAX of its radius; how narrow the tip (rad); and the stretch
// along the pull (the membrane's slosh force, per unit of pull)
const PULL_GAP: f64 = 0.55;
const PULL_SPEED: f64 = 0.010;
const PULL_MAX: f64 = 0.75;
const PULL_TIP: f64 = 0.7;
const PULL_STRETCH: f64 = 14.0;

/// Python's "%g": up to 6 significant digits, no trailing zeros
pub fn fmt_g(v: f64) -> String {
    if v == 0.0 {
        return if v.is_sign_negative() { "-0".into() } else { "0".into() };
    }
    let digits = v.abs().log10().floor() as i32 + 1;
    let dec = (6 - digits).max(0) as usize;
    let s = format!("{v:.dec$}");
    if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s }
}

/// the board's glow: box-shadow 0 0 10px <accent>88
pub fn glow(s: &gtk::Snapshot, outline: &gsk::RoundedRect, accent: &str, blur: f32) {
    s.append_outset_shadow(outline, &rgba(accent, Some(0x88 as f32 / 255.0)), 0.0, 0.0, 0.0, blur);
}

pub fn stops(pairs: &[(f32, gdk::RGBA)]) -> Vec<gsk::ColorStop> {
    pairs.iter().map(|(o, c)| gsk::ColorStop::new(*o, *c)).collect()
}

fn point(x: f64, y: f64) -> graphene::Point {
    graphene::Point::new(x as f32, y as f32)
}

/// a drag in progress: where it began, the last value and time (µs), the speed (%/s)
#[derive(Clone, Copy)]
pub struct Drag {
    x0: f64,
    lv: f64,
    lt: i64,
    vel: f64,
}

mod imp {
    use super::*;
    use glib::subclass::Signal;
    use std::sync::OnceLock;

    pub struct WaterSlider {
        pub label: RefCell<String>,
        pub accent: RefCell<String>,
        pub lo: Cell<f64>,
        pub hi: Cell<f64>,
        pub step_by: Cell<f64>,
        pub fmt: RefCell<Box<dyn Fn(f64) -> String>>,
        pub th: RefCell<Spring>,
        pub grab: RefCell<Spring>,
        pub skin: RefCell<Membrane>,
        pub sd: Cell<Option<Drag>>,
        pub quiet: Cell<bool>, // moving to a value set from code: no "value-changed"
        pub shown: Cell<f64>,
        pub backdrop: RefCell<Option<(gdk::Texture, gtk::Window)>>,
        pub up: Cell<(f64, f64)>,
        pub texts: Texts,
        pub ticker: Ticker,
    }

    impl Default for WaterSlider {
        fn default() -> Self {
            WaterSlider {
                label: RefCell::new(String::new()),
                accent: RefCell::new(ACCENT.into()),
                lo: Cell::new(0.0),
                hi: Cell::new(100.0),
                step_by: Cell::new(1.0),
                fmt: RefCell::new(Box::new(|v| format!("{} %", v.trunc() as i64))),
                th: RefCell::new(Spring::new(50.0, 170.0, 19.0, 0.02)),
                grab: RefCell::new(Spring::new(0.0, 320.0, 12.0, 0.001)),
                skin: RefCell::new(Membrane::new(0.5, (CLAMP_IN, 0.8))), // pulled further than a button
                sd: Cell::new(None),
                quiet: Cell::new(false),
                shown: Cell::new(50.0),
                backdrop: RefCell::new(None),
                up: Cell::new((0.0, 0.0)),
                texts: Texts::default(),
                ticker: Ticker::default(),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for WaterSlider {
        const NAME: &'static str = "TitanWaterSlider";
        type Type = super::WaterSlider;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for WaterSlider {
        fn signals() -> &'static [Signal] {
            static S: OnceLock<Vec<Signal>> = OnceLock::new();
            S.get_or_init(|| vec![Signal::builder("value-changed").param_types([f64::static_type()]).build()])
        }

        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_focusable(true);
            obj.set_overflow(gtk::Overflow::Visible);
            let drag = gtk::GestureDrag::new();
            let w = obj.downgrade();
            drag.connect_drag_begin(move |g, x, y| {
                if let Some(sl) = w.upgrade() {
                    sl.on_begin(g, x, y);
                }
            });
            let w = obj.downgrade();
            drag.connect_drag_update(move |_, dx, _| {
                if let Some(sl) = w.upgrade() {
                    sl.on_update(dx);
                }
            });
            let w = obj.downgrade();
            drag.connect_drag_end(move |_, _, _| {
                if let Some(sl) = w.upgrade()
                    && let Some(sd) = sl.imp().sd.take()
                {
                    sl.fling(sd.vel);
                }
            });
            obj.add_controller(drag);
            let keys = gtk::EventControllerKey::new();
            let w = obj.downgrade();
            keys.connect_key_pressed(move |_, keyval, _, _| {
                let Some(sl) = w.upgrade() else { return glib::Propagation::Proceed };
                let step = match keyval.name().as_deref() {
                    Some("Right" | "Up") => 5.0,
                    Some("Left" | "Down") => -5.0,
                    _ => return glib::Propagation::Proceed,
                };
                let t = sl.imp().th.borrow().t;
                sl.go(round_half_even(t) + step, true, true);
                glib::Propagation::Stop
            });
            obj.add_controller(keys);
            obj.connect_realize(|sl| {
                if sl.imp().backdrop.borrow().is_none()
                    && let Some(bd) = water::window_backdrop(sl)
                {
                    sl.imp().backdrop.replace(Some(bd));
                }
            });
            slosh::adopt_on_realize(&*obj);
            water::follow_position(&*obj);
        }
    }

    impl WidgetImpl for WaterSlider {
        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            if orientation == gtk::Orientation::Horizontal {
                return (160, 300, -1, -1);
            }
            let h = (LABEL + AREA + 2.0) as i32;
            (h, h, -1, -1)
        }

        fn snapshot(&self, s: &gtk::Snapshot) {
            self.obj().draw(s);
        }
    }
}

glib::wrapper! {
    pub struct WaterSlider(ObjectSubclass<imp::WaterSlider>) @extends gtk::Widget;
}

impl WaterSlider {
    /// a slider of 0..100 in steps of 1, shown as a percentage
    pub fn new(label: &str, value: f64) -> Self {
        Self::with(label, value, 0.0, 100.0, 1.0, None)
    }

    /// what it sets: lo..hi in steps, shown by fmt (None: a percentage); the thumb itself moves
    /// in percent of the channel
    pub fn with(label: &str, value: f64, lo: f64, hi: f64, step: f64, fmt: Option<Box<dyn Fn(f64) -> String>>) -> Self {
        let sl: Self = glib::Object::new();
        let imp = sl.imp();
        imp.label.replace(label.into());
        imp.lo.set(lo);
        imp.hi.set(hi);
        imp.step_by.set(step);
        if let Some(f) = fmt {
            *imp.fmt.borrow_mut() = f;
        }
        let pct = sl.to_pct(value);
        imp.th.borrow_mut().snap(Some(pct));
        imp.shown.set(sl.real());
        sl
    }

    pub fn with_accent(self, accent: &str) -> Self {
        self.imp().accent.replace(accent.into());
        self
    }

    pub fn connect_value_changed<F: Fn(&Self, f64) + 'static>(&self, f: F) -> glib::SignalHandlerId {
        self.connect_local("value-changed", false, move |v| {
            f(&v[0].get::<Self>().unwrap(), v[1].get::<f64>().unwrap());
            None
        })
    }

    pub fn set_backdrop<W: IsA<gtk::Window>>(&self, texture: &gdk::Texture, window: &W) {
        self.imp().backdrop.replace(Some((texture.clone(), window.clone().upcast())));
    }

    /// tilted, the thumb leans downhill (see Droplet::set_tilt)
    pub fn set_tilt(&self, ux: f64, uy: f64) {
        self.imp().up.set((ux, uy));
        if self.imp().skin.borrow_mut().set_lean(-ux, -uy) {
            self.kick();
        }
        self.queue_draw();
    }

    /// a finger holds the thumb
    pub fn held(&self) -> bool {
        self.imp().sd.get().is_some()
    }

    /// where the thumb is, in percent of the channel
    pub fn pct(&self) -> f64 {
        self.imp().th.borrow().x.clamp(0.0, 100.0)
    }

    fn to_pct(&self, v: f64) -> f64 {
        let (lo, hi) = (self.imp().lo.get(), self.imp().hi.get());
        let span = if hi - lo != 0.0 { hi - lo } else { 1.0 };
        ((v - lo) / span * 100.0).clamp(0.0, 100.0)
    }

    /// the value it sets (lo..hi, in steps)
    pub fn real(&self) -> f64 {
        let (lo, hi, step) = (self.imp().lo.get(), self.imp().hi.get(), self.imp().step_by.get());
        let mut v = lo + self.pct() / 100.0 * (hi - lo);
        if step != 0.0 {
            v = round_half_even(v / step) * step;
        }
        lo.min(hi).max(lo.max(hi).min(v))
    }

    /// glide to v (lo..hi; glide false: jump); notify false: a value from the app (what the
    /// slider controls changed elsewhere), so no "value-changed" on the way and no bubble
    pub fn set_value(&self, v: f64, notify: bool, glide: bool) {
        self.go(self.to_pct(v), notify, glide);
    }

    fn go(&self, pct: f64, notify: bool, glide: bool) {
        let imp = self.imp();
        imp.quiet.set(!notify);
        {
            let mut th = imp.th.borrow_mut();
            th.k = 170.0;
            th.c = 19.0;
            th.t = pct.clamp(0.0, 100.0);
            if !glide {
                th.snap(None);
            }
        }
        if !glide {
            imp.shown.set(self.real());
            self.queue_draw();
        }
        self.kick();
    }

    pub fn set_label(&self, label: &str) {
        if *self.imp().label.borrow() != label {
            self.imp().label.replace(label.into());
            self.queue_draw();
        }
    }

    /// hold it in a state, nothing moving (screenshots, tests): the thumb at pct, held (the
    /// bubble shows) or not, the skin as given
    pub fn hold(&self, pct: f64, grab: f64, held: bool) {
        let imp = self.imp();
        imp.th.borrow_mut().snap(Some(pct));
        imp.grab.borrow_mut().snap(Some(grab));
        imp.sd.set(held.then_some(Drag { x0: 0.0, lv: pct, lt: 0, vel: 0.0 }));
        imp.shown.set(self.real());
        self.queue_draw();
    }

    /// the skin, for scripted states (screenshots, tests)
    pub fn skin(&self) -> std::cell::RefMut<'_, Membrane> {
        self.imp().skin.borrow_mut()
    }

    fn x_value(&self, x: f64) -> f64 {
        x / self.width().max(1) as f64 * 100.0
    }

    fn on_begin(&self, g: &gtk::GestureDrag, x: f64, y: f64) {
        if y < LABEL - 6.0 {
            g.set_state(gtk::EventSequenceState::Denied);
            return;
        }
        self.grab_focus();
        let v = self.x_value(x);
        let imp = self.imp();
        imp.quiet.set(false);
        imp.sd.set(Some(Drag { x0: x, lv: v, lt: glib::monotonic_time(), vel: 0.0 }));
        {
            let mut th = imp.th.borrow_mut();
            th.k = 240.0; // it lags the finger: the pull shows
            th.c = 24.0;
            th.t = v.clamp(0.0, 100.0);
        }
        imp.grab.borrow_mut().t = 1.0;
        self.kick();
    }

    fn on_update(&self, dx: f64) {
        let imp = self.imp();
        let Some(mut sd) = imp.sd.get() else { return };
        let (v, now) = (self.x_value(sd.x0 + dx), glib::monotonic_time());
        sd.vel = 0.6 * sd.vel + 0.4 * (v - sd.lv) / ((now - sd.lt) as f64 / 1e6).max(4e-3);
        sd.lv = v;
        sd.lt = now;
        imp.sd.set(Some(sd));
        imp.th.borrow_mut().t = v.clamp(0.0, 100.0);
        self.kick();
    }

    /// let go at vel (%/s): glide where its momentum would stop, settle
    fn fling(&self, vel: f64) {
        let imp = self.imp();
        {
            let mut th = imp.th.borrow_mut();
            th.k = 170.0;
            th.c = 19.0;
            th.v = vel;
            th.t = (th.x + vel * 0.12).clamp(0.0, 100.0);
        }
        let mut g = imp.grab.borrow_mut();
        g.t = 0.0;
        g.v -= (vel.abs() / 60.0).min(6.0); // the release jolts it
        drop(g);
        self.kick();
    }

    fn kick(&self) {
        springy::kick(self, |sl| &sl.imp().ticker, |sl, dt| {
            let moving = sl.imp().sd.get().is_some();
            let springs = {
                let imp = sl.imp();
                springy::step_springs([&mut *imp.th.borrow_mut(), &mut *imp.grab.borrow_mut()], dt)
            };
            let skin = sl.step(dt);
            sl.queue_draw();
            moving || springs || skin
        });
    }

    fn step(&self, dt: f64) -> bool {
        let imp = self.imp();
        {
            let mut th = imp.th.borrow_mut();
            if th.x < 0.0 {
                // bounce off the ends
                th.x = 0.0;
                th.v = -th.v * 0.35;
                th.t = th.t.max(0.0);
            }
            if th.x > 100.0 {
                th.x = 100.0;
                th.v = -th.v * 0.35;
                th.t = th.t.min(100.0);
            }
        }
        let v = self.real();
        if v != imp.shown.get() {
            imp.shown.set(v);
            if !imp.quiet.get() {
                self.emit_by_name::<()>("value-changed", &[&v]);
            }
        }
        // the pull: toward the finger it lags, and the way it's going
        let (w, r) = (self.width().max(1) as f64, THUMB);
        let (thx, thv) = {
            let th = imp.th.borrow();
            (th.x, th.v)
        };
        let gap = imp.sd.get().map_or(0.0, |sd| (sd.lv - thx) / 100.0 * w);
        let pull = gap / r * PULL_GAP + thv / 100.0 * w / r * PULL_SPEED;
        let amount = pull.abs().min(PULL_MAX);
        let mut skin = imp.skin.borrow_mut();
        // a bulge (a negative dent) toward it, the rest flattening: a teardrop; and stretched
        // along the pull
        skin.poke = (amount > 0.015).then_some((if pull > 0.0 { 0.0 } else { PI }, -amount, PULL_TIP, 0.0));
        let f = if amount > 0.015 { (pull * PULL_STRETCH).clamp(-12.0, 12.0) } else { 0.0 };
        skin.ext = (f, 0.0, 0.0);
        skin.step(dt)
    }

    /// the channel and its lit level; lean: without the shadows and the glow (what the thumb
    /// refracts: a 34 px lens can't show them)
    fn draw_channel(&self, s: &gtk::Snapshot, w: f64, ty: f64, lean: bool) {
        let pct = self.pct() / 100.0;
        let track = rrect(0.0, ty, w, 10.0, 5.0);
        if !lean {
            s.append_outset_shadow(&track, &rgba("#FFFFFF", Some(0.25)), 0.0, 1.0, 0.0, 0.0);
        }
        s.push_rounded_clip(&track);
        s.append_color(&rgba("#000000", Some(0.22)), &rect(0.0, ty, w, 10.0));
        s.pop();
        if !lean {
            s.append_inset_shadow(&track, &rgba("#000000", Some(0.35)), 0.0, 1.0, 0.0, 3.0);
        }
        if pct > 0.0 {
            let accent = self.imp().accent.borrow().clone();
            let fill = rrect(0.0, ty, (w * pct).max(10.0), 10.0, 5.0);
            if !lean {
                glow(s, &fill, &accent, 10.0);
            }
            s.push_rounded_clip(&fill);
            s.append_linear_gradient(
                &rect(0.0, ty, w, 10.0),
                &point(0.0, ty),
                &point(0.0, ty + 10.0),
                &stops(&[(0.0, rgba("#FFFFFF", None)), (1.0, rgba(&accent, None))]),
            );
            s.pop();
        }
    }

    /// the channel as layers behind the bead (draw_channel's lean drawing: the track and the fill)
    fn channel_layers(&self, w: f64, ty: f64) -> Vec<Layer> {
        let pct = self.pct() / 100.0;
        let mut v = vec![Layer::Rounded(rgba("#000000", Some(0.22)), rrect(0.0, ty, w, 10.0, 5.0))];
        if pct > 0.0 {
            let accent = self.imp().accent.borrow().clone();
            v.push(Layer::Gradient(rgba("#FFFFFF", None), rgba(&accent, None), rrect(0.0, ty, (w * pct).max(10.0), 10.0, 5.0)));
        }
        v
    }

    fn draw(&self, s: &gtk::Snapshot) {
        let imp = self.imp();
        let w = self.width() as f64;
        let t = &imp.texts;
        let label = imp.label.borrow().clone();
        t.text(s, self, 0.0, 8.0, &label, 17, true, "#FFFFFF", 0.0, 1.0, true, None);
        let shown = (imp.fmt.borrow())(self.real());
        t.text(s, self, w, 8.0, &shown, 17, true, "#FFFFFF", 1.0, 0.92, true, None);
        let top = LABEL;
        let ty = top + 19.0;
        self.draw_channel(s, w, ty, false);
        // the thumb: a droplet, its skin pulled by the finger and its speed, swollen while
        // held. The distortion is the drop's own shape, never a transform: under a scale GTK
        // renders the shader node offscreen first, every frame
        let r = THUMB;
        let up = imp.up.get();
        let (lx, ly) = physics::lean_shift(up, r);
        let (cx, cy) = (w * self.pct() / 100.0 + lx, top + 24.0 + ly);
        let grab = imp.grab.borrow().x;
        let mut skin = [0.0; N];
        for (k, o) in imp.skin.borrow().o.iter().enumerate() {
            skin[k] = o + 0.12 * grab;
        }
        let m = 14.0 + r * 0.8;
        let bounds = rect(cx - r - m, cy - r - m, 2.0 * (r + m), 2.0 * (r + m) + 6.0);
        let backdrop = imp.backdrop.borrow().clone();
        // what's under the bead: the wallpaper (if the window gave it), the panel's glass, the
        // channel
        let mut behind = water::wallpaper(self, backdrop.as_ref());
        if behind.back.is_some() {
            behind = behind.layer(Layer::Fill(rgba("#FFFFFF", Some(0.12))));
        }
        for l in self.channel_layers(w, ty) {
            behind = behind.layer(l);
        }
        if !water::push_drop(s, self, &bounds, cx, cy, r, Some(&skin), up, &behind, 0.35, None, false) {
            let bead = rrect(cx - r, cy - r, 2.0 * r, 2.0 * r, r);
            s.append_outset_shadow(&bead, &rgba("#000000", Some(0.3)), 0.0, 6.0, 0.0, 12.0);
            s.push_rounded_clip(&bead);
            s.append_color(&rgba("#FFFFFF", Some(0.35)), &rect(cx - r, cy - r, 2.0 * r, 2.0 * r));
            s.pop();
        }
        // while it moves, the value rides above in a bubble
        let resting = imp.th.borrow().resting();
        if imp.sd.get().is_some() || !(resting || imp.quiet.get()) {
            let (bw, bh) = (52.0, 36.0);
            let (bx, by) = (cx - bw / 2.0, top - 34.0);
            let bub = rrect(bx, by, bw, bh, 18.0);
            s.append_outset_shadow(&bub, &rgba("#000000", Some(0.3)), 0.0, 6.0, 0.0, 14.0);
            s.push_rounded_clip(&bub);
            s.append_radial_gradient(
                &rect(bx, by, bw, bh),
                &point(bx + 0.3 * bw, by + 0.25 * bh),
                bw as f32,
                bw as f32,
                0.0,
                1.0,
                &stops(&[(0.0, rgba("#FFFFFF", None)), (0.4, rgba("#FFFFFF", Some(0.9))), (1.0, rgba("#E6ECF8", Some(0.85)))]),
            );
            s.pop();
            let num = fmt_g(round_half_even(self.real() * 100.0) / 100.0);
            let (tw, th) = t.size(self, &num, 15, true);
            t.text(s, self, bx + (bw - tw as f64) / 2.0, by + (bh - th as f64) / 2.0, &num, 15, true, INK, 0.0, 1.0, false, None);
        }
    }
}

impl Tilt for WaterSlider {
    fn set_tilt(&self, ux: f64, uy: f64) {
        WaterSlider::set_tilt(self, ux, uy);
    }

    fn settle(&self) {
        slosh::settle(&mut self.imp().skin.borrow_mut());
    }
}

#[cfg(test)]
mod tests {
    use super::fmt_g;

    #[test]
    fn percent_g_as_python() {
        for (v, s) in [(0.0, "0"), (40.0, "40"), (12.5, "12.5"), (0.25, "0.25"), (100.0, "100"), (-3.0, "-3"), (1.1, "1.1")] {
            assert_eq!(fmt_g(v), s);
        }
    }
}
