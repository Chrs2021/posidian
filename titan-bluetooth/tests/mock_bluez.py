#!/usr/bin/python3
"""
mock_bluez.py: a stand-in for bluetoothd on a private bus, for titan-bluetooth's headless tests.

Owns org.bluez on $DBUS_SYSTEM_BUS_ADDRESS and exports what titan-bluetooth uses: the object
manager on /, AgentManager1 on /org/bluez, hci0's Adapter1, and Device1 (+ Battery1) objects,
with their properties (Get/Set/GetAll and PropertiesChanged through GDBus).

Two devices start paired. StartDiscovery adds the nearby ones a moment apart. Each nearby
device pairs a different way, through the registered agent, as bluetoothd would ask:
  K380 Keyboard  DisplayPasskey 004321, then "3 typed", then paired
  Pixel 9        RequestConfirmation 123456
  Old headset    RequestPinCode, must be 0000 (else AuthenticationFailed)
  Tag            just works
--incoming SECONDS: then RequestAuthorization for "Laptop" (an incoming pairing).
Every call and agent answer is logged to stdout.
"""
import sys

from gi.repository import Gio, GLib

ADAPTER = "/org/bluez/hci0"

XML = """<node>
<interface name="org.freedesktop.DBus.ObjectManager">
  <method name="GetManagedObjects"><arg type="a{oa{sa{sv}}}" direction="out"/></method>
  <signal name="InterfacesAdded"><arg type="o"/><arg type="a{sa{sv}}"/></signal>
  <signal name="InterfacesRemoved"><arg type="o"/><arg type="as"/></signal>
</interface>
<interface name="org.bluez.AgentManager1">
  <method name="RegisterAgent"><arg type="o" direction="in"/><arg type="s" direction="in"/></method>
  <method name="RequestDefaultAgent"><arg type="o" direction="in"/></method>
  <method name="UnregisterAgent"><arg type="o" direction="in"/></method>
</interface>
<interface name="org.bluez.Adapter1">
  <method name="StartDiscovery"/>
  <method name="StopDiscovery"/>
  <method name="RemoveDevice"><arg type="o" direction="in"/></method>
  <property name="Address" type="s" access="read"/>
  <property name="Alias" type="s" access="readwrite"/>
  <property name="Powered" type="b" access="readwrite"/>
  <property name="Discoverable" type="b" access="readwrite"/>
  <property name="DiscoverableTimeout" type="u" access="readwrite"/>
  <property name="Pairable" type="b" access="readwrite"/>
  <property name="Discovering" type="b" access="read"/>
</interface>
<interface name="org.bluez.Device1">
  <method name="Pair"/>
  <method name="CancelPairing"/>
  <method name="Connect"/>
  <method name="Disconnect"/>
  <property name="Address" type="s" access="read"/>
  <property name="AddressType" type="s" access="read"/>
  <property name="Name" type="s" access="read"/>
  <property name="Alias" type="s" access="readwrite"/>
  <property name="Icon" type="s" access="read"/>
  <property name="Paired" type="b" access="read"/>
  <property name="Trusted" type="b" access="readwrite"/>
  <property name="Blocked" type="b" access="readwrite"/>
  <property name="Connected" type="b" access="read"/>
  <property name="LegacyPairing" type="b" access="read"/>
  <property name="RSSI" type="n" access="read"/>
</interface>
<interface name="org.bluez.Battery1">
  <property name="Percentage" type="y" access="read"/>
</interface>
</node>"""

NODE = Gio.DBusNodeInfo.new_for_xml(XML)
IFACE = {i.name: i for i in NODE.interfaces}
TYPES = {i.name: {p.name: p.signature for p in i.properties} for i in NODE.interfaces}

# test addresses only (made up)
adapter = {"Address": "00:00:46:00:00:01", "Alias": "titan-test", "Powered": True, "Discoverable": False,
           "DiscoverableTimeout": 180, "Pairable": True, "Discovering": False}


def dev(addr, name, icon, paired=False, connected=False, rssi=None, mode="justworks", legacy=False, battery=None):
    d = {"Address": addr, "AddressType": "public", "Alias": name or addr.replace(":", "-"), "Icon": icon,
         "Paired": paired, "Trusted": paired, "Blocked": False, "Connected": connected, "LegacyPairing": legacy}
    if name:
        d["Name"] = name
    if rssi is not None:
        d["RSSI"] = rssi
    return {"props": d, "mode": mode, "battery": battery}


