//! titan-phone-settings: the modem, the SIM and the mobile network (GTK 4, titan-ui), through
//! ModemManager (docs/modem.md, "Phone apps"; private/phone-apps.md). The Rust port of the Python app of the same name,
//! with the same pages and the same ModemManager calls:
//!
//!   Modem    the modem on or off (titan-modem.service: it holds the phone awake while it
//!            runs), the radio on or off (flight mode), airplane mode, cellular data and voice
//!            calls (titan-net), a restart (after changing the SIM), what the modem reports;
//!            "Call settings": forwarding, call waiting and caller ID with the carrier (calls.rs)
//!   SIM      unlock with the PIN, or the PUK and a new PIN, the PIN required or not, a new
//!            PIN; the SIM's identities (shown masked until asked)
//!   Network  the network found, the preferred modes (4G/3G/2G), a search for networks and a
//!            manual choice, or automatic; "Cell towers": the serving and neighbour cells with
//!            everything the modem reports about them (cells.rs; private/phone-apps.md, "Cell towers")
//!   APN      the data and IMS APNs the phone sets in the modem's table (titan-carrier: the
//!            provider database and the standards, or /etc/titan/carrier.conf), where each
//!            came from, and changing them for this SIM's network (titan-net apn)
//!
//! Turning the radio on makes the phone transmit; every change is the user's tap. Identities
//! stay on the screen: never logged.
mod callcal;
mod calls;
mod cells;
mod map;
mod modem;

use gtk::{gio, glib, prelude::*};
use modem::{Client, I_3GPP, I_MODEM, I_SIM};
use serde_json::Value;
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::{Rc, Weak},
};
use titan_ui::{
    app, assets,
    check::WaterCheck,
    frame::{self, AppWindow},
    glass::GlassButton,
    nav::NavSlider,
    radio::WaterRadio,
    theme, water,
};

const SIGNAL_ICON: &str = "M5 19v-3M9.5 19v-6M14 19v-9M18.5 19V6";
const SIM_ICON: &str = "M7 3.5h7l4 4v13H7zM10 12h5v5h-5z";
const GLOBE_ICON: &str = "M12 3.5a8.5 8.5 0 1 0 0 17a8.5 8.5 0 1 0 0-17zM3.5 12h17M12 3.5c2.5 2.5 3.5 5.3 3.5 8.5c0 3.2-1 6-3.5 8.5M12 3.5c-2.5 2.5-3.5 5.3-3.5 8.5c0 3.2 1 6 3.5 8.5";
const PHONE_ICON: &str = "M6.5 3.5h3l1.5 4.5-2 1.5a11 11 0 0 0 5.5 5.5l1.5-2 4.5 1.5v3a2 2 0 0 1-2 2A16 16 0 0 1 4.5 5.5a2 2 0 0 1 2-2z";
const TABS: [(&str, &str); 4] = [("Modem", PHONE_ICON), ("SIM", SIM_ICON), ("Network", SIGNAL_ICON), ("APN", GLOBE_ICON)];
const NET_STATE: &str = "/var/lib/titan-net/state.json";

const CSS: &str = "
.big { font-size: 24px; font-weight: bold; color: white; }
.value { font-size: 19px; color: rgba(255, 255, 255, 0.85); }
.note { font-size: 17px; color: #9FE3FF; }
.err { color: #FF6B7A; }
entry { min-height: 50px; font-size: 21px; }
";

/// a carrier's name for an operator code, from the provider database (read once per code)
fn carrier(code: &str, cache: &RefCell<HashMap<String, Option<String>>>) -> Option<String> {
    cache.borrow_mut().entry(code.to_string()).or_insert_with(|| titan_phone::carrier_name(code)).clone()
}

/// ModemManager's operator name, unless it's only the code: then the database's
fn named(name: &str, code: &str, cache: &RefCell<HashMap<String, Option<String>>>) -> String {
    if !name.is_empty() && !name.bytes().all(|b| b.is_ascii_digit()) {
        return name.into();
    }
    let c = if code.is_empty() { name } else { code };
    carrier(c, cache).unwrap_or_else(|| if name.is_empty() { code.into() } else { name.into() })
}

fn value_row(text: &str) -> (gtk::Box, gtk::Label) {
    let v = theme::label("", &["value"], 1.0);
    v.set_hexpand(true);
    v.set_ellipsize(gtk::pango::EllipsizeMode::End);
    (frame::row(text, Some(v.upcast_ref()), None), v)
}

fn entry(placeholder: &str, secret: bool, digits: bool) -> gtk::Entry {
    let e = gtk::Entry::new();
    e.set_hexpand(true);
    e.set_placeholder_text(Some(placeholder));
    if secret {
        e.set_visibility(false);
    }
    if digits {
        e.set_input_purpose(if secret { gtk::InputPurpose::Pin } else { gtk::InputPurpose::Digits });
    }
    e
}

fn page() -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Vertical, 10);
    b.set_margin_bottom(12);
    b
}

