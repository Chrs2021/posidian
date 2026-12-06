//! Edge to edge under titan-comp, for the Rust GTK apps (what titan_ui4.EDGE_TOP does for the
//! Python ones; shared like theme.css: titan-dialer and titan-camera include this file).
//!
//! The compositor places windows; only the app can lay itself out. So the work is split: the
//! compositor exports the status bar's height (TITAN_EDGE_TOP) and gives the whole screen to any
//! window whose minimum size is the whole screen; the app asks for that (`window`), paints its
//! background as usual (now running on behind the bar's pills) and starts its content `top()`
//! px lower. Unset (Weston), nothing changes.

/// the status bar's height to keep the content below, or 0
pub fn top() -> i32 {
    std::env::var("TITAN_EDGE_TOP").ok().and_then(|v| v.parse().ok()).unwrap_or(0)
}

/// the room to keep at the top for the bar now: none in full screen (titan-comp hides the bar
/// then: the app asked, or the user's quick setting), else top()
#[allow(dead_code)]
pub fn inset<W: gtk::prelude::IsA<gtk::Window>>(w: &W) -> i32 {
    use gtk::prelude::GtkWindowExt;
    if w.is_fullscreen() { 0 } else { top() }
}

/// f(inset) now and whenever the window goes in or out of full screen
#[allow(dead_code)]
pub fn on_inset<W: gtk::prelude::IsA<gtk::Window>>(w: &W, f: impl Fn(i32) + 'static) {
    use gtk::prelude::GtkWindowExt;
    f(inset(w));
    w.connect_fullscreened_notify(move |w| f(inset(w)));
}

/// ask for the whole screen (the compositor's sign: the minimum size is the screen)
pub fn window(w: &gtk::ApplicationWindow) {
    use gtk::prelude::WidgetExt;
    if top() > 0 {
        w.set_size_request(720, 720);
    }
}
