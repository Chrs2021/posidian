//! Worlds: Android (Waydroid's LXC container, run by titan-waydroid) and any other system that
//! plugs in (docs/plugins.md), each a world the compositor fades into and out of, rather than an app that grows from its tile. They all work the same
//! way; each one's descriptor (docs/worlds.md) says where they differ: `NAME.conf` in
//! /usr/local/share/titan/systems or /var/local/share/titan/systems (a hand deploy; it wins),
//! key=value lines, a world being one with `world=` (its name on the shell socket), `session=`
//! (the command run, `titan-waydroid session`), `app_id=` (its window's, comma separated, a
//! trailing `*` a prefix), `immersive=` (the settings file whose `immersive=1` gives it the
//! bottom edge; `~` the session user's home) and `tile=` (Home's launch ID, by default
//! titan-NAME). They're read at start; a world asked for by a name or tile not known yet makes
//! them read again (a new one is added; the known ones stay as they were). TITAN_SYSTEMS_DIRS
//! (colon separated) reads others instead, for tests. Kind is an index into them.
//! - The phone's keys: while a world fades in or is shown, WORLD_FILE says so (`name=`,
//!   `keys=` the phone keys its guest takes, `control=` the socket they go to, from `keys=` and
//!   `control=` in its descriptor, `$XDG_RUNTIME_DIR` filled in); titan-powerkey reads it at
//!   each press (docs/worlds.md, "The phone's keys in a world"). Gone when the world fades out
//!   or ends.
//!
//! - Home's tile (`launch titan-android ...`, or `android show` from the shell; another world's
//!   by its own tile and name) starts the world's session if there is none: titan-comp spawns its
//!   `session=` command (Android's `titan-waydroid session`: the binder services Android calls
//!   back, which asks the root daemon to start the container; an emulator's: the emulator, its
//!   window and its radio's bridge) and talks to it in lines on its stdin and stdout. The world's
//!   window (its `app_id=`: "Waydroid", Waydroid's full UI) is given the whole output.
//! - Shown, it fades in over whatever was there (Home under it) over FADE_MS, then covers the
//!   screen alone: drawn over the bar and Home, every touch and key its own, except the bottom
//!   edge's swipe and the left edge's, which go Home as from any app. Going Home fades it out
//!   over FADE_MS instead of shrinking it onto a tile. One world is up at a time: showing one
//!   puts the other away at once.
//! - Faded out, the window leaves the space (no frames, no input) and after HEADLESS_AFTER the
//!   session is told `headless on`: Android's daemon turns its display off and stops its
//!   SurfaceFlinger, an emulator's session stops drawing, while the rest runs on (Android's
//!   notifications; an emulated phone's radio, so its calls and texts still come). Shown
//!   again: `headless off`, and the fade in waits for the window's first new frame (WAKE_MAX at
//!   most).
//! - The window isn't one of the apps (app_windows): not in the switcher, nor the bar's rules.
//! - Its keys: the home key (the PMIC's KEY_HOME, which Android's key layout reads as "move to
//!   the line's start") reaches it as KEY_HOMEPAGE, Android's Home (an emulator's session maps
//!   it as its guest needs); back is KEY_BACK already. Either one held for HOLD_OUT
//!   goes Home instead: a press shorter than that reaches the world when it is let go (so it
//!   sees no long presses of them).
//! - Total immersion (the Android settings app, `immersive=1` in titan-waydroid's settings file,
//!   or in the file another world's `immersive=` names; `NAME immersive on|off` on the shell
//!   socket): the bottom edge's swipe is the world's too, and the held keys are the only way out.

use std::{
    io::{Read, Write},
    os::fd::AsRawFd,
    process::{Child, ChildStdin, Command, Stdio},
    time::{Duration, Instant},
};

use smithay::{
    backend::input::{InputTime, TouchSlot},
    input::touch::{DownEvent, MotionEvent, UpEvent},
    backend::renderer::{
        element::{
            Element, Id, Kind as Kind2,
            surface::{WaylandSurfaceRenderElement, render_elements_from_surface_tree},
        },
        gles::GlesRenderer,
    },
    desktop::Window,
    reexports::{
        calloop::{
            Interest, Mode, PostAction,
            generic::Generic,
            timer::{TimeoutAction, Timer},
        },
        wayland_server::protocol::wl_surface::WlSurface,
    },
    utils::{IsAlive, Logical, Point, SERIAL_COUNTER},
    wayland::compositor::{TraversalAction, with_surface_tree_downward},
};

use crate::{Comp, render::OutputElement, switcher::ShellElement};

