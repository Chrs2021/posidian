//! The radio group (titan_water4.WaterRadio): a heading, then a row per option (a ring, the
//! name, a note). Each ring is a clear droplet (the water shader: the wallpaper showing through,
//! bent in its outline) with a membrane: pressed, it's pushed down, dimples and spreads, and
//! ripples back. The choice is a smaller droplet of the accent, see-through, that travels between
//! the rings on a spring, its skin pulled out along its path, and wobbles round when it lands.
//! Up/Down move the choice. Emits "changed" (the index).
//!
//! The rows and the droplet are separate child widgets (Part): while the droplet travels only it
//! is redrawn (GTK keeps the rows' render).

use gtk::{gdk, glib, prelude::*, subclass::prelude::*};
use std::{
    cell::{Cell, RefCell},
    f64::consts::PI,
};

use crate::{
    gl::{Behind, Layer},
    physics::{self, Membrane, Spring, CLAMP_IN},
    slosh::{self, Tilt},
    springy::{self, Ticker},
    text::Texts,
    water::{self, ACCENT, rect, rgba, rrect},
};

const HEAD: f64 = 22.0;
const ROW: f64 = 52.0;
const RING: f64 = 30.0;
const RING_TINT: f64 = 0.18; // the rings: clearer than the rest, the rows stay light
const DOT: f64 = 10.0; // the travelling droplet's radius
const DOT_TINT: f64 = 0.85; // the accent's opacity
// its pull: per row a second of speed, at most PULL_MAX of its radius, and the stretch along it
const PULL_SPEED: f64 = 0.09;
const PULL_MAX: f64 = 0.6;
const PULL_STRETCH: f64 = 14.0;

// ---- Part: a child that draws a part of its parent, so it can be redrawn on its own ----

mod part_imp {
    use super::*;

    #[derive(Default)]
    pub struct Part {
        pub draw: RefCell<Option<Box<dyn Fn(&super::Part, &gtk::Snapshot)>>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Part {
        const NAME: &'static str = "TitanPart";
        type Type = super::Part;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for Part {
        fn constructed(&self) {
            self.parent_constructed();
            self.obj().set_can_target(false);
            self.obj().set_overflow(gtk::Overflow::Visible);
        }
    }

    impl WidgetImpl for Part {
        fn snapshot(&self, s: &gtk::Snapshot) {
            if let Some(f) = self.draw.borrow().as_ref() {
                f(&self.obj(), s);
            }
        }
    }
}

glib::wrapper! {
    pub struct Part(ObjectSubclass<part_imp::Part>) @extends gtk::Widget;
}

impl Part {
    pub fn new<F: Fn(&Part, &gtk::Snapshot) + 'static>(draw: F) -> Self {
        let p: Self = glib::Object::new();
        p.imp().draw.replace(Some(Box::new(draw)));
        p
    }
}

// ---- WaterRadio ----

mod imp {
    use super::*;
    use glib::subclass::Signal;
    use std::{cell::OnceCell, sync::OnceLock};

    pub struct WaterRadio {
        pub heading: RefCell<String>,
        pub options: RefCell<Vec<(String, String)>>,
        pub selected: Cell<usize>,
        pub accent: RefCell<String>,
        pub blob: RefCell<Spring>,
        pub dot_skin: RefCell<Membrane>,
        pub ring_skins: RefCell<Vec<Membrane>>,
        pub up: Cell<(f64, f64)>,
        pub pressed: Cell<Option<usize>>,
        pub backdrop: RefCell<Option<(gdk::Texture, gtk::Window)>>,
        pub rows: OnceCell<Part>,
        pub dot: OnceCell<Part>,
        pub rings_moving: Cell<bool>,
        pub texts: Texts,
        pub ticker: Ticker,
    }