def path_of(addr):
    return ADAPTER + "/dev_" + addr.replace(":", "_")


devices = {}
for d in [dev("10:00:00:00:00:01", "Pocket Buds", "audio-headset", paired=True, connected=True, battery=80),
          dev("10:00:00:00:00:02", "Desk speaker", "audio-card", paired=True)]:
    devices[path_of(d["props"]["Address"])] = d

NEARBY = [dev("20:00:00:00:00:01", "K380 Keyboard", "input-keyboard", rssi=-55, mode="display"),
          dev("20:00:00:00:00:02", "Pixel 9", "phone", rssi=-70, mode="confirm"),
          dev("20:00:00:00:00:03", "Old headset", "audio-headset", rssi=-85, mode="pin", legacy=True),
          dev("20:00:00:00:00:04", "Tag", "", rssi=-62),
          dev("20:00:00:00:00:05", None, "", rssi=-50),
          dev("20:00:00:00:00:06", None, "", rssi=-90)]

agent = {}  # sender, path
regs = {}
conn = None


def log(*a):
    print("mock:", *a, flush=True)


def props_variant(iface, props):
    return {k: GLib.Variant(TYPES[iface][k], v) for k, v in props.items() if k in TYPES[iface]}


def ifaces_of(path):
    if path == ADAPTER:
        return {"org.bluez.Adapter1": props_variant("org.bluez.Adapter1", adapter)}
    d = devices[path]
    out = {"org.bluez.Device1": props_variant("org.bluez.Device1", d["props"])}
    if d["battery"] is not None:
        out["org.bluez.Battery1"] = {"Percentage": GLib.Variant("y", d["battery"])}
    return out


def changed(path, iface, **kv):
    store = adapter if path == ADAPTER else devices[path]["props"]
    store.update(kv)
    conn.emit_signal(None, path, "org.freedesktop.DBus.Properties", "PropertiesChanged",
                     GLib.Variant("(sa{sv}as)", (iface, props_variant(iface, kv), [])))


def get_prop(c, sender, path, iface, name):
    if iface == "org.bluez.Battery1":
        return GLib.Variant("y", devices[path]["battery"])
    store = adapter if path == ADAPTER else devices[path]["props"]
    if name not in store:
        return GLib.Variant(TYPES[iface][name], "" if TYPES[iface][name] == "s" else 0)
    return GLib.Variant(TYPES[iface][name], store[name])


def set_prop(c, sender, path, iface, name, value):
    log("set", path.rsplit("/", 1)[-1], name, value.unpack())
    changed(path, iface, **{name: value.unpack()})
    return True


def export(path):
    ids = []
    names = ["org.bluez.Adapter1"] if path == ADAPTER else ["org.bluez.Device1"]
    if path != ADAPTER and devices[path]["battery"] is not None:
        names.append("org.bluez.Battery1")
    for n in names:
        ids.append(conn.register_object(path, IFACE[n], on_call, get_prop, set_prop))
    regs[path] = ids


def add_device(d):
    p = path_of(d["props"]["Address"])
    devices[p] = d
    export(p)
    conn.emit_signal(None, "/", "org.freedesktop.DBus.ObjectManager", "InterfacesAdded",
                     GLib.Variant("(oa{sa{sv}})", (p, ifaces_of(p))))
    log("added", d["props"].get("Name", d["props"]["Address"]))


def remove_device(p):
    for i in regs.pop(p, []):
        conn.unregister_object(i)
    devices.pop(p, None)
    conn.emit_signal(None, "/", "org.freedesktop.DBus.ObjectManager", "InterfacesRemoved",
                     GLib.Variant("(oas)", (p, ["org.bluez.Device1"])))


def ask_agent(method, args, sig, done):
    """call the app's agent; done(reply or None, error text or None)"""
    if not agent:
        done(None, "no agent")
        return
    log("agent <-", method, args)

    def back(c, res):
        try:
            r = c.call_finish(res)
            log("agent ->", method, r.unpack())
            done(r.unpack(), None)
        except GLib.Error as e:
            log("agent ->", method, "error", e.message)
            done(None, e.message)
    conn.call(agent["sender"], agent["path"], "org.bluez.Agent1", method,
              GLib.Variant(sig, args) if sig else None, None, Gio.DBusCallFlags.NONE, 60000, None, back)


