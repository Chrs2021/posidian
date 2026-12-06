//! The top bar (titan-shell-test's panel, the design the user chose 2026-11-10): see-through,
//! only the pills, 2/5 larger than the design (2026-11-23); on the left the date, headphones while something is in the jack and a moon
//! while Do not disturb is on; in the
//! middle the clock, which shows the volume for 3 s when it changes (the speaker's or the
//! headphones'); on the right one pill with the signal (the cell's bars, Wi-Fi, a shield while a
//! VPN is up) and the battery; a tap on that pill opens quick settings (quick.rs). A layer surface on the overlay layer (above Home), 45 px, keeping that much of the screen
//! from windows. The indicators are read every 3 s off the main thread; the volume as its file
//! changes.

use gtk::{cairo, gio, glib, prelude::*};
use std::{
    cell::{Cell, RefCell},
    f64::consts::PI,
    rc::Rc,
    sync::mpsc,
    time::Duration,
};
use titan_ui::theme;

use crate::{
    layer::{self, Edge, Keyboard, Layer},
    status::{self, Status},
};

pub const PANEL_H: i32 = 45;
/// the design's sizes (a 32 px bar) times this
const SCALE: f64 = 1.4;

const PANEL_CSS: &str = "
.panel-pill { border-radius: 18px; padding: 0 20px; min-height: 36px;
  background: rgba(255,255,255,0.14); border: 1px solid rgba(255,255,255,0.34);
  box-shadow: inset 0 1px 0 rgba(255,255,255,0.45); }
.panel-pill label { font-size: 21px; font-weight: bold; }
window.titan-panel { background: transparent; }
";

// ---- the glyphs: drawn small in white, what's off dimmed ----

/// a glyph drawn at the design's size (width x 16) and scaled up by SCALE
fn glyph<F: Fn(&cairo::Context, f64, f64) + 'static>(width: i32, draw: F) -> gtk::DrawingArea {
    let a = gtk::DrawingArea::new();
    a.set_content_width((width as f64 * SCALE).round() as i32);
    a.set_content_height((16.0 * SCALE).round() as i32);
    a.set_valign(gtk::Align::Center);
    a.set_draw_func(move |_, cr, w, h| {
        cr.scale(SCALE, SCALE);
        draw(cr, w as f64 / SCALE, h as f64 / SCALE)
    });
    a
}

/// four bars rising; none lit and a slash while the modem is off
pub(crate) fn draw_cell(cr: &cairo::Context, w: f64, h: f64, bars: Option<u8>) {
    for i in 0..4 {
        let bh = 4.0 + i as f64 * 3.4;
        let x = 1.0 + i as f64 * 4.5;
        cr.set_source_rgba(1.0, 1.0, 1.0, if bars.is_some_and(|b| i < b) { 1.0 } else { 0.32 });
        cr.rectangle(x, h - 1.0 - bh, 3.0, bh);
        let _ = cr.fill();
    }
    if bars.is_none() {
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.9);
        cr.set_line_width(1.6);
        cr.move_to(1.0, 2.0);
        cr.line_to(w - 1.0, h - 1.0);
        let _ = cr.stroke();
    }
}

/// the fan: a dot and three arcs, as many lit as the strength
fn draw_wifi(cr: &cairo::Context, w: f64, h: f64, level: u8) {
    let (cx, cy) = (w / 2.0, h - 2.0);
    cr.set_line_width(2.0);
    cr.set_line_cap(cairo::LineCap::Round);
    for (i, r) in [4.5, 8.5, 12.5].into_iter().enumerate() {
        cr.set_source_rgba(1.0, 1.0, 1.0, if level as usize >= i + 2 { 1.0 } else { 0.32 });
        cr.arc(cx, cy, r, (-135f64).to_radians(), (-45f64).to_radians());
        let _ = cr.stroke();
    }
    cr.set_source_rgba(1.0, 1.0, 1.0, if level >= 1 { 1.0 } else { 0.32 });
    cr.arc(cx, cy, 1.8, 0.0, 2.0 * PI);
    let _ = cr.fill();
}

