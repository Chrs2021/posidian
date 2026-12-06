//! The checkbox (titan_water4.WaterCheck): a glass box that fills with lit liquid when checked
//! (the LIQUID shader, liquid.glsl; the level is a spring, overshooting a little), a wave on its
//! surface that grows with how fast it moves, and the check mark drawn as the liquid rises;
//! then the label and a hint. Click or Space toggles. Emits "toggled" (the new state).
//!
//! The wave slides while the level moves and for WAVE_LINGER s after, then stands still (the
//! board's slides forever; that would redraw the window every frame a checkbox is on screen).

use gtk::{glib, gsk, prelude::*, subclass::prelude::*};
use std::cell::{Cell, RefCell};

use crate::{
    assets::asset,
    physics::Spring,
    springy::{self, Ticker},
    text::Texts,
    gl::{self, Behind},
    water::{ACCENT, rect, rgba, rrect},
};

thread_local! {
    static LIQUID: RefCell<Option<gsk::GLShader>> = const { RefCell::new(None) };
}

pub fn liquid_shader() -> gsk::GLShader {
    LIQUID.with(|s| s.borrow_mut().get_or_insert_with(|| gsk::GLShader::from_bytes(&glib::Bytes::from_owned(asset("liquid.glsl").into_bytes()))).clone())
}

fn liquid_compiled<W: IsA<gtk::Widget>>(w: &W) -> bool {
    gl::available(w, &liquid_shader())
}

const BOX: f64 = 30.0;
const H: i32 = 54;
const WAVE_LINGER: f64 = 1.5;

mod imp {
    use super::*;
    use glib::subclass::Signal;
    use std::sync::OnceLock;

    pub struct WaterCheck {
        pub label: RefCell<String>,
        pub hint: RefCell<String>,
        pub active: Cell<bool>,
        pub accent: RefCell<String>,
        pub fill: RefCell<Spring>,
        pub phase: Cell<f64>,
        pub waving: Cell<f64>, // s of wave left after the level settles
        pub texts: Texts,
        pub ticker: Ticker,
    }