def paired(path, inv):
    changed(path, "org.bluez.Device1", Paired=True)
    inv.return_value(None)


def pair(path, inv):
    d = devices[path]
    mode = d["mode"]
    fail = lambda why: inv.return_dbus_error("org.bluez.Error.AuthenticationFailed", why)
    if mode == "confirm":
        ask_agent("RequestConfirmation", (path, 123456), "(ou)", lambda r, e: fail(e) if e else paired(path, inv))
    elif mode == "pin":
        ask_agent("RequestPinCode", (path,), "(o)",
                  lambda r, e: paired(path, inv) if r == ("0000",) else fail(e or "wrong PIN"))
    elif mode == "display":
        ask_agent("DisplayPasskey", (path, 4321, 0), "(ouq)", lambda r, e: None)
        GLib.timeout_add(1500, lambda: ask_agent("DisplayPasskey", (path, 4321, 3), "(ouq)", lambda r, e: None) and False)
        GLib.timeout_add(3000, lambda: paired(path, inv) and False)
    else:
        paired(path, inv)


def on_call(c, sender, path, iface, method, params, inv):
    log("call", path.rsplit("/", 1)[-1] or "/", method, params.unpack() if params else "")
    if method == "GetManagedObjects":
        objs = {ADAPTER: ifaces_of(ADAPTER)}
        objs.update({p: ifaces_of(p) for p in devices})
        inv.return_value(GLib.Variant("(a{oa{sa{sv}}})", (objs,)))
    elif method == "RegisterAgent":
        agent.update(sender=sender, path=params.unpack()[0])
        inv.return_value(None)
    elif method in ("RequestDefaultAgent", "UnregisterAgent"):
        inv.return_value(None)
    elif method == "StartDiscovery":
        changed(ADAPTER, "org.bluez.Adapter1", Discovering=True)
        inv.return_value(None)
        for i, d in enumerate(NEARBY):
            if path_of(d["props"]["Address"]) not in devices:
                GLib.timeout_add(400 + 300 * i, lambda d=d: add_device(d) and False)
    elif method == "StopDiscovery":
        changed(ADAPTER, "org.bluez.Adapter1", Discovering=False)
        inv.return_value(None)
    elif method == "RemoveDevice":
        remove_device(params.unpack()[0])
        inv.return_value(None)
    elif method == "Pair":
        pair(path, inv)
    elif method == "CancelPairing":
        inv.return_value(None)
    elif method == "Connect":
        GLib.timeout_add(500, lambda: (changed(path, "org.bluez.Device1", Connected=True), inv.return_value(None)) and False)
    elif method == "Disconnect":
        changed(path, "org.bluez.Device1", Connected=False)
        inv.return_value(None)
    else:
        inv.return_dbus_error("org.bluez.Error.NotSupported", method)


def incoming():
    d = dev("30:00:00:00:00:01", "Laptop", "computer", rssi=-60)
    add_device(d)
    p = path_of("30:00:00:00:00:01")
    ask_agent("RequestAuthorization", (p,), "(o)", lambda r, e: changed(p, "org.bluez.Device1", Paired=True) if not e else None)
    return False


def main():
    global conn
    conn = Gio.DBusConnection.new_for_address_sync(
        GLib.getenv("DBUS_SYSTEM_BUS_ADDRESS"),
        Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, None, None)
    conn.register_object("/", IFACE["org.freedesktop.DBus.ObjectManager"], on_call, None, None)
    conn.register_object("/org/bluez", IFACE["org.bluez.AgentManager1"], on_call, None, None)
    export(ADAPTER)
    for p in list(devices):
        export(p)
    conn.call_sync("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "RequestName",
                   GLib.Variant("(su)", ("org.bluez", 4)), None, Gio.DBusCallFlags.NONE, -1, None)
    log("owns org.bluez")
    if "--incoming" in sys.argv:
        GLib.timeout_add(int(float(sys.argv[sys.argv.index("--incoming") + 1]) * 1000), incoming)
    GLib.MainLoop().run()


if __name__ == "__main__":
    main()