fn say(label: &gtk::Label, text: &str, error: bool) {
    label.set_text(text);
    if error {
        label.add_css_class("err");
    } else {
        label.remove_css_class("err");
    }
}

/// a command run without blocking the UI; done(ok, its output)
fn run_async(argv: &[&str], done: impl FnOnce(bool, String) + 'static) {
    let args: Vec<&std::ffi::OsStr> = argv.iter().map(std::ffi::OsStr::new).collect();
    match gio::Subprocess::newv(&args, gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_MERGE) {
        Ok(p) => {
            let p2 = p.clone();
            p.communicate_utf8_async(None, None::<&gio::Cancellable>, move |r| {
                let out = r.ok().and_then(|(o, _)| o).map(|s| s.trim().to_string()).unwrap_or_default();
                done(p2.is_successful(), out)
            });
        }
        Err(e) => {
            let m = e.message().to_string();
            glib::idle_add_local_once(move || done(false, m));
        }
    }
}

fn net_state() -> Value {
    std::fs::read_to_string(NET_STATE).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null)
}

struct Settings {
    win: AppWindow,
    mm: Rc<Client>,
    nav: NavSlider,
    stack: gtk::Stack,
    reveal: Cell<bool>,
    busy: Cell<bool>,
    carriers: RefCell<HashMap<String, Option<String>>>,
    // Modem
    status: gtk::Label,
    message: gtk::Label,
    modem_on: WaterCheck,
    radio_on: WaterCheck,
    airplane: WaterCheck,
    cell_data: WaterCheck,
    voice: WaterCheck,
    info: HashMap<&'static str, gtk::Label>,
    // SIM
    sim_state: gtk::Label,
    sim_msg: gtk::Label,
    sim_info: HashMap<&'static str, gtk::Label>,
    unlock: gtk::Box,
    puk: gtk::Entry,
    pin: gtk::Entry,
    pin_panel: gtk::Box,
    cur_pin: gtk::Entry,
    new_pin: gtk::Entry,
    // Network
    net: HashMap<&'static str, gtk::Label>,
    modes_box: gtk::Box,
    modes: RefCell<Option<WaterRadio>>,
    mode_options: RefCell<Vec<(u32, u32)>>,
    modes_quiet: Cell<bool>,
    scan_msg: gtk::Label,
    found: gtk::Box,
    cells: Rc<cells::CellsPage>,
    calls: Rc<calls::CallsPage>,
    // APN
    apn_rows: HashMap<&'static str, gtk::Label>,
    apn_data: gtk::Entry,
    apn_ims: gtk::Entry,
    apn_msg: gtk::Label,
    /// the SIM's network code (MCC + MNC) the APNs are for
    apn_code: RefCell<String>,
}

