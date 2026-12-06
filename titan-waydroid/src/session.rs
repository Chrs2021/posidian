//! `titan-waydroid session`: Waydroid's session side (its actions/session_manager.py and
//! services/), run by titan-comp as its child, as the session's user. It talks to titan-comp in
//! lines on stdin and stdout, and to the root daemon on its socket:
//!
//! - start: the daemon prepares binder; the services Android calls back are put in Android's
//!   service manager whenever it's there (Waydroid's presence handlers); the container started.
//! - services (lineageos.waydroid.*, Waydroid's transaction codes):
//!   - IHardware: suspend is ignored (Waydroid would freeze the container, and with it the
//!     notifications this is kept running for); reboot and shutdown end the session;
//!   - INotifications: Android's notifications as glance pills on Home, one per app, counts only
//!     (Home is seen by anyone holding the phone: no titles, no contents);
//!   - IUserMonitor: Android ready (userUnlocked): its full UI shown (IPlatform), `ready` told.
//! - from titan-comp: `headless on|off` (to the daemon), `stop`; EOF stops too.
//! - to titan-comp: `started`, `ready`, `headless on|off: ...`, `error ...`, `stopped`.

use std::{
    collections::BTreeMap,
    ffi::{c_int, c_uint, c_void},
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    sync::{Mutex, mpsc},
};

use crate::{
    conf,
    gbinder::{self, Arg, GBinderLocalObject, GBinderLocalReply, GBinderRemoteRequest, GBinderServiceManager, Reader, ServiceManager},
    lxc::Session,
};

const IPLATFORM: &str = "lineageos.waydroid.IPlatform";
const PLATFORM: &str = "waydroidplatform";
const SETPROP: u32 = 2;
const SETTINGS_PUT_STRING: u32 = 9;

enum Ev {
    Comp(Option<String>),
    Android(&'static str),
    /// the container stopped by itself (Android crashed or shut down): the daemon's `wait`
    Stopped(String),
}

/// what the binder thread's callbacks share
struct Shared {
    sm: ServiceManager,
    services: Mutex<Vec<(&'static str, usize)>>,
    tx: Mutex<mpsc::Sender<Ev>>,
    pills: Mutex<Pills>,
}

/// Android's notifications, counted per app, as pills
#[derive(Default)]
pub struct Pills {
    glance: Option<titan_glance::Client>,
    /// id -> (package, app name)
    live: BTreeMap<i32, (String, String)>,
    next: i32,
}

impl Pills {
    /// a notification posted (or replacing `replaces`): its id
    pub fn notify(&mut self, replaces: i32, package: &str, app: &str) -> i32 {
        let id = if replaces > 0 && self.live.contains_key(&replaces) {
            replaces
        } else {
            self.next += 1;
            self.next
        };
        self.live.insert(id, (package.to_string(), app.to_string()));
        self.show(package);
        id
    }

    pub fn close(&mut self, id: i32) {
        if let Some((package, _)) = self.live.remove(&id) {
            self.show(&package);
        }
    }

    /// the pill's text for a package, or None when it has none
    pub fn text(&self, package: &str) -> Option<(String, String)> {
        let of: Vec<&(String, String)> = self.live.values().filter(|(p, _)| p == package).collect();
        let n = of.len();
        let app = of.last()?.1.clone();
        Some((if n == 1 { "1 new".into() } else { format!("{n} new") }, app))
    }

