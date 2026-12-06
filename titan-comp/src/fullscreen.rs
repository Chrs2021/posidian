//! Full screen: an app's window over the whole screen, the status bar hidden.
//!
//! - An app asks for it (xdg_toplevel `set_fullscreen`: a video player, a game, GTK's
//!   `gtk_window_fullscreen`) and leaves with `unset_fullscreen`; or the user turns it on or off
//!   for the top app: `fullscreen toggle|on|off` from the shell (its quick settings' Full screen
//!   tile), only for the apps where the whole app makes sense full screen (ALLOWED: the Maze
//!   game; TITAN_COMP_FULLSCREEN_APPS, comma-separated, replaces the list). Elsewhere full screen
//!   is a feature inside the app, which asks by itself where it fits (the camera's viewfinder,
//!   Photos' viewer, a video player); any app may ask. Turned off by the user, it's off whichever way it came on.
//! - Such a window gets the whole output (not the work area under the bar) and the Fullscreen
//!   state. While it is the top app and nothing covers it (Home, the switcher, the lock screen),
//!   the bar (the shell's `titan-panel` layer surface) isn't drawn and takes no touches; its
//!   exclusive zone stays, so other windows keep their places.
//! - A swipe down from the top edge (TOP_EDGE px) brings the bar back for PEEK_MS, over the app
//!   (its quick settings work then). A touch there that turns out to be a tap, or moves
//!   sideways, is the app's: it is replayed to it, as the left edge's are (edge.rs).
//! - The shell is told `fullscreen 1`, `fullscreen 0` or `fullscreen none` (the top app can't:
//!   not on the list, or no app) when that changes (for the tile).

use std::time::{Duration, Instant};

use smithay::{
    backend::input::{InputTime, TouchSlot},
    desktop::{Window, layer_map_for_output},
    input::touch::{DownEvent, MotionEvent, UpEvent},
    reexports::calloop::timer::{TimeoutAction, Timer},
    utils::{IsAlive, Logical, Point, SERIAL_COUNTER},
};

use crate::Comp;

/// the bar's layer surface (titan-shell's panel.rs)
pub const BAR: &str = "titan-panel";
const TOP_EDGE: f64 = 14.0; // px from the top where a touch may be the peek's swipe
const PULL: f64 = 40.0; // px down that make it the peek
const SLOP: f64 = 12.0;
const PEEK_MS: u64 = 3500;
/// the apps the user may put in full screen whole (Home's IDs: an app_id, or a command's file
/// name); the others ask by themselves where it fits
const ALLOWED: &str = "titan-maze";

struct Track {
    slot: TouchSlot,
    start: Point<f64, Logical>,
    time: InputTime,
    /// it pulled the bar down: the rest of the touch does nothing
    peeked: bool,
}

#[derive(Default)]
pub struct Fullscreen {
    /// windows that asked for full screen (set_fullscreen)
    asked: Vec<Window>,
    /// windows the user put in full screen
    forced: Vec<Window>,
    /// the bar shown over a full-screen app until then (the peek)
    peek_until: Option<Instant>,
    track: Option<Track>,
    /// what the shell was last told
    told: Option<&'static str>,
    /// ALLOWED, or TITAN_COMP_FULLSCREEN_APPS
    allowed: Option<Vec<String>>,
    /// the bar's state as last logged (bar_log)
    logged: Option<bool>,
}

impl Comp {
    /// in full screen: asked for or turned on
    pub fn is_fullscreen(&self, w: &Window) -> bool {
        self.full.asked.contains(w) || self.full.forced.contains(w)
    }

    /// the user may put it in full screen (on the list), or take it out (it's in)
    pub fn fullscreen_allowed(&mut self, w: &Window) -> bool {
        let list = self.full.allowed.get_or_insert_with(|| {
            std::env::var("TITAN_COMP_FULLSCREEN_APPS")
                .unwrap_or_else(|_| ALLOWED.into())
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        });
        let list = list.clone();
        self.is_fullscreen(w) || list.iter().any(|id| crate::shell_ipc::window_is(w, id, &self.display_handle))
    }

    /// the top app window in full screen
    fn top_fullscreen(&self) -> Option<Window> {
        self.app_windows().last().filter(|w| self.is_fullscreen(w)).cloned()
    }

    /// Home is up (its layer surface is there: the shell takes it away when an app shows)
    pub(crate) fn home_up(&self) -> bool {
        self.output.as_ref().is_some_and(|o| layer_map_for_output(o).layers().any(|l| l.namespace() == "titan-home"))
    }

    /// Home asked for and no app opened or raised since: Home is what's coming or showing
    fn home_coming(&self) -> bool {
        self.home_asked == Some(self.home_away)
    }

    /// The bar hidden now: only while a full-screen app is what's on the screen. A full-screen
    /// app left open behind (the camera) counted as the top app as soon as the one over it went,
    /// and the bar vanished when an app closed or slid away onto Home (2026-11-28); so not
    /// while an app grows out of Home, shrinks or slides back onto it, nor while Home is coming
    /// or up, nor with the switcher, the lock screen or a peek.
    pub fn bar_hidden(&self) -> bool {
        self.top_fullscreen().is_some()
            && !self.home_coming()
            && !self.edge.busy()
            && !self.close.busy()
            && !self.handovers.busy()
            && !self.launch.busy()
            && !self.switcher.visible()
            && !self.lock.locked()
            && !self.home_up()
            && !self.full.peek_until.is_some_and(|t| Instant::now() < t)
    }