pub(crate) fn draw_shield(cr: &cairo::Context, w: f64, _h: f64) {
    cr.set_source_rgba(1.0, 1.0, 1.0, 1.0);
    cr.set_line_width(1.6);
    cr.move_to(w / 2.0, 1.5);
    cr.line_to(w - 2.0, 4.0);
    cr.curve_to(w - 2.0, 10.0, w / 2.0 + 3.0, 13.5, w / 2.0, 15.0);
    cr.curve_to(w / 2.0 - 3.0, 13.5, 2.0, 10.0, 2.0, 4.0);
    cr.close_path();
    let _ = cr.stroke();
    cr.move_to(w / 2.0 - 3.0, 8.5); // a check inside
    cr.line_to(w / 2.0 - 0.5, 11.0);
    cr.line_to(w / 2.0 + 3.5, 6.0);
    let _ = cr.stroke();
}

/// a crescent moon: Do not disturb
fn draw_moon(cr: &cairo::Context, w: f64, h: f64) {
    let (cx, cy, r) = (w / 2.0, h / 2.0, (w.min(h) / 2.0 - 2.0).min(7.5));
    cr.set_source_rgba(1.0, 1.0, 1.0, 1.0);
    cr.push_group();
    cr.arc(cx, cy, r, 0.0, 2.0 * PI);
    let _ = cr.fill();
    cr.set_operator(cairo::Operator::Clear);
    cr.arc(cx + r * 0.55, cy - r * 0.45, r * 0.85, 0.0, 2.0 * PI);
    let _ = cr.fill();
    let _ = cr.pop_group_to_source();
    let _ = cr.paint();
}

fn draw_headphones(cr: &cairo::Context, w: f64, _h: f64) {
    cr.set_source_rgba(1.0, 1.0, 1.0, 1.0);
    cr.set_line_width(1.8);
    cr.arc(w / 2.0, 9.0, w / 2.0 - 2.5, PI, 2.0 * PI);
    let _ = cr.stroke();
    for x in [1.5, w - 5.5] {
        cr.rectangle(x, 9.0, 4.0, 6.0);
        let _ = cr.fill();
    }
}

/// the battery: a capsule filled to the level, green while charging, red at 15 % and below
fn draw_battery(cr: &cairo::Context, _w: f64, h: f64, level: u8, charging: bool) {
    let (bw, bh) = (20.0, 11.0);
    let (x, y) = (1.0, (h - bh) / 2.0);
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.9);
    cr.set_line_width(1.4);
    let r = 2.5;
    cr.new_sub_path();
    cr.arc(x + bw - r, y + r, r, -PI / 2.0, 0.0);
    cr.arc(x + bw - r, y + bh - r, r, 0.0, PI / 2.0);
    cr.arc(x + r, y + bh - r, r, PI / 2.0, PI);
    cr.arc(x + r, y + r, r, PI, 1.5 * PI);
    cr.close_path();
    let _ = cr.stroke();
    cr.rectangle(x + bw + 1.0, y + 3.5, 2.0, bh - 7.0);
    let _ = cr.fill();
    let (red, green) = (level <= 15 && !charging, charging);
    match (red, green) {
        (_, true) => cr.set_source_rgba(0x7B as f64 / 255.0, 0xE0 as f64 / 255.0, 0x7B as f64 / 255.0, 1.0),
        (true, _) => cr.set_source_rgba(1.0, 0x6B as f64 / 255.0, 0x7A as f64 / 255.0, 1.0),
        _ => cr.set_source_rgba(1.0, 1.0, 1.0, 1.0),
    }
    let fw = (bw - 4.0) * level.min(100) as f64 / 100.0;
    if fw > 0.0 {
        cr.rectangle(x + 2.0, y + 2.0, fw.max(1.5), bh - 4.0);
        let _ = cr.fill();
    }
}

