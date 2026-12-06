//! The input method, on a Wayland connection of its own (GTK has the other, for the bar):
//! zwp_input_method_v2 tells what the focused text field holds (the text around the cursor, what
//! it's for) and takes text into it. Also a popup surface that's never drawn: through it the
//! compositor learns where the text cursor is (titan-comp's ime.rs slides the app up so the
//! bar doesn't cover it).

use std::cell::RefCell;
use std::os::fd::{AsFd, AsRawFd};
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, WEnum,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_compositor::WlCompositor, wl_registry, wl_seat::WlSeat, wl_surface::WlSurface},
};
use wayland_protocols_misc::zwp_input_method_v2::client::{
    zwp_input_method_manager_v2::ZwpInputMethodManagerV2,
    zwp_input_method_v2::{self, ZwpInputMethodV2},
    zwp_input_popup_surface_v2::ZwpInputPopupSurfaceV2,
};

/// What the focused text field is, as of the last `done`
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Field {
    pub active: bool,
    pub text: String,
    /// the cursor, a byte offset into text
    pub cursor: usize,
    /// the content purpose (zwp_text_input_v3: 0 normal ... 8 password, 9 pin, 13 terminal)
    pub purpose: u32,
    /// the content hints (0x40 hidden text, 0x80 sensitive data)
    pub hint: u32,
}

#[derive(Default)]
pub struct State {
    pending: Field,
    pub field: Field,
    /// `done` events so far: the serial a commit carries
    serial: u32,
    pub changed: bool,
    /// another input method has the seat
    pub unavailable: bool,
}

pub struct Im {
    conn: Connection,
    queue: RefCell<EventQueue<State>>,
    pub state: RefCell<State>,
    im: ZwpInputMethodV2,
    _popup: ZwpInputPopupSurfaceV2,
    _surface: WlSurface,
}

impl Im {
    pub fn connect() -> Result<Im, String> {
        let conn = Connection::connect_to_env().map_err(|e| e.to_string())?;
        let (globals, queue) = registry_queue_init::<State>(&conn).map_err(|e| e.to_string())?;
        let qh = queue.handle();
        let seat: WlSeat = globals.bind(&qh, 1..=7, ()).map_err(|e| format!("wl_seat: {e}"))?;
        let compositor: WlCompositor = globals.bind(&qh, 1..=4, ()).map_err(|e| format!("wl_compositor: {e}"))?;
        let manager: ZwpInputMethodManagerV2 = globals.bind(&qh, 1..=1, ()).map_err(|e| format!("no input method in the compositor: {e}"))?;
        let im = manager.get_input_method(&seat, &qh, ());
        let surface = compositor.create_surface(&qh, ());
        let popup = im.get_input_popup_surface(&surface, &qh, ());
        conn.flush().map_err(|e| e.to_string())?;
        Ok(Im { conn, queue: RefCell::new(queue), state: RefCell::new(State::default()), im, _popup: popup, _surface: surface })
    }

    pub fn fd(&self) -> i32 {
        self.conn.as_fd().as_raw_fd()
    }

    /// Read and handle what has come; whether the field changed. Err: the compositor has gone.
    pub fn pump(&self) -> Result<bool, String> {
        let mut q = self.queue.borrow_mut();
        let mut st = self.state.borrow_mut();
        if let Some(guard) = self.conn.prepare_read() {
            match guard.read() {
                Ok(_) => {}
                Err(wayland_client::backend::WaylandError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(e.to_string()),
            }
        }
        q.dispatch_pending(&mut st).map_err(|e| e.to_string())?;
        let _ = self.conn.flush();
        Ok(std::mem::take(&mut st.changed))
    }

    /// Into the field: `delete` bytes before the cursor taken away, then `text` typed
    pub fn type_text(&self, delete: usize, text: &str) {
        let serial = self.state.borrow().serial;
        if delete > 0 {
            self.im.delete_surrounding_text(delete as u32, 0);
        }
        if !text.is_empty() {
            self.im.commit_string(text.to_string());
        }
        self.im.commit(serial);
        let _ = self.conn.flush();
    }
}

impl Dispatch<ZwpInputMethodV2, ()> for State {
    fn event(st: &mut Self, _: &ZwpInputMethodV2, event: zwp_input_method_v2::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        use zwp_input_method_v2::Event;
        match event {
            Event::Activate => {
                // a new field: its state starts afresh
                st.pending = Field { active: true, ..Default::default() };
            }
            Event::Deactivate => st.pending.active = false,
            Event::SurroundingText { text, cursor, .. } => {
                st.pending.cursor = (cursor as usize).min(text.len());
                st.pending.text = text;
            }
            Event::ContentType { hint, purpose } => {
                st.pending.hint = match hint {
                    WEnum::Value(h) => h.bits(),
                    WEnum::Unknown(v) => v,
                };
                st.pending.purpose = match purpose {
                    WEnum::Value(p) => p as u32,
                    WEnum::Unknown(v) => v,
                };
            }
            Event::Done => {
                st.serial = st.serial.wrapping_add(1);
                if st.field != st.pending {
                    st.field = st.pending.clone();
                    st.changed = true;
                }
            }
            Event::Unavailable => {
                st.unavailable = true;
                st.changed = true;
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}

macro_rules! ignore {
    ($($t:ty),*) => {$(
        impl Dispatch<$t, ()> for State {
            fn event(_: &mut Self, _: &$t, _: <$t as wayland_client::Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        }
    )*};
}
ignore!(WlSeat, WlCompositor, WlSurface, ZwpInputMethodManagerV2, ZwpInputPopupSurfaceV2);