impl Settings {
    fn new(app: &gtk::Application) -> Rc<Settings> {
        let win = AppWindow::new(app, "Phone settings", Some("…"), None);
        theme::add_css(&WidgetExt::display(&win), CSS);
        theme::add_css(&WidgetExt::display(&win), cells::CSS);
        theme::add_css(&WidgetExt::display(&win), map::CSS);
        let nav = NavSlider::new(&TABS, 0);
        let stack = gtk::Stack::new();
        stack.set_transition_type(gtk::StackTransitionType::Crossfade);
        stack.set_vexpand(true);

        // ---- Modem ----
        let modem_page = page();
        let (p, inner) = water::panel((10, 18, 10, 18), 6);
        let status = theme::label("", &["big"], 0.0);
        status.set_wrap(true);
        inner.append(&status);
        let message = theme::label("", &["note"], 0.0);
        message.set_wrap(true);
        inner.append(&message);
        modem_page.append(&p);
        let (p, inner) = water::panel((4, 8, 4, 8), 0);
        let modem_on = WaterCheck::new("Modem on", "holds the phone awake while it runs", false);
        let radio_on = WaterCheck::new("Radio on", "off: flight mode, nothing transmitted", false);
        let airplane = WaterCheck::new("Airplane mode", "Wi-Fi, Bluetooth and the modem off", false);
        let cell_data = WaterCheck::new("Cellular data", "fallback when Wi-Fi has no route; keeps the phone awake while in use", false);
        let voice = WaterCheck::new("Voice calls", "over LTE; keeps the modem on, so the phone stays awake", false);
        for c in [&modem_on, &radio_on, &airplane, &cell_data, &voice] {
            inner.append(c);
        }
        modem_page.append(&p);
        let calls_btn = GlassButton::new(Some("Call settings")).with_icon(assets::icon("forward")).with_height(54);
        calls_btn.set_halign(gtk::Align::Start);
        modem_page.append(&frame::row("Forwarding, call waiting, caller ID", Some(calls_btn.upcast_ref()), Some("kept by the carrier")));
        let restart = GlassButton::new(Some("Restart modem")).with_icon(assets::icon("refresh")).with_height(54);
        restart.set_halign(gtk::Align::Start);
        modem_page.append(&frame::row("After changing the SIM", Some(restart.upcast_ref()), None));
        let (p, inner) = water::panel((10, 18, 10, 18), 6);
        inner.append(&frame::section("Modem"));
        let mut info = HashMap::new();
        for key in ["Model", "Firmware", "IMEI", "Phone number"] {
            let (r, v) = value_row(key);
            info.insert(key, v);
            inner.append(&r);
        }
        let show_ids = WaterCheck::new("Show identities", "IMEI, number, ICCID and IMSI in full", false);
        inner.append(&show_ids);
        modem_page.append(&p);

        // ---- SIM ----
        let sim_page = page();
        let (p, inner) = water::panel((10, 18, 10, 18), 6);
        let sim_state = theme::label("", &["big"], 0.0);
        sim_state.set_wrap(true);
        inner.append(&sim_state);
        let sim_msg = theme::label("", &["note"], 0.0);
        sim_msg.set_wrap(true);
        inner.append(&sim_msg);
        let mut sim_info = HashMap::new();
        for key in ["Operator", "ICCID", "IMSI"] {
            let (r, v) = value_row(key);
            sim_info.insert(key, v);
            inner.append(&r);
        }
        sim_page.append(&p);
        // unlocking: the PIN, or the PUK and a new PIN
        let (unlock, inner) = water::panel((10, 18, 10, 18), 8);
        inner.append(&frame::section("Unlock"));
        let puk = entry("PUK", true, true);
        inner.append(&puk);
        let pin = entry("PIN", true, true);
        inner.append(&pin);
        let unlock_btn = GlassButton::new(Some("Unlock")).with_icon(assets::icon("lock")).with_kind("suggested").with_height(54);
        unlock_btn.set_halign(gtk::Align::End);
        inner.append(&unlock_btn);
        sim_page.append(&unlock);
        // the PIN itself
        let (pin_panel, inner) = water::panel((10, 18, 10, 18), 8);
        inner.append(&frame::section("PIN"));
        let cur_pin = entry("current PIN", true, true);
        inner.append(&cur_pin);
        let new_pin = entry("new PIN (to change it)", true, true);
        inner.append(&new_pin);
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        row.set_halign(gtk::Align::End);
        let req_on = GlassButton::new(Some("Require PIN")).with_height(52);
        let req_off = GlassButton::new(Some("Don't require")).with_height(52);
        let change = GlassButton::new(Some("Change PIN")).with_kind("suggested").with_height(52);
        for b in [&req_on, &req_off, &change] {
            row.append(b);
        }
        inner.append(&row);
        sim_page.append(&pin_panel);

        // ---- Network ----
        let net_page = page();
        let (p, inner) = water::panel((10, 18, 10, 18), 6);
        let mut net = HashMap::new();
        for key in ["Network", "Registration", "Technology", "Signal"] {
            let (r, v) = value_row(key);
            net.insert(key, v);
            inner.append(&r);
        }
        let towers = GlassButton::new(Some("Cell towers")).with_icon(assets::icon("forward")).with_height(54);
        inner.append(&frame::row("Serving and neighbour cells", Some(towers.upcast_ref()), Some("everything the modem reports")));
        net_page.append(&p);
        let (p, inner) = water::panel((10, 18, 10, 18), 8);
        inner.append(&frame::section("Preferred"));
        let modes_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
        inner.append(&modes_box);
        net_page.append(&p);
        let (p, inner) = water::panel((10, 18, 10, 18), 8);
        inner.append(&frame::section("Network operator"));
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let scan = GlassButton::new(Some("Search")).with_icon(assets::icon("search")).with_height(52);
        let auto = GlassButton::new(Some("Automatic")).with_height(52);
        row.append(&scan);
        row.append(&auto);
        inner.append(&row);
        let scan_msg = theme::label("", &["note"], 0.0);
        scan_msg.set_wrap(true);
        inner.append(&scan_msg);
        let found = gtk::Box::new(gtk::Orientation::Vertical, 6);
        inner.append(&found);
        net_page.append(&p);
        let cells = cells::CellsPage::new();

        // ---- APN ----
        let apn_page = page();
        let (p, inner) = water::panel((10, 18, 10, 18), 8);
        inner.append(&frame::section("Access points"));
        let mut apn_rows = HashMap::new();
        for k in ["Carrier", "Data", "IMS (calls, texts)"] {
            let (r, v) = value_row(k);
            inner.append(&r);
            apn_rows.insert(k, v);
        }
        let apn_data = entry("Data APN (empty: as found)", false, false);
        inner.append(&apn_data);
        let apn_ims = entry("IMS APN (empty: as found)", false, false);
        inner.append(&apn_ims);
        let apn_buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        apn_buttons.set_homogeneous(true);
        let apn_reset = GlassButton::new(Some("Use defaults")).with_height(52);
        let save = GlassButton::new(Some("Save")).with_kind("suggested").with_height(52);
        apn_buttons.append(&apn_reset);
        apn_buttons.append(&save);
        inner.append(&apn_buttons);
        let apn_msg = theme::label(
            "The phone finds these from the SIM: the data APN in Debian's provider database, the IMS APN \"ims\" unless the carrier names another. A change here is kept for this network and taken when the modem next starts (Modem: Restart modem).",
            &["note"],
            0.0,
        );
        apn_msg.set_wrap(true);
        inner.append(&apn_msg);
        apn_page.append(&p);

        for (name, pg) in [("Modem", &modem_page), ("SIM", &sim_page), ("Network", &net_page), ("APN", &apn_page)] {
            stack.add_named(&frame::scroll(pg, water::ACCENT), Some(name));
        }
        stack.add_named(&frame::scroll(&cells.root, water::ACCENT), Some("cells"));
        let calls = calls::CallsPage::new();
        stack.add_named(&frame::scroll(&calls.root, water::ACCENT), Some("calls"));
        win.body().append(&nav);
        win.body().append(&stack);
        win.body().set_margin_bottom(10);

        let s = Rc::new(Settings {
            win,
            mm: Client::new(),
            nav,
            stack,
            reveal: Cell::new(false),
            busy: Cell::new(false),
            carriers: RefCell::default(),
            status,
            message,
            modem_on,
            radio_on,
            airplane,
            cell_data,
            voice,
            info,
            sim_state,
            sim_msg,
            sim_info,
            unlock,
            puk,
            pin,
            pin_panel,
            cur_pin,
            new_pin,
            net,
            modes_box,
            modes: RefCell::default(),
            mode_options: RefCell::default(),
            modes_quiet: Cell::new(false),
            scan_msg,
            found,
            cells,
            calls,
            apn_rows,
            apn_data,
            apn_ims,
            apn_msg,
            apn_code: RefCell::new(String::new()),
        });

        // ---- wiring ----
        let w = Rc::downgrade(&s);
        let on = move |f: fn(&Rc<Settings>)| {
            let w = w.clone();
            move || {
                if let Some(s) = w.upgrade() {
                    f(&s)
                }
            }
        };
        let st = s.stack.clone();
        s.nav.connect_changed(move |_, i| st.set_visible_child_name(TABS[i].0));
        let w = Rc::downgrade(&s);
        s.modem_on.connect_toggled(move |_, on| if let Some(s) = w.upgrade() { s.set_modem(on) });
        let w = Rc::downgrade(&s);
        s.radio_on.connect_toggled(move |_, on| if let Some(s) = w.upgrade() { s.set_radio(on) });
        for (check, what) in [(&s.airplane, "airplane"), (&s.cell_data, "cell"), (&s.voice, "voice")] {
            let w = Rc::downgrade(&s);
            check.connect_toggled(move |_, on| if let Some(s) = w.upgrade() { s.set_net(what, on) });
        }
        let f = on(|s| s.restart_modem());
        restart.connect_clicked(move |_| f());
        let w = Rc::downgrade(&s);
        show_ids.connect_toggled(move |_, on| {
            if let Some(s) = w.upgrade() {
                s.reveal.set(on);
                s.refresh();
            }
        });
        let f = on(|s| s.do_unlock());
        unlock_btn.connect_clicked(move |_| f());
        let f = on(|s| s.do_unlock());
        s.pin.connect_activate(move |_| f());
        let f = on(|s| s.require_pin(true));
        req_on.connect_clicked(move |_| f());
        let f = on(|s| s.require_pin(false));
        req_off.connect_clicked(move |_| f());
        let f = on(|s| s.change_pin());
        change.connect_clicked(move |_| f());
        let f = on(|s| s.scan());
        scan.connect_clicked(move |_| f());
        let f = on(|s| s.register(""));
        auto.connect_clicked(move |_| f());
        let f = on(|s| s.save_apn(false));
        save.connect_clicked(move |_| f());
        let f = on(|s| s.save_apn(true));
        apn_reset.connect_clicked(move |_| f());
        let f = on(|s| s.show_cells(true));
        towers.connect_clicked(move |_| f());
        let f = on(|s| s.show_calls(true));
        calls_btn.connect_clicked(move |_| f());
        let w = Rc::downgrade(&s);
        s.win.header().set_on_back(move || {
            if let Some(s) = w.upgrade() {
                if s.stack.visible_child_name().as_deref() == Some("cells") {
                    s.show_cells(false);
                } else if s.stack.visible_child_name().as_deref() == Some("calls") {
                    s.show_calls(false);
                } else {
                    s.win.close();
                }
            }
        });
        // the cells' reports run only while that page is on screen and the window in front
        let w = Rc::downgrade(&s);
        s.win.connect_unmap(move |_| if let Some(s) = w.upgrade() { s.cells.set_active(false) });
        let w = Rc::downgrade(&s);
        s.win.connect_is_active_notify(move |win| {
            if let Some(s) = w.upgrade() {
                let on_cells = s.stack.visible_child_name().as_deref() == Some("cells");
                s.cells.set_active(on_cells && win.is_mapped() && win.is_active());
            }
        });
        let w = Rc::downgrade(&s);
        s.mm.connect(move || if let Some(s) = w.upgrade() { s.refresh() });
        s.refresh();
        // the service starts slowly; ModemManager only sees the modem after
        let w: Weak<Settings> = Rc::downgrade(&s);
        glib::timeout_add_seconds_local(5, move || match w.upgrade() {
            Some(s) => {
                if !s.busy.get() {
                    s.refresh();
                }
                glib::ControlFlow::Continue
            }
            None => glib::ControlFlow::Break,
        });
        if let Ok(tab) = std::env::var("TITAN_PHONE_SETTINGS_PAGE") {
            match TABS.iter().position(|t| t.0.eq_ignore_ascii_case(&tab)) {
                Some(i) => {
                    s.nav.select(i as i64, 0.0);
                    s.stack.set_visible_child_name(TABS[i].0);
                }
                None if tab == "cells" => s.show_cells(true),
                None if tab == "calls" => s.show_calls(true),
                None => {}
            }
        }
        s
    }

