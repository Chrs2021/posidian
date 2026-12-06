//! BlueZ over the system bus (gio's D-Bus, no other crates): the adapter and the devices
//! bluetoothd knows (org.freedesktop.DBus.ObjectManager on "/", kept current from its
//! InterfacesAdded/InterfacesRemoved and every object's PropertiesChanged), the calls the app
//! makes (Adapter1, Device1, Properties.Set), and the pairing agent (org.bluez.Agent1) that
//! bluetoothd asks for PINs, passkeys and confirmations.

use gtk::{gio, glib, prelude::*};
use std::collections::BTreeMap;

pub const BLUEZ: &str = "org.bluez";
pub const ADAPTER: &str = "org.bluez.Adapter1";
pub const DEVICE: &str = "org.bluez.Device1";
pub const BATTERY: &str = "org.bluez.Battery1";
pub const AGENT_MANAGER: &str = "org.bluez.AgentManager1";
pub const AGENT: &str = "org.bluez.Agent1";
pub const PROPS: &str = "org.freedesktop.DBus.Properties";
pub const OBJECTS: &str = "org.freedesktop.DBus.ObjectManager";
/// where this app's agent lives on its own connection
pub const AGENT_PATH: &str = "/org/titanpocket/bluetooth/agent";
/// the agent's IO capability: the phone has a display and a keyboard, so it can show a passkey,
/// type one and answer yes or no; that gives every kind of device a pairing method
pub const CAPABILITY: &str = "KeyboardDisplay";

pub const ERR_REJECTED: &str = "org.bluez.Error.Rejected";
pub const ERR_CANCELED: &str = "org.bluez.Error.Canceled";

const AGENT_XML: &str = r#"<node>
  <interface name="org.bluez.Agent1">
    <method name="Release"/>
    <method name="RequestPinCode"><arg type="o" direction="in"/><arg type="s" direction="out"/></method>
    <method name="DisplayPinCode"><arg type="o" direction="in"/><arg type="s" direction="in"/></method>
    <method name="RequestPasskey"><arg type="o" direction="in"/><arg type="u" direction="out"/></method>
    <method name="DisplayPasskey"><arg type="o" direction="in"/><arg type="u" direction="in"/><arg type="q" direction="in"/></method>
    <method name="RequestConfirmation"><arg type="o" direction="in"/><arg type="u" direction="in"/></method>
    <method name="RequestAuthorization"><arg type="o" direction="in"/></method>
    <method name="AuthorizeService"><arg type="o" direction="in"/><arg type="s" direction="in"/></method>
    <method name="Cancel"/>
  </interface>
</node>"#;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Adapter {
    pub path: String,
    pub address: String,
    /// the name others see (Alias; Name is the system's)
    pub alias: String,
    pub powered: bool,
    pub discoverable: bool,
    /// seconds; 0 is for ever
    pub discoverable_timeout: u32,
    pub pairable: bool,
    pub discovering: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Device {
    pub path: String,
    pub address: String,
    /// "public" or "random" (LE)
    pub address_type: String,
    /// what the device calls itself, when it said
    pub name: Option<String>,
    /// Name, or the address with dashes when it has none
    pub alias: String,
    /// BlueZ's freedesktop icon name for its kind: audio-headset, input-keyboard, phone...
    pub icon: Option<String>,
    pub class: Option<u32>,
    pub paired: bool,
    pub trusted: bool,
    pub blocked: bool,
    pub connected: bool,
    /// BR/EDR before 2.1: pairs with a PIN code
    pub legacy_pairing: bool,
    /// dBm, while discovery hears it
    pub rssi: Option<i16>,
    /// Battery1's percentage
    pub battery: Option<u8>,
    pub uuids: Vec<String>,
}

/// the adapter and its devices (by object path)
#[derive(Clone, Debug, Default)]
pub struct State {
    pub adapter: Option<Adapter>,
    pub devices: BTreeMap<String, Device>,
}

