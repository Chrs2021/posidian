//! The gesture and the app switcher: under the app, an ocean floor; the other apps, air bubbles.
//!
//! Swipe up from the bottom edge and the app squishes up like jelly, its bottom edge bowing and
//! its corners drawing in, into the top four-fifths of the screen; underneath it the sea floor
//! shows: water lit from above, sand, caustics. The other open apps rise off the sand as air
//! bubbles (each app small inside a silvery skin) and gather pressed up under the squished app,
//! in a row. Hold (the finger staying within HOLD_BOX px for HOLD_S, anywhere past HOLD_DY: a
//! tremor doesn't break it) and it stays, with a tick of the vibration motor to say the finger
//! can let go; let go early and the app springs back, jiggling (past a third, or flicked, it goes
//! Home with the shell running). The bubbles jostle along, bump into each other and wobble, as air
//! bubbles do; every few seconds one gets a nudge. Poke a bubble and its app comes up (the
//! bubble grows into the window). Pull a bubble away (any way): it stretches toward
//! your finger, and past POP_DIST radii it pops, as the lock screen's bubble does (gone at
//! once, a ring where its skin was, a spray of droplets flung out and falling, a tick of the
//! vibration motor, the pop sound), and its app is asked to close. A tap on the app
//! or the water goes back to the app you came from.
//!
//! They float the way the phone is held (sensors.rs): their lift points against real gravity,
//! so tilting the phone sideways sends them along the tray to the high side, and turning it upside
//! down lets them sink away from the app; a deliberate shake or twist leaves them lagging and
//! bumping (a tremor is filtered out). TITAN_COMP_TILT holds the tilt (screenshots).
//!
//! The compositor claims a touch that starts on the bottom edge before any app sees it, so no
//! strip takes the apps' taps: a touch that turns out to be a tap, or slides sideways, is replayed
//! to the app. TITAN_COMP_SOUNDS=0 keeps the pop (and the speaker's wake) quiet; TITAN_COMP_EDGE
//! sets the band (nested in Weston, whose own Home strip takes the bottom 16 px, use 48).
use std::time::Instant;

use smithay::{
    backend::{
        allocator::Fourcc,
        input::{InputTime, TouchSlot},
        renderer::{
            Bind, Color32F, Frame, ImportMem, Offscreen, Renderer,
            element::{
                AsRenderElements, Element, Id, Kind, RenderElement, surface::WaylandSurfaceRenderElement,
                texture::TextureRenderElement,
            },
            gles::{
                GlesPixelProgram, GlesRenderer, GlesTexProgram, GlesTexture, Uniform, UniformName, UniformType,
                element::{PixelShaderElement, TextureShaderElement},
            },
        },
    },
    desktop::Window,
    input::touch::{DownEvent, UpEvent},
    utils::{Buffer, IsAlive, Logical, Physical, Point, Rectangle, SERIAL_COUNTER, Scale, Size, Transform},
    wayland::{compositor::with_states, shell::xdg::XdgToplevelSurfaceData},
};

use crate::{
    Comp, label,
    bubble::{BUBBLE_SHADER, Membrane, REFRACT_SHADER, SPRAY_SHADER, SQUISH_SHADER, ocean_shader},
};

smithay::backend::renderer::element::render_elements! {
    pub ShellElement<=GlesRenderer>;
    Pixel=PixelShaderElement,
    Bubble=TextureShaderElement,
    Label=TextureRenderElement<GlesTexture>,
    Surface=WaylandSurfaceRenderElement<GlesRenderer>,
}

const EDGE: f64 = 24.0; // px: the bottom edge's band that starts the gesture (TITAN_COMP_EDGE)
const SLOP: f64 = 12.0; // px a press may travel and still be a tap
const PULL: f64 = 320.0; // px of swipe for a full bubble
const HOLD_DY: f64 = 40.0; // a hold counts once this far up ...
const HOLD_BOX: f64 = 48.0; // ... the finger's travel staying within this many px (up and down) ...
const HOLD_S: f64 = 0.22; // ... for this long: a tremor shakes it inside the box, it still holds
const OPEN_FRAC: f64 = 0.35; // released past this: open anyway
const FLICK: f64 = 700.0; // or flicked up this fast (px/s)
const POP_DIST: f64 = 1.7; // pulled this many radii from its place: pops (the lock bubble's 2.4 needs more room than the tray has)
const POP_S: f64 = 0.6; // popped: the ring (0.35 s) and the spray (0.55 s), as the lock screen's
const POP_RING_S: f64 = 0.35;
const POP_DROP_S: f64 = 0.55;
const POP_DROPS: usize = 22;
const POP_G: f64 = 1400.0; // px/s²: the spray falls
const OPEN_S: f64 = 0.22;
const RAISE_S: f64 = 0.28;
const HALF: f64 = 2.0; // a bubble's element: this many radii each way (room to bulge)
const TEX_SCALE: f64 = 0.5; // apps are drawn into their bubbles at half size
const TRAY: f64 = 0.2; // the tray: this fraction of the screen's height, at the bottom
const BUOY: f64 = 520.0; // px/s²: the bubbles' lift
const SQUISH_K: f64 = 140.0; // the jelly's spring ...
const SQUISH_D: f64 = 10.0; // ... and damping: a little overshoot, a jiggle
const NUDGE_S: f64 = 2.6; // a bubble gets a sideways nudge about this often

enum Phase {
    Closed,
    /// the finger on the edge; `active` once it moved up past SLOP
    Swipe(Swipe),
    /// progress animating from `from` to 1
    Opening { t0: Instant, from: f64 },
    Open,
    /// a poked bubble growing back into its app
    Raising { window: Window, t0: Instant },
    /// back to `self.from` (a cancelled swipe, a tap on the water, the last bubble popped)
    Closing { t0: Instant, from: f64 },
}

struct Swipe {
    slot: Option<TouchSlot>, // None: a scripted swipe (TITAN_COMP_SCRIPT)
    start: Point<f64, Logical>,
    time: InputTime,
    last: Point<f64, Logical>,
    last_t: Instant,
    vy: f64,
    /// the finger's lowest and highest y since when it has stayed within HOLD_BOX
    dwell: Option<(f64, f64, Instant)>,
    active: bool,
}

struct Grab {
    slot: Option<TouchSlot>,
    start: [f64; 2],
    dragging: bool,
}

pub struct Bubble {
    pub window: Window,
    anchor: [f64; 2],
    pos: [f64; 2],
    vel: [f64; 2],
    drag: Option<[f64; 2]>,
    r: f64,
    mem: Membrane,
    phase: (f64, f64),
    tex: Option<(GlesTexture, Size<i32, Buffer>)>,
    grab: Option<Grab>,
    popped: Option<Instant>,
    /// popped: where it was, its radius, and the spray (x, y, vx, vy, r) flung from its skin
    spray: Option<([f64; 2], f64, Vec<[f64; 5]>)>,
    /// hit another bubble: the dent springs back after a moment
    bumped: Option<Instant>,
    /// its app's name, rasterized (label.rs)
    label: Option<(String, GlesTexture, Size<i32, Buffer>)>,
}

