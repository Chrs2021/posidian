//! The left edge: swipe in from the left and the app slides away to the right with the finger,
//! over Home: as the swipe starts the shell is told `home`, and while it lasts Home's layer (on
//! top of the apps otherwise) is drawn just behind the sliding app, which is drawn from a live
//! snapshot through the rounded shader:
//! - up to MORPH_FRAC of the screen it greys as it goes;
//! - from MORPH_FRAC to CLOSE_FRAC it turns back into its icon: it shrinks and moves toward its
//!   tile on Home (the shell is asked where, as close.rs asks: `closing N NAMES`, answered
//!   `dock N ...`, and hides the tile meanwhile), its corners rounding and its colour coming back.
//!   Still undone by going back or letting go;
//! - at CLOSE_FRAC, or let go with a flick (FLICK) from anywhere, it's confirmed: it shrinks the
//!   rest of the way into the tile and flips over (flip.rs: the app's face turns away, the icon's
//!   comes round, from the shell's tile image), then the shell is told `docked N 1` (the tile
//!   shows again, the same picture); without a tile image it fades in as close.rs's does. The app
//!   is asked to close at the confirm (no close.rs shrink: it's marked Popped). Its window stays out of sight until it goes;
//!   an app that doesn't close (it asks to save, say) comes back after REFUSE_MS.
//! Let go short of that and it springs back, un-turning; the shell is told `docked N 0` (the
//! tile shows again) and `raised` (Home away at once).
//!
//! Only for apps without a left-to-right swipe of their own: the browser while its page shows
//! (page.rs: the swipe over the page is its back), and the app_ids in TITAN_COMP_EDGE_KEEP
//! (comma-separated), keep the edge.
//!
//! As the bottom edge's gesture (switcher.rs), the compositor claims a touch that starts in the
//! left EDGE px before the app sees it: one that turns out to be a tap, or moves more up or down
//! than right, is replayed to the app.

use std::time::{Duration, Instant};

use smithay::{
    backend::{
        input::{InputTime, TouchSlot},
        renderer::{
            element::{Element, Id},
            gles::{GlesRenderer, GlesTexProgram, GlesTexture},
            utils::with_renderer_surface_state,
        },
    },
    desktop::{Window, layer_map_for_output, utils::with_surfaces_surface_tree},
    input::touch::{DownEvent, MotionEvent, UpEvent},
    reexports::calloop::timer::{TimeoutAction, Timer},
    utils::{Buffer, IsAlive, Logical, Point, Rectangle, SERIAL_COUNTER, Size},
    wayland::compositor::with_states,
};

use crate::{Comp, render::OutputElement};

const EDGE: f64 = 24.0; // px: the left edge's band that starts the swipe
const SLOP: f64 = 12.0; // px before it's a swipe (or the app's)
const MORPH_FRAC: f64 = 0.70; // of the screen's width: from here it turns back into its icon ...
const CLOSE_FRAC: f64 = 0.90; // ... and here it's confirmed, finger down or not
const FLICK: f64 = 900.0; // px/s to the right at the let-go: confirmed from anywhere
const BACK_MS: f64 = 220.0; // springing back
const LAND_MS: f64 = 260.0; // confirmed: the rest of the way into the tile
const REFUSE_MS: u64 = 1500; // asked to close and still there: it comes back
const TILE_RADIUS: f64 = 22.0; // close.rs's
const ASK_MS: f64 = 150.0; // the shell's answer: past this, it heads up off the top instead

struct Track {
    slot: TouchSlot,
    start: Point<f64, Logical>,
    time: InputTime,
    last: Point<f64, Logical>,
    last_t: Instant,
    vx: f64,
    active: bool,
}

/// the shell asked where the app's tile is
struct Ask {
    serial: u32,
    asked: Instant,
    /// None: not answered yet; Some(None): no tile
    target: Option<Option<Rectangle<f64, Logical>>>,
    /// the shell's tile image (flip.rs): its file, then uploaded
    icon_path: Option<String>,
    icon: Option<(GlesTexture, Size<i32, Buffer>)>,
}

