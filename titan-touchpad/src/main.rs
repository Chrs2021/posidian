//! titan-touchpad: a test of the keyboard's touchpad (GTK 4, titan-ui). It draws the pad to
//! scale with a live heat map of where it was touched, and the fingers on it now.
//!
//! A thread reads the pad's event device (pad::spawn_reader; TITAN_TOUCHPAD names another).
//! Each frame of the display drains its frames: a finger that moved warms the map along its
//! path, every finger down warms its spot for as long as it rests there, and the map fades
//! (slowly, quickly, or not at all: the choice under it). Clear empties it. It reads the device
//! alongside the compositor and titan-padguard (no grab: the guard must keep seeing phantoms).
//!
//! The frame clock only ticks while something changes (a finger down, new events, heat still
//! fading); otherwise a 40 ms timer just looks for events.

use gtk::{cairo, glib, prelude::*};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    f64::consts::PI,
    rc::Rc,
    sync::Arc,
    time::Duration,
};
use titan_touchpad::{
    heat::Heat,
    pad::{self, Contact, Geometry, Shared},
};
use titan_ui::{
    app, assets,
    frame::{AppWindow, Choice},
    glass::GlassButton,
    theme,
};

const CSS: &str = "
.readout { font-size: 20px; }
.stats { font-size: 15px; color: rgba(255, 255, 255, 0.70); }
";

/// the fade choices: label, time constant (s; None keeps the heat)
const FADES: [(&str, Option<f64>); 3] = [("Slow fade", Some(12.0)), ("Fast fade", Some(3.0)), ("Keep", None)];
/// a stroke joins the finger's last sample if it's at most this old (s)
const JOIN: f64 = 0.2;
/// a finger's ring, by slot
const SLOT_COLOURS: [(f64, f64, f64); 4] = [(1.0, 1.0, 1.0), (0.49, 0.94, 0.66), (1.0, 0.72, 0.42), (0.77, 0.61, 1.0)];
/// the pad drawn this far inside the area (px)
const INSET: f64 = 10.0;

/// a finger's last sample: where (fractions of the surface) and when (s)
struct Last {
    at: (f64, f64),
    time: f64,
}

struct Touchpad {
    win: AppWindow,
    area: gtk::DrawingArea,
    live: gtk::Label,
    stats: gtk::Label,
    shared: Arc<Shared>,
    heat: RefCell<Heat>,
    geometry: Cell<Geometry>,
    /// the reader's state seen last (its generation)
    generation: Cell<u64>,
    contacts: RefCell<Vec<Contact>>,
    last: RefCell<HashMap<i32, Last>>,
    touches: Cell<u64>,
    events: Cell<u64>,
    fade: Cell<usize>,
    tick: RefCell<Option<gtk::TickCallbackId>>,
    frame_time: Cell<Option<i64>>,
}

impl Touchpad {
    fn new(app: &gtk::Application) -> Rc<Touchpad> {
        let win = AppWindow::new(app, "Touchpad", Some("Looking for the touchpad"), None);
        theme::add_css(&WidgetExt::display(&win), CSS);
        let area = gtk::DrawingArea::new();
        area.set_vexpand(true);
        area.set_hexpand(true);
        let live = theme::label("", &["readout"], 0.0);
        live.set_margin_start(6);
        let stats = theme::label("", &["stats"], 0.0);
        stats.set_margin_start(6);
        let fade = Choice::new(&FADES.map(|f| f.0), 0, true, 60, 18);
        fade.set_hexpand(true);
        let clear = GlassButton::new(Some("Clear")).with_icon(assets::icon("trash")).with_height(60).with_text_size(18);
        clear.set_size_request(150, -1);
        let controls = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        controls.set_margin_bottom(16);
        controls.append(&fade);
        controls.append(&clear);
        let body = win.body();
        body.append(&area);
        body.append(&live);
        body.append(&stats);
        body.append(&controls);

        let g = Geometry::DEFAULT;
        let t = Rc::new(Touchpad {
            win,
            area,
            live,
            stats,
            shared: Shared::new(),
            heat: RefCell::new(Heat::new(g.width_mm(), g.height_mm())),
            geometry: Cell::new(g),
            generation: Cell::new(0),
            contacts: RefCell::new(Vec::new()),
            last: RefCell::new(HashMap::new()),
            touches: Cell::new(0),
            events: Cell::new(0),
            fade: Cell::new(0),
            tick: RefCell::new(None),
            frame_time: Cell::new(None),
        });
        let s = t.clone();
        t.area.set_draw_func(move |_, cr, w, h| s.draw(cr, w as f64, h as f64));
        let s = t.clone();
        fade.connect_changed(move |_, i| {
            s.fade.set(i);
            s.start();
        });
        let s = t.clone();
        clear.connect_clicked(move |_| {
            s.heat.borrow_mut().clear();
            s.touches.set(0);
            s.update_labels();
            s.area.queue_draw();
        });
        pad::spawn_reader(t.shared.clone());
        let s = t.clone();
        glib::timeout_add_local(Duration::from_millis(40), move || {
            if s.pump() {
                s.start();
            }
            glib::ControlFlow::Continue
        });
        t.update_labels();
        t
    }

