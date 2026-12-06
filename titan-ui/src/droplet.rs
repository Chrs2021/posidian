//! The droplet button (titan_water4.Droplet): size x size (SIZE, the board's), the drop's radius
//! (R), an icon floating in it; emits "clicked" on a tap that didn't slide off. A press toward
//! the rim dents it there, toward the middle pushes it down; let go, it ripples back.

use gtk::{gdk, glib, graphene, prelude::*, subclass::prelude::*};
use std::cell::{Cell, RefCell};

use crate::{
    paint,
    physics::{self, MARGIN, Membrane, N, R, SIZE},
    slosh::{self, Tilt},
    water,
};

mod imp {
    use super::*;
    use glib::subclass::Signal;
    use std::sync::OnceLock;

    pub struct Droplet {
        pub size: Cell<f64>,
        pub radius: Cell<f64>,
        pub margin: Cell<f64>,
        pub look: RefCell<(f64, Option<String>, bool)>,
        pub mem: RefCell<Membrane>,
        pub icon: RefCell<Option<(gdk::Texture, i32)>>,
        pub icon_px: Cell<i32>,
        pub backdrop: RefCell<Option<(gdk::Texture, gtk::Window)>>,
        pub up: Cell<(f64, f64)>,
        pub press: Cell<Option<(f64, f64)>>,
        pub tick: RefCell<Option<gtk::TickCallbackId>>,
        pub last: Cell<Option<f64>>,
    }

    impl Default for Droplet {
        fn default() -> Self {
            Droplet {
                size: Cell::new(SIZE),
                radius: Cell::new(R),
                margin: Cell::new(MARGIN),
                look: RefCell::new((0.35, None, false)),
                mem: RefCell::new(Membrane::default()),
                icon: RefCell::new(None),
                icon_px: Cell::new(44),
                backdrop: RefCell::new(None),
                up: Cell::new((0.0, 0.0)),
                press: Cell::new(None),
                tick: RefCell::new(None),
                last: Cell::new(None),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Droplet {
        const NAME: &'static str = "TitanDroplet";
        type Type = super::Droplet;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for Droplet {
        fn signals() -> &'static [Signal] {
            static S: OnceLock<Vec<Signal>> = OnceLock::new();
            S.get_or_init(|| vec![Signal::builder("clicked").build()])
        }

        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_overflow(gtk::Overflow::Visible);
            let drag = gtk::GestureDrag::new();
            let w = obj.downgrade();
            drag.connect_drag_begin(move |_, x, y| {
                if let Some(d) = w.upgrade() {
                    d.imp().press.set(Some((x, y)));
                    let n = d.imp().size.get();
                    d.poke(x - n / 2.0, y - n / 2.0);
                }
            });
            let w = obj.downgrade();
            drag.connect_drag_update(move |_, dx, dy| {
                let Some(d) = w.upgrade() else { return };
                let Some((px, py)) = d.imp().press.get() else { return };
                let (x, y) = (px + dx, py + dy);
                let n = d.imp().size.get();
                if !(-12.0 <= x && x <= n + 12.0 && -12.0 <= y && y <= n + 12.0) {
                    d.imp().press.set(None); // slid off: let go, and the press opens nothing
                    d.release();
                    return;
                }
                d.poke(x - n / 2.0, y - n / 2.0);
            });
            let w = obj.downgrade();
            drag.connect_drag_end(move |_, _, _| {
                let Some(d) = w.upgrade() else { return };
                if d.imp().press.take().is_some() {
                    d.release();
                    d.emit_by_name::<()>("clicked", &[]);
                }
            });
            obj.add_controller(drag);
            // realized in a window with a wallpaper: that's what it refracts
            obj.connect_realize(|d| {
                if d.imp().backdrop.borrow().is_none()
                    && let Some(bd) = water::window_backdrop(d)
                {
                    d.imp().backdrop.replace(Some(bd));
                }
            });
            slosh::adopt_on_realize(&*obj);
            water::follow_position(&*obj);
        }
    }

    impl WidgetImpl for Droplet {
        fn measure(&self, _o: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            let s = self.size.get() as i32;
            (s, s, -1, -1)
        }

        fn snapshot(&self, s: &gtk::Snapshot) {
            let obj = self.obj();
            let mem = self.mem.borrow();
            let o = &mem.o;
            let (c, r, m) = (self.size.get() / 2.0, self.radius.get(), self.margin.get());
            let up = self.up.get();
            let (lx, ly) = physics::lean_shift(up, r);
            let full = self.size.get() + 2.0 * m;
            let bounds = water::rect(-m, -m, full, full);
            let (tint, accent, dyed) = self.look.borrow().clone();
            let backdrop = self.backdrop.borrow().clone();
            let drawn = water::push_drop(
                s,
                &*obj,
                &bounds,
                c + lx,
                c + ly,
                r,
                Some(o),
                up,
                &water::wallpaper_and_glass(&*obj, backdrop.as_ref()),
                tint,
                accent.as_deref(),
                dyed,
            );
            if !drawn {
                s.push_rounded_clip(&water::rrect(c - r, c - r, 2.0 * r, 2.0 * r, r));
                s.append_color(&water::rgba("#FFFFFF", Some(0.18)), &water::rect(c - r, c - r, 2.0 * r, 2.0 * r));
                s.pop();
            }
            // the icon floats: it drifts away from a dent (and down a lean) and squeezes a little
            let mean = o.iter().sum::<f64>() / N as f64;
            let z = (mean / 0.14).clamp(0.0, 1.0);
            let (mut sx, mut sy, mut abs) = (0.0, 0.0, 0.0);
            for (k, v) in o.iter().enumerate() {
                let a = k as f64 * (2.0 * std::f64::consts::PI / N as f64);
                sx += v * a.cos();
                sy += v * a.sin();
                abs += v.abs();
            }
            let iscale = (1.0 - abs / N as f64 * 0.6) * (1.0 - 0.12 * z);
            if let Some((tex, isize)) = self.icon.borrow().as_ref() {
                s.save();
                let drift = 2.2 * r / R;
                s.translate(&graphene::Point::new((c + lx + sx * drift) as f32, (c + ly + sy * drift) as f32));
                s.scale(iscale as f32, iscale as f32);
                let h = *isize as f64 / 2.0;
                s.append_texture(tex, &water::rect(-h, -h, 2.0 * h, 2.0 * h));
                s.restore();
            }
        }
    }
}

glib::wrapper! {
    pub struct Droplet(ObjectSubclass<imp::Droplet>) @extends gtk::Widget;
}

impl Droplet {
    /// as titan_water4.Droplet(icon_d, tension, size, radius, icon_size, stroke, tint, accent, dyed)
    #[allow(clippy::too_many_arguments)]
    pub fn with(icon_d: &str, tension: f64, size: f64, radius: f64, icon_size: i32, stroke: f64, tint: f64, accent: Option<&str>, dyed: bool) -> Self {
        let d: Self = glib::Object::new();
        let imp = d.imp();
        imp.size.set(size);
        imp.radius.set(radius);
        imp.margin.set(if radius >= R { MARGIN } else { 14f64.max((radius * 0.6 + 6.0).trunc()) });
        imp.mem.replace(Membrane::new(tension, (physics::CLAMP_IN, physics::CLAMP_OUT)));
        imp.look.replace((tint, accent.map(str::to_string), dyed));
        imp.icon_px.set(icon_size);
        imp.icon.replace(Some(paint::icon_texture(icon_d, icon_size, stroke, "#FFFFFF", true)));
        d
    }

