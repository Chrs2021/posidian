use std::{ffi::OsString, sync::Arc, time::Instant};

use smithay::{
    backend::{
        renderer::{damage::OutputDamageTracker, gles::GlesRenderer},
        winit::WinitGraphicsBackend,
    },
    desktop::{PopupManager, Space, Window, WindowSurfaceType, layer_map_for_output},
    input::{Seat, SeatState, keyboard::XkbConfig},
    output::Output,
    reexports::{
        calloop::{EventLoop, Interest, LoopHandle, LoopSignal, Mode, PostAction, generic::Generic},
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_server::{
            Display, DisplayHandle,
            backend::{ClientData, ClientId, DisconnectReason},
            protocol::wl_surface::WlSurface,
        },
    },
    utils::{Logical, Point, Rectangle, SERIAL_COUNTER},
    wayland::{
        compositor::{CompositorClientState, CompositorState, with_states},
        dmabuf::{DmabufGlobal, DmabufState},
        output::OutputManagerState,
        selection::data_device::DataDeviceState,
        shell::{
            wlr_layer::{KeyboardInteractivity, Layer as WlrLayer, WlrLayerShellState},
            xdg::{SurfaceCachedState, XdgShellState},
        },
        idle_inhibit::IdleInhibitManagerState,
        session_lock::SessionLockManagerState,
        shm::ShmState,
        socket::ListeningSocketSource,
    },
};

use crate::render::Stats;

/// What draws the output: a window in another compositor (milestone 0), or the phone's display
/// itself (drm.rs)
pub enum Backend {
    Winit(WinitGraphicsBackend<GlesRenderer>),
    Drm(Box<crate::drm::Drm>),
}

impl Backend {
    pub fn renderer(&mut self) -> &mut GlesRenderer {
        match self {
            Backend::Winit(b) => b.renderer(),
            Backend::Drm(d) => &mut d.renderer,
        }
    }
}

pub struct Comp {
    pub start_time: Instant,
    pub socket_name: OsString,
    pub display_handle: DisplayHandle,
    pub loop_signal: LoopSignal,

    pub space: Space<Window>,
    pub popups: PopupManager,
    pub output: Option<Output>,

    pub compositor_state: CompositorState,
    pub xdg_shell_state: XdgShellState,
    pub layer_shell_state: WlrLayerShellState,
    pub shm_state: ShmState,
    pub output_manager_state: OutputManagerState,
    pub seat_state: SeatState<Comp>,
    pub data_device_state: DataDeviceState,
    pub dmabuf_state: Option<(DmabufState, DmabufGlobal)>,
    pub seat: Seat<Self>,

    pub backend: Option<Backend>,
    pub handle: LoopHandle<'static, Comp>,
    /// touch points went to clients since the last touch frame
    pub touch_sent: bool,
    /// client commits so far (the display backend's idle logic)
    pub commit_count: u64,
    /// commits of the shell's Home (titan-home): a flip hands over to it once it has drawn
    pub home_commits: u64,
    /// the shell's connections (shell_ipc.rs)
    pub shell_clients: Vec<std::os::unix::net::UnixStream>,
    pub damage_tracker: Option<OutputDamageTracker>,
    pub stats: Stats,
    pub switcher: crate::switcher::Switcher,
    pub edge: crate::edge::Edge,
    /// apps in full screen, the bar hidden (fullscreen.rs)
    pub full: crate::fullscreen::Fullscreen,
    /// flips' last faces, held flat until Home has drawn the tile (flip.rs)
    pub handovers: crate::flip::Handovers,
    /// a screenshot to take of the next frame (TITAN_COMP_SCRIPT)
    pub shot: Option<String>,
    /// the drawn frame itself to read back after the next frame (TITAN_COMP_SCRIPT `grab=PATH`,
    /// or /run/titan/comp.grab on the display): what partial redraws left on screen
    pub grab: Option<String>,
    /// the open menus' grab, with their root surface (handlers.rs)
    pub popup_grab: Option<(WlSurface, smithay::desktop::PopupGrab<Comp>)>,
    /// the session lock and idle (lock.rs)
    pub lock: crate::lock::Lock,
    /// frosted glass behind some layer surfaces (blur.rs)
    pub blur: crate::blur::Blur,
    /// the screen off, and idle inhibitors (screen.rs)
    pub screen: crate::screen::Screen,
    /// titan-input's repeat and shortcuts (shortcuts.rs)
    pub shortcuts: crate::shortcuts::Shortcuts,
    /// the touchpad as a pointing stick (pad.rs)
    pub pad: crate::pad::Pad,
    /// an app opening from Home (launch.rs)
    pub launch: crate::launch::Launch,
    /// apps closing back onto Home (close.rs)
    pub close: crate::close::Close,
    /// counts what takes Home away on purpose (an app opened or raised): a Home check asked
    /// for before one of those is void (handlers.rs check_home_later)
    pub home_away: u32,
    /// home_away when Home was last asked for (`home`, `no-windows`): while it's still that, no
    /// app has been opened or raised since, so Home is what the user is to see (bar_hidden)
    pub home_asked: Option<u32>,
    /// apps whose content is another client's window (page.rs: the browser)
    pub pages: crate::page::Pages,
    /// the input method's side (ime.rs)
    pub ime: crate::ime::Ime,
    /// the worlds, from their descriptors (Android, any plugged in), and each
    /// one's state as it fades in and out (world.rs), by world::Kind
    pub world_descs: Vec<crate::world::Desc>,
    pub worlds: Vec<crate::world::World>,
    /// the world WORLD_FILE names (world.rs: titan-powerkey's view of the shown world)
    pub world_file_for: Option<crate::world::Kind>,
    _text_input_state: smithay::wayland::text_input::TextInputManagerState,
    _input_method_state: smithay::wayland::input_method::InputMethodManagerState,
    _viewporter_state: smithay::wayland::viewporter::ViewporterState,
    _presentation_state: smithay::wayland::presentation::PresentationState,
}

