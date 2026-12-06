//! Pages: an app whose content is another client's window. The browser (titan-web, a titan-ui
//! app: the address pill, the buttons and the in-window pickers) shows Chromium's window as its
//! page: Chromium draws the web, titan-web everything around it. Chromium can't be embedded in a
//! GTK window, so the compositor puts the two together.
//!
//! On $XDG_RUNTIME_DIR/titan-comp-page.sock (TITAN_COMP_PAGE_SOCK overrides it) a host says, a
//! line at a time:
//!     page APP_ID X Y W H   windows with that app_id (Chromium's --class) are this host's page,
//!                           at (X, Y) in the host's window, W x H
//!     show 0|1              the page hidden (the host's own pickers show) or shown
//! The host is the window of the socket's peer process (SO_PEERCRED). Its page sits just above
//! it, moves with it, is drawn with it in the switcher's bubble and the open and close
//! animations, and isn't an app of its own: no bubble, no `mapped` to the shell, Home doesn't
//! come back when it closes. Shown, it has the keyboard while its host is the top app; hidden,
//! the host has. The connection closing ends it (the page is then an ordinary window).
//!
//! To the host, on the same connection: the back swipe over its shown page, a finger moving
//! right (the page's app can't see it whole: Chromium takes a sideways swipe for itself):
//!     swipe far    the finger has gone 40% of the page's width (and not far up or down)
//!     swipe near   back short of that, or the touch was cancelled
//!     swipe done   let go while far

use std::{
    cell::RefCell,
    io::Read,
    os::{fd::AsRawFd, unix::net::UnixListener},
};

use smithay::{
    backend::renderer::{
        element::{AsRenderElements, surface::WaylandSurfaceRenderElement},
        gles::GlesRenderer,
    },
    desktop::Window,
    reexports::{
        calloop::{Interest, LoopHandle, Mode, PostAction, generic::Generic},
        wayland_server::Resource,
    },
    utils::{Logical, Physical, Point, Rectangle, Scale},
};

use crate::Comp;

/// one host's page
pub struct Reg {
    id: u64,
    pid: i32,
    app_id: String,
    rect: Rectangle<i32, Logical>,
    shown: bool,
}

#[derive(Default)]
pub struct Pages {
    regs: Vec<Reg>,
    next: u64,
    /// each connection's end to write to, by its id
    writers: Vec<(u64, std::os::unix::net::UnixStream)>,
    /// a finger that landed on a shown page: (its slot, the host's id, where it landed, the
    /// page's place, far)
    swipe: Option<(i32, u64, Point<f64, Logical>, Rectangle<i32, Logical>, bool)>,
}

/// on a host window: its shown pages and where in it (for the snapshots: the switcher, launch
/// and close draw the host with them)
#[derive(Default)]
pub struct PagesOf(pub RefCell<Vec<(Window, Point<i32, Logical>)>>);

pub fn sock_path() -> String {
    std::env::var("TITAN_COMP_PAGE_SOCK").unwrap_or_else(|_| {
        format!("{}/titan-comp-page.sock", std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into()))
    })
}

fn peer_pid(fd: i32) -> i32 {
    let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let r = unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_PEERCRED, &mut cred as *mut _ as *mut libc::c_void, &mut len) };
    if r == 0 { cred.pid } else { -1 }
}

