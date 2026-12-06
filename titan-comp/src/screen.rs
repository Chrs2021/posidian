//! The screen's power, as titan-comp sees it, and idle inhibit.
//!
//! Screen off: titan-powerkey owns the screen's power (the backlight and the MT6370 boost) and
//! creates /run/titan/screen.off while the screen is dark (TITAN_COMP_SCREEN_FLAG names another
//! file). An inotify watch on its directory follows it. While it's there nothing is drawn and no
//! client gets a frame callback, so the apps stop drawing too (GTK, Chromium and the shell wait
//! for one); touches and the pointer are dropped (a phone in a pocket), the keys still pass (the
//! QWERTY is titan-powerkey's then), and the idle time doesn't count. When it goes, every client
//! is asked for a frame at once and the screen is drawn: titan-powerkey lights the backlight
//! after removing the flag, so new content is usually up first. The display itself goes off
//! too (drm.rs, display_off(): the CRTC disabled, DPMS off), so the panel and the display path
//! power down; the first frame after the flag goes turns it on again.
//!
//! Idle inhibit (zwp_idle_inhibit_manager_v1: Chromium playing video, mpv): while a surface with
//! an inhibitor is visible the idle time doesn't run (lock.rs), as under Weston. Visible: a
//! layer surface; a window no opaque window above covers and with Home not over it (a top-layer
//! surface the size of the output); locked, only the lock screen counts.

use std::{
    io::Read,
    os::fd::{FromRawFd, OwnedFd},
    path::{Path, PathBuf},
    time::Duration,
};

use smithay::{
    desktop::{WindowSurfaceType, layer_map_for_output},
    reexports::{
        calloop::{Interest, Mode, PostAction, generic::Generic},
        wayland_server::{Resource, protocol::wl_surface::WlSurface},
    },
    wayland::{
        compositor::get_parent,
        idle_inhibit::{IdleInhibitHandler, IdleInhibitManagerState},
        shell::wlr_layer::Layer,
    },
};

use crate::Comp;

pub struct Screen {
    pub inhibit_state: IdleInhibitManagerState,
    /// surfaces with an idle inhibitor
    inhibitors: Vec<WlSurface>,
    /// titan-powerkey's flag is there: the screen is dark
    pub off: bool,
    flag: PathBuf,
}

impl Screen {
    pub fn new(inhibit_state: IdleInhibitManagerState) -> Screen {
        let flag = PathBuf::from(std::env::var("TITAN_COMP_SCREEN_FLAG").unwrap_or_else(|_| "/run/titan/screen.off".into()));
        Screen { inhibit_state, inhibitors: Vec::new(), off: flag.exists(), flag }
    }
}

impl IdleInhibitHandler for Comp {
    fn inhibit(&mut self, surface: WlSurface) {
        tracing::info!("idle inhibited by a surface");
        self.screen.inhibitors.retain(|s| s.is_alive() && *s != surface);
        self.screen.inhibitors.push(surface);
    }

    fn uninhibit(&mut self, surface: WlSurface) {
        tracing::info!("idle inhibitor gone");
        self.screen.inhibitors.retain(|s| s.is_alive() && *s != surface);
    }
}

impl Comp {
    /// whether a live inhibitor's surface shows
    pub fn idle_inhibited(&mut self) -> bool {
        self.screen.inhibitors.retain(|s| s.is_alive());
        let list = self.screen.inhibitors.clone();
        list.iter().any(|s| self.surface_shows(s))
    }

    fn surface_shows(&self, s: &WlSurface) -> bool {
        let mut root = s.clone();
        while let Some(p) = get_parent(&root) {
            root = p;
        }
        if self.lock.holds_input() {
            return self.lock.surface().is_some_and(|l| *l.wl_surface() == root);
        }
        let Some(output) = self.output.as_ref() else { return false };
        let out = self.output_area();
        let (is_layer, home_over) = {
            let map = layer_map_for_output(output);
            let is_layer = map.layer_for_surface(&root, WindowSurfaceType::TOPLEVEL).is_some();
            let home_over = map
                .layers_on(Layer::Top)
                .any(|l| map.layer_geometry(l).is_some_and(|g| g.size == out.size));
            (is_layer, home_over)
        };
        if is_layer {
            return true;
        }
        let Some(w) = self.window_for(&root) else { return false };
        !home_over && !crate::render::hidden_windows(&self.space).contains(&w)
    }

    /// follow titan-powerkey's flag (main.rs)
    pub fn screen_init(&mut self) {
        let dir: PathBuf = self.screen.flag.parent().map(Path::to_path_buf).unwrap_or_else(|| "/run".into());
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if fd < 0 {
            tracing::warn!("inotify: {}", std::io::Error::last_os_error());
            return;
        }
        let c = std::ffi::CString::new(dir.as_os_str().as_encoded_bytes()).unwrap();
        let mask = libc::IN_CREATE | libc::IN_DELETE | libc::IN_MOVED_TO | libc::IN_MOVED_FROM;
        if unsafe { libc::inotify_add_watch(fd, c.as_ptr(), mask) } < 0 {
            tracing::warn!("inotify {}: {}", dir.display(), std::io::Error::last_os_error());
            unsafe { libc::close(fd) };
            return;
        }
        let file = std::fs::File::from(unsafe { OwnedFd::from_raw_fd(fd) });
        let _ = self.handle.insert_source(Generic::new(file, Interest::READ, Mode::Level), |_, f, state: &mut Comp| {
            let mut buf = [0u8; 4096];
            while matches!(unsafe { f.get_mut() }.read(&mut buf), Ok(n) if n > 0) {}
            state.screen_check();
            Ok(PostAction::Continue)
        });
        tracing::info!("screen {}", if self.screen.off { "off" } else { "on" });
    }

    fn screen_check(&mut self) {
        let off = self.screen.flag.exists();
        if off == self.screen.off {
            return;
        }
        self.screen.off = off;
        tracing::info!("screen {}", if off { "off: no frames" } else { "on" });
        if off {
            // a finger that was down stays down for no one
            if let Some(t) = self.seat.get_touch() {
                t.cancel(self);
            }
            self.switcher_cancel();
            crate::drm::display_off(self);
        } else {
            // the idle time starts now (the key that woke it was titan-powerkey's)
            self.input_seen();
            // everyone draws now; the frame follows
            crate::render::send_frames(self, Some(Duration::ZERO));
            self.request_redraw();
        }
    }
}
