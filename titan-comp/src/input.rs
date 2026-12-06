//! Input: keyboard, pointer, touch (from the host compositor nested, from libinput on the display:
//! drm.rs). On the display there's no pointer to see: the touchscreen is the finger, and the
//! QWERTY touchpad is a pointing stick the compositor reads itself (pad.rs): libinput's motion,
//! scrolling and buttons from it are ignored.
use smithay::{
    backend::input::{
        AbsolutePositionEvent, Axis, AxisSource, ButtonState, Event, InputBackend, InputEvent, InputTime,
        KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent, TouchEvent,
    },
    input::{
        keyboard::FilterResult,
        pointer::{AxisFrame, ButtonEvent, MotionEvent},
        touch::{DownEvent, UpEvent},
    },
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Logical, Point, SERIAL_COUNTER, Serial},
};

use crate::{Comp, state::Backend};

impl Comp {
    pub fn process_input_event<I: InputBackend>(&mut self, event: InputEvent<I>) {
        // the switcher and the gesture draw what the finger does (display backend: drm.rs)
        // dark: touches and the pointer go nowhere (a phone in a pocket); keys pass (screen.rs)
        if self.screen.off && !matches!(event, InputEvent::Keyboard { .. }) {
            return;
        }
        crate::drm::schedule(self);
        self.input_seen();
        match event {
            InputEvent::Keyboard { event, .. } => {
                let serial = SERIAL_COUNTER.next_serial();
                let time = Event::time(&event);
                // titan-input's shortcuts (shortcuts.rs): their key never reaches the app
                let pressed = event.state() == smithay::backend::input::KeyState::Pressed;
                // a world's back and home (world.rs): held, Home; short, the world's own
                if !self.lock.holds_input() && self.world_key(event.key_code().raw().saturating_sub(8), pressed) {
                    return;
                }
                let swallow = self.shortcut_key(event.key_code().raw().saturating_sub(8), pressed);
                self.ime_key(event.key_code().raw().saturating_sub(8), pressed);
                if pressed {
                    self.pad_key(); // typing, not leaning on the touchpad
                }
                self.seat.get_keyboard().unwrap().input::<(), _>(
                    self,
                    event.key_code(),
                    event.state(),
                    serial,
                    time,
                    move |_, _, _| if swallow { FilterResult::Intercept(()) } else { FilterResult::Forward },
                );
            }
            InputEvent::PointerMotionAbsolute { event, .. } => {
                let Some(pos) = self.abs_position::<I, _>(&event) else { return };
                // over the switcher the pointer acts as a finger
                if self.switcher.visible() {
                    self.switcher_motion(None, pos, event.time());
                }
                let serial = SERIAL_COUNTER.next_serial();
                let pointer = self.seat.get_pointer().unwrap();
                let under = self.surface_under(pos);
                pointer.motion(self, under, &MotionEvent { location: pos, serial, time: event.time() });
                pointer.frame(self);
            }
            // the touchpad, read directly (pad.rs)
            InputEvent::PointerMotion { .. } => {}
            InputEvent::PointerButton { event, .. } => {
                // on the display the only pointer device is the touchpad, which scrolls
                if matches!(self.backend, Some(Backend::Drm(_))) {
                    return;
                }
                let pointer = self.seat.get_pointer().unwrap();
                if self.switcher.visible() {
                    let at = pointer.current_location();
                    if event.state() == ButtonState::Pressed {
                        self.switcher_down(None, at, event.time());
                    } else {
                        self.switcher_up(None, event.time());
                    }
                    return;
                }
                let serial = SERIAL_COUNTER.next_serial();
                if event.state() == ButtonState::Pressed && !pointer.is_grabbed() {
                    self.focus_at(pointer.current_location(), serial);
                }
                pointer.button(
                    self,
                    &ButtonEvent {
                        button: event.button_code(),
                        state: event.state(),
                        serial,
                        time: event.time(),
                    },
                );
                pointer.frame(self);
            }
            InputEvent::PointerAxis { event, .. } => {
                // on the display the only pointer device is the touchpad (pad.rs)
                if matches!(self.backend, Some(Backend::Drm(_))) {
                    return;
                }
                let source = event.source();
                let h = event
                    .amount(Axis::Horizontal)
                    .unwrap_or_else(|| event.amount_v120(Axis::Horizontal).unwrap_or(0.0) * 15.0 / 120.);
                let v = event
                    .amount(Axis::Vertical)
                    .unwrap_or_else(|| event.amount_v120(Axis::Vertical).unwrap_or(0.0) * 15.0 / 120.);
                let mut frame = AxisFrame::new(event.time()).source(source);
                if h != 0.0 {
                    frame = frame.value(Axis::Horizontal, h);
                    if let Some(d) = event.amount_v120(Axis::Horizontal) {
                        frame = frame.v120(Axis::Horizontal, d as i32);
                    }
                }
                if v != 0.0 {
                    frame = frame.value(Axis::Vertical, v);
                    if let Some(d) = event.amount_v120(Axis::Vertical) {
                        frame = frame.v120(Axis::Vertical, d as i32);
                    }
                }
                if source == AxisSource::Finger {
                    if event.amount(Axis::Horizontal) == Some(0.0) {
                        frame = frame.stop(Axis::Horizontal);
                    }
                    if event.amount(Axis::Vertical) == Some(0.0) {
                        frame = frame.stop(Axis::Vertical);
                    }
                }
                let pointer = self.seat.get_pointer().unwrap();
                pointer.axis(self, frame);
                pointer.frame(self);
            }
            InputEvent::TouchDown { event, .. } => {
                let Some(touch) = self.seat.get_touch() else { return };
                let Some(pos) = self.abs_position::<I, _>(&event) else { return };
                // a world's bottom edge: Home (world.rs)
                if !self.lock.holds_input() && self.world_down(event.slot(), pos, event.time()) {
                    return;
                }
                // the bottom edge's gesture, and the switcher while it's up
                if !self.lock.holds_input() && self.switcher_down(Some(event.slot()), pos, event.time()) {
                    return;
                }
                // the top edge over a full-screen app: the bar's peek (fullscreen.rs)
                if !self.lock.holds_input() && self.full_down(event.slot(), pos, event.time()) {
                    return;
                }
                // the left edge's swipe: closes an app without one of its own (edge.rs)
                if !self.lock.holds_input() && self.edge_down(event.slot(), pos, event.time()) {
                    return;
                }
                // an open menu: a tap outside it closes it, and does nothing else (as on a phone)
                if self.popup_grab_live() {
                    let inside = self.surface_under(pos).is_some_and(|(s, _)| self.in_popup_grab(&s));
                    if !inside && self.end_popup_grab(None) {
                        return;
                    }
                }
                let serial = SERIAL_COUNTER.next_serial();
                if !touch.is_grabbed() {
                    self.focus_at(pos, serial);
                }
                // where the touchpad scrolls next (pad.rs)
                self.pad.last_touch = Some(pos);
                let under = self.surface_under(pos);
                touch.down(self, under, &DownEvent { slot: event.slot(), location: pos, serial, time: event.time() });
                self.touch_sent = true;
                self.page_swipe(0, event.slot().into(), pos);
            }
            InputEvent::TouchMotion { event, .. } => {
                let Some(touch) = self.seat.get_touch() else { return };
                let Some(pos) = self.abs_position::<I, _>(&event) else { return };
                if !self.lock.holds_input() && self.world_motion(event.slot(), pos, event.time()) {
                    return;
                }
                if !self.lock.holds_input() && self.switcher_motion(Some(event.slot()), pos, event.time()) {
                    return;
                }
                if !self.lock.holds_input() && self.full_motion(event.slot(), pos, event.time()) {
                    return;
                }
                if !self.lock.holds_input() && self.edge_motion(event.slot(), pos, event.time()) {
                    return;
                }
                let under = self.surface_under(pos);
                touch.motion(
                    self,
                    under,
                    &smithay::input::touch::MotionEvent { slot: event.slot(), location: pos, time: event.time() },
                );
                self.touch_sent = true;
                self.page_swipe(1, event.slot().into(), pos);
            }
            InputEvent::TouchUp { event, .. } => {
                let Some(touch) = self.seat.get_touch() else { return };
                if !self.lock.holds_input() && self.world_up_touch(event.slot(), event.time()) {
                    return;
                }
                if !self.lock.holds_input() && self.switcher_up(Some(event.slot()), event.time()) {
                    return;
                }
                if !self.lock.holds_input() && self.full_up(event.slot(), event.time()) {
                    return;
                }
                if !self.lock.holds_input() && self.edge_up(event.slot(), event.time()) {
                    return;
                }
                let serial = SERIAL_COUNTER.next_serial();
                touch.up(self, &UpEvent { slot: event.slot(), serial, time: event.time() });
                self.touch_sent = true;
                self.page_swipe(2, event.slot().into(), Point::default());
            }
            InputEvent::TouchFrame { .. } => {
                // only after points the clients got (not the gesture's or the switcher's)
                if std::mem::take(&mut self.touch_sent)
                    && let Some(touch) = self.seat.get_touch()
                {
                    touch.frame(self);
                }
            }
            InputEvent::TouchCancel { .. } => {
                self.world_cancel();
                self.switcher_cancel();
                self.full_cancel();
                self.edge_cancel();
                if let Some(touch) = self.seat.get_touch() {
                    touch.cancel(self);
                }
                self.page_swipe(3, -1, Point::default());
            }
            _ => {}
        }
    }