    fn show_cells(self: &Rc<Self>, on: bool) {
        self.stack.set_visible_child_name(if on { "cells" } else { "Network" });
        self.nav.set_visible(!on);
        self.win.header().set_title(if on { "Cell towers" } else { "Phone settings" });
        self.cells.set_active(on);
    }

    fn show_calls(self: &Rc<Self>, on: bool) {
        self.stack.set_visible_child_name(if on { "calls" } else { "Modem" });
        self.nav.set_visible(!on);
        self.win.header().set_title(if on { "Call settings" } else { "Phone settings" });
        if on {
            self.calls.load();
        }
    }

    // ---- showing the state ----

    fn ident(&self, value: &str) -> String {
        if value.is_empty() {
            "—".into()
        } else if self.reveal.get() {
            value.into()
        } else {
            modem::mask(value, 4)
        }
    }

    fn refresh(self: &Rc<Self>) {
        let c = &self.mm;
        let line = c.status_line();
        self.win.header().set_subtitle(Some(&line));
        self.modem_on.set_active(modem::service_active(modem::MODEM_SERVICE));
        let st = c.state();
        self.radio_on.set_sensitive(c.present() && !matches!(st, Some(modem::STATE_LOCKED) | Some(modem::STATE_FAILED)));
        self.radio_on.set_active(st.is_some_and(|s| s >= modem::STATE_ENABLED));
        self.status.set_text(&line);
        let ns = net_state();
        let flag = |k: &str| ns.get(k).and_then(Value::as_bool).unwrap_or(false);
        self.airplane.set_active(flag("airplane"));
        self.cell_data.set_active(flag("cell"));
        self.cell_data.set_sensitive(!flag("airplane"));
        self.voice.set_active(flag("voice"));
        self.voice.set_sensitive(!flag("airplane"));

        let model = [c.prop_str(I_MODEM, "Manufacturer"), c.prop_str(I_MODEM, "Model")].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(" ");
        self.info["Model"].set_text(if model.is_empty() { "—" } else { &model });
        let rev = c.prop_str(I_MODEM, "Revision");
        let rev = rev.split(',').next().unwrap_or("");
        self.info["Firmware"].set_text(if rev.is_empty() { "—" } else { rev });
        let mut imei = c.prop_str(I_3GPP, "Imei");
        if imei.is_empty() {
            imei = c.prop_str(I_MODEM, "EquipmentIdentifier");
        }
        self.info["IMEI"].set_text(&self.ident(&imei));
        let own: Vec<String> = c.prop_strs(I_MODEM, "OwnNumbers").iter().map(|n| self.ident(n)).collect();
        let own = own.join(", ");
        self.info["Phone number"].set_text(if own.is_empty() { "—" } else { &own });

        // the SIM
        let lock = c.prop_u32(I_MODEM, "UnlockRequired").unwrap_or(0);
        let retries = c.unlock_retries();
        let sim = if !c.present() {
            "no modem: turn it on (Modem)".to_string()
        } else if st == Some(modem::STATE_FAILED) {
            line.clone()
        } else if !c.has_sim() {
            "no SIM".into()
        } else if lock != modem::LOCK_NONE && lock != 0 {
            format!("locked: {}", modem::lock_text(lock))
        } else {
            "ready".into()
        };
        self.sim_state.set_text(&format!("SIM {sim}"));
        let locked = (lock == modem::LOCK_SIM_PIN || lock == modem::LOCK_SIM_PUK) && c.present();
        self.unlock.set_visible(locked);
        self.puk.set_visible(lock == modem::LOCK_SIM_PUK);
        self.pin.set_placeholder_text(Some(if lock == modem::LOCK_SIM_PUK { "new PIN" } else { "PIN" }));
        if locked && let Some(n) = retries.get(&lock) {
            self.sim_msg.set_text(&format!("{n} tries left"));
        }
        self.pin_panel.set_visible(c.has_sim() && !locked);
        let op = named(&c.prop_str(I_SIM, "OperatorName"), &c.prop_str(I_SIM, "OperatorIdentifier"), &self.carriers);
        self.sim_info["Operator"].set_text(if op.is_empty() { "—" } else { &op });
        self.sim_info["ICCID"].set_text(&self.ident(&c.prop_str(I_SIM, "SimIdentifier")));
        self.sim_info["IMSI"].set_text(&self.ident(&c.prop_str(I_SIM, "Imsi")));

        // the network
        let enabled = st.is_some_and(|s| s >= modem::STATE_ENABLED);
        let code = c.prop_str(I_3GPP, "OperatorCode");
        let mut op = named(&c.prop_str(I_3GPP, "OperatorName"), &code, &self.carriers);
        if op == code {
            op.clear(); // shown once, in brackets
        }
        let net = [op, if code.is_empty() { String::new() } else { format!("({code})") }].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(" ");
        self.net["Network"].set_text(if net.is_empty() { "—" } else { &net });
        self.net["Registration"].set_text(if enabled { modem::registration_text(c.prop_u32(I_3GPP, "RegistrationState").unwrap_or(4)) } else { "radio off" });
        let tech = modem::access_text(c.prop_u32(I_MODEM, "AccessTechnologies").unwrap_or(0));
        self.net["Technology"].set_text(if tech.is_empty() { "—" } else { tech });
        self.net["Signal"].set_text(&if enabled { format!("{} %", c.signal_quality()) } else { "—".into() });
        self.fill_modes();

        self.show_apns(&c.prop_str(I_SIM, "OperatorIdentifier"));
    }

