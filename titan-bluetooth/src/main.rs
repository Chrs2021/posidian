//! titan-bluetooth: Bluetooth for the Titan Pocket (GTK 4, titan-ui): switch it on and off,
//! be visible to nearby devices, scan for them, pair, connect, disconnect and forget.
//!
//! It drives BlueZ (bluetoothd, hci0 from titan-bt) over the system bus with gio's own D-Bus
//! (bluez.rs), and while it is open it is BlueZ's default pairing agent with the
//! KeyboardDisplay capability, so every pairing method works: it shows a passkey for a keyboard
//! to type (and how many digits it has typed), asks for a PIN for older devices, shows a
//! six-digit code to compare for phones and computers, and asks before an unknown device pairs
//! or uses a service. Paired devices are made trusted, so they reconnect without asking.
//!
//! Off and on are what quick settings' switch does: titan-bt and bluetooth stopped or started
//! (the controller is then powered). Visible lasts VISIBLE_S (BlueZ's DiscoverableTimeout);
//! a scan stops after SCAN_S, and while pairing the scan is stopped (one radio).
//!
//! The phone's name (what others see) and a paired device's are changed on their own page.
//!
//! Keys: S scan, V visible, Esc back (and No on a question), Return Yes (Save on the name page).

mod bluez;

use bluez::{Ask, Device, State};
use gtk::{gio, glib, pango, prelude::*};
use std::{
    cell::{Cell, RefCell},
    ffi::OsStr,
    rc::Rc,
    time::{Duration, Instant},
};
use titan_ui::{
    app, assets,
    check::WaterCheck,
    frame::{self, AppWindow},
    glass::GlassButton,
    paint, theme, water,
};

const CSS: &str = "
.devname { font-size: 22px; }
.detail { font-size: 16px; color: rgba(255, 255, 255, 0.78); }
.status { font-size: 18px; color: rgba(255, 255, 255, 0.85); }
.empty { font-size: 18px; color: rgba(255, 255, 255, 0.70); }
.bigname { font-size: 26px; font-weight: bold; }
.message { font-size: 19px; }
.error { color: #FF6B7A; }
.asktitle { font-size: 24px; font-weight: bold; }
.code { font-size: 54px; font-weight: bold; letter-spacing: 6px; }
entry.pin { min-height: 58px; font-size: 26px; }
list row { min-height: 76px; padding: 0 14px; }
";

/// how long a scan runs, s
const SCAN_S: u64 = 40;
/// how long the phone stays visible, s
const VISIBLE_S: u32 = 180;
/// Pair can wait on the user at both ends
const PAIR_TIMEOUT_MS: i32 = 120_000;
const CONNECT_TIMEOUT_MS: i32 = 30_000;
/// a pencil, 24 units
const ICON_EDIT: &str = "M4 20h4L19 9l-4-4L4 16v4M14 6l4 4";
/// the longest name the page takes (BlueZ allows 248 bytes; others show far less)
const NAME_MAX: i32 = 40;

/// a question from bluetoothd waiting for the user: what it was, and its call
struct Pending {
    ask: Ask,
    inv: gio::DBusMethodInvocation,
}

struct Bt {
    win: AppWindow,
    conn: gio::DBusConnection,
    /// bluetoothd's unique name while it runs
    owner: RefCell<Option<String>>,
    st: RefCell<State>,
    stack: gtk::Stack,
    scan_btn: GlassButton,
    // the list page
    power: WaterCheck,
    visible: WaterCheck,
    status: gtk::Label,
    lists: gtk::Box,
    paired: gtk::ListBox,
    paired_empty: gtk::Label,
    nearby: gtk::ListBox,
    nearby_note: gtk::Label,
    unnamed: WaterCheck,
    // the device page
    dev: RefCell<Option<String>>,
    dev_icon: Rc<Cell<&'static str>>,
    dev_icon_area: gtk::DrawingArea,
    dev_name: gtk::Label,
    dev_detail: gtk::Label,
    dev_trust: WaterCheck,
    dev_msg: gtk::Label,
    btn_pair: GlassButton,
    btn_connect: GlassButton,
    btn_disconnect: GlassButton,
    btn_forget: GlassButton,
    /// a device with a call in flight: its path, and whether it is pairing
    busy: RefCell<Option<(String, bool)>>,
    // the question page
    pending: RefCell<Option<Pending>>,
    /// the page a question came over
    ask_back: RefCell<String>,
    ask_title: gtk::Label,
    ask_detail: gtk::Label,
    ask_code: gtk::Label,
    ask_entry: gtk::Entry,
    ask_no: GlassButton,
    ask_yes: GlassButton,
    /// a passkey or PIN shown for the device to type (no answer due): its device
    showing: RefCell<Option<String>>,
    // the name page: this phone's name (what others see) or a paired device's
    name_btn: GlassButton,
    dev_rename: GlassButton,
    /// whose name is being changed: a device's path, or None for this phone
    name_dev: RefCell<Option<String>>,
    name_title: gtk::Label,
    name_note: gtk::Label,
    name_entry: gtk::Entry,
    name_save: GlassButton,
    name_cancel: GlassButton,
    // state
    switching: Cell<bool>,
    want_power: Cell<bool>,
    visible_until: Cell<Option<Instant>>,
    scan_stop: RefCell<Option<glib::SourceId>>,
    refresh_queued: Cell<bool>,
    /// the visible countdown runs
    ticking: Cell<bool>,
}

fn label(text: &str, css: &[&str], xalign: f32) -> gtk::Label {
    theme::label(text, css, xalign)
}

fn wrapped(text: &str, css: &[&str]) -> gtk::Label {
    let l = label(text, css, 0.0);
    l.set_wrap(true);
    l.set_wrap_mode(pango::WrapMode::WordChar);
    l
}

/// a 24-unit stroke icon drawn white; icon() is read at each draw
fn icon_area(size: i32, icon: Rc<Cell<&'static str>>) -> gtk::DrawingArea {
    let a = gtk::DrawingArea::new();
    a.set_content_width(size);
    a.set_content_height(size);
    a.set_valign(gtk::Align::Center);
    a.set_draw_func(move |_, cr, w, h| {
        cr.scale(w as f64 / 24.0, h as f64 / 24.0);
        paint::svg_path(cr, icon.get());
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.92);
        cr.set_line_width(1.8);
        cr.set_line_cap(gtk::cairo::LineCap::Round);
        cr.set_line_join(gtk::cairo::LineJoin::Round);
        let _ = cr.stroke();
    });
    a
}

