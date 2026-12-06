//! titan-shell: the Titan Pocket's shell on titan-comp (private/compositor-plan.md, "The shell"):
//! the top bar, Home, the lock screen, the power menu and quick settings. Each is a layer-shell (or
//! session-lock) surface of the compositor, drawn with titan-ui's widgets, so the shell's water
//! is the apps' water. One process, so the theme, the indicators and the sensors are shared.
//!
//!     titan-shell [panel] [home] [lock] [power] [quick]...   the parts to run (default: all)
//!
//! Home shows at start (after the first-boot setup on a fresh phone: setup.rs); SIGUSR2 shows or hides it, SIGUSR1 rereads the config (the Display app
//! sends it when the wallpaper changes), as Weston's shell did; SIGHUP locks. Home also watches
//! the config file and picks up apps added to it or taken from it.

mod auth;
mod cairo_bin;
mod comp;
mod config;
mod draw;
mod drop;
mod flip;
mod glance;
mod gpu;
mod home;
mod layer;
mod lock;
mod media;
mod panel;
mod power;
mod quick;
mod setup;
mod sos;
mod status;
mod water;

use gtk::{glib, prelude::*};

fn main() -> glib::ExitCode {
    let parts: Vec<String> = std::env::args().skip(1).collect();
    let app = gtk::Application::builder()
        .application_id("org.titanpocket.Shell")
        .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.connect_activate(move |app| {
        if !layer::supported() {
            eprintln!("titan-shell: the compositor has no layer shell");
            app.quit();
            return;
        }
        let all = parts.is_empty();
        let want = |p: &str| all || parts.iter().any(|x| x == p);
        let home = want("home").then(|| {
            let h = home::home(app);
            // a fresh phone's first-boot setup comes before Home (setup.rs); Home once it ends
            if !setup::start(&h) {
                h.show();
            }
            let hh = h.clone();
            glib::unix_signal_add_local(libc::SIGUSR2, move || {
                hh.toggle();
                glib::ControlFlow::Continue
            });
            let hh = h.clone();
            glib::unix_signal_add_local(libc::SIGUSR1, move || {
                hh.reload();
                glib::ControlFlow::Continue
            });
            h
        });
        let lock = if want("lock") { lock::lock_screen(app) } else { None };
        // quick settings, from the top bar's right pill; none while locked
        let quick = want("quick").then(|| {
            let l = lock.clone();
            quick::quick_menu(app, move || l.as_ref().is_some_and(|l| l.is_active()))
        });
        if want("panel") {
            let q = quick.clone();
            panel::panel(app, move |at| {
                if let Some(q) = q.as_ref() {
                    q.toggle(at);
                }
            })
            .present();
        }
        if let Some(l) = lock.clone() {
            // SIGHUP locks now (tests; titan-powerkey uses the request file)
            let ll = l.clone();
            glib::unix_signal_add_local(libc::SIGHUP, move || {
                ll.lock(false);
                glib::ControlFlow::Continue
            });
            // unlocking onto Home: the lock screen's clock falls into Home's
            if let Some(h) = home.clone() {
                l.set_on_unlock(move |back, from, geom| h.unlock_transition(back, from, geom));
            }
        }
        // the power menu: over everything but the lock screen, gone when it locks
        if want("power") {
            let l = lock.clone();
            let pm = power::power_menu(app, move || l.as_ref().is_some_and(|l| l.is_active()));
            if let Some(l) = lock.as_ref() {
                let (p, q) = (pm.clone(), quick.clone());
                l.set_on_lock(move || {
                    p.close_now();
                    if let Some(q) = q.as_ref() {
                        q.close_now();
                    }
                });
            }
            std::mem::forget(pm);
        } else if let (Some(l), Some(q)) = (lock.as_ref(), quick.clone()) {
            l.set_on_lock(move || q.close_now());
        }
        std::mem::forget(quick);
        std::mem::forget(lock);
        std::mem::forget(home); // lives as long as the app
    });
    // windows of their own come and go; the shell stays
    let _hold = app.hold();
    app.run_with_args::<&str>(&[])
}