/// one value of an a{sv}: the key and the value unboxed
fn entries(dict: &glib::Variant) -> impl Iterator<Item = (String, glib::Variant)> + '_ {
    (0..dict.n_children()).filter_map(move |i| {
        let e = dict.child_value(i);
        let k = e.child_value(0).str()?.to_string();
        let v = e.child_value(1);
        let v = v.as_variant().unwrap_or(v);
        Some((k, v))
    })
}

impl Adapter {
    pub fn apply(&mut self, props: &glib::Variant) {
        for (k, v) in entries(props) {
            match k.as_str() {
                "Address" => self.address = v.get().unwrap_or_default(),
                "Alias" => self.alias = v.get().unwrap_or_default(),
                "Powered" => self.powered = v.get().unwrap_or(false),
                "Discoverable" => self.discoverable = v.get().unwrap_or(false),
                "DiscoverableTimeout" => self.discoverable_timeout = v.get().unwrap_or(0),
                "Pairable" => self.pairable = v.get().unwrap_or(false),
                "Discovering" => self.discovering = v.get().unwrap_or(false),
                _ => {}
            }
        }
    }
}

impl Device {
    pub fn apply(&mut self, props: &glib::Variant) {
        for (k, v) in entries(props) {
            match k.as_str() {
                "Address" => self.address = v.get().unwrap_or_default(),
                "AddressType" => self.address_type = v.get().unwrap_or_default(),
                "Name" => self.name = v.get::<String>().filter(|s| !s.trim().is_empty()),
                "Alias" => self.alias = v.get().unwrap_or_default(),
                "Icon" => self.icon = v.get(),
                "Class" => self.class = v.get(),
                "Paired" => self.paired = v.get().unwrap_or(false),
                "Trusted" => self.trusted = v.get().unwrap_or(false),
                "Blocked" => self.blocked = v.get().unwrap_or(false),
                "Connected" => self.connected = v.get().unwrap_or(false),
                "LegacyPairing" => self.legacy_pairing = v.get().unwrap_or(false),
                "RSSI" => self.rssi = v.get(),
                "UUIDs" => self.uuids = v.get().unwrap_or_default(),
                _ => {}
            }
        }
    }

    /// battery properties (Battery1)
    pub fn apply_battery(&mut self, props: &glib::Variant) {
        for (k, v) in entries(props) {
            if k == "Percentage" {
                self.battery = v.get();
            }
        }
    }

    /// properties the device dropped (PropertiesChanged's invalidated list)
    pub fn invalidate(&mut self, names: &[String]) {
        for n in names {
            match n.as_str() {
                "RSSI" => self.rssi = None,
                "Name" => self.name = None,
                "Icon" => self.icon = None,
                _ => {}
            }
        }
    }

    /// the name to show: its own, else BlueZ's alias (the address)
    pub fn label(&self) -> String {
        match &self.name {
            Some(n) if self.alias.is_empty() || self.alias.replace('-', ":") == self.address => n.clone(),
            _ if !self.alias.is_empty() => self.alias.clone(),
            _ => self.address.clone(),
        }
    }

    pub fn named(&self) -> bool {
        self.name.is_some() || (!self.alias.is_empty() && self.alias.replace('-', ":") != self.address)
    }

    pub fn kind(&self) -> Kind {
        Kind::of(self.icon.as_deref(), self.class)
    }
}

/// what sort of device it is, for its icon and its words
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Headphones,
    Speaker,
    Keyboard,
    Mouse,
    Gamepad,
    Phone,
    Computer,
    Watch,
    Other,
}

impl Kind {
    /// from BlueZ's Icon (it derives that from the class of device or the LE appearance), else
    /// the class of device's major class
    pub fn of(icon: Option<&str>, class: Option<u32>) -> Kind {
        match icon.unwrap_or("") {
            "audio-headset" | "audio-headphones" => return Kind::Headphones,
            "audio-card" | "multimedia-player" => return Kind::Speaker,
            "input-keyboard" => return Kind::Keyboard,
            "input-mouse" | "input-tablet" => return Kind::Mouse,
            "input-gaming" => return Kind::Gamepad,
            "phone" => return Kind::Phone,
            "computer" => return Kind::Computer,
            "watch" => return Kind::Watch,
            _ => {}
        }
        match class.map(|c| (c >> 8) & 0x1f) {
            Some(1) => Kind::Computer,
            Some(2) => Kind::Phone,
            Some(4) => Kind::Speaker,
            Some(5) => Kind::Keyboard,
            Some(7) => Kind::Watch,
            _ => Kind::Other,
        }
    }

