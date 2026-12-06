//! The protocol handlers: surfaces, xdg-shell, wlr-layer-shell, seat, data device, dmabuf.
use smithay::{
    backend::{
        allocator::dmabuf::Dmabuf,
        input::InputTime,
        renderer::{ImportDma, utils::on_commit_buffer_handler},
    },
    desktop::{
        LayerSurface, PopupKeyboardGrab, PopupKind, PopupPointerGrab, PopupUngrabStrategy, Window,
        WindowSurfaceType, find_popup_root_surface, get_popup_toplevel_coords, layer_map_for_output,
    },
    input::{
        Seat, SeatHandler, SeatState,
        dnd::{DnDGrab, DndGrabHandler, GrabType, Source},
        pointer::{CursorImageStatus, Focus},
    },
    output::Output,
    reexports::wayland_server::{
        Client, Resource,
        protocol::{wl_buffer, wl_output, wl_seat, wl_surface::WlSurface},
    },
    utils::{Rectangle, SERIAL_COUNTER, Serial},
    wayland::{
        buffer::BufferHandler,
        compositor::{
            BufferAssignment, CompositorClientState, CompositorHandler, CompositorState, SurfaceAttributes, add_blocker,
            add_pre_commit_hook, get_parent, is_sync_subsurface, with_states,
        },
        dmabuf::{DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier, get_dmabuf},
        output::OutputHandler,
        pointer_constraints::PointerConstraintsHandler,
        selection::{
            SelectionHandler,
            data_device::{DataDeviceHandler, DataDeviceState, WaylandDndGrabHandler, set_data_device_focus},
        },
        shell::{
            wlr_layer::{
                Layer, LayerSurface as WlrLayerSurface, LayerSurfaceData, WlrLayerShellHandler,
                WlrLayerShellState,
            },
            xdg::{PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState},
        },
        shm::{ShmHandler, ShmState},
    },
};

use crate::{Comp, state::ClientState};

/// marks a window that has drawn its first frame
struct FirstFrame;
/// marks a window whose first frame was announced to the shell (`mapped ID`)
struct Announced;

/// a window that has drawn: an app's. A toplevel that never draws isn't one: GStreamer's GL
/// context (the Camera's preview) opens an "OpenGL Renderer" toplevel on Wayland and never gives
/// it a buffer; counted, it was a bubble in the switcher, took the keyboard from the app, and kept
/// Home away when the apps had closed
pub fn has_drawn(w: &Window) -> bool {
    w.toplevel().is_some_and(|t| with_states(t.wl_surface(), |s| s.data_map.get::<FirstFrame>().is_some()))
}

impl Comp {
    /// Home was asked for (`home`, `no-windows`): a safety net. 0.7 s on, Home must be there with
    /// something drawn, or the screen stays black or on the app (seen on the phone, 2026-11-15):
    /// told `home-gone`, the shell makes Home's window again
    pub fn check_home_later(&mut self) {
        let away = self.home_away;
        let _ = self.handle.insert_source(
            smithay::reexports::calloop::timer::Timer::from_duration(std::time::Duration::from_millis(700)),
            move |_, _, state| {
                if state.home_away != away {
                    // an app was opened or raised meanwhile: Home went on purpose
                    return smithay::reexports::calloop::timer::TimeoutAction::Drop;
                }
                let home = state.output.as_ref().and_then(|o| smithay::desktop::layer_map_for_output(o).layers().find(|l| l.namespace() == "titan-home").cloned());
                let drawn = home.as_ref().is_some_and(|h| {
                    smithay::backend::renderer::utils::with_renderer_surface_state(h.wl_surface(), |s| s.buffer().is_some()).unwrap_or(false)
                });
                if !drawn && !state.lock.locked() && state.shell_connected() {
                    tracing::warn!("Home asked for but {}: telling the shell", if home.is_some() { "not drawn" } else { "not there" });
                    state.shell_event("home-gone");
                    state.request_redraw();
                }
                smithay::reexports::calloop::timer::TimeoutAction::Drop
            },
        );
    }