    fn show(&mut self, package: &str) {
        let pill = self.text(package);
        let g = self.glance.get_or_insert_with(titan_glance::Client::new);
        let id = format!("android:{package}");
        match pill {
            Some((text, app)) => g.post(&id, titan_glance::Pill::new(&text).app(crate::TILE).label(&app).priority(25)),
            None => g.clear(&id),
        }
    }
}

fn shared(user: *mut c_void) -> &'static Shared {
    unsafe { &*(user as *const Shared) }
}

fn tell(user: *mut c_void, ev: &'static str) {
    if let Ok(tx) = shared(user).tx.lock() {
        let _ = tx.send(Ev::Android(ev));
    }
}

unsafe extern "C" fn hardware(
    obj: *mut GBinderLocalObject,
    req: *mut GBinderRemoteRequest,
    code: c_uint,
    _flags: c_uint,
    status: *mut c_int,
    user: *mut c_void,
) -> *mut GBinderLocalReply {
    let mut r = unsafe { Reader::of_request(req) };
    unsafe { *status = 0 };
    match code {
        // enableNFC, enableBluetooth: not done here
        1 | 2 => {
            let _ = r.i32();
            unsafe { gbinder::reply_ok(obj, &[0]) }
        }
        3 => {
            eprintln!("titan-waydroid: Android asked to suspend: not frozen (its notifications keep running)");
            unsafe { gbinder::reply_ok(obj, &[]) }
        }
        4 => {
            tell(user, "reboot");
            unsafe { gbinder::reply_ok(obj, &[]) }
        }
        5 | 6 => unsafe { gbinder::reply_ok(obj, &[]) },
        7 => {
            let reason = r.string16().unwrap_or_default();
            tell(user, if reason.starts_with('1') { "reboot" } else { "shutdown" });
            unsafe { gbinder::reply_ok(obj, &[]) }
        }
        _ => {
            unsafe { *status = -99999 };
            unsafe { gbinder::reply_ok(obj, &[]) }
        }
    }
}

/// INotifications.notify's arguments (Waydroid's INotifications.py), what of them is used
#[derive(Debug, Default, PartialEq)]
pub struct Notification {
    pub replaces: i32,
    pub app_name: String,
    pub package: String,
}

fn read_notification(r: &mut Reader) -> Notification {
    let replaces = r.i32().unwrap_or(0);
    let app_name = r.string16().unwrap_or_default();
    let package = r.string16().unwrap_or_default();
    // summary and body: read past, never shown (Home is seen by anyone holding the phone)
    let _ = r.string16();
    let _ = r.string16();
    let actions = r.i32().unwrap_or(0).max(0);
    for _ in 0..actions {
        if r.i32().unwrap_or(0) != 0 {
            let _size = r.i32();
            let _ = r.string16();
            let _ = r.string16();
        }
    }
    if r.i32().unwrap_or(0) != 0 {
        let _size = r.i32();
        let (_w, _h, _stride) = (r.i32(), r.i32(), r.i32());
        let _alpha = r.bool();
        let _ = r.bytes();
    }
    // category, suppress_sound, expire_timeout, resident, transient, urgency: not used
    Notification { replaces, app_name, package }
}

unsafe extern "C" fn notifications(
    obj: *mut GBinderLocalObject,
    req: *mut GBinderRemoteRequest,
    code: c_uint,
    _flags: c_uint,
    status: *mut c_int,
    user: *mut c_void,
) -> *mut GBinderLocalReply {
    let mut r = unsafe { Reader::of_request(req) };
    unsafe { *status = 0 };
    let s = shared(user);
    match code {
        // registerListener: its callback (actions invoked) isn't used: pills have no actions
        1 => {
            r.skip_object();
            unsafe { gbinder::reply_ok(obj, &[]) }
        }
        2 => {
            let n = read_notification(&mut r);
            let id = s.pills.lock().map(|mut p| p.notify(n.replaces, &n.package, &n.app_name)).unwrap_or(0);
            unsafe { gbinder::reply_ok(obj, &[id]) }
        }
        3 => {
            let id = r.i32().unwrap_or(0);
            if let Ok(mut p) = s.pills.lock() {
                p.close(id);
            }
            unsafe { gbinder::reply_ok(obj, &[]) }
        }
        _ => {
            unsafe { *status = -99999 };
            unsafe { gbinder::reply_ok(obj, &[]) }
        }
    }
}

unsafe extern "C" fn user_monitor(
    obj: *mut GBinderLocalObject,
    req: *mut GBinderRemoteRequest,
    code: c_uint,
    _flags: c_uint,
    status: *mut c_int,
    user: *mut c_void,
) -> *mut GBinderLocalReply {
    let mut r = unsafe { Reader::of_request(req) };
    unsafe { *status = 0 };
    match code {
        1 => {
            let _uid = r.i32();
            tell(user, "unlocked");
        }
        2 => {
            let (_mode, _pkg, _uid) = (r.i32(), r.string16(), r.i32());
        }
        _ => unsafe { *status = -99999 },
    }
    unsafe { gbinder::reply_ok(obj, &[]) }
}

/// Android's service manager there (again): our services added to it
unsafe extern "C" fn presence(_sm: *mut GBinderServiceManager, user: *mut c_void) {
    let s = shared(user);
    if !s.sm.is_present() {
        return;
    }
    for (name, obj) in s.services.lock().map(|v| v.clone()).unwrap_or_default() {
        let r = s.sm.add_service(name, obj as *mut GBinderLocalObject);
        if r != 0 {
            eprintln!("titan-waydroid: adding {name}: {r}");
        }
    }
}

fn say(line: &str) {
    let mut o = std::io::stdout().lock();
    let _ = writeln!(o, "{line}");
    let _ = o.flush();
}

struct Daemon {
    w: UnixStream,
    r: BufReader<UnixStream>,
}

impl Daemon {
    fn connect() -> Result<Daemon, String> {
        let p = conf::sock_path();
        let w = UnixStream::connect(&p).map_err(|e| format!("{p}: {e} (is titan-waydroid.service running?)"))?;
        let r = BufReader::new(w.try_clone().map_err(|e| e.to_string())?);
        Ok(Daemon { w, r })
    }