pub struct Switcher {
    phase: Phase,
    bubbles: Vec<Bubble>,
    from: Option<Window>,
    progress: f64,
    last_step: Option<Instant>,
    opened: Instant,
    empty_press: Option<(Option<TouchSlot>, [f64; 2])>,
    tex_prog: Option<GlesTexProgram>,
    pix_prog: Option<GlesPixelProgram>,
    spray_prog: Option<GlesPixelProgram>,
    sounds: bool,
    flip: bool,
    edge: f64,
    /// the app the swipe squished, live
    card_tex: Option<(GlesTexture, Size<i32, Buffer>)>,
    squish_prog: Option<GlesTexProgram>,
    refract_prog: Option<GlesTexProgram>,
    /// what the bubbles see: the sea and the squished app, drawn offscreen each frame
    scene_tex: Option<(GlesTexture, Size<i32, Buffer>)>,
    squash: f64,
    squash_v: f64,
    next_nudge: f64,
    seed: u64,
    motion: crate::sensors::Motion,
    motion_on: bool,
}

impl Default for Switcher {
    fn default() -> Self {
        Switcher {
            phase: Phase::Closed,
            bubbles: Vec::new(),
            from: None,
            progress: 0.0,
            last_step: None,
            opened: Instant::now(),
            empty_press: None,
            tex_prog: None,
            pix_prog: None,
            spray_prog: None,
            sounds: std::env::var("TITAN_COMP_SOUNDS").map_or(true, |v| v != "0"),
            flip: std::env::var("TITAN_COMP_TEX_FLIP").is_ok_and(|v| v == "1"),
            edge: std::env::var("TITAN_COMP_EDGE").ok().and_then(|v| v.parse().ok()).unwrap_or(EDGE),
            card_tex: None,
            squish_prog: None,
            refract_prog: None,
            scene_tex: None,
            squash: 0.0,
            squash_v: 0.0,
            next_nudge: NUDGE_S,
            motion: Default::default(),
            motion_on: false,
            seed: 0x9e37_79b9_7f4a_7c15,
        }
    }
}

fn ease(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

fn dist(a: [f64; 2], b: [f64; 2]) -> f64 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt()
}

/// a tick of the vibration motor (titan-vibrate; TITAN_COMP_VIBRATE=0 keeps it still)
pub fn vibrate() {
    const V: &str = "/usr/local/bin/titan-vibrate";
    if std::env::var("TITAN_COMP_VIBRATE").is_ok_and(|v| v == "0") || !std::path::Path::new(V).exists() {
        return;
    }
    if let Ok(mut c) = std::process::Command::new(V).arg("tick").stdin(std::process::Stdio::null()).spawn() {
        std::thread::spawn(move || {
            let _ = c.wait();
        });
    }
}