    /// the app windows (those that have drawn), bottom first
    pub fn app_windows(&self) -> impl DoubleEndedIterator<Item = &Window> {
        self.space.elements().filter(|w| has_drawn(w) && !self.is_page(w) && !self.is_world(w))
    }
}

// ---- surfaces ----

impl CompositorHandler for Comp {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client.get_data::<ClientState>().unwrap().compositor_state
    }

    /// A client's GPU buffer is used only once its drawing is done: each commit that attaches a
    /// dmabuf waits (a blocker) until the buffer's fence signals that the client's GPU work on it
    /// has finished. Without it the frame was read while GTK 4.18's renderer was still drawing it
    /// on the Mali (Debian 13, Mesa 25): the top bar showed empty rectangles where it had just
    /// changed, vanished whole while an app landed on Home, and Home's page turns showed only at
    /// the next frame something else asked for (2026-11-28). Smithay's own compositor (anvil)
    /// does the same.
    fn new_surface(&mut self, surface: &WlSurface) {
        add_pre_commit_hook::<Self, _>(surface, |state, _dh, surface| {
            let dmabuf = with_states(surface, |s| {
                s.cached_state.get::<SurfaceAttributes>().pending().buffer.as_ref().and_then(|a| match a {
                    BufferAssignment::NewBuffer(buffer) => get_dmabuf(buffer).cloned().ok(),
                    _ => None,
                })
            });
            let Some(dmabuf) = dmabuf else { return };
            // Err: it's ready already, nothing to wait for
            let Ok((blocker, source)) = dmabuf.generate_blocker(smithay::reexports::calloop::Interest::READ) else { return };
            let Some(client) = surface.client() else { return };
            let added = state.handle.insert_source(source, move |_, _, state| {
                let dh = state.display_handle.clone();
                state.client_compositor_state(&client).blocker_cleared(state, &dh);
                Ok(())
            });
            if added.is_ok() {
                add_blocker(surface, blocker);
            }
        });
    }

    fn commit(&mut self, surface: &WlSurface) {
        self.stats.commits += 1;
        self.commit_count += 1;
        on_commit_buffer_handler::<Self>(surface);
        if std::env::var_os("TITAN_COMP_TRACE_BUFFERS").is_some() {
            trace_buffer(surface);
        }
        // on the display, frames are drawn when something changed (drm.rs)
        crate::drm::schedule(self);

        if !is_sync_subsurface(surface) {
            let mut root = surface.clone();
            while let Some(parent) = get_parent(&root) {
                root = parent;
            }
            self.world_commit(&root);
            if let Some(window) = self.window_for(&root) {
                window.on_commit();
                // its minimum size can change after the first configure (GTK sends it then):
                // if that moves it to or from edge to edge, place it again
                if &root == surface
                    && !self.is_page(&window)
                    && window.toplevel().is_some_and(|t| t.is_initial_configure_sent())
                    && self.space.element_location(&window) != Some(self.window_area(&window).loc)
                {
                    self.place_windows();
                }
            }
        }

        // a toplevel's first configure: its area (by now its minimum size is known), maximized
        if let Some(window) = self.window_for(surface)
            && let Some(toplevel) = window.toplevel()
            && !toplevel.is_initial_configure_sent()
        {
            self.place_windows();
            toplevel.send_configure();
        }

        // a new app window's first frame: Home steps aside now, not at its first configure
        // (then it had nothing to show yet, and the app behind it showed through)
        if let Some(window) = self.window_for(surface)
            && window.toplevel().is_some_and(|t| t.is_initial_configure_sent())
            && smithay::backend::renderer::utils::with_renderer_surface_state(surface, |s| s.buffer().is_some()).unwrap_or(false)
            && with_states(surface, |s| s.data_map.insert_if_missing(|| FirstFrame))
            && self.is_page(&window)
        {
            // a host's page (page.rs): no app of its own; it has the keyboard if shown on top
            self.place_windows();
            self.refocus();
        } else if let Some(window) = self.window_for(surface)
            && window.toplevel().is_some_and(|t| t.is_initial_configure_sent())
            && smithay::backend::renderer::utils::with_renderer_surface_state(surface, |s| s.buffer().is_some()).unwrap_or(false)
            && with_states(surface, |s| s.data_map.get::<FirstFrame>().is_some() && s.data_map.get::<Announced>().is_none())
            && with_states(surface, |s| s.data_map.insert_if_missing(|| Announced))
        {
            let id = crate::shell_ipc::app_id(&window);
            tracing::info!("window {id:?} drawn");
            // the newest app on top: a touch on the app under it while it was still starting
            // (mapped, nothing drawn: the touch went through to that app) raised that one over
            // it, and it came up hidden (the Web app opened from a link in Mail, 2026-11-28)
            self.space.raise_element(&window, true);
            self.place_windows();
            self.home_away = self.home_away.wrapping_add(1);
            self.shell_event(&format!("mapped {id}"));
            // it's an app now (drawn): whether the user may put it in full screen
            self.fullscreen_tell();
            // its names, for when it closes (its client may be gone by then: close.rs)
            let names = crate::shell_ipc::client_args(&window, &self.display_handle);
            with_states(surface, |s| s.data_map.insert_if_missing(|| crate::close::AppNames(names)));
            // it counts as an app window now: the keyboard is its, unless a drawn one is above
            self.refocus();
            // the app opening from Home: it grows out of its tile now (launch.rs). The next new
            // window is taken as the one launched: a tile's command is often a wrapper whose app
            // has another name (titan-chromium runs chromium)
            if self.launch_id().is_some() {
                self.launch_window(&window, true);
            }
        }

        // popups: placed on the screen before their first configure (by then a layer
        // surface's popup knows its parent)
        self.popups.commit(surface);
        if let Some(PopupKind::Xdg(xdg)) = self.popups.find_popup(surface)
            && !xdg.is_initial_configure_sent()
        {
            self.unconstrain_popup(&xdg);
            let _ = xdg.send_configure();
        }

        // layer surfaces: arrange, first configure, and the windows follow the work area
        if let Some(output) = self.output.clone() {
            let is_layer = layer_map_for_output(&output)
                .layer_for_surface(surface, WindowSurfaceType::TOPLEVEL)
                .is_some();
            if is_layer {
                let sent = with_states(surface, |states| {
                    states
                        .data_map
                        .get::<LayerSurfaceData>()
                        .map(|d| d.lock().unwrap().initial_configure_sent)
                        .unwrap_or(true)
                });
                let ns = layer_map_for_output(&output)
                    .layer_for_surface(surface, WindowSurfaceType::TOPLEVEL)
                    .map(|l| l.namespace().to_string());
                if let Some(ns) = ns {
                    if ns == "titan-home" {
                        self.home_commits += 1;
                    }
                    self.lock_layer_commit(&ns);
                }
                let mut map = layer_map_for_output(&output);
                map.arrange();
                if !sent && let Some(l) = map.layer_for_surface(surface, WindowSurfaceType::TOPLEVEL) {
                    l.layer_surface().send_configure();
                }
                drop(map);
                self.place_windows();
                self.refocus();
                if self.is_ime_bar(surface) {
                    self.ime_update_pan();
                }
            }
        }
    }
}