fn clear(lb: &gtk::ListBox) {
    while let Some(c) = lb.first_child() {
        lb.remove(&c);
    }
}

fn signal_words(rssi: Option<i16>) -> &'static str {
    match rssi {
        Some(r) if r >= -60 => "strong signal",
        Some(r) if r >= -78 => "good signal",
        Some(_) => "weak signal",
        None => "not heard lately",
    }
}

/// a device's line under its name in a list
fn row_detail(d: &Device) -> String {
    let mut parts: Vec<String> = Vec::new();
    if d.paired {
        parts.push(if d.connected { "Connected".into() } else { "Not connected".into() });
    }
    parts.push(d.kind().word().into());
    if let Some(b) = d.battery {
        parts.push(format!("battery {b} %"));
    }
    if !d.paired {
        parts.push(signal_words(d.rssi).into());
    }
    if d.blocked {
        parts.push("blocked".into());
    }
    parts.join("  ·  ")
}

fn op_path(p: &str) -> glib::Variant {
    (glib::variant::ObjectPath::try_from(p.to_string()).expect("object path"),).to_variant()
}

impl Bt {
    fn new(app: &gtk::Application, conn: gio::DBusConnection) -> Rc<Bt> {
        let win = AppWindow::new(app, "Bluetooth", Some(" "), None);
        theme::add_css(&WidgetExt::display(&win), CSS);
        let scan_btn = GlassButton::new(Some("Scan")).with_icon(assets::icon("refresh")).with_height(46).with_text_size(17);
        win.header().add_action(&scan_btn);

        // the list page: the switches, then the paired devices and the ones nearby
        let page = gtk::Box::new(gtk::Orientation::Vertical, 12);
        page.set_margin_bottom(16);
        let (p, inner) = water::panel((4, 8, 10, 8), 0);
        let power = WaterCheck::new("Bluetooth", "", false);
        let visible = WaterCheck::new("Visible to nearby devices", "for 3 minutes, so they can find this phone", false);
        let status = wrapped("", &["status"]);
        status.set_margin_start(10);
        status.set_margin_top(4);
        let name_btn = GlassButton::new(Some("Change this phone's name")).with_icon(ICON_EDIT).with_height(54).with_text_size(18);
        name_btn.set_margin_top(8);
        inner.append(&power);
        inner.append(&visible);
        inner.append(&status);
        inner.append(&name_btn);
        page.append(&p);

        let lists = gtk::Box::new(gtk::Orientation::Vertical, 10);
        lists.append(&frame::section("Paired devices"));
        let (p, inner) = water::panel((4, 0, 4, 0), 0);
        let paired = gtk::ListBox::new();
        paired.set_selection_mode(gtk::SelectionMode::None);
        paired.set_activate_on_single_click(true);
        let paired_empty = label("No paired devices yet", &["empty"], 0.0);
        paired_empty.set_margin_start(16);
        paired_empty.set_margin_top(14);
        paired_empty.set_margin_bottom(14);
        inner.append(&paired);
        inner.append(&paired_empty);
        lists.append(&p);
        lists.append(&frame::section("Nearby"));
        let (p, inner) = water::panel((4, 0, 4, 0), 0);
        let nearby = gtk::ListBox::new();
        nearby.set_selection_mode(gtk::SelectionMode::None);
        nearby.set_activate_on_single_click(true);
        let nearby_note = wrapped("", &["empty"]);
        nearby_note.set_margin_start(16);
        nearby_note.set_margin_end(16);
        nearby_note.set_margin_top(14);
        nearby_note.set_margin_bottom(6);
        let unnamed = WaterCheck::new("Show devices without a name", "beacons, trackers, others' gadgets", false);
        unnamed.set_margin_start(8);
        unnamed.set_margin_end(8);
        inner.append(&nearby);
        inner.append(&nearby_note);
        inner.append(&unnamed);
        lists.append(&p);
        page.append(&lists);
        let list_page = frame::scroll(&page, water::ACCENT);

        // the device page
        let dpage = gtk::Box::new(gtk::Orientation::Vertical, 12);
        dpage.set_margin_bottom(16);
        let (p, inner) = water::panel((14, 18, 14, 18), 10);
        let top = gtk::Box::new(gtk::Orientation::Horizontal, 16);
        let dev_icon = Rc::new(Cell::new(bluez::ICON_BT));
        let dev_icon_area = icon_area(48, dev_icon.clone());
        let names = gtk::Box::new(gtk::Orientation::Vertical, 2);
        names.set_hexpand(true);
        let dev_name = label("", &["bigname"], 0.0);
        dev_name.set_ellipsize(pango::EllipsizeMode::End);
        let dev_detail = wrapped("", &["detail"]);
        names.append(&dev_name);
        names.append(&dev_detail);
        top.append(&dev_icon_area);
        top.append(&names);
        inner.append(&top);
        let dev_trust = WaterCheck::new("Trusted", "connects and uses its services without asking", false);
        inner.append(&dev_trust);
        dpage.append(&p);
        let dev_msg = wrapped("", &["message"]);
        dev_msg.set_margin_start(6);
        dpage.append(&dev_msg);
        let btn_pair = GlassButton::new(Some("Pair")).with_icon(bluez::ICON_BT).with_height(62).with_text_size(20).with_kind("suggested");
        let btn_connect = GlassButton::new(Some("Connect")).with_icon(assets::icon("forward")).with_height(62).with_text_size(20).with_kind("suggested");
        let btn_disconnect = GlassButton::new(Some("Disconnect")).with_icon(assets::icon("close")).with_height(62).with_text_size(20);
        let dev_rename = GlassButton::new(Some("Rename")).with_icon(ICON_EDIT).with_height(62).with_text_size(20);
        let btn_forget = GlassButton::new(Some("Forget this device")).with_icon(assets::icon("trash")).with_height(62).with_text_size(20).with_kind("destructive");
        for b in [&btn_pair, &btn_connect, &btn_disconnect, &dev_rename, &btn_forget] {
            dpage.append(b);
        }
        let dev_page = frame::scroll(&dpage, water::ACCENT);

        // the question page: what bluetoothd asks while pairing
        let qpage = gtk::Box::new(gtk::Orientation::Vertical, 12);
        qpage.set_margin_bottom(16);
        let (p, inner) = water::panel((16, 18, 16, 18), 12);
        let ask_title = wrapped("", &["asktitle"]);
        let ask_detail = wrapped("", &["message"]);
        let ask_code = label("", &["code"], 0.5);
        let ask_entry = gtk::Entry::new();
        ask_entry.add_css_class("pin");
        ask_entry.set_max_length(16);
        inner.append(&ask_title);
        inner.append(&ask_detail);
        inner.append(&ask_code);
        inner.append(&ask_entry);
        qpage.append(&p);
        let spacer = gtk::Box::new(gtk::Orientation::Vertical, 0);
        spacer.set_vexpand(true);
        qpage.append(&spacer);
        // full width, one above the other: side by side, the right-hand vial wasn't drawn
        // (headless, llvmpipe; a titan-ui question)
        let ask_yes = GlassButton::new(Some("Pair")).with_icon(assets::icon("check")).with_height(62).with_text_size(20).with_kind("suggested");
        let ask_no = GlassButton::new(Some("Cancel")).with_height(62).with_text_size(20);
        qpage.append(&ask_yes);
        qpage.append(&ask_no);

        // the name page
        let npage = gtk::Box::new(gtk::Orientation::Vertical, 12);
        npage.set_margin_bottom(16);
        let (p, inner) = water::panel((16, 18, 16, 18), 12);
        let name_title = wrapped("", &["asktitle"]);
        let name_note = wrapped("", &["message"]);
        let name_entry = gtk::Entry::new();
        name_entry.add_css_class("pin");
        name_entry.set_max_length(NAME_MAX);
        inner.append(&name_title);
        inner.append(&name_entry);
        inner.append(&name_note);
        npage.append(&p);
        let name_save = GlassButton::new(Some("Save")).with_icon(assets::icon("check")).with_height(62).with_text_size(20).with_kind("suggested");
        let name_cancel = GlassButton::new(Some("Cancel")).with_height(62).with_text_size(20);
        npage.append(&name_save);
        npage.append(&name_cancel);

        let stack = gtk::Stack::new();
        stack.set_transition_type(gtk::StackTransitionType::SlideLeftRight);
        stack.set_vexpand(true);
        stack.add_named(&list_page, Some("main"));
        stack.add_named(&dev_page, Some("device"));
        stack.add_named(&qpage, Some("ask"));
        stack.add_named(&frame::scroll(&npage, water::ACCENT), Some("name"));
        win.body().append(&stack);

        let bt = Rc::new(Bt {
            win,
            conn,
            owner: RefCell::new(None),
            st: RefCell::new(State::default()),
            stack,
            scan_btn,
            power,
            visible,
            status,
            lists,
            paired,
            paired_empty,
            nearby,
            nearby_note,
            unnamed,
            dev: RefCell::new(None),
            dev_icon,
            dev_icon_area,
            dev_name,
            dev_detail,
            dev_trust,
            dev_msg,
            btn_pair,
            btn_connect,
            btn_disconnect,
            btn_forget,
            busy: RefCell::new(None),
            pending: RefCell::new(None),
            ask_back: RefCell::new("main".into()),
            ask_title,
            ask_detail,
            ask_code,
            ask_entry,
            ask_no,
            ask_yes,
            showing: RefCell::new(None),
            name_btn,
            dev_rename,
            name_dev: RefCell::new(None),
            name_title,
            name_note,
            name_entry,
            name_save,
            name_cancel,
            switching: Cell::new(false),
            want_power: Cell::new(false),
            visible_until: Cell::new(None),
            scan_stop: RefCell::new(None),
            refresh_queued: Cell::new(false),
            ticking: Cell::new(false),
        });
        bt.wire();
        bt.start_bus();
        bt.refresh();
        bt
    }