pub struct Edge {
    track: Option<Track>,
    /// the window being slid, and by how much (place_windows moves it)
    pub slid: Option<Window>,
    pub slide: i32,
    /// springing back on its own: from, since
    anim: Option<(f64, Instant)>,
    /// confirmed: landing in its tile, from this much turned, since
    landing: Option<(f64, Instant)>,
    ask: Option<Ask>,
    /// asked to close and landed: kept out of sight, slid aside, until it goes or REFUSE_MS
    pub closing: Option<(Window, i32)>,
    /// Home asked for by this swipe (the shell told `home`): `raised` puts it away if undone
    home: bool,
    /// the sliding app's live snapshot (the last one once its window is gone) and its shader
    snap: Option<(GlesTexture, Size<i32, Buffer>)>,
    flip_program: Option<GlesTexProgram>,
    keep: Vec<String>,
}

impl Edge {
    /// an app being slid by the edge, springing back, landing in its tile, or closing from it
    pub fn busy(&self) -> bool {
        self.track.as_ref().is_some_and(|t| t.active) || self.anim.is_some() || self.landing.is_some() || self.slid.is_some() || self.closing.is_some()
    }
}

impl Default for Edge {
    fn default() -> Self {
        let keep = std::env::var("TITAN_COMP_EDGE_KEEP")
            .map(|v| v.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect())
            .unwrap_or_default();
        Edge { track: None, slid: None, slide: 0, anim: None, landing: None, ask: None, closing: None, home: false, snap: None, flip_program: None, keep }
    }
}

fn ease_in_out(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 { 4.0 * t * t * t } else { 1.0 - (-2.0 * t + 2.0).powi(3) / 2.0 }
}

impl Comp {
    /// apps with a left-to-right swipe of their own keep the edge
    fn edge_kept(&self, w: &Window) -> bool {
        if self.edge.keep.iter().any(|k| *k == crate::shell_ipc::app_id(w)) {
            return true;
        }
        // a shown page has the keyboard in its host's place: the browser's back swipe
        let own = w.toplevel().map(|t| t.wl_surface().clone());
        self.focus_surface(w) != own
    }

    fn edge_replay_down(&mut self, slot: TouchSlot, pos: Point<f64, Logical>, time: InputTime) {
        let Some(touch) = self.seat.get_touch() else { return };
        let under = self.surface_under(pos);
        let serial = SERIAL_COUNTER.next_serial();
        touch.down(self, under, &DownEvent { slot, location: pos, serial, time });
        self.touch_sent = true;
    }

    fn edge_width(&self) -> f64 {
        self.output_area().size.w.max(1) as f64
    }

    /// how far it has turned into its icon (0..1): from its slide, or the landing's own clock
    fn edge_turned(&self) -> f64 {
        if let Some((from, t0)) = self.edge.landing {
            let k = (t0.elapsed().as_secs_f64() * 1000.0 / LAND_MS).min(1.0);
            let k = 1.0 - (1.0 - k) * (1.0 - k); // easing out into the tile
            return from + (1.0 - from) * k;
        }
        ((self.edge.slide as f64 / self.edge_width() - MORPH_FRAC) / (CLOSE_FRAC - MORPH_FRAC)).clamp(0.0, 1.0)
    }

    /// the shell asked where the tile is (once a swipe)
    fn edge_ask(&mut self) {
        if self.edge.ask.is_some() {
            return;
        }
        let Some(w) = self.edge.slid.clone() else { return };
        let mut names = vec![crate::shell_ipc::app_id(&w)];
        if let Some(t) = w.toplevel()
            && let Some(n) = with_states(t.wl_surface(), |s| s.data_map.get::<crate::close::AppNames>().map(|n| n.0.clone()))
        {
            names.extend(n);
        }
        names.retain(|n| !n.is_empty() && !n.starts_with('<') && !n.contains(char::is_whitespace));
        self.close.serial = self.close.serial.wrapping_add(1);
        let serial = self.close.serial;
        let asked = !names.is_empty() && self.shell_event(&format!("closing {serial} {}", names.join(" ")));
        self.edge.ask = Some(Ask { serial, asked: Instant::now(), target: if asked { None } else { Some(None) }, icon_path: None, icon: None });
    }