    pub fn word(self) -> &'static str {
        match self {
            Kind::Headphones => "Headphones",
            Kind::Speaker => "Audio",
            Kind::Keyboard => "Keyboard",
            Kind::Mouse => "Mouse",
            Kind::Gamepad => "Game controller",
            Kind::Phone => "Phone",
            Kind::Computer => "Computer",
            Kind::Watch => "Watch",
            Kind::Other => "Device",
        }
    }

    /// a 24-unit stroke icon (the board's style)
    pub fn icon(self) -> &'static str {
        match self {
            Kind::Headphones => "M4 15v-3a8 8 0 0 1 16 0v3M4 15a2 2 0 0 1 2-2h1v7H6a2 2 0 0 1-2-2zM20 15a2 2 0 0 0-2-2h-1v7h1a2 2 0 0 0 2-2z",
            Kind::Speaker => "M6 3h12v18H6zM15 14a3 3 0 1 1-6 0a3 3 0 0 1 6 0zM12 7v.01",
            Kind::Keyboard => "M3 7h18v10H3zM6 10h1M9 10h1M12 10h1M15 10h1M18 10h0M7 14h10",
            Kind::Mouse => "M7 9a5 5 0 0 1 10 0v6a5 5 0 0 1-10 0zM12 4v5",
            Kind::Gamepad => "M6 9h12a3 3 0 0 1 3 3v2a3 3 0 0 1-5.4 1.8L14 14h-4l-1.6 1.8A3 3 0 0 1 3 14v-2a3 3 0 0 1 3-3zM7 12h3M8.5 10.5v3M16 12v.01M18 12v.01",
            Kind::Phone => "M8 3h8a1 1 0 0 1 1 1v16a1 1 0 0 1-1 1H8a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1zM11 18h2",
            Kind::Computer => "M4 5h16v10H4zM2 19h20",
            Kind::Watch => "M8 7h8v10H8zM9 7l1-4h4l1 4M9 17l1 4h4l1-4",
            Kind::Other => ICON_BT,
        }
    }
}

/// the Bluetooth rune (titan-shell's quick settings)
pub const ICON_BT: &str = "M7 7l10 10-5 4V3l5 4L7 17";

/// a service UUID in words, for "allow ... to use ..."
pub fn service_name(uuid: &str) -> &'static str {
    let short = uuid.get(4..8).unwrap_or("").to_ascii_lowercase();
    match short.as_str() {
        "110a" | "110b" | "110d" => "audio",
        "110c" | "110e" | "110f" => "media controls",
        "1108" | "1112" | "111e" | "111f" => "calls",
        "1124" | "1812" => "input",
        "1105" | "1106" => "file transfer",
        "1115" | "1116" | "1117" => "networking",
        "112f" | "1130" => "contacts",
        "1132" | "1133" | "1134" => "messages",
        "180f" => "battery level",
        _ => "a service",
    }
}

/// a D-Bus error in words: BlueZ's error name without its prefix, and its message
pub fn error_text(e: &glib::Error) -> String {
    let remote = gio::DBusError::remote_error(e).map(|s| s.to_string());
    let mut msg = e.message().to_string();
    if let Some(r) = &remote {
        msg = msg.strip_prefix(&format!("GDBus.Error:{r}: ")).unwrap_or(&msg).to_string();
    }
    let name = remote.as_deref().and_then(|r| r.rsplit('.').next()).unwrap_or("");
    nice_error(name, &msg)
}

