//! gtk4-layer-shell (1.3, built for GTK 4.8): the calls titan-ime uses, bound by hand as
//! titan-shell does (the published Rust crates follow other gtk4-rs versions). A window made a
//! layer surface before it is realized is placed by the compositor's layer shell.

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