    /// the widgets' signals; every closure holds the app weakly (the window holds it)
    fn wire(self: &Rc<Self>) {
        // a closure holding the app weakly: weak!(this, bt, |args| body with bt)
        macro_rules! weak {
            ($this:expr, $bt:ident, |$($a:pat_param),*| $body:expr) => {{
                let w = Rc::downgrade($this);
                move |$($a),*| {
                    if let Some($bt) = w.upgrade() {
                        $body;
                    }
                }
            }};
        }
        self.scan_btn.connect_clicked(weak!(self, bt, |_| bt.toggle_scan()));
        self.power.connect_toggled(weak!(self, bt, |_, on| bt.set_power(on)));
        self.visible.connect_toggled(weak!(self, bt, |_, on| bt.set_visible(on)));
        self.unnamed.connect_toggled(weak!(self, bt, |_, _| bt.refresh()));
        self.paired.connect_row_activated(weak!(self, bt, |_, row| bt.open_device(&row.widget_name(), false)));
        self.nearby.connect_row_activated(weak!(self, bt, |_, row| bt.open_device(&row.widget_name(), true)));
        self.dev_trust.connect_toggled(weak!(self, bt, |_, on| bt.set_trusted(on)));
        self.btn_pair.connect_clicked(weak!(self, bt, |_| bt.pair_or_cancel()));
        self.btn_connect.connect_clicked(weak!(self, bt, |_| {
            if let Some(p) = bt.dev.borrow().clone() {
                bt.connect_device(&p);
            }
        }));
        self.btn_disconnect.connect_clicked(weak!(self, bt, |_| bt.disconnect()));
        self.btn_forget.connect_clicked(weak!(self, bt, |_| bt.forget()));
        self.ask_yes.connect_clicked(weak!(self, bt, |_| bt.answer(true)));
        self.ask_no.connect_clicked(weak!(self, bt, |_| bt.answer(false)));
        self.ask_entry.connect_activate(weak!(self, bt, |_| bt.answer(true)));
        self.name_btn.connect_clicked(weak!(self, bt, |_| bt.open_name(None)));
        self.dev_rename.connect_clicked(weak!(self, bt, |_| {
            let d = bt.dev.borrow().clone();
            if d.is_some() {
                bt.open_name(d);
            }
        }));
        self.name_save.connect_clicked(weak!(self, bt, |_| bt.save_name()));
        self.name_entry.connect_activate(weak!(self, bt, |_| bt.save_name()));
        self.name_cancel.connect_clicked(weak!(self, bt, |_| bt.close_name()));
        self.win.header().set_on_back(weak!(self, bt, | | bt.back()));

        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed({
            let w = Rc::downgrade(self);
            move |_, keyval, _, _| {
                let Some(bt) = w.upgrade() else { return glib::Propagation::Proceed };
                if bt.page() != "main" {
                    return glib::Propagation::Proceed;
                }
                match keyval.to_unicode().map(|c| c.to_ascii_lowercase()) {
                    Some('s') => bt.toggle_scan(),
                    Some('v') if bt.powered() => bt.visible.toggle(),
                    _ => return glib::Propagation::Proceed,
                }
                glib::Propagation::Stop
            }
        });
        self.win.add_controller(keys);

    }