    impl Default for WaterCheck {
        fn default() -> Self {
            WaterCheck {
                label: RefCell::new(String::new()),
                hint: RefCell::new(String::new()),
                active: Cell::new(false),
                accent: RefCell::new(ACCENT.into()),
                fill: RefCell::new(Spring::new(0.0, 150.0, 11.0, 0.001)),
                phase: Cell::new(0.0),
                waving: Cell::new(0.0),
                texts: Texts::default(),
                ticker: Ticker::default(),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for WaterCheck {
        const NAME: &'static str = "TitanWaterCheck";
        type Type = super::WaterCheck;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for WaterCheck {
        fn signals() -> &'static [Signal] {
            static S: OnceLock<Vec<Signal>> = OnceLock::new();
            S.get_or_init(|| vec![Signal::builder("toggled").param_types([bool::static_type()]).build()])
        }

        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_focusable(true);
            let click = gtk::GestureClick::new();
            let w = obj.downgrade();
            click.connect_released(move |_, _, _, _| {
                if let Some(c) = w.upgrade() {
                    c.toggle();
                }
            });
            obj.add_controller(click);
            let keys = gtk::EventControllerKey::new();
            let w = obj.downgrade();
            keys.connect_key_pressed(move |_, keyval, _, _| {
                let Some(c) = w.upgrade() else { return glib::Propagation::Proceed };
                if matches!(keyval.name().as_deref(), Some("space" | "Return")) {
                    c.toggle();
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
            obj.add_controller(keys);
            // greyed out while it can't be changed
            obj.connect_sensitive_notify(|w| w.set_opacity(if w.is_sensitive() { 1.0 } else { 0.5 }));
        }
    }

    impl WidgetImpl for WaterCheck {
        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            if orientation == gtk::Orientation::Horizontal { (200, 400, -1, -1) } else { (H, H, -1, -1) }
        }

        fn snapshot(&self, s: &gtk::Snapshot) {
            self.obj().draw(s);
        }
    }
}

glib::wrapper! {
    pub struct WaterCheck(ObjectSubclass<imp::WaterCheck>) @extends gtk::Widget;
}

impl WaterCheck {
    pub fn new(label: &str, hint: &str, active: bool) -> Self {
        let c: Self = glib::Object::new();
        let imp = c.imp();
        imp.label.replace(label.into());
        imp.hint.replace(hint.into());
        imp.active.set(active);
        imp.fill.borrow_mut().snap(Some(if active { 1.0 } else { 0.0 }));
        c
    }

    pub fn with_accent(self, accent: &str) -> Self {
        self.imp().accent.replace(accent.into());
        self
    }

    /// set it from the app (no "toggled"): the liquid rises or drains
    pub fn set_active(&self, on: bool) {
        if on != self.imp().active.get() {
            self.imp().active.set(on);
            self.imp().fill.borrow_mut().t = if on { 1.0 } else { 0.0 };
            self.kick();
        }
    }

    pub fn is_active(&self) -> bool {
        self.imp().active.get()
    }

    pub fn toggle(&self) {
        self.grab_focus();
        let on = !self.imp().active.get();
        self.imp().active.set(on);
        self.imp().fill.borrow_mut().t = if on { 1.0 } else { 0.0 };
        self.emit_by_name::<()>("toggled", &[&on]);
        self.kick();
    }

    /// hold it in a state, nothing moving (screenshots, tests): the level, its speed (the
    /// wave's height follows it) and the wave's phase
    pub fn hold(&self, fill: f64, v: f64, phase: f64) {
        let mut f = self.imp().fill.borrow_mut();
        f.x = fill;
        f.v = v;
        drop(f);
        self.imp().phase.set(phase);
        self.queue_draw();
    }

    pub fn connect_toggled<F: Fn(&Self, bool) + 'static>(&self, f: F) -> glib::SignalHandlerId {
        self.connect_local("toggled", false, move |v| {
            f(&v[0].get::<Self>().unwrap(), v[1].get::<bool>().unwrap());
            None
        })
    }

    fn kick(&self) {
        springy::kick(self, |c| &c.imp().ticker, |c, dt| {
            let imp = c.imp();
            let mut moving = springy::step_springs([&mut *imp.fill.borrow_mut()], dt);
            imp.phase.set((imp.phase.get() + dt * 30.0 / 0.7) % 30.0);
            if !imp.fill.borrow().resting() {
                imp.waving.set(WAVE_LINGER);
            } else {
                imp.waving.set((imp.waving.get() - dt).max(0.0));
            }
            if imp.waving.get() > 0.0 {
                moving = true;
            }
            c.queue_draw();
            moving
        });
    }

    fn draw(&self, s: &gtk::Snapshot) {
        let imp = self.imp();
        let (bx, by) = (1.5, (H as f64 - BOX) / 2.0);
        let bx_ = rrect(bx, by, BOX, BOX, 10.0);
        let (fx, fv) = {
            let f = imp.fill.borrow();
            (f.x, f.v)
        };
        let level = fx.clamp(0.0, 1.15);
        let drawn = ((fx - 0.35) / 0.5).clamp(0.0, 1.0);
        s.append_outset_shadow(&bx_, &rgba("#000000", Some(0.2)), 0.0, 3.0, 0.0, 6.0);
        s.push_rounded_clip(&bx_);
        s.append_color(&rgba("#FFFFFF", Some(0.10)), &rect(bx, by, BOX, BOX));
        let accent = imp.accent.borrow().clone();
        if liquid_compiled(self) {
            let acc = rgba(&accent, None);
            let a = [
                BOX as f32,
                BOX as f32,
                (BOX * (1.0 - level)) as f32,
                (0.25 + fv.abs() * 0.35).min(1.4) as f32,
                imp.phase.get() as f32,
                acc.red(),
                acc.green(),
                acc.blue(),
                drawn as f32,
                0.0,
                0.0,
                0.0,
            ];
            gl::push(s, self, &liquid_shader(), &rect(bx, by, BOX, BOX), &a, &Behind::default());
        } else {
            s.append_color(&rgba(&accent, None), &rect(bx, by + BOX * (1.0 - level), BOX, BOX * level));
        }
        s.pop();
        s.append_inset_shadow(&bx_, &rgba("#000000", Some(0.25)), 0.0, 2.0, 0.0, 4.0);
        let c = rgba("#FFFFFF", Some(0.75));
        s.append_border(&bx_, &[1.5; 4], &[c, c, c, c]);
        let x = BOX + 3.0 + 14.0;
        let (label, hint) = (imp.label.borrow().clone(), imp.hint.borrow().clone());
        let (_, lh) = imp.texts.size(self, &label, 18, true);
        let lh = lh as f64;
        let t = &imp.texts;
        if !hint.is_empty() {
            let (_, hh) = t.size(self, &hint, 14, false);
            let y = (H as f64 - lh - hh as f64) / 2.0;
            t.text(s, self, x, y, &label, 18, true, "#FFFFFF", 0.0, 1.0, true, None);
            t.text(s, self, x, y + lh, &hint, 14, false, "#FFFFFF", 0.0, 0.88, true, None);
        } else {
            t.text(s, self, x, (H as f64 - lh) / 2.0, &label, 18, true, "#FFFFFF", 0.0, 1.0, true, None);
        }
    }
}
