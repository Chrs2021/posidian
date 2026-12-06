//! What the shell (titan-shell) and the compositor tell each other, Weston's shell protocol
//! versions 5 and 6 as text lines on a Unix socket: $XDG_RUNTIME_DIR/titan-comp.sock
//! (TITAN_COMP_SHELL_SOCK overrides it).
//!
//! From the shell:
//!     launch ID X Y W H   the app ID is being opened from Home, its tile hovering there
//!                         (launch.rs): its window grows out of it when it's there, then
//!                         `expanded ID` is sent
//!     dock N X Y W H      where closing app N's tile is (close.rs), off the screen when it's
//!                         on another page; `dock N none`: it has none
//!     activate ID         raise and focus the newest window of that app; answered
//!                         `activated ID 1`, or `activated ID 0` when none is open (the shell
//!                         then starts it). ID is the command's file name (titan-camera-gui):
//!                         it matches a window whose app_id is that, ignoring case, or whose
//!                         client's command line has an argument of that file name (our Python
//!                         apps' GTK ids are org.titanpocket.*).
//!     fullscreen toggle|on|off   the top app in full screen or out of it (fullscreen.rs; on
//!                         only for the apps where it makes sense)
//! To the shell:
//!     home                a quick swipe up from the bottom edge: Home comes in
//!     no-windows          the last app window closed (or popped): Home comes back, the
//!                         switcher closes
//!     home-gone           Home asked for (`home`, `no-windows`) but not there or not drawn
//!                         0.7 s on, no app opened or raised meanwhile: Home's window made
//!                         again
//!     mapped ID           a new app window's first frame (its app_id): Home steps aside
//!     expanded ID         the opened app has grown to its window: Home goes at once
//!     raised ID           a bubble in the switcher was picked and its app is growing back
//!                         (the switcher covers the screen): Home goes at once
//!     closing N NAME...   an app's window is closing (close.rs): where is its tile? NAMEs are
//!                         its app_id and its client's command line's file names
//!     docked N 0|1        closing app N has landed (1: in its tile, which shows again)
//!     pad-page next|prev  a sideways lean on the QWERTY touchpad while Home is up (pad.rs):
//!                         turn its page
//!     idle                no input for the idle time (lock.rs): the shell locks and asks for
//!                         the screen off
//!     fullscreen 1|0|none the top app is in full screen (the bar hidden), isn't, or can't be
//!                         put in it by the user (fullscreen.rs: not one where it makes sense)
//!     lock                (to a shell connecting) the session is locked and its lock screen's
//!                         client went away: lock again

use std::{
    io::{Read, Write},
    os::unix::net::UnixListener,
};

use smithay::{
    desktop::Window,
    reexports::{
        calloop::{Interest, LoopHandle, Mode, PostAction, generic::Generic},
        wayland_server::{DisplayHandle, Resource},
    },
    wayland::{compositor::with_states, shell::xdg::XdgToplevelSurfaceData},
};

use smithay::utils::Rectangle;

use crate::Comp;

pub fn sock_path() -> String {
    std::env::var("TITAN_COMP_SHELL_SOCK").unwrap_or_else(|_| {
        format!("{}/titan-comp.sock", std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into()))
    })
}

