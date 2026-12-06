//! The scroll bar (titan_water4.WaterScrollBar, water_scroll): grippable, in the TitanWater
//! glass: an upright vial (the VIAL shader) on the right edge, the page showing through its
//! light tint, its outline catching the light. It follows the scroll on a spring, squashes when
//! the scroll hits an end (the faster, the more), shows while scrolling and fades 0.9 s after.
//! Grip it (water_scroll's gesture) and it widens and drags the page, held in view.
//!
//! Not a target for input itself: the gesture is the scroller's, in the capture phase, so a
//! press elsewhere on the edge still reaches the page.

use gtk::{glib, graphene, prelude::*, subclass::prelude::*};
use std::{
    cell::{Cell, OnceCell, RefCell},
    time::Duration,
};

use crate::{
    gl::Behind,
    glass::{Vial, push_vial},
    physics::Spring,
    springy::{self, Ticker},
    water::{ACCENT, rect, rgba, rrect},
};

const W_REST: f64 = 8.0; // px; the widget is wide enough for both and the shadow
const W_HELD: f64 = 14.0;
const WIDTH: f64 = 24.0;

mod imp {
    use super::*;

    pub struct WaterScrollBar {
        pub adj: OnceCell<gtk::Adjustment>,
        pub accent: RefCell<String>,
        pub tint: Cell<f64>,
        pub top: RefCell<Spring>,
        pub sq: RefCell<Spring>,
        pub op: RefCell<Spring>,
        pub wide: RefCell<Spring>,
        pub h: Cell<f64>,
        pub end: Cell<i32>,
        pub from_bottom: Cell<bool>, // which end it hit: it squashes from there
        pub fade: RefCell<Option<glib::SourceId>>,
        pub gripped: Cell<Option<(f64, f64)>>, // the y the grip started, the value then
        pub ticker: Ticker,
    }

    impl Default for WaterScrollBar {
        fn default() -> Self {
            WaterScrollBar {
                adj: OnceCell::new(),
                accent: RefCell::new(ACCENT.into()),
                tint: Cell::new(0.35),
                top: RefCell::new(Spring::new(6.0, 380.0, 32.0, 0.05)),
                sq: RefCell::new(Spring::new(0.0, 300.0, 14.0, 0.001)),
                op: RefCell::new(Spring::new(0.0, 90.0, 19.0, 0.002)),
                wide: RefCell::new(Spring::new(W_REST, 400.0, 26.0, 0.02)),
                h: Cell::new(80.0),
                end: Cell::new(0),
                from_bottom: Cell::new(false),
                fade: RefCell::new(None),
                gripped: Cell::new(None),
                ticker: Ticker::default(),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for WaterScrollBar {
        const NAME: &'static str = "TitanWaterScrollBar";
        type Type = super::WaterScrollBar;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for WaterScrollBar {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_can_target(false);
            obj.set_halign(gtk::Align::End);
            obj.set_valign(gtk::Align::Fill);
        }

        fn dispose(&self) {
            if let Some(f) = self.fade.take() {
                f.remove();
            }
        }
    }

    impl WidgetImpl for WaterScrollBar {
        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            if orientation == gtk::Orientation::Horizontal { (WIDTH as i32, WIDTH as i32, -1, -1) } else { (0, 0, -1, -1) }
        }

        fn snapshot(&self, s: &gtk::Snapshot) {
            self.obj().draw(s);
        }
    }
}

glib::wrapper! {
    pub struct WaterScrollBar(ObjectSubclass<imp::WaterScrollBar>) @extends gtk::Widget;
}

impl WaterScrollBar {
    pub fn new(adjustment: &gtk::Adjustment, accent: &str, tint: f64) -> Self {
        let b: Self = glib::Object::new();
        let _ = b.imp().adj.set(adjustment.clone());
        b.imp().accent.replace(accent.into());
        b.imp().tint.set(tint);
        let w = b.downgrade();
        adjustment.connect_value_changed(move |a| {
            if let Some(b) = w.upgrade() {
                b.on_scroll(a);
            }
        });
        let w = b.downgrade();
        adjustment.connect_changed(move |a| {
            if let Some(b) = w.upgrade() {
                b.on_scroll(a);
            }
        });
        b
    }

