//! The glass button (titan_water4.GlassButton, push_vial): a capsule vial of clear liquid (the
//! VIAL shader, vial.glsl), the window's wallpaper showing through under a light tint and
//! bending in its outline, a label and/or an icon on it. Pressed, the finger pushes the liquid
//! down: the vial squashes a little, the surface shows and sloshes, and let go it fills back
//! with a ripple. Leans its liquid with the phone's tilt while the surface shows.

use gtk::{gdk, glib, graphene, gsk, prelude::*, subclass::prelude::*};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
};

use crate::{
    assets::asset,
    paint,
    physics::{self, Spring},
    slosh::{self, Tilt},
    springy::{self, Ticker},
    text::{INK, Texts},
    gl::{self, Behind},
    water::{self, ACCENT, rect, rgba, rrect},
};

thread_local! {
    static VIAL: RefCell<Option<gsk::GLShader>> = const { RefCell::new(None) };
}

pub fn vial_shader() -> gsk::GLShader {
    VIAL.with(|s| s.borrow_mut().get_or_insert_with(|| gsk::GLShader::from_bytes(&glib::Bytes::from_owned(asset("vial.glsl").into_bytes()))).clone())
}

/// How a vial looks (push_vial's keywords): tint the opacity of the light tint over the view;
/// rim px of outline that bends it, bend px at the very edge; fill (0..1) of clear liquid, its
/// surface sloped and waving (phase, amp px); neck pinches the middle; accent the colour (the
/// board's by default); upright: a scroll bar's (x and y swap).
#[derive(Clone, Debug)]
pub struct Vial<'a> {
    pub tint: f64,
    pub rim: f64,
    pub bend: f64,
    pub fill: f64,
    pub slope: f64,
    pub phase: f64,
    pub amp: f64,
    pub neck: f64,
    pub accent: Option<&'a str>,
    pub upright: bool,
}

impl Default for Vial<'_> {
    fn default() -> Self {
        Vial { tint: 0.35, rim: 9.0, bend: 7.0, fill: 1.0, slope: 0.0, phase: 0.0, amp: 0.0, neck: 0.0, accent: None, upright: false }
    }
}

/// Draw a glass vial: a capsule from x left to right, its middle at y cy, h tall, in the
/// widget's coordinates; child draws what shows through it (the window's wallpaper: nothing
/// drawn, see-through by alpha). False without the shader.
#[allow(clippy::too_many_arguments)]
pub fn push_vial<W: IsA<gtk::Widget>>(
    s: &gtk::Snapshot,
    widget: &W,
    bounds: &graphene::Rect,
    left: f64,
    right: f64,
    cy: f64,
    h: f64,
    behind: &Behind,
    v: &Vial,
) -> bool {
    if !gl::available(widget, &vial_shader()) {
        return false;
    }
    let acc = rgba(v.accent.unwrap_or(ACCENT), None);
    let (ox, oy) = (bounds.x() as f64, bounds.y() as f64);
    let a = [
        (left - ox) as f32,
        (right - ox) as f32,
        (cy - oy) as f32,
        h as f32,
        v.neck as f32,
        acc.red(),
        acc.green(),
        acc.blue(),
        v.fill as f32,
        v.slope as f32,
        v.phase as f32,
        v.amp as f32,
        v.tint as f32,
        v.rim as f32,
        v.bend as f32,
        if v.upright { 1.0 } else { 0.0 },
    ];
    gl::push(s, widget, &vial_shader(), bounds, &a, behind)
}

const PAD: f64 = 20.0;
const GAP: f64 = 8.0;

/// the kinds: tint, colour ("" clear, "suggested" the action to take, "destructive", "lit" bright
/// water and dark text: a toggle that's on)
fn tint_of(kind: &str) -> (f64, Option<&'static str>) {
    match kind {
        "suggested" => (0.82, Some("#FFD24A")),
        "destructive" => (0.62, Some("#FF5A6E")),
        "lit" => (0.86, None),
        _ => (0.18, None),
    }
}

#[derive(Clone)]
enum Icon {
    Path(gdk::Texture, i32),
    Theme(gtk::IconPaintable),
}

mod imp {
    use super::*;
    use glib::subclass::Signal;
    use std::sync::OnceLock;