    /// `dock N ...` for the swipe's question (close.rs passes it on): true if it was ours
    pub fn edge_docked(&mut self, serial: u32, rect: Option<Rectangle<f64, Logical>>, icon_path: Option<String>) -> bool {
        let w = self.edge_width();
        match self.edge.ask.as_mut() {
            Some(a) if a.serial == serial => {
                // a tile on another page: none to land in here
                a.target = Some(rect.filter(|r| r.loc.x + r.size.w > 1.0 && r.loc.x < w - 1.0));
                a.icon_path = icon_path;
                self.request_redraw();
                true
            }
            _ => false,
        }
    }

    /// the swipe undone: the tile back (if hidden for it), Home away again
    fn edge_undo_shell(&mut self) {
        if let Some(a) = self.edge.ask.take() {
            self.shell_event(&format!("docked {} 0", a.serial));
        }
        if std::mem::take(&mut self.edge.home) {
            self.shell_event("raised edge");
        }
    }

    // ---- touch, from input.rs: true if claimed ----

    pub fn edge_down(&mut self, slot: TouchSlot, pos: Point<f64, Logical>, time: InputTime) -> bool {
        // A world up: the left edge is its back gesture (world.rs). Home showing: the app under
        // it is in the background, not to be slid away and closed from there (2026-11-28); the
        // touch is Home's
        if self.world_up() || self.home_up() {
            return false;
        }
        if self.edge.track.is_some() || self.edge.anim.is_some() || self.edge.landing.is_some() || self.switcher.visible() {
            return false;
        }
        let out = self.output_area();
        if out.size.w <= 0 || pos.x > out.loc.x as f64 + EDGE {
            return false;
        }
        let Some(top) = self.app_windows().last().cloned() else { return false };
        if self.edge_kept(&top) || self.edge.closing.as_ref().is_some_and(|(c, _)| *c == top) {
            return false;
        }
        self.edge.slid = Some(top);
        self.edge.track = Some(Track { slot, start: pos, time, last: pos, last_t: Instant::now(), vx: 0.0, active: false });
        true
    }

    pub fn edge_motion(&mut self, slot: TouchSlot, pos: Point<f64, Logical>, time: InputTime) -> bool {
        let Some(t) = self.edge.track.as_mut().filter(|t| t.slot == slot) else { return false };
        let now = Instant::now();
        let dt = now.duration_since(t.last_t).as_secs_f64().max(1e-3);
        t.vx = 0.6 * t.vx + 0.4 * (pos.x - t.last.x) / dt;
        t.last = pos;
        t.last_t = now;
        let (dx, dy) = (pos.x - t.start.x, (pos.y - t.start.y).abs());
        if !t.active {
            if dy > SLOP && dy > dx {
                // up or down along the edge: it's the app's
                let (start, t0) = (t.start, t.time);
                self.edge.track = None;
                self.edge.slid = None;
                self.edge_replay_down(slot, start, t0);
                if let Some(touch) = self.seat.get_touch() {
                    let under = self.surface_under(pos);
                    touch.motion(self, under, &MotionEvent { slot, location: pos, time });
                }
                return true;
            }
            if dx > SLOP {
                t.active = true;
                // Home under it from now on (edge_scene draws Home's layer behind the app)
                self.edge.home = self.shell_event("home");
                self.check_home_later();
            }
        }
        if !self.edge.track.as_ref().is_some_and(|t| t.active) || self.edge.landing.is_some() {
            return true; // confirmed already: the rest of this touch is ours and does nothing
        }
        self.edge.slide = dx.max(0.0).round() as i32;
        let frac = self.edge.slide as f64 / self.edge_width();
        if frac >= MORPH_FRAC - 0.05 {
            self.edge_ask(); // a little early, so the answer is there when the turn starts
        }
        self.place_windows();
        self.request_redraw();
        if frac >= CLOSE_FRAC {
            self.edge_confirm();
        }
        true
    }

