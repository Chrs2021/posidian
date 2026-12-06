//! The input method's compositor side. Apps type through text-input-v3 (GTK 4, Chromium with
//! --enable-wayland-ime, foot); titan-ime is the input method (input-method-v2): it sees the text
//! around the cursor and offers words in a bar at the bottom of the screen, and a tap on Sym
//! opens its bar of characters the keyboard lacks and emoji.
//!
//! From titan-ime: `bar H`, the visible bar's height (its surface keeps one height, clear above
//! the bar, so it never resizes: titan-ime's main.rs says why).
//!
//! What titan-ime can't learn from the protocol comes on $XDG_RUNTIME_DIR/titan-comp-ime.sock
//! (TITAN_COMP_IME_SOCK), a line at a time, to every connection:
//!     on APP_ID PURPOSE   a text field took input: the app (its window's app_id) and what the
//!                         field is for: normal, terminal or secret (passwords, PINs, sensitive)
//!     off                 no text field has input
//!     sym                 Sym was tapped (pressed and released with no other key: Sym held with
//!                         a key is still Control) while a text field has input
//!
//! The bar is titan-ime's layer surface `titan-ime` at the bottom, over the apps (they ask for
//! the whole screen as their least size, so they can't be made shorter). When the text cursor
//! would be under it, the top app slides up until the cursor clears it (the pan). titan-ime
//! learns nothing of the cursor; the compositor does through an input popup surface titan-ime
//! makes and never draws: Smithay passes the text input's cursor rectangle only to popups.

use std::{
    io::{Read, Write},
    os::unix::net::{UnixListener, UnixStream},
};

use smithay::{
    desktop::{WindowSurfaceType, layer_map_for_output},
    reexports::{
        calloop::{Interest, LoopHandle, Mode, PostAction, generic::Generic},
        wayland_protocols::wp::text_input::zv3::server::zwp_text_input_v3::{ContentHint, ContentPurpose},
        wayland_server::protocol::wl_surface::WlSurface,
    },
    utils::{Logical, Rectangle},
    wayland::{
        compositor::get_parent,
        input_method::{InputMethodHandler, PopupSurface},
        text_input::TextInputActivation,
    },
};

use crate::Comp;

/// the evdev code of Sym (KEY_COMPOSE)
const KEY_SYM: u32 = 127;
/// room left between the cursor and the bar, px
const PAN_MARGIN: i32 = 12;

#[derive(Default)]
pub struct Ime {
    clients: Vec<UnixStream>,
    /// a text field has input
    active: bool,
    /// Sym is down and no other key has been since
    sym_alone: bool,
    /// the text cursor, in its surface (from titan-ime's popup), and that surface
    cursor: Option<(WlSurface, Rectangle<i32, Logical>)>,
    /// how far the top app is slid up, px (easing toward pan_target)
    pub pan: i32,
    pan_target: i32,
    /// the slide under way: where it started, when
    pan_from: (i32, Option<std::time::Instant>),
    /// the bar's height as titan-ime says (`bar H`): its surface is taller, clear above the bar
    bar_h: Option<i32>,
}

/// how long the app takes to slide up or down, ms
const PAN_MS: f64 = 220.0;

pub fn sock_path() -> String {
    std::env::var("TITAN_COMP_IME_SOCK").unwrap_or_else(|_| {
        format!("{}/titan-comp-ime.sock", std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into()))
    })
}

