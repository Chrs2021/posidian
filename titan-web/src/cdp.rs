//! The Chrome DevTools Protocol over a pipe. Chromium started with --remote-debugging-pipe reads
//! commands from its fd 3 and writes answers and events to its fd 4, each a JSON message ended by
//! a NUL. No port is opened: only this process can drive the browser.

use gtk::glib;
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    io::Write,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::process::CommandExt,
    },
    process::{Child, Command, Stdio},
    rc::Rc,
};

pub type Reply = Box<dyn FnOnce(Result<Value, String>)>;
/// an event: its method, its params, the session it came from (a tab's)
pub type OnEvent = Box<dyn Fn(&str, &Value, Option<&str>)>;

pub struct Engine {
    child: RefCell<Child>,
    to: RefCell<std::fs::File>,
    next: Cell<u64>,
    pending: RefCell<HashMap<u64, Reply>>,
    source: RefCell<Option<glib::SourceId>>,
    _from: OwnedFd,
}

fn pipe() -> std::io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0; 2];
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

impl Engine {
    /// Start `program args...` with the protocol on its fds 3 and 4. on_event gets every event;
    /// on_exit is called once when the browser has gone (its end of the pipe closed).
    pub fn start(program: &str, args: &[String], on_event: OnEvent, on_exit: Box<dyn Fn()>) -> std::io::Result<Rc<Engine>> {
        let (cmd_r, cmd_w) = pipe()?; // we write, it reads on 3
        let (ev_r, ev_w) = pipe()?; // it writes on 4, we read
        let (a, b) = (cmd_r.as_raw_fd(), ev_w.as_raw_fd());
        let mut cmd = Command::new(program);
        cmd.args(args).stdin(Stdio::null()).env("TITAN_CHROMIUM_THEME", "0");
        unsafe {
            cmd.pre_exec(move || {
                // dup2 leaves the copies open across exec (no CLOEXEC); 3 and 4 may be the
                // originals' numbers already, so through spare numbers first
                let a2 = libc::fcntl(a, libc::F_DUPFD, 10);
                let b2 = libc::fcntl(b, libc::F_DUPFD, 10);
                if a2 < 0 || b2 < 0 || libc::dup2(a2, 3) < 0 || libc::dup2(b2, 4) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                // this app gone (killed, its display gone), the browser goes too: runuser ends
                // its session's child on SIGTERM
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                Ok(())
            });
        }
        let child = cmd.spawn()?;
        drop(cmd_r);
        drop(ev_w);
        let from_fd = ev_r.as_raw_fd();
        unsafe { libc::fcntl(from_fd, libc::F_SETFL, libc::fcntl(from_fd, libc::F_GETFL) | libc::O_NONBLOCK) };
        let engine = Rc::new(Engine {
            child: RefCell::new(child),
            to: RefCell::new(std::fs::File::from(cmd_w)),
            next: Cell::new(1),
            pending: RefCell::new(HashMap::new()),
            source: RefCell::new(None),
            _from: ev_r,
        });
        let weak = Rc::downgrade(&engine);
        let mut buf: Vec<u8> = Vec::new();
        let id = glib::unix_fd_add_local(from_fd, glib::IOCondition::IN | glib::IOCondition::HUP, move |fd, _| {
            let Some(e) = weak.upgrade() else { return glib::ControlFlow::Break };
            let mut chunk = [0u8; 65536];
            let mut closed = false;
            loop {
                let n = unsafe { libc::read(fd, chunk.as_mut_ptr() as *mut libc::c_void, chunk.len()) };
                if n > 0 {
                    buf.extend_from_slice(&chunk[..n as usize]);
                } else if n == 0 {
                    closed = true;
                    break;
                } else {
                    let err = std::io::Error::last_os_error();
                    if err.kind() != std::io::ErrorKind::WouldBlock && err.kind() != std::io::ErrorKind::Interrupted {
                        closed = true;
                    }
                    break;
                }
            }
            while let Some(i) = buf.iter().position(|c| *c == 0) {
                let msg: Vec<u8> = buf.drain(..=i).collect();
                let Ok(v) = serde_json::from_slice::<Value>(&msg[..msg.len() - 1]) else { continue };
                e.dispatch(&v, &on_event);
            }
            if closed {
                e.source.replace(None);
                for (_, r) in e.pending.borrow_mut().drain() {
                    r(Err("the browser has gone".into()));
                }
                let _ = e.child.borrow_mut().try_wait();
                on_exit();
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
        engine.source.replace(Some(id));
        Ok(engine)
    }

    fn dispatch(&self, v: &Value, on_event: &OnEvent) {
        if let Some(id) = v.get("id").and_then(Value::as_u64) {
            let reply = self.pending.borrow_mut().remove(&id);
            if let Some(r) = reply {
                match v.get("error") {
                    Some(err) => r(Err(err.get("message").and_then(Value::as_str).unwrap_or("error").to_string())),
                    None => r(Ok(v.get("result").cloned().unwrap_or(Value::Null))),
                }
            }
        } else if let Some(m) = v.get("method").and_then(Value::as_str) {
            on_event(m, v.get("params").unwrap_or(&Value::Null), v.get("sessionId").and_then(Value::as_str));
        }
    }

    /// a command (to a tab's session, or the browser's), its answer to `reply`
    pub fn call(&self, session: Option<&str>, method: &str, params: Value, reply: Option<Reply>) {
        let id = self.next.get();
        self.next.set(id + 1);
        let mut msg = json!({ "id": id, "method": method, "params": params });
        if let Some(s) = session {
            msg["sessionId"] = json!(s);
        }
        if let Some(r) = reply {
            self.pending.borrow_mut().insert(id, r);
        }
        let mut bytes = msg.to_string().into_bytes();
        bytes.push(0);
        if let Err(e) = self.to.borrow_mut().write_all(&bytes) {
            eprintln!("titan-web: {method}: {e}");
            if let Some(r) = self.pending.borrow_mut().remove(&id) {
                r(Err(e.to_string()));
            }
        }
    }

    /// whether the browser still runs
    pub fn alive(&self) -> bool {
        self.source.borrow().is_some()
    }

    /// Close the browser (it saves its profile), then make sure within `wait_ms`
    pub fn stop(&self, wait_ms: u64) {
        if self.alive() {
            self.call(None, "Browser.close", json!({}), None);
        }
        let mut child = self.child.borrow_mut();
        let t0 = std::time::Instant::now();
        while t0.elapsed().as_millis() < wait_ms as u128 {
            if let Ok(Some(_)) = child.try_wait() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let _ = child.kill();
        let _ = child.wait();
    }
}