    /// the useful sets of modes: each set of allowed modes, preferring its best
    fn fill_modes(self: &Rc<Self>) {
        let mut options: Vec<(u32, u32)> = vec![];
        for o in self.mm.supported_modes() {
            if !options.contains(&o) {
                options.push(o);
            }
        }
        options.sort_by_key(|o| (std::cmp::Reverse(o.0), std::cmp::Reverse(o.1)));
        let current = self.mm.current_modes();
        if options == *self.mode_options.borrow() {
            if let (Some(r), Some(i)) = (self.modes.borrow().as_ref(), options.iter().position(|o| *o == current)) {
                if r.selected() != i {
                    // from the modem, not a tap
                    self.modes_quiet.set(true);
                    r.select(i as i64);
                    self.modes_quiet.set(false);
                }
            }
            return;
        }
        *self.mode_options.borrow_mut() = options.clone();
        while let Some(c) = self.modes_box.first_child() {
            self.modes_box.remove(&c);
        }
        if options.is_empty() {
            *self.modes.borrow_mut() = None;
            self.modes_box.append(&theme::label("—", &["value"], 0.0));
            return;
        }
        let labels: Vec<String> = options.iter().map(|(a, p)| modem::modes_text(*a) + &if *p != 0 { format!(", prefer {}", modem::modes_text(*p)) } else { String::new() }).collect();
        let opts: Vec<(&str, &str)> = labels.iter().map(|l| (l.as_str(), "")).collect();
        let r = WaterRadio::new("Modes", &opts, options.iter().position(|o| *o == current).unwrap_or(0));
        let w = Rc::downgrade(self);
        r.connect_changed(move |_, i| {
            if let Some(s) = w.upgrade() {
                if !s.modes_quiet.get() {
                    let o = s.mode_options.borrow().get(i).copied();
                    if let Some(o) = o {
                        s.set_modes(o);
                    }
                }
            }
        });
        self.modes_box.append(&r);
        *self.modes.borrow_mut() = Some(r);
    }