    /// The touchpad's motion as a finger scroll over the top window (the pointer is moved to its
    /// middle, unseen), along the axis it moves most on; 120 ms without motion ends the scroll
    fn abs_position<I: InputBackend, E: AbsolutePositionEvent<I>>(&self, event: &E) -> Option<Point<f64, Logical>> {
        let output = self.output.as_ref()?;
        let geo = self.space.output_geometry(output)?;
        Some(event.position_transformed(geo.size) + geo.loc.to_f64())
    }

    /// A press on a window raises and focuses it (a host's page: the host raised, the page
    /// focused, page.rs). A press on a layer surface over the windows (the input method's bar,
    /// the status bar) leaves the keyboard where it is: tapping a word must not take the text
    /// field's focus away.
    fn focus_at(&mut self, pos: Point<f64, Logical>, serial: Serial) {
        let keyboard = self.seat.get_keyboard().unwrap();
        if keyboard.is_grabbed() {
            return;
        }
        if self.lock.holds_input() {
            self.refocus();
            return;
        }
        let Some((surface, _)) = self.surface_under(pos) else { return };
        let mut root = surface;
        while let Some(p) = smithay::wayland::compositor::get_parent(&root) {
            root = p;
        }
        let Some(window) = self.window_for(&root).or_else(|| {
            // a popup's: its window
            self.popups.find_popup(&root).and_then(|p| smithay::desktop::find_popup_root_surface(&p).ok()).and_then(|r| self.window_for(&r))
        }) else {
            return; // a layer surface
        };
        let window = if self.is_page(&window) { self.host_of(&window).unwrap_or(window) } else { window };
        self.space.raise_element(&window, true);
        self.place_windows();
        let surface: Option<WlSurface> = self.focus_surface(&window);
        keyboard.set_focus(self, surface, serial);
    }