pub fn init(handle: &LoopHandle<'static, Comp>) {
    let path = sock_path();
    let _ = std::fs::remove_file(&path);
    let listener = match UnixListener::bind(&path) {
        Ok(l) => l,
        Err(e) => {
            tracing::warn!("shell socket {path}: {e}");
            return;
        }
    };
    let _ = listener.set_nonblocking(true);
    tracing::info!("shell socket {path}");
    let h = handle.clone();
    let _ = handle.insert_source(Generic::new(listener, Interest::READ, Mode::Level), move |_, l, state: &mut Comp| {
        while let Ok((stream, _)) = l.accept() {
            let _ = stream.set_nonblocking(true);
            let Ok(reader) = stream.try_clone() else { continue };
            let mut buf = Vec::new();
            let _ = h.insert_source(Generic::new(reader, Interest::READ, Mode::Level), move |_, s, state: &mut Comp| {
                let mut b = [0u8; 1024];
                match unsafe { s.get_mut() }.read(&mut b) {
                    Ok(0) => return Ok(PostAction::Remove),
                    Ok(n) => buf.extend_from_slice(&b[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Ok(PostAction::Continue),
                    Err(_) => return Ok(PostAction::Remove),
                }
                while let Some(i) = buf.iter().position(|c| *c == b'\n') {
                    let line: Vec<u8> = buf.drain(..=i).collect();
                    state.shell_command(String::from_utf8_lossy(&line).trim());
                }
                Ok(PostAction::Continue)
            });
            // locked with no lock screen (its shell went away): this shell is asked for one
            let mut stream = stream;
            if state.lock.orphaned() {
                let _ = stream.write_all(b"lock\n");
            }
            // kept to write events to; the reader above is its clone
            state.shell_clients.push(stream);
        }
        Ok(PostAction::Continue)
    });
}

/// the command lines' file names of a window's client
pub(crate) fn client_args(w: &Window, dh: &DisplayHandle) -> Vec<String> {
    let Some(t) = w.toplevel() else { return Vec::new() };
    let Some(client) = t.wl_surface().client() else { return Vec::new() };
    let Ok(creds) = client.get_credentials(dh) else { return Vec::new() };
    std::fs::read(format!("/proc/{}/cmdline", creds.pid))
        .map(|c| c.split(|b| *b == 0).filter(|a| !a.is_empty()).map(|a| String::from_utf8_lossy(a).rsplit('/').next().unwrap_or("").to_string()).collect())
        .unwrap_or_default()
}

/// whether a window is that app's: its app_id (ignoring case), or a file name on its client's
/// command line
pub fn window_is(w: &Window, id: &str, dh: &DisplayHandle) -> bool {
    app_id(w).eq_ignore_ascii_case(id) || client_args(w, dh).iter().any(|a| a == id)
}

pub fn app_id(w: &Window) -> String {
    w.toplevel()
        .and_then(|t| with_states(t.wl_surface(), |s| s.data_map.get::<XdgToplevelSurfaceData>().and_then(|d| d.lock().unwrap().app_id.clone())))
        .unwrap_or_default()
}

impl Comp {
    /// an event to every shell connected (false: none is)
    pub fn shell_event(&mut self, line: &str) -> bool {
        if line == "home" || line == "no-windows" {
            self.home_asked = Some(self.home_away);
        }
        // going Home with a world up: it fades out over Home (world.rs); not `no-windows`, which
        // an app quitting behind it sends
        if line == "home" {
            self.world_hide();
        }
        let msg = format!("{line}\n");
        self.shell_clients.retain_mut(|c| c.write_all(msg.as_bytes()).is_ok());
        !self.shell_clients.is_empty()
    }

    pub fn shell_connected(&self) -> bool {
        !self.shell_clients.is_empty()
    }

    pub(crate) fn shell_command(&mut self, line: &str) {
        if line.starts_with("launch ") || line.starts_with("activate ") {
            self.home_away = self.home_away.wrapping_add(1);
        }
        // `NAME show|stop|hide|immersive on|off` for a world (world.rs); a name or tile not known
        // yet reads the descriptors again, for a world installed since the start
        let first = line.split_whitespace().next().unwrap_or("");
        let world_like = matches!(line.split_whitespace().nth(1), Some("show" | "stop" | "hide" | "immersive"));
        if world_like && self.world_named(first).is_none() && self.world_tile(line).is_none() {
            self.worlds_rescan();
        }
        if let Some(k) = self.world_named(first)
            && let Some(rest) = line.strip_prefix(first).and_then(|r| r.strip_prefix(' '))
        {
            self.world_command(k, rest);
            return;
        }
        // a world's tile on Home: the world fades in rather than growing from the tile (world.rs)
        let mut tile = self.world_tile(line);
        if tile.is_none()
            && line.strip_prefix("launch ").or(line.strip_prefix("activate ")).is_some_and(|r| r.trim_start().starts_with("titan-"))
            && self.worlds_rescan()
        {
            tile = self.world_tile(line);
        }
        if let Some(k) = tile {
            self.world_show(k);
            return;
        }
        if let Some(rest) = line.strip_prefix("fullscreen") {
            self.fullscreen_command(rest);
            return;
        }
        if let Some(rest) = line.strip_prefix("dock ") {
            self.close_docked(rest);
            return;
        }
        if let Some(rest) = line.strip_prefix("launch ") {
            let w: Vec<&str> = rest.split_whitespace().collect();
            let n: Vec<f64> = w.iter().skip(1).filter_map(|v| v.parse().ok()).collect();
            // a sixth word: the tile's image for the flip (flip.rs)
            let icon = w.get(5).filter(|v| v.starts_with('/')).map(|v| v.to_string());
            if (w.len() == 5 || w.len() == 6) && n.len() == 4 {
                self.launch_asked(w[0], Rectangle::new((n[0], n[1]).into(), (n[2], n[3]).into()), icon);
            } else {
                tracing::warn!("shell: bad {line:?}");
            }
            return;
        }
        let Some(id) = line.strip_prefix("activate ") else {
            tracing::warn!("shell: unknown {line:?}");
            return;
        };
        let id = id.trim();
        let found = self
            .app_windows()
            .rev()
            .find(|w| window_is(w, id, &self.display_handle))
            .cloned();
        if let Some(w) = &found {
            let w2 = w.clone();
            self.launch_window(&w2, self.launch_id().is_some_and(|l| l == id));
            self.space.raise_element(w, true);
            self.place_windows();
            self.refocus();
            self.request_redraw();
        }
        tracing::info!("shell: activate {id}: {}", if found.is_some() { "raised" } else { "not open" });
        self.shell_event(&format!("activated {id} {}", found.is_some() as u8));
    }
}
