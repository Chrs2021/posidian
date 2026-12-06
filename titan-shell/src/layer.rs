//! gtk4-layer-shell (1.3, built for GTK 4.8): the calls the shell uses, bound by hand (the
//! published Rust crates follow other gtk4-rs versions). A window made a layer surface before it
//! is realized is placed by the compositor's layer shell instead of as an app window.

use gtk::{glib::translate::ToGlibPtr, prelude::*};

#[allow(dead_code)]
#[derive(Clone, Copy)]
#[repr(C)]
pub enum Layer {
    Background = 0,
    Bottom = 1,
    Top = 2,
    Overlay = 3,
}

#[allow(dead_code)]
#[derive(Clone, Copy)]
#[repr(C)]
pub enum Edge {
    Left = 0,
    Right = 1,
    Top = 2,
    Bottom = 3,
}

#[allow(dead_code)]
#[derive(Clone, Copy)]
#[repr(C)]
pub enum Keyboard {
    None = 0,
    Exclusive = 1,
    OnDemand = 2,
}

type Win = *mut gtk::ffi::GtkWindow;

unsafe extern "C" {
    fn gtk_layer_is_supported() -> glib_sys::gboolean;
    fn gtk_layer_init_for_window(w: Win);
    fn gtk_layer_set_layer(w: Win, layer: Layer);
    fn gtk_layer_set_namespace(w: Win, ns: *const libc::c_char);
    fn gtk_layer_set_anchor(w: Win, edge: Edge, anchor: glib_sys::gboolean);
    fn gtk_layer_set_exclusive_zone(w: Win, zone: libc::c_int);
    fn gtk_layer_set_keyboard_mode(w: Win, mode: Keyboard);
}

mod glib_sys {
    #[allow(non_camel_case_types)]
    pub type gboolean = libc::c_int;
}

fn ptr<W: IsA<gtk::Window>>(w: &W) -> Win {
    w.upcast_ref::<gtk::Window>().to_glib_none().0
}

/// whether the compositor has the layer shell (false under one without it)
pub fn supported() -> bool {
    unsafe { gtk_layer_is_supported() != 0 }
}

/// make the window a layer surface on that layer, named ns, anchored to those edges, keeping
/// zone px of them from windows (0: none), with that keyboard mode
pub fn init<W: IsA<gtk::Window>>(w: &W, layer: Layer, ns: &str, edges: &[Edge], zone: i32, keyboard: Keyboard) {
    let p = ptr(w);
    let ns = std::ffi::CString::new(ns).unwrap();
    unsafe {
        gtk_layer_init_for_window(p);
        gtk_layer_set_layer(p, layer);
        gtk_layer_set_namespace(p, ns.as_ptr());
        for e in edges {
            gtk_layer_set_anchor(p, *e, 1);
        }
        gtk_layer_set_exclusive_zone(p, zone);
        gtk_layer_set_keyboard_mode(p, keyboard);
    }
}

// ---- the session lock (ext-session-lock-v1, gtk4-layer-shell's GtkSessionLockInstance) ----

unsafe extern "C" {
    fn gtk_session_lock_is_supported() -> glib_sys::gboolean;
    fn gtk_session_lock_instance_new() -> *mut gtk::glib::gobject_ffi::GObject;
    fn gtk_session_lock_instance_lock(l: *mut gtk::glib::gobject_ffi::GObject) -> glib_sys::gboolean;
    fn gtk_session_lock_instance_unlock(l: *mut gtk::glib::gobject_ffi::GObject);
    fn gtk_session_lock_instance_assign_window_to_monitor(
        l: *mut gtk::glib::gobject_ffi::GObject,
        w: Win,
        m: *mut gtk::gdk::ffi::GdkMonitor,
    );
}

/// A session lock: lock(), then for each "monitor" signal (a GdkMonitor) a new unrealized window
/// given to assign(); "locked" once the compositor shows only those, "failed" if it won't,
/// "unlocked" after unlock() (the windows are destroyed by then)
pub struct SessionLock(pub gtk::glib::Object);

impl SessionLock {
    pub fn supported() -> bool {
        unsafe { gtk_session_lock_is_supported() != 0 }
    }

    pub fn new() -> SessionLock {
        unsafe { SessionLock(gtk::glib::translate::from_glib_full(gtk_session_lock_instance_new())) }
    }

    fn ptr(&self) -> *mut gtk::glib::gobject_ffi::GObject {
        self.0.as_ptr()
    }

    /// false on an immediate failure ("failed" is sent too)
    pub fn lock(&self) -> bool {
        unsafe { gtk_session_lock_instance_lock(self.ptr()) != 0 }
    }

    pub fn unlock(&self) {
        unsafe { gtk_session_lock_instance_unlock(self.ptr()) }
    }

    pub fn assign<W: IsA<gtk::Window>>(&self, w: &W, monitor: &gtk::gdk::Monitor) {
        unsafe { gtk_session_lock_instance_assign_window_to_monitor(self.ptr(), ptr(w), monitor.to_glib_none().0) }
    }
}
