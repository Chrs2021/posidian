//! titan-comp: the Titan Pocket's Wayland compositor (private plan: private/compositor-plan.md).
//!
//! Milestone 0 runs nested: a window inside the running Weston (Smithay's winit backend, GLES on
//! Panfrost), so the daily desktop is never touched. Milestone 1 (`--drm`, or when there's no
//! WAYLAND_DISPLAY to nest in) drives the phone's display and input itself (drm.rs). It checks what the GTK 4 shell needs:
//! xdg-shell windows that fill the work area as the phone's apps do, wlr-layer-shell surfaces
//! (panel, home, lock) with their exclusive zones, xdg-popups kept on the screen, touch, and
//! linux-dmabuf so GTK renders with GL (the water shader). Each second it logs frames, render
//! time and client commits (TITAN_COMP_STATS=0 turns that off).
//!
//! The gesture: swipe up from the bottom edge and hold for the switcher, where every open app
//! is a water bubble (switcher.rs). TITAN_COMP_DEMO=switcher opens it 4 s after start.
//!
//!     titan-comp [--drm] [--shell COMMAND] [-c COMMAND]...   each COMMAND runs (sh -c) as a
//!                                    client of it; the shell's again whenever it exits
//!
//! Nested, run from the Weston session: XDG_RUNTIME_DIR=/run/user/0 WAYLAND_DISPLAY=wayland-1.
//! On the display, as root on a tty with Weston stopped (run-drm.sh).
#![allow(irrefutable_let_patterns)]

mod world;
mod blur;
mod bubble;
mod close;
mod drm;
mod edge;
mod flip;
mod fullscreen;
mod handlers;
mod ime;
mod input;
mod label;
mod launch;
mod lock;
mod pad;
mod page;
mod render;
mod screen;
mod sensors;
mod shell_ipc;
mod shortcuts;
mod splash;
mod state;
mod switcher;
mod winit;

use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use smithay::reexports::{
    calloop::{
        EventLoop,
        timer::{TimeoutAction, Timer},
    },
    wayland_server::Display,
};

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}
pub use state::Comp;

/// The shell (`--shell COMMAND`, sh -c): started now and again whenever it exits, as Weston kept
/// its shell client: 1 s after an exit, 10 s if it lasted under 5 s (a crash loop). It inherits
/// this compositor's environment, the login session's (XDG_*, DBUS_SESSION_BUS_ADDRESS) and
/// WAYLAND_DISPLAY, and passes it to the apps it starts. A shell that comes back while the session
/// is locked is told to lock again (lock.rs).
fn keep_shell(handle: &smithay::reexports::calloop::LoopHandle<'static, Comp>, cmd: String) {
    use std::time::Instant;
    let start = |cmd: &str| match std::process::Command::new("/bin/sh").arg("-c").arg(format!("exec env {cmd}")).spawn() {
        Ok(c) => Some((c, Instant::now())),
        Err(e) => {
            tracing::warn!("shell {cmd}: {e}");
            None
        }
    };
    let mut child = start(&cmd);
    let mut wait_until: Option<Instant> = None;
    let _ = handle.insert_source(Timer::from_duration(Duration::from_millis(500)), move |_, _, _| {
        if let Some((c, since)) = child.as_mut() {
            if let Ok(Some(status)) = c.try_wait() {
                let quick = since.elapsed() < Duration::from_secs(5);
                tracing::warn!("{cmd} exited ({status}); again in {} s", if quick { 10 } else { 1 });
                wait_until = Some(Instant::now() + Duration::from_secs(if quick { 10 } else { 1 }));
                child = None;
            }
        } else if wait_until.is_none_or(|t| Instant::now() >= t) {
            wait_until = None;
            child = start(&cmd);
        }
        TimeoutAction::ToDuration(Duration::from_millis(500))
    });
}