    impl Default for WaterRadio {
        fn default() -> Self {
            WaterRadio {
                heading: RefCell::new(String::new()),
                options: RefCell::new(Vec::new()),
                selected: Cell::new(0),
                accent: RefCell::new(ACCENT.into()),
                blob: RefCell::new(Spring::new(0.0, 200.0, 19.0, 0.001)),
                dot_skin: RefCell::new(Membrane::new(0.5, (CLAMP_IN, 0.7))),
                ring_skins: RefCell::new(Vec::new()),
                up: Cell::new((0.0, 0.0)),
                pressed: Cell::new(None),
                backdrop: RefCell::new(None),
                rows: OnceCell::new(),
                dot: OnceCell::new(),
                rings_moving: Cell::new(false),
                texts: Texts::default(),
                ticker: Ticker::default(),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for WaterRadio {
        const NAME: &'static str = "TitanWaterRadio";
        type Type = super::WaterRadio;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for WaterRadio {
        fn signals() -> &'static [Signal] {
            static S: OnceLock<Vec<Signal>> = OnceLock::new();
            S.get_or_init(|| vec![Signal::builder("changed").param_types([i32::static_type()]).build()])
        }

        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            let w = obj.downgrade();
            let rows = Part::new(move |p, s| {
                if let Some(r) = w.upgrade() {
                    r.draw_rows(p, s);
                }
            });
            let w = obj.downgrade();
            let dot = Part::new(move |p, s| {
                if let Some(r) = w.upgrade() {
                    r.draw_dot(p, s);
                }
            });
            rows.set_parent(&*obj);
            dot.set_parent(&*obj);
            let _ = self.rows.set(rows);
            let _ = self.dot.set(dot);
            obj.set_focusable(true);
            let click = gtk::GestureClick::new();
            let w = obj.downgrade();
            click.connect_pressed(move |_, _, _, y| {
                if let Some(r) = w.upgrade() {
                    r.grab_focus();
                    let i = r.row_at(y);
                    r.imp().pressed.set(i);
                    if let Some(i) = i {
                        r.imp().ring_skins.borrow_mut()[i].poke = Some((0.0, 0.0, 0.5, 0.14)); // pushed down in the middle
                        r.kick();
                    }
                }
            });
            let w = obj.downgrade();
            click.connect_released(move |_, _, _, y| {
                if let Some(r) = w.upgrade() {
                    let i = r.row_at(y);
                    r.on_stopped();
                    if let Some(i) = i {
                        r.select(i as i64);
                    }
                }
            });
            let w = obj.downgrade();
            click.connect_stopped(move |_| {
                if let Some(r) = w.upgrade() {
                    r.on_stopped();
                }
            });
            obj.add_controller(click);
            let keys = gtk::EventControllerKey::new();
            let w = obj.downgrade();
            keys.connect_key_pressed(move |_, keyval, _, _| {
                let Some(r) = w.upgrade() else { return glib::Propagation::Proceed };
                let d = match keyval.name().as_deref() {
                    Some("Down") => 1,
                    Some("Up") => -1,
                    _ => return glib::Propagation::Proceed,
                };
                r.select(r.imp().selected.get() as i64 + d);
                glib::Propagation::Stop
            });
            obj.add_controller(keys);
            obj.connect_realize(|r| {
                if r.imp().backdrop.borrow().is_none()
                    && let Some(bd) = water::window_backdrop(r)
                {
                    r.imp().backdrop.replace(Some(bd));
                }
            });
            slosh::adopt_on_realize(&*obj);
            water::follow_position(&*obj);
        }

        fn dispose(&self) {
            for c in [self.rows.get(), self.dot.get()].into_iter().flatten() {
                if c.parent().is_some() {
                    c.unparent();
                }
            }
        }
    }

    impl WidgetImpl for WaterRadio {
        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            if orientation == gtk::Orientation::Horizontal {
                return (200, 400, -1, -1);
            }
            let h = (HEAD + ROW * self.options.borrow().len() as f64) as i32;
            (h, h, -1, -1)
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            for c in [self.rows.get(), self.dot.get()].into_iter().flatten() {
                c.allocate(width, height, baseline, None);
            }
        }

        fn snapshot(&self, s: &gtk::Snapshot) {
            let obj = self.obj();
            for c in [self.rows.get(), self.dot.get()].into_iter().flatten() {
                obj.snapshot_child(c, s);
            }
        }
    }
}

glib::wrapper! {
    pub struct WaterRadio(ObjectSubclass<imp::WaterRadio>) @extends gtk::Widget;
}

impl WaterRadio {
    /// options: (name, note) pairs
    pub fn new(heading: &str, options: &[(&str, &str)], selected: usize) -> Self {
        let r: Self = glib::Object::new();
        let imp = r.imp();
        imp.heading.replace(heading.into());
        imp.options.replace(options.iter().map(|(n, t)| (n.to_string(), t.to_string())).collect());
        imp.ring_skins.replace(options.iter().map(|_| Membrane::default()).collect());
        imp.selected.set(selected);
        imp.blob.borrow_mut().snap(Some(selected as f64));
        r
    }