    pub fn edge_up(&mut self, slot: TouchSlot, time: InputTime) -> bool {
        if !self.edge.track.as_ref().is_some_and(|t| t.slot == slot) {
            return false;
        }
        let t = self.edge.track.take().unwrap();
        if self.edge.landing.is_some() || self.edge.slid.is_none() {
            return true; // confirmed by the motion
        }
        if !t.active {
            // a tap on the edge: the app's
            self.edge.slid = None;
            self.edge_replay_down(slot, t.start, t.time);
            if let Some(touch) = self.seat.get_touch() {
                touch.up(self, &UpEvent { slot, serial: SERIAL_COUNTER.next_serial(), time });
            }
            return true;
        }
        if t.vx > FLICK {
            self.edge_ask();
            self.edge_confirm();
        } else {
            self.edge_spring_back();
        }
        true
    }

    pub fn edge_cancel(&mut self) {
        if self.edge.track.take().is_some_and(|t| t.active) && self.edge.slid.is_some() && self.edge.landing.is_none() {
            self.edge_spring_back();
        } else if self.edge.anim.is_none() && self.edge.landing.is_none() {
            self.edge.slid = None;
        }
    }

    /// confirmed: the rest of the way into the tile, and the app asked to close
    fn edge_confirm(&mut self) {
        let Some(w) = self.edge.slid.clone() else { return };
        tracing::info!("edge: close at {} px", self.edge.slide);
        let from = self.edge_turned();
        self.edge.landing = Some((from, Instant::now()));
        if let Some(t) = w.toplevel() {
            with_states(t.wl_surface(), |s| s.data_map.insert_if_missing(|| crate::close::Popped));
            t.send_close();
        }
        let _ = self.handle.insert_source(Timer::from_duration(Duration::from_millis(0)), |_, _, state| state.edge_land_step());
    }

    /// a frame of the landing; at the end the swipe is over and the app (if still there) kept away
    fn edge_land_step(&mut self) -> TimeoutAction {
        let Some((_, t0)) = self.edge.landing else { return TimeoutAction::Drop };
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        let flips = self.edge_flips();
        let total = LAND_MS + if flips { 2.0 * crate::flip::HALF_MS } else { 0.0 };
        let k = ms / total;
        // the tile shows again: at the flip's end (the same picture), or under the last fade
        let show = if flips { k >= 1.0 } else { k >= 0.8 };
        if show
            && let Some(a) = self.edge.ask.take()
        {
            let landed = matches!(a.target, Some(Some(_)));
            self.shell_event(&format!("docked {} {}", a.serial, if landed { 1 } else { 0 }));
            // the icon face stays until the shell has drawn its tile there
            if flips && let Some(Some(r)) = a.target {
                self.hand_over(a.icon.clone(), crate::flip::arr(r));
            }
        }
        self.request_redraw();
        if k < 1.0 {
            return TimeoutAction::ToDuration(Duration::from_millis(16));
        }
        self.edge.landing = None;
        self.edge.home = false; // Home stays: it's where the app went
        // and it must be there: the switcher's safety net (0.7 s on, Home drawn or made again)
        self.check_home_later();
        let Some(w) = self.edge.slid.take() else { return TimeoutAction::Drop };
        self.edge.closing = Some((w.clone(), self.edge.slide));
        self.edge.slide = 0;
        self.place_windows();
        let _ = self.handle.insert_source(Timer::from_duration(Duration::from_millis(REFUSE_MS)), move |_, _, state| {
            if !state.edge.closing.as_ref().is_some_and(|(c, _)| *c == w) {
                return TimeoutAction::Drop;
            }
            let (c, _) = state.edge.closing.take().unwrap();
            if c.alive() && state.space.elements().any(|e| *e == c) {
                // it said no: it's back, and Home steps aside for it
                tracing::info!("edge: still open, back");
                state.shell_event("raised edge");
            }
            state.place_windows();
            state.request_redraw();
            TimeoutAction::Drop
        });
        TimeoutAction::Drop
    }