    /// the bar's state, logged when it changes with what decided it (the bar vanishing at an
    /// app's close, 2026-11-28)
    pub fn bar_log(&mut self) -> bool {
        let hidden = self.bar_hidden();
        if self.full.logged != Some(hidden) {
            self.full.logged = Some(hidden);
            let top = self.app_windows().last().map(|w| crate::shell_ipc::app_id(w)).unwrap_or_default();
            tracing::info!(
                "bar {}: top app {top:?} full screen {}, home up {} coming {}, edge {}, closing {}, handover {}, launch {}, switcher {}",
                if hidden { "hidden" } else { "shown" },
                self.top_fullscreen().is_some(),
                self.home_up(),
                self.home_coming(),
                self.edge.busy(),
                self.close.busy(),
                self.handovers.busy(),
                self.launch.busy(),
                self.switcher.visible()
            );
        }
        hidden
    }

    pub fn fullscreen_asked(&mut self, w: &Window, on: bool) {
        self.full.asked.retain(|x| x != w);
        if on {
            self.full.asked.push(w.clone());
        }
        tracing::info!("fullscreen: {} {}", crate::shell_ipc::app_id(w), if on { "asked" } else { "left" });
        self.fullscreen_changed();
    }

    /// `fullscreen toggle|on|off` from the shell: the top app
    pub fn fullscreen_command(&mut self, arg: &str) {
        let Some(w) = self.app_windows().last().cloned() else { return };
        let on = match arg.trim() {
            "on" => true,
            "off" => false,
            _ => !self.is_fullscreen(&w),
        };
        if on && !self.fullscreen_allowed(&w) {
            tracing::info!("fullscreen: {} isn't one for full screen", crate::shell_ipc::app_id(&w));
            self.fullscreen_tell();
            return;
        }
        self.full.forced.retain(|x| x != &w);
        if on {
            self.full.forced.push(w.clone());
        } else {
            self.full.asked.retain(|x| x != &w);
        }
        tracing::info!("fullscreen: {} {} by the user", crate::shell_ipc::app_id(&w), if on { "on" } else { "off" });
        self.fullscreen_changed();
    }

    /// windows that are gone, forgotten (place_windows)
    pub fn fullscreen_prune(&mut self) {
        self.full.asked.retain(|w| w.alive());
        self.full.forced.retain(|w| w.alive());
    }

    /// places, the bar, and the shell told
    pub fn fullscreen_changed(&mut self) {
        self.place_windows();
        self.request_redraw();
        self.fullscreen_tell();
    }

    /// `fullscreen 1|0|none` to the shell when the top app's state changed
    pub fn fullscreen_tell(&mut self) {
        let now = match self.app_windows().last().cloned() {
            Some(w) if self.is_fullscreen(&w) => "1",
            Some(w) if self.fullscreen_allowed(&w) => "0",
            _ => "none",
        };
        if self.full.told != Some(now) && self.shell_event(&format!("fullscreen {now}")) {
            self.full.told = Some(now);
        }
    }

    fn peek(&mut self) {
        self.full.peek_until = Some(Instant::now() + Duration::from_millis(PEEK_MS));
        self.request_redraw();
        let _ = self.handle.insert_source(Timer::from_duration(Duration::from_millis(PEEK_MS + 20)), |_, _, state| {
            if state.full.peek_until.is_some_and(|t| Instant::now() >= t) {
                state.full.peek_until = None;
                state.request_redraw();
            }
            TimeoutAction::Drop
        });
    }

    fn full_replay(&mut self, slot: TouchSlot, start: Point<f64, Logical>, time: InputTime) {
        let Some(touch) = self.seat.get_touch() else { return };
        let under = self.surface_under(start);
        let serial = SERIAL_COUNTER.next_serial();
        touch.down(self, under, &DownEvent { slot, location: start, serial, time });
        self.touch_sent = true;
    }

    // ---- touch, from input.rs: true if claimed ----

    pub fn full_down(&mut self, slot: TouchSlot, pos: Point<f64, Logical>, time: InputTime) -> bool {
        let out = self.output_area();
        if self.full.track.is_some() || !self.bar_hidden() || pos.y > out.loc.y as f64 + TOP_EDGE {
            return false;
        }
        self.full.track = Some(Track { slot, start: pos, time, peeked: false });
        true
    }

    pub fn full_motion(&mut self, slot: TouchSlot, pos: Point<f64, Logical>, time: InputTime) -> bool {
        let Some(t) = self.full.track.as_mut().filter(|t| t.slot == slot) else { return false };
        if t.peeked {
            return true;
        }
        let (dx, dy) = ((pos.x - t.start.x).abs(), pos.y - t.start.y);
        if dy >= PULL && dy > dx {
            t.peeked = true;
            self.peek();
            return true;
        }
        if dx > SLOP && dx > dy {
            // sideways along the top: the app's
            let (start, t0) = (t.start, t.time);
            self.full.track = None;
            self.full_replay(slot, start, t0);
            if let Some(touch) = self.seat.get_touch() {
                let under = self.surface_under(pos);
                touch.motion(self, under, &MotionEvent { slot, location: pos, time });
            }
        }
        true
    }

    pub fn full_up(&mut self, slot: TouchSlot, time: InputTime) -> bool {
        if !self.full.track.as_ref().is_some_and(|t| t.slot == slot) {
            return false;
        }
        let t = self.full.track.take().unwrap();
        if !t.peeked {
            // a tap at the top: the app's
            self.full_replay(slot, t.start, t.time);
            if let Some(touch) = self.seat.get_touch() {
                touch.up(self, &UpEvent { slot, serial: SERIAL_COUNTER.next_serial(), time });
            }
        }
        true
    }

    pub fn full_cancel(&mut self) {
        self.full.track = None;
    }
}