    // ---- doing ----

    fn set_modem(self: &Rc<Self>, on: bool) {
        self.busy.set(true);
        say(&self.message, if on { "starting the modem…" } else { "stopping the modem…" }, false);
        let w = Rc::downgrade(self);
        run_async(&["systemctl", if on { "start" } else { "stop" }, modem::MODEM_SERVICE], move |ok, out| {
            if let Some(s) = w.upgrade() {
                s.busy.set(false);
                say(&s.message, &if ok { if on { "modem started: ModemManager takes a few seconds".into() } else { "modem off".into() } } else { out }, !ok);
                s.refresh();
            }
        });
    }

    fn set_net(self: &Rc<Self>, what: &'static str, on: bool) {
        let word = match what {
            "airplane" => "airplane mode",
            "voice" => "voice calls",
            _ => "cellular data",
        };
        let state = if on { "on" } else { "off" };
        say(&self.message, &format!("{word} {state}…"), false);
        let w = Rc::downgrade(self);
        run_async(&["titan-net", what, state], move |ok, out| {
            if let Some(s) = w.upgrade() {
                say(&s.message, &if ok { format!("{word} {state}") } else { out }, !ok);
                s.refresh();
            }
        });
    }

    fn restart_modem(self: &Rc<Self>) {
        self.busy.set(true);
        say(&self.message, "restarting the modem…", false);
        let w = Rc::downgrade(self);
        run_async(&["systemctl", "restart", modem::MODEM_SERVICE], move |ok, out| {
            if let Some(s) = w.upgrade() {
                s.busy.set(false);
                say(&s.message, if ok { "modem restarted (flight mode)" } else { &out }, !ok);
                s.refresh();
            }
        });
    }