const FADE_MS: f64 = 260.0;
const HEADLESS_AFTER: Duration = Duration::from_secs(3);
const WAKE_MAX: Duration = Duration::from_millis(1500);
/// the bottom edge's band where a swipe up goes Home from Android, and how far up it must go
const EDGE: f64 = 24.0;
/// back or home held this long: Home, out of Android
const HOLD_OUT: Duration = Duration::from_secs(2);
const KEY_HOME: u32 = 102;
const KEY_BACK: u32 = 158;
const KEY_HOMEPAGE: u32 = 172;
/// the world shown, for titan-powerkey (TITAN_WORLD_FILE for tests)
const WORLD_FILE: &str = "/run/titan/world";

/// where the descriptors are; the later wins for a world named in both
const SYSTEM_DIRS: [&str; 2] = ["/usr/local/share/titan/systems", "/var/local/share/titan/systems"];
const PULL: f64 = 90.0;
const SLOP: f64 = 12.0;

/// a world: an index into Comp's descriptors (world_descs), in the order they were found
pub type Kind = usize;

/// A world's descriptor: what titan-comp needs of it
#[derive(Debug, Clone, PartialEq)]
pub struct Desc {
    /// its name on the shell socket (`android show`) and in the log
    pub name: String,
    /// Home's tile for it (its command's file name: the shell's launch ID)
    pub tile: String,
    /// the session's command, its program first
    pub session: Vec<String>,
    /// its window's app ids: exact (any case), or a prefix with a trailing `*`
    pub app_ids: Vec<String>,
    /// its settings file, with `immersive=1` for total immersion (`~/` the home)
    pub immersive: Option<String>,
    /// the phone keys its guest takes while shown (`power`, `volume`), and where they go
    pub keys: Vec<String>,
    pub control: Option<String>,
}

impl Desc {
    /// A descriptor's text: a world when it has `world`, `session` and `app_id`.
    pub fn parse(text: &str) -> Option<Desc> {
        let get = |k: &str| {
            text.lines()
                .map(str::trim)
                .filter(|l| !l.starts_with('#'))
                .find_map(|l| l.split_once('=').filter(|(key, _)| key.trim() == k).map(|(_, v)| v.trim().to_string()))
                .filter(|v| !v.is_empty())
        };
        let name = get("world")?;
        let session: Vec<String> = get("session")?.split_whitespace().map(str::to_string).collect();
        let app_ids: Vec<String> = get("app_id")?.split(',').map(|a| a.trim().to_string()).filter(|a| !a.is_empty()).collect();
        if session.is_empty() || app_ids.is_empty() {
            return None;
        }
        let keys = get("keys").unwrap_or_default().split(',').map(|k| k.trim().to_string()).filter(|k| !k.is_empty()).collect();
        Some(Desc {
            tile: get("tile").unwrap_or_else(|| format!("titan-{name}")),
            name,
            session,
            app_ids,
            immersive: get("immersive"),
            keys,
            control: get("control"),
        })
    }