/// TITAN_COMP_TRACE_BUFFERS: each commit's buffer (protocol id) and, for a linear dmabuf, a hash
/// of its pixels read by the CPU (experiments: is a client's buffer stale, or our view of it?)
fn trace_buffer(surface: &WlSurface) {
    use smithay::backend::allocator::{Buffer, Modifier, dmabuf::DmabufMappingMode};
    let Some(buf) = smithay::backend::renderer::utils::with_renderer_surface_state(surface, |s| s.buffer().map(|b| (**b).clone())).flatten() else { return };
    let mut hash = String::from("-");
    if let Ok(d) = smithay::wayland::dmabuf::get_dmabuf(&buf)
        && d.format().modifier == Modifier::Linear
        && let Ok(m) = d.map_plane(0, DmabufMappingMode::READ)
    {
        let len = (d.strides().next().unwrap_or(0) as usize) * d.height() as usize;
        let px = unsafe { std::slice::from_raw_parts(m.ptr() as *const u8, len.min(m.length())) };
        let mut h: u64 = 0xcbf29ce484222325;
        for b in px.iter().step_by(61) {
            h = (h ^ *b as u64).wrapping_mul(0x100000001b3);
        }
        hash = format!("{h:016x}");
    }
    tracing::info!("commit {:?} buffer {} hash {hash}", surface.id().protocol_id(), buf.id().protocol_id());
}