impl Comp {
    pub fn new(event_loop: &mut EventLoop<'static, Self>, display: Display<Self>) -> Self {
        let dh = display.handle();

        let compositor_state = CompositorState::new::<Self>(&dh);
        let xdg_shell_state = XdgShellState::new::<Self>(&dh);
        let layer_shell_state = WlrLayerShellState::new::<Self>(&dh);
        let shm_state = ShmState::new::<Self>(&dh, vec![]);
        let output_manager_state = OutputManagerState::new_with_xdg_output::<Self>(&dh);
        let data_device_state = DataDeviceState::new::<Self>(&dh);
        let lock = crate::lock::Lock::new(SessionLockManagerState::new::<Self, _>(&dh, |_| true));
        let screen = crate::screen::Screen::new(IdleInhibitManagerState::new::<Self>(&dh));
        // Chromium sizes its buffers through wp_viewporter and paces its frames on wp_presentation
        let viewporter_state = smithay::wayland::viewporter::ViewporterState::new::<Self>(&dh);
        let presentation_state = smithay::wayland::presentation::PresentationState::new::<Self>(&dh, libc::CLOCK_MONOTONIC as u32);
        // typing through an input method (ime.rs): text-input for the apps, input-method for titan-ime
        let text_input_state = smithay::wayland::text_input::TextInputManagerState::new::<Self>(&dh);
        let input_method_state = smithay::wayland::input_method::InputMethodManagerState::new::<Self, _>(&dh, |_client| true);

        let mut seat_state = SeatState::new();
        let mut seat: Seat<Self> = seat_state.new_wl_seat(&dh, "seat0");
        // the Titan Pocket's own layout (Alt + letter types the keycap's symbol), else the default
        let titan = XkbConfig { layout: "titanpocket", ..Default::default() };
        if seat.add_keyboard(titan, 400, 25).is_err() {
            tracing::warn!("no titanpocket xkb layout, using the default");
            seat.add_keyboard(XkbConfig::default(), 400, 25).unwrap();
        }
        seat.add_pointer();
        seat.add_touch();

        let socket_name = Self::init_wayland_listener(display, event_loop);

        // the worlds' descriptors (world.rs)
        let world_descs = crate::world::Desc::load(&crate::world::Desc::dirs());
        Self {
            start_time: Instant::now(),
            socket_name,
            display_handle: dh,
            loop_signal: event_loop.get_signal(),
            space: Space::default(),
            popups: PopupManager::default(),
            output: None,
            compositor_state,
            xdg_shell_state,
            layer_shell_state,
            shm_state,
            output_manager_state,
            seat_state,
            data_device_state,
            dmabuf_state: None,
            seat,
            backend: None,
            handle: event_loop.handle(),
            touch_sent: false,
            commit_count: 0,
            home_commits: 0,
            shell_clients: Vec::new(),
            damage_tracker: None,
            stats: Stats::default(),
            switcher: crate::switcher::Switcher::default(),
            shot: None,
            grab: None,
            popup_grab: None,
            lock,
            blur: crate::blur::Blur::default(),
            screen,
            shortcuts: Default::default(),
            pad: Default::default(),
            launch: Default::default(),
            close: Default::default(),
            home_away: 0,
            home_asked: None,
            worlds: world_descs.iter().map(|_| crate::world::World::new()).collect(),
            world_descs,
            world_file_for: None,
            pages: Default::default(),
            edge: Default::default(),
            full: Default::default(),
            handovers: Default::default(),
            ime: Default::default(),
            _text_input_state: text_input_state,
            _input_method_state: input_method_state,
            _viewporter_state: viewporter_state,
            _presentation_state: presentation_state,
        }
    }