/// Run on the fastest cores (the A73s: cpu_capacity 1024 against the A53s' 604), as
/// titan_water4.use_big_cores does for the GTK apps; the clients started with -c inherit it.
/// Left to the scheduler, GTK's frame doesn't fit on a little core (30 fps instead of 58).
/// TITAN_COMP_CORES=all leaves it to the scheduler.
fn big_cores() {
    if std::env::var("TITAN_COMP_CORES").is_ok_and(|v| v == "all") {
        return;
    }
    let mut caps = Vec::new();
    for e in std::fs::read_dir("/sys/devices/system/cpu").into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let Some(n) = name.strip_prefix("cpu").and_then(|n| n.parse::<usize>().ok()) else { continue };
        if let Some(c) = std::fs::read_to_string(e.path().join("cpu_capacity")).ok().and_then(|c| c.trim().parse::<u32>().ok()) {
            caps.push((n, c));
        }
    }
    let Some(top) = caps.iter().map(|c| c.1).max() else { return };
    if caps.iter().all(|c| c.1 == top) {
        return;
    }
    unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        for (n, c) in &caps {
            if *c == top {
                libc::CPU_SET(*n, &mut set);
            }
        }
        if libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &set) == 0 {
            tracing::info!("on cores {:?}", caps.iter().filter(|c| c.1 == top).map(|c| c.0).collect::<Vec<_>>());
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    match tracing_subscriber::EnvFilter::try_from_default_env() {
        Ok(filter) => tracing_subscriber::fmt().with_env_filter(filter).init(),
        Err(_) => tracing_subscriber::fmt().with_env_filter("info").init(),
    }

    big_cores();
    // the apps it starts get no ambient capabilities: whatever gave titan-comp CAP_WAKE_ALARM,
    // WebKit's sandbox (bubblewrap, in Mail and the Web app) refuses to run with it
    unsafe {
        libc::prctl(libc::PR_CAP_AMBIENT, libc::PR_CAP_AMBIENT_CLEAR_ALL as libc::c_ulong, 0, 0, 0);
    }
    let mut event_loop: EventLoop<'static, Comp> = EventLoop::try_new()?;
    let display: Display<Comp> = Display::new()?;
    let mut state = Comp::new(&mut event_loop, display);

    // the phone's own display (--drm, or no compositor to nest in), else a window in one
    let drm = std::env::args().any(|a| a == "--drm") || std::env::var_os("WAYLAND_DISPLAY").is_none();
    if drm {
        drm::init_drm(&mut event_loop, &mut state)?;
    } else {
        winit::init_winit(&mut event_loop, &mut state)?;
    }
    render::install_scripts(&mut event_loop)?;
    shell_ipc::init(&event_loop.handle());
    page::init(&event_loop.handle());
    ime::init(&event_loop.handle());
    state.idle_init();
    state.screen_init();
    state.shortcuts_init();
    // the QWERTY touchpad as a pointing stick (pad.rs): on the display only
    if matches!(state.backend, Some(crate::state::Backend::Drm(_))) {
        state.pad_init();
    }
    // SIGTERM and SIGINT end the loop, so everything is dropped in order: the socket removed,
    // the tty restored (drm.rs)
    unsafe {
        libc::signal(libc::SIGTERM, on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t);
        libc::signal(libc::SIGINT, on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t);
    }
    event_loop.handle().insert_source(Timer::from_duration(Duration::from_millis(200)), |_, _, state| {
        if STOP.load(Ordering::SeqCst) {
            state.loop_signal.stop();
            return TimeoutAction::Drop;
        }
        TimeoutAction::ToDuration(Duration::from_millis(200))
    })?;

    // our clients connect to us, not to the host Weston; apps that can draw under the status
    // bar (titan_ui4) learn its height and ask for the whole screen (state.rs, place_windows)
    unsafe { std::env::set_var("WAYLAND_DISPLAY", &state.socket_name) };
    if std::env::var_os("TITAN_EDGE_TOP").is_none() {
        unsafe { std::env::set_var("TITAN_EDGE_TOP", "45") };
    }
    tracing::info!("listening on {:?}", state.socket_name);

    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        match (args[i].as_str(), args.get(i + 1)) {
            ("--drm", _) => i += 1,
            ("-c" | "--command", Some(cmd)) => {
                if let Err(e) = std::process::Command::new("/bin/sh").arg("-c").arg(cmd).spawn() {
                    tracing::warn!("{cmd}: {e}");
                }
                i += 2;
            }
            // the shell, and other clients kept running the same way (--keep: titan-ime)
            ("--shell" | "--keep", Some(cmd)) => {
                keep_shell(&event_loop.handle(), cmd.clone());
                i += 2;
            }
            _ => {
                eprintln!("usage: titan-comp [--drm] [--shell COMMAND] [--keep COMMAND]... [-c COMMAND]...");
                std::process::exit(2);
            }
        }
    }

    // replies go out after every pass of the loop, not only after a frame: the display backend
    // draws on demand, and a client's first roundtrips come before it has anything to show
    event_loop.run(None, &mut state, |state| {
        let _ = state.display_handle.flush_clients();
    })?;
    Ok(())
}
