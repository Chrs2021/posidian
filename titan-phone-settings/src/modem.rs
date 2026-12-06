//! ModemManager for Phone Settings: plain gio proxies on the system bus, as titan_mm.py and the
//! dialer's modem.rs (this is that client without calls, USSD or titan-ims, plus the SIM).
//! Everything runs on the GLib main loop; changes reach the app through one callback.
//! Identities (IMEI, ICCID, IMSI, numbers) are for the phone's screen only: never logged.
use gtk::gio::prelude::*;
use gtk::{gio, glib};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::process::{Command, Stdio};
use std::rc::Rc;

const MM: &str = "org.freedesktop.ModemManager1";
const MM_PATH: &str = "/org/freedesktop/ModemManager1";
pub const I_MODEM: &str = "org.freedesktop.ModemManager1.Modem";
pub const I_3GPP: &str = "org.freedesktop.ModemManager1.Modem.Modem3gpp";
pub const I_SIM: &str = "org.freedesktop.ModemManager1.Sim";
pub const MODEM_SERVICE: &str = "titan-modem";

// MMModemState
pub const STATE_FAILED: i32 = -1;
pub const STATE_LOCKED: i32 = 2;
pub const STATE_DISABLED: i32 = 3;
pub const STATE_ENABLED: i32 = 6;
// MMModemLock
pub const LOCK_NONE: u32 = 1;
pub const LOCK_SIM_PIN: u32 = 2;
pub const LOCK_SIM_PUK: u32 = 4;

pub fn state_text(s: i32) -> &'static str {
    match s {
        -1 => "failed",
        1 => "starting",
        2 => "locked",
        3 => "radio off",
        4 => "turning off",
        5 => "turning on",
        6 => "radio on",
        7 => "searching",
        8 => "registered",
        9 => "disconnecting",
        10 => "connecting",
        11 => "connected",
        _ => "unknown",
    }
}

pub fn failed_reason(r: u32) -> &'static str {
    match r {
        2 => "no SIM",
        3 => "SIM error",
        4 => "unknown capabilities",
        5 => "eSIM without profiles",
        _ => "unknown",
    }
}

pub fn registration_text(r: u32) -> &'static str {
    match r {
        0 => "not registered",
        1 => "home network",
        2 => "searching",
        3 => "denied",
        4 => "unknown",
        5 => "roaming",
        6 => "home (SMS only)",
        7 => "roaming (SMS only)",
        8 => "emergency only",
        9 => "home (CSFB not preferred)",
        10 => "roaming (CSFB not preferred)",
        11 => "attached (RLOS)",
        _ => "",
    }
}

pub fn lock_text(l: u32) -> &'static str {
    match l {
        0 => "unknown",
        1 => "none",
        2 => "SIM PIN",
        3 => "SIM PIN2",
        4 => "SIM PUK",
        5 => "SIM PUK2",
        6 => "service provider PIN",
        7 => "service provider PUK",
        8 => "network PIN",
        9 => "network PUK",
        10 => "PH-SIM PIN",
        11 => "corporate PIN",
        12 => "corporate PUK",
        13 => "PH-FSIM PIN",
        14 => "PH-FSIM PUK",
        15 => "network subset PIN",
        16 => "network subset PUK",
        _ => "?",
    }
}

pub fn access_text(bits: u32) -> &'static str {
    for (bit, name) in [(1 << 14, "LTE"), (1 << 15, "5G"), (1 << 5, "HSPA+"), (1 << 4, "HSPA"), (1 << 3, "HSUPA"), (1 << 2, "HSDPA"), (1 << 1, "UMTS"), (1 << 8, "EDGE"), (1 << 7, "GPRS"), (1 << 6, "GSM")] {
        if bits & bit != 0 {
            return name;
        }
    }
    ""
}

/// MMModemMode bits as "4G/3G"
pub fn modes_text(modes: u32) -> String {
    let t: Vec<&str> = [(1 << 4, "5G"), (1 << 3, "4G"), (1 << 2, "3G"), (1 << 1, "2G")].iter().filter(|(b, _)| modes & b != 0).map(|x| x.1).collect();
    if t.is_empty() { "any".into() } else { t.join("/") }
}

