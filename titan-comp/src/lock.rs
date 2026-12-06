//! The session lock (ext-session-lock-v1) and going idle.
//!
//! The shell (titan-shell) locks: while locked only its lock surface is drawn (black until it
//! has one) and it alone gets input, the gesture and the switcher included. The lock is
//! confirmed (`locked`) after a frame with the lock surface in it, or after CONFIRM_WAIT of
//! blank frames. On unlock the lock screen's last frame falls away over the desktop, as Weston's
//! did (titan_fall: it shrinks toward the middle as it falls, its depth 1 + 14 t^2, and fades
//! out over FALL_MS; Weston's few degrees of tumble are left out); input waits until it's gone.
//! With Home mapped the shell does the transition instead (the lock screen's clock falls into
//! Home's): the last frame is only held, opaque, until Home commits its first frame of it.
//! A shell that goes away while locked leaves the screen black and locked until a shell locks
//! again (a new lock takes over a dead one's); a shell that connects then is told `lock`.
//!
//! Idle: after the configured time without input (weston.ini's `[core] idle-time`, seconds, the
//! Display app's Screen timeout; Weston's default 300; 0 never; TITAN_COMP_IDLE overrides) the
//! shell is told `idle` (shell_ipc.rs), once until the next input: it locks and asks
//! titan-powerkey for the screen off. It doesn't count while a visible surface inhibits idle
//! (screen.rs: a video playing) or while the screen is off.

use std::time::{Duration, Instant};

use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            Bind, Color32F, Frame, Offscreen, Renderer,
            element::{
                Element, Id, Kind, RenderElement,
                surface::{WaylandSurfaceRenderElement, render_elements_from_surface_tree},
                texture::TextureRenderElement,
            },
            gles::{GlesRenderer, GlesTexture},
        },
    },
    desktop::{layer_map_for_output, utils::send_frames_surface_tree},
    output::Output,
    reexports::{
        calloop::timer::{TimeoutAction, Timer},
        wayland_protocols::ext::session_lock::v1::server::ext_session_lock_v1::ExtSessionLockV1,
        wayland_server::{Resource, protocol::wl_output::WlOutput},
    },
    utils::{Buffer, Rectangle, Scale, Size, Transform},
    wayland::session_lock::{LockSurface, SessionLockHandler, SessionLockManagerState, SessionLocker},
};

use crate::{Comp, switcher::ShellElement};

const FALL_MS: f64 = 350.0; // (700 until 2026-11-15: the unlock felt drawn out)
const CONFIRM_WAIT: Duration = Duration::from_millis(300);
const HOLD_MAX: Duration = Duration::from_millis(400);

pub struct Lock {
    pub manager: SessionLockManagerState,
    locked: bool,
    owner: Option<ExtSessionLockV1>,
    pending: Option<SessionLocker>,
    surface: Option<LockSurface>,
    /// the lock screen's last frame, falling (or held, Home taking over), since
    fall: Option<(GlesTexture, Size<i32, Buffer>, Instant)>,
    /// Home is mapped: its clock takes the lock screen's (the shell draws it); the last frame
    /// is held, opaque, until Home's first frame after the unlock (or HOLD_MAX)
    hold: bool,
    last_input: Instant,
    idle_sent: bool,
}

impl Lock {
    pub fn new(manager: SessionLockManagerState) -> Lock {
        Lock {
            manager,
            locked: false,
            owner: None,
            pending: None,
            surface: None,
            fall: None,
            hold: false,
            last_input: Instant::now(),
            idle_sent: false,
        }
    }

    /// locked, or the lock screen still falling: the desktop takes no input
    pub fn holds_input(&self) -> bool {
        self.locked || self.fall.is_some()
    }

    pub fn locked(&self) -> bool {
        self.locked
    }

    /// locked, and the client that locked is gone (a shell connecting is asked to lock again)
    pub fn orphaned(&self) -> bool {
        self.locked && !self.owner.as_ref().is_some_and(|o| o.is_alive())
    }

    /// the lock surface (while locked)
    pub fn surface(&self) -> Option<&LockSurface> {
        self.surface.as_ref().filter(|s| self.locked && s.alive())
    }
}