    /// The worlds in `dirs`' descriptors, by file name; a later directory's replaces an
    /// earlier's of the same world.
    pub fn load(dirs: &[String]) -> Vec<Desc> {
        let mut out: Vec<Desc> = Vec::new();
        for d in dirs {
            let mut files: Vec<_> = std::fs::read_dir(d)
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "conf"))
                .collect();
            files.sort();
            for f in files {
                let Some(desc) = std::fs::read_to_string(&f).ok().and_then(|t| Desc::parse(&t)) else { continue };
                match out.iter_mut().find(|o| o.name == desc.name) {
                    Some(o) => *o = desc,
                    None => out.push(desc),
                }
            }
        }
        out
    }

    /// the directories to read: TITAN_SYSTEMS_DIRS (tests), else SYSTEM_DIRS
    pub fn dirs() -> Vec<String> {
        match std::env::var("TITAN_SYSTEMS_DIRS") {
            Ok(v) if !v.is_empty() => v.split(':').map(str::to_string).collect(),
            _ => SYSTEM_DIRS.iter().map(|d| d.to_string()).collect(),
        }
    }

    /// the session's program and its arguments; an environment variable named for the program
    /// (TITAN_WAYDROID for titan-waydroid) names a stand-in for tests
    fn command(&self) -> (String, Vec<String>) {
        let bin = &self.session[0];
        let base = std::path::Path::new(bin).file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
        let var = base.to_ascii_uppercase().replace('-', "_");
        (std::env::var(var).unwrap_or_else(|_| bin.clone()), self.session[1..].to_vec())
    }

    /// WORLD_FILE's text while it's shown: its keys go to its control socket (with
    /// `$XDG_RUNTIME_DIR` filled in); none without a socket
    pub fn world_file(&self, runtime: &str) -> String {
        let control = self.control.as_deref().map(|c| c.replace("$XDG_RUNTIME_DIR", runtime)).unwrap_or_default();
        let keys = if control.is_empty() { String::new() } else { self.keys.join(",") };
        format!("name={}\nkeys={keys}\ncontrol={control}\n", self.name)
    }

    /// the window is the world's: one of its app ids
    pub fn owns_id(&self, id: &str) -> bool {
        self.app_ids.iter().any(|a| match a.strip_suffix('*') {
            Some(prefix) => id.starts_with(prefix),
            None => id.eq_ignore_ascii_case(a),
        })
    }

    pub fn owns(&self, w: &Window) -> bool {
        self.owns_id(&crate::shell_ipc::app_id(w))
    }

    /// `immersive=1` in its settings file
    fn immersive_setting(&self) -> bool {
        let Some(f) = self.immersive.as_deref() else { return false };
        let path = match f.strip_prefix("~/") {
            Some(rest) => std::path::Path::new(&std::env::var("HOME").unwrap_or_default()).join(rest),
            None => f.into(),
        };
        std::fs::read_to_string(path)
            .map(|t| t.lines().any(|l| l.split_once('=').is_some_and(|(k, v)| k.trim() == "immersive" && v.trim() == "1")))
            .unwrap_or(false)
    }
}

/// a touch that began in the bottom edge's band while a world was up
struct Swipe {
    slot: TouchSlot,
    start: Point<f64, Logical>,
    time: InputTime,
    /// it went Home: the rest of the touch does nothing
    done: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Phase {
    /// no session
    Off,
    /// the session asked for, its window not there yet
    Starting,
    /// waiting for a new frame after `headless off`
    Waking(Instant, u64),
    FadingIn(Instant),
    Shown,
    FadingOut(Instant),
    /// out of the space; `headless on` sent once HEADLESS_AFTER has passed
    Hidden,
}

pub struct World {
    phase: Phase,
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    window: Option<Window>,
    /// the window's commits (handlers.rs counts them): Waking waits for one more
    commits: u64,
    headless: bool,
    /// bumped by each hide: a headless timer from an earlier one does nothing
    hide_serial: u32,
    swipe: Option<Swipe>,
    /// total immersion: the bottom edge is the world's
    immersive: bool,
    /// back or home held down: (key, serial of this press, gone Home already)
    hold: Option<(u32, u32, bool)>,
    hold_serial: u32,
}

impl World {
    /// a world's state, before its session starts (Comp keeps them in its descriptors' order)
    pub fn new() -> Self {
        World {
            phase: Phase::Off,
            child: None,
            stdin: None,
            window: None,
            commits: 0,
            headless: false,
            hide_serial: 0,
            swipe: None,
            immersive: false,
            hold: None,
            hold_serial: 0,
        }
    }
}

fn ease(t: f64) -> f64 {
    t * t * (3.0 - 2.0 * t)
}

impl Comp {
    /// the worlds, in order
    fn kinds(&self) -> std::ops::Range<Kind> {
        0..self.worlds.len()
    }

    /// a world's name, for the log
    fn wname(&self, k: Kind) -> String {
        self.world_descs[k].name.clone()
    }

    /// the descriptors read again: a new world added (the known ones kept, so their Kinds hold)
    pub fn worlds_rescan(&mut self) -> bool {
        let mut added = false;
        for d in Desc::load(&Desc::dirs()) {
            if !self.world_descs.iter().any(|o| o.name == d.name) {
                tracing::info!("{}: a new world ({})", d.name, d.session.join(" "));
                self.world_descs.push(d);
                self.worlds.push(World::new());
                added = true;
            }
        }
        added
    }

    /// a world by its name on the shell socket
    pub fn world_named(&self, name: &str) -> Option<Kind> {
        self.world_descs.iter().position(|d| d.name == name)
    }

    fn world(&self, k: Kind) -> &World {
        &self.worlds[k as usize]
    }

    fn world_mut(&mut self, k: Kind) -> &mut World {
        &mut self.worlds[k as usize]
    }

    /// the world covering the screen, or fading over it: its input and focus
    pub fn up_world(&self) -> Option<Kind> {
        self.kinds().find(|k| matches!(self.world(*k).phase, Phase::Shown | Phase::FadingIn(_)))
    }