pub fn availability_text(a: u32) -> &'static str {
    match a {
        1 => "available",
        2 => "current",
        3 => "forbidden",
        _ => "unknown",
    }
}

/// an identity with only its last `keep` characters
pub fn mask(value: &str, keep: usize) -> String {
    let n = value.chars().count();
    let tail: String = value.chars().skip(n.saturating_sub(keep)).collect();
    "•".repeat(n - tail.chars().count()) + &tail
}

pub fn service_active(name: &str) -> bool {
    Command::new("systemctl").args(["is-active", "--quiet", name]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
}

/// a D-Bus error without its "GDBus.Error:name: " prefix
fn error_text(e: &glib::Error) -> String {
    let m = e.message();
    if m.starts_with("GDBus.Error:") { m.split_once(": ").map(|x| x.1).unwrap_or(m).to_string() } else { m.to_string() }
}

pub type Done = Box<dyn FnOnce(Result<Option<glib::Variant>, String>)>;

pub struct Client {
    bus: Option<gio::DBusConnection>,
    owner: Cell<bool>,
    path: RefCell<Option<String>>,
    ifaces: RefCell<HashMap<&'static str, gio::DBusProxy>>,
    sim: RefCell<Option<gio::DBusProxy>>,
    refresh_pending: Cell<bool>,
    on_change: RefCell<Option<Rc<dyn Fn()>>>,
}

impl Client {
    pub fn new() -> Rc<Client> {
        let bus = gio::bus_get_sync(gio::BusType::System, None::<&gio::Cancellable>).ok();
        let c = Rc::new(Client {
            bus: bus.clone(),
            owner: Cell::new(false),
            path: RefCell::new(None),
            ifaces: RefCell::new(HashMap::new()),
            sim: RefCell::new(None),
            refresh_pending: Cell::new(false),
            on_change: RefCell::new(None),
        });
        let Some(bus) = bus else { return c };
        let w = Rc::downgrade(&c);
        #[allow(deprecated)]
        bus.signal_subscribe(Some(MM), Some("org.freedesktop.DBus.ObjectManager"), None, Some(MM_PATH), None, gio::DBusSignalFlags::NONE, move |_, _, _, _, _, _| {
            if let Some(c) = w.upgrade() {
                c.refresh_later();
            }
        });
        let (wa, wv) = (Rc::downgrade(&c), Rc::downgrade(&c));
        // the watcher lives as long as the process
        std::mem::forget(gio::bus_watch_name(
            gio::BusType::System,
            MM,
            gio::BusNameWatcherFlags::NONE,
            move |_, _, _| {
                if let Some(c) = wa.upgrade() {
                    c.owner.set(true);
                    c.refresh_later();
                }
            },
            move |_, _| {
                if let Some(c) = wv.upgrade() {
                    c.owner.set(false);
                    c.drop_modem();
                    c.emit();
                }
            },
        ));
        c
    }

    pub fn connect(&self, f: impl Fn() + 'static) {
        *self.on_change.borrow_mut() = Some(Rc::new(f));
    }

    fn emit(&self) {
        let f = self.on_change.borrow().clone();
        if let Some(f) = f {
            f();
        }
    }

    fn drop_modem(&self) {
        *self.path.borrow_mut() = None;
        self.ifaces.borrow_mut().clear();
        *self.sim.borrow_mut() = None;
    }

    fn refresh_later(self: &Rc<Self>) {
        if self.refresh_pending.replace(true) {
            return;
        }
        let w = Rc::downgrade(self);
        glib::timeout_add_local_once(std::time::Duration::from_millis(150), move || {
            if let Some(c) = w.upgrade() {
                c.refresh();
            }
        });
    }

    fn refresh(self: &Rc<Self>) {
        self.refresh_pending.set(false);
        let Some(bus) = &self.bus else { return };
        let objs = bus
            .call_sync(Some(MM), MM_PATH, "org.freedesktop.DBus.ObjectManager", "GetManagedObjects", None, Some(glib::VariantTy::new("(a{oa{sa{sv}}})").unwrap()), gio::DBusCallFlags::NONE, 5000, None::<&gio::Cancellable>)
            .ok();
        let mut modems: Vec<(String, Vec<String>)> = Vec::new();
        if let Some(o) = objs {
            let dict = o.child_value(0);
            for i in 0..dict.n_children() {
                let e = dict.child_value(i);
                let path = e.child_value(0).str().unwrap_or_default().to_string();
                let ifs = e.child_value(1);
                let names: Vec<String> = (0..ifs.n_children()).filter_map(|j| ifs.child_value(j).child_value(0).str().map(String::from)).collect();
                if names.iter().any(|n| n == I_MODEM) {
                    modems.push((path, names));
                }
            }
        }
        modems.sort();
        let first = modems.into_iter().next();
        let path = first.as_ref().map(|m| m.0.clone());
        if path != *self.path.borrow() {
            self.drop_modem();
            *self.path.borrow_mut() = path.clone();
        }
        if let (Some(path), Some((_, names))) = (path, first) {
            for iface in [I_MODEM, I_3GPP] {
                let has = names.iter().any(|n| n == iface);
                let known = self.ifaces.borrow().contains_key(iface);
                if has && !known {
                    if let Some(p) = self.proxy(&path, iface) {
                        self.ifaces.borrow_mut().insert(iface, p);
                    }
                } else if !has && known {
                    self.ifaces.borrow_mut().remove(iface);
                }
            }
            self.follow_sim();
        }
        self.emit();
    }

    fn proxy(self: &Rc<Self>, path: &str, iface: &str) -> Option<gio::DBusProxy> {
        let p = gio::DBusProxy::new_sync(self.bus.as_ref()?, gio::DBusProxyFlags::NONE, None::<&gio::DBusInterfaceInfo>, Some(MM), path, iface, None::<&gio::Cancellable>).ok()?;
        let w = Rc::downgrade(self);
        let modem = iface == I_MODEM;
        // connect_local: gio-rs's typed connectors want Send closures, and these hold Rcs
        p.connect_local("g-properties-changed", false, move |v| {
            if let Some(c) = w.upgrade() {
                let sim_changed = v.get(1).and_then(|c| c.get::<glib::Variant>().ok()).is_some_and(|d| glib::VariantDict::new(Some(&d)).contains("Sim"));
                if modem && sim_changed {
                    c.follow_sim();
                }
                c.emit();
            }
            None
        });
        Some(p)
    }

    fn follow_sim(self: &Rc<Self>) {
        let sim = self.prop(I_MODEM, "Sim").and_then(|v| v.str().map(String::from)).unwrap_or_default();
        if sim.is_empty() || sim == "/" {
            *self.sim.borrow_mut() = None;
        } else if self.sim.borrow().as_ref().map(|p| p.object_path().to_string()) != Some(sim.clone()) {
            let p = self.proxy(&sim, I_SIM);
            *self.sim.borrow_mut() = p;
        }
    }

    // ---- reading ----

    pub fn present(&self) -> bool {
        self.path.borrow().is_some()
    }

    pub fn has_sim(&self) -> bool {
        self.sim.borrow().is_some()
    }

    fn proxy_for(&self, iface: &str) -> Option<gio::DBusProxy> {
        if iface == I_SIM { self.sim.borrow().clone() } else { self.ifaces.borrow().get(iface).cloned() }
    }

    pub fn prop(&self, iface: &str, name: &str) -> Option<glib::Variant> {
        self.proxy_for(iface)?.cached_property(name)
    }

    pub fn prop_i32(&self, iface: &str, name: &str) -> Option<i32> {
        self.prop(iface, name).and_then(|v| v.get::<i32>())
    }

    pub fn prop_u32(&self, iface: &str, name: &str) -> Option<u32> {
        self.prop(iface, name).and_then(|v| v.get::<u32>())
    }

    pub fn prop_str(&self, iface: &str, name: &str) -> String {
        self.prop(iface, name).and_then(|v| v.str().map(String::from)).unwrap_or_default()
    }

    pub fn prop_strs(&self, iface: &str, name: &str) -> Vec<String> {
        self.prop(iface, name).and_then(|v| v.get::<Vec<String>>()).unwrap_or_default()
    }

    pub fn state(&self) -> Option<i32> {
        self.present().then(|| self.prop_i32(I_MODEM, "State").unwrap_or(0))
    }

    pub fn signal_quality(&self) -> u32 {
        self.prop(I_MODEM, "SignalQuality").and_then(|v| v.child_value(0).get::<u32>()).unwrap_or(0)
    }

    /// UnlockRetries: lock -> tries left
    pub fn unlock_retries(&self) -> HashMap<u32, u32> {
        self.prop(I_MODEM, "UnlockRetries").and_then(|v| v.get::<HashMap<u32, u32>>()).unwrap_or_default()
    }

    /// SupportedModes and CurrentModes: (allowed, preferred) pairs
    pub fn supported_modes(&self) -> Vec<(u32, u32)> {
        self.prop(I_MODEM, "SupportedModes").and_then(|v| v.get::<Vec<(u32, u32)>>()).unwrap_or_default()
    }

    pub fn current_modes(&self) -> (u32, u32) {
        self.prop(I_MODEM, "CurrentModes").and_then(|v| v.get::<(u32, u32)>()).unwrap_or((0, 0))
    }


    /// one line for the header: the state, the network, the signal
    pub fn status_line(&self) -> String {
        if !self.owner.get() {
            return "ModemManager is not running".into();
        }
        if !self.present() {
            return if service_active(MODEM_SERVICE) { "modem starting…".into() } else { "modem off".into() };
        }
        let st = self.state().unwrap_or(0);
        if st == STATE_FAILED {
            return format!("modem failed: {}", failed_reason(self.prop_u32(I_MODEM, "StateFailedReason").unwrap_or(1)));
        }
        if st == STATE_LOCKED {
            return format!("SIM locked: {}", lock_text(self.prop_u32(I_MODEM, "UnlockRequired").unwrap_or(2)));
        }
        if st <= STATE_DISABLED {
            return "radio off (flight mode)".into();
        }
        let mut op = self.prop_str(I_3GPP, "OperatorName");
        if op.is_empty() {
            op = self.prop_str(I_3GPP, "OperatorCode");
        }
        let reg = registration_text(self.prop_u32(I_3GPP, "RegistrationState").unwrap_or(4));
        let tech = access_text(self.prop_u32(I_MODEM, "AccessTechnologies").unwrap_or(0));
        let sig = if op.is_empty() { String::new() } else { format!("{} %", self.signal_quality()) };
        let parts = [if op.is_empty() { reg.to_string() } else { op }, tech.to_string(), sig];
        let line = parts.iter().filter(|p| !p.is_empty()).cloned().collect::<Vec<_>>().join(" · ");
        if line.is_empty() { state_text(st).into() } else { line }
    }

    // ---- doing ----

    /// a method on the modem's interfaces or the SIM's; done(result or error)
    pub fn call(&self, iface: &str, method: &str, args: Option<glib::Variant>, timeout_ms: i32, done: Option<Done>) {
        let Some(proxy) = self.proxy_for(iface) else {
            if let Some(d) = done {
                glib::idle_add_local_once(move || d(Err("the modem is not available".into())));
            }
            return;
        };
        proxy.call(method, args.as_ref(), gio::DBusCallFlags::NONE, timeout_ms, None::<&gio::Cancellable>, move |r| {
            if let Some(d) = done {
                d(r.map(Some).map_err(|e| error_text(&e)));
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texts() {
        assert_eq!(mask("123456789", 4), "•••••6789");
        assert_eq!(mask("12", 4), "12");
        assert_eq!(modes_text((1 << 3) | (1 << 2)), "4G/3G");
        assert_eq!(modes_text(0), "any");
        assert_eq!(access_text(1 << 14), "LTE");
    }
}