    /// draw again soon
    pub fn request_redraw(&mut self) {
        match self.backend.as_mut() {
            Some(Backend::Winit(b)) => b.window().request_redraw(),
            Some(Backend::Drm(_)) => crate::drm::schedule(self),
            None => {}
        }
    }

    fn init_wayland_listener(display: Display<Comp>, event_loop: &mut EventLoop<'static, Self>) -> OsString {
        // TITAN_COMP_SOCKET names it (tests: so they never take wayland-1, Weston's); else the
        // first free wayland-N
        let socket = match std::env::var("TITAN_COMP_SOCKET") {
            Ok(name) => ListeningSocketSource::with_name(&name).expect("wayland socket"),
            Err(_) => ListeningSocketSource::new_auto().unwrap(),
        };
        let name = socket.socket_name().to_os_string();
        let handle = event_loop.handle();
        handle
            .insert_source(socket, |stream, _, state| {
                if let Err(e) = state
                    .display_handle
                    .insert_client(stream, Arc::new(ClientState::default()))
                {
                    tracing::warn!("client: {e}");
                }
            })
            .expect("wayland socket source");
        handle
            .insert_source(Generic::new(display, Interest::READ, Mode::Level), |_, display, state| {
                // Safety: the display is never dropped while the loop runs
                unsafe { display.get_mut().dispatch_clients(state).unwrap() };
                Ok(PostAction::Continue)
            })
            .unwrap();
        name
    }

    /// The output's area left after the layer surfaces' exclusive zones (the panel's strip)
    pub fn work_area(&self) -> Rectangle<i32, Logical> {
        let Some(output) = self.output.as_ref() else {
            return Rectangle::default();
        };
        let geo = self.space.output_geometry(output).unwrap_or_default();
        let zone = layer_map_for_output(output).non_exclusive_zone();
        Rectangle::new(geo.loc + zone.loc, zone.size)
    }

    /// The whole output, under the layer surfaces too
    pub fn output_area(&self) -> Rectangle<i32, Logical> {
        self.output.as_ref().and_then(|o| self.space.output_geometry(o)).unwrap_or_default()
    }

    /// Edge to edge: a window whose minimum size is the whole output gets the whole output (our
    /// apps under titan-comp: their wallpaper runs on behind the status bar's pills, their content
    /// starts below it); any other window gets the work area
    pub fn edge_to_edge(&self, w: &Window) -> bool {
        let out = self.output_area();
        w.toplevel().is_some_and(|t| {
            with_states(t.wl_surface(), |st| {
                let min = st.cached_state.get::<SurfaceCachedState>().current().min_size;
                min.h >= out.size.h && out.size.h > 0
            })
        })
    }

    /// The area a window is given: the output (edge to edge, or in full screen), or the work area
    pub fn window_area(&self, w: &Window) -> Rectangle<i32, Logical> {
        if self.edge_to_edge(w) || self.is_fullscreen(w) || self.is_world(w) { self.output_area() } else { self.work_area() }
    }

    /// Phone policy: every window fills its area (edge_to_edge), the newest on top and focused;
    /// a host's page (page.rs) where its host says, just above it, off the screen when hidden
    pub fn place_windows(&mut self) {
        self.fullscreen_prune();
        let windows: Vec<Window> = self.space.elements().cloned().collect();
        let top = windows.iter().rev().find(|w| !self.is_page(w)).cloned();
        let order = self.stack_pages(windows);
        let out = self.output_area();
        for (w, page) in &order {
            let Some(toplevel) = w.toplevel() else { continue };
            let (loc, size) = match page {
                Some((r, true)) => (r.loc, r.size),
                Some((r, false)) => (Point::from((out.loc.x + 2 * out.size.w, r.loc.y)), r.size),
                None => {
                    let work = self.window_area(w);
                    (work.loc, work.size)
                }
            };
            let active = match page {
                Some(_) => self.host_of(w).is_some() && self.host_of(w) == top,
                None => Some(w) == top.as_ref(),
            };
            // the top app slid up while the input method's bar would cover its text cursor
            let loc = if active && self.ime.pan > 0 { Point::from((loc.x, loc.y - self.ime.pan)) } else { loc };
            // the left edge's swipe (edge.rs): the app it slides, and one held off the side
            let slide = match (&self.edge.slid, &self.edge.closing) {
                (Some(s), _) if s == w => self.edge.slide,
                (_, Some((c, off))) if c == w => *off,
                _ => 0,
            };
            let loc = if slide != 0 { Point::from((loc.x + slide, loc.y)) } else { loc };
            // asked before the pending state's lock: the app_id is under the same lock
            let full = page.is_some() || self.is_fullscreen(w) || self.is_world(w);
            toplevel.with_pending_state(|s| {
                s.size = Some(size);
                s.bounds = Some(size);
                // a page: Chromium in kiosk mode asks for full screen, and draws no frame then;
                // an app in full screen (fullscreen.rs)
                if full {
                    s.states.unset(xdg_toplevel::State::Maximized);
                    s.states.set(xdg_toplevel::State::Fullscreen);
                } else {
                    s.states.unset(xdg_toplevel::State::Fullscreen);
                    s.states.set(xdg_toplevel::State::Maximized);
                }
                if active {
                    s.states.set(xdg_toplevel::State::Activated);
                } else {
                    s.states.unset(xdg_toplevel::State::Activated);
                }
            });
            if toplevel.is_initial_configure_sent() {
                toplevel.send_pending_configure();
            }
            self.space.map_element(w.clone(), loc, false);
        }
        self.fullscreen_tell();
        if let Some(top) = top {
            self.space.raise_element(&top, true);
            // its pages over it, still active
            for (w, page) in &order {
                if page.is_some() && self.host_of(w).as_ref() == Some(&top) {
                    self.space.raise_element(w, false);
                    if let Some(t) = w.toplevel() {
                        t.with_pending_state(|s| s.states.set(xdg_toplevel::State::Activated));
                    }
                }
            }
        }
    }