pub fn init(handle: &LoopHandle<'static, Comp>) {
    let path = sock_path();
    let _ = std::fs::remove_file(&path);
    let listener = match UnixListener::bind(&path) {
        Ok(l) => l,
        Err(e) => {
            tracing::warn!("page socket {path}: {e}");
            return;
        }
    };
    let _ = listener.set_nonblocking(true);
    tracing::info!("page socket {path}");
    let h = handle.clone();
    let _ = handle.insert_source(Generic::new(listener, Interest::READ, Mode::Level), move |_, l, state: &mut Comp| {
        while let Ok((stream, _)) = l.accept() {
            let _ = stream.set_nonblocking(true);
            let pid = peer_pid(stream.as_raw_fd());
            state.pages.next += 1;
            let id = state.pages.next;
            if let Ok(w) = stream.try_clone() {
                state.pages.writers.push((id, w));
            }
            let mut buf = Vec::new();
            let _ = h.insert_source(Generic::new(stream, Interest::READ, Mode::Level), move |_, s, state: &mut Comp| {
                let mut b = [0u8; 512];
                match unsafe { s.get_mut() }.read(&mut b) {
                    Ok(0) => {
                        state.page_gone(id);
                        return Ok(PostAction::Remove);
                    }
                    Ok(n) => buf.extend_from_slice(&b[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Ok(PostAction::Continue),
                    Err(_) => {
                        state.page_gone(id);
                        return Ok(PostAction::Remove);
                    }
                }
                while let Some(i) = buf.iter().position(|c| *c == b'\n') {
                    let line: Vec<u8> = buf.drain(..=i).collect();
                    state.page_command(id, pid, String::from_utf8_lossy(&line).trim());
                }
                Ok(PostAction::Continue)
            });
        }
        Ok(PostAction::Continue)
    });
}

/// the render elements of a host's shown pages, at `loc` (the host's own elements' origin),
/// front first: drawn over the host's
pub fn page_elements(
    renderer: &mut GlesRenderer,
    host: &Window,
    loc: Point<i32, Physical>,
    scale: Scale<f64>,
) -> Vec<WaylandSurfaceRenderElement<GlesRenderer>> {
    let Some(pages) = host.user_data().get::<PagesOf>() else { return Vec::new() };
    let mut out = Vec::new();
    for (page, at) in pages.0.borrow().iter().rev() {
        let geo = page.geometry();
        let p = loc + (*at - geo.loc).to_physical_precise_round(scale);
        out.extend(AsRenderElements::<GlesRenderer>::render_elements::<WaylandSurfaceRenderElement<GlesRenderer>>(page, renderer, p, scale, 1.0));
    }
    out
}

impl Comp {
    fn page_command(&mut self, id: u64, pid: i32, line: &str) {
        let w: Vec<&str> = line.split_whitespace().collect();
        match w.as_slice() {
            ["page", app_id, x, y, wd, ht] => {
                let n: Vec<i32> = [x, y, wd, ht].iter().filter_map(|v| v.parse().ok()).collect();
                if n.len() != 4 || n[2] <= 0 || n[3] <= 0 {
                    tracing::warn!("page: bad {line:?}");
                    return;
                }
                let rect = Rectangle::new((n[0], n[1]).into(), (n[2], n[3]).into());
                match self.pages.regs.iter_mut().find(|r| r.id == id) {
                    Some(r) => {
                        r.app_id = app_id.to_string();
                        r.rect = rect;
                    }
                    None => self.pages.regs.push(Reg { id, pid, app_id: app_id.to_string(), rect, shown: true }),
                }
                tracing::info!("page: {app_id} for pid {pid} at {rect:?}");
            }
            ["show", on] => {
                if let Some(r) = self.pages.regs.iter_mut().find(|r| r.id == id) {
                    r.shown = *on == "1";
                }
            }
            _ => {
                tracing::warn!("page: unknown {line:?}");
                return;
            }
        }
        self.place_windows();
        self.refocus();
        self.request_redraw();
    }

    fn page_gone(&mut self, id: u64) {
        self.pages.regs.retain(|r| r.id != id);
        self.pages.writers.retain(|(i, _)| *i != id);
        self.place_windows();
        self.refocus();
        self.request_redraw();
    }

    fn page_say(&mut self, id: u64, line: &str) {
        use std::io::Write;
        let msg = format!("{line}\n");
        self.pages.writers.retain_mut(|(i, w)| *i != id || w.write_all(msg.as_bytes()).is_ok());
    }

    /// A finger (`slot`) down (0), moving (1), up (2) or cancelled (3), watched for the back
    /// swipe over a shown page; the clients get it as before
    pub fn page_swipe(&mut self, phase: u8, slot: i32, pos: Point<f64, Logical>) {
        match phase {
            0 => {
                if let Some((_, id, _, _, far)) = self.pages.swipe.take() {
                    // a second finger: no swipe
                    if far {
                        self.page_say(id, "swipe near");
                    }
                    return;
                }
                let windows: Vec<Window> = self.space.elements().rev().cloned().collect();
                for w in windows {
                    let Some((rect, true)) = self.page_place(&w) else { continue };
                    if rect.to_f64().contains(pos)
                        && let Some(reg) = self.reg_of(&w)
                    {
                        self.pages.swipe = Some((slot, reg.id, pos, rect, false));
                        return;
                    }
                }
            }
            1 => {
                let Some((s, id, start, rect, far)) = self.pages.swipe else { return };
                if s != slot {
                    return;
                }
                let (dx, dy) = (pos.x - start.x, pos.y - start.y);
                if !far && dy.abs() > 60.0 && dy.abs() > dx.abs() {
                    self.pages.swipe = None; // a scroll
                    return;
                }
                let f = dx > rect.size.w as f64 * 0.4 && dy.abs() < rect.size.h as f64 * 0.3;
                if f != far {
                    self.pages.swipe = Some((s, id, start, rect, f));
                    self.page_say(id, if f { "swipe far" } else { "swipe near" });
                }
            }
            _ => {
                let Some((s, id, _, _, far)) = self.pages.swipe else { return };
                if phase == 2 && s != slot {
                    return;
                }
                self.pages.swipe = None;
                if far {
                    self.page_say(id, if phase == 2 { "swipe done" } else { "swipe near" });
                }
            }
        }
    }

    fn reg_of(&self, w: &Window) -> Option<&Reg> {
        if self.pages.regs.is_empty() {
            return None;
        }
        let app_id = crate::shell_ipc::app_id(w);
        if app_id.is_empty() {
            return None;
        }
        self.pages.regs.iter().find(|r| r.app_id == app_id)
    }

    /// whether a window is some host's page
    pub fn is_page(&self, w: &Window) -> bool {
        self.reg_of(w).is_some()
    }

    fn client_pid(&self, w: &Window) -> Option<i32> {
        let client = w.toplevel()?.wl_surface().client()?;
        client.get_credentials(&self.display_handle).ok().map(|c| c.pid)
    }

    /// a page's host: the newest window (not a page) of the process that registered it
    pub fn host_of(&self, page: &Window) -> Option<Window> {
        let reg = self.reg_of(page)?;
        self.space.elements().rev().find(|w| !self.is_page(w) && self.client_pid(w) == Some(reg.pid)).cloned()
    }

    /// a page's place on the output (its host's place plus where in it), and whether it shows
    pub fn page_place(&self, page: &Window) -> Option<(Rectangle<i32, Logical>, bool)> {
        let reg = self.reg_of(page)?;
        let host = self.host_of(page);
        let loc = host.as_ref().and_then(|h| self.space.element_location(h));
        match loc {
            Some(l) => Some((Rectangle::new(l + reg.rect.loc, reg.rect.size), reg.shown)),
            None => Some((reg.rect, false)),
        }
    }

    /// the surface that has the keyboard for an app window: its shown page, or itself
    pub fn focus_surface(&self, w: &Window) -> Option<smithay::reexports::wayland_server::protocol::wl_surface::WlSurface> {
        let page = self
            .space
            .elements()
            .rev()
            .find(|p| self.page_place(p).is_some_and(|(_, shown)| shown) && self.host_of(p).as_ref() == Some(w));
        page.or(Some(w)).and_then(|w| w.toplevel().map(|t| t.wl_surface().clone()))
    }

    /// The windows in stacking order with each host's pages right above it, the pages'
    /// geometry and shown state, and each host's PagesOf filled
    pub fn stack_pages(&self, windows: Vec<Window>) -> Vec<(Window, Option<(Rectangle<i32, Logical>, bool)>)> {
        let (pages, apps): (Vec<Window>, Vec<Window>) = windows.into_iter().partition(|w| self.is_page(w));
        let mut out = Vec::new();
        let mut placed = vec![false; pages.len()];
        for a in apps {
            let mut shown_pages = Vec::new();
            let mut mine = Vec::new();
            for (i, p) in pages.iter().enumerate() {
                if !placed[i] && self.host_of(p).as_ref() == Some(&a) {
                    placed[i] = true;
                    let place = self.page_place(p);
                    if let Some((r, true)) = place {
                        let at = r.loc - self.space.element_location(&a).unwrap_or_default();
                        shown_pages.push((p.clone(), at));
                    }
                    mine.push((p.clone(), place));
                }
            }
            a.user_data().insert_if_missing(PagesOf::default);
            if let Some(po) = a.user_data().get::<PagesOf>() {
                *po.0.borrow_mut() = shown_pages;
            }
            out.push((a, None));
            out.extend(mine);
        }
        // a page whose host isn't there (yet): kept, hidden
        for (i, p) in pages.into_iter().enumerate() {
            if !placed[i] {
                let place = self.page_place(&p).map(|(r, _)| (r, false));
                out.push((p, place));
            }
        }
        out
    }
}