    /// keys pressed in order and released in reverse (TITAN_COMP_SCRIPT `key=CODE[+CODE...]`,
    /// evdev codes), through the shortcuts as typed keys are
    pub fn script_key(&mut self, codes: &[u32]) {
        let keyboard = self.seat.get_keyboard().unwrap();
        let time = InputTime::now();
        let presses = codes.iter().map(|c| (*c, true)).chain(codes.iter().rev().map(|c| (*c, false)));
        for (code, down) in presses.collect::<Vec<_>>() {
            let st = if down { smithay::backend::input::KeyState::Pressed } else { smithay::backend::input::KeyState::Released };
            let swallow = self.shortcut_key(code, down);
            self.ime_key(code, down);
            let serial = SERIAL_COUNTER.next_serial();
            keyboard.input::<(), _>(self, smithay::input::keyboard::Keycode::new(code + 8), st, serial, time, move |_, _, _| {
                if swallow { FilterResult::Intercept(()) } else { FilterResult::Forward }
            });
        }
        self.input_seen();
    }

    /// one point of a scripted finger (`drag=`): 0 down, 1 motion, 2 up; straight to the
    /// clients as a touch is (not the gesture's or the switcher's)
    pub fn script_touch(&mut self, phase: u8, pos: Point<f64, Logical>) {
        let Some(touch) = self.seat.get_touch() else { return };
        let slot = smithay::backend::input::TouchSlot::from(Some(0u32));
        let time = InputTime::now();
        let serial = SERIAL_COUNTER.next_serial();
        // the bottom edge's gesture and the switcher first, as for a real finger
        let gesture = !self.lock.holds_input()
            && match phase {
                0 => self.world_down(slot, pos, time) || self.switcher_down(Some(slot), pos, time) || self.full_down(slot, pos, time),
                1 => self.world_motion(slot, pos, time) || self.switcher_motion(Some(slot), pos, time) || self.full_motion(slot, pos, time),
                _ => self.world_up_touch(slot, time) || self.switcher_up(Some(slot), time) || self.full_up(slot, time),
            };
        if gesture {
            crate::drm::schedule(self);
            return;
        }
        let under = self.surface_under(pos);
        match phase {
            0 => {
                self.focus_at(pos, serial);
                touch.down(self, under, &DownEvent { slot, location: pos, serial, time });
            }
            1 => touch.motion(self, under, &smithay::input::touch::MotionEvent { slot, location: pos, time }),
            _ => touch.up(self, &UpEvent { slot, serial, time }),
        }
        self.page_swipe(phase, slot.into(), pos);
        touch.frame(self);
        self.input_seen();
        crate::drm::schedule(self);
    }
}
