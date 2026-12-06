//! The glance pills' socket (titan_glance's protocol: /run/titan/glance.sock, JSON lines): apps
//! post pills, Home shows the first two. A pill lives as long as the connection that posted it,
//! and a ttl ends it sooner.

use gtk::glib;
use std::{
    cell::RefCell,
    collections::BTreeMap,
    io::Read,
    os::{
        fd::AsRawFd,
        unix::{
            fs::PermissionsExt,
            net::{UnixListener, UnixStream},
        },
    },
    rc::Rc,
    time::{Duration, Instant},
};
use titan_glance::{Command, Pill};

/// a pill posted, and when it goes (if it has a ttl)
pub struct Posted {
    pub pill: Pill,
    pub at: Instant,
    pub until: Option<Instant>,
}

#[derive(Default)]
pub struct Store {
    /// by (connection, id)
    pub pills: BTreeMap<(u64, String), Posted>,
    on_change: Option<Box<dyn Fn()>>,
}

impl Store {
    /// the pills now, highest priority first, the newest first among equals
    pub fn now(&self) -> Vec<&Pill> {
        let mut v: Vec<&Posted> = self.pills.values().collect();
        v.sort_by(|a, b| b.pill.priority.cmp(&a.pill.priority).then(b.at.cmp(&a.at)));
        v.into_iter().map(|p| &p.pill).collect()
    }

    fn changed(&self) {
        if let Some(f) = &self.on_change {
            f();
        }
    }
}

pub type Shared = Rc<RefCell<Store>>;

/// listen; on_change runs whenever the posted pills change
pub fn serve(on_change: impl Fn() + 'static) -> Shared {
    let store: Shared = Rc::new(RefCell::new(Store { pills: BTreeMap::new(), on_change: Some(Box::new(on_change)) }));
    let path = titan_glance::sock_path();
    let _ = std::fs::remove_file(&path);
    let listener = match UnixListener::bind(&path) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("titan-shell: {path}: {e}");
            return store;
        }
    };
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o660));
    let _ = listener.set_nonblocking(true);
    let fd = listener.as_raw_fd();
    let next = Rc::new(std::cell::Cell::new(0u64));
    let st = store.clone();
    glib::source::unix_fd_add_local(fd, glib::IOCondition::IN, move |_, _| {
        while let Ok((s, _)) = listener.accept() {
            let id = next.get();
            next.set(id + 1);
            client(st.clone(), s, id);
        }
        glib::ControlFlow::Continue
    });
    // ttls
    let st = Rc::downgrade(&store);
    glib::timeout_add_seconds_local(1, move || {
        let Some(st) = st.upgrade() else { return glib::ControlFlow::Break };
        let now = Instant::now();
        let before = st.borrow().pills.len();
        st.borrow_mut().pills.retain(|_, p| p.until.is_none_or(|u| u > now));
        if st.borrow().pills.len() != before {
            st.borrow().changed();
        }
        glib::ControlFlow::Continue
    });
    store
}

fn client(store: Shared, s: UnixStream, conn: u64) {
    let _ = s.set_nonblocking(true);
    let fd = s.as_raw_fd();
    let s = RefCell::new(s);
    let buf = RefCell::new(Vec::<u8>::new());
    glib::source::unix_fd_add_local(fd, glib::IOCondition::IN | glib::IOCondition::HUP, move |_, _| {
        let mut b = [0u8; 4096];
        let got = s.borrow_mut().read(&mut b);
        let gone = || {
            // its pills go with it
            let before = store.borrow().pills.len();
            store.borrow_mut().pills.retain(|(c, _), _| *c != conn);
            if store.borrow().pills.len() != before {
                store.borrow().changed();
            }
        };
        match got {
            Ok(0) => {
                gone();
                return glib::ControlFlow::Break;
            }
            Ok(n) => buf.borrow_mut().extend_from_slice(&b[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return glib::ControlFlow::Continue,
            Err(_) => {
                gone();
                return glib::ControlFlow::Break;
            }
        }
        if buf.borrow().len() > 64 * 1024 {
            buf.borrow_mut().clear(); // a client that never ends a line
        }
        let mut changed = false;
        loop {
            let line = {
                let mut bb = buf.borrow_mut();
                let Some(i) = bb.iter().position(|c| *c == b'\n') else { break };
                let l: Vec<u8> = bb.drain(..=i).collect();
                String::from_utf8_lossy(&l).trim().to_string()
            };
            match titan_glance::decode(&line) {
                Some(Command::Post(id, pill)) => {
                    let until = (pill.ttl > 0).then(|| Instant::now() + Duration::from_secs(pill.ttl));
                    store.borrow_mut().pills.insert((conn, id), Posted { pill, at: Instant::now(), until });
                    changed = true;
                }
                Some(Command::Clear(id)) => changed |= store.borrow_mut().pills.remove(&(conn, id)).is_some(),
                None => eprintln!("titan-shell: glance: not a command: {line:?}"),
            }
        }
        if changed {
            store.borrow().changed();
        }
        glib::ControlFlow::Continue
    });
}