    /// take what the reader has; whether there was anything new
    fn pump(&self) -> bool {
        let (frames, events, state) = {
            let mut i = self.shared.inbox.lock().unwrap();
            let state = (i.generation != self.generation.get()).then(|| (i.generation, i.device.clone(), i.error.clone()));
            (std::mem::take(&mut i.frames), i.events, state)
        };
        let mut news = !frames.is_empty() || events != self.events.get();
        self.events.set(events);
        if let Some((generation, device, error)) = state {
            self.generation.set(generation);
            news = true;
            let sub = match (&device, &error) {
                (Some(d), _) => {
                    let node = d.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    format!("{}  ·  {node}", d.name)
                }
                (None, Some(e)) => e.clone(),
                (None, None) => "Looking for the touchpad".into(),
            };
            self.win.header().set_subtitle(Some(&sub));
            if let Some(d) = device
                && d.geometry != self.geometry.get()
            {
                self.geometry.set(d.geometry);
                self.heat.replace(Heat::new(d.geometry.width_mm(), d.geometry.height_mm()));
            }
            if error.is_some() {
                // the device went away (or was never there): no fingers on it
                self.contacts.borrow_mut().clear();
                self.last.borrow_mut().clear();
            }
        }
        let g = self.geometry.get();
        for f in frames {
            let mut last = self.last.borrow_mut();
            let mut heat = self.heat.borrow_mut();
            for c in &f.contacts {
                let at = g.norm(c.x, c.y);
                match last.get(&c.id) {
                    // moved since its last sample: warm the way (resting is the tick's)
                    Some(l) if f.time - l.time <= JOIN => {
                        if l.at != at {
                            heat.stroke(Some(l.at), at, 0.0);
                        }
                    }
                    Some(_) => {}
                    None => self.touches.set(self.touches.get() + 1),
                }
                last.insert(c.id, Last { at, time: f.time });
            }
            last.retain(|id, _| f.contacts.iter().any(|c| c.id == *id));
            self.contacts.replace(f.contacts);
        }
        news
    }

    /// tick with the frame clock until there's nothing left to show
    fn start(self: &Rc<Self>) {
        if self.tick.borrow().is_some() {
            return;
        }
        self.frame_time.set(None);
        let s = self.clone();
        let id = self.area.add_tick_callback(move |_, clock| {
            let now = clock.frame_time();
            let dt = s.frame_time.replace(Some(now)).map(|t| ((now - t) as f64 * 1e-6).clamp(0.0, 0.1)).unwrap_or(0.0);
            let news = s.pump();
            let tau = FADES[s.fade.get()].1;
            let mut heat = s.heat.borrow_mut();
            let g = s.geometry.get();
            // every finger down warms its spot for as long as it rests there
            for c in s.contacts.borrow().iter() {
                let (u, v) = g.norm(c.x, c.y);
                heat.splat(u, v, dt as f32);
            }
            if let Some(tau) = tau {
                heat.fade((-dt / tau).exp() as f32);
            }
            let fading = tau.is_some() && heat.max() > 0.002;
            let busy = news || !s.contacts.borrow().is_empty() || fading;
            if !busy && tau.is_some() {
                heat.clear();
            }
            drop(heat);
            s.update_labels();
            s.area.queue_draw();
            if busy {
                glib::ControlFlow::Continue
            } else {
                s.tick.replace(None);
                glib::ControlFlow::Break
            }
        });
        self.tick.replace(Some(id));
    }

    fn update_labels(&self) {
        let g = self.geometry.get();
        let contacts = self.contacts.borrow();
        let live = if contacts.is_empty() {
            "Touch the keyboard\u{2019}s touchpad".to_string()
        } else {
            contacts
                .iter()
                .map(|c| {
                    let (x, y) = g.mm(c.x, c.y);
                    format!("{}: {x:.1} \u{00d7} {y:.1} mm  p{}", c.slot + 1, c.pressure)
                })
                .collect::<Vec<_>>()
                .join("     ")
        };
        set_text(&self.live, &live);
        let n = self.touches.get();
        let stats = format!(
            "{n} touch{}  \u{00b7}  {} events  \u{00b7}  pad {:.0} \u{00d7} {:.0} mm",
            if n == 1 { "" } else { "es" },
            self.events.get(),
            g.width_mm(),
            g.height_mm()
        );
        set_text(&self.stats, &stats);
    }