/// the speaker with up to three waves (a cross when muted), or headphones (struck through)
fn draw_volume(cr: &cairo::Context, w: f64, h: f64, pct: f64, headphones: bool) {
    cr.set_source_rgba(1.0, 1.0, 1.0, 1.0);
    let muted = pct <= 0.0;
    if headphones {
        draw_headphones(cr, 18.0, h);
        if muted {
            cr.set_line_width(1.6);
            cr.move_to(1.0, 2.0);
            cr.line_to(17.0, 15.0);
            let _ = cr.stroke();
        }
        return;
    }
    let cy = h / 2.0;
    cr.move_to(1.0, cy - 3.0);
    cr.line_to(5.0, cy - 3.0);
    cr.line_to(10.0, cy - 7.0);
    cr.line_to(10.0, cy + 7.0);
    cr.line_to(5.0, cy + 3.0);
    cr.line_to(1.0, cy + 3.0);
    cr.close_path();
    let _ = cr.fill();
    cr.set_line_width(1.6);
    cr.set_line_cap(cairo::LineCap::Round);
    if muted {
        cr.move_to(13.0, cy - 4.0);
        cr.line_to(w - 2.0, cy + 4.0);
        cr.move_to(13.0, cy + 4.0);
        cr.line_to(w - 2.0, cy - 4.0);
        let _ = cr.stroke();
        return;
    }
    let waves = if pct > 66.0 { 3 } else if pct > 33.0 { 2 } else { 1 };
    for i in 0..waves {
        cr.new_sub_path();
        cr.arc(10.0, cy, 4.0 + 4.0 * i as f64, -PI / 4.0, PI / 4.0);
        let _ = cr.stroke();
    }
}

fn pill(children: &[&gtk::Widget], start: i32, end: i32) -> gtk::Box {
    let p = gtk::Box::new(gtk::Orientation::Horizontal, 11);
    p.set_valign(gtk::Align::Center);
    p.add_css_class("panel-pill");
    p.set_margin_top(4);
    p.set_margin_bottom(4);
    p.set_margin_start(start);
    p.set_margin_end(end);
    for c in children {
        p.append(*c);
    }
    p
}

