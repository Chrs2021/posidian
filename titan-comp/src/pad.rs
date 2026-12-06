//! The QWERTY touchpad as a pointing stick: rest a thumb on the keys and lean it. The compositor
//! reads the pad's event device itself (titan-pad; libinput's pointer motion from it is ignored
//! on the display, input.rs): a lean is how far the contact has moved from where it settled,
//! and past a dead zone it scrolls the top app, faster the further it leans, for as long as it's
//! held; on Home a sideways lean turns the page, and again every PAGE_REPEAT s while held.
//!
//! Settings are titan-input's, in the same file as the keyboard's (shortcuts.rs reads it, and
//! again when it changes):
//!
//!     [touchpad]  scroll=true  speed=1.0  reverse=false  home-pages=true  deadzone-mm=2.0
//!
//! scroll: the pad scrolls at all. speed: a factor (0.25..4; times TITAN_COMP_PAD_SCROLL if set).
//! reverse: the other way (by default the view moves the way the thumb leans: lean down, see
//! further down). home-pages: lean sideways on Home to turn its page. deadzone-mm (0.5..3): how
//! far the thumb must lean before anything moves. (The first defaults, a 1 mm dead zone and
//! twice the speed, were too eager under a thumb; these are what felt right on the phone.)
//!
//! A touch settles for SETTLE s before its spot is taken (a thumb flattens as it lands). Typing
//! is not leaning: a touch that begins within TYPING s of a key press, or sees one while it's
//! down, does nothing until it lifts. In an app the scroll goes to where the screen was last
//! touched if that's in the top window (the list the finger was just on), else its middle. The
//! web (a page window: Chromium in titan-web, page.rs) scrolls only up and down: sideways
//! Chromium would go back or forward.

use std::{
    fs::File,
    io::Read,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    time::{Duration, Instant},
};

use smithay::{
    backend::input::{Axis, AxisSource, InputTime},
    desktop::layer_map_for_output,
    input::pointer::{AxisFrame, MotionEvent},
    reexports::calloop::{
        Interest, Mode, PostAction,
        generic::Generic,
        timer::{TimeoutAction, Timer},
    },
    utils::{Logical, Point, SERIAL_COUNTER},
};
use titan_pad::pad::{self as tpad, Contact, Geometry, Tracker};

use crate::Comp;

/// a touch settles this long before its spot is taken
pub const SETTLE: f64 = 0.15;
/// a touch this soon after a key press is typing
pub const TYPING: f64 = 0.3;
/// scroll speed: px/s per mm leaned past the dead zone, and the most
pub const PX_PER_MM: f64 = 125.0;
pub const MAX_PX_S: f64 = 3000.0;
/// a lean this much past the dead zone (mm) turns Home's page, again every PAGE_REPEAT s
pub const PAGE_MM: f64 = 1.5;
pub const PAGE_REPEAT: f64 = 0.7;
/// the stick's tick
const TICK: Duration = Duration::from_millis(16);

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    pub scroll: bool,
    pub speed: f64,
    pub reverse: bool,
    pub home_pages: bool,
    pub deadzone_mm: f64,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { scroll: true, speed: 1.0, reverse: false, home_pages: true, deadzone_mm: 2.0 }
    }
}

fn truth(v: &str) -> Option<bool> {
    match v.to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Some(true),
        "false" | "0" | "no" | "off" => Some(false),
        _ => None,
    }
}

impl Settings {
    /// from input.ini's [touchpad] keys; anything missing or out of range stays the default
    pub fn from_keys<'a>(keys: impl Iterator<Item = (&'a str, &'a str)>) -> Settings {
        let mut s = Settings::default();
        for (k, v) in keys {
            match k {
                "scroll" => s.scroll = truth(v).unwrap_or(s.scroll),
                "reverse" => s.reverse = truth(v).unwrap_or(s.reverse),
                "home-pages" => s.home_pages = truth(v).unwrap_or(s.home_pages),
                "speed" => s.speed = v.parse().ok().filter(|x| (0.25..=4.0).contains(x)).unwrap_or(s.speed),
                "deadzone-mm" => s.deadzone_mm = v.parse().ok().filter(|x| (0.5..=3.0).contains(x)).unwrap_or(s.deadzone_mm),
                _ => {}
            }
        }
        s
    }
}