    /// Keyboard to the top layer surface that asks for it exclusively, else the top window
    pub fn refocus(&mut self) {
        let serial = SERIAL_COUNTER.next_serial();
        let mut target = None;
        if self.lock.holds_input() {
            // locked: the lock screen; falling away: nothing yet
            let target = self.lock.surface().map(|s| s.wl_surface().clone());
            let keyboard = self.seat.get_keyboard().unwrap();
            keyboard.set_focus(self, target, serial);
            return;
        }
        if let Some(output) = self.output.as_ref() {
            let map = layer_map_for_output(output);
            for layer in [WlrLayer::Overlay, WlrLayer::Top] {
                if let Some(l) = map.layers_on(layer).rev().find(|l| {
                    l.cached_state().keyboard_interactivity == KeyboardInteractivity::Exclusive
                }) {
                    target = Some(l.wl_surface().clone());
                    break;
                }
            }
        }
        if target.is_none() {
            // a world up: it has the keys (world.rs)
            target = self.world_focus();
        }
        if target.is_none() {
            // the top app window (one that has drawn: handlers.rs has_drawn), else the newest
            // (or its shown page: page.rs)
            let top = self.app_windows().last().or_else(|| self.space.elements().last()).cloned();
            target = top.and_then(|w| self.focus_surface(&w));
        }
        let keyboard = self.seat.get_keyboard().unwrap();
        if !keyboard.is_grabbed() {
            keyboard.set_focus(self, target, serial);
        }
    }

    /// The surface under a point: overlay and top layers, then windows, then bottom and background
    pub fn surface_under(&self, pos: Point<f64, Logical>) -> Option<(WlSurface, Point<f64, Logical>)> {
        if self.lock.holds_input() {
            // locked: only the lock screen (the whole output, at its origin)
            let s = self.lock.surface()?;
            let origin = self.output_area().loc.to_f64();
            return smithay::desktop::utils::under_from_surface_tree(s.wl_surface(), pos, origin.to_i32_round(), WindowSurfaceType::ALL)
                .map(|(s, p)| (s, p.to_f64()));
        }
        // Android up: all of it is Android's (its edges' gestures come first: input.rs)
        if let Some(under) = self.world_under(pos) {
            return Some(under);
        }
        let output = self.output.as_ref()?;
        let output_geo = self.space.output_geometry(output)?;
        let bar_hidden = self.bar_hidden(); // before the layer map's lock: it isn't reentrant
        let map = layer_map_for_output(output);
        let rel = pos - output_geo.loc.to_f64();
        let in_layer = |layer: WlrLayer| {
            map.layer_under(layer, rel).filter(|l| !(bar_hidden && l.namespace() == crate::fullscreen::BAR)).and_then(|l| {
                let loc = map.layer_geometry(l)?.loc;
                l.surface_under(rel - loc.to_f64(), WindowSurfaceType::ALL)
                    .map(|(s, p)| (s, (p + loc + output_geo.loc).to_f64()))
            })
        };
        in_layer(WlrLayer::Overlay)
            .or_else(|| in_layer(WlrLayer::Top))
            .or_else(|| {
                self.space.element_under(pos).and_then(|(w, loc)| {
                    w.surface_under(pos - loc.to_f64(), WindowSurfaceType::ALL)
                        .map(|(s, p)| (s, (p + loc).to_f64()))
                })
            })
            .or_else(|| in_layer(WlrLayer::Bottom))
            .or_else(|| in_layer(WlrLayer::Background))
    }
}

/// Per-client data
#[derive(Default)]
pub struct ClientState {
    pub compositor_state: CompositorClientState,
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}