    fn set_radio(self: &Rc<Self>, on: bool) {
        say(&self.message, if on { "turning the radio on…" } else { "turning the radio off…" }, false);
        let w = Rc::downgrade(self);
        self.mm.call(
            I_MODEM,
            "Enable",
            Some((on,).to_variant()),
            120_000,
            Some(Box::new(move |r| {
                if let Some(s) = w.upgrade() {
                    match r {
                        Ok(_) => say(&s.message, if on { "radio on" } else { "radio off (flight mode)" }, false),
                        Err(e) => say(&s.message, &e, true),
                    }
                    s.refresh();
                }
            })),
        );
    }

    /// what a PIN call's answer does: the entries cleared, the outcome said
    fn after_pin(self: &Rc<Self>, ok: &'static str) -> modem::Done {
        let w = Rc::downgrade(self);
        Box::new(move |r| {
            if let Some(s) = w.upgrade() {
                for e in [&s.pin, &s.puk, &s.cur_pin, &s.new_pin] {
                    e.set_text("");
                }
                match r {
                    Ok(_) => say(&s.sim_msg, ok, false),
                    Err(e) => say(&s.sim_msg, &e, true),
                }
                s.refresh();
            }
        })
    }

    fn do_unlock(self: &Rc<Self>) {
        let lock = self.mm.prop_u32(I_MODEM, "UnlockRequired").unwrap_or(0);
        let pin = self.pin.text().trim().to_string();
        if pin.is_empty() {
            return;
        }
        if lock == modem::LOCK_SIM_PUK {
            let puk = self.puk.text().trim().to_string();
            if puk.is_empty() {
                return;
            }
            self.mm.call(I_SIM, "SendPuk", Some((puk, pin).to_variant()), 60_000, Some(self.after_pin("SIM unlocked")));
        } else {
            self.mm.call(I_SIM, "SendPin", Some((pin,).to_variant()), 60_000, Some(self.after_pin("SIM unlocked")));
        }
        say(&self.sim_msg, "unlocking…", false);
    }

    fn require_pin(self: &Rc<Self>, on: bool) {
        let pin = self.cur_pin.text().trim().to_string();
        if pin.is_empty() {
            say(&self.sim_msg, "enter the current PIN first", true);
            return;
        }
        let ok = if on { "PIN required" } else { "PIN no longer required" };
        self.mm.call(I_SIM, "EnablePin", Some((pin, on).to_variant()), 60_000, Some(self.after_pin(ok)));
    }

    fn change_pin(self: &Rc<Self>) {
        let (old, new) = (self.cur_pin.text().trim().to_string(), self.new_pin.text().trim().to_string());
        if old.is_empty() || new.is_empty() {
            say(&self.sim_msg, "enter the current and the new PIN", true);
            return;
        }
        self.mm.call(I_SIM, "ChangePin", Some((old, new).to_variant()), 60_000, Some(self.after_pin("PIN changed")));
    }

    fn set_modes(self: &Rc<Self>, modes: (u32, u32)) {
        let w = Rc::downgrade(self);
        self.mm.call(
            I_MODEM,
            "SetCurrentModes",
            Some((modes,).to_variant()),
            60_000,
            Some(Box::new(move |r| {
                if let Some(s) = w.upgrade() {
                    match r {
                        Ok(_) => say(&s.scan_msg, "modes set", false),
                        Err(e) => say(&s.scan_msg, &e, true),
                    }
                }
            })),
        );
    }

    fn radio_enabled(&self) -> bool {
        self.mm.state().is_some_and(|s| s >= modem::STATE_ENABLED)
    }

    fn scan(self: &Rc<Self>) {
        if !self.radio_enabled() {
            say(&self.scan_msg, "turn the radio on first (Modem)", true);
            return;
        }
        say(&self.scan_msg, "searching: this takes a minute or two…", false);
        while let Some(c) = self.found.first_child() {
            self.found.remove(&c);
        }
        let w = Rc::downgrade(self);
        self.mm.call(I_3GPP, "Scan", None, 300_000, Some(Box::new(move |r| if let Some(s) = w.upgrade() { s.scanned(r) })));
    }