pub fn nice_error(name: &str, msg: &str) -> String {
    match (name, msg) {
        (_, m) if m.contains("br-connection-profile-unavailable") => "No service on the phone for this device yet (audio needs PipeWire's Bluetooth plugin)".into(),
        (_, m) if m.contains("page-timeout") || m.contains("Page Timeout") => "The device didn't answer: is it on and in range?".into(),
        ("AuthenticationFailed", _) => "Pairing failed: the codes didn't match, or the device said no".into(),
        ("AuthenticationCanceled", _) => "Pairing was cancelled".into(),
        ("AuthenticationRejected", _) => "The device refused to pair".into(),
        ("AuthenticationTimeout", _) => "Pairing timed out".into(),
        ("ConnectionAttemptFailed", _) => "Couldn't reach the device".into(),
        ("AlreadyExists", _) => "Already paired".into(),
        ("InProgress", _) => "Busy: try again in a moment".into(),
        ("NotReady", _) => "Bluetooth is still starting".into(),
        ("DoesNotExist", _) => "The device has gone".into(),
        (_, m) if m.contains("Timeout was reached") => "No answer in time".into(),
        (_, m) if !m.is_empty() => m.to_string(),
        (n, _) => n.to_string(),
    }
}

// ---- the bus ----

/// an async method call on bluetoothd; done(the reply, or the error in words)
pub fn call<F: FnOnce(Result<glib::Variant, String>) + 'static>(conn: &gio::DBusConnection, path: &str, iface: &str, method: &str, args: Option<glib::Variant>, timeout_ms: i32, done: F) {
    conn.call(Some(BLUEZ), path, iface, method, args.as_ref(), None, gio::DBusCallFlags::NONE, timeout_ms, None::<&gio::Cancellable>, move |r| {
        done(r.map_err(|e| error_text(&e)))
    });
}

/// set a property (Properties.Set)
pub fn set<F: FnOnce(Result<glib::Variant, String>) + 'static>(conn: &gio::DBusConnection, path: &str, iface: &str, name: &str, value: glib::Variant, done: F) {
    let args = (iface, name, value).to_variant();
    call(conn, path, PROPS, "Set", Some(args), 10_000, done);
}

/// load everything: GetManagedObjects
pub fn load<F: FnOnce(Result<State, String>) + 'static>(conn: &gio::DBusConnection, done: F) {
    call(conn, "/", OBJECTS, "GetManagedObjects", None, 10_000, move |r| done(r.map(|v| parse_objects(&v.child_value(0)))));
}

/// a{oa{sa{sv}}} into the adapter (hci0, else the first) and the devices
pub fn parse_objects(objs: &glib::Variant) -> State {
    let mut st = State::default();
    for i in 0..objs.n_children() {
        let e = objs.child_value(i);
        let Some(path) = e.child_value(0).str().map(str::to_string) else { continue };
        st.add(&path, &e.child_value(1));
    }
    st
}

impl State {
    /// an object's interfaces (a{sa{sv}}): new, or more of them
    pub fn add(&mut self, path: &str, ifaces: &glib::Variant) {
        for j in 0..ifaces.n_children() {
            let ie = ifaces.child_value(j);
            let Some(name) = ie.child_value(0).str().map(str::to_string) else { continue };
            let props = ie.child_value(1);
            self.changed(path, &name, &props, &[]);
        }
    }

    /// PropertiesChanged, or the properties of an interface just added
    pub fn changed(&mut self, path: &str, iface: &str, props: &glib::Variant, invalidated: &[String]) {
        match iface {
            ADAPTER => {
                let mine = match &self.adapter {
                    Some(a) => a.path == path,
                    None => true,
                };
                // hci0 wins over another adapter seen first
                let take = mine || path.ends_with("/hci0");
                if take {
                    let a = self.adapter.get_or_insert_with(Adapter::default);
                    if a.path != path {
                        *a = Adapter { path: path.to_string(), ..Default::default() };
                    }
                    a.apply(props);
                }
            }
            DEVICE => {
                let d = self.devices.entry(path.to_string()).or_insert_with(|| Device { path: path.to_string(), ..Default::default() });
                d.apply(props);
                d.invalidate(invalidated);
            }
            BATTERY => {
                if let Some(d) = self.devices.get_mut(path) {
                    d.apply_battery(props);
                }
            }
            _ => {}
        }
    }