    fn edge_spring_back(&mut self) {
        let running = self.edge.anim.is_some();
        self.edge.anim = Some((self.edge.slide as f64, Instant::now()));
        self.edge_undo_shell();
        if !running {
            let _ = self.handle.insert_source(Timer::from_duration(Duration::from_millis(0)), |_, _, state| state.edge_step());
        }
    }

    /// a step a frame, eased out, back to where it was
    fn edge_step(&mut self) -> TimeoutAction {
        let Some((from, t0)) = self.edge.anim else { return TimeoutAction::Drop };
        let k = (t0.elapsed().as_secs_f64() * 1000.0 / BACK_MS).min(1.0);
        let e = 1.0 - (1.0 - k).powi(3);
        self.edge.slide = (from * (1.0 - e)).round() as i32;
        self.place_windows();
        self.request_redraw();
        if k < 1.0 {
            return TimeoutAction::ToDuration(Duration::from_millis(16));
        }
        self.edge.anim = None;
        self.edge.slide = 0;
        self.edge.slid = None;
        TimeoutAction::Drop
    }

    /// the landing ends in a flip: there's a tile to land in and its image
    fn edge_flips(&self) -> bool {
        self.edge.ask.as_ref().is_some_and(|a| matches!(a.target, Some(Some(_))) && (a.icon.is_some() || a.icon_path.is_some()))
    }

    /// The grey a window closing by close.rs starts with: none (the swipe lands its own)
    pub fn edge_close_desat(&self, _w: &Window) -> f64 {
        0.0
    }

    // ---- each frame (render.rs) ----

