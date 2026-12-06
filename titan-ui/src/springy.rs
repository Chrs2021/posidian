//! Widgets whose look follows springs (titan_water4.Springy): kick() runs the widget's frame
//! function on each frame clock tick (dt in s, at most 1/30) until it says nothing moves.

use gtk::{glib, prelude::*};
use std::cell::{Cell, RefCell};

use crate::physics::Spring;

/// the board's weight tweak at 50 %: heavier is slower
pub const WEIGHT: f64 = 1.0;

/// a widget's running tick, if any
#[derive(Default)]
pub struct Ticker {
    tick: RefCell<Option<gtk::TickCallbackId>>,
    last: Cell<Option<f64>>,
}

/// run frame(widget, dt) each frame until it returns false; ticker finds the widget's Ticker
pub fn kick<W: IsA<gtk::Widget>>(w: &W, ticker: fn(&W) -> &Ticker, frame: fn(&W, f64) -> bool) {
    let t = ticker(w);
    if t.tick.borrow().is_some() {
        return;
    }
    t.last.set(None);
    let id = w.add_tick_callback(move |w, clock| {
        let tk = ticker(w);
        let now = clock.frame_time() as f64 / 1e6;
        let dt = match tk.last.get() {
            None => 1.0 / 60.0,
            Some(l) => (now - l).min(1.0 / 30.0),
        };
        tk.last.set(Some(now));
        if frame(w, dt) {
            glib::ControlFlow::Continue
        } else {
            tk.tick.replace(None);
            glib::ControlFlow::Break
        }
    });
    t.tick.replace(Some(id));
}

/// one frame of springs, each in two half steps (as the board): true while any still moves
pub fn step_springs<'a>(springs: impl IntoIterator<Item = &'a mut Spring>, dt: f64) -> bool {
    let mut moving = false;
    for sp in springs {
        for _ in 0..2 {
            sp.step(dt / 2.0 / WEIGHT);
        }
        if !sp.resting() {
            moving = true;
        }
    }
    moving
}