    /// InterfacesRemoved
    pub fn removed(&mut self, path: &str, ifaces: &[String]) {
        for i in ifaces {
            match i.as_str() {
                ADAPTER if self.adapter.as_ref().is_some_and(|a| a.path == path) => {
                    self.adapter = None;
                    self.devices.clear();
                }
                DEVICE => {
                    self.devices.remove(path);
                }
                BATTERY => {
                    if let Some(d) = self.devices.get_mut(path) {
                        d.battery = None;
                    }
                }
                _ => {}
            }
        }
    }

    /// the paired devices, connected first, then by name
    pub fn paired(&self) -> Vec<&Device> {
        let mut v: Vec<&Device> = self.devices.values().filter(|d| d.paired).collect();
        v.sort_by_key(|d| (!d.connected, d.label().to_lowercase()));
        v
    }

    /// the others, the strongest first (unheard ones last), then by name
    pub fn nearby(&self, unnamed: bool) -> Vec<&Device> {
        let mut v: Vec<&Device> = self.devices.values().filter(|d| !d.paired && (unnamed || d.named())).collect();
        v.sort_by_key(|d| (!d.named(), -(d.rssi.unwrap_or(-200) as i32), d.label().to_lowercase()));
        v
    }

    pub fn unnamed_count(&self) -> usize {
        self.devices.values().filter(|d| !d.paired && !d.named()).count()
    }
}

/// what bluetoothd says on the bus
pub enum Signal {
    Added(String, glib::Variant),
    Removed(String, Vec<String>),
    Changed(String, String, glib::Variant, Vec<String>),
}

/// follow bluetoothd's objects; each signal to f
pub fn subscribe<F: Fn(Signal) + 'static>(conn: &gio::DBusConnection, f: F) -> Vec<gio::SignalSubscriptionId> {
    let f = std::rc::Rc::new(f);
    let mut ids = Vec::new();
    let g = f.clone();
    ids.push(conn.signal_subscribe(Some(BLUEZ), Some(OBJECTS), Some("InterfacesAdded"), Some("/"), None, gio::DBusSignalFlags::NONE, move |_, _, _, _, _, p| {
        if let Some(path) = p.child_value(0).str() {
            g(Signal::Added(path.to_string(), p.child_value(1)));
        }
    }));
    let g = f.clone();
    ids.push(conn.signal_subscribe(Some(BLUEZ), Some(OBJECTS), Some("InterfacesRemoved"), Some("/"), None, gio::DBusSignalFlags::NONE, move |_, _, _, _, _, p| {
        if let Some(path) = p.child_value(0).str() {
            g(Signal::Removed(path.to_string(), p.child_value(1).get().unwrap_or_default()));
        }
    }));
    let g = f;
    ids.push(conn.signal_subscribe(Some(BLUEZ), Some(PROPS), Some("PropertiesChanged"), None, None, gio::DBusSignalFlags::NONE, move |_, _, path, _, _, p| {
        if let Some(iface) = p.child_value(0).str() {
            g(Signal::Changed(path.to_string(), iface.to_string(), p.child_value(1), p.child_value(2).get().unwrap_or_default()));
        }
    }));
    ids
}

// ---- the agent ----

/// what bluetoothd asks; each holds the call, answered once by the app
pub enum Ask {
    /// a legacy device's PIN (type it, or the device's printed one)
    PinCode(String),
    /// show this PIN: type it on the device (legacy keyboards)
    ShowPin(String, String),
    /// a six-digit passkey to type here (the device shows it)
    Passkey(String),
    /// show this passkey to type on the device; how many digits it has typed
    ShowPasskey(String, u32, u16),
    /// does the device show this passkey too
    Confirm(String, u32),
    /// pair with it (incoming, no code)
    Authorize(String),
    /// let it use a service
    Service(String, String),
    /// bluetoothd gave up on the question
    Cancel,
    /// bluetoothd dropped the agent
    Release,
}