pub fn init(handle: &LoopHandle<'static, Comp>) {
    let path = sock_path();
    let _ = std::fs::remove_file(&path);
    let listener = match UnixListener::bind(&path) {
        Ok(l) => l,
        Err(e) => {
            tracing::warn!("ime socket {path}: {e}");
            return;
        }
    };
    let _ = listener.set_nonblocking(true);
    tracing::info!("ime socket {path}");
    let h = handle.clone();
    let _ = handle.insert_source(Generic::new(listener, Interest::READ, Mode::Level), move |_, l, state: &mut Comp| {
        while let Ok((stream, _)) = l.accept() {
            let _ = stream.set_nonblocking(true);
            // a newcomer learns where things stand
            let mut s = stream;
            let now = state.ime_state_line();
            let _ = s.write_all(format!("{now}\n").as_bytes());
            if let Ok(reader) = s.try_clone() {
                let mut buf = Vec::new();
                let _ = h.insert_source(Generic::new(reader, Interest::READ, Mode::Level), move |_, r, state: &mut Comp| {
                    let mut b = [0u8; 256];
                    match unsafe { r.get_mut() }.read(&mut b) {
                        Ok(0) => return Ok(PostAction::Remove),
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Ok(PostAction::Continue),
                        Err(_) => return Ok(PostAction::Remove),
                        Ok(n) => buf.extend_from_slice(&b[..n]),
                    }
                    while let Some(i) = buf.iter().position(|c| *c == b'\n') {
                        let line: Vec<u8> = buf.drain(..=i).collect();
                        if let Some(h) = String::from_utf8_lossy(&line).trim().strip_prefix("bar ").and_then(|v| v.parse::<i32>().ok()) {
                            state.ime.bar_h = Some(h.max(0));
                            state.ime_update_pan();
                        }
                    }
                    Ok(PostAction::Continue)
                });
            }
            state.ime.clients.push(s);
        }
        Ok(PostAction::Continue)
    });
}

fn purpose_word(content: Option<(ContentHint, ContentPurpose)>) -> &'static str {
    match content {
        Some((_, ContentPurpose::Password | ContentPurpose::Pin)) => "secret",
        Some((hint, _)) if hint.intersects(ContentHint::SensitiveData | ContentHint::HiddenText) => "secret",
        Some((_, ContentPurpose::Terminal)) => "terminal",
        _ => "normal",
    }
}

impl Comp {
    fn ime_send(&mut self, line: &str) {
        let msg = format!("{line}\n");
        self.ime.clients.retain_mut(|c| c.write_all(msg.as_bytes()).is_ok());
    }

    fn ime_state_line(&self) -> String {
        if self.ime.active { format!("on {} normal", self.focused_app_id()) } else { "off".into() }
    }

    /// the app_id of the window with the keyboard ("-" when none)
    fn focused_app_id(&self) -> String {
        let focus = self.seat.get_keyboard().and_then(|k| k.current_focus());
        let mut root = focus;
        while let Some(p) = root.as_ref().and_then(get_parent) {
            root = Some(p);
        }
        let id = root.and_then(|s| self.window_for(&s)).map(|w| crate::shell_ipc::app_id(&w)).unwrap_or_default();
        if id.is_empty() { "-".into() } else { id.replace(' ', "_") }
    }

    /// a key (evdev code), pressed or released: a lone tap of Sym goes to titan-ime
    pub fn ime_key(&mut self, code: u32, pressed: bool) {
        if code == KEY_SYM {
            if pressed {
                self.ime.sym_alone = true;
            } else if std::mem::take(&mut self.ime.sym_alone) && self.ime.active {
                self.ime_send("sym");
            }
        } else if pressed {
            self.ime.sym_alone = false;
        }
    }

    /// The bar's height when it's on screen (titan-ime's `titan-ime` layer surface, drawn)
    pub fn ime_bar(&self) -> i32 {
        let Some(output) = self.output.as_ref() else { return 0 };
        let map = layer_map_for_output(output);
        map.layers()
            .filter(|l| l.namespace() == "titan-ime")
            .filter(|l| smithay::backend::renderer::utils::with_renderer_surface_state(l.wl_surface(), |s| s.buffer().is_some()).unwrap_or(false))
            .filter_map(|l| map.layer_geometry(l))
            .map(|g| self.ime.bar_h.map_or(g.size.h, |h| h.min(g.size.h)))
            .max()
            .unwrap_or(0)
    }