impl BufferHandler for Comp {
    fn buffer_destroyed(&mut self, _buffer: &wl_buffer::WlBuffer) {}
}

impl ShmHandler for Comp {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}

impl DmabufHandler for Comp {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf_state.as_mut().unwrap().0
    }

    fn dmabuf_imported(&mut self, _global: &DmabufGlobal, dmabuf: Dmabuf, notifier: ImportNotifier) {
        use smithay::backend::allocator::Buffer;
        tracing::debug!("dmabuf {:?} {}x{} planes {}", dmabuf.format(), dmabuf.width(), dmabuf.height(), dmabuf.num_planes());
        let ok = self.backend.as_mut().is_some_and(|b| b.renderer().import_dmabuf(&dmabuf, None).is_ok());
        if ok {
            let _ = notifier.successful::<Comp>();
        } else {
            notifier.failed();
        }
    }
}

// ---- xdg-shell: windows fill the work area; popups stay on the screen ----

impl XdgShellHandler for Comp {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        let window = Window::new_wayland_window(surface);
        let work = self.work_area();
        self.space.map_element(window, work.loc, true);
        self.place_windows();
        self.refocus();
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        if let Some(window) = self.window_for(surface.wl_surface()) {
            // its last frame shrinks back onto Home (close.rs); a page goes with its host
            if !self.is_page(&window) && !self.is_world(&window) {
                self.close_window(&window);
            }
            self.space.unmap_elem(&window);
        }
        self.place_windows();
        self.refocus();
        // the last app closed (or popped in the switcher): always Home, the switcher gone
        if self.app_windows().next().is_none() {
            self.switcher_reset();
            self.shell_event("no-windows");
            self.request_redraw();
            self.check_home_later();
        }
    }

    fn new_popup(&mut self, surface: PopupSurface, _positioner: PositionerState) {
        self.unconstrain_popup(&surface);
        if let Err(e) = self.popups.track_popup(PopupKind::Xdg(surface)) {
            tracing::warn!("popup: {e}");
        }
    }

    fn reposition_request(&mut self, surface: PopupSurface, positioner: PositionerState, token: u32) {
        surface.with_pending_state(|state| {
            state.geometry = positioner.get_geometry();
            state.positioner = positioner;
        });
        self.unconstrain_popup(&surface);
        surface.send_repositioned(token);
    }

    fn move_request(&mut self, _surface: ToplevelSurface, _seat: wl_seat::WlSeat, _serial: Serial) {}

    // full screen as the app asks (fullscreen.rs); there is one output, so `output` doesn't matter
    fn fullscreen_request(
        &mut self,
        surface: ToplevelSurface,
        _output: Option<smithay::reexports::wayland_server::protocol::wl_output::WlOutput>,
    ) {
        if let Some(w) = self.window_for(surface.wl_surface()) {
            self.fullscreen_asked(&w, true);
        }
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        if let Some(w) = self.window_for(surface.wl_surface()) {
            self.fullscreen_asked(&w, false);
        }
    }

    fn grab(&mut self, surface: PopupSurface, seat: wl_seat::WlSeat, serial: Serial) {
        let seat: Seat<Comp> = Seat::from_resource(&seat).unwrap();
        let kind = PopupKind::Xdg(surface);
        let Ok(root) = find_popup_root_surface(&kind) else { return };
        // another surface's menu still holds the seat (on a phone nothing taps "outside" it
        // first): close it, or Smithay refuses this grab with a protocol error that ends the
        // client (seen: the panel's menu over an app's)
        self.end_popup_grab(Some(&root));
        let Ok(mut grab) = self.popups.grab_popup(root.clone(), kind, &seat, serial) else {
            return;
        };
        self.popup_grab = Some((root, grab.clone()));
        if let Some(keyboard) = seat.get_keyboard() {
            if keyboard.is_grabbed()
                && !(keyboard.has_grab(serial) || keyboard.has_grab(grab.previous_serial().unwrap_or(serial)))
            {
                grab.ungrab(PopupUngrabStrategy::All);
                return;
            }
            keyboard.set_focus(self, grab.current_grab(), serial);
            keyboard.set_grab(self, PopupKeyboardGrab::new(&grab), serial);
        }
        if let Some(pointer) = seat.get_pointer() {
            if pointer.is_grabbed()
                && !(pointer.has_grab(serial)
                    || pointer.has_grab(grab.previous_serial().unwrap_or_else(|| grab.serial())))
            {
                grab.ungrab(PopupUngrabStrategy::All);
                return;
            }
            pointer.set_grab(self, PopupPointerGrab::new(&grab), serial, Focus::Keep);
        }
    }
}

