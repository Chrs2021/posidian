//! The first-boot setup (titan-setup; private/titan-setup.md) before Home, on a fresh phone: no
//! setup marker and no titan-migrate marker. titan-setup makes the finer checks itself (state a
//! fresh phone wouldn't have) and leaves at once where it isn't wanted, writing the marker, so
//! this costs a process start only until the first session has run it.
//!
//! Home stays hidden while it runs and shows when it ends, whatever way (finished, skipped,
//! closed from the switcher, crashed). Exit 3 is another copy already running (the shell came
//! back while the setup was up): that copy's window is still there, and Home comes when the last
//! window goes (titan-comp's `no-windows`).

use gtk::glib;
use std::{path::Path, rc::Rc};

use crate::home::HomeWindow;

const SETUP: &str = "/usr/local/bin/titan-setup";
const DONE: &str = "/var/lib/titan-setup/done";
const MIGRATED: &str = "/var/lib/titan-migrated";
const ALREADY_RUNNING: i32 = 3;

/// whether the setup started (Home then shows when it ends)
pub fn start(home: &Rc<HomeWindow>) -> bool {
    use std::os::unix::process::CommandExt;
    if Path::new(DONE).exists() || Path::new(MIGRATED).exists() || !Path::new(SETUP).exists() {
        return false;
    }
    let mut c = std::process::Command::new(SETUP);
    c.arg("--first-boot").stdin(std::process::Stdio::null());
    unsafe {
        c.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let child = match c.spawn() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("titan-shell: {SETUP}: {e}");
            return false;
        }
    };
    eprintln!("titan-shell: first-boot setup started");
    let h = home.clone();
    glib::child_watch_add_local(glib::Pid(child.id() as i32), move |_, status| {
        // (a wait status: the exit code in the second byte, when it exited)
        let exited = status & 0x7f == 0;
        if exited && (status >> 8) & 0xff == ALREADY_RUNNING {
            return;
        }
        h.show();
    });
    // the watch reaps it
    std::mem::forget(child);
    true
}