    fn scanned(self: &Rc<Self>, r: Result<Option<glib::Variant>, String>) {
        let nets = match r {
            Ok(Some(v)) => v.child_value(0),
            Ok(None) => return,
            Err(e) => {
                say(&self.scan_msg, &e, true);
                return;
            }
        };
        let n = nets.n_children();
        say(&self.scan_msg, &if n > 0 { format!("{n} networks found: tap one to use it") } else { "no networks found".into() }, false);
        for i in 0..n {
            let d = glib::VariantDict::new(Some(&nets.child_value(i)));
            let get_s = |k: &str| d.lookup_value(k, None).and_then(|v| v.str().map(String::from)).unwrap_or_default();
            let get_u = |k: &str| d.lookup_value(k, None).and_then(|v| v.get::<u32>()).unwrap_or(0);
            let long = get_s("operator-long");
            let code = get_s("operator-code");
            let shown = if long.is_empty() { get_s("operator-short") } else { long };
            let name = named(&shown, &code, &self.carriers);
            let name = if name.is_empty() { "?".to_string() } else { name };
            let status = get_u("status");
            let label = format!("{name}  {}  ({})", modem::access_text(get_u("access-technology")), modem::availability_text(status));
            let b = GlassButton::new(Some(&label)).with_height(50).with_text_size(17).with_kind(if status == 2 { "lit" } else { "" });
            b.set_sensitive(status != 3);
            let w = Rc::downgrade(self);
            b.connect_clicked(move |_| {
                if let Some(s) = w.upgrade() {
                    s.register(&code)
                }
            });
            self.found.append(&b);
        }
    }

    fn register(self: &Rc<Self>, code: &str) {
        if !self.radio_enabled() {
            say(&self.scan_msg, "turn the radio on first (Modem)", true);
            return;
        }
        say(&self.scan_msg, &format!("registering{}…", if code.is_empty() { " automatically".into() } else { format!(" with {code}") }), false);
        let w = Rc::downgrade(self);
        self.mm.call(
            I_3GPP,
            "Register",
            Some((code,).to_variant()),
            180_000,
            Some(Box::new(move |r| {
                if let Some(s) = w.upgrade() {
                    match r {
                        Ok(_) => say(&s.scan_msg, "registered", false),
                        Err(e) => say(&s.scan_msg, &e, true),
                    }
                }
            })),
        );
    }

    /// what the phone uses for this SIM's network, and where it came from
    fn show_apns(&self, code: &str) {
        *self.apn_code.borrow_mut() = code.to_string();
        let set = |k: &str, t: &str| self.apn_rows[k].set_text(t);
        if !(5..=6).contains(&code.len()) {
            for k in ["Carrier", "Data", "IMS (calls, texts)"] {
                set(k, "—");
            }
            return;
        }
        let c = titan_carrier::Carrier::new(&code[..3], &code[3..]);
        let from = |src: &str| match src {
            "override" => "set here",
            "database" => "database",
            "standard" => "standard",
            _ => "unknown",
        };
        set("Carrier", &format!("{} ({code})", c.name.as_deref().unwrap_or("unknown")));
        set("Data", &match &c.data_apn {
            Some(a) => format!("{a} · {}", from(c.data_apn_source)),
            None => "none known: set one below".into(),
        });
        set("IMS (calls, texts)", &format!("{} · {}", c.ims_apn, from(c.ims_apn_source)));
    }

    /// The entries into /etc/titan/carrier.conf for this network (titan-net apn, as root), or
    /// both back to what the phone finds (`reset`); an empty entry leaves that one as it is
    fn save_apn(self: &Rc<Self>, reset: bool) {
        let code = self.apn_code.borrow().clone();
        if code.is_empty() {
            say(&self.apn_msg, "no SIM network code yet (is the SIM in and unlocked?)", true);
            return;
        }
        let mut jobs: Vec<(&'static str, String)> = vec![];
        for (which, e) in [("data", &self.apn_data), ("ims", &self.apn_ims)] {
            let t = e.text().trim().to_string();
            if reset {
                jobs.push((which, "default".into()));
            } else if !t.is_empty() {
                if !titan_carrier::valid_apn(&t) {
                    say(&self.apn_msg, &format!("not an APN: {t} (letters, digits, dots and hyphens)"), true);
                    return;
                }
                jobs.push((which, t));
            }
        }
        if jobs.is_empty() {
            say(&self.apn_msg, "type an APN to change, or Use defaults", true);
            return;
        }
        say(&self.apn_msg, "saving…", false);
        self.apn_job(code, jobs);
    }

    fn apn_job(self: &Rc<Self>, code: String, mut jobs: Vec<(&'static str, String)>) {
        let Some((which, value)) = jobs.pop() else {
            self.apn_data.set_text("");
            self.apn_ims.set_text("");
            self.show_apns(&code);
            say(&self.apn_msg, "saved: taken when the modem next starts (Modem: Restart modem)", false);
            return;
        };
        let w = Rc::downgrade(self);
        let argv = ["titan-net".to_string(), "apn".into(), code.clone(), which.into(), value];
        let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
        run_async(&argv, move |ok, out| {
            let Some(s) = w.upgrade() else { return };
            if ok {
                s.apn_job(code, jobs);
            } else {
                say(&s.apn_msg, if out.is_empty() { "could not save" } else { &out }, true);
            }
        });
    }
}

fn main() -> glib::ExitCode {
    app::run("org.titanpocket.phonesettings", Some("titan-phone-settings"), |app| {
        let s = Settings::new(app);
        let win = s.win.clone();
        // the window holds the app (its widgets hold only weak references to it)
        unsafe { win.set_data("titan-phone-settings", s) };
        win
    })
}