    fn adj(&self) -> &gtk::Adjustment {
        self.imp().adj.get().unwrap()
    }

    pub fn is_gripped(&self) -> bool {
        self.imp().gripped.get().is_some()
    }

    /// the bar, in the widget: x (right-aligned), y, w, h
    fn bar_rect(&self) -> (f64, f64, f64, f64) {
        let imp = self.imp();
        let w = imp.wide.borrow().x;
        (WIDTH - 4.0 - w, imp.top.borrow().x, w, imp.h.get())
    }

    fn set_fade(&self, on: bool) {
        if let Some(f) = self.imp().fade.take() {
            f.remove();
        }
        if on {
            let w = self.downgrade();
            let id = glib::timeout_add_local_once(Duration::from_millis(900), move || {
                if let Some(b) = w.upgrade() {
                    b.imp().fade.replace(None);
                    if b.imp().gripped.get().is_none() {
                        b.imp().op.borrow_mut().t = 0.0;
                        b.kick();
                    }
                }
            });
            self.imp().fade.replace(Some(id));
        }
    }

    fn on_scroll(&self, adj: &gtk::Adjustment) {
        let imp = self.imp();
        let (page, upper, value) = (adj.page_size(), adj.upper(), adj.value());
        let track = self.height() as f64 - 12.0;
        if track <= 0.0 || upper <= 0.0 {
            return;
        }
        let mx = upper - page;
        let h = (track * page / upper).max(36.0);
        imp.h.set(h);
        imp.top.borrow_mut().t = 6.0 + if mx > 0.0 { (track - h) * value / mx } else { 0.0 };
        let end = if value <= 0.0 {
            -1
        } else if value >= mx - 1.0 {
            1
        } else {
            0
        };
        if end != 0 && end != imp.end.get() {
            let v = imp.top.borrow().v;
            imp.sq.borrow_mut().v -= (v.abs() / 120.0 + 1.0).min(5.0); // it hits the end
            imp.from_bottom.set(end > 0);
        }
        imp.end.set(end);
        imp.op.borrow_mut().t = if mx > 0.0 { 1.0 } else { 0.0 };
        self.set_fade(imp.gripped.get().is_none());
        self.kick();
    }

    /// a press at (x, y): true if it's on the bar, which then shows, widens and follows the
    /// finger. Faded out it still grips where it sits: an idle bar is invisible, and must still
    /// be grippable
    pub fn grip(&self, x: f64, y: f64) -> bool {
        let adj = self.adj();
        if adj.upper() <= adj.page_size() {
            return false;
        }
        let (bx, by, _, bh) = self.bar_rect();
        if !(bx - 8.0 <= x && x <= WIDTH && by - 8.0 <= y && y <= by + bh + 8.0) {
            return false;
        }
        let imp = self.imp();
        imp.gripped.set(Some((y, adj.value())));
        imp.wide.borrow_mut().t = W_HELD;
        imp.op.borrow_mut().t = 1.0;
        self.set_fade(false);
        self.kick();
        true
    }

    pub fn drag(&self, dy: f64) {
        let Some((_, v0)) = self.imp().gripped.get() else { return };
        let adj = self.adj();
        let track = self.height() as f64 - 12.0 - self.imp().h.get();
        let mx = adj.upper() - adj.page_size();
        if track > 0.0 {
            adj.set_value((v0 + dy * mx / track).clamp(0.0, mx.max(0.0)));
        }
    }

    pub fn release(&self) {
        self.imp().gripped.set(None);
        self.imp().wide.borrow_mut().t = W_REST;
        self.set_fade(true);
        self.kick();
    }

    /// hold it in a state, nothing moving (screenshots, tests): shown at opacity op, w px wide
    pub fn hold(&self, op: f64, w: f64) {
        self.imp().op.borrow_mut().snap(Some(op));
        self.imp().wide.borrow_mut().snap(Some(w));
        self.set_fade(false);
        self.queue_draw();
    }