/// seconds without input before the session goes idle; None: never
fn idle_time() -> Option<u64> {
    let secs = match std::env::var("TITAN_COMP_IDLE") {
        Ok(v) => v.trim().parse().ok(),
        Err(_) => {
            let path = std::env::var("XDG_CONFIG_HOME")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|_| std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".config"))
                .join("weston.ini");
            let text = std::fs::read_to_string(&path)
                .or_else(|_| std::fs::read_to_string("/etc/xdg/weston/weston.ini"))
                .unwrap_or_default();
            let mut core = false;
            let mut found = None;
            for line in text.lines().map(str::trim) {
                if line.starts_with('[') {
                    core = line == "[core]";
                } else if core && let Some((k, v)) = line.split_once('=') && k.trim() == "idle-time" {
                    found = v.trim().parse().ok();
                }
            }
            Some(found.unwrap_or(300))
        }
    };
    secs.filter(|s| *s > 0)
}

/// draw a surface tree into a texture of `size` (the lock screen's last frame)
fn snapshot(renderer: &mut GlesRenderer, ls: &LockSurface, size: Size<i32, Buffer>) -> Result<GlesTexture, String> {
    let elements: Vec<WaylandSurfaceRenderElement<GlesRenderer>> =
        render_elements_from_surface_tree(renderer, ls.wl_surface(), (0, 0), 1.0, 1.0, Kind::Unspecified);
    if elements.is_empty() {
        return Err("nothing drawn yet".into());
    }
    let mut tex: GlesTexture = renderer.create_buffer(Fourcc::Abgr8888, size).map_err(|e| format!("{e:?}"))?;
    let mut fb = renderer.bind(&mut tex).map_err(|e| format!("{e:?}"))?;
    let out = Size::from((size.w, size.h));
    let mut frame = renderer.render(&mut fb, out, Transform::Normal).map_err(|e| format!("{e:?}"))?;
    frame.clear(Color32F::new(0.0, 0.0, 0.0, 1.0), &[Rectangle::from_size(out)]).map_err(|e| format!("{e:?}"))?;
    for e in elements.iter().rev() {
        let dst = e.geometry(Scale::from(1.0));
        e.draw(&mut frame, e.src(), dst, &[Rectangle::from_size(dst.size)], &[], None).map_err(|e| format!("{e:?}"))?;
    }
    let _ = frame.finish().map_err(|e| format!("{e:?}"))?;
    drop(fb);
    Ok(tex)
}

