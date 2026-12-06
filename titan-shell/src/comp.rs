//! The link to titan-comp (its shell_ipc.rs: text lines on $XDG_RUNTIME_DIR/titan-comp.sock,
//! TITAN_COMP_SHELL_SOCK overrides): the shell asks it to bring an app forward (`activate ID`,
//! answered `activated ID 0|1`); it tells the shell `home` (a quick swipe up), `no-windows` (the
//! last app closed), `mapped ID` (a new app window), and `closing N NAME...` (an app's window
//! going: answered `dock N X Y W H` with its tile's place, or `dock N none`) then `docked N 0|1`. Connected again every 2 s while it's
//! not (no titan-comp: Weston, or titan-comp not started yet); without it the shell still works,
//! starting apps itself.

use gtk::glib;
use std::{
    cell::RefCell,
    io::{Read, Write},
    os::{fd::AsRawFd, unix::net::UnixStream},
    rc::Rc,
    time::Duration,
};

/// the top app's full screen as titan-comp last said it (`fullscreen 0|1|none`): FULL_NONE when
/// the top app isn't one for full screen, or before titan-comp has said (none, or not connected
/// yet); read by quick settings off the main thread
pub static FULLSCREEN: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(FULL_NONE);
pub const FULL_NONE: u8 = 2;

thread_local! {
    /// the shell's link (Home makes it): for the parts that only send
    static LINK: RefCell<std::rc::Weak<Link>> = const { RefCell::new(std::rc::Weak::new()) };
}

/// remember the shell's link (Home's), for send()
pub fn set_link(l: &Rc<Link>) {
    LINK.with(|w| *w.borrow_mut() = Rc::downgrade(l));
}

/// a line to titan-comp over the shell's link; false without one
pub fn send(line: &str) -> bool {
    LINK.with(|w| w.borrow().upgrade().is_some_and(|l| l.send(line)))
}

/// `fullscreen 0|1` from titan-comp (every part's events go through Home's link)
pub fn note_event(line: &str) {
    if let Some(v) = line.strip_prefix("fullscreen ") {
        let v = match v.trim() {
            "1" => 1,
            "0" => 0,
            _ => FULL_NONE, // the top app isn't one for full screen
        };
        FULLSCREEN.store(v, std::sync::atomic::Ordering::Relaxed);
    }
}

pub fn sock_path() -> String {
    std::env::var("TITAN_COMP_SHELL_SOCK").unwrap_or_else(|_| {
        format!("{}/titan-comp.sock", std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into()))
    })
}

pub struct Link {
    stream: RefCell<Option<UnixStream>>,
    buf: RefCell<Vec<u8>>,
    on_event: Box<dyn Fn(&str)>,
}

impl Link {
    pub fn new(on_event: impl Fn(&str) + 'static) -> Rc<Link> {
        let link = Rc::new(Link { stream: RefCell::new(None), buf: RefCell::new(Vec::new()), on_event: Box::new(on_event) });
        link.connect();
        let me = Rc::downgrade(&link);
        glib::timeout_add_local(Duration::from_secs(2), move || {
            let Some(l) = me.upgrade() else { return glib::ControlFlow::Break };
            if l.stream.borrow().is_none() {
                l.connect();
            }
            glib::ControlFlow::Continue
        });
        link
    }

    fn connect(self: &Rc<Self>) {
        let Ok(s) = UnixStream::connect(sock_path()) else { return };
        // a new connection: unknown until titan-comp tells the state
        FULLSCREEN.store(FULL_NONE, std::sync::atomic::Ordering::Relaxed);
        let _ = s.set_nonblocking(true);
        let fd = s.as_raw_fd();
        self.stream.replace(Some(s));
        let me = Rc::downgrade(self);
        glib::source::unix_fd_add_local(fd, glib::IOCondition::IN | glib::IOCondition::HUP, move |_, _| {
            let Some(l) = me.upgrade() else { return glib::ControlFlow::Break };
            if l.read() { glib::ControlFlow::Continue } else { glib::ControlFlow::Break }
        });
    }

    /// the lines waiting; false when the compositor went away
    fn read(&self) -> bool {
        let mut b = [0u8; 1024];
        let got = self.stream.borrow_mut().as_mut().map(|s| s.read(&mut b));
        let n = match got {
            Some(Ok(0)) | None => {
                self.stream.replace(None);
                FULLSCREEN.store(FULL_NONE, std::sync::atomic::Ordering::Relaxed);
                return false;
            }
            Some(Ok(n)) => n,
            Some(Err(e)) if e.kind() == std::io::ErrorKind::WouldBlock => return true,
            Some(Err(_)) => {
                self.stream.replace(None);
                return false;
            }
        };
        self.buf.borrow_mut().extend_from_slice(&b[..n]);
        loop {
            let line = {
                let mut buf = self.buf.borrow_mut();
                let Some(i) = buf.iter().position(|c| *c == b'\n') else { break };
                let l: Vec<u8> = buf.drain(..=i).collect();
                String::from_utf8_lossy(&l).trim().to_string()
            };
            (self.on_event)(&line);
        }
        true
    }

    /// a line to the compositor; false when there's none to tell
    pub fn send(&self, line: &str) -> bool {
        let mut s = self.stream.borrow_mut();
        let ok = s.as_mut().is_some_and(|s| s.write_all(format!("{line}\n").as_bytes()).is_ok());
        if !ok {
            *s = None;
        }
        ok
    }
}