    fn kick(&self) {
        springy::kick(self, |b| &b.imp().ticker, |b, dt| {
            let imp = b.imp();
            let moving = imp.gripped.get().is_some();
            let springs = springy::step_springs(
                [&mut *imp.top.borrow_mut(), &mut *imp.sq.borrow_mut(), &mut *imp.op.borrow_mut(), &mut *imp.wide.borrow_mut()],
                dt,
            );
            b.queue_draw();
            moving || springs
        });
    }

    fn draw(&self, s: &gtk::Snapshot) {
        let imp = self.imp();
        let op = imp.op.borrow().x.clamp(0.0, 1.0);
        if op <= 0.01 {
            return;
        }
        let (bx, mut top, w, mut h) = self.bar_rect();
        let k = (1.0 + imp.sq.borrow().x * 0.25).max(0.6); // squashed from the end it hit
        if imp.from_bottom.get() {
            top = top + h - h * k;
        }
        h *= k;
        let hh = self.height() as f64;
        s.push_opacity(op);
        // an upright vial: "left and right" are its top and bottom, its "middle line" x the
        // bar's centre, its "height" the bar's width; full and still (no liquid surface);
        // nothing behind given, so the page shows through by alpha
        let accent = imp.accent.borrow().clone();
        let v = Vial {
            tint: imp.tint.get(),
            rim: (w / 2.0).min(9.0),
            bend: (w * 0.4).min(7.0),
            accent: Some(&accent),
            upright: true,
            ..Vial::default()
        };
        if !push_vial(s, self, &rect(0.0, 0.0, WIDTH, hh), top, top + h, bx + w / 2.0, w, &Behind::default(), &v) {
            let bar = rrect(bx, top, w, h, w / 2.0);
            s.push_rounded_clip(&bar);
            s.append_color(&rgba("#FFFFFF", Some(0.6)), &rect(bx, top, w, h));
            s.pop();
        }
        s.pop();
    }
}

/// child in a kinetic scroller with the water scroll bar (on the right edge) instead of GTK's:
/// the overlay holding both, the scroller and the bar. The bar can be gripped: a press on it (a
/// capture gesture on the scroller, claimed only there) drags the page.
pub fn water_scroll<W: IsA<gtk::Widget>>(child: &W, accent: &str) -> (gtk::Overlay, gtk::ScrolledWindow, WaterScrollBar) {
    let sw = gtk::ScrolledWindow::new();
    sw.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    sw.set_kinetic_scrolling(true);
    sw.add_css_class("water-scroll");
    sw.set_child(Some(child));
    let over = gtk::Overlay::new();
    over.set_child(Some(&sw));
    let bar = WaterScrollBar::new(&sw.vadjustment(), accent, 0.35);
    bar.set_margin_end(1);
    over.add_overlay(&bar);
    let grip = gtk::GestureDrag::new();
    grip.set_propagation_phase(gtk::PropagationPhase::Capture);
    let (o, b) = (over.downgrade(), bar.downgrade());
    grip.connect_drag_begin(move |g, x, y| {
        let (Some(over), Some(bar)) = (o.upgrade(), b.upgrade()) else { return };
        match over.compute_point(&bar, &graphene::Point::new(x as f32, y as f32)) {
            Some(pt) if bar.grip(pt.x() as f64, pt.y() as f64) => g.set_state(gtk::EventSequenceState::Claimed),
            _ => g.set_state(gtk::EventSequenceState::Denied),
        };
    });
    let b = bar.downgrade();
    grip.connect_drag_update(move |_, _, dy| {
        if let Some(bar) = b.upgrade()
            && bar.is_gripped()
        {
            bar.drag(dy);
        }
    });
    let b = bar.downgrade();
    grip.connect_drag_end(move |_, _, _| {
        if let Some(bar) = b.upgrade()
            && bar.is_gripped()
        {
            bar.release();
        }
    });
    over.add_controller(grip);
    (over, sw, bar)
}