/// a page to turn on Home
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Page {
    Next,
    Prev,
}

/// what a tick of the stick does
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Action {
    /// px to scroll (x right, y down: the view moves that way)
    pub scroll: (f64, f64),
    pub page: Option<Page>,
}

/// the thumb on the pad
struct Touch {
    id: i32,
    landed: f64,
    /// where it settled (mm), once it has
    origin: Option<(f64, f64)>,
    at: (f64, f64),
    typing: bool,
}

#[derive(Default)]
pub struct Stick {
    pub settings: Settings,
    touch: Option<Touch>,
    last_key: Option<f64>,
    next_page: Option<f64>,
}

impl Stick {
    /// a report's contacts (mm via g): the thumb is the contact that came first
    pub fn contacts(&mut self, contacts: &[Contact], g: &Geometry, now: f64) {
        let keep = self.touch.as_ref().and_then(|t| contacts.iter().find(|c| c.id == t.id));
        let c = match keep.or_else(|| contacts.iter().min_by_key(|c| c.slot)) {
            Some(c) => *c,
            None => {
                self.touch = None;
                self.next_page = None;
                return;
            }
        };
        let at = g.mm(c.x, c.y);
        match self.touch.as_mut() {
            Some(t) if t.id == c.id => t.at = at,
            _ => {
                let typing = self.last_key.is_some_and(|k| now - k < TYPING);
                self.touch = Some(Touch { id: c.id, landed: now, origin: None, at, typing });
                self.next_page = None;
            }
        }
    }

    /// a key went down: a touch now is typing
    pub fn key(&mut self, now: f64) {
        self.last_key = Some(now);
        if let Some(t) = self.touch.as_mut() {
            t.typing = true;
        }
    }

    pub fn touching(&self) -> bool {
        self.touch.is_some()
    }

    /// one tick of dt s at now; home: Home is up (pages, no scrolling); upright: only up and
    /// down scroll (the web)
    pub fn tick(&mut self, dt: f64, now: f64, home: bool, upright: bool) -> Action {
        let s = self.settings;
        let Some(t) = self.touch.as_mut() else { return Action::default() };
        if t.typing {
            return Action::default();
        }
        if t.origin.is_none() && now - t.landed >= SETTLE {
            t.origin = Some(t.at);
        }
        let Some(o) = t.origin else { return Action::default() };
        let sign = if s.reverse { -1.0 } else { 1.0 };
        let (mut dx, mut dy) = ((t.at.0 - o.0) * sign, (t.at.1 - o.1) * sign);
        if upright && !home {
            dx = 0.0;
        }
        let r = dx.hypot(dy);
        if r <= s.deadzone_mm {
            self.next_page = None;
            return Action::default();
        }
        if home {
            if !s.home_pages || dx.abs() < dy.abs() || dx.abs() - s.deadzone_mm < PAGE_MM {
                self.next_page = None;
                return Action::default();
            }
            if self.next_page.is_some_and(|n| now < n) {
                return Action::default();
            }
            self.next_page = Some(now + PAGE_REPEAT);
            return Action { page: Some(if dx > 0.0 { Page::Next } else { Page::Prev }), ..Default::default() };
        }
        if !s.scroll {
            return Action::default();
        }
        // mostly one way: that way only, so a lean down doesn't drift sideways
        if dx.abs() > 2.0 * dy.abs() {
            dy = 0.0;
        } else if dy.abs() > 2.0 * dx.abs() {
            dx = 0.0;
        }
        let speed = (PX_PER_MM * s.speed * (r - s.deadzone_mm)).min(MAX_PX_S);
        let n = dx.hypot(dy);
        Action { scroll: (dx / n * speed * dt, dy / n * speed * dt), page: None }
    }
}

/// the pad's device, open
pub struct Device {
    tracker: Tracker,
    geometry: Geometry,
}

/// the touchpad's state in the compositor
pub struct Pad {
    pub stick: Stick,
    pub device: Option<Device>,
    /// where the screen was last touched
    pub last_touch: Option<Point<f64, Logical>>,
    ticking: bool,
    /// the stick scrolled since it last stopped
    scrolled: bool,
    start: Instant,
}

impl Default for Pad {
    fn default() -> Self {
        Pad { stick: Stick::default(), device: None, last_touch: None, ticking: false, scrolled: false, start: Instant::now() }
    }
}