    fn draw(&self, cr: &cairo::Context, w: f64, h: f64) {
        let g = self.geometry.get();
        let (x, y, pw, ph) = pad_rect(w, h, g.width_mm() / g.height_mm());
        if pw <= 0.0 || ph <= 0.0 {
            return;
        }
        let mm = pw / g.width_mm(); // px per mm
        let radius = 3.0 * mm;
        // the pad
        rounded(cr, x, y, pw, ph, radius);
        cr.set_source_rgba(0.04, 0.06, 0.10, 0.62);
        let _ = cr.fill();
        // a dot every 5 mm
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.16);
        let (nx, ny) = ((g.width_mm() / 5.0) as i32, (g.height_mm() / 5.0) as i32);
        for i in 1..=nx {
            for j in 1..=ny {
                let (dx, dy) = (i as f64 * 5.0 * mm, j as f64 * 5.0 * mm);
                if dx < pw - 1.0 && dy < ph - 1.0 {
                    cr.arc(x + dx, y + dy, 1.4, 0.0, 2.0 * PI);
                    let _ = cr.fill();
                }
            }
        }
        // the heat, scaled up smoothly over the pad
        let heat = self.heat.borrow();
        if let Ok(stride) = cairo::Format::ARgb32.stride_for_width(heat.w as u32)
            && let Ok(img) = cairo::ImageSurface::create_for_data(heat.to_argb(stride as usize), cairo::Format::ARgb32, heat.w as i32, heat.h as i32, stride)
        {
            let _ = cr.save();
            rounded(cr, x, y, pw, ph, radius);
            cr.clip();
            cr.translate(x, y);
            cr.scale(pw / heat.w as f64, ph / heat.h as f64);
            let _ = cr.set_source_surface(&img, 0.0, 0.0);
            cr.source().set_filter(cairo::Filter::Bilinear);
            let _ = cr.paint();
            let _ = cr.restore();
        }
        drop(heat);
        // its edge
        rounded(cr, x + 1.0, y + 1.0, pw - 2.0, ph - 2.0, radius);
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.38);
        cr.set_line_width(2.0);
        let _ = cr.stroke();
        // the fingers: crosshairs over the pad and a ring each
        for c in self.contacts.borrow().iter() {
            let (u, v) = g.norm(c.x, c.y);
            let (fx, fy) = (x + u * pw, y + v * ph);
            let (r, gr, b) = SLOT_COLOURS[c.slot % SLOT_COLOURS.len()];
            let _ = cr.save();
            rounded(cr, x, y, pw, ph, radius);
            cr.clip();
            cr.set_source_rgba(r, gr, b, 0.30);
            cr.set_line_width(1.5);
            cr.move_to(x, fy);
            cr.line_to(x + pw, fy);
            cr.move_to(fx, y);
            cr.line_to(fx, y + ph);
            let _ = cr.stroke();
            let _ = cr.restore();
            let ring = (4.0 * mm).max(18.0) * (1.0 + c.major as f64 / 30.0);
            cr.arc(fx, fy, ring, 0.0, 2.0 * PI);
            cr.set_source_rgba(r, gr, b, 0.12 + 0.30 * (c.pressure as f64 / 255.0).clamp(0.0, 1.0));
            let _ = cr.fill_preserve();
            cr.set_source_rgba(r, gr, b, 0.95);
            cr.set_line_width(3.0);
            let _ = cr.stroke();
            cr.arc(fx, fy, 3.0, 0.0, 2.0 * PI);
            let _ = cr.fill();
        }
    }
}

fn set_text(l: &gtk::Label, text: &str) {
    if l.text() != text {
        l.set_text(text);
    }
}

/// the pad's rectangle in an area w x h: as large as fits INSET inside it, aspect wide/high,
/// centred; (x, y, width, height)
fn pad_rect(w: f64, h: f64, aspect: f64) -> (f64, f64, f64, f64) {
    let (aw, ah) = (w - 2.0 * INSET, h - 2.0 * INSET);
    let (pw, ph) = if aw / ah > aspect { (ah * aspect, ah) } else { (aw, aw / aspect) };
    ((w - pw) / 2.0, (h - ph) / 2.0, pw, ph)
}

fn rounded(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let r = r.min(w / 2.0).min(h / 2.0);
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -PI / 2.0, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, PI / 2.0);
    cr.arc(x + r, y + h - r, r, PI / 2.0, PI);
    cr.arc(x + r, y + r, r, PI, 1.5 * PI);
    cr.close_path();
}

fn main() -> glib::ExitCode {
    app::run("org.titanpocket.touchpad", Some("titan-touchpad"), |a| Touchpad::new(a).win.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pad_fits_the_area() {
        let aspect = Geometry::DEFAULT.width_mm() / Geometry::DEFAULT.height_mm();
        // the phone's body: wide, so the pad fills the width
        let (x, y, w, h) = pad_rect(692.0, 400.0, aspect);
        assert_eq!((x, w), (INSET, 672.0));
        assert!((w / h - aspect).abs() < 1e-9);
        assert!((y - (400.0 - h) / 2.0).abs() < 1e-9);
        // a short area: the height limits it
        let (x, y, w, h) = pad_rect(692.0, 120.0, aspect);
        assert_eq!((y, h), (INSET, 100.0));
        assert!(x > INSET && (w / h - aspect).abs() < 1e-9);
    }

    #[test]
    fn fade_choices() {
        assert_eq!(FADES.len(), 3);
        assert!(FADES[0].1.unwrap() > FADES[1].1.unwrap(), "slow before fast");
        assert!(FADES[2].1.is_none(), "keep doesn't fade");
    }
}