    pub fn with_accent(self, accent: &str) -> Self {
        self.imp().accent.replace(accent.into());
        self
    }

    pub fn selected(&self) -> usize {
        self.imp().selected.get()
    }

    pub fn connect_changed<F: Fn(&Self, usize) + 'static>(&self, f: F) -> glib::SignalHandlerId {
        self.connect_local("changed", false, move |v| {
            f(&v[0].get::<Self>().unwrap(), v[1].get::<i32>().unwrap() as usize);
            None
        })
    }

    fn rows(&self) -> &Part {
        self.imp().rows.get().unwrap()
    }

    fn dot(&self) -> &Part {
        self.imp().dot.get().unwrap()
    }

    pub fn set_backdrop<W: IsA<gtk::Window>>(&self, texture: &gdk::Texture, window: &W) {
        self.imp().backdrop.replace(Some((texture.clone(), window.clone().upcast())));
        self.rows().queue_draw();
    }

    /// tilted, the rings and the choice lean downhill (see Droplet::set_tilt)
    pub fn set_tilt(&self, ux: f64, uy: f64) {
        let imp = self.imp();
        imp.up.set((ux, uy));
        let mut moved = imp.dot_skin.borrow_mut().set_lean(-ux, -uy);
        for m in imp.ring_skins.borrow_mut().iter_mut() {
            moved = m.set_lean(-ux, -uy) || moved;
        }
        if moved {
            imp.rings_moving.set(true);
            self.kick();
        }
        self.rows().queue_draw();
        self.dot().queue_draw();
    }

    /// the skins, for scripted states (screenshots, tests): the choice's and the rings'
    pub fn skins(&self) -> (std::cell::RefMut<'_, Membrane>, std::cell::RefMut<'_, Vec<Membrane>>) {
        (self.imp().dot_skin.borrow_mut(), self.imp().ring_skins.borrow_mut())
    }

    /// the choice held part way between rows (screenshots, tests): its position in rows and speed
    pub fn hold_blob(&self, at: f64, v: f64) {
        let mut b = self.imp().blob.borrow_mut();
        b.x = at;
        b.v = v;
        drop(b);
        self.dot().queue_draw();
    }

    fn row_at(&self, y: f64) -> Option<usize> {
        let i = ((y - HEAD) / ROW).floor();
        (i >= 0.0 && (i as usize) < self.imp().options.borrow().len()).then_some(i as usize)
    }

    pub fn select(&self, i: i64) {
        let imp = self.imp();
        let i = i.clamp(0, imp.options.borrow().len() as i64 - 1) as usize;
        imp.blob.borrow_mut().t = i as f64;
        if i != imp.selected.get() {
            imp.selected.set(i);
            self.emit_by_name::<()>("changed", &[&(i as i32)]);
        }
        self.kick();
    }

    fn on_stopped(&self) {
        if let Some(i) = self.imp().pressed.take() {
            self.imp().ring_skins.borrow_mut()[i].poke = None; // and it ripples back
            self.kick();
        }
    }

    fn kick(&self) {
        springy::kick(self, |r| &r.imp().ticker, |r, dt| {
            let imp = r.imp();
            let springs = springy::step_springs([&mut *imp.blob.borrow_mut()], dt);
            // the travelling droplet: pulled out along its path by its speed
            let pull = imp.blob.borrow().v * PULL_SPEED;
            let amount = pull.abs().min(PULL_MAX);
            let moving = {
                let mut d = imp.dot_skin.borrow_mut();
                d.poke = (amount > 0.015).then_some((if pull > 0.0 { PI / 2.0 } else { -PI / 2.0 }, -amount, 0.7, 0.0));
                let f = if amount > 0.015 { (pull * PULL_STRETCH).clamp(-12.0, 12.0) } else { 0.0 };
                d.ext = (0.0, f, 0.0);
                d.step(dt)
            };
            let mut rings = false;
            for m in imp.ring_skins.borrow_mut().iter_mut() {
                if m.poke.is_some() || m.step(dt) {
                    rings = true;
                }
            }
            imp.rings_moving.set(rings);
            r.dot().queue_draw();
            if rings {
                r.rows().queue_draw();
            }
            springs || moving || rings
        });
    }