fn sound(on: bool, name: &str) {
    if on {
        let _ = std::process::Command::new("pw-play")
            .arg(format!("/usr/local/share/titan/sounds/{name}.wav"))
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
}

/// The tray (the bottom TRAY of the output) and n bubbles in one row across it: the radius
/// fits the tray's height or the row's width, whichever is tighter
fn layout(n: usize, out: Rectangle<i32, Logical>) -> (Vec<[f64; 2]>, f64) {
    if n == 0 {
        return (Vec::new(), 0.0);
    }
    let (w, h) = (out.size.w as f64, out.size.h as f64);
    let tray_h = h * TRAY;
    let cw = w / n as f64;
    let r = (0.40 * tray_h).min(0.40 * cw);
    let y = out.loc.y as f64 + h - tray_h / 2.0;
    ((0..n).map(|i| [out.loc.x as f64 + cw * (i as f64 + 0.5), y]).collect(), r)
}

impl Bubble {
    /// it pops as the lock screen's bubble does: gone at once, a ring where its skin was, 22
    /// droplets flung outward from the skin, more so the way it was pulled (`pull`, an angle),
    /// and a tick of the vibration motor
    fn pop(&mut self, pull: f64) {
        self.grab = None;
        self.drag = None;
        self.popped = Some(Instant::now());
        let mut seed = (self.pos[0] * 7919.0 + self.pos[1] * 104729.0) as u64 | 1;
        let mut rand = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let drops = (0..POP_DROPS)
            .map(|i| {
                let a = std::f64::consts::TAU * i as f64 / POP_DROPS as f64 + (rand() % 100) as f64 / 300.0;
                let v = 260.0 + (rand() % 380) as f64;
                [
                    self.pos[0] + self.r * a.cos(),
                    self.pos[1] + self.r * a.sin(),
                    v * a.cos() + 160.0 * pull.cos(),
                    v * a.sin() + 160.0 * pull.sin() - 120.0,
                    3.0 + (rand() % 7) as f64,
                ]
            })
            .collect();
        self.spray = Some((self.pos, self.r, drops));
        vibrate();
    }
}

impl Switcher {
    pub fn visible(&self) -> bool {
        match &self.phase {
            Phase::Closed => false,
            Phase::Swipe(s) => s.active,
            _ => true,
        }
    }

    /// claims every touch while shown
    fn shown(&self) -> bool {
        !matches!(self.phase, Phase::Closed | Phase::Swipe(_))
    }

    fn bubble_at(&self, p: [f64; 2]) -> Option<usize> {
        // the grabbed one, then the rest from the top (drawn last first)
        (0..self.bubbles.len())
            .rev()
            .filter(|&i| self.bubbles[i].popped.is_none())
            .find(|&i| dist(self.bubbles[i].pos, p) < self.bubbles[i].r * 1.05)
    }
}

impl Comp {
    fn rebuild_bubbles(&mut self) {
        let Some(out) = self.output.as_ref().and_then(|o| self.space.output_geometry(o)) else { return };
        // the other apps, the most recent first (the lifted one is the card)
        let from = self.switcher.from.clone();
        let windows: Vec<Window> =
            self.app_windows().rev().filter(|w| Some(*w) != from.as_ref()).cloned().collect();
        let (anchors, r) = layout(windows.len(), out);
        let mut old = std::mem::take(&mut self.switcher.bubbles);
        for (i, w) in windows.into_iter().enumerate() {
            let b = match old.iter().position(|b| b.window == w) {
                Some(p) => {
                    let mut b = old.swap_remove(p);
                    b.anchor = anchors[i];
                    b.r = r;
                    b.grab = None;
                    b.drag = None;
                    b.popped = None;
                    b
                }
                None => Bubble {
                    window: w,
                    anchor: anchors[i],
                    // they rise off the floor, one after another
                    pos: [anchors[i][0], (out.loc.y + out.size.h) as f64 + r * 1.2 + i as f64 * 45.0],
                    vel: [0.0, -60.0],
                    drag: None,
                    r,
                    mem: Membrane::default(),
                    phase: (i as f64 * 1.7, i as f64 * 2.9 + 0.5),
                    tex: None,
                    grab: None,
                    popped: None,
                    spray: None,
                    bumped: None,
                    label: None,
                },
            };
            self.switcher.bubbles.push(b);
        }
    }

    fn open_switcher(&mut self) {
        let from = self.switcher.progress;
        self.switcher.phase = Phase::Opening { t0: Instant::now(), from };
        self.switcher.opened = Instant::now();
    }

    fn close_switcher(&mut self) {
        let from = self.switcher.progress;
        self.switcher.phase = Phase::Closing { t0: Instant::now(), from };
    }

    fn finish_switcher(&mut self, raise: Option<Window>) {
        self.switcher.phase = Phase::Closed;
        self.switcher.progress = 0.0;
        self.switcher.bubbles.clear();
        self.switcher.card_tex = None;
        self.switcher.motion.stop();
        self.switcher.motion_on = false;
        self.switcher.squash = 0.0;
        self.switcher.squash_v = 0.0;
        self.switcher.empty_press = None;
        if let Some(w) = raise.or(self.switcher.from.take()).filter(|w| w.alive()) {
            self.space.raise_element(&w, true);
        }
        self.switcher.from = None;
        self.place_windows();
        self.refocus();
    }

    /// a bubble was picked: its app grows back to the screen. Home may be up over the windows
    /// (the switcher opened from it): the shell is told `raised ID` now, while the switcher
    /// covers the screen, and takes Home away, so the app is what's left when it closes
    fn start_raise(&mut self, w: Window) {
        let id = crate::shell_ipc::app_id(&w);
        self.home_away = self.home_away.wrapping_add(1);
        tracing::info!("switcher: raise {id}");
        self.shell_event(&format!("raised {id}"));
        self.switcher.phase = Phase::Raising { window: w, t0: Instant::now() };
    }

    fn replay_down(&mut self, slot: TouchSlot, pos: Point<f64, Logical>, time: InputTime) {
        let Some(touch) = self.seat.get_touch() else { return };
        let under = self.surface_under(pos);
        let serial = SERIAL_COUNTER.next_serial();
        touch.down(self, under, &DownEvent { slot, location: pos, serial, time });
    }

    // ---- touch (and the pointer as touch slot None), from input.rs: true if claimed ----

    pub fn switcher_down(&mut self, slot: Option<TouchSlot>, pos: Point<f64, Logical>, time: InputTime) -> bool {
        let p = [pos.x, pos.y];
        if self.switcher.shown() {
            if matches!(self.switcher.phase, Phase::Open | Phase::Opening { .. }) {
                if let Some(i) = self.switcher.bubble_at(p) {
                    let b = &mut self.switcher.bubbles[i];
                    b.grab = Some(Grab { slot, start: p, dragging: false });
                    b.mem.poke(p[0] - b.pos[0], p[1] - b.pos[1], b.r);
                    // the grabbed bubble is drawn on top
                    let b = self.switcher.bubbles.remove(i);
                    self.switcher.bubbles.push(b);
                    sound(self.switcher.sounds, "wake");
                } else {
                    self.switcher.empty_press = Some((slot, p));
                }
            }
            return true;
        }
        let Some(slot) = slot else { return false };
        // a world up: its own swipe goes Home (world.rs); and no switcher while its session
        // runs, from Home either: the edge's tap goes on to Home as usual
        if self.world_up() || self.world_session() {
            return false;
        }
        if !matches!(self.switcher.phase, Phase::Closed) || self.app_windows().next().is_none() {
            return false;
        }
        let Some(out) = self.output.as_ref().and_then(|o| self.space.output_geometry(o)) else {
            return false;
        };
        if pos.y < (out.loc.y + out.size.h) as f64 - self.switcher.edge {
            return false;
        }
        // over an app, it's lifted as the card and the others become bubbles; from Home (the apps
        // all behind it) nothing is lifted: every app is a bubble (2026-11-28)
        self.switcher.from = if self.home_up() { None } else { self.app_windows().last().cloned() };
        self.switcher.phase = Phase::Swipe(Swipe {
            slot: Some(slot),
            start: pos,
            time,
            last: pos,
            last_t: Instant::now(),
            vy: 0.0,
            dwell: None,
            active: false,
        });
        true
    }

    pub fn switcher_motion(&mut self, slot: Option<TouchSlot>, pos: Point<f64, Logical>, time: InputTime) -> bool {
        let p = [pos.x, pos.y];
        if self.switcher.shown() {
            let mut pop = None;
            for (i, b) in self.switcher.bubbles.iter_mut().enumerate() {
                let Some(g) = b.grab.as_mut().filter(|g| g.slot == slot) else { continue };
                let d = [p[0] - g.start[0], p[1] - g.start[1]];
                let moved = (d[0] * d[0] + d[1] * d[1]).sqrt();
                if !g.dragging && moved > SLOP {
                    g.dragging = true;
                }
                if g.dragging {
                    // the body follows a little; the skin stretches toward the finger
                    b.drag = Some([b.anchor[0] + d[0] * 0.45, b.anchor[1] + d[1] * 0.45]);
                    let ang = (p[1] - b.pos[1]).atan2(p[0] - b.pos[0]);
                    b.mem.pull(ang, 0.55 * moved / b.r);
                    if dist(p, b.anchor) > POP_DIST * b.r {
                        pop = Some(i);
                    }
                } else {
                    b.mem.poke(p[0] - b.pos[0], p[1] - b.pos[1], b.r);
                }
            }
            if let Some(i) = pop {
                let b = &mut self.switcher.bubbles[i];
                b.pop((p[1] - b.pos[1]).atan2(p[0] - b.pos[0]));
                if let Some(t) = b.window.toplevel() {
                    smithay::wayland::compositor::with_states(t.wl_surface(), |s| s.data_map.insert_if_missing(|| crate::close::Popped));
                    t.send_close();
                }
                tracing::info!("switcher: popped {:?}", b.window.toplevel().map(|t| t.wl_surface().clone()));
                sound(self.switcher.sounds, "pop");
            }
            if let Some((s, start)) = self.switcher.empty_press
                && s == slot
                && dist(start, p) > SLOP
            {
                self.switcher.empty_press = None;
            }
            return true;
        }
        let mut replay = None;
        let mut open = false;
        let Phase::Swipe(sw) = &mut self.switcher.phase else { return false };
        if sw.slot.is_none() || sw.slot != slot {
            return false;
        }
        let now = Instant::now();
        let dt = now.duration_since(sw.last_t).as_secs_f64().max(1e-3);
        sw.vy = 0.6 * sw.vy + 0.4 * (pos.y - sw.last.y) / dt;
        sw.last = pos;
        sw.last_t = now;
        let (dx, dy) = (pos.x - sw.start.x, sw.start.y - pos.y);
        if !sw.active {
            if dx.abs() > SLOP && dx.abs() > dy {
                // sideways along the edge: it's the app's
                replay = sw.slot.map(|s| (s, sw.start, sw.time));
            } else if dy > SLOP {
                sw.active = true;
            }
        }
        if sw.active {
            self.switcher.progress = (dy / PULL).clamp(0.0, 1.0);
            // held: the finger kept within a box (its middle follows a slow drift), not still
            // to the pixel: a tremor's quick small moves don't reset it
            sw.dwell = match sw.dwell {
                _ if dy <= HOLD_DY => None,
                Some((lo, hi, t)) if hi.max(pos.y) - lo.min(pos.y) <= HOLD_BOX => Some((lo.min(pos.y), hi.max(pos.y), t)),
                _ => Some((pos.y, pos.y, now)),
            };
            if let Some((_, _, since)) = sw.dwell {
                open = now.duration_since(since).as_secs_f64() > HOLD_S;
            }
        }
        if let Some((slot, start, t)) = replay {
            self.switcher.phase = Phase::Closed;
            self.switcher.from = None;
            self.replay_down(slot, start, t);
            if let Some(touch) = self.seat.get_touch() {
                let under = self.surface_under(pos);
                touch.motion(self, under, &smithay::input::touch::MotionEvent { slot, location: pos, time });
            }
            return true;
        }
        if open {
            // locked in: a tick says the finger can let go
            vibrate();
            tracing::info!("switcher: held, open");
            self.rebuild_bubbles();
            self.open_switcher();
        } else if self.switcher.bubbles.is_empty() && self.switcher.visible() {
            self.rebuild_bubbles();
        }
        true
    }

    pub fn switcher_up(&mut self, slot: Option<TouchSlot>, time: InputTime) -> bool {
        if self.switcher.shown() {
            let mut raise = None;
            for b in self.switcher.bubbles.iter_mut() {
                let Some(g) = b.grab.take_if(|g| g.slot == slot) else { continue };
                b.mem.release();
                b.drag = None;
                if !g.dragging {
                    raise = Some(b.window.clone());
                }
            }
            if let Some(w) = raise {
                self.start_raise(w);
            } else if let Some((s, _)) = self.switcher.empty_press
                && s == slot
            {
                self.switcher.empty_press = None;
                self.close_switcher();
            }
            return true;
        }
        let Phase::Swipe(sw) = &self.switcher.phase else { return false };
        if sw.slot.is_none() || sw.slot != slot {
            return false;
        }
        if !sw.active {
            // a tap on the edge: the app's
            let (s, start, t) = (sw.slot.unwrap(), sw.start, sw.time);
            self.switcher.phase = Phase::Closed;
            self.switcher.from = None;
            self.replay_down(s, start, t);
            if let Some(touch) = self.seat.get_touch() {
                touch.up(self, &UpEvent { slot: s, serial: SERIAL_COUNTER.next_serial(), time });
            }
            return true;
        }
        if self.switcher.progress > OPEN_FRAC || sw.vy < -FLICK {
            // let go without holding: Home (the shell's), else the switcher as before. On Home
            // already, going Home would do nothing: the swipe shows the apps behind it (2026-11-28)
            if self.shell_connected() && !self.home_up() {
                self.close_switcher();
                self.shell_event("home");
                    self.check_home_later();
            } else {
                self.rebuild_bubbles();
                self.open_switcher();
            }
        } else {
            self.close_switcher();
        }
        true
    }

    /// the session locked: the switcher goes at once, nothing raised
    pub fn switcher_reset(&mut self) {
        if !matches!(self.switcher.phase, Phase::Closed) {
            self.finish_switcher(None);
        }
    }

    pub fn switcher_cancel(&mut self) {
        if let Phase::Swipe(_) = self.switcher.phase {
            self.close_switcher();
        }
        for b in self.switcher.bubbles.iter_mut() {
            b.grab = None;
            b.drag = None;
            b.mem.release();
        }
    }

    /// TITAN_COMP_DEMO=switcher: open it without a finger (screenshots, timing)
    pub fn switcher_demo_open(&mut self) {
        if matches!(self.switcher.phase, Phase::Closed) && self.app_windows().next().is_some() {
            self.switcher.from = self.app_windows().last().cloned();
            self.rebuild_bubbles();
            self.open_switcher();
        }
    }

    /// One step of TITAN_COMP_SCRIPT (screenshots without a finger): `swipe=P` (the top app
    /// shrunk P of the way to its bubble), `open`, `poke=I[,X,Y]` (bubble I pressed X, Y radii
    /// from its middle), `pull=I,D,A` (bubble I pulled D radii toward angle A, radians, y down),
    /// `pop=I` (it bursts and its app is asked to close), `release`, `raise=I`, `close`,
    /// `tilt=X,Y` (hold the screen's up there: x right, y down; 0,-1 upright)
    pub fn switcher_script(&mut self, step: &str) {
        let (name, arg) = step.split_once('=').unwrap_or((step, ""));
        let v: Vec<f64> = arg.split(',').filter_map(|x| x.trim().parse().ok()).collect();
        let at = |k: usize, d: f64| v.get(k).copied().unwrap_or(d);
        let i = at(0, 0.0) as usize;
        match name {
            "swipe" => {
                let Some(top) = self.app_windows().last().cloned() else { return };
                self.switcher.from = Some(top);
                let p: Point<f64, Logical> = (0.0, 0.0).into();
                self.switcher.phase = Phase::Swipe(Swipe {
                    slot: None,
                    start: p,
                    time: InputTime::now(),
                    last: p,
                    last_t: Instant::now(),
                    vy: 0.0,
                    dwell: None,
                    active: true,
                });
                self.switcher.progress = at(0, 0.5).clamp(0.0, 1.0);
                self.rebuild_bubbles();
            }
            // a quick swipe up let go without holding: Home (the shell's), as switcher_up does
            "flick" => {
                if self.shell_connected() {
                    self.close_switcher();
                    self.shell_event("home");
                    self.check_home_later();
                }
            }
            "open" => {
                if matches!(self.switcher.phase, Phase::Closed) {
                    self.switcher_demo_open();
                } else {
                    if self.switcher.bubbles.is_empty() {
                        self.rebuild_bubbles();
                    }
                    self.open_switcher();
                }
            }
            "poke" => {
                if let Some(b) = self.switcher.bubbles.get_mut(i) {
                    let r = b.r;
                    b.mem.poke(at(1, 0.5) * r, at(2, 0.0) * r, r);
                }
            }
            "pull" => {
                if let Some(b) = self.switcher.bubbles.get_mut(i) {
                    let (d, a) = (at(1, 1.5), at(2, -0.6));
                    b.grab = Some(Grab { slot: None, start: b.anchor, dragging: true });
                    let moved = [d * b.r * a.cos(), d * b.r * a.sin()];
                    b.drag = Some([b.anchor[0] + moved[0] * 0.45, b.anchor[1] + moved[1] * 0.45]);
                    b.mem.pull(a, 0.55 * d);
                }
            }
            "pop" => {
                if let Some(b) = self.switcher.bubbles.get_mut(i) {
                    b.pop(at(2, -0.6));
                    if let Some(t) = b.window.toplevel() {
                        smithay::wayland::compositor::with_states(t.wl_surface(), |s| s.data_map.insert_if_missing(|| crate::close::Popped));
                        t.send_close();
                    }
                }
            }
            "release" => {
                for b in self.switcher.bubbles.iter_mut() {
                    b.grab = None;
                    b.drag = None;
                    b.mem.release();
                }
            }
            "raise" => {
                if let Some(w) = self.switcher.bubbles.get(i).map(|b| b.window.clone()) {
                    self.start_raise(w);
                }
            }
            "close" => self.close_switcher(),
            "tilt" => self.switcher.motion.hold([at(0, 0.0), at(1, -1.0)]),
            _ => tracing::warn!("script: unknown step {step:?}"),
        }
    }

    // ---- each frame ----

    /// Advance the animations and physics, draw each app into its bubble's texture, and return
    /// the elements to draw over the scene (front to back). Empty when closed.
    pub fn switcher_elements(&mut self, renderer: &mut GlesRenderer) -> Vec<ShellElement> {
        if !self.switcher.visible() {
            self.switcher.last_step = None;
            return Vec::new();
        }
        let now = Instant::now();
        let dt = self.switcher.last_step.map_or(1.0 / 60.0, |t| now.duration_since(t).as_secs_f64());
        self.switcher.last_step = Some(now);
        let work = self.work_area();

        // the phase's progress
        let mut done: Option<Option<Window>> = None;
        let mut raise_k = 0.0;
        match &self.switcher.phase {
            Phase::Opening { t0, from } => {
                let k = ease(now.duration_since(*t0).as_secs_f64() / OPEN_S);
                self.switcher.progress = from + (1.0 - from) * k;
                if k >= 1.0 {
                    self.switcher.phase = Phase::Open;
                }
            }
            Phase::Closing { t0, from } => {
                let k = ease(now.duration_since(*t0).as_secs_f64() / OPEN_S);
                self.switcher.progress = from * (1.0 - k);
                if k >= 1.0 {
                    done = Some(None);
                }
            }
            Phase::Raising { window, t0 } => {
                raise_k = ease(now.duration_since(*t0).as_secs_f64() / RAISE_S);
                if raise_k >= 1.0 {
                    done = Some(Some(window.clone()));
                }
            }
            _ => {}
        }
        if let Some(raise) = done {
            self.finish_switcher(raise);
            return Vec::new();
        }

        let Some(out) = self.output.as_ref().and_then(|o| self.space.output_geometry(o)) else {
            return Vec::new();
        };

        // bubbles: gone windows and finished pops leave; the rest close ranks
        let before = self.switcher.bubbles.len();
        self.switcher
            .bubbles
            .retain(|b| b.window.alive() && b.popped.is_none_or(|t| now.duration_since(t).as_secs_f64() < POP_S));
        if self.switcher.bubbles.len() != before {
            let (anchors, r) = layout(self.switcher.bubbles.len(), out);
            for (b, a) in self.switcher.bubbles.iter_mut().zip(anchors) {
                b.anchor = a;
                b.r = r;
            }
        }
        if self.switcher.from.as_ref().is_some_and(|w| !w.alive()) {
            self.switcher.from = None;
            if self.switcher.bubbles.is_empty() && self.switcher.shown() {
                self.close_switcher();
            }
        }

        // the jelly: the squish follows the swipe on a spring, so it overshoots and jiggles
        let h = dt.min(0.05);
        let target = if matches!(self.switcher.phase, Phase::Raising { .. }) { 1.0 } else { self.switcher.progress };
        let sq = &mut self.switcher;
        sq.squash_v += (SQUISH_K * (target - sq.squash) - SQUISH_D * sq.squash_v) * h;
        sq.squash += sq.squash_v * h;
        // the squished app's bottom edge, as fractions of the work area: down to the tray's top
        let full_sy = ((out.loc.y as f64 + out.size.h as f64 * (1.0 - TRAY)) - work.loc.y as f64) / work.size.h as f64;
        let squash = self.switcher.squash.clamp(-0.15, 1.2);
        let sy = 1.0 - (1.0 - full_sy) * squash;
        let bow = 0.035 * squash.max(0.0) + 0.004 * self.switcher.squash_v.clamp(-6.0, 6.0);
        let ceiling = |x: f64| {
            let cx = (x - (work.loc.x as f64 + work.size.w as f64 / 2.0)) / (work.size.w as f64 / 2.0);
            work.loc.y as f64 + work.size.h as f64 * (sy + bow.max(0.0) * (1.0 - cx * cx).max(0.0))
        };

        // how the phone is held: the lift points against gravity (flat on a table, they still
        // float up under the app, a little more gently)
        if !self.switcher.motion_on {
            self.switcher.motion.start();
            self.switcher.motion_on = true;
        }
        let feel = self.switcher.motion.feel(dt);
        let base = [0.0, -0.6];
        let held = ((feel.up[0] * feel.up[0] + feel.up[1] * feel.up[1]).sqrt() / 0.5).min(1.0);
        let lift = [base[0] + (feel.up[0] - base[0]) * held, base[1] + (feel.up[1] - base[1]) * held];
        // tilted sideways, their places stop holding them: they slide to the high side
        let kx = 3.0 * (1.0 - (lift[0].abs() * 2.5).min(1.0));

        // the bubbles: buoyant, pressed up under the app, roaming sideways, bumping
        let t = now.duration_since(self.switcher.opened).as_secs_f64();
        let n = self.switcher.bubbles.len();
        let (x0, x1) = (out.loc.x as f64, (out.loc.x + out.size.w) as f64);
        if t > self.switcher.next_nudge && n > 1 {
            // a sideways nudge to one of them (xorshift: no rand crate)
            let mut x = self.switcher.seed;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.switcher.seed = x;
            let i = (x % n as u64) as usize;
            let dir = if x & 0x100 == 0 { 1.0 } else { -1.0 };
            let b = &mut self.switcher.bubbles[i];
            if b.grab.is_none() {
                b.vel[0] += dir * (360.0 + (x >> 20 & 0xff) as f64);
            }
            self.switcher.next_nudge = t + NUDGE_S * (0.6 + ((x >> 32) & 0xff) as f64 / 320.0);
        }
        for i in 0..n {
            let b = &self.switcher.bubbles[i];
            let acc = if let Some(d) = b.drag {
                [30.0 * (d[0] - b.pos[0]) - 9.0 * b.vel[0], 30.0 * (d[1] - b.pos[1]) - 9.0 * b.vel[1]]
            } else {
                let tx = b.anchor[0] + 10.0 * (0.53 * t + b.phase.0).sin();
                // the lift, the phone's shove felt the other way, and a twist they lag behind
                [
                    kx * (tx - b.pos[0]) - 1.4 * b.vel[0] + BUOY * 1.2 * lift[0] - 40.0 * feel.shove[0]
                        - 500.0 * feel.spin,
                    BUOY * lift[1] - 2.6 * b.vel[1] - 40.0 * feel.shove[1],
                ]
            };
            let ceil = ceiling(b.pos[0]);
            let b = &mut self.switcher.bubbles[i];
            b.vel = [b.vel[0] + acc[0] * h, b.vel[1] + acc[1] * h];
            b.pos = [b.pos[0] + b.vel[0] * h, b.pos[1] + b.vel[1] * h];
            if b.drag.is_some() {
                continue;
            }
            // under the app: it stops there, and a fast one flattens its top on arrival
            let top = ceil + b.r * 1.04 + 2.0;
            if b.pos[1] < top {
                b.pos[1] = top;
                if b.vel[1] < -90.0 {
                    b.mem.poke(0.0, -b.r, b.r);
                    b.bumped = Some(now);
                }
                b.vel[1] = -0.25 * b.vel[1];
            }
            // the screen's bottom (upside down, they sink there)
            let y1 = (out.loc.y + out.size.h) as f64;
            if b.pos[1] + b.r > y1 && b.vel[1] > 0.0 {
                b.pos[1] = y1 - b.r;
                if b.vel[1] > 90.0 {
                    b.mem.poke(0.0, b.r, b.r);
                    b.bumped = Some(now);
                }
                b.vel[1] = -0.3 * b.vel[1];
            }
            // the screen's sides
            if b.pos[0] - b.r < x0 && b.vel[0] < 0.0 {
                b.pos[0] = x0 + b.r;
                if b.vel[0] < -60.0 {
                    b.mem.poke(-b.r, 0.0, b.r);
                    b.bumped = Some(now);
                }
                b.vel[0] = -0.55 * b.vel[0];
            } else if b.pos[0] + b.r > x1 && b.vel[0] > 0.0 {
                b.pos[0] = x1 - b.r;
                if b.vel[0] > 60.0 {
                    b.mem.poke(b.r, 0.0, b.r);
                    b.bumped = Some(now);
                }
                b.vel[0] = -0.55 * b.vel[0];
            }
        }
        // collisions between neighbours: they bounce apart and each dents where it was hit
        for i in 0..n {
            for j in i + 1..n {
                let (a, b) = (&self.switcher.bubbles[i], &self.switcher.bubbles[j]);
                if a.popped.is_some() || b.popped.is_some() {
                    continue;
                }
                let d = [b.pos[0] - a.pos[0], b.pos[1] - a.pos[1]];
                let dist = (d[0] * d[0] + d[1] * d[1]).sqrt().max(1.0);
                let overlap = a.r + b.r + 2.0 - dist;
                if overlap <= 0.0 {
                    continue;
                }
                let nrm = [d[0] / dist, d[1] / dist];
                let closing = (a.vel[0] - b.vel[0]) * nrm[0] + (a.vel[1] - b.vel[1]) * nrm[1];
                let (ga, gb) = (a.grab.is_some(), b.grab.is_some());
                let impulse = if closing > 0.0 { 0.8 * closing } else { 0.0 };
                let push = overlap * 0.5;
                let a = &mut self.switcher.bubbles[i];
                if !ga {
                    a.pos = [a.pos[0] - nrm[0] * push, a.pos[1] - nrm[1] * push];
                    a.vel = [a.vel[0] - nrm[0] * impulse, a.vel[1] - nrm[1] * impulse];
                    if closing > 40.0 {
                        let r = a.r;
                        a.mem.poke(nrm[0] * r, nrm[1] * r, r);
                        a.bumped = Some(now);
                    }
                }
                let b = &mut self.switcher.bubbles[j];
                if !gb {
                    b.pos = [b.pos[0] + nrm[0] * push, b.pos[1] + nrm[1] * push];
                    b.vel = [b.vel[0] + nrm[0] * impulse, b.vel[1] + nrm[1] * impulse];
                    if closing > 40.0 {
                        let r = b.r;
                        b.mem.poke(-nrm[0] * r, -nrm[1] * r, r);
                        b.bumped = Some(now);
                    }
                }
            }
        }
        for b in self.switcher.bubbles.iter_mut() {
            if b.bumped.is_some_and(|at| now.duration_since(at).as_secs_f64() > 0.09) {
                b.bumped = None;
                if b.grab.is_none() {
                    b.mem.release();
                }
            }
            b.mem.step(dt);
        }

        // programs, once
        if self.switcher.tex_prog.is_none() {
            let u = |n: &'static str, t| UniformName::new(n, t);
            let bubble = renderer.compile_custom_texture_shader(
                BUBBLE_SHADER,
                &[
                    u("half_size", UniformType::_2f),
                    u("morph", UniformType::_1f),
                    u("aa", UniformType::_1f),
                    u("pop", UniformType::_1f),
                    u("ysign", UniformType::_1f),
                    u("frame", UniformType::_1f),
                    u("air", UniformType::_1f),
                    u("m0", UniformType::_4f),
                    u("m1", UniformType::_4f),
                    u("m2", UniformType::_4f),
                    u("m3", UniformType::_4f),
                ],
            );
            let squish = renderer.compile_custom_texture_shader(
                SQUISH_SHADER,
                &[
                    u("sy", UniformType::_1f),
                    u("bow", UniformType::_1f),
                    u("pinch", UniformType::_1f),
                    u("squash", UniformType::_1f),
                    u("aa", UniformType::_1f),
                    u("ysign", UniformType::_1f),
                ],
            );
            match (bubble, squish) {
                (Ok(b), Ok(q)) => {
                    self.switcher.tex_prog = Some(b);
                    self.switcher.squish_prog = Some(q);
                }
                (b, q) => {
                    tracing::error!("switcher shaders: {:?} {:?}", b.err(), q.err());
                    self.finish_switcher(None);
                    return Vec::new();
                }
            }
            match renderer.compile_custom_pixel_shader(ocean_shader(), &[u("time", UniformType::_1f)]) {
                Ok(p) => self.switcher.pix_prog = Some(p),
                Err(e) => tracing::error!("ocean shader: {e:?}"),
            }
            match renderer.compile_custom_pixel_shader(
                SPRAY_SHADER,
                &[u("kind", UniformType::_1f), u("rad", UniformType::_1f), u("lw", UniformType::_1f)],
            ) {
                Ok(p) => self.switcher.spray_prog = Some(p),
                Err(e) => tracing::error!("spray shader: {e:?}"),
            }
            match renderer.compile_custom_texture_shader(
                REFRACT_SHADER,
                &[
                    u("uv0", UniformType::_2f),
                    u("uv1", UniformType::_2f),
                    u("rpx", UniformType::_1f),
                    u("pop", UniformType::_1f),
                    u("ysign", UniformType::_1f),
                    u("m0", UniformType::_4f),
                    u("m1", UniformType::_4f),
                    u("m2", UniformType::_4f),
                    u("m3", UniformType::_4f),
                ],
            ) {
                Ok(p) => self.switcher.refract_prog = Some(p),
                Err(e) => {
                    tracing::error!("bubble shader: {e:?}");
                    self.finish_switcher(None);
                    return Vec::new();
                }
            }
        }

        // the apps, live: the squished one, and the others into their bubbles
        if let Some(w) = self.switcher.from.clone()
            && let Err(e) = draw_window_texture(renderer, &w, self.window_area(&w).size, &mut self.switcher.card_tex)
        {
            tracing::warn!("app texture: {e}");
        }
        // the bubbles show their app's name; only a raised one needs the app itself
        let raising_w = match &self.switcher.phase {
            Phase::Raising { window, .. } => Some(window.clone()),
            _ => None,
        };
        let raise_size = raising_w.as_ref().map(|w| self.window_area(w).size).unwrap_or(work.size);
        for b in self.switcher.bubbles.iter_mut() {
            if raising_w.as_ref() == Some(&b.window)
                && let Err(e) = draw_window_texture(renderer, &b.window, raise_size, &mut b.tex)
            {
                tracing::warn!("bubble texture: {e}");
            }
            let title = b
                .window
                .toplevel()
                .map(|t| {
                    with_states(t.wl_surface(), |st| {
                        st.data_map
                            .get::<XdgToplevelSurfaceData>()
                            .and_then(|d| {
                                let d = d.lock().unwrap();
                                d.title.clone().or_else(|| d.app_id.clone())
                            })
                            .unwrap_or_default()
                    })
                })
                .unwrap_or_default();
            if b.label.as_ref().is_none_or(|(t, _, _)| *t != title)
                && let Some((data, w, h)) = label::render(&title, (b.r * 0.30).clamp(13.0, 19.0) as f32, (b.r * 1.6) as u32)
            {
                match renderer.import_memory(&data, Fourcc::Abgr8888, (w as i32, h as i32).into(), false) {
                    Ok(tex) => b.label = Some((title, tex, (w as i32, h as i32).into())),
                    Err(e) => tracing::warn!("label: {e:?}"),
                }
            }
        }

        let raising = match &self.switcher.phase {
            Phase::Raising { window, .. } => Some(window.clone()),
            _ => None,
        };
        let k = raise_k;
        let fade = if raising.is_some() { 1.0 - (2.0 * k).min(1.0) } else { 1.0 };
        let tex_prog = self.switcher.tex_prog.clone().unwrap();
        let squish_prog = self.switcher.squish_prog.clone().unwrap();
        let ctx = renderer.context_id();
        let (transform, ysign) = if self.switcher.flip { (Transform::Flipped180, -1.0f32) } else { (Transform::Normal, 1.0f32) };
        let wa = [work.loc.x as f64, work.loc.y as f64, work.size.w as f64, work.size.h as f64];
        // `crop`: the part of the texture to show (its px), else all of it
        let element_part = |tex: &GlesTexture, tsize: Size<i32, Buffer>, crop: Option<[f64; 4]>,
                            rect: [f64; 4], alpha: f64| {
            let c = crop.unwrap_or([0.0, 0.0, tsize.w as f64, tsize.h as f64]);
            TextureRenderElement::from_static_texture(
                Id::new(),
                ctx.clone(),
                (rect[0], rect[1]),
                tex.clone(),
                1,
                transform,
                Some(alpha as f32),
                // the whole texture (left out, the source would default to the element's size)
                Some(Rectangle::new((c[0], c[1]).into(), (c[2], c[3]).into())),
                Some(Size::from((rect[2].round().max(2.0) as i32, rect[3].round().max(2.0) as i32))),
                None,
                Kind::Unspecified,
            )
        };
        let element = |tex: &GlesTexture, tsize: Size<i32, Buffer>, rect: [f64; 4], alpha: f64| {
            element_part(tex, tsize, None, rect, alpha)
        };
        let shade = |tex: &GlesTexture, tsize: Size<i32, Buffer>, rect: [f64; 4], half: f64, morph: f64,
                     alpha: f64, pop: f64, h: [f32; 15], air: f64| {
            let unit_px = rect[2] / 2.0 / half;
            ShellElement::from(TextureShaderElement::new(
                element(tex, tsize, rect, alpha),
                tex_prog.clone(),
                vec![
                    Uniform::new("half_size", (half as f32, half as f32)),
                    Uniform::new("morph", morph as f32),
                    Uniform::new("aa", (1.5 / unit_px.max(1.0)) as f32),
                    Uniform::new("pop", pop as f32),
                    Uniform::new("ysign", ysign),
                    Uniform::new("frame", 0.0f32),
                    Uniform::new("air", air as f32),
                    Uniform::new("m0", [h[0], h[1], h[2], h[3]]),
                    Uniform::new("m1", [h[4], h[5], h[6], h[7]]),
                    Uniform::new("m2", [h[8], h[9], h[10], h[11]]),
                    Uniform::new("m3", [h[12], h[13], h[14], 0.0]),
                ],
            ))
        };

        let time = (self.start_time.elapsed().as_secs_f64() % 3600.0) as f32;

        // the scene behind the bubbles, in the work area's own coordinates: the sea, and over it
        // the squished app; drawn offscreen, shown as one texture, and refracted by the bubbles
        let local = [0.0, 0.0, wa[2], wa[3]];
        let mut scene: Vec<ShellElement> = Vec::new();
        if let Some((tex, tsize)) = self.switcher.card_tex.as_ref() {
            scene.push(ShellElement::from(TextureShaderElement::new(
                {
                    // an edge-to-edge app: only its part below the status bar squishes
                    let area = self.switcher.from.as_ref().map(|w| self.window_area(w)).unwrap_or(work);
                    let top = ((work.loc.y - area.loc.y).max(0) as f64 * TEX_SCALE).min(tsize.h as f64 - 1.0);
                    let crop = [0.0, top, tsize.w as f64, tsize.h as f64 - top];
                    element_part(tex, *tsize, Some(crop), local, fade)
                },
                squish_prog,
                vec![
                    Uniform::new("sy", sy as f32),
                    Uniform::new("bow", bow.max(0.0) as f32),
                    Uniform::new("pinch", (0.05 * squash.max(0.0)) as f32),
                    Uniform::new("squash", squash.clamp(0.0, 1.0) as f32),
                    Uniform::new("aa", (1.5 / wa[3]) as f32),
                    Uniform::new("ysign", ysign),
                ],
            )));
        }
        if let Some(pix) = self.switcher.pix_prog.clone() {
            scene.push(
                PixelShaderElement::new(
                    pix,
                    Rectangle::from_size(work.size),
                    None,
                    1.0,
                    vec![Uniform::new("time", time)],
                    Kind::Unspecified,
                )
                .into(),
            );
        }
        let bsize: Size<i32, Buffer> = (work.size.w, work.size.h).into();
        if self.switcher.scene_tex.as_ref().is_none_or(|(_, s)| *s != bsize) {
            match renderer.create_buffer(Fourcc::Abgr8888, bsize) {
                Ok(t) => self.switcher.scene_tex = Some((t, bsize)),
                Err(e) => tracing::warn!("scene texture: {e:?}"),
            }
        }
        let Some((scene_tex, _)) = self.switcher.scene_tex.as_mut() else { return Vec::new() };
        if let Err(e) = draw_elements(renderer, scene_tex, bsize, &scene) {
            tracing::warn!("scene: {e}");
        }
        let scene_tex = scene_tex.clone();

        let refract = self.switcher.refract_prog.clone().unwrap();
        let mut front: Vec<ShellElement> = Vec::new();
        let mut row: Vec<Vec<ShellElement>> = Vec::new();
        for b in self.switcher.bubbles.iter() {
            let pop = b.popped.map_or(0.0, |t| (now.duration_since(t).as_secs_f64() / POP_S).min(1.0));
            // the skin never sits quite still
            let mut h = b.mem.harmonics();
            h[3] += (0.012 + 0.02 * (4.7 * t + b.phase.0).sin()) as f32;
            h[4] += (0.015 * (3.9 * t + b.phase.1).sin()) as f32;
            h[5] += (0.008 * (6.3 * t + 2.0 * b.phase.0).sin()) as f32;
            let sq = [b.pos[0] - HALF * b.r, b.pos[1] - HALF * b.r, 2.0 * HALF * b.r, 2.0 * HALF * b.r];
            let is_raising = raising.as_ref() == Some(&b.window);
            let mut out_els: Vec<ShellElement> = Vec::new();
            if is_raising && let Some((tex, tsize)) = b.tex.as_ref() {
                // the app grows out of its bubble into the window
                let m = 1.0 - k;
                let ar = self.window_area(&b.window);
                let wa = [ar.loc.x as f64, ar.loc.y as f64, ar.size.w as f64, ar.size.h as f64];
                let rect = [0, 1, 2, 3].map(|c| wa[c] + (sq[c] - wa[c]) * m);
                let half = 1.0 + (HALF - 1.0) * m;
                out_els.push(shade(tex, *tsize, rect, half, m, (3.0 * k).min(1.0), 0.0, h, 0.0));
            }
            // popped: gone at once (its ring and spray are drawn below)
            let alpha = if b.popped.is_some() { 0.0 } else if is_raising { 1.0 - (2.5 * k).min(1.0) } else { fade };
            if alpha > 0.0 {
                if let Some((_, tex, ls)) = b.label.as_ref() {
                    let at = (b.pos[0] - ls.w as f64 / 2.0, b.pos[1] - ls.h as f64 / 2.0);
                    out_els.push(ShellElement::from(TextureRenderElement::from_static_texture(
                        Id::new(),
                        ctx.clone(),
                        at,
                        tex.clone(),
                        1,
                        Transform::Normal,
                        Some(alpha as f32),
                        Some(Rectangle::from_size((ls.w as f64, ls.h as f64).into())),
                        Some(Size::from((ls.w, ls.h))),
                        None,
                        Kind::Unspecified,
                    )));
                }
                // the bubble's square of the scene: the lens bends it
                let src = [sq[0] - wa[0], sq[1] - wa[1], sq[2], sq[3]];
                let elem = TextureRenderElement::from_static_texture(
                    Id::new(),
                    ctx.clone(),
                    (sq[0], sq[1]),
                    scene_tex.clone(),
                    1,
                    transform,
                    Some(alpha as f32),
                    Some(Rectangle::new((src[0], src[1]).into(), (src[2], src[3]).into())),
                    Some(Size::from((sq[2].round() as i32, sq[3].round() as i32))),
                    None,
                    Kind::Unspecified,
                );
                let (w, hh) = (wa[2] as f32, wa[3] as f32);
                out_els.push(ShellElement::from(TextureShaderElement::new(
                    elem,
                    refract.clone(),
                    vec![
                        Uniform::new("uv0", (src[0] as f32 / w, src[1] as f32 / hh)),
                        Uniform::new("uv1", ((src[0] + src[2]) as f32 / w, (src[1] + src[3]) as f32 / hh)),
                        Uniform::new("rpx", b.r as f32),
                        Uniform::new("pop", pop as f32),
                        Uniform::new("ysign", ysign),
                        Uniform::new("m0", [h[0], h[1], h[2], h[3]]),
                        Uniform::new("m1", [h[4], h[5], h[6], h[7]]),
                        Uniform::new("m2", [h[8], h[9], h[10], h[11]]),
                        Uniform::new("m3", [h[12], h[13], h[14], 0.0]),
                    ],
                )));
            }
            if b.grab.is_some() || is_raising {
                front.extend(out_els);
            } else {
                row.push(out_els);
            }
        }
        // the pops: ring and spray, over everything
        let mut pops: Vec<ShellElement> = Vec::new();
        if let Some(sp) = self.switcher.spray_prog.clone() {
            for b in self.switcher.bubbles.iter() {
                let (Some(t0), Some((c, r, drops))) = (b.popped, b.spray.as_ref()) else { continue };
                let t = now.duration_since(t0).as_secs_f64();
                let el = |x: f64, y: f64, half: f64, kind: f32, rad: f64, lw: f64, a: f64| {
                    let s = (2.0 * half).ceil() as i32 + 4;
                    ShellElement::from(PixelShaderElement::new(
                        sp.clone(),
                        Rectangle::new(((x - s as f64 / 2.0).round() as i32, (y - s as f64 / 2.0).round() as i32).into(), (s, s).into()),
                        None,
                        a as f32,
                        vec![Uniform::new("kind", kind), Uniform::new("rad", rad as f32), Uniform::new("lw", lw as f32)],
                        Kind::Unspecified,
                    ))
                };
                let k = (t / POP_RING_S).min(1.0);
                if k < 1.0 {
                    let rr = r * (1.0 + 1.6 * k);
                    let lw = 3.0 * (1.0 - k) + 0.5;
                    pops.push(el(c[0], c[1], rr + lw, 1.0, rr, lw, 0.7 * (1.0 - k)));
                }
                let shrink = 1.0 - (t / POP_DROP_S).min(1.0);
                for d in drops {
                    let rad = d[4] * shrink;
                    if rad < 0.5 {
                        continue;
                    }
                    let (x, y) = (d[0] + d[2] * t, d[1] + d[3] * t + 0.5 * POP_G * t * t);
                    pops.push(el(x, y, rad, 0.0, rad, 0.0, 1.0));
                }
            }
        }
        // front to back: the pops, what's held or rising, the bubbles, the scene they float in
        let mut elems = pops;
        elems.extend(front);
        elems.extend(row.into_iter().rev().flatten());
        // the sea covers the old screen at once, and stays until a raised app has grown
        let a = if raising.is_some() {
            let x = ((k - 0.75) / 0.25).clamp(0.0, 1.0);
            1.0 - x * x * (3.0 - 2.0 * x)
        } else {
            ease((self.switcher.progress * 4.0).min(1.0))
        };
        elems.push(ShellElement::from(TextureRenderElement::from_static_texture(
            Id::new(),
            ctx.clone(),
            (wa[0], wa[1]),
            scene_tex,
            1,
            transform,
            Some(a as f32),
            Some(Rectangle::from_size((wa[2], wa[3]).into())),
            Some(work.size),
            None,
            Kind::Unspecified,
        )));
        elems
    }
}

/// Draw elements (front to back, as given) into a texture of `size`, cleared first
fn draw_elements(
    renderer: &mut GlesRenderer,
    tex: &mut GlesTexture,
    size: Size<i32, Buffer>,
    elems: &[ShellElement],
) -> Result<(), String> {
    let mut fb = renderer.bind(tex).map_err(|e| format!("{e:?}"))?;
    let out_size = Size::from((size.w, size.h));
    let mut frame = renderer.render(&mut fb, out_size, Transform::Normal).map_err(|e| format!("{e:?}"))?;
    frame.clear(Color32F::new(0.0, 0.0, 0.0, 1.0), &[Rectangle::from_size(out_size)]).map_err(|e| format!("{e:?}"))?;
    for e in elems.iter().rev() {
        let dst = e.geometry(Scale::from(1.0));
        let damage = [Rectangle::from_size(dst.size)];
        e.draw(&mut frame, e.src(), dst, &damage, &[], None).map_err(|e| format!("{e:?}"))?;
    }
    let _ = frame.finish().map_err(|e| format!("{e:?}"))?;
    Ok(())
}

/// Draw a window (its surfaces and popups) into an offscreen texture at TEX_SCALE
fn draw_window_texture(
    renderer: &mut GlesRenderer,
    window: &Window,
    size: Size<i32, Logical>,
    slot: &mut Option<(GlesTexture, Size<i32, Buffer>)>,
) -> Result<(), String> {
    let scale = Scale::from(TEX_SCALE);
    let bsize: Size<i32, Buffer> =
        Size::from(((size.w as f64 * TEX_SCALE).round() as i32, (size.h as f64 * TEX_SCALE).round() as i32));
    if slot.as_ref().is_none_or(|(_, s)| *s != bsize) {
        let tex: GlesTexture = renderer.create_buffer(Fourcc::Abgr8888, bsize).map_err(|e| format!("{e:?}"))?;
        *slot = Some((tex, bsize));
    }
    let geo = window.geometry();
    let loc: Point<i32, Physical> = Point::from((
        -(geo.loc.x as f64 * TEX_SCALE).round() as i32,
        -(geo.loc.y as f64 * TEX_SCALE).round() as i32,
    ));
    // a host's shown page over it (page.rs)
    let mut elements = crate::page::page_elements(renderer, window, loc, scale);
    elements.extend(window.render_elements::<WaylandSurfaceRenderElement<GlesRenderer>>(renderer, loc, scale, 1.0));
    let (tex, _) = slot.as_mut().unwrap();
    let mut fb = renderer.bind(tex).map_err(|e| format!("{e:?}"))?;
    let out_size = Size::from((bsize.w, bsize.h));
    let mut frame = renderer.render(&mut fb, out_size, Transform::Normal).map_err(|e| format!("{e:?}"))?;
    let full = Rectangle::from_size(out_size);
    frame.clear(Color32F::new(0.07, 0.11, 0.24, 1.0), &[full]).map_err(|e| format!("{e:?}"))?;
    for e in elements.iter().rev() {
        let dst = e.geometry(scale);
        let src = e.src();
        let damage = [Rectangle::from_size(dst.size)];
        e.draw(&mut frame, src, dst, &damage, &[], None).map_err(|e| format!("{e:?}"))?;
    }
    let _ = frame.finish().map_err(|e| format!("{e:?}"))?;
    Ok(())
}