    pub struct GlassButton {
        pub label: RefCell<Option<String>>,
        pub icon_d: RefCell<Option<String>>,
        pub icon_name: RefCell<Option<String>>,
        pub height: Cell<i32>,
        pub kind: RefCell<String>,
        pub size: Cell<i32>,
        /// the icon's size, px (a path icon's; 22, the design's)
        pub icon_px: Cell<i32>,
        pub toggle: Cell<bool>,
        pub active: Cell<bool>,
        pub sq: RefCell<Spring>,
        pub fill: RefCell<Spring>,
        pub wave: RefCell<Spring>,
        pub phase: Cell<f64>,
        pub pressed: Cell<Option<(f64, f64)>>,
        pub backdrop: RefCell<Option<(gdk::Texture, gtk::Window)>>,
        pub up: Cell<(f64, f64)>,
        pub(super) icons: RefCell<HashMap<bool, Icon>>,
        pub texts: Texts,
        pub ticker: Ticker,
    }

    impl Default for GlassButton {
        fn default() -> Self {
            GlassButton {
                label: RefCell::new(None),
                icon_d: RefCell::new(None),
                icon_name: RefCell::new(None),
                height: Cell::new(52),
                kind: RefCell::new(String::new()),
                size: Cell::new(18),
                icon_px: Cell::new(22),
                toggle: Cell::new(false),
                active: Cell::new(false),
                sq: RefCell::new(Spring::new(0.0, 420.0, 22.0, 0.002)), // the squash while held
                fill: RefCell::new(Spring::new(1.0, 160.0, 9.0, 0.002)), // the liquid, pushed down
                wave: RefCell::new(Spring::new(0.0, 60.0, 4.0, 0.05)),  // the ripple's height, px
                phase: Cell::new(0.0),
                pressed: Cell::new(None),
                backdrop: RefCell::new(None),
                up: Cell::new((0.0, 0.0)),
                icons: RefCell::new(HashMap::new()),
                texts: Texts::default(),
                ticker: Ticker::default(),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for GlassButton {
        const NAME: &'static str = "TitanGlassButton";
        type Type = super::GlassButton;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for GlassButton {
        fn signals() -> &'static [Signal] {
            static S: OnceLock<Vec<Signal>> = OnceLock::new();
            S.get_or_init(|| {
                vec![Signal::builder("clicked").build(), Signal::builder("toggled").param_types([bool::static_type()]).build()]
            })
        }

        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_focusable(true);
            obj.set_overflow(gtk::Overflow::Visible);
            let drag = gtk::GestureDrag::new();
            let w = obj.downgrade();
            drag.connect_drag_begin(move |g, x, y| {
                let Some(b) = w.upgrade() else { return };
                if !b.is_sensitive() {
                    g.set_state(gtk::EventSequenceState::Denied);
                    return;
                }
                let imp = b.imp();
                imp.pressed.set(Some((x, y)));
                imp.sq.borrow_mut().t = 1.0;
                imp.fill.borrow_mut().t = 0.72;
                imp.wave.borrow_mut().v += 30.0;
                b.kick();
            });
            let w = obj.downgrade();
            drag.connect_drag_update(move |_, dx, dy| {
                let Some(b) = w.upgrade() else { return };
                let Some((px, py)) = b.imp().pressed.get() else { return };
                let (x, y) = (px + dx, py + dy);
                let (bw, bh) = (b.width() as f64, WidgetExt::height(&b) as f64);
                if !(-16.0 <= x && x <= bw + 16.0 && -16.0 <= y && y <= bh + 16.0) {
                    b.imp().pressed.set(None); // slid off: nothing happens
                    b.let_go();
                }
            });
            let w = obj.downgrade();
            drag.connect_drag_end(move |_, _, _| {
                let Some(b) = w.upgrade() else { return };
                if b.imp().pressed.take().is_some() {
                    b.let_go();
                    b.activate_button();
                }
            });
            obj.add_controller(drag);
            let keys = gtk::EventControllerKey::new();
            let w = obj.downgrade();
            keys.connect_key_pressed(move |_, keyval, _, _| {
                let Some(b) = w.upgrade() else { return glib::Propagation::Proceed };
                let name = keyval.name().map(|n| n.to_string()).unwrap_or_default();
                if matches!(name.as_str(), "space" | "Return" | "KP_Enter") {
                    b.imp().sq.borrow_mut().v += 6.0;
                    b.imp().wave.borrow_mut().v += 60.0;
                    b.kick();
                    b.activate_button();
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
            obj.add_controller(keys);
            obj.connect_realize(|b| {
                if b.imp().backdrop.borrow().is_none()
                    && let Some(bd) = water::window_backdrop(b)
                {
                    b.imp().backdrop.replace(Some(bd));
                }
            });
            slosh::adopt_on_realize(&*obj);
            water::follow_position(&*obj);
        }
    }

    impl WidgetImpl for GlassButton {
        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            let h = self.height.get();
            if orientation == gtk::Orientation::Horizontal && self.label.borrow().is_some() {
                let c = self.obj().content();
                let n = (c.width + 2.0 * PAD) as i32;
                // squeezed, the label ends in an ellipsis
                return (n.min((h as f64 * 1.6) as i32), n, -1, -1);
            }
            (h, h, -1, -1) // an icon alone: round
        }

        fn snapshot(&self, s: &gtk::Snapshot) {
            self.obj().draw(s);
        }
    }
}

glib::wrapper! {
    pub struct GlassButton(ObjectSubclass<imp::GlassButton>) @extends gtk::Widget;
}

/// what's on the button: the icon and its size, the label's size, the content's width
struct Content {
    icon: Option<Icon>,
    isz: Option<f64>,
    tw: f64,
    th: f64,
    width: f64,
}

impl GlassButton {
    /// a button with a label (or none: then give it an icon); 52 px tall, clear
    pub fn new(label: Option<&str>) -> Self {
        let b: Self = glib::Object::new();
        b.imp().label.replace(label.map(str::to_string));
        b
    }

    /// an icon: a 24-unit stroke path (assets::icon)
    pub fn with_icon(self, d: &str) -> Self {
        self.set_icon(Some(d));
        self
    }

    /// a theme icon instead
    pub fn with_icon_name(self, name: &str) -> Self {
        self.imp().icon_name.replace(Some(name.to_string()));
        self.imp().icons.borrow_mut().clear();
        self
    }

    /// the icon drawn at px (22 by default): bigger for finger-sized toolbars
    pub fn with_icon_px(self, px: i32) -> Self {
        self.imp().icon_px.set(px);
        self.imp().icons.borrow_mut().clear();
        self.queue_resize();
        self
    }

    /// px tall: the design's 46 in a header, 52 in a page
    pub fn with_height(self, h: i32) -> Self {
        self.imp().height.set(h);
        self.queue_resize();
        self
    }

    /// the label's size, px
    pub fn with_text_size(self, px: i32) -> Self {
        self.imp().size.set(px);
        self.queue_resize();
        self
    }

    pub fn with_kind(self, kind: &str) -> Self {
        self.set_kind(kind);
        self
    }

    /// a toggle button (active, "toggled")
    pub fn with_toggle(self, active: bool) -> Self {
        self.imp().toggle.set(true);
        self.imp().active.set(active);
        self
    }

    pub fn set_label(&self, label: Option<&str>) {
        let label = label.map(str::to_string);
        if *self.imp().label.borrow() != label {
            self.imp().label.replace(label);
            self.queue_resize();
        }
    }

    pub fn set_kind(&self, kind: &str) {
        if *self.imp().kind.borrow() != kind {
            self.imp().kind.replace(kind.to_string());
            self.queue_draw();
        }
    }

    pub fn set_icon(&self, d: Option<&str>) {
        let d = d.map(str::to_string);
        if *self.imp().icon_d.borrow() != d {
            self.imp().icon_d.replace(d);
            self.imp().icons.borrow_mut().clear();
            self.queue_draw();
        }
    }

    pub fn set_active(&self, on: bool) {
        if on != self.imp().active.get() {
            self.imp().active.set(on);
            self.queue_draw();
            self.emit_by_name::<()>("toggled", &[&on]);
        }
    }

    pub fn is_active(&self) -> bool {
        self.imp().active.get()
    }

    pub fn connect_clicked<F: Fn(&Self) + 'static>(&self, f: F) -> glib::SignalHandlerId {
        self.connect_local("clicked", false, move |v| {
            f(&v[0].get::<Self>().unwrap());
            None
        })
    }

    pub fn connect_toggled<F: Fn(&Self, bool) + 'static>(&self, f: F) -> glib::SignalHandlerId {
        self.connect_local("toggled", false, move |v| {
            f(&v[0].get::<Self>().unwrap(), v[1].get::<bool>().unwrap());
            None
        })
    }

    pub fn set_backdrop<W: IsA<gtk::Window>>(&self, texture: &gdk::Texture, window: &W) {
        self.imp().backdrop.replace(Some((texture.clone(), window.clone().upcast())));
        self.queue_draw();
    }

    pub fn set_tilt(&self, ux: f64, uy: f64) {
        self.imp().up.set((ux, uy));
        if !self.imp().fill.borrow().resting() {
            self.queue_draw();
        }
    }

    /// hold it in a state, nothing moving (screenshots, tests): the squash (0..1), how full,
    /// the ripple's height (px) and phase
    pub fn hold(&self, sq: f64, fill: f64, wave: f64, phase: f64) {
        let imp = self.imp();
        imp.sq.borrow_mut().x = sq;
        imp.fill.borrow_mut().x = fill;
        imp.wave.borrow_mut().x = wave;
        imp.phase.set(phase);
        self.queue_draw();
    }

    /// (kind, tint, colour)
    fn look(&self) -> (String, f64, Option<&'static str>) {
        let imp = self.imp();
        let kind = if imp.toggle.get() && imp.active.get() { "lit".to_string() } else { imp.kind.borrow().clone() };
        let (tint, colour) = tint_of(&kind);
        (kind, tint, colour)
    }

    fn content(&self) -> Content {
        let imp = self.imp();
        let (mut icon, mut isz) = (None, None);
        if imp.icon_d.borrow().is_some() || imp.icon_name.borrow().is_some() {
            let dark = self.look().1 > 0.5;
            let mut icons = imp.icons.borrow_mut();
            if let Some(i) = icons.get(&dark) {
                icon = Some(i.clone());
            } else if let Some(d) = imp.icon_d.borrow().as_deref() {
                let (tex, full) = paint::icon_texture(d, imp.icon_px.get(), 2.2, if dark { INK } else { "#FFFFFF" }, !dark);
                let i = Icon::Path(tex, full);
                icons.insert(dark, i.clone());
                icon = Some(i);
            }
            isz = Some(if imp.icon_d.borrow().is_some() { imp.icon_px.get() as f64 } else { 22.0 });
        }
        let (mut tw, mut th) = (0.0, 0.0);
        let label = imp.label.borrow();
        if let Some(l) = label.as_deref() {
            let (w, h) = imp.texts.size(self, l, imp.size.get(), true);
            (tw, th) = (w as f64, h as f64);
        }
        let width = isz.unwrap_or(0.0) + tw + if isz.is_some() && label.is_some() { GAP } else { 0.0 };
        Content { icon, isz, tw, th, width }
    }

    fn kick(&self) {
        springy::kick(self, |b| &b.imp().ticker, |b, dt| {
            let imp = b.imp();
            let mut moving = imp.pressed.get().is_some();
            let (mut sq, mut fill, mut wave) = (imp.sq.borrow_mut(), imp.fill.borrow_mut(), imp.wave.borrow_mut());
            if springy::step_springs([&mut *sq, &mut *fill, &mut *wave], dt) {
                moving = true;
            }
            imp.phase.set(imp.phase.get() + dt * 70.0); // the ripple runs along the surface
            b.queue_draw();
            moving
        });
    }

    fn let_go(&self) {
        let imp = self.imp();
        imp.sq.borrow_mut().t = 0.0;
        imp.fill.borrow_mut().t = 1.0;
        imp.wave.borrow_mut().v += 60.0; // it fills back with a ripple
        self.kick();
    }

    /// what a tap does: a toggle flips, then "clicked" (a key's shortcut, as Space on it does)
    pub fn activate_button(&self) {
        if self.imp().toggle.get() {
            self.set_active(!self.imp().active.get());
        }
        self.emit_by_name::<()>("clicked", &[]);
    }

    fn draw(&self, s: &gtk::Snapshot) {
        let imp = self.imp();
        let (ww, hh) = (self.width() as f64, WidgetExt::height(self) as f64);
        let (_kind, tint, colour) = self.look();
        let sq = imp.sq.borrow().x;
        let height = imp.height.get() as f64;
        let h = (height - 2.0) * (1.0 - 0.10 * sq);
        let w = ww * (1.0 + 0.03 * sq);
        let up = imp.up.get();
        let (lx, ly) = physics::lean_shift(up, h / 2.0);
        // a capsule leans less than a drop
        let (cx, cy) = (ww / 2.0 + lx * 0.4, hh / 2.0 + ly * 0.4);
        let bounds = rect(-12.0, -10.0, ww + 24.0, hh + 34.0);
        let k = (h / 46.0).max(0.5);
        let fill = imp.fill.borrow().x.min(1.0);
        let slope = if fill < 0.995 { -up.0 * 0.5 } else { 0.0 };
        let backdrop = imp.backdrop.borrow().clone();
        let v = Vial {
            tint,
            rim: 6.0 * k,
            bend: 5.0 * k,
            fill,
            slope,
            phase: imp.phase.get(),
            amp: imp.wave.borrow().x.abs() * 0.6,
            accent: colour,
            ..Vial::default()
        };
        let ok = push_vial(s, self, &bounds, cx - w / 2.0, cx + w / 2.0, cy, h, &water::wallpaper_and_glass(self, backdrop.as_ref()), &v);
        if !ok {
            let pill = rrect(cx - w / 2.0, cy - h / 2.0, w, h, h / 2.0);
            s.push_rounded_clip(&pill);
            s.append_color(&rgba(colour.unwrap_or("#FFFFFF"), Some(tint as f32)), &rect(cx - w / 2.0, cy - h / 2.0, w, h));
            s.pop();
            let c = rgba("#FFFFFF", Some(0.5));
            s.append_border(&pill, &[1.0; 4], &[c, c, c, c]);
        }
        if self.has_visible_focus() {
            let ring = rrect(cx - w / 2.0 - 3.0, cy - h / 2.0 - 3.0, w + 6.0, h + 6.0, h / 2.0 + 3.0);
            let c = rgba("#FFFFFF", Some(0.6));
            s.append_border(&ring, &[2.0; 4], &[c, c, c, c]);
        }
        // the content floats on it, pressed down with it
        let dark = tint > 0.5;
        let alpha = if self.is_sensitive() { 1.0 } else { 0.45 };
        let c = self.content();
        let mut cw = c.width;
        let size = imp.size.get();
        let label = imp.label.borrow().clone();
        let mut lay = None;
        if let Some(l) = label.as_deref() {
            let room = ww - 1.2 * PAD - c.isz.map_or(0.0, |i| i + GAP);
            if c.tw > room {
                // squeezed: the label ends in an ellipsis
                let f = imp.texts.fitted(self, l, size, true, room);
                cw = cw - c.tw + f.1.0 as f64;
                lay = Some(f.0);
            }
        }
        let mut x = cx - cw / 2.0;
        s.save();
        s.translate(&graphene::Point::new(0.0, (1.5 * sq) as f32));
        if let Some(isz) = c.isz {
            match &c.icon {
                Some(Icon::Path(t, full)) => {
                    let full = *full as f64;
                    let pad = (full - isz) / 2.0;
                    if alpha < 1.0 {
                        s.push_opacity(alpha);
                    }
                    s.append_texture(t, &rect(x - pad, cy - isz / 2.0 - pad, full, full));
                    if alpha < 1.0 {
                        s.pop();
                    }
                }
                _ => self.snapshot_theme_icon(s, x, cy - isz / 2.0, isz, dark, alpha),
            }
            x += isz + GAP;
        }
        let col = if dark { INK } else { "#FFFFFF" };
        if let Some(lay) = lay {
            for (dy, ink, a) in [(1.0, "#000000", 0.35 * alpha), (0.0, col, alpha)] {
                if dy != 0.0 && dark {
                    continue; // no shadow on lit water
                }
                s.save();
                s.translate(&graphene::Point::new(x as f32, (cy - c.th / 2.0 + dy) as f32));
                s.append_layout(&lay, &rgba(ink, Some(a as f32)));
                s.restore();
            }
        } else if let Some(l) = label.as_deref() {
            imp.texts.text(s, self, x, cy - c.th / 2.0, l, size, true, col, 0.0, alpha, !dark, None);
        }
        s.restore();
    }

    fn snapshot_theme_icon(&self, s: &gtk::Snapshot, x: f64, y: f64, size: f64, dark: bool, alpha: f64) {
        let imp = self.imp();
        let Some(name) = imp.icon_name.borrow().clone() else { return };
        let icon = {
            let mut icons = imp.icons.borrow_mut();
            match icons.get(&dark) {
                Some(Icon::Theme(p)) => p.clone(),
                _ => {
                    let theme = gtk::IconTheme::for_display(&WidgetExt::display(self));
                    let p = theme.lookup_icon(&name, &[], size as i32, self.scale_factor(), gtk::TextDirection::None, gtk::IconLookupFlags::empty());
                    icons.insert(dark, Icon::Theme(p.clone()));
                    p
                }
            }
        };
        let c = rgba(if dark { INK } else { "#FFFFFF" }, Some(alpha as f32));
        s.save();
        s.translate(&graphene::Point::new(x as f32, y as f32));
        icon.snapshot_symbolic(s, size, size, &[c, c, c, c]);
        s.restore();
    }
}

impl Tilt for GlassButton {
    fn set_tilt(&self, ux: f64, uy: f64) {
        GlassButton::set_tilt(self, ux, uy);
    }
}