    /// the window is a world's (not one of the apps)
    pub fn is_world(&self, w: &Window) -> bool {
        self.kinds().any(|k| self.world(k).window.as_ref() == Some(w) || self.world_descs[k].owns(w))
    }

    /// a world covers the screen, or is fading over it
    pub fn world_up(&self) -> bool {
        self.up_world().is_some()
    }

    /// a world's session runs, shown or not: the switcher stays shut (switcher.rs) until it's
    /// stopped, as the user asked 2026-11-29 (a world isn't one of its bubbles, so a swipe out of
    /// it and up again only raised some other app)
    pub fn world_session(&self) -> bool {
        self.kinds().any(|k| self.world(k).phase != Phase::Off)
    }

    /// the surface a touch at `pos` goes to while a world is up
    pub fn world_under(&self, pos: Point<f64, Logical>) -> Option<(WlSurface, Point<f64, Logical>)> {
        let w = self.world(self.up_world()?).window.as_ref()?;
        let loc = self.space.element_location(w)?;
        w.surface_under(pos - loc.to_f64(), smithay::desktop::WindowSurfaceType::ALL).map(|(s, p)| (s, (p + loc).to_f64()))
    }

    pub fn world_focus(&self) -> Option<WlSurface> {
        let k = self.up_world()?;
        self.world(k).window.as_ref().and_then(|w| w.toplevel()).map(|t| t.wl_surface().clone())
    }

    /// Home's tile for a world: `launch TILE ...` or `activate TILE`
    pub fn world_tile(&self, line: &str) -> Option<Kind> {
        self.kinds().find(|k| {
            let tile = self.world_descs[*k].tile.as_str();
            line.strip_prefix("launch ").is_some_and(|r| r.split_whitespace().next() == Some(tile))
                || line.strip_prefix("activate ").is_some_and(|r| r.trim() == tile)
        })
    }

    /// `NAME show|stop|hide|immersive on|off` (NAME: a world's, android or one plugged in)
    pub fn world_command(&mut self, k: Kind, arg: &str) {
        match arg.trim() {
            "show" => self.world_show(k),
            "hide" => {
                if self.up_world() == Some(k) {
                    self.shell_event("home"); // fades it out (shell_event)
                }
            }
            "stop" => self.world_send(k, "stop"),
            "immersive on" | "immersive off" => {
                self.world_mut(k).immersive = arg.trim().ends_with("on");
                tracing::info!("{}: total immersion {}", self.wname(k), if self.world(k).immersive { "on" } else { "off" });
            }
            other => tracing::warn!("{}: unknown {other:?}", self.wname(k)),
        }
    }

    pub fn world_show(&mut self, k: Kind) {
        self.home_away = self.home_away.wrapping_add(1);
        // one world at a time: the other put away at once
        if let Some(other) = self.up_world().filter(|o| *o != k) {
            self.world_hidden(other);
        }
        self.world_mut(k).immersive = self.world_descs[k].immersive_setting();
        match self.world(k).phase {
            Phase::Off => self.world_spawn(k),
            Phase::Hidden => {
                if self.world(k).headless {
                    self.world_send(k, "headless off");
                    self.world_mut(k).headless = false;
                }
                let w = self.world_mut(k);
                w.hide_serial = w.hide_serial.wrapping_add(1);
                let Some(win) = w.window.clone() else {
                    w.phase = Phase::Starting;
                    return;
                };
                self.world_map(&win);
                let w = self.world_mut(k);
                w.phase = Phase::Waking(Instant::now(), w.commits);
                self.world_wake_timer(k);
            }
            Phase::FadingOut(start) => {
                // back the way it was going
                let done = (start.elapsed().as_secs_f64() * 1000.0 / FADE_MS).min(1.0);
                self.world_mut(k).phase = Phase::FadingIn(Instant::now() - Duration::from_secs_f64((1.0 - done) * FADE_MS / 1000.0));
            }
            _ => {}
        }
        self.request_redraw();
    }

    /// going Home: true when a world was up (it fades out; the caller tells the shell as usual)
    pub fn world_hide(&mut self) -> bool {
        for k in self.kinds() {
            let start = match self.world(k).phase {
                Phase::Shown => Instant::now(),
                Phase::FadingIn(s) => {
                    let done = (s.elapsed().as_secs_f64() * 1000.0 / FADE_MS).min(1.0);
                    Instant::now() - Duration::from_secs_f64((1.0 - done) * FADE_MS / 1000.0)
                }
                Phase::Waking(..) | Phase::Starting => {
                    self.world_hidden(k);
                    return true;
                }
                _ => continue,
            };
            self.world_mut(k).phase = Phase::FadingOut(start);
            tracing::info!("{}: fading out", self.wname(k));
            self.refocus();
            self.request_redraw();
            return true;
        }
        false
    }