    /// the visible countdown: a tick a second while the phone is visible, none otherwise (an
    /// idle app must not wake the CPU)
    fn count_down(self: &Rc<Self>) {
        if self.visible_until.get().is_none() || self.ticking.replace(true) {
            return;
        }
        let w = Rc::downgrade(self);
        glib::timeout_add_seconds_local(1, move || {
            let Some(bt) = w.upgrade() else { return glib::ControlFlow::Break };
            if bt.visible_until.get().is_none() {
                bt.ticking.set(false);
                return glib::ControlFlow::Break;
            }
            bt.show_status();
            glib::ControlFlow::Continue
        });
    }

    // ---- the bus ----

    fn start_bus(self: &Rc<Self>) {
        let w = Rc::downgrade(self);
        let owner = move || w.upgrade().and_then(|bt| bt.owner.borrow().clone());
        let w = Rc::downgrade(self);
        if let Err(e) = bluez::export_agent(&self.conn, owner, move |ask, inv| match w.upgrade() {
            Some(bt) => bt.on_ask(ask, inv),
            None => inv.return_dbus_error(bluez::ERR_REJECTED, "closing"),
        }) {
            eprintln!("titan-bluetooth: agent: {e}");
        }
        let w = Rc::downgrade(self);
        // the subscriptions last as long as the connection: the app's life
        let _ = bluez::subscribe(&self.conn, move |sig| {
            if let Some(bt) = w.upgrade() {
                bt.on_signal(sig);
            }
        });
        let w = Rc::downgrade(self);
        let v = Rc::downgrade(self);
        let id = gio::bus_watch_name_on_connection(
            &self.conn,
            bluez::BLUEZ,
            gio::BusNameWatcherFlags::NONE,
            move |_, _, owner| {
                if let Some(bt) = w.upgrade() {
                    bt.owner.replace(Some(owner.to_string()));
                    bt.reload();
                    bluez::register_agent(&bt.conn);
                }
            },
            move |_, _| {
                if let Some(bt) = v.upgrade() {
                    bt.owner.replace(None);
                    bt.st.replace(State::default());
                    bt.drop_question();
                    bt.busy.replace(None);
                    bt.refresh();
                }
            },
        );
        std::mem::forget(id); // watched for the app's life
    }

    fn reload(self: &Rc<Self>) {
        let w = Rc::downgrade(self);
        bluez::load(&self.conn, move |r| {
            let Some(bt) = w.upgrade() else { return };
            match r {
                Ok(st) => {
                    bt.st.replace(st);
                    bt.adapter_appeared();
                }
                Err(e) => eprintln!("titan-bluetooth: GetManagedObjects: {e}"),
            }
            bt.refresh();
        });
    }

    fn on_signal(self: &Rc<Self>, sig: bluez::Signal) {
        let adapter_news = match &sig {
            bluez::Signal::Added(..) => true,
            bluez::Signal::Changed(_, iface, _, _) => iface == bluez::ADAPTER,
            bluez::Signal::Removed(..) => false,
        };
        {
            let mut st = self.st.borrow_mut();
            match &sig {
                bluez::Signal::Added(p, ifaces) => st.add(p, ifaces),
                bluez::Signal::Removed(p, ifaces) => st.removed(p, ifaces),
                bluez::Signal::Changed(p, iface, props, inval) => st.changed(p, iface, props, inval),
            }
        }
        if adapter_news {
            self.adapter_appeared();
        }
        self.refresh_soon();
    }

    /// the adapter is there: power it if the user switched Bluetooth on, and keep the visible
    /// countdown in step with BlueZ's
    fn adapter_appeared(self: &Rc<Self>) {
        let Some(a) = self.st.borrow().adapter.clone() else { return };
        if self.want_power.get() && !a.powered {
            self.want_power.set(false);
            bluez::set(&self.conn, &a.path, bluez::ADAPTER, "Powered", true.to_variant(), |r| {
                if let Err(e) = r {
                    eprintln!("titan-bluetooth: power on: {e}");
                }
            });
        } else if a.powered {
            self.want_power.set(false);
        }
        if !a.discoverable {
            self.visible_until.set(None);
        } else if self.visible_until.get().is_none() && a.discoverable_timeout > 0 {
            // made visible elsewhere: count from now (a little long at worst)
            self.visible_until.set(Some(Instant::now() + Duration::from_secs(a.discoverable_timeout as u64)));
            self.count_down();
        }
    }

    fn adapter_path(&self) -> Option<String> {
        self.st.borrow().adapter.as_ref().map(|a| a.path.clone())
    }

    fn powered(&self) -> bool {
        self.st.borrow().adapter.as_ref().is_some_and(|a| a.powered)
    }

    // ---- the switches ----

    /// on: start titan-bt and bluetoothd (quick settings' way) and power the controller; off:
    /// stop them, which switches the controller off
    fn set_power(self: &Rc<Self>, on: bool) {
        if on {
            self.want_power.set(true);
            if self.adapter_path().is_some() {
                self.adapter_appeared();
            }
            self.systemctl(&["start", "titan-bt", "bluetooth"]);
        } else {
            self.want_power.set(false);
            self.stop_scan_timer();
            self.systemctl(&["stop", "bluetooth", "titan-bt"]);
        }
        self.refresh();
    }

    fn systemctl(self: &Rc<Self>, args: &[&str]) {
        let mut argv: Vec<&OsStr> = vec![OsStr::new("systemctl")];
        argv.extend(args.iter().map(OsStr::new));
        self.switching.set(true);
        match gio::Subprocess::newv(&argv, gio::SubprocessFlags::STDOUT_SILENCE | gio::SubprocessFlags::STDERR_SILENCE) {
            Ok(p) => {
                let w = Rc::downgrade(self);
                let what = args.join(" ");
                p.wait_check_async(None::<&gio::Cancellable>, move |r| {
                    let Some(bt) = w.upgrade() else { return };
                    bt.switching.set(false);
                    if let Err(e) = r {
                        eprintln!("titan-bluetooth: systemctl {what}: {e}");
                        bt.status.set_text(&format!("systemctl {what} failed"));
                    }
                    bt.refresh();
                });
            }
            Err(e) => {
                self.switching.set(false);
                eprintln!("titan-bluetooth: systemctl: {e}");
            }
        }
    }