impl Comp {
    /// End the popup grab (its whole chain gets popup_done) unless it belongs to `keep`;
    /// whether one was ended
    pub fn end_popup_grab(&mut self, keep: Option<&WlSurface>) -> bool {
        let Some((root, mut grab)) = self.popup_grab.take() else { return false };
        if keep == Some(&root) {
            self.popup_grab = Some((root, grab));
            return false;
        }
        grab.ungrab(PopupUngrabStrategy::All);
        let keyboard = self.seat.get_keyboard();
        if let Some(k) = keyboard.as_ref().filter(|k| k.is_grabbed()) {
            k.unset_grab(self);
        }
        if let Some(p) = self.seat.get_pointer().filter(|p| p.is_grabbed()) {
            p.unset_grab(self, SERIAL_COUNTER.next_serial(), InputTime::now());
        }
        self.refocus();
        true
    }

    /// Whether a popup grab is still live (Smithay's own grabs end when the menus close)
    pub fn popup_grab_live(&mut self) -> bool {
        let live = self.popup_grab.is_some()
            && (self.seat.get_keyboard().is_some_and(|k| k.is_grabbed())
                || self.seat.get_pointer().is_some_and(|p| p.is_grabbed()));
        if !live {
            self.popup_grab = None;
        }
        live
    }

    /// Whether `surface` is one of the grabbed menus (or their root)
    pub fn in_popup_grab(&self, surface: &WlSurface) -> bool {
        let Some((root, _)) = self.popup_grab.as_ref() else { return false };
        surface == root
            || self
                .popups
                .find_popup(surface)
                .and_then(|p| find_popup_root_surface(&p).ok())
                .is_some_and(|r| &r == root)
    }

    pub fn window_for(&self, surface: &WlSurface) -> Option<Window> {
        self.space
            .elements()
            .find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == surface))
            .cloned()
    }

    /// Keep a popup inside the output: Smithay's positioner solver flips, slides and resizes it
    /// as the client allowed (Weston 10 did none of that, so apps avoided popovers)
    fn unconstrain_popup(&self, popup: &PopupSurface) {
        let Some(output) = self.output.as_ref() else { return };
        let Some(output_geo) = self.space.output_geometry(output) else { return };
        let Ok(root) = find_popup_root_surface(&PopupKind::Xdg(popup.clone())) else {
            return;
        };
        // the root's position on the output: a window's, or a layer surface's
        let root_loc = if let Some(w) = self.window_for(&root) {
            self.space.element_geometry(&w).map(|g| g.loc)
        } else {
            let map = layer_map_for_output(output);
            map.layer_for_surface(&root, WindowSurfaceType::TOPLEVEL)
                .and_then(|l| map.layer_geometry(l))
                .map(|g| g.loc + output_geo.loc)
        };
        let Some(root_loc) = root_loc else { return };
        let mut target: Rectangle<i32, _> = output_geo;
        target.loc -= get_popup_toplevel_coords(&PopupKind::Xdg(popup.clone()));
        target.loc -= root_loc;
        popup.with_pending_state(|state| {
            state.geometry = state.positioner.get_unconstrained_geometry(target);
        });
    }
}