    /// While a swipe is on: the app drawn from its snapshot in place of its own surfaces (grey,
    /// then turning into its icon), and Home's layer moved to just behind it; after it landed,
    /// its window kept out of sight until it goes. `space` is front to back.
    pub fn edge_scene(&mut self, renderer: &mut GlesRenderer, space: &mut Vec<OutputElement>) {
        let swiping = self.edge.track.as_ref().is_some_and(|t| t.active) || self.edge.anim.is_some() || self.edge.landing.is_some();
        let (w, draw) = match (&self.edge.slid, &self.edge.closing) {
            (Some(s), _) if swiping => (s.clone(), true),
            (_, Some((c, _))) => (c.clone(), false),
            _ => {
                self.edge.snap = None;
                return;
            }
        };
        let mut ids = Vec::new();
        if w.alive()
            && let Some(t) = w.toplevel()
        {
            with_surfaces_surface_tree(t.wl_surface(), |s, _| ids.push(Id::from_wayland_resource(s)));
        }
        let at = space.iter().position(|e| ids.contains(e.id()));
        if !draw {
            space.retain(|e| !ids.contains(e.id()));
            return;
        }
        let width = self.edge_width();
        // where the app is: its window slid aside (or, gone, where it was)
        let geo = self.space.element_geometry(&w).map(|g| g.to_f64());
        let Some(geo) = geo.or_else(|| {
            let a = self.output_area().to_f64();
            Some(Rectangle::new((a.loc.x + self.edge.slide as f64, a.loc.y).into(), a.size))
        }) else {
            return;
        };
        // Home's layer surfaces, if it's drawn
        let mut home_ids = Vec::new();
        if let Some(o) = self.output.as_ref() {
            let map = layer_map_for_output(o);
            if let Some(h) = map.layers().find(|l| l.namespace() == "titan-home") {
                if with_renderer_surface_state(h.wl_surface(), |s| s.buffer().is_some()).unwrap_or(false) {
                    with_surfaces_surface_tree(h.wl_surface(), |s, _| home_ids.push(Id::from_wayland_resource(s)));
                }
            }
        }
        // the look: grey as it slides, then turning back into its icon
        let turned = self.edge_turned();
        let slid_frac = self.edge.slide as f64 / width;
        let grey = if turned > 0.0 { 1.0 - turned } else { (slid_frac / MORPH_FRAC).clamp(0.0, 1.0) };
        let target = match self.edge.ask.as_ref().map(|a| (a.target, a.asked)) {
            Some((Some(Some(r)), _)) => Some(r),
            Some((None, asked)) if asked.elapsed().as_secs_f64() * 1000.0 < ASK_MS => None, // waiting: no turn yet
            _ => {
                // no tile: up off the top, a quarter of its size, from its middle
                let (tw, th) = (geo.size.w * 0.25, geo.size.h * 0.25);
                Some(Rectangle::new((geo.loc.x + (geo.size.w - tw) / 2.0, -th * 1.2).into(), (tw, th).into()))
            }
        };
        let e = if target.is_some() { ease_in_out(turned) } else { 0.0 };
        let to = target.unwrap_or(geo);
        let lerp = |x: f64, y: f64| x + (y - x) * e;
        let rect = [
            lerp(geo.loc.x, to.loc.x),
            lerp(geo.loc.y, to.loc.y),
            lerp(geo.size.w, to.size.w).max(1.0),
            lerp(geo.size.h, to.size.h).max(1.0),
        ];
        // the tile's image, uploaded once it's named
        if let Some(a) = self.edge.ask.as_mut()
            && a.icon.is_none()
            && let Some(path) = a.icon_path.take()
        {
            a.icon = crate::flip::load_tile(renderer, &path);
        }
        // landed: the flip (the app's face turning away, the icon's coming round)
        let flipping = match self.edge.landing {
            Some((_, t0)) if self.edge_flips() => {
                let ms = t0.elapsed().as_secs_f64() * 1000.0 - LAND_MS;
                (ms >= 0.0).then(|| crate::flip::phase(ms / (2.0 * crate::flip::HALF_MS)))
            }
            _ => None,
        };
        // landing without a flip: it fades into the tile over the last fifth, as close.rs's does
        let alpha = match self.edge.landing {
            Some((_, t0)) if !self.edge_flips() => 1.0 - ((t0.elapsed().as_secs_f64() * 1000.0 / LAND_MS - 0.8) / 0.2).clamp(0.0, 1.0),
            _ => 1.0,
        };
        // a fresh snapshot while the window lives; the last one after
        let fresh = w.alive() && crate::launch::snapshot(renderer, &w, &mut self.edge.snap).is_ok();
        // every stage drawn by the flip's shader (flat until it turns), so its look never changes
        if self.edge.flip_program.is_none() {
            match crate::flip::program(renderer) {
                Ok(p) => self.edge.flip_program = Some(p),
                Err(e) => tracing::warn!("flip shader: {e}"),
            }
        }
        let shot = match (flipping, &self.edge.flip_program, target) {
            (Some((second, angle)), Some(p), Some(to)) => {
                // landed: the app's face turning away, the icon's coming round
                let face = if second { self.edge.ask.as_ref().and_then(|a| a.icon.clone()) } else { self.edge.snap.clone() };
                face.map(|(tex, tsize)| {
                    OutputElement::Shell(crate::flip::face(renderer, p, &tex, tsize, true, crate::flip::arr(to), angle, if second { 0.0 } else { TILE_RADIUS }, 0.0, 1.0))
                })
            }
            (None, Some(p), _) if fresh || !w.alive() => self.edge.snap.clone().map(|(tex, tsize)| {
                OutputElement::Shell(crate::flip::face(renderer, p, &tex, tsize, true, rect, 0.0, TILE_RADIUS * grey.max(e), grey, alpha))
            }),
            _ => None,
        };
        // rebuild: what's in front of the app, the app (its snapshot, or as it is), Home, the rest
        let at = at.unwrap_or(0);
        let mut front = Vec::new();
        let mut app = Vec::new();
        let mut home = Vec::new();
        let mut rest = Vec::new();
        for (i, el) in std::mem::take(space).into_iter().enumerate() {
            if home_ids.contains(el.id()) {
                home.push(el);
            } else if ids.contains(el.id()) {
                if shot.is_none() {
                    app.push(el);
                }
            } else if i < at {
                front.push(el);
            } else {
                rest.push(el);
            }
        }
        space.extend(front);
        space.extend(shot);
        space.extend(app);
        space.extend(home);
        space.extend(rest);
    }
}