/// the top bar; a tap on the right pill calls on_status with the pill's middle (quick settings)
pub fn panel(app: &gtk::Application, on_status: impl Fn((f64, f64)) + 'static) -> gtk::ApplicationWindow {
    let win = gtk::ApplicationWindow::new(app);
    win.set_title(Some("titan-panel"));
    let display = WidgetExt::display(&win);
    theme::install_theme(&display);
    theme::add_css(&display, PANEL_CSS);
    // the overlay layer: above Home (top layer), which a hide and show makes a new surface
    layer::init(&win, Layer::Overlay, "titan-panel", &[Edge::Top, Edge::Left, Edge::Right], PANEL_H, Keyboard::None);
    win.set_default_size(720, PANEL_H);
    win.add_css_class("titan-panel"); // see-through: only the pills

    let st = Rc::new(RefCell::new(status::read_status()));
    let root = gtk::Overlay::new();
    root.set_child(Some(&gtk::Box::new(gtk::Orientation::Horizontal, 0)));
    let row = gtk::CenterBox::new();

    // left: the date, headphones while something is in the jack, the moon while Do not disturb is on
    let date = theme::label("", &[], 0.0);
    let hp = glyph(18, draw_headphones);
    let moon = glyph(18, draw_moon);
    row.set_start_widget(Some(&pill(&[date.upcast_ref(), hp.upcast_ref(), moon.upcast_ref()], 11, 0)));

    // middle: the clock, or the volume for a moment
    let clock = theme::label("", &["titan-title"], 0.5);
    let vol_state = Rc::new(Cell::new((0.0f64, false)));
    let vs = vol_state.clone();
    let vol_glyph = glyph(26, move |cr, w, h| {
        let (pct, hp) = vs.get();
        draw_volume(cr, w, h, pct, hp);
    });
    let vol_label = theme::label("", &[], 0.0);
    let vol_box = gtk::Box::new(gtk::Orientation::Horizontal, 11);
    vol_box.append(&vol_glyph);
    vol_box.append(&vol_label);
    let middle = gtk::Stack::new();
    middle.set_transition_type(gtk::StackTransitionType::Crossfade);
    middle.set_transition_duration(500);
    middle.add_named(&clock, Some("clock"));
    middle.add_named(&vol_box, Some("volume"));
    middle.set_hhomogeneous(false);
    middle.set_interpolate_size(true);
    row.set_center_widget(Some(&pill(&[middle.upcast_ref()], 0, 0)));

    // right: the signal and the battery, one pill
    let s = st.clone();
    let cell = glyph(18, move |cr, w, h| draw_cell(cr, w, h, s.borrow().cell));
    let s = st.clone();
    let wifi = glyph(20, move |cr, w, h| draw_wifi(cr, w, h, s.borrow().wifi));
    let vpn = glyph(14, draw_shield);
    let s = st.clone();
    let bat = glyph(24, move |cr, w, h| {
        if let Some((l, c)) = s.borrow().battery {
            draw_battery(cr, w, h, l, c);
        }
    });
    let bat_label = theme::label("", &[], 0.0);
    let status_pill = pill(&[cell.upcast_ref(), wifi.upcast_ref(), vpn.upcast_ref(), bat.upcast_ref(), bat_label.upcast_ref()], 0, 11);
    row.set_end_widget(Some(&status_pill));
    // a tap on it: quick settings, grown out of its middle
    let tap = gtk::GestureClick::new();
    let (p, w) = (status_pill.clone(), win.clone());
    tap.connect_released(move |_, _, _, _| {
        let at = p.compute_bounds(&w).map(|b| ((b.x() + b.width() / 2.0) as f64, (b.y() + b.height() / 2.0) as f64));
        on_status(at.unwrap_or((620.0, PANEL_H as f64 / 2.0)));
    });
    status_pill.add_controller(tap);
    root.add_overlay(&row);
    // drawn by Cairo into one texture: GTK 4.18's GPU renderer left holes in the status pill
    // (cairo_bin.rs)
    win.set_child(Some(&crate::cairo_bin::CairoBin::new(&root)));

    let show = {
        let (hp, moon, wifi, vpn, cell, bat, bat_label) = (hp.clone(), moon.clone(), wifi.clone(), vpn.clone(), cell.clone(), bat.clone(), bat_label.clone());
        move |s: &Status| {
            hp.set_visible(s.headphones);
            moon.set_visible(s.dnd);
            wifi.set_visible(s.wifi > 0);
            vpn.set_visible(s.vpn);
            bat.set_visible(s.battery.is_some());
            bat_label.set_visible(s.battery.is_some());
            if let Some((l, _)) = s.battery {
                bat_label.set_text(&format!("{l} %"));
            }
            for g in [&cell, &wifi, &bat] {
                g.queue_draw();
            }
        }
    };
    show(&st.borrow());

    // the clock, each second
    let tick = {
        let (clock, date) = (clock.clone(), date.clone());
        move || {
            if let Ok(now) = glib::DateTime::now_local() {
                clock.set_text(&now.format("%H:%M").map(|s| s.to_string()).unwrap_or_default());
                date.set_text(&now.format("%a %-d %b").map(|s| s.to_string()).unwrap_or_default());
            }
        }
    };
    tick();
    glib::timeout_add_seconds_local(1, move || {
        tick();
        glib::ControlFlow::Continue
    });

    // the indicators, every 3 s on a thread of their own (wpa_supplicant can take 0.5 s)
    let (tx, rx) = mpsc::channel::<Status>();
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(Duration::from_secs(3));
            if tx.send(status::read_status()).is_err() {
                break;
            }
        }
    });
    glib::timeout_add_local(Duration::from_millis(250), move || {
        let mut last = None;
        while let Ok(s) = rx.try_recv() {
            last = Some(s);
        }
        if let Some(s) = last
            && s != *st.borrow()
        {
            st.replace(s);
            show(&st.borrow());
        }
        glib::ControlFlow::Continue
    });

    // the volume: shown in the middle for 3 s when its file changes
    let hide: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
    let last = Rc::new(Cell::new(status::volume()));
    let dir = gio::File::for_path(status::volume_dir());
    if let Ok(mon) = dir.monitor_directory(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE) {
        let (middle, vol_label, vol_glyph) = (middle.clone(), vol_label.clone(), vol_glyph.clone());
        mon.connect_changed(move |_, _, _, _| {
            let v = status::volume();
            if v == last.get() {
                return;
            }
            last.set(v);
            let Some((pct, headphones)) = v else { return };
            vol_state.set((pct, headphones));
            vol_label.set_text(&format!("{:.0} %", pct));
            vol_glyph.queue_draw();
            middle.set_visible_child_name("volume");
            if let Some(id) = hide.borrow_mut().take() {
                id.remove();
            }
            let (m, h) = (middle.clone(), hide.clone());
            *hide.borrow_mut() = Some(glib::timeout_add_local_once(Duration::from_secs(3), move || {
                h.replace(None);
                m.set_visible_child_name("clock");
            }));
        });
        // the monitor lives as long as the window
        unsafe { win.set_data("volume-monitor", mon) };
    }
    win
}
