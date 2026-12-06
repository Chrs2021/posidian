//! Starting an app (titan_ui4.run, single_instance; titan_water4.use_big_cores): one copy at a
//! time, its threads on the big cores, then its window.

use gtk::{gio, glib, prelude::*};
use std::os::fd::AsRawFd;

/// whether no other copy of the app runs: an exclusive lock on $XDG_RUNTIME_DIR/NAME.lock, held
/// (the file left open) for as long as this process lives
pub fn single_instance(name: &str) -> bool {
    let dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
    let Ok(f) = std::fs::File::create(std::path::Path::new(&dir).join(format!("{name}.lock"))) else { return true };
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return false;
    }
    std::mem::forget(f);
    true
}

/// This process on the fastest cores (the A73s: cpu_capacity 1024 against the A53s' 604). Left
/// to the scheduler, GTK's main thread stays on the little cores, where a slider dragging its
/// droplet thumb ran at 30 fps instead of 58. Every thread there is now is moved, and threads
/// made later (GTK's, Mesa's) inherit it. Whether it pinned.
pub fn use_big_cores() -> bool {
    let mut caps = Vec::new();
    let Ok(rd) = std::fs::read_dir("/sys/devices/system/cpu") else { return false };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let Some(n) = name.strip_prefix("cpu").and_then(|n| n.parse::<usize>().ok()) else { continue };
        if let Some(v) = std::fs::read_to_string(e.path().join("cpu_capacity")).ok().and_then(|s| s.trim().parse::<u32>().ok()) {
            caps.push((n, v));
        }
    }
    let Some(top) = caps.iter().map(|c| c.1).max() else { return false };
    let big: Vec<usize> = caps.iter().filter(|c| c.1 == top).map(|c| c.0).collect();
    if big.len() == caps.len() {
        return false; // all alike: nothing to choose
    }
    let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
    for c in &big {
        unsafe { libc::CPU_SET(*c, &mut set) };
    }
    let size = std::mem::size_of::<libc::cpu_set_t>();
    if unsafe { libc::sched_setaffinity(0, size, &set) } != 0 {
        return false;
    }
    if let Ok(rd) = std::fs::read_dir("/proc/self/task") {
        for t in rd.flatten() {
            if let Ok(tid) = t.file_name().to_string_lossy().parse::<libc::pid_t>() {
                unsafe { libc::sched_setaffinity(tid, size, &set) };
            }
        }
    }
    true
}

/// Run an app: build(app) makes its window, which is then shown. One at a time (lock: the lock
/// file's name; a second launch quits at once); GTK on the big cores (on the A53s GTK 4 renders
/// at 30 fps).
pub fn run<W: IsA<gtk::Window>, F: Fn(&gtk::Application) -> W + 'static>(app_id: &str, lock: Option<&str>, build: F) -> glib::ExitCode {
    if let Some(l) = lock
        && !single_instance(l)
    {
        return glib::ExitCode::SUCCESS;
    }
    use_big_cores();
    // the program's name (no arguments go to GTK, so it would have none): the window's
    // Wayland app_id when GTK has no better one, and what the compositor and Home match
    if let Some(name) = std::env::args().next().and_then(|a| a.rsplit('/').next().map(str::to_string)) {
        glib::set_prgname(Some(name.as_str()));
    }
    let app = gtk::Application::builder().application_id(app_id).flags(gio::ApplicationFlags::NON_UNIQUE).build();
    app.connect_activate(move |app| build(app).present());
    app.run_with_args::<&str>(&[])
}