// ---- wlr-layer-shell: the shell's surfaces (panel, home, lock) ----

impl WlrLayerShellHandler for Comp {
    fn shell_state(&mut self) -> &mut WlrLayerShellState {
        &mut self.layer_shell_state
    }

    fn new_layer_surface(
        &mut self,
        surface: WlrLayerSurface,
        wl_output: Option<wl_output::WlOutput>,
        layer: Layer,
        namespace: String,
    ) {
        let Some(output) = wl_output.as_ref().and_then(Output::from_resource).or(self.output.clone())
        else {
            return;
        };
        tracing::info!("layer surface {namespace:?}");
        let mut map = layer_map_for_output(&output);
        if let Err(e) = map.map_layer(&LayerSurface::new(surface, namespace)) {
            tracing::warn!("layer surface: {e}");
        }
        // Smithay (this revision) draws the top and overlay layers in the order they were
        // mapped, not by layer: a top surface mapped later (Home shown again) would cover the
        // overlay (the status bar). So the overlay surfaces are mapped again after it.
        if !matches!(layer, Layer::Overlay) {
            let overlay: Vec<LayerSurface> = map.layers_on(Layer::Overlay).cloned().collect();
            for l in overlay {
                map.unmap_layer(&l);
                if let Err(e) = map.map_layer(&l) {
                    tracing::warn!("layer surface {:?} again: {e}", l.namespace());
                }
            }
        }
    }

    fn layer_destroyed(&mut self, surface: WlrLayerSurface) {
        if let Some(output) = self.output.clone() {
            let mut map = layer_map_for_output(&output);
            let layer = map.layers().find(|l| l.layer_surface() == &surface).cloned();
            if let Some(layer) = layer {
                map.unmap_layer(&layer);
            }
        }
        self.place_windows();
        self.refocus();
    }
}

// ---- seat, data device, output ----

impl SeatHandler for Comp {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Comp> {
        &mut self.seat_state
    }

    fn cursor_image(&mut self, _seat: &Seat<Self>, _image: CursorImageStatus) {}

    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&WlSurface>) {
        let dh = &self.display_handle;
        let client = focused.and_then(|s| dh.get_client(s.id()).ok());
        set_data_device_focus(dh, seat, client);
    }
}

impl PointerConstraintsHandler for Comp {}

impl SelectionHandler for Comp {
    type SelectionUserData = ();
}

impl DataDeviceHandler for Comp {
    fn data_device_state(&mut self) -> &mut DataDeviceState {
        &mut self.data_device_state
    }
}

impl DndGrabHandler for Comp {}
impl WaylandDndGrabHandler for Comp {
    fn dnd_requested<S: Source>(
        &mut self,
        source: S,
        _icon: Option<WlSurface>,
        seat: Seat<Self>,
        serial: Serial,
        type_: GrabType,
    ) {
        match type_ {
            GrabType::Pointer => {
                let ptr = seat.get_pointer().unwrap();
                let Some(start) = ptr.grab_start_data() else {
                    source.cancel();
                    return;
                };
                let grab = DnDGrab::new_pointer(&self.display_handle, start, source, seat);
                ptr.set_grab(self, grab, serial, Focus::Keep);
            }
            // milestone 0: drag and drop by touch is not wired up
            GrabType::Touch => source.cancel(),
        }
    }
}

impl OutputHandler for Comp {}

smithay::delegate_dispatch2!(Comp);