    fn set_visible(self: &Rc<Self>, on: bool) {
        let Some(a) = self.adapter_path() else {
            self.visible.set_active(false);
            return;
        };
        let report = |what: &'static str| {
            move |r: Result<glib::Variant, String>| {
                if let Err(e) = r {
                    eprintln!("titan-bluetooth: {what}: {e}");
                }
            }
        };
        if on {
            self.visible_until.set(Some(Instant::now() + Duration::from_secs(VISIBLE_S as u64)));
            self.count_down();
            bluez::set(&self.conn, &a, bluez::ADAPTER, "DiscoverableTimeout", VISIBLE_S.to_variant(), report("DiscoverableTimeout"));
            bluez::set(&self.conn, &a, bluez::ADAPTER, "Pairable", true.to_variant(), report("Pairable"));
            bluez::set(&self.conn, &a, bluez::ADAPTER, "Discoverable", true.to_variant(), report("Discoverable"));
        } else {
            self.visible_until.set(None);
            bluez::set(&self.conn, &a, bluez::ADAPTER, "Discoverable", false.to_variant(), report("Discoverable"));
        }
        self.show_status();
    }

    fn toggle_scan(self: &Rc<Self>) {
        let Some(a) = self.st.borrow().adapter.clone() else { return };
        if !a.powered {
            return;
        }
        if a.discovering {
            self.stop_scan();
        } else {
            let w = Rc::downgrade(self);
            bluez::call(&self.conn, &a.path, bluez::ADAPTER, "StartDiscovery", None, 10_000, move |r| {
                let Some(bt) = w.upgrade() else { return };
                if let Err(e) = r {
                    bt.status.set_text(&format!("Couldn't scan: {e}"));
                }
            });
            self.stop_scan_timer();
            let w = Rc::downgrade(self);
            let id = glib::timeout_add_local_once(Duration::from_secs(SCAN_S), move || {
                if let Some(bt) = w.upgrade() {
                    bt.scan_stop.replace(None);
                    bt.stop_scan();
                }
            });
            self.scan_stop.replace(Some(id));
        }
    }

    fn stop_scan_timer(&self) {
        if let Some(id) = self.scan_stop.take() {
            id.remove();
        }
    }

    fn stop_scan(self: &Rc<Self>) {
        self.stop_scan_timer();
        let Some(a) = self.st.borrow().adapter.clone() else { return };
        if a.discovering {
            // "No discovery started" when another client started it: nothing to do
            bluez::call(&self.conn, &a.path, bluez::ADAPTER, "StopDiscovery", None, 10_000, |_| {});
        }
    }

    // ---- showing it ----

    fn page(&self) -> String {
        self.stack.visible_child_name().map(|s| s.to_string()).unwrap_or_default()
    }

    fn refresh_soon(self: &Rc<Self>) {
        if self.refresh_queued.replace(true) {
            return;
        }
        let w = Rc::downgrade(self);
        glib::timeout_add_local_once(Duration::from_millis(250), move || {
            if let Some(bt) = w.upgrade() {
                bt.refresh_queued.set(false);
                bt.refresh();
            }
        });
    }

    fn status_text(&self) -> (String, String) {
        let st = self.st.borrow();
        if self.owner.borrow().is_none() {
            return if self.switching.get() || self.want_power.get() {
                ("Turning Bluetooth on…".into(), "Starting".into())
            } else {
                ("Bluetooth is off".into(), "Off".into())
            };
        }
        let Some(a) = &st.adapter else {
            return ("Waiting for the Bluetooth controller…".into(), "Starting".into());
        };
        if !a.powered {
            return if self.want_power.get() { ("Turning Bluetooth on…".into(), "Starting".into()) } else { ("Bluetooth is off".into(), "Off".into()) };
        }
        let mut s = format!("On as “{}”", a.alias);
        if a.discoverable {
            match self.visible_until.get() {
                Some(t) if a.discoverable_timeout > 0 => {
                    let left = t.saturating_duration_since(Instant::now()).as_secs();
                    s.push_str(&format!("  ·  visible for {}:{:02}", left / 60, left % 60));
                }
                _ => s.push_str("  ·  visible"),
            }
        }
        let sub = if a.discovering {
            "Searching…".to_string()
        } else {
            let n = st.devices.values().filter(|d| d.connected).count();
            match n {
                0 => "On".into(),
                1 => "1 connected".into(),
                n => format!("{n} connected"),
            }
        };
        (s, sub)
    }

    fn show_status(&self) {
        let (s, sub) = self.status_text();
        self.status.set_text(&s);
        if self.page() == "main" {
            self.win.header().set_subtitle(Some(&sub));
        }
    }

    fn refresh(self: &Rc<Self>) {
        let (on, discovering, discoverable) = {
            let st = self.st.borrow();
            let a = st.adapter.as_ref();
            (a.is_some_and(|a| a.powered), a.is_some_and(|a| a.discovering), a.is_some_and(|a| a.discoverable))
        };
        // the switch shows what the user asked while it's on its way
        self.power.set_active(on || self.want_power.get());
        self.visible.set_active(discoverable);
        self.visible.set_sensitive(on);
        self.scan_btn.set_sensitive(on);
        self.scan_btn.set_label(Some(if discovering { "Stop" } else { "Scan" }));
        self.scan_btn.set_visible(self.page() == "main");
        self.scan_btn.queue_draw(); // the glass draws itself: a sensitivity change needs a redraw
        // the name can change while the controller is there, powered or not
        self.name_btn.set_visible(self.adapter_path().is_some());
        self.lists.set_visible(on);
        self.show_status();
        self.fill_lists(discovering);
        if self.page() == "device" {
            self.fill_device();
        }
    }

    fn fill_lists(&self, discovering: bool) {
        let st = self.st.borrow();
        clear(&self.paired);
        let paired = st.paired();
        for d in &paired {
            self.paired.append(&self.row(d));
        }
        self.paired_empty.set_visible(paired.is_empty());
        clear(&self.nearby);
        let unnamed = self.unnamed.is_active();
        let near = st.nearby(unnamed);
        for d in &near {
            self.nearby.append(&self.row(d));
        }
        let hidden = if unnamed { 0 } else { st.unnamed_count() };
        let note = match (near.is_empty(), discovering) {
            (true, true) => "Searching… Put the device in pairing mode: often a long press on its power or Bluetooth button.".to_string(),
            (true, false) => "Tap Scan to look for devices.".to_string(),
            (false, true) => "Searching…".to_string(),
            (false, false) => "Tap a device to pair with it.".to_string(),
        };
        let note = match hidden {
            0 => note,
            1 => format!("{note} One more has no name."),
            n => format!("{note} {n} more have no name."),
        };
        self.nearby_note.set_text(&note);
        self.nearby.set_visible(!near.is_empty());
    }

    fn row(&self, d: &Device) -> gtk::ListBoxRow {
        let r = gtk::ListBoxRow::new();
        r.set_widget_name(&d.path);
        let hb = gtk::Box::new(gtk::Orientation::Horizontal, 14);
        hb.append(&icon_area(34, Rc::new(Cell::new(d.kind().icon()))));
        let vb = gtk::Box::new(gtk::Orientation::Vertical, 0);
        vb.set_valign(gtk::Align::Center);
        vb.set_hexpand(true);
        let name = label(&d.label(), &["devname"], 0.0);
        name.set_ellipsize(pango::EllipsizeMode::End);
        vb.append(&name);
        let mut detail = row_detail(d);
        if let Some((p, pairing)) = self.busy.borrow().as_ref()
            && *p == d.path
        {
            detail = if *pairing { "Pairing…".into() } else { "Working…".into() };
        }
        vb.append(&label(&detail, &["detail"], 0.0));
        hb.append(&vb);
        r.set_child(Some(&hb));
        r
    }

    // ---- the device page ----

    fn device(&self) -> Option<Device> {
        let p = self.dev.borrow().clone()?;
        self.st.borrow().devices.get(&p).cloned()
    }

    fn open_device(self: &Rc<Self>, path: &str, pair: bool) {
        self.dev.replace(Some(path.to_string()));
        self.dev_msg.set_text("");
        self.dev_msg.remove_css_class("error");
        self.stack.set_visible_child_name("device");
        self.scan_btn.set_visible(false);
        self.fill_device();
        if pair {
            self.pair();
        }
    }

    fn fill_device(self: &Rc<Self>) {
        let Some(d) = self.device() else {
            // it went (forgotten, or out of range after a scan)
            if self.page() == "device" && self.busy.borrow().is_none() {
                self.show_main();
            }
            return;
        };
        let k = d.kind();
        self.dev_icon.set(k.icon());
        self.dev_icon_area.queue_draw();
        self.dev_name.set_text(&d.label());
        let mut lines = vec![row_detail(&d)];
        let random = if d.address_type == "random" { " (random)" } else { "" };
        lines.push(format!("{}{random}", d.address));
        if let Some(r) = d.rssi {
            lines.push(format!("{} dBm", r));
        }
        self.dev_detail.set_text(&lines.join("\n"));
        self.win.header().set_title(&d.label());
        self.win.header().set_subtitle(Some(k.word()));
        let busy = self.busy.borrow().clone();
        let mine = busy.as_ref().is_some_and(|(p, _)| *p == d.path);
        let pairing = mine && busy.as_ref().is_some_and(|b| b.1);
        self.dev_trust.set_visible(d.paired);
        self.dev_trust.set_active(d.trusted);
        self.btn_pair.set_visible(!d.paired || pairing);
        self.btn_pair.set_label(Some(if pairing { "Cancel pairing" } else { "Pair" }));
        self.btn_pair.set_kind(if pairing { "" } else { "suggested" });
        self.btn_pair.set_sensitive(!mine || pairing);
        self.btn_connect.set_visible(d.paired && !d.connected);
        self.btn_connect.set_sensitive(!mine);
        self.btn_disconnect.set_visible(d.connected);
        self.btn_disconnect.set_sensitive(!mine);
        self.btn_forget.set_visible(d.paired || !d.connected);
        self.btn_forget.set_sensitive(!pairing);
        self.dev_rename.set_visible(d.paired);
        // the glass draws itself: a sensitivity change needs a redraw
        for b in [&self.btn_pair, &self.btn_connect, &self.btn_disconnect, &self.dev_rename, &self.btn_forget] {
            b.queue_draw();
        }
    }

    fn say(&self, text: &str, error: bool) {
        self.dev_msg.set_text(text);
        if error {
            self.dev_msg.add_css_class("error");
        } else {
            self.dev_msg.remove_css_class("error");
        }
    }

    fn show_main(self: &Rc<Self>) {
        self.stack.set_visible_child_name("main");
        self.win.header().set_title("Bluetooth");
        self.refresh();
    }

    fn back(self: &Rc<Self>) {
        match self.page().as_str() {
            "ask" => {
                if self.pending.borrow().is_some() {
                    self.answer(false);
                } else {
                    self.close_question();
                }
            }
            "device" => self.show_main(),
            "name" => self.close_name(),
            _ => self.win.close(),
        }
    }

    // ---- the name page ----

    /// change this phone's name (dev None: BlueZ's adapter Alias, what others see when they
    /// scan) or a paired device's (its Alias, seen only here)
    fn open_name(self: &Rc<Self>, dev: Option<String>) {
        let (title, now, note) = match &dev {
            None => {
                let Some(a) = self.st.borrow().adapter.clone() else { return };
                ("This phone's name", a.alias, "Nearby devices see this name when they look for Bluetooth devices.")
            }
            Some(p) => {
                let Some(d) = self.st.borrow().devices.get(p).cloned() else { return };
                ("Rename this device", d.label(), "Only this phone uses this name. Leave it empty to use the device's own name.")
            }
        };
        self.name_dev.replace(dev);
        self.name_title.set_text(title);
        self.name_note.set_text(note);
        self.name_note.remove_css_class("error");
        self.name_entry.set_text(&now);
        self.stack.set_visible_child_name("name");
        self.scan_btn.set_visible(false);
        self.win.header().set_title("Name");
        self.win.header().set_subtitle(None);
        self.name_entry.grab_focus();
        self.name_entry.select_region(0, -1);
    }

    fn save_name(self: &Rc<Self>) {
        let name = self.name_entry.text().trim().to_string();
        let dev = self.name_dev.borrow().clone();
        let (path, iface) = match &dev {
            Some(p) => (p.clone(), bluez::DEVICE),
            None => {
                // an empty phone name would make it nameless to others: keep asking
                if name.is_empty() {
                    self.name_entry.grab_focus();
                    return;
                }
                let Some(a) = self.adapter_path() else { return };
                (a, bluez::ADAPTER)
            }
        };
        let w = Rc::downgrade(self);
        bluez::set(&self.conn, &path, iface, "Alias", name.to_variant(), move |r| {
            let Some(bt) = w.upgrade() else { return };
            match r {
                Ok(_) => bt.close_name(),
                Err(e) => {
                    bt.name_note.set_text(&format!("Couldn't change the name: {e}"));
                    bt.name_note.add_css_class("error");
                }
            }
        });
    }

    fn close_name(self: &Rc<Self>) {
        if self.page() != "name" {
            return;
        }
        if self.name_dev.take().is_some() && self.device().is_some() {
            self.stack.set_visible_child_name("device");
            self.fill_device();
        } else {
            self.show_main();
        }
    }

    fn set_busy(self: &Rc<Self>, path: Option<&str>, pairing: bool) {
        self.busy.replace(path.map(|p| (p.to_string(), pairing)));
        self.refresh();
    }

    fn pair_or_cancel(self: &Rc<Self>) {
        let pairing = self.busy.borrow().as_ref().is_some_and(|b| b.1);
        if pairing {
            if let Some((p, _)) = self.busy.borrow().clone() {
                bluez::call(&self.conn, &p, bluez::DEVICE, "CancelPairing", None, 10_000, |_| {});
            }
        } else {
            self.pair();
        }
    }

    /// pair (the agent answers the questions), trust it, then connect it
    fn pair(self: &Rc<Self>) {
        let Some(d) = self.device() else { return };
        if self.busy.borrow().is_some() {
            return;
        }
        if d.paired {
            self.connect_device(&d.path);
            return;
        }
        self.stop_scan();
        self.say("Pairing…", false);
        self.set_busy(Some(&d.path), true);
        let w = Rc::downgrade(self);
        let path = d.path.clone();
        bluez::call(&self.conn, &d.path, bluez::DEVICE, "Pair", None, PAIR_TIMEOUT_MS, move |r| {
            let Some(bt) = w.upgrade() else { return };
            bt.close_shown(&path);
            match r {
                Ok(_) => {}
                Err(e) if e == "Already paired" => {}
                Err(e) => {
                    bt.set_busy(None, false);
                    bt.say(&e, true);
                    return;
                }
            }
            bluez::set(&bt.conn, &path, bluez::DEVICE, "Trusted", true.to_variant(), |_| {});
            bt.set_busy(None, false);
            bt.connect_device(&path);
        });
    }

    fn connect_device(self: &Rc<Self>, path: &str) {
        if self.busy.borrow().is_some() {
            return;
        }
        self.say("Connecting…", false);
        self.set_busy(Some(path), false);
        let w = Rc::downgrade(self);
        bluez::call(&self.conn, path, bluez::DEVICE, "Connect", None, CONNECT_TIMEOUT_MS, move |r| {
            let Some(bt) = w.upgrade() else { return };
            bt.set_busy(None, false);
            match r {
                Ok(_) => bt.say("Connected", false),
                Err(e) if e.contains("AlreadyConnected") || e.contains("Already Connected") => bt.say("Connected", false),
                Err(e) => bt.say(&format!("Paired, but not connected: {e}"), true),
            }
        });
    }

    fn disconnect(self: &Rc<Self>) {
        let Some(d) = self.device() else { return };
        self.say("Disconnecting…", false);
        self.set_busy(Some(&d.path), false);
        let w = Rc::downgrade(self);
        bluez::call(&self.conn, &d.path, bluez::DEVICE, "Disconnect", None, CONNECT_TIMEOUT_MS, move |r| {
            let Some(bt) = w.upgrade() else { return };
            bt.set_busy(None, false);
            match r {
                Ok(_) => bt.say("Disconnected", false),
                Err(e) => bt.say(&e, true),
            }
        });
    }

    fn set_trusted(self: &Rc<Self>, on: bool) {
        let Some(d) = self.device() else { return };
        let w = Rc::downgrade(self);
        bluez::set(&self.conn, &d.path, bluez::DEVICE, "Trusted", on.to_variant(), move |r| {
            if let (Some(bt), Err(e)) = (w.upgrade(), r) {
                bt.say(&e, true);
                bt.refresh();
            }
        });
    }

    fn forget(self: &Rc<Self>) {
        let Some(d) = self.device() else { return };
        let Some(a) = self.adapter_path() else { return };
        let w = Rc::downgrade(self);
        let path = d.path.clone();
        self.win.confirm(&format!("Forget {}?", d.label()), "It will have to pair again before it can connect.", "Forget", true, move || {
            let Some(bt) = w.upgrade() else { return };
            let w = Rc::downgrade(&bt);
            bluez::call(&bt.conn, &a, bluez::ADAPTER, "RemoveDevice", Some(op_path(&path)), 10_000, move |r| {
                let Some(bt) = w.upgrade() else { return };
                match r {
                    Ok(_) => bt.show_main(),
                    Err(e) => bt.say(&e, true),
                }
            });
        });
    }

    // ---- the agent's questions ----

    fn name_of(&self, path: &str) -> String {
        self.st.borrow().devices.get(path).map(|d| d.label()).unwrap_or_else(|| "A device".into())
    }

    fn on_ask(self: &Rc<Self>, ask: Ask, inv: gio::DBusMethodInvocation) {
        match ask {
            Ask::Release => {
                inv.return_value(None);
                self.drop_question();
            }
            Ask::Cancel => {
                inv.return_value(None);
                self.drop_question();
            }
            Ask::ShowPasskey(dev, key, entered) => {
                inv.return_value(None);
                let name = self.name_of(&dev);
                let typed = if entered > 0 { format!("\n{entered} of 6 typed") } else { String::new() };
                self.show_question(
                    &format!("Pair with {name}"),
                    &format!("Type this code on {name}, then press Enter.{typed}"),
                    &bluez::passkey(key),
                    false,
                    None,
                );
                self.showing.replace(Some(dev));
            }
            Ask::ShowPin(dev, pin) => {
                inv.return_value(None);
                let name = self.name_of(&dev);
                self.show_question(&format!("Pair with {name}"), &format!("Type this PIN on {name}, then press Enter."), &pin, false, None);
                self.showing.replace(Some(dev));
            }
            ask => {
                // one question at a time: an older one is given up
                if let Some(old) = self.pending.take() {
                    old.inv.return_dbus_error(bluez::ERR_CANCELED, "superseded");
                }
                let (title, detail, code, entry, yes) = match &ask {
                    Ask::PinCode(d) => {
                        let n = self.name_of(d);
                        (format!("PIN for {n}"), "Type the PIN the device shows or came with: often 0000 or 1234.".to_string(), String::new(), Some(gtk::InputPurpose::FreeForm), "Pair")
                    }
                    Ask::Passkey(d) => {
                        let n = self.name_of(d);
                        (format!("Code for {n}"), format!("Type the six-digit code {n} shows."), String::new(), Some(gtk::InputPurpose::Digits), "Pair")
                    }
                    Ask::Confirm(d, key) => {
                        let n = self.name_of(d);
                        (format!("Pair with {n}?"), format!("Check that {n} shows the same code."), bluez::passkey(*key), None, "Pair")
                    }
                    Ask::Authorize(d) => {
                        let n = self.name_of(d);
                        (format!("Pair with {n}?"), format!("{n} wants to pair with this phone."), String::new(), None, "Pair")
                    }
                    Ask::Service(d, uuid) => {
                        let n = self.name_of(d);
                        (format!("Allow {n}?"), format!("{n} wants to use {}.", bluez::service_name(uuid)), String::new(), None, "Allow")
                    }
                    _ => unreachable!(),
                };
                self.pending.replace(Some(Pending { ask, inv }));
                self.show_question(&title, &detail, &code, true, entry);
                self.ask_yes.set_label(Some(yes));
            }
        }
    }

    /// the question page: yes_no (an answer is due) or only Cancel (a code shown)
    fn show_question(&self, title: &str, detail: &str, code: &str, yes_no: bool, entry: Option<gtk::InputPurpose>) {
        if self.page() != "ask" {
            self.ask_back.replace(self.page());
        }
        self.ask_title.set_text(title);
        self.ask_detail.set_text(detail);
        self.ask_code.set_text(code);
        self.ask_code.set_visible(!code.is_empty());
        self.ask_entry.set_visible(entry.is_some());
        self.ask_entry.set_text("");
        if let Some(p) = entry {
            self.ask_entry.set_input_purpose(p);
        }
        self.ask_yes.set_visible(yes_no);
        self.ask_no.set_label(Some(if yes_no { "No" } else { "Cancel" }));
        self.stack.set_visible_child_name("ask");
        self.scan_btn.set_visible(false);
        self.win.header().set_title("Pairing");
        self.win.header().set_subtitle(None);
        self.win.present();
        if entry.is_some() {
            self.ask_entry.grab_focus();
        } else if yes_no {
            self.ask_yes.grab_focus();
        }
    }

    /// Yes or No on the question page
    fn answer(self: &Rc<Self>, yes: bool) {
        let Some(p) = self.pending.take() else {
            // a code shown: Cancel stops the pairing
            if !yes && let Some(dev) = self.showing.take() {
                bluez::call(&self.conn, &dev, bluez::DEVICE, "CancelPairing", None, 10_000, |_| {});
            }
            self.close_question();
            return;
        };
        if !yes {
            p.inv.return_dbus_error(bluez::ERR_REJECTED, "the user said no");
            self.close_question();
            return;
        }
        // a pairing the user accepted (theirs or one a device started): trusted, so its
        // services don't ask again
        let trust = match &p.ask {
            Ask::PinCode(d) | Ask::Passkey(d) | Ask::Confirm(d, _) | Ask::Authorize(d) => Some(d.clone()),
            _ => None,
        };
        match p.ask {
            Ask::PinCode(_) => {
                let pin = self.ask_entry.text().trim().to_string();
                if pin.is_empty() {
                    self.pending.replace(Some(p));
                    return;
                }
                p.inv.return_value(Some(&(pin,).to_variant()));
            }
            Ask::Passkey(_) => {
                let Some(key) = self.ask_entry.text().trim().parse::<u32>().ok().filter(|k| *k <= 999_999) else {
                    self.pending.replace(Some(p));
                    self.ask_entry.grab_focus();
                    return;
                };
                p.inv.return_value(Some(&(key,).to_variant()));
            }
            _ => p.inv.return_value(None),
        }
        if let Some(d) = trust {
            bluez::set(&self.conn, &d, bluez::DEVICE, "Trusted", true.to_variant(), |_| {});
        }
        self.close_question();
    }

    fn close_question(self: &Rc<Self>) {
        self.showing.replace(None);
        if self.page() != "ask" {
            return;
        }
        let back = self.ask_back.borrow().clone();
        if back == "device" && self.device().is_some() {
            self.stack.set_visible_child_name("device");
            self.fill_device();
        } else if back == "name" {
            self.stack.set_visible_child_name("name");
            self.win.header().set_title("Name");
        } else {
            self.show_main();
        }
    }

    /// a code shown for this device is done with (pairing finished or failed)
    fn close_shown(self: &Rc<Self>, dev: &str) {
        if self.showing.borrow().as_deref() == Some(dev) {
            self.close_question();
        }
    }

    /// bluetoothd withdrew the question (or went away)
    fn drop_question(self: &Rc<Self>) {
        if let Some(p) = self.pending.take() {
            p.inv.return_dbus_error(bluez::ERR_CANCELED, "cancelled");
        }
        self.close_question();
    }

    fn quit(&self) {
        if let Some(p) = self.pending.take() {
            p.inv.return_dbus_error(bluez::ERR_REJECTED, "closed");
        }
    }
}

fn main() -> glib::ExitCode {
    app::run("org.titanpocket.bluetooth", Some("titan-bluetooth"), |a| {
        let conn = match gio::bus_get_sync(gio::BusType::System, None::<&gio::Cancellable>) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("titan-bluetooth: system bus: {e}");
                std::process::exit(1);
            }
        };
        let bt = Bt::new(a, conn);
        let win = bt.win.clone();
        // the window keeps the app (its callbacks hold weak references)
        win.connect_close_request(move |_| {
            bt.quit();
            glib::Propagation::Proceed
        });
        win
    })
}