    fn world_spawn(&mut self, k: Kind) {
        let (bin, args) = self.world_descs[k].command();
        let name = self.wname(k);
        let mut c = Command::new(&bin);
        c.args(&args).env("WAYLAND_DISPLAY", &self.socket_name).stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut child = match c.spawn() {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!("{name}: {bin}: {e}");
                return;
            }
        };
        let out = child.stdout.take().unwrap();
        let w = self.world_mut(k);
        w.stdin = child.stdin.take();
        w.child = Some(child);
        w.phase = Phase::Starting;
        w.headless = false;
        tracing::info!("{name}: session started");
        // non-blocking: a read never stalls the compositor
        unsafe {
            let fd = out.as_raw_fd();
            libc::fcntl(fd, libc::F_SETFL, libc::fcntl(fd, libc::F_GETFL) | libc::O_NONBLOCK);
        }
        let mut buf = Vec::new();
        let added = self.handle.insert_source(Generic::new(out, Interest::READ, Mode::Level), move |_, s, state| {
            let mut b = [0u8; 1024];
            match unsafe { s.get_mut() }.read(&mut b) {
                Ok(0) => {
                    state.world_session_gone(k);
                    return Ok(PostAction::Remove);
                }
                Ok(n) => buf.extend_from_slice(&b[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Ok(PostAction::Continue),
                Err(_) => {
                    state.world_session_gone(k);
                    return Ok(PostAction::Remove);
                }
            }
            while let Some(i) = buf.iter().position(|c| *c == b'\n') {
                let line: Vec<u8> = buf.drain(..=i).collect();
                state.world_event(k, String::from_utf8_lossy(&line).trim());
            }
            Ok(PostAction::Continue)
        });
        if let Err(e) = added {
            tracing::warn!("{name}: session output: {e}");
        }
    }

    fn world_send(&mut self, k: Kind, line: &str) {
        let ok = self.world_mut(k).stdin.as_mut().is_some_and(|s| writeln!(s, "{line}").is_ok());
        tracing::info!("{}: -> {line}{}", self.wname(k), if ok { "" } else { " (no session)" });
    }

    fn world_event(&mut self, k: Kind, line: &str) {
        tracing::info!("{}: <- {line}", self.wname(k));
        if line == "stopped" {
            self.world_session_gone(k);
        }
    }

    fn world_session_gone(&mut self, k: Kind) {
        if self.world(k).phase == Phase::Off && self.world(k).child.is_none() {
            return;
        }
        if let Some(mut c) = self.world_mut(k).child.take() {
            let _ = c.wait();
        }
        self.world_mut(k).stdin = None;
        if let Some(w) = self.world_mut(k).window.take() {
            self.space.unmap_elem(&w);
        }
        let was_up = self.up_world() == Some(k);
        self.world_mut(k).phase = Phase::Off;
        self.world_mut(k).headless = false;
        tracing::info!("{}: session ended", self.wname(k));
        self.place_windows();
        self.refocus();
        if was_up {
            self.shell_event("home");
        }
        self.request_redraw();
    }

    fn world_map(&mut self, w: &Window) {
        let out = self.output_area();
        self.space.map_element(w.clone(), out.loc, true);
        self.place_windows();
        self.refocus();
    }

    fn world_hidden(&mut self, k: Kind) {
        if let Some(w) = self.world(k).window.clone() {
            self.space.unmap_elem(&w);
        }
        let w = self.world_mut(k);
        w.phase = Phase::Hidden;
        w.hide_serial = w.hide_serial.wrapping_add(1);
        let serial = w.hide_serial;
        let _ = self.handle.insert_source(Timer::from_duration(HEADLESS_AFTER), move |_, _, state| {
            let w = state.world_mut(k);
            if w.hide_serial == serial && w.phase == Phase::Hidden && !w.headless {
                w.headless = true;
                state.world_send(k, "headless on");
            }
            TimeoutAction::Drop
        });
        self.place_windows();
        self.refocus();
        tracing::info!("{}: hidden", self.wname(k));
    }

    fn world_wake_timer(&mut self, k: Kind) {
        let _ = self.handle.insert_source(Timer::from_duration(WAKE_MAX), move |_, _, state| {
            if let Phase::Waking(..) = state.world(k).phase {
                tracing::info!("{}: no new frame within {WAKE_MAX:?}; showing the last", state.wname(k));
                state.world_mut(k).phase = Phase::FadingIn(Instant::now());
                state.request_redraw();
            }
            TimeoutAction::Drop
        });
    }

    /// a commit of one of a world's surfaces (handlers.rs)
    pub fn world_commit(&mut self, surface: &WlSurface) {
        for k in self.kinds() {
            let Some(w) = self.world(k).window.as_ref() else { continue };
            let Some(t) = w.toplevel() else { continue };
            if t.wl_surface() != surface {
                continue;
            }
            let w = self.world_mut(k);
            w.commits += 1;
            if let Phase::Waking(_, n) = w.phase
                && w.commits > n
            {
                w.phase = Phase::FadingIn(Instant::now());
                self.request_redraw();
            }
        }
    }

    /// Each frame, first: a new window of a world's taken in; the fades moved on; WORLD_FILE
    /// kept to the world shown
    pub fn world_tick(&mut self) {
        for k in self.kinds() {
            self.world_tick_one(k);
        }
        let up = self.up_world();
        if up != self.world_file_for {
            self.world_file_for = up;
            let path = std::env::var("TITAN_WORLD_FILE").unwrap_or_else(|_| WORLD_FILE.into());
            let r = match up {
                Some(k) => {
                    let text = self.world_descs[k].world_file(&std::env::var("XDG_RUNTIME_DIR").unwrap_or_default());
                    let tmp = format!("{path}.new");
                    std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, &path))
                }
                None => std::fs::remove_file(&path).or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) }),
            };
            if let Err(e) = r {
                tracing::warn!("{path}: {e}");
            }
        }
    }

    fn world_tick_one(&mut self, k: Kind) {
        if self.world(k).window.as_ref().is_some_and(|w| !w.alive()) {
            let w = self.world_mut(k);
            w.window = None;
            if w.phase != Phase::Off {
                w.phase = Phase::Starting;
            }
        }
        if self.world(k).window.is_none() {
            let desc = &self.world_descs[k];
            let found = self.space.elements().find(|w| desc.owns(w) && crate::handlers::has_drawn(w)).cloned();
            if let Some(w) = found {
                tracing::info!("{}: window {:?}", self.wname(k), crate::shell_ipc::app_id(&w));
                self.world_mut(k).window = Some(w.clone());
                match self.world(k).phase {
                    Phase::Starting | Phase::Off => {
                        if let Some(other) = self.up_world().filter(|o| *o != k) {
                            self.world_hidden(other);
                        }
                        self.world_mut(k).phase = Phase::FadingIn(Instant::now());
                        self.world_map(&w);
                    }
                    // came back by itself while hidden: stays out
                    Phase::Hidden => self.space.unmap_elem(&w),
                    _ => {}
                }
            }
        }
        match self.world(k).phase {
            Phase::FadingIn(s) if s.elapsed().as_secs_f64() * 1000.0 >= FADE_MS => {
                self.world_mut(k).phase = Phase::Shown;
                // the shell takes Home away now that it's covered
                let tile = self.world_descs[k].tile.clone();
                self.shell_event(&format!("expanded {tile}"));
                self.refocus();
            }
            Phase::FadingOut(s) if s.elapsed().as_secs_f64() * 1000.0 >= FADE_MS => self.world_hidden(k),
            Phase::FadingIn(_) | Phase::FadingOut(_) => self.request_redraw(),
            _ => {}
        }
    }

    fn world_alpha(&self, k: Kind) -> Option<f32> {
        let t = |s: Instant| (s.elapsed().as_secs_f64() * 1000.0 / FADE_MS).clamp(0.0, 1.0);
        match self.world(k).phase {
            Phase::FadingIn(s) => Some(ease(t(s)) as f32),
            Phase::FadingOut(s) => Some(1.0 - ease(t(s)) as f32),
            Phase::Shown => Some(1.0),
            _ => None,
        }
    }

    /// The worlds' elements taken out of the space's and put on top of everything, at their fades
    pub fn world_scene(&mut self, renderer: &mut GlesRenderer, space: &mut Vec<OutputElement>) {
        for k in self.kinds() {
            let Some(w) = self.world(k).window.clone() else { continue };
            let Some(t) = w.toplevel() else { continue };
            let mut ids: Vec<Id> = Vec::new();
            with_surface_tree_downward(
                t.wl_surface(),
                (),
                |_, _, _| TraversalAction::DoChildren(()),
                |s, _, _| ids.push(Id::from_wayland_resource(s)),
                |_, _, _| true,
            );
            space.retain(|e| !ids.contains(e.id()));
            let Some(alpha) = self.world_alpha(k) else { continue };
            let Some(loc) = self.space.element_location(&w) else { continue };
            let geo = w.geometry().loc;
            let at = (loc - geo).to_physical(1);
            let els: Vec<WaylandSurfaceRenderElement<GlesRenderer>> =
                render_elements_from_surface_tree(renderer, t.wl_surface(), at, 1.0, alpha, Kind2::Unspecified);
            for (i, e) in els.into_iter().enumerate() {
                space.insert(i, OutputElement::Shell(ShellElement::Surface(e)));
            }
        }
    }

    // ---- the bottom edge's swipe up: Home (input.rs, before the switcher's) ----

    pub fn world_down(&mut self, slot: TouchSlot, pos: Point<f64, Logical>, time: InputTime) -> bool {
        let out = self.output_area();
        let Some(k) = self.up_world() else { return false };
        let w = self.world_mut(k);
        if w.immersive || w.swipe.is_some() || pos.y < (out.loc.y + out.size.h) as f64 - EDGE {
            return false;
        }
        w.swipe = Some(Swipe { slot, start: pos, time, done: false });
        true
    }

    pub fn world_motion(&mut self, slot: TouchSlot, pos: Point<f64, Logical>, time: InputTime) -> bool {
        let Some(k) = self.kinds().find(|k| self.world(*k).swipe.as_ref().is_some_and(|s| s.slot == slot)) else {
            return false;
        };
        let sw = self.world_mut(k).swipe.as_mut().unwrap();
        if sw.done {
            return true;
        }
        let (dx, up) = ((pos.x - sw.start.x).abs(), sw.start.y - pos.y);
        if up >= PULL && up > dx {
            sw.done = true;
            self.shell_event("home"); // fades the world out (shell_event)
            self.check_home_later();
            return true;
        }
        if dx > SLOP && dx > up.abs() {
            // along the bottom: the world's own
            let (start, t0) = (sw.start, sw.time);
            self.world_mut(k).swipe = None;
            self.world_replay(slot, start, t0);
            if let Some(touch) = self.seat.get_touch() {
                let under = self.surface_under(pos);
                touch.motion(self, under, &MotionEvent { slot, location: pos, time });
            }
        }
        true
    }

    pub fn world_up_touch(&mut self, slot: TouchSlot, time: InputTime) -> bool {
        let Some(k) = self.kinds().find(|k| self.world(*k).swipe.as_ref().is_some_and(|s| s.slot == slot)) else {
            return false;
        };
        let sw = self.world_mut(k).swipe.take().unwrap();
        if !sw.done {
            // a tap at the bottom: the world's own (Android's navigation bar, the guest's soft keys)
            self.world_replay(slot, sw.start, sw.time);
            if let Some(touch) = self.seat.get_touch() {
                touch.up(self, &UpEvent { slot, serial: SERIAL_COUNTER.next_serial(), time });
            }
        }
        true
    }

    // ---- back and home (input.rs, before the shortcuts) ----

    /// a key while a world is up: true when it's taken here (back and home: held for HOLD_OUT,
    /// Home; shorter, a press of the world's own back or Home when let go)
    pub fn world_key(&mut self, code: u32, pressed: bool) -> bool {
        if !matches!(code, KEY_BACK | KEY_HOME) {
            return false;
        }
        if pressed {
            let Some(k) = self.up_world() else { return false };
            let w = self.world_mut(k);
            w.hold_serial = w.hold_serial.wrapping_add(1);
            let serial = w.hold_serial;
            w.hold = Some((code, serial, false));
            let _ = self.handle.insert_source(Timer::from_duration(HOLD_OUT), move |_, _, state| {
                if let Some((_, s, out)) = state.world_mut(k).hold.as_mut()
                    && *s == serial
                    && !*out
                {
                    *out = true;
                    tracing::info!("{}: back/home held, Home", state.wname(k));
                    crate::switcher::vibrate();
                    state.shell_event("home"); // fades the world out (shell_event)
                    state.check_home_later();
                }
                TimeoutAction::Drop
            });
            return true;
        }
        let Some(k) = self.kinds().find(|k| self.world(*k).hold.is_some_and(|(c, _, _)| c == code)) else {
            return false;
        };
        let (held, _, out) = self.world_mut(k).hold.take().unwrap();
        if !out && self.up_world() == Some(k) {
            // a short press: the world's own key, down and up
            let to = if held == KEY_HOME { KEY_HOMEPAGE } else { held };
            let keyboard = self.seat.get_keyboard().unwrap();
            let time = InputTime::now();
            for st in [smithay::backend::input::KeyState::Pressed, smithay::backend::input::KeyState::Released] {
                let serial = SERIAL_COUNTER.next_serial();
                keyboard.input::<(), _>(self, smithay::input::keyboard::Keycode::new(to + 8), st, serial, time, |_, _, _| {
                    smithay::input::keyboard::FilterResult::Forward
                });
            }
        }
        true
    }

    pub fn world_cancel(&mut self) {
        for k in self.kinds() {
            self.world_mut(k).swipe = None;
        }
    }

    fn world_replay(&mut self, slot: TouchSlot, start: Point<f64, Logical>, time: InputTime) {
        let Some(touch) = self.seat.get_touch() else { return };
        let under = self.surface_under(start);
        touch.down(self, under, &DownEvent { slot, location: start, serial: SERIAL_COUNTER.next_serial(), time });
        self.touch_sent = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HANDHELD: &str = "name=Handheld\nworld=handheld\nsession=titan-handheld session\napp_id=org.titanpocket.handheld\nkeys=power, volume\ncontrol=$XDG_RUNTIME_DIR/titan-handheld-keys.sock\n";
    const ANDROID: &str = "name=Android\nworld=android\nsession=titan-waydroid session\napp_id=Waydroid,waydroid.*\nimmersive=/var/lib/waydroid/titan-waydroid.conf\ncommunity=yes\n";
    const RETRO: &str = "# an emulator\nname=Retro\nsettings=/usr/local/bin/titan-retro-settings\nworld=retro\nsession=titan-retro session\napp_id=org.titanpocket.retro,titan-retro\nimmersive=~/.local/share/titan-retro/settings\n";

    #[test]
    fn descriptors() {
        let a = Desc::parse(ANDROID).unwrap();
        assert_eq!((a.name.as_str(), a.tile.as_str()), ("android", "titan-android"));
        assert_eq!(a.command(), ("titan-waydroid".to_string(), vec!["session".to_string()]));
        // the app ids as before: Waydroid's full UI in any case, its apps by prefix
        assert!(a.owns_id("Waydroid") && a.owns_id("waydroid") && a.owns_id("waydroid.org.fdroid"));
        assert!(!a.owns_id("org.titanpocket.retro") && !a.owns_id("waydroidx"));
        let w = Desc::parse(RETRO).unwrap();
        assert_eq!((w.name.as_str(), w.tile.as_str()), ("retro", "titan-retro"));
        assert!(w.owns_id("org.titanpocket.retro") && w.owns_id("titan-retro") && !w.owns_id("Waydroid"));
        // not a world: a settings plug-in only
        assert_eq!(Desc::parse("name=Other\nsettings=/bin/true\n"), None);
        assert_eq!(Desc::parse("world=x\napp_id=x\n"), None);
    }

    #[test]
    fn loaded_in_order_and_replaced() {
        let base = std::env::temp_dir().join(format!("titan-comp-systems-{}", std::process::id()));
        let (usr, var) = (base.join("usr"), base.join("var"));
        std::fs::create_dir_all(&usr).unwrap();
        std::fs::create_dir_all(&var).unwrap();
        std::fs::write(usr.join("retro.conf"), RETRO).unwrap();
        std::fs::write(usr.join("android.conf"), ANDROID).unwrap();
        std::fs::write(usr.join("notes.txt"), ANDROID).unwrap();
        std::fs::write(var.join("retro.conf"), RETRO.replace("titan-retro session", "/var/local/titan-apps/titan-retro session")).unwrap();
        let d = Desc::load(&[usr.display().to_string(), var.display().to_string()]);
        assert_eq!(d.iter().map(|d| d.name.as_str()).collect::<Vec<_>>(), ["android", "retro"]);
        assert_eq!(d[1].session[0], "/var/local/titan-apps/titan-retro");
        // TITAN_RETRO still names the stand-in for a session given by its path
        assert_eq!(d[1].command().1, ["session"]);
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn world_file_for_the_keys() {
        let p = Desc::parse(HANDHELD).unwrap();
        assert_eq!(p.world_file("/run/user/1000"), "name=handheld\nkeys=power,volume\ncontrol=/run/user/1000/titan-handheld-keys.sock\n");
        // Android takes none of the phone's keys
        assert_eq!(Desc::parse(ANDROID).unwrap().world_file("/run/user/1000"), "name=android\nkeys=\ncontrol=\n");
    }

}