    fn ask(&mut self, line: &str) -> Result<String, String> {
        writeln!(self.w, "{line}").map_err(|e| e.to_string())?;
        let mut a = String::new();
        self.r.read_line(&mut a).map_err(|e| e.to_string())?;
        let a = a.trim();
        match a.strip_prefix("ok") {
            Some(rest) => Ok(rest.trim().to_string()),
            None => Err(a.strip_prefix("err ").unwrap_or(a).to_string()),
        }
    }
}

fn this_session() -> Result<Session, String> {
    let uid = unsafe { libc::getuid() };
    let gid = unsafe { libc::getgid() };
    let user = std::env::var("USER").unwrap_or_else(|_| uid.to_string());
    let home = std::env::var("HOME").map_err(|_| "no HOME".to_string())?;
    let xdg = std::env::var("XDG_RUNTIME_DIR").map_err(|_| "no XDG_RUNTIME_DIR".to_string())?;
    let wayland = std::env::var("WAYLAND_DISPLAY").unwrap_or_else(|_| "wayland-0".into());
    let pulse = std::env::var("PULSE_RUNTIME_PATH").unwrap_or_else(|_| format!("{xdg}/pulse"));
    let data_home = std::env::var("XDG_DATA_HOME").unwrap_or_else(|_| format!("{home}/.local/share"));
    let data = format!("{data_home}/waydroid/data");
    std::fs::create_dir_all(&data).map_err(|e| format!("{data}: {e}"))?;
    Ok(Session { user_name: user, uid, gid, xdg_runtime_dir: xdg, wayland_display: wayland, pulse_runtime_path: pulse, waydroid_data: data, lcd_density: 0 })
}

/// Android up: its full UI (Waydroid's showFullUI)
fn show_full_ui(sm: &ServiceManager) {
    let Some(p) = sm.client(PLATFORM, IPLATFORM) else {
        eprintln!("titan-waydroid: no {PLATFORM}");
        return;
    };
    if let Err(e) = p.call(SETPROP, &[Arg::Str("waydroid.active_apps"), Arg::Str("Waydroid")], false) {
        eprintln!("titan-waydroid: setprop: {e}");
    }
    if let Err(e) = p.call(SETTINGS_PUT_STRING, &[Arg::Int(2), Arg::Str("policy_control"), Arg::Str("null*")], false) {
        eprintln!("titan-waydroid: settings: {e}");
    }
}

pub fn main() -> Result<(), String> {
    let session = this_session()?;
    let mut d = Daemon::connect()?;
    let prep = d.ask("prepare")?;
    let field = |k: &str| prep.split_whitespace().find_map(|f| f.strip_prefix(&format!("{k}="))).unwrap_or("").to_string();
    let (dev, smp, rpc) = (field("binder"), field("sm"), field("rpc"));
    let sm = ServiceManager::new(&dev, &smp, &rpc).ok_or(format!("binder service manager on {dev} ({smp}/{rpc})"))?;
    let (tx, rx) = mpsc::channel::<Ev>();
    let s: &'static Shared =
        Box::leak(Box::new(Shared { sm, services: Mutex::new(Vec::new()), tx: Mutex::new(tx.clone()), pills: Mutex::new(Pills::default()) }));
    let user = s as *const Shared as *mut c_void;
    {
        let mut v = s.services.lock().unwrap();
        for (name, iface, f) in [
            ("waydroidhardware", "lineageos.waydroid.IHardware", hardware as gbinder::TransactFn),
            ("waydroidnotifications", "lineageos.waydroid.INotifications", notifications),
            ("waydroidusermonitor", "lineageos.waydroid.IUserMonitor", user_monitor),
        ] {
            v.push((name, s.sm.local_object(iface, f, user) as usize));
        }
        // Android's radio (ril.rs), with the identities the daemon keeps
        let ids: Vec<String> = field("ril").split(',').map(str::to_string).collect();
        if let [imei, iccid, msin] = ids.as_slice() {
            let ids = crate::ril::Ids { imei: imei.clone(), iccid: iccid.clone(), msin: msin.clone() };
            v.extend(crate::ril::start(&s.sm, ids));
        } else {
            eprintln!("titan-waydroid: no radio identities from the daemon; Android has no radio");
        }
    }
    s.sm.on_presence(presence, user);
    unsafe { presence(s.sm.raw(), user) };
    std::thread::spawn(gbinder::run_main_loop);
    // titan-comp's lines
    let txc = tx.clone();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            match line {
                Ok(l) => {
                    let _ = txc.send(Ev::Comp(Some(l)));
                }
                Err(_) => break,
            }
        }
        let _ = txc.send(Ev::Comp(None));
    });
    if let Err(e) = d.ask(&format!("start-shown {}", session.to_json())) {
        say(&format!("error {e}"));
        say("stopped");
        return Err(e);
    }
    // a second connection that the daemon answers when the container stops: if Android dies,
    // the session ends with it (titan-comp goes Home) rather than waiting on it
    let txw = tx.clone();
    std::thread::spawn(move || {
        let r = Daemon::connect().and_then(|mut w| w.ask("wait"));
        let _ = txw.send(Ev::Stopped(r.unwrap_or_else(|e| e)));
    });
    say("started");
    for ev in rx {
        match ev {
            Ev::Android("unlocked") => {
                show_full_ui(&s.sm);
                say("ready");
            }
            Ev::Android(e @ ("shutdown" | "reboot")) => {
                eprintln!("titan-waydroid: Android asked to {e}");
                break;
            }
            Ev::Android(_) => {}
            Ev::Comp(Some(l)) => {
                let l = l.trim();
                if let Some(arg) = l.strip_prefix("headless ") {
                    match d.ask(&format!("headless {arg}")) {
                        Ok(r) => say(&format!("headless {arg}: {r}")),
                        Err(e) => say(&format!("error headless {arg}: {e}")),
                    }
                } else if l == "stop" {
                    break;
                } else if !l.is_empty() {
                    say(&format!("error unknown {l:?}"));
                }
            }
            Ev::Comp(None) => break,
            Ev::Stopped(why) => {
                eprintln!("titan-waydroid: the container stopped ({why})");
                say(&format!("error Android stopped ({why})"));
                break;
            }
        }
    }
    let _ = d.ask("stop");
    say("stopped");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pills_count_per_app_without_contents() {
        let mut p = Pills::default();
        p.glance = Some(titan_glance::Client::new()); // no shell here: posts wait, never fail
        let a = p.notify(0, "org.example.chat", "Chat");
        let b = p.notify(0, "org.example.chat", "Chat");
        let c = p.notify(0, "org.example.mail", "Mail");
        assert_eq!(p.text("org.example.chat"), Some(("2 new".into(), "Chat".into())));
        assert_eq!(p.text("org.example.mail"), Some(("1 new".into(), "Mail".into())));
        // a replacement keeps the count
        assert_eq!(p.notify(b, "org.example.chat", "Chat"), b);
        assert_eq!(p.text("org.example.chat").unwrap().0, "2 new");
        p.close(a);
        p.close(b);
        assert_eq!(p.text("org.example.chat"), None);
        p.close(c);
        assert_eq!(p.text("org.example.mail"), None);
        p.close(999); // unknown: nothing
    }
}