impl Pad {
    pub fn now(&self) -> f64 {
        self.start.elapsed().as_secs_f64()
    }
}

/// TITAN_COMP_PAD_SCROLL: a factor on the pad's scroll (negative reverses it)
fn env_scale() -> f64 {
    std::env::var("TITAN_COMP_PAD_SCROLL").ok().and_then(|v| v.parse().ok()).unwrap_or(1.0)
}

impl Comp {
    /// open the touchpad and read it; again 2 s on if it isn't there or goes away
    pub fn pad_init(&mut self) {
        let opened = tpad::find_device().and_then(|(path, _)| {
            let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).ok()?;
            let fd = unsafe { libc::open(c.as_ptr(), libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC) };
            (fd >= 0).then(|| (path, File::from(unsafe { OwnedFd::from_raw_fd(fd) })))
        });
        let Some((path, file)) = opened else {
            let _ = self.handle.insert_source(Timer::from_duration(Duration::from_secs(2)), |_, _, state| {
                state.pad_init();
                TimeoutAction::Drop
            });
            return;
        };
        let geometry = tpad::geometry(file.as_raw_fd());
        tracing::info!("touchpad {} ({:.0} x {:.0} mm): lean to scroll", path.display(), geometry.width_mm(), geometry.height_mm());
        self.pad.device = Some(Device { tracker: Tracker::new(geometry), geometry });
        let _ = self.handle.insert_source(Generic::new(file, Interest::READ, Mode::Level), |_, f, state: &mut Comp| {
            let mut buf = [0u8; 24 * 64];
            loop {
                match unsafe { f.get_mut() }.read(&mut buf) {
                    Ok(n) if n > 0 => {
                        for ev in buf[..n].chunks_exact(24) {
                            let (time, kind, code, value) = tpad::parse_event(ev);
                            let frame = state.pad.device.as_mut().and_then(|d| d.tracker.feed(time, kind, code, value));
                            if let Some(frame) = frame {
                                state.pad_contacts(&frame.contacts);
                            }
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Ok(PostAction::Continue),
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    // gone (titan-padguard rebinds its driver): find it again
                    _ => {
                        tracing::info!("touchpad gone");
                        state.pad.device = None;
                        state.pad_contacts(&[]);
                        let _ = state.handle.insert_source(Timer::from_duration(Duration::from_secs(1)), |_, _, state| {
                            state.pad_init();
                            TimeoutAction::Drop
                        });
                        return Ok(PostAction::Remove);
                    }
                }
            }
        });
    }

    /// the contacts on the pad now
    fn pad_contacts(&mut self, contacts: &[Contact]) {
        let now = self.pad.now();
        // nothing while dark, locked or in the switcher
        let ignore = self.screen.off || self.lock.holds_input() || self.switcher.visible();
        let g = self.pad.device.as_ref().map_or(Geometry::DEFAULT, |d| d.geometry);
        self.pad.stick.contacts(if ignore { &[] } else { contacts }, &g, now);
        if self.pad.stick.touching() && !self.pad.ticking {
            self.pad.ticking = true;
            self.pad_tick_later(now);
        }
    }

    /// a key went down (input.rs): the touch is typing
    pub fn pad_key(&mut self) {
        let now = self.pad.now();
        self.pad.stick.key(now);
    }

    fn pad_tick_later(&mut self, last: f64) {
        let _ = self.handle.insert_source(Timer::from_duration(TICK), move |_, _, state| {
            let now = state.pad.now();
            let more = state.pad_tick(now - last, now);
            if more {
                state.pad_tick_later(now);
            } else {
                state.pad.ticking = false;
            }
            TimeoutAction::Drop
        });
    }

    /// one tick of the stick: whether to tick again
    fn pad_tick(&mut self, dt: f64, now: f64) -> bool {
        let home = self.output.as_ref().is_some_and(|o| layer_map_for_output(o).layers().any(|l| l.namespace() == "titan-home"));
        let (pos, upright) = self.pad_target();
        let a = self.pad.stick.tick(dt.min(0.05), now, home, upright);
        if let Some(p) = a.page {
            self.shell_event(match p {
                Page::Next => "pad-page next",
                Page::Prev => "pad-page prev",
            });
        }
        if a.scroll != (0.0, 0.0) {
            self.pad_scroll(pos, a.scroll.0 * env_scale(), a.scroll.1 * env_scale());
            self.pad.scrolled = true;
        } else if self.pad.scrolled {
            self.pad_scroll_stop();
        }
        self.pad.stick.touching()
    }

    /// where the stick scrolls: where the screen was last touched if that's in the top app, else
    /// its middle; and whether that's the web (a page window), which scrolls only up and down
    fn pad_target(&self) -> (Point<f64, Logical>, bool) {
        let area = self.work_area();
        let geo = self.app_windows().last().and_then(|w| self.space.element_geometry(w)).unwrap_or(area);
        let middle: Point<f64, Logical> = (geo.loc + geo.size.downscale(2).to_point()).to_f64();
        let pos = self.pad.last_touch.filter(|p| geo.to_f64().contains(*p)).unwrap_or(middle);
        let upright = self.space.element_under(pos).is_some_and(|(w, _)| self.is_page(w));
        (pos, upright)
    }

    /// scroll by (x, y) px at pos
    fn pad_scroll(&mut self, pos: Point<f64, Logical>, x: f64, y: f64) {
        let pointer = self.seat.get_pointer().unwrap();
        let under = self.surface_under(pos);
        let time = InputTime::now();
        pointer.motion(self, under, &MotionEvent { location: pos, serial: SERIAL_COUNTER.next_serial(), time });
        let mut frame = AxisFrame::new(time).source(AxisSource::Continuous);
        if x != 0.0 {
            frame = frame.value(Axis::Horizontal, x);
        }
        if y != 0.0 {
            frame = frame.value(Axis::Vertical, y);
        }
        pointer.axis(self, frame);
        pointer.frame(self);
    }

    fn pad_scroll_stop(&mut self) {
        self.pad.scrolled = false;
        let pointer = self.seat.get_pointer().unwrap();
        let time = InputTime::now();
        pointer.axis(self, AxisFrame::new(time).source(AxisSource::Continuous).stop(Axis::Horizontal).stop(Axis::Vertical));
        pointer.frame(self);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const G: Geometry = Geometry::DEFAULT;

    /// a contact at (x, y) mm
    fn at(id: i32, x: f64, y: f64) -> Contact {
        Contact { slot: 0, id, x: (x * 11.0).round() as i32, y: (y * 13.0).round() as i32, pressure: 200, major: 9 }
    }

    /// hold a thumb at `from`, then lean it to `to`; ticks of 16 ms for `secs` after settling
    fn lean(s: &mut Stick, from: (f64, f64), to: (f64, f64), secs: f64, home: bool) -> Vec<Action> {
        s.contacts(&[at(1, from.0, from.1)], &G, 0.0);
        let mut t = 0.0;
        let mut out = Vec::new();
        while t < SETTLE + 0.02 {
            t += 0.016;
            out.push(s.tick(0.016, t, home, false));
        }
        s.contacts(&[at(1, to.0, to.1)], &G, t);
        let end = t + secs;
        while t < end {
            t += 0.016;
            out.push(s.tick(0.016, t, home, false));
        }
        out
    }

    fn total(a: &[Action]) -> (f64, f64) {
        a.iter().fold((0.0, 0.0), |s, a| (s.0 + a.scroll.0, s.1 + a.scroll.1))
    }

    #[test]
    fn settings() {
        let s = Settings::from_keys([("scroll", "false"), ("speed", "2.5"), ("reverse", "on"), ("deadzone-mm", "1.5")].into_iter());
        assert_eq!(s, Settings { scroll: false, speed: 2.5, reverse: true, home_pages: true, deadzone_mm: 1.5 });
        let s = Settings::from_keys([("speed", "9"), ("deadzone-mm", "0.1"), ("home-pages", "maybe")].into_iter());
        assert_eq!(s, Settings::default());
    }

    #[test]
    fn lean_down_scrolls_down_steadily() {
        let mut s = Stick::default();
        // 4 mm down: 2 mm past the dead zone, 250 px/s, for 1 s
        let (x, y) = total(&lean(&mut s, (30.0, 14.0), (30.0, 18.0), 1.0, false));
        assert_eq!(x, 0.0);
        assert!((240.0..260.0).contains(&y), "{y}");
        // further: faster
        let mut s = Stick::default();
        let (_, y2) = total(&lean(&mut s, (30.0, 14.0), (30.0, 20.0), 1.0, false));
        assert!(y2 > 1.9 * y, "{y2}");
    }

    #[test]
    fn dead_zone_and_settling() {
        let mut s = Stick::default();
        assert_eq!(total(&lean(&mut s, (30.0, 14.0), (31.2, 15.0), 1.0, false)), (0.0, 0.0));
        // a thumb flattening as it lands (moving 2 mm in the first 0.1 s) is not a lean
        let mut s = Stick::default();
        s.contacts(&[at(1, 30.0, 14.0)], &G, 0.0);
        s.contacts(&[at(1, 30.0, 16.0)], &G, 0.1);
        let a: Vec<Action> = (1..60).map(|i| s.tick(0.016, i as f64 * 0.016, false, false)).collect();
        assert_eq!(total(&a), (0.0, 0.0));
    }

    #[test]
    fn mostly_one_way_snaps() {
        let mut s = Stick::default();
        let (x, y) = total(&lean(&mut s, (30.0, 14.0), (34.0, 15.0), 0.5, false));
        assert!(x > 0.0 && y == 0.0, "{x} {y}");
    }

    #[test]
    fn the_web_scrolls_only_up_and_down() {
        let mut s = Stick::default();
        s.contacts(&[at(1, 30.0, 14.0)], &G, 0.0);
        let _ = s.tick(0.2, 0.2, false, true); // settled
        s.contacts(&[at(1, 34.0, 14.0)], &G, 0.2);
        assert_eq!(s.tick(0.016, 0.3, false, true), Action::default(), "sideways: nothing");
        s.contacts(&[at(1, 34.0, 17.5)], &G, 0.3);
        let a = s.tick(0.016, 0.4, false, true);
        assert!(a.scroll.0 == 0.0 && a.scroll.1 > 0.0, "{a:?}");
    }

    #[test]
    fn reverse_and_lift() {
        let mut s = Stick { settings: Settings { reverse: true, ..Default::default() }, ..Default::default() };
        let (_, y) = total(&lean(&mut s, (30.0, 14.0), (30.0, 18.0), 0.5, false));
        assert!(y < 0.0);
        s.contacts(&[], &G, 9.0);
        assert!(!s.touching());
        assert_eq!(s.tick(0.016, 9.1, false, false), Action::default());
    }

    #[test]
    fn typing_is_not_leaning() {
        // a key just before the touch
        let mut s = Stick::default();
        s.key(-0.1);
        assert_eq!(total(&lean(&mut s, (30.0, 14.0), (30.0, 18.0), 1.0, false)), (0.0, 0.0));
        // a key while it's down stops it until it lifts
        let mut s = Stick::default();
        let before = lean(&mut s, (30.0, 14.0), (30.0, 18.0), 0.3, false);
        assert!(total(&before).1 > 0.0);
        s.key(1.0);
        assert_eq!(s.tick(0.016, 1.02, false, false), Action::default());
    }

    #[test]
    fn home_pages_repeat_while_held() {
        let mut s = Stick::default();
        // lean right 4 mm (dead zone 2 + 1.5 to turn) for 1.5 s: now, at 0.7 s, at 1.4 s
        let pages: Vec<Page> = lean(&mut s, (30.0, 14.0), (34.0, 14.0), 1.5, true).iter().filter_map(|a| a.page).collect();
        assert_eq!(pages, vec![Page::Next; 3]);
        // a small lean, or a lean down: no page; and no scrolling on Home
        let mut s = Stick::default();
        let a = lean(&mut s, (30.0, 14.0), (33.0, 14.0), 1.0, true);
        assert!(a.iter().all(|a| *a == Action::default()));
        let mut s = Stick::default();
        let a = lean(&mut s, (30.0, 14.0), (30.0, 19.0), 1.0, true);
        assert!(a.iter().all(|a| *a == Action::default()));
        let mut s = Stick::default();
        let pages: Vec<Page> = lean(&mut s, (30.0, 14.0), (26.0, 14.0), 0.2, true).iter().filter_map(|a| a.page).collect();
        assert_eq!(pages, vec![Page::Prev]);
    }
}