    /// The pan from the cursor and the bar: how far the window with the cursor must slide up
    /// for the cursor to show above the bar. Placed again when it changes.
    pub fn ime_update_pan(&mut self) {
        let bar = self.ime_bar();
        tracing::debug!("ime: pan check: active {} bar {bar} cursor {:?}", self.ime.active, self.ime.cursor.as_ref().map(|c| c.1));
        let mut pan = 0;
        if self.ime.active
            && bar > 0
            && let Some((surface, rect)) = self.ime.cursor.clone()
        {
            let mut root = surface.clone();
            while let Some(p) = get_parent(&root) {
                root = p;
            }
            // the surface's place on the output (subsurface offsets left out: GTK and Chromium
            // draw their text fields in the toplevel's own surface)
            if let Some(w) = self.window_for(&root)
                && let Some(loc) = self.space.element_location(&w)
            {
                let top = loc.y - w.geometry().loc.y + self.ime.pan;
                let bottom = top + rect.loc.y + rect.size.h;
                let limit = self.output_area().size.h - bar - PAN_MARGIN;
                pan = (bottom - limit).max(0);
            }
        }
        if pan != self.ime.pan_target {
            tracing::info!("ime: pan {} -> {pan} (bar {bar})", self.ime.pan);
            self.ime.pan_target = pan;
            // eased there (an ease-out cubic over PAN_MS), a step a frame
            let running = self.ime.pan_from.1.is_some();
            self.ime.pan_from = (self.ime.pan, Some(std::time::Instant::now()));
            if !running {
                let _ = self.handle.insert_source(
                    smithay::reexports::calloop::timer::Timer::from_duration(std::time::Duration::from_millis(0)),
                    |_, _, state| state.ime_pan_step(),
                );
            }
        }
    }

    fn ime_pan_step(&mut self) -> smithay::reexports::calloop::timer::TimeoutAction {
        use smithay::reexports::calloop::timer::TimeoutAction;
        let (from, Some(t0)) = self.ime.pan_from else { return TimeoutAction::Drop };
        let t = (t0.elapsed().as_secs_f64() * 1000.0 / PAN_MS).min(1.0);
        let e = 1.0 - (1.0 - t).powi(3);
        let pan = from + ((self.ime.pan_target - from) as f64 * e).round() as i32;
        if pan != self.ime.pan {
            self.ime.pan = pan;
            self.place_windows();
            self.request_redraw();
        }
        if t >= 1.0 {
            self.ime.pan_from = (self.ime.pan, None);
            return TimeoutAction::Drop;
        }
        TimeoutAction::ToDuration(std::time::Duration::from_millis(16))
    }

    /// whether a layer surface is the input method's bar (its commits move the pan)
    pub fn is_ime_bar(&self, surface: &WlSurface) -> bool {
        self.output.as_ref().is_some_and(|o| {
            layer_map_for_output(o).layer_for_surface(surface, WindowSurfaceType::TOPLEVEL).is_some_and(|l| l.namespace() == "titan-ime")
        })
    }
}

impl TextInputActivation for Comp {
    fn activated(&mut self, content: Option<(ContentHint, ContentPurpose)>) {
        self.ime.active = true;
        let line = format!("on {} {}", self.focused_app_id(), purpose_word(content));
        self.ime_send(&line);
    }

    fn deactivated(&mut self) {
        self.ime.active = false;
        self.ime.cursor = None;
        self.ime_send("off");
        self.ime_update_pan();
    }
}

impl InputMethodHandler for Comp {
    // titan-ime's popup is never drawn: it only carries the text cursor's rectangle
    fn new_popup(&mut self, surface: PopupSurface) {
        self.ime_popup_moved(&surface);
    }

    fn dismiss_popup(&mut self, _surface: PopupSurface) {
        self.ime.cursor = None;
        self.ime_update_pan();
    }

    fn popup_repositioned(&mut self, surface: PopupSurface) {
        self.ime_popup_moved(&surface);
    }

    fn parent_geometry(&self, parent: &WlSurface) -> Rectangle<i32, Logical> {
        self.window_for(parent).and_then(|w| self.space.element_geometry(&w)).unwrap_or_default()
    }
}

impl Comp {
    fn ime_popup_moved(&mut self, popup: &PopupSurface) {
        let parent = popup.get_parent().map(|p| p.surface.clone());
        let rect = popup.text_input_rectangle();
        tracing::debug!("ime: popup parent {} rect {rect:?}", parent.is_some());
        self.ime.cursor = parent.filter(|_| rect.size.h > 0).map(|s| (s, rect));
        self.ime_update_pan();
    }
}