/// export the agent on conn; each call to f with its invocation (to answer, or keep and answer
/// later). Calls from anyone but bluetoothd (owner() is its unique name) are refused.
pub fn export_agent<O: Fn() -> Option<String> + 'static, F: Fn(Ask, gio::DBusMethodInvocation) + 'static>(conn: &gio::DBusConnection, owner: O, f: F) -> Result<gio::RegistrationId, glib::Error> {
    let node = gio::DBusNodeInfo::for_xml(AGENT_XML)?;
    let iface = node.lookup_interface(AGENT).expect("agent interface");
    conn.register_object(AGENT_PATH, &iface)
        .method_call(move |_, sender, _, _, method, p, inv| {
            if sender.is_none() || sender.map(str::to_string) != owner() {
                inv.return_dbus_error(ERR_REJECTED, "not bluetoothd");
                return;
            }
            let o = |i: usize| p.child_value(i).str().unwrap_or("").to_string();
            let ask = match method {
                "Release" => Ask::Release,
                "Cancel" => Ask::Cancel,
                "RequestPinCode" => Ask::PinCode(o(0)),
                "DisplayPinCode" => Ask::ShowPin(o(0), o(1)),
                "RequestPasskey" => Ask::Passkey(o(0)),
                "DisplayPasskey" => Ask::ShowPasskey(o(0), p.child_value(1).get().unwrap_or(0), p.child_value(2).get().unwrap_or(0)),
                "RequestConfirmation" => Ask::Confirm(o(0), p.child_value(1).get().unwrap_or(0)),
                "RequestAuthorization" => Ask::Authorize(o(0)),
                "AuthorizeService" => Ask::Service(o(0), o(1)),
                _ => {
                    inv.return_dbus_error("org.freedesktop.DBus.Error.UnknownMethod", method);
                    return;
                }
            };
            f(ask, inv);
        })
        .build()
}

/// make it bluetoothd's agent, and the default one
pub fn register_agent(conn: &gio::DBusConnection) {
    let c = conn.clone();
    let args = (glib::variant::ObjectPath::try_from(AGENT_PATH.to_string()).unwrap(), CAPABILITY).to_variant();
    call(conn, "/org/bluez", AGENT_MANAGER, "RegisterAgent", Some(args), 10_000, move |r| {
        if let Err(e) = &r {
            eprintln!("titan-bluetooth: RegisterAgent: {e}");
        }
        let path = glib::variant::ObjectPath::try_from(AGENT_PATH.to_string()).unwrap();
        call(&c, "/org/bluez", AGENT_MANAGER, "RequestDefaultAgent", Some((path,).to_variant()), 10_000, |r| {
            if let Err(e) = r {
                eprintln!("titan-bluetooth: RequestDefaultAgent: {e}");
            }
        });
    });
}