fn smooth(a: f64, b: f64, t: f64) -> f64 {
    let t = ((t - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

impl Comp {
    /// What a frame draws for the lock: Some(only these) while locked; else the falling lock
    /// screen (if it is) goes on top of `shell`, the desktop's other elements
    pub fn lock_elements(&mut self, renderer: &mut GlesRenderer, shell: &mut Vec<ShellElement>) -> bool {
        if self.lock.locked {
            let els: Vec<WaylandSurfaceRenderElement<GlesRenderer>> = match self.lock.surface() {
                Some(s) => render_elements_from_surface_tree(renderer, s.wl_surface(), (0, 0), 1.0, 1.0, Kind::Unspecified),
                None => Vec::new(),
            };
            // the lock surface drawn: the lock can be confirmed after this frame
            if !els.is_empty()
                && let Some(l) = self.lock.pending.take()
            {
                // (confirmed now: the frame queued with it shows no client of the desktop)
                l.lock();
            }
            *shell = els.into_iter().map(ShellElement::from).collect();
            return true;
        }
        if let Some((tex, size, t0)) = self.lock.fall.as_ref() {
            let t = if self.lock.hold { 0.0 } else { t0.elapsed().as_secs_f64() * 1000.0 / FALL_MS };
            if t >= 1.0 || (self.lock.hold && t0.elapsed() >= HOLD_MAX) {
                self.lock.hold = false;
                self.lock.fall = None;
                self.refocus();
                return false;
            }
            let k = 1.0 / (1.0 + 14.0 * t * t);
            let fade = 1.0 - smooth(0.1, 0.95, t);
            let (w, h) = (size.w as f64 * k, size.h as f64 * k);
            let (x, y) = ((size.w as f64 - w) / 2.0, (size.h as f64 - h) / 2.0);
            let el = TextureRenderElement::from_static_texture(
                Id::new(),
                renderer.context_id(),
                (x, y),
                tex.clone(),
                1,
                Transform::Normal,
                Some(fade as f32),
                Some(Rectangle::from_size((size.w as f64, size.h as f64).into())),
                Some(Size::from((w.round().max(1.0) as i32, h.round().max(1.0) as i32))),
                None,
                Kind::Unspecified,
            );
            shell.insert(0, ShellElement::from(el));
            // the next step of it
            self.request_redraw();
        }
        false
    }

    /// after a frame: the lock surface's frame callback
    pub fn lock_frame_done(&mut self, output: &Output, now: Duration) {
        if let Some(s) = self.lock.surface() {
            send_frames_surface_tree(s.wl_surface(), output, now, Some(Duration::from_millis(16)), |_, _| Some(output.clone()));
        }
    }

    /// a layer surface committed: Home's first frame after an unlock ends the hold
    pub fn lock_layer_commit(&mut self, namespace: &str) {
        if self.lock.hold && namespace == "titan-home" && !self.lock.locked {
            self.lock.hold = false;
            self.lock.fall = None;
            self.refocus();
            self.request_redraw();
        }
    }

    /// input came: the idle time starts again
    pub fn input_seen(&mut self) {
        self.lock.last_input = Instant::now();
        self.lock.idle_sent = false;
    }

    /// every second: idle long enough, the shell is told (once until the next input)
    pub fn idle_check(&mut self) {
        if self.lock.idle_sent || self.screen.off {
            return;
        }
        // a video playing, say (screen.rs): the idle time starts when it stops
        if self.idle_inhibited() {
            self.lock.last_input = Instant::now();
            return;
        }
        let Some(secs) = idle_time() else { return };
        if self.lock.last_input.elapsed() >= Duration::from_secs(secs) {
            self.lock.idle_sent = true;
            tracing::info!("idle {secs} s");
            self.shell_event("idle");
        }
    }

    /// start the idle check (main.rs)
    pub fn idle_init(&mut self) {
        let _ = self.handle.insert_source(Timer::from_duration(Duration::from_secs(1)), |_, _, state| {
            state.idle_check();
            TimeoutAction::ToDuration(Duration::from_secs(1))
        });
    }
}

impl SessionLockHandler for Comp {
    fn lock_state(&mut self) -> &mut SessionLockManagerState {
        &mut self.lock.manager
    }

    fn lock(&mut self, confirmation: SessionLocker) {
        if self.lock.locked && self.lock.owner.as_ref().is_some_and(|o| o.is_alive()) {
            tracing::warn!("lock: already locked by a live client: refused");
            return; // dropped: `finished` to the asker
        }
        tracing::info!("locked");
        self.lock.owner = Some(confirmation.ext_session_lock().clone());
        self.lock.locked = true;
        self.lock.surface = None;
        self.lock.fall = None;
        self.lock.hold = false;
        self.lock.pending = Some(confirmation);
        // nothing of the desktop stays in the way: menus closed, the switcher gone
        self.end_popup_grab(None);
        self.switcher_reset();
        if let Some(t) = self.seat.get_touch() {
            t.cancel(self);
        }
        self.refocus();
        self.request_redraw();
        // no lock surface yet: confirmed after blank frames
        let _ = self.handle.insert_source(Timer::from_duration(CONFIRM_WAIT), |_, _, state| {
            if let Some(l) = state.lock.pending.take() {
                l.lock();
            }
            TimeoutAction::Drop
        });
    }

    fn unlock(&mut self) {
        tracing::info!("unlocked");
        // its last frame falls away over the desktop
        let size = self.output_area().size;
        let bsize: Size<i32, Buffer> = Size::from((size.w, size.h));
        let surface = self.lock.surface.take();
        // Home showing: the shell takes the clock into Home's; the last frame waits for it
        self.lock.hold = self.output.as_ref().is_some_and(|o| layer_map_for_output(o).layers().any(|l| l.namespace() == "titan-home"));
        if let (Some(s), Some(b)) = (surface.as_ref().filter(|s| s.alive()), self.backend.as_mut()) {
            match snapshot(b.renderer(), s, bsize) {
                Ok(tex) => self.lock.fall = Some((tex, bsize, Instant::now())),
                Err(e) => tracing::warn!("lock screen's last frame: {e}"),
            }
        }
        self.lock.locked = false;
        self.lock.owner = None;
        self.lock.pending = None;
        self.input_seen();
        self.refocus();
        self.request_redraw();
    }

    fn new_surface(&mut self, surface: LockSurface, _output: WlOutput) {
        if self.lock.owner.as_ref() != Some(surface.ext_session_lock()) {
            return; // a lock that lost
        }
        let size = self.output_area().size;
        // the whole output (Smithay sends this configure after this returns)
        surface.with_pending_state(|s| s.size = Some((size.w as u32, size.h as u32).into()));
        self.lock.surface = Some(surface);
        self.refocus();
        self.request_redraw();
    }
}