    /// the board's droplet: SIZE, R, a 44 px icon
    pub fn new(icon_d: &str) -> Self {
        Self::with(icon_d, 0.5, SIZE, R, 44, 2.0, 0.35, None, false)
    }

    /// a new icon (a 24-unit stroke path), icon_size px (None: the one it was made with)
    pub fn set_icon(&self, icon_d: &str, icon_size: Option<i32>, stroke: f64) {
        let imp = self.imp();
        let px = icon_size.unwrap_or(imp.icon_px.get());
        imp.icon.replace(Some(paint::icon_texture(icon_d, px, stroke, "#FFFFFF", true)));
        self.queue_draw();
    }

    pub fn connect_clicked<F: Fn(&Self) + 'static>(&self, f: F) -> glib::SignalHandlerId {
        self.connect_local("clicked", false, move |v| {
            f(&v[0].get::<Self>().unwrap());
            None
        })
    }

    pub fn set_backdrop<W: IsA<gtk::Window>>(&self, texture: &gdk::Texture, window: &W) {
        self.imp().backdrop.replace(Some((texture.clone(), window.clone().upcast())));
        self.queue_draw();
    }

    /// tilted, it leans downhill: the skin springs (and jiggles) into the lean
    pub fn set_tilt(&self, ux: f64, uy: f64) {
        self.imp().up.set((ux, uy));
        if self.imp().mem.borrow_mut().set_lean(-ux, -uy) {
            self.kick();
        }
        self.queue_draw();
    }

    /// lean as tilted, already settled there (no animation: screenshots, tests; as
    /// titan_water4.Slosh does with TITAN_WATER_TILT)
    pub fn set_tilt_held(&self, ux: f64, uy: f64) {
        self.imp().up.set((ux, uy));
        let mut m = self.imp().mem.borrow_mut();
        m.set_lean(-ux, -uy);
        m.o = m.rest;
        drop(m);
        self.queue_draw();
    }

    /// the skin, for scripted states (screenshots, tests)
    pub fn membrane(&self) -> std::cell::RefMut<'_, Membrane> {
        self.imp().mem.borrow_mut()
    }

    pub fn poke(&self, x: f64, y: f64) {
        let r = self.imp().radius.get();
        self.imp().mem.borrow_mut().poke_at(x, y, r);
        self.kick();
    }

    pub fn release(&self) {
        self.imp().mem.borrow_mut().poke = None;
        self.kick();
    }

    /// a key press: a quick push in the middle
    pub fn splash(&self) {
        self.poke(0.0, 0.0);
        let w = self.downgrade();
        glib::timeout_add_local_once(std::time::Duration::from_millis(160), move || {
            if let Some(d) = w.upgrade() {
                d.release();
            }
        });
    }

    pub fn kick(&self) {
        if self.imp().tick.borrow().is_some() {
            return;
        }
        self.imp().last.set(None);
        let id = self.add_tick_callback(|d, clock| {
            let t = clock.frame_time() as f64 / 1e6;
            let dt = match d.imp().last.get() {
                None => 0.016,
                Some(l) => (t - l).min(0.033),
            };
            d.imp().last.set(Some(t));
            let active = d.imp().mem.borrow_mut().step(dt);
            d.queue_draw();
            if active {
                glib::ControlFlow::Continue
            } else {
                d.imp().tick.replace(None);
                glib::ControlFlow::Break
            }
        });
        self.imp().tick.replace(Some(id));
    }
}

impl Tilt for Droplet {
    fn set_tilt(&self, ux: f64, uy: f64) {
        Droplet::set_tilt(self, ux, uy);
    }

    fn settle(&self) {
        slosh::settle(&mut self.membrane());
    }

    fn feel(&self, f: (f64, f64, f64)) {
        self.membrane().ext = f;
        if f != (0.0, 0.0, 0.0) {
            self.kick();
        }
    }
}