/// a passkey as BlueZ shows them: six digits
pub fn passkey(p: u32) -> String {
    format!("{p:06}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn props(kv: &[(&str, glib::Variant)]) -> HashMap<String, glib::Variant> {
        kv.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
    }

    fn dict(kv: &[(&str, glib::Variant)]) -> glib::Variant {
        props(kv).to_variant()
    }

    #[test]
    fn device_props() {
        let mut d = Device::default();
        d.apply(&dict(&[
            ("Address", "AA:BB:CC:DD:EE:FF".to_variant()),
            ("Alias", "AA-BB-CC-DD-EE-FF".to_variant()),
            ("Paired", true.to_variant()),
            ("RSSI", (-61i16).to_variant()),
            ("Icon", "input-keyboard".to_variant()),
            ("UUIDs", vec!["00001124-0000-1000-8000-00805f9b34fb".to_string()].to_variant()),
        ]));
        assert!(d.paired);
        assert_eq!(d.rssi, Some(-61));
        assert_eq!(d.kind(), Kind::Keyboard);
        assert!(!d.named());
        assert_eq!(d.label(), "AA-BB-CC-DD-EE-FF");
        d.apply(&dict(&[("Name", "K380".to_variant()), ("Alias", "K380".to_variant())]));
        assert!(d.named());
        assert_eq!(d.label(), "K380");
        d.invalidate(&["RSSI".to_string()]);
        assert_eq!(d.rssi, None);
    }

    #[test]
    fn renamed_alias_wins() {
        let mut d = Device::default();
        d.apply(&dict(&[("Address", "11:22:33:44:55:66".to_variant()), ("Name", "WH-1000".to_variant()), ("Alias", "My cans".to_variant())]));
        assert_eq!(d.label(), "My cans");
    }

    #[test]
    fn objects_and_signals() {
        let adapter = props(&[("Address", "00:00:46:00:00:01".to_variant()), ("Powered", true.to_variant()), ("Alias", "titan".to_variant())]);
        let dev = props(&[("Address", "AA:BB:CC:DD:EE:FF".to_variant()), ("Name", "Buds".to_variant()), ("Icon", "audio-headset".to_variant())]);
        type Ifaces = HashMap<String, HashMap<String, glib::Variant>>;
        let a: Ifaces = [(ADAPTER.to_string(), adapter)].into();
        let d: Ifaces = [(DEVICE.to_string(), dev)].into();
        let objs: HashMap<glib::variant::ObjectPath, Ifaces> = [
            (glib::variant::ObjectPath::try_from("/org/bluez/hci0".to_string()).unwrap(), a),
            (glib::variant::ObjectPath::try_from("/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF".to_string()).unwrap(), d),
        ]
        .into();
        let v = objs.to_variant();
        assert_eq!(v.type_().as_str(), "a{oa{sa{sv}}}");
        let mut st = parse_objects(&v);
        let ad = st.adapter.clone().unwrap();
        assert!(ad.powered);
        assert_eq!(ad.alias, "titan");
        assert_eq!(st.devices.len(), 1);
        let p = "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF";
        assert_eq!(st.devices[p].kind(), Kind::Headphones);
        assert_eq!(st.nearby(false).len(), 1);
        st.changed(p, DEVICE, &dict(&[("Paired", true.to_variant()), ("Connected", true.to_variant())]), &[]);
        st.changed(p, BATTERY, &dict(&[("Percentage", 80u8.to_variant())]), &[]);
        assert_eq!(st.paired().len(), 1);
        assert_eq!(st.devices[p].battery, Some(80));
        st.removed(p, &[DEVICE.to_string()]);
        assert!(st.devices.is_empty());
        st.removed("/org/bluez/hci0", &[ADAPTER.to_string()]);
        assert!(st.adapter.is_none());
    }

    #[test]
    fn nearby_order() {
        let mut st = State::default();
        for (p, name, rssi) in [("/a", Some("Far"), -90i16), ("/b", Some("Near"), -40), ("/c", None, -30)] {
            let mut d = Device { path: p.into(), address: format!("00:00:00:00:00:0{}", p.len()), ..Default::default() };
            d.name = name.map(str::to_string);
            d.rssi = Some(rssi);
            st.devices.insert(p.into(), d);
        }
        let names: Vec<String> = st.nearby(false).iter().map(|d| d.label()).collect();
        assert_eq!(names, ["Near", "Far"]);
        assert_eq!(st.nearby(true).len(), 3);
        assert_eq!(st.unnamed_count(), 1);
    }

    #[test]
    fn words() {
        assert_eq!(Kind::of(None, Some(0x240404)), Kind::Speaker);
        assert_eq!(Kind::of(None, Some(0x000540)), Kind::Keyboard);
        assert_eq!(service_name("0000110b-0000-1000-8000-00805f9b34fb"), "audio");
        assert_eq!(passkey(4321), "004321");
        assert_eq!(nice_error("AuthenticationFailed", ""), "Pairing failed: the codes didn't match, or the device said no");
        assert!(nice_error("Failed", "br-connection-profile-unavailable").contains("PipeWire"));
    }
}