    fn draw_rows(&self, p: &Part, s: &gtk::Snapshot) {
        let imp = self.imp();
        let w = self.width() as f64;
        let t = &imp.texts;
        t.text(s, p, 0.0, 2.0, &imp.heading.borrow().to_uppercase(), 14, true, "#FFFFFF", 0.0, 0.92, true, None);
        let r2 = RING / 2.0;
        let up = imp.up.get();
        let backdrop = imp.backdrop.borrow().clone();
        let skins = imp.ring_skins.borrow();
        for (i, (name, note)) in imp.options.borrow().iter().enumerate() {
            let cy = HEAD + i as f64 * ROW + ROW / 2.0;
            let m = 12.0;
            let bounds = rect(r2 - r2 - m, cy - r2 - m, RING + 2.0 * m, RING + 2.0 * m + 4.0);
            let (lx, ly) = physics::lean_shift(up, r2);
            // the wallpaper and the panel's glass
            let mut behind = water::wallpaper(p, backdrop.as_ref());
            if behind.back.is_some() {
                behind = behind.layer(Layer::Fill(rgba("#FFFFFF", Some(0.12))));
            }
            if !water::push_drop(s, p, &bounds, r2 + lx, cy + ly, r2, Some(&skins[i].o), up, &behind, RING_TINT, Some("#FFFFFF"), false) {
                let ring = rrect(0.0, cy - r2, RING, RING, r2);
                let c = rgba("#FFFFFF", Some(0.75));
                s.append_border(&ring, &[1.5; 4], &[c, c, c, c]);
            }
            let (_, nh) = t.size(p, name, 18, true);
            t.text(s, p, RING + 14.0, cy - nh as f64 / 2.0, name, 18, true, "#FFFFFF", 0.0, 1.0, true, None);
            let (_, th) = t.size(p, note, 15, false);
            t.text(s, p, w, cy - th as f64 / 2.0, note, 15, false, "#FFFFFF", 1.0, 0.88, true, None);
        }
    }

    fn draw_dot(&self, p: &Part, s: &gtk::Snapshot) {
        // the droplet that travels between the rings: the accent, see-through (no backdrop
        // given: the ring under it shows through by alpha), its skin pulled out along its path
        let imp = self.imp();
        let r2 = RING / 2.0;
        let cy = HEAD + ROW / 2.0 + imp.blob.borrow().x * ROW;
        let r = DOT;
        let m = 10.0 + r * 0.7;
        let bounds = rect(r2 - r - m, cy - r - m, 2.0 * (r + m), 2.0 * (r + m) + 4.0);
        let up = imp.up.get();
        let (lx, ly) = physics::lean_shift(up, r2); // with its ring
        let accent = imp.accent.borrow().clone();
        let o = imp.dot_skin.borrow().o;
        if !water::push_drop(s, p, &bounds, r2 + lx, cy + ly, r, Some(&o), up, &Behind::default(), DOT_TINT, Some(&accent), true) {
            let dot = rrect(r2 - r, cy - r, 2.0 * r, 2.0 * r, r);
            s.push_rounded_clip(&dot);
            s.append_color(&rgba(&accent, Some(0.8)), &rect(r2 - r, cy - r, 2.0 * r, 2.0 * r));
            s.pop();
        }
    }
}

impl Tilt for WaterRadio {
    fn set_tilt(&self, ux: f64, uy: f64) {
        WaterRadio::set_tilt(self, ux, uy);
    }

    fn settle(&self) {
        slosh::settle(&mut self.imp().dot_skin.borrow_mut());
        for m in self.imp().ring_skins.borrow_mut().iter_mut() {
            slosh::settle(m);
        }
    }
}
