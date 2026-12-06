//! titan-dialer (Rust): the phone. A keypad, voice calls and USSD codes, replacing the Python
//! titan-dialer (docs/modem.md, "Phone apps"); the same behaviour, plus the proximity sensor.
//!
//! - A number calls it: through titan-ims (VoLTE) while it's registered, else ModemManager's
//!   Voice interface. A code that starts with * or # and ends with # is USSD (through titan-ims
//!   over IMS while it's registered, else ModemManager's Ussd); the network's answer is shown,
//!   and a menu's reply goes back in the same session. *#06# shows the IMEI,
//!   on the screen only.
//! - Calls: hang up, answer or decline, mute, the output (the loudspeaker, or a Bluetooth
//!   headset through titan-hfp: Headset, Phone, Speaker), DTMF from the keypad. titan-ims
//!   has its calls' sound; ModemManager calls get titan-call-audio while active.
//! - Incoming calls ring here (a quiet tone, the vibration motor); titan-call-watch starts the
//!   app when one comes in.
//! - Proximity: while a call is up on the earpiece (dialing, ringing out or active; not on the
//!   loudspeaker or a headset, not while one rings in), holding the phone to the ear darkens the
//!   panel and the app ignores touches; taking it away lights it again (src/proximity.rs).
//! - Emergency numbers: 911 and 112, and the list the network gives the modem (+CEN2), which
//!   titan-ims keeps in EMERGENCY_LIST.
//! - Recents and Contacts (src/people.rs): the call log titan-call-watch keeps and the contacts
//!   (titan-contacts, synced with the Accounts app's accounts over CardDAV); a number that's a
//!   contact's shows their name on the keypad and on the call screen.
//! - The look is titan-ui's (the app frame, glass buttons, the water theme), as the other apps.
mod modem;
mod people;
mod proximity;
mod sound;

use gtk::prelude::*;
use gtk::{gdk, glib};
use modem::{Client, Event};
use std::cell::{Cell, RefCell};
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::time::{Duration, Instant};
use titan_ui::{app, assets, frame, frame::AppWindow, glass::GlassButton, nav::NavSlider, theme, water};

// the app's own text sizes over the theme (theme4.css: the colours, the font)
/// the call statistics' rows (update_stats() fills them in this order)
const STAT_KEYS: [&str; 7] = ["Codec", "Packets", "Loss", "Jitter", "Buffer", "Concealed", "Echo canceller"];

const CSS: &str = "
.number { font-size: 44px; font-weight: bold; }
.number-hint { font-size: 18px; color: @titan_dim; }
.call-number { font-size: 40px; font-weight: bold; }
.call-sub { font-size: 19px; color: @titan_dim; }
.match { font-size: 21px; color: @titan_accent; }
.call-state { font-size: 22px; color: @titan_accent; }
.handle { background: rgba(255, 255, 255, 0.75); border-radius: 4px; min-height: 8px; min-width: 72px; box-shadow: 0 1px 4px rgba(0, 0, 0, 0.35); }
.handle-area { min-height: 26px; min-width: 140px; }
.stat-key { font-size: 15px; color: @titan_dim; }
.stat-val { font-size: 15px; }
.badge { font-size: 19px; font-weight: bold; }
.badge-ok { color: #7CE38B; }
.badge-bad { color: #FF6B7A; }
.badge-none { color: @titan_dim; }
.call-time { font-size: 30px; font-family: 'IBM Plex Mono', monospace; }
.ussd-code { font-size: 18px; color: @titan_dim; }
.ussd-text { font-size: 22px; }
.err { color: #FF6B7A; }
.shield { background: black; }
entry { min-height: 52px; font-size: 22px; }
";
/// the network's emergency numbers (+CEN2), written by titan-ims: "number category" a line
const EMERGENCY_LIST: &str = "/var/lib/titan-modem/emergency-numbers";
const SETTINGS: &str = "/usr/local/bin/titan-phone-settings";
const KEYS: [&str; 12] = ["1", "2", "3", "4", "5", "6", "7", "8", "9", "*", "0", "#"];
/// the tabs' pages, in the navigation's order
const TAB_PAGES: [&str; 3] = ["dial", "recents", "contacts"];
const CONTACTS_ICON: &str = "M6 3h12a1 1 0 0 1 1 1v16a1 1 0 0 1-1 1H6a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1zM12 8.5a2.5 2.5 0 1 1 0 5a2.5 2.5 0 0 1 0-5zM8 17.5a4 4 0 0 1 8 0";
const RING_EVERY: Duration = Duration::from_millis(2500);
/// near this long before the screen goes dark (a hand passing over doesn't blank it)
const NEAR_DELAY: Duration = Duration::from_millis(250);

fn is_ussd(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 2
        && (b[0] == b'*' || b[0] == b'#')
        && b[b.len() - 1] == b'#'
        && b.iter().all(|c| c.is_ascii_digit() || *c == b'*' || *c == b'#')
}

fn is_emergency(n: &str) -> bool {
    let list = std::fs::read_to_string(EMERGENCY_LIST).unwrap_or_default();
    is_emergency_in(n, &list)
}

/// 911 and 112 always (3GPP TS 22.101), and the network's list
fn is_emergency_in(n: &str, list: &str) -> bool {
    let digits: String = n.chars().filter(|c| c.is_ascii_digit()).collect();
    digits == "911"
        || digits == "112"
        || list.lines().filter(|l| !l.starts_with('#')).filter_map(|l| l.split_whitespace().next()).any(|e| e == digits)
}

fn open_settings() {
    let _ = Command::new(SETTINGS).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map(|mut c| {
        std::thread::spawn(move || c.wait());
    });
}

fn label(text: &str, class: &str) -> gtk::Label {
    theme::label(text, if class.is_empty() { &[] } else { std::slice::from_ref(&class) }, 0.5)
}

/// twelve glass keys; `pressed(key)` for each, and 0 held for +
fn keypad(height: i32, small: bool, pressed: impl Fn(&str) + 'static) -> gtk::Grid {
    let g = gtk::Grid::new();
    g.set_row_spacing(8);
    g.set_column_spacing(8);
    g.set_column_homogeneous(true);
    let pressed = Rc::new(pressed);
    let held = Rc::new(Cell::new(false));
    for (i, k) in KEYS.iter().enumerate() {
        let b = GlassButton::new(Some(k)).with_height(height).with_text_size(if small { 22 } else { 30 });
        b.set_hexpand(true);
        let (p, h, key) = (pressed.clone(), held.clone(), *k);
        b.connect_clicked(move |_| {
            if !h.replace(false) {
                p(key)
            }
        });
        // held: 0 for +, 1 for voicemail
        if *k == "0" || *k == "1" {
            let lp = gtk::GestureLongPress::new();
            let (p, h) = (pressed.clone(), held.clone());
            let held_key = if *k == "0" { "+" } else { modem::VOICEMAIL };
            lp.connect_pressed(move |_, _, _| {
                h.set(true);
                p(held_key);
            });
            b.add_controller(lp);
        }
        g.attach(&b, (i % 3) as i32, (i / 3) as i32, 1, 1);
    }
    g
}

struct App {
    window: AppWindow,
    mm: Rc<Client>,
    stack: gtk::Stack,
    shield: gtk::Box,
    /// Keypad, Recents, Contacts
    tabs: NavSlider,
    quiet_tabs: Cell<bool>,
    people: RefCell<Option<Rc<people::People>>>,
    // dial page
    num_label: gtk::Label,
    /// the number's contact, or one whose number holds the digits typed (a tap fills it in)
    matched: gtk::Label,
    suggest: GlassButton,
    suggested: RefCell<Option<String>>,
    hint: gtk::Label,
    fix: GlassButton,
    call_btn: GlassButton,
    // call page
    call_number: gtk::Label,
    /// under a contact's name: the number and its kind
    call_sub: gtk::Label,
    call_badge: gtk::Label,
    /// the drawer the call card pulls down (its handle on the card's edge): a navigation bar
    /// between the call's sound statistics and the voice effect, the two pages, the values
    /// (STAT_KEYS' order)
    stats: gtk::Revealer,
    drawer_tabs: NavSlider,
    drawer_pages: gtk::Stack,
    stat_vals: Vec<gtk::Label>,
    call_state: gtk::Label,
    call_time: gtk::Label,
    dtmf: gtk::Grid,
    toggles: gtk::Box,
    mute_btn: GlassButton,
    speaker_btn: GlassButton,
    keypad_btn: GlassButton,
    answer_btn: GlassButton,
    hangup_btn: GlassButton,
    hold_btn: GlassButton,
    /// a second call from the keypad during a call ("Add"), and the calls merged into a conference
    add_btn: GlassButton,
    adding: Cell<bool>,
    other_merge: GlassButton,
    merging: Cell<bool>,
    /// the calls merged: dropped quietly as the network ends them
    pre_merge: RefCell<Vec<String>>,
    // the second call: waiting to be answered, or on hold
    other_box: gtk::Box,
    other_label: gtk::Label,
    other_answer: GlassButton,
    other_decline: GlassButton,
    other_swap: GlassButton,
    other_path: RefCell<Option<String>>,
    // USSD page
    ussd_code_label: gtk::Label,
    ussd_text: gtk::Label,
    reply_row: gtk::Box,
    reply: gtk::Entry,

    number: RefCell<String>,
    call_path: RefCell<Option<String>>,
    call_started: Cell<Option<Instant>>,
    audio: RefCell<Option<Child>>,
    device: RefCell<&'static str>,
    muted: Cell<bool>,
    ring_id: RefCell<Option<glib::SourceId>>,
    rings: RefCell<Vec<Child>>,
    ussd_code: RefCell<String>,
    /// the USSD session is titan-ims's (over IMS), not ModemManager's
    ussd_ims: Cell<bool>,
    prox: RefCell<Option<proximity::Proximity>>,
    screen: RefCell<proximity::Screen>,
    near_timer: RefCell<Option<glib::SourceId>>,
    ignore_toggle: Cell<bool>,
    /// the call's sound was on the Bluetooth headset (to see the headset hand it back)
    bt_was: Cell<bool>,
    /// the voice effect (titan-ims voicefx, the drawer's Voice page): the pitch slider and its
    /// value, the octave buttons (-1, 0, +1), the setting, a pending send
    voice_scale: gtk::Scale,
    voice_value: gtk::Label,
    octave_btns: Vec<GlassButton>,
    voice: Cell<(f64, i64)>,
    voice_send: RefCell<Option<glib::SourceId>>,
    /// the number on the call page (an emergency call gets no voice effect)
    call_peer: RefCell<String>,
    /// dialing: the call's path isn't known yet
    outgoing: Cell<bool>,
}

impl App {
    fn page(&self) -> String {
        self.stack.visible_child_name().map(|s| s.to_string()).unwrap_or_default()
    }

    // ---- the modem's state ----

    fn refresh(self: &Rc<Self>) {
        self.window.header().set_subtitle(Some(&self.mm.status_line()));
        if self.page() == "dial" {
            self.show_number();
        }
        if self.mm.prop_u32(modem::I_USSD, "State") == Some(modem::USSD_USER_RESPONSE) && self.page() == "ussd" {
            let req = self.mm.prop_str(modem::I_USSD, "NetworkRequest");
            if !req.is_empty() {
                self.ussd_text.set_text(&req);
                self.reply_row.set_visible(true);
            }
        }
    }

    /// what stops a call: (hint, button label)
    fn fix_needed(&self) -> Option<(String, &'static str)> {
        if self.mm.ims_on.get() {
            return None; // VoLTE calls don't need ModemManager's voice
        }
        if !self.mm.present() {
            return Some(("The modem is off".into(), "Phone settings"));
        }
        match self.mm.state() {
            Some(modem::STATE_LOCKED) => Some(("The SIM is locked".into(), "Unlock SIM")),
            Some(modem::STATE_FAILED) => Some((self.mm.status_line(), "Phone settings")),
            Some(s) if s < modem::STATE_ENABLED => Some(("Flight mode: the radio is off".into(), "Turn radio on")),
            _ => None,
        }
    }

    fn fix_action(self: &Rc<Self>) {
        match self.fix_needed() {
            Some((_, "Turn radio on")) => {
                self.hint.set_text("turning the radio on…");
                let h = self.hint.clone();
                self.mm.call(
                    modem::I_MODEM,
                    "Enable",
                    Some((true,).to_variant()),
                    120000,
                    Some(Box::new(move |r| h.set_text(&r.err().unwrap_or_else(|| "radio on".into())))),
                    None,
                );
            }
            _ => open_settings(),
        }
    }

    // ---- dialing ----

    fn show_number(&self) {
        let n = self.number.borrow().clone();
        self.num_label.set_text(if n.is_empty() { " " } else { &n });
        // who it is, or who it might be
        let people = self.people.borrow().clone();
        let m = people.as_ref().and_then(|p| p.lookup(&n));
        let sug = if m.is_none() && !is_ussd(&n) { people.as_ref().and_then(|p| p.suggest(&n)) } else { None };
        self.matched.set_text(&m.map(|m| format!("{} · {}", m.name, m.label)).unwrap_or_default());
        self.matched.set_visible(!self.matched.text().is_empty());
        match sug {
            Some((name, num)) => {
                self.suggest.set_label(Some(&format!("{name}  {}", titan_contacts::phone::pretty(&num))));
                self.suggest.set_visible(true);
                *self.suggested.borrow_mut() = Some(num);
            }
            None => {
                self.suggest.set_visible(false);
                self.suggested.borrow_mut().take();
            }
        }
        let need = self.fix_needed();
        self.fix.set_visible(need.is_some());
        if let Some((hint, btn)) = need {
            self.fix.set_label(Some(btn));
            self.hint.set_text(&hint);
        } else if is_ussd(&n) {
            self.hint.set_text("USSD code: the answer comes from the network");
        } else if n.is_empty() && self.mm.voicemail.get() > 0 {
            let v = self.mm.voicemail.get();
            self.hint.set_text(&format!("{v} new voicemail{}: hold 1 to listen", if v == 1 { "" } else { "s" }));
        } else if n.is_empty() && people.as_ref().is_some_and(|p| p.unseen_missed() > 0) {
            let v = people.as_ref().map(|p| p.unseen_missed()).unwrap_or(0);
            self.hint.set_text(&format!("{v} missed call{}: see Recents", if v == 1 { "" } else { "s" }));
        } else if is_emergency(&n) {
            self.hint.set_text("emergency number: calling it is untested, use another phone if you can");
        } else {
            self.hint.set_text("");
        }
        self.call_btn.set_label(Some(if is_ussd(&n) { "Send" } else { "Call" }));
    }

    fn press(self: &Rc<Self>, key: &str) {
        if self.page() != "dial" {
            return;
        }
        if key == modem::VOICEMAIL {
            if self.number.borrow().is_empty() {
                self.dial(modem::VOICEMAIL);
            }
            return;
        }
        let mut n = self.number.borrow_mut();
        if n.chars().count() < 40 {
            n.push_str(key);
        }
        drop(n);
        self.show_number();
    }

    fn delete(&self) {
        self.number.borrow_mut().pop();
        self.show_number();
    }

    fn go(self: &Rc<Self>) {
        let n = self.number.borrow().trim().to_string();
        if n.is_empty() {
            return;
        }
        if n == "*#06#" {
            let mut imei = self.mm.prop_str(modem::I_3GPP, "Imei");
            if imei.is_empty() {
                imei = self.mm.prop_str(modem::I_MODEM, "EquipmentIdentifier");
            }
            let text = if imei.is_empty() { "not available (the modem is off)".to_string() } else { imei };
            self.show_ussd(&n, &format!("IMEI\n{text}"));
            return;
        }
        // an emergency number goes through whatever the SIM or registration says
        if !is_emergency(&n) {
            if let Some((hint, _)) = self.fix_needed() {
                self.hint.set_text(&hint);
                return;
            }
        }
        if is_ussd(&n) {
            self.ussd_start(&n);
        } else {
            self.dial(&n);
        }
    }

    fn dial(self: &Rc<Self>, n: &str) {
        let sos = is_emergency(n);
        // "Add": the call up becomes the second line (titan-ims puts it on hold)
        if self.adding.replace(false) && !sos {
            if let Some(p) = self.call_path.borrow_mut().take() {
                *self.other_path.borrow_mut() = Some(p);
            }
        }
        // an emergency call is tried whatever the state: titan-ims's emergency instance, the modem
        if !sos && !self.mm.has(modem::I_VOICE) {
            self.hint.set_text("no voice calls: titan-ims isn't registered and ModemManager offers none");
            return;
        }
        *self.call_path.borrow_mut() = None;
        self.outgoing.set(true);
        // no emergency registration yet (docs/modem.md, "IMS")
        let state = if is_emergency(n) { "emergency calling is untested: use another phone if you can" } else { "calling…" };
        self.show_call_page(if n == modem::VOICEMAIL { "Voicemail" } else { n }, state, false);
        let me = self.clone();
        let place: fn(&Rc<Client>, &str, modem::DialDone) = if sos { Client::dial_emergency } else { Client::dial };
        place(
            &self.mm,
            n,
            Box::new(move |r| match r {
                Ok(path) => {
                    *me.call_path.borrow_mut() = Some(path);
                    me.update_call();
                }
                Err(e) => {
                    me.outgoing.set(false);
                    me.update_proximity();
                    me.call_state.set_text(&format!("call failed: {e}"));
                    me.call_state.add_css_class("err");
                    let m = me.clone();
                    glib::timeout_add_local_once(Duration::from_secs(3), move || m.back_to_dial());
                }
            }),
        );
    }

    // ---- calls ----

    fn show_call_page(self: &Rc<Self>, number: &str, state: &str, incoming: bool) {
        self.show_caller(number);
        *self.call_peer.borrow_mut() = number.to_string();
        self.set_voice_offered(false); // start_audio offers it for a call through titan-ims
        self.show_drawer(None);
        self.call_badge.set_visible(false); // update_badge() sets it for an incoming call
        self.call_state.set_text(state);
        self.call_state.remove_css_class("err");
        self.call_time.set_text("");
        self.answer_btn.set_visible(incoming);
        self.hangup_btn.set_label(Some(if incoming { "Decline" } else { "Hang up" }));
        self.toggles.set_visible(!incoming);
        self.ignore_toggle.set(true);
        self.mute_btn.set_active(false);
        self.speaker_btn.set_active(false);
        self.keypad_btn.set_active(false);
        self.hold_btn.set_active(false);
        self.ignore_toggle.set(false);
        self.hold_btn.set_visible(false);
        // a Bluetooth headset takes the call, as on other phones
        *self.device.borrow_mut() = if self.mm.bt_headset().is_empty() { "earpiece" } else { "bluetooth" };
        self.show_output();
        self.dtmf.set_visible(false);
        self.muted.set(false);
        self.stack.set_visible_child_name("call");
        self.window.present();
        self.update_proximity();
    }

    /// the call card's top: a contact's name with the number under it, else the number
    fn show_caller(&self, number: &str) {
        let m = self.people.borrow().as_ref().and_then(|p| p.lookup(number));
        match m {
            Some(m) => {
                self.call_number.set_text(&m.name);
                self.call_sub.set_text(&format!("{} · {}", m.label, titan_contacts::phone::pretty(number)));
                self.call_sub.set_visible(true);
            }
            None => {
                self.call_number.set_text(if number.is_empty() { "unknown number" } else { number });
                self.call_sub.set_visible(false);
            }
        }
    }

    /// a number called from Recents or Contacts: through the keypad's checks (radio, SIM,
    /// emergency numbers), so whatever stops it shows there
    fn call_from_list(self: &Rc<Self>, n: &str) {
        if self.call_path.borrow().is_some() || self.outgoing.get() {
            return; // a call is up already
        }
        *self.number.borrow_mut() = n.chars().filter(|c| c.is_ascii_digit() || matches!(c, '+' | '*' | '#')).collect();
        self.stack.set_visible_child_name("dial");
        self.show_number();
        self.go();
    }

    /// the stack's page changed: the tabs show on the three main pages only
    fn page_changed(self: &Rc<Self>) {
        let page = self.page();
        let tab = TAB_PAGES.iter().position(|p| *p == page);
        self.tabs.set_visible(tab.is_some());
        if let Some(i) = tab {
            if self.tabs.index() != i {
                self.quiet_tabs.set(true);
                self.tabs.select(i as i64, 0.0);
                self.quiet_tabs.set(false);
            }
            if let Some(p) = self.people.borrow().clone() {
                p.shown_tab(&page);
            }
            if page == "dial" {
                self.show_number();
            }
        }
    }

    fn on_event(self: &Rc<Self>, e: Event) {
        match e {
            Event::Changed => self.refresh(),
            Event::Ussd(state, text) => self.ussd_ims_event(&state, &text),
            Event::EmergencyConnecting => {
                if self.page() == "call" && self.call_path.borrow().is_none() {
                    self.call_state.set_text("connecting to emergency services…");
                }
            }
            Event::EmergencyFallback(n) => {
                if n.is_empty() || self.call_path.borrow().is_some() {
                    return;
                }
                // over IMS it failed: the modem tries on its own (any network that will take it)
                self.outgoing.set(true);
                self.show_call_page(&n, "trying the modem's emergency call…", false);
                let me = self.clone();
                self.mm.dial_modem(&n, Box::new(move |r| match r {
                    Ok(path) => {
                        *me.call_path.borrow_mut() = Some(path);
                        me.update_call();
                    }
                    Err(e) => {
                        me.outgoing.set(false);
                        me.call_state.set_text(&format!("emergency call failed: {e}. Use another phone if you can."));
                        me.call_state.add_css_class("err");
                        me.update_proximity();
                    }
                }));
            }
            Event::CallAdded(path) => {
                let st = self.mm.call_state(&path);
                // the conference titan-ims placed for a merge: it takes the screen
                if self.merging.get() && !self.mm.call_incoming(&path) && Client::is_ims(&path) {
                    self.merging.set(false);
                    *self.call_path.borrow_mut() = Some(path.clone());
                    self.other_path.borrow_mut().take();
                    self.call_number.set_text("Conference");
                    self.call_sub.set_visible(false);
                    self.call_state.set_text("joining the conference…");
                    self.update_other();
                    self.update_call();
                    return;
                }
                // an emergency call titan-ims placed again by another path: it takes the screen
                let num = self.mm.call_number(&path);
                if !self.mm.call_incoming(&path) && self.call_path.borrow().is_none() && is_emergency(&num) {
                    *self.call_path.borrow_mut() = Some(path.clone());
                    self.outgoing.set(true);
                    self.show_call_page(&num, "calling emergency services…", false);
                    self.update_call();
                    return;
                }
                if !self.mm.call_incoming(&path) || !(st == modem::CALL_RINGING_IN || st == modem::CALL_WAITING) {
                    return;
                }
                if self.call_path.borrow().is_some() {
                    // call waiting: titan-ims beeps in the call; answering holds the call up
                    if self.other_path.borrow().is_none() && Client::is_ims(&path) {
                        *self.other_path.borrow_mut() = Some(path);
                        self.update_other();
                    }
                    return;
                }
                *self.call_path.borrow_mut() = Some(path.clone());
                let num = self.mm.call_number(&path);
                self.show_call_page(&num, "incoming call", true);
                self.update_badge(Some(&path));
                self.start_ringing();
            }
            Event::CallState(path) => {
                if self.call_path.borrow().as_deref() == Some(path.as_str()) {
                    self.update_call();
                } else if self.other_path.borrow().as_deref() == Some(path.as_str()) {
                    self.update_other();
                }
            }
            Event::Voice(p, o) => {
                // titan-ims's setting (set here, or back to none when the calls ended)
                if self.voice_send.borrow().is_none() {
                    self.voice.set((p, o));
                    self.show_voice();
                }
            }
            Event::Bt => {
                let in_call = self.call_started.get().is_some();
                let audio = self.mm.bt_audio();
                let cur = *self.device.borrow();
                if self.mm.bt_headset().is_empty() && cur == "bluetooth" {
                    *self.device.borrow_mut() = "earpiece";
                } else if in_call && audio && cur != "bluetooth" {
                    // the headset took the call's sound (its button)
                    *self.device.borrow_mut() = "bluetooth";
                } else if in_call && !audio && self.bt_was.get() && cur == "bluetooth" {
                    // and handed it back to the phone
                    *self.device.borrow_mut() = sound::wired_device();
                }
                self.bt_was.set(audio);
                self.show_output();
                self.update_proximity();
            }
            Event::Media(path) => {
                if self.call_path.borrow().as_deref() == Some(path.as_str()) {
                    self.update_stats();
                }
            }
            Event::CallRemoved(path) => {
                // a merged call the network ended: it's in the conference now
                let merged = self.pre_merge.borrow().iter().position(|p| *p == path);
                if let Some(i) = merged {
                    self.pre_merge.borrow_mut().remove(i);
                    self.mm.delete_call(&path);
                    return;
                }
                if self.call_path.borrow().as_deref() == Some(path.as_str()) && !self.pre_merge.borrow().is_empty() {
                    // the conference failed: the two calls come back
                    let olds: Vec<String> = self.pre_merge.borrow_mut().drain(..).collect();
                    self.mm.delete_call(&path);
                    *self.call_path.borrow_mut() = olds.first().cloned();
                    *self.other_path.borrow_mut() = olds.get(1).cloned();
                    if let Some(p) = olds.first() {
                        self.show_caller(&self.mm.call_number(p));
                    }
                    self.update_call();
                    self.call_state.set_text("couldn't merge the calls");
                    self.update_other();
                    return;
                }
                if self.call_path.borrow().as_deref() == Some(path.as_str()) {
                    self.end_call("call ended");
                } else if self.other_path.borrow().as_deref() == Some(path.as_str()) {
                    self.other_path.borrow_mut().take();
                    self.mm.delete_call(&path);
                    self.update_other();
                }
            }
        }
    }

    /// The card's drawer open on a page (0 the call's statistics, 1 the voice effect), or
    /// closed. The keypad and the drawer don't fit together: opening one closes the other.
    fn show_drawer(&self, page: Option<usize>) {
        if let Some(i) = page {
            let i = if self.drawer_tabs.is_visible() { i.min(1) } else { 0 };
            if self.drawer_tabs.index() != i {
                self.ignore_toggle.set(true); // select() emits "changed" at once
                self.drawer_tabs.select(i as i64, 0.0);
                self.ignore_toggle.set(false);
            }
            self.drawer_pages.set_visible_child_name(if i == 1 { "voice" } else { "info" });
            self.keypad_btn.set_active(false);
        }
        self.stats.set_reveal_child(page.is_some());
        self.update_stats();
    }

    /// the voice effect offered (titan-ims's calls, never an emergency call): the drawer's
    /// navigation bar, without which it shows the statistics only
    fn set_voice_offered(&self, on: bool) {
        // (a titan-ims without the voice changer: never)
        let on = on && self.mm.voice_fx.get();
        self.drawer_tabs.set_visible(on);
        if !on && self.drawer_tabs.index() != 0 {
            self.ignore_toggle.set(true);
            self.drawer_tabs.select(0, 0.0);
            self.ignore_toggle.set(false);
            self.drawer_pages.set_visible_child_name("info");
        }
    }

    /// The pull-down statistics: titan-ims's latest `media` event for the call on screen
    fn update_stats(&self) {
        if !self.stats.reveals_child() {
            return;
        }
        let path = self.call_path.borrow().clone();
        let v = path.as_deref().and_then(|p| self.mm.call_media(p));
        let Some(v) = v else {
            for (i, l) in self.stat_vals.iter().enumerate() {
                l.set_text(if i == 0 { "no statistics yet (the sound starts when the call does)" } else { "—" });
            }
            return;
        };
        let n = |k: &str| v[k].as_f64().unwrap_or(0.0);
        let (sent, received, expected) = (n("sent"), n("received"), n("expected"));
        let lost = (expected - received).max(0.0);
        let loss = if expected > 0.0 { format!("{:.1} % ({} of {})", 100.0 * lost / expected, lost as u64, expected as u64) } else { "—".into() };
        let buffered = n("buffered");
        let vals = [
            v["codec"].as_str().unwrap_or("?").to_string(),
            format!("{} sent · {} received", sent as u64, received as u64),
            loss,
            format!("{:.1} ms", n("jitter_ms")),
            format!("{} frames ({} ms)", buffered as u64, (buffered * 20.0) as u64),
            format!("{} frames, {} silence", n("concealed") as u64, n("silent") as u64),
            if v["echo_canceller"].as_bool().unwrap_or(false) { "on".into() } else { "off".into() },
        ];
        for (l, t) in self.stat_vals.iter().zip(vals.iter()) {
            l.set_text(t);
        }
    }

    /// The badge under the number: what the network said of an incoming caller's number
    fn update_badge(&self, path: Option<&str>) {
        let (v, a) = path.filter(|p| self.mm.call_incoming(p)).map(|p| self.mm.call_verification(p)).unwrap_or_default();
        let (text, class) = match v.as_str() {
            "passed" => (if a.is_empty() { "✓ Verified number".to_string() } else { format!("✓ Verified number ({a})") }, "badge-ok"),
            "failed" => ("⚠ Failed verification: may be spoofed".to_string(), "badge-bad"),
            "none" => ("Not verified".to_string(), "badge-none"),
            _ => (String::new(), ""),
        };
        for c in ["badge-ok", "badge-bad", "badge-none"] {
            self.call_badge.remove_css_class(c);
        }
        if !class.is_empty() {
            self.call_badge.add_css_class(class);
        }
        self.call_badge.set_text(&text);
        self.call_badge.set_visible(!text.is_empty());
    }

    fn update_call(self: &Rc<Self>) {
        let Some(path) = self.call_path.borrow().clone() else { return };
        self.update_badge(Some(&path));
        let st = self.mm.call_state(&path);
        if st == modem::CALL_TERMINATED {
            self.end_call("call ended");
            return;
        }
        if st == modem::CALL_ACTIVE {
            self.stop_ringing();
            self.answer_btn.set_visible(false);
            self.hangup_btn.set_label(Some("Hang up"));
            self.toggles.set_visible(true);
            if self.call_started.get().is_none() {
                self.call_started.set(Some(Instant::now()));
                self.tick();
                self.start_audio();
            }
        }
        let raw = self.mm.ims_raw_state(&path);
        self.call_state.set_text(match raw.as_str() {
            "remote-held" => "the other side put you on hold",
            "resuming" => "taking off hold…",
            _ => modem::call_state_text(st),
        });
        if st == modem::CALL_HELD || st == modem::CALL_ACTIVE {
            self.ignore_toggle.set(true);
            self.hold_btn.set_active(st == modem::CALL_HELD);
            self.ignore_toggle.set(false);
        }
        self.hold_btn.set_visible(Client::is_ims(&path) && self.call_started.get().is_some());
        self.add_btn.set_visible(Client::is_ims(&path) && self.call_started.get().is_some() && self.other_path.borrow().is_none());
        self.update_proximity();
    }

    /// The second call's line: waiting (answer, decline) or on hold (swap)
    fn update_other(&self) {
        let Some(p) = self.other_path.borrow().clone() else {
            self.other_box.set_visible(false);
            return;
        };
        let num = self.mm.call_number(&p);
        let num = match self.people.borrow().as_ref().and_then(|x| x.lookup(&num)) {
            Some(m) => m.name,
            None if num.is_empty() => "unknown number".to_string(),
            None => num,
        };
        let st = self.mm.call_state(&p);
        let waiting = st == modem::CALL_WAITING || st == modem::CALL_RINGING_IN;
        let mark = match self.mm.call_verification(&p).0.as_str() {
            "passed" if self.mm.call_incoming(&p) => "✓ ",
            "failed" if self.mm.call_incoming(&p) => "⚠ ",
            _ => "",
        };
        self.other_label.set_text(&if waiting { format!("Waiting: {mark}{num}") } else { format!("On hold: {mark}{num}") });
        self.other_answer.set_visible(waiting);
        self.other_decline.set_visible(waiting);
        self.other_swap.set_visible(!waiting);
        self.other_merge.set_visible(!waiting && Client::is_ims(&p));
        self.other_box.set_visible(true);
    }

    /// "Add": the keypad, for a second number; the call up stays (titan-ims holds it when the
    /// second is dialled). Back returns to the call.
    fn add_call(self: &Rc<Self>) {
        if self.call_path.borrow().is_none() || self.other_path.borrow().is_some() {
            return;
        }
        self.adding.set(true);
        self.stack.set_visible_child_name("dial");
        self.show_number();
        self.hint.set_text("adding a call: dial the second number (back returns to the call)");
    }

    /// Merge: the two calls into a conference (titan-ims); its call takes the screen once the
    /// network creates it
    fn merge(self: &Rc<Self>) {
        let (Some(a), Some(b)) = (self.call_path.borrow().clone(), self.other_path.borrow().clone()) else { return };
        *self.pre_merge.borrow_mut() = vec![a, b];
        self.merging.set(true);
        self.mm.merge();
        self.call_state.set_text("merging into a conference…");
        self.other_box.set_visible(false);
        // a call the network didn't move into the conference comes back on the second line
        let me = self.clone();
        glib::timeout_add_local_once(Duration::from_secs(20), move || {
            me.merging.set(false);
            let left: Vec<String> = me.pre_merge.borrow_mut().drain(..).filter(|p| me.mm.call_state(p) != modem::CALL_TERMINATED && Some(p) != me.call_path.borrow().as_ref()).collect();
            if let Some(p) = left.into_iter().next() {
                if me.other_path.borrow().is_none() {
                    *me.other_path.borrow_mut() = Some(p);
                    me.update_other();
                }
            }
        });
    }

    /// Answer the waiting call: the one up goes on hold (titan-ims) and the two change places
    fn answer_other(self: &Rc<Self>) {
        let Some(p) = self.other_path.borrow_mut().take() else { return };
        self.mm.call_method(&p, "Accept", None, None);
        let old = self.call_path.borrow_mut().replace(p.clone());
        *self.other_path.borrow_mut() = old;
        self.show_caller(&self.mm.call_number(&p));
        self.call_started.set(None);
        self.update_call();
        self.update_other();
    }

    fn decline_other(&self) {
        if let Some(p) = self.other_path.borrow().clone() {
            self.mm.call_method(&p, "Hangup", None, None);
        }
    }

    /// Swap: the held call comes back, the one up goes on hold
    fn swap(self: &Rc<Self>) {
        let Some(p) = self.other_path.borrow_mut().take() else { return };
        self.mm.swap();
        let old = self.call_path.borrow_mut().replace(p.clone());
        *self.other_path.borrow_mut() = old;
        self.show_caller(&self.mm.call_number(&p));
        self.update_call();
        self.update_other();
    }

    fn set_hold(&self, on: bool) {
        if let Some(p) = self.call_path.borrow().clone() {
            self.mm.call_method(&p, if on { "Hold" } else { "Resume" }, None, None);
        }
    }

    fn tick(self: &Rc<Self>) {
        let Some(t) = self.call_started.get() else { return };
        let s = t.elapsed().as_secs();
        self.call_time.set_text(&format!("{}:{:02}", s / 60, s % 60));
        let me = self.clone();
        glib::timeout_add_local_once(Duration::from_millis(500), move || me.tick());
    }

    fn answer(self: &Rc<Self>) {
        if let Some(p) = self.call_path.borrow().clone() {
            self.call_state.set_text("answering…");
            let cs = self.call_state.clone();
            self.mm.call_method(&p, "Accept", None, Some(Box::new(move |r| {
                if let Err(e) = r {
                    cs.set_text(&e);
                }
            })));
        }
    }

    fn hang_up(self: &Rc<Self>) {
        let Some(p) = self.call_path.borrow().clone() else {
            self.end_call("call ended");
            return;
        };
        self.call_state.set_text("hanging up…");
        let me = self.clone();
        self.mm.call_method(&p, "Hangup", None, Some(Box::new(move |r| me.end_call(&r.err().unwrap_or_else(|| "call ended".into())))));
    }

    fn end_call(self: &Rc<Self>, why: &str) {
        let path = self.call_path.borrow_mut().take();
        if let Some(other) = self.other_path.borrow_mut().take() {
            // the other call stays: it takes the screen (on hold until resumed, or still ringing)
            if let Some(p) = path {
                self.mm.delete_call(&p);
            }
            *self.call_path.borrow_mut() = Some(other.clone());
            let st = self.mm.call_state(&other);
            let ringing = st == modem::CALL_WAITING || st == modem::CALL_RINGING_IN;
            self.show_call_page(&self.mm.call_number(&other), if ringing { "incoming call" } else { "on hold: tap Hold to resume" }, ringing);
            if !ringing {
                self.call_started.set(Some(Instant::now()));
                self.toggles.set_visible(true);
                self.answer_btn.set_visible(false);
                self.hangup_btn.set_label(Some("Hang up"));
                self.update_call();
            } else {
                self.start_ringing();
            }
            self.update_other();
            return;
        }
        self.outgoing.set(false);
        self.stop_ringing();
        sound::stop(&mut self.audio.borrow_mut());
        self.call_started.set(None);
        self.update_proximity();
        if self.page() == "call" {
            self.call_state.set_text(why);
            let me = self.clone();
            glib::timeout_add_local_once(Duration::from_millis(1500), move || me.back_to_dial());
        }
        if let Some(p) = path {
            self.mm.delete_call(&p);
        }
    }

    fn back_to_dial(&self) {
        // not while another try (an emergency fallback) is on its way
        if self.call_path.borrow().is_none() && !self.outgoing.get() && self.page() == "call" {
            self.stack.set_visible_child_name("dial");
            self.show_number();
        }
    }

    fn send_dtmf(&self, key: &str) {
        if key.chars().count() != 1 {
            return; // a held key's meaning on the dial pad (voicemail), not a tone
        }
        if let Some(p) = self.call_path.borrow().clone() {
            if self.mm.call_state(&p) == modem::CALL_ACTIVE {
                self.mm.call_method(&p, "SendDtmf", Some(key), None);
            }
        }
    }

    // ---- the call's sound ----

    fn start_audio(self: &Rc<Self>) {
        sound::stop(&mut self.audio.borrow_mut());
        let path = self.call_path.borrow().clone().unwrap_or_default();
        // the headset only for IMS calls (titan-ims runs its codec), and while it's there
        let bt = Client::is_ims(&path) && !self.mm.bt_headset().is_empty();
        let cur = *self.device.borrow();
        if cur != "speaker" && !(cur == "bluetooth" && bt) {
            *self.device.borrow_mut() = sound::wired_device();
        }
        let dev = *self.device.borrow();
        self.show_output();
        // the voice effect: titan-ims's calls only, never an emergency call
        self.set_voice_offered(Client::is_ims(&path) && !is_emergency(&self.call_peer.borrow()));
        self.show_voice();
        if Client::is_ims(&path) {
            let route = if matches!(dev, "speaker" | "headphones" | "bluetooth") { dev } else { "earpiece" };
            self.mm.ims_send(serde_json::json!({"cmd": "route", "device": route}));
        } else {
            match sound::call_audio(dev) {
                Some(c) => *self.audio.borrow_mut() = Some(c),
                None => self.call_state.set_text("no call audio"),
            }
        }
        if self.muted.get() {
            self.set_mute(true);
        }
        self.update_proximity();
    }

    fn set_mute(&self, on: bool) {
        self.muted.set(on);
        let path = self.call_path.borrow().clone().unwrap_or_default();
        if Client::is_ims(&path) {
            self.mm.ims_send(serde_json::json!({"cmd": "mute", "on": on}));
        } else {
            sound::call_audio_mute(on);
        }
    }

    /// The output button: the loudspeaker on and off, or with a Bluetooth headset connected
    /// Headset -> Phone -> Speaker -> Headset
    fn next_output(self: &Rc<Self>) {
        let cur = *self.device.borrow();
        let next = if self.mm.bt_headset().is_empty() {
            if cur == "speaker" { "earpiece" } else { "speaker" }
        } else {
            match cur {
                "bluetooth" => "earpiece",
                "speaker" => "bluetooth",
                _ => "speaker",
            }
        };
        *self.device.borrow_mut() = next;
        self.show_output();
        if self.call_started.get().is_some() {
            self.start_audio();
        } else {
            self.update_proximity();
        }
    }

    /// The voice effect from the panel: shown at once, sent to titan-ims after the slider rests
    /// for a moment (each setting restarts its grains)
    fn set_voice(self: &Rc<Self>, pitch: f64, octave: i64) {
        self.voice.set((pitch, octave));
        self.show_voice();
        if let Some(id) = self.voice_send.borrow_mut().take() {
            id.remove();
        }
        let me = self.clone();
        let id = glib::timeout_add_local_once(Duration::from_millis(150), move || {
            me.voice_send.borrow_mut().take();
            let (p, o) = me.voice.get();
            me.mm.ims_send(serde_json::json!({"cmd": "voice", "pitch": p, "octave": o}));
        });
        *self.voice_send.borrow_mut() = Some(id);
    }

    /// the panel and the button as the setting is
    fn show_voice(&self) {
        let (p, o) = self.voice.get();
        self.ignore_toggle.set(true);
        self.voice_scale.set_value(p);
        for (i, b) in self.octave_btns.iter().enumerate() {
            b.set_active(i as i64 - 1 == o);
        }
        self.ignore_toggle.set(false);
        self.voice_value.set_text(&if p == 0.0 { "0".into() } else { format!("{p:+}") });
    }

    /// the output button's label and state for where the sound goes
    fn show_output(&self) {
        let headset = !self.mm.bt_headset().is_empty();
        let dev = *self.device.borrow();
        let label = match dev {
            "bluetooth" => "Headset",
            "speaker" => "Speaker",
            _ if headset => "Phone",
            _ => "Speaker",
        };
        self.ignore_toggle.set(true);
        self.speaker_btn.set_label(Some(label));
        self.speaker_btn.set_active(dev == "speaker" || dev == "bluetooth");
        self.ignore_toggle.set(false);
    }

    // ---- proximity ----

    /// the sensor runs while a call is up on the earpiece and not ringing in
    fn update_proximity(self: &Rc<Self>) {
        let path = self.call_path.borrow().clone();
        let st = path.as_deref().map(|p| self.mm.call_state(p)).unwrap_or(0);
        let outgoing_or_active = matches!(st, modem::CALL_DIALING | modem::CALL_RINGING_OUT | modem::CALL_ACTIVE)
            || (path.is_none() && self.outgoing.get());
        let earpiece = *self.device.borrow() == "earpiece";
        let want = self.page() == "call" && outgoing_or_active && earpiece;
        if want && self.prox.borrow().is_none() {
            let w = Rc::downgrade(self);
            *self.prox.borrow_mut() = proximity::Proximity::start(move |near| {
                if let Some(a) = w.upgrade() {
                    a.on_near(near);
                }
            });
        } else if !want {
            self.prox.borrow_mut().take();
            self.on_near(false);
        }
    }

    fn on_near(self: &Rc<Self>, near: bool) {
        if let Some(t) = self.near_timer.borrow_mut().take() {
            t.remove();
        }
        if near {
            let me = self.clone();
            *self.near_timer.borrow_mut() = Some(glib::timeout_add_local_once(NEAR_DELAY, move || {
                me.near_timer.borrow_mut().take();
                me.shield.set_visible(true);
                me.screen.borrow_mut().off();
            }));
        } else {
            self.screen.borrow_mut().on();
            self.shield.set_visible(false);
        }
    }

    // ---- ringing ----

    fn start_ringing(self: &Rc<Self>) {
        self.stop_ringing();
        sound::ring_once(&mut self.rings.borrow_mut());
        let me = self.clone();
        *self.ring_id.borrow_mut() = Some(glib::timeout_add_local(RING_EVERY, move || {
            sound::ring_once(&mut me.rings.borrow_mut());
            glib::ControlFlow::Continue
        }));
    }

    fn stop_ringing(&self) {
        if let Some(id) = self.ring_id.borrow_mut().take() {
            id.remove();
        }
    }

    // ---- USSD ----

    fn show_ussd(&self, code: &str, text: &str) {
        *self.ussd_code.borrow_mut() = code.to_string();
        self.ussd_code_label.set_text(code);
        self.ussd_text.set_text(text);
        self.ussd_text.remove_css_class("err");
        self.reply_row.set_visible(false);
        self.stack.set_visible_child_name("ussd");
    }

    fn ussd_start(self: &Rc<Self>, code: &str) {
        // registered on IMS: USSD goes over it (USSI); the network has no circuit-switched side
        self.ussd_ims.set(self.mm.ims_on.get() && self.mm.ims_ussd.get());
        if self.ussd_ims.get() {
            self.show_ussd(code, "waiting for the network…");
            self.mm.ims_send(serde_json::json!({"cmd": "ussd", "code": code}));
            return;
        }
        if !self.mm.has(modem::I_USSD) {
            self.hint.set_text("this modem offers no USSD to ModemManager");
            return;
        }
        self.show_ussd(code, "waiting for the network…");
        let me = self.clone();
        let code = code.to_string();
        let initiate = move || {
            let m = me.clone();
            me.mm.call(modem::I_USSD, "Initiate", Some((code.as_str(),).to_variant()), 90000, Some(Box::new(move |r| m.ussd_answer(r))), None);
        };
        if self.mm.prop_u32(modem::I_USSD, "State").unwrap_or(modem::USSD_IDLE) != modem::USSD_IDLE {
            self.mm.call(modem::I_USSD, "Cancel", None, 30000, Some(Box::new(move |_| initiate())), None);
        } else {
            initiate();
        }
    }

    /// titan-ims's USSD events, while its session is on screen
    fn ussd_ims_event(&self, state: &str, text: &str) {
        if !self.ussd_ims.get() || self.page() != "ussd" {
            return;
        }
        match state {
            "sent" => {}
            "request" | "notify" | "done" => {
                self.ussd_text.remove_css_class("err");
                self.ussd_text.set_text(if text.is_empty() { "(no text)" } else { text });
                let waiting = state == "request";
                self.reply_row.set_visible(waiting);
                if waiting {
                    self.reply.set_text("");
                    self.reply.grab_focus();
                }
            }
            "ended" => self.reply_row.set_visible(false),
            _ => {
                self.ussd_text.set_text(if text.is_empty() { "failed" } else { text });
                self.ussd_text.add_css_class("err");
                self.reply_row.set_visible(false);
            }
        }
    }

    fn ussd_answer(&self, r: Result<Option<glib::Variant>, String>) {
        match r {
            Err(e) => {
                self.ussd_text.set_text(&e);
                self.ussd_text.add_css_class("err");
                self.reply_row.set_visible(false);
            }
            Ok(v) => {
                self.ussd_text.remove_css_class("err");
                let text = v.and_then(|v| v.child_value(0).str().map(String::from)).filter(|s| !s.is_empty()).unwrap_or_else(|| "(no text)".into());
                self.ussd_text.set_text(&text);
                let waiting = self.mm.prop_u32(modem::I_USSD, "State") == Some(modem::USSD_USER_RESPONSE);
                self.reply_row.set_visible(waiting);
                if waiting {
                    self.reply.set_text("");
                    self.reply.grab_focus();
                }
            }
        }
    }

    fn ussd_respond(self: &Rc<Self>) {
        let text = self.reply.text().trim().to_string();
        if text.is_empty() {
            return;
        }
        self.ussd_code_label.set_text(&format!("{}  →  {text}", self.ussd_code.borrow()));
        self.ussd_text.set_text("waiting for the network…");
        self.reply_row.set_visible(false);
        if self.ussd_ims.get() {
            self.mm.ims_send(serde_json::json!({"cmd": "ussd-reply", "text": text}));
            return;
        }
        let me = self.clone();
        self.mm.call(modem::I_USSD, "Respond", Some((text.as_str(),).to_variant()), 90000, Some(Box::new(move |r| me.ussd_answer(r))), None);
    }

    fn ussd_close(&self) {
        if self.ussd_ims.replace(false) {
            self.mm.ims_send(serde_json::json!({"cmd": "ussd-cancel"})); // a no-op once it has ended
        } else if self.mm.prop_u32(modem::I_USSD, "State").unwrap_or(modem::USSD_IDLE) != modem::USSD_IDLE {
            self.mm.call(modem::I_USSD, "Cancel", None, 30000, None, None);
        }
        self.number.borrow_mut().clear();
        self.stack.set_visible_child_name("dial");
        self.show_number();
    }

    // ---- keys, leaving ----

    fn on_back(self: &Rc<Self>) {
        if let Some(p) = self.people.borrow().clone() {
            if p.back() {
                return;
            }
        }
        match self.page().as_str() {
            "ussd" => self.ussd_close(),
            "call" => {
                if self.call_path.borrow().is_none() {
                    self.back_to_dial();
                } // a call stays on screen until it ends
            }
            "dial" if self.adding.get() && self.call_path.borrow().is_some() => {
                self.adding.set(false);
                self.stack.set_visible_child_name("call");
            }
            _ => self.window.close(),
        }
    }

    fn on_key(self: &Rc<Self>, key: gdk::Key, state: gdk::ModifierType) -> glib::Propagation {
        if state.contains(gdk::ModifierType::CONTROL_MASK) || self.shield.is_visible() {
            return if self.shield.is_visible() { glib::Propagation::Stop } else { glib::Propagation::Proceed };
        }
        let ch = key.to_unicode().map(|c| c.to_string()).unwrap_or_default();
        let name = key.name().map(|n| n.to_string()).unwrap_or_default();
        let page = self.page();
        if page == "call" && KEYS.contains(&ch.as_str()) {
            self.send_dtmf(&ch);
            return glib::Propagation::Stop;
        }
        if page != "dial" {
            return glib::Propagation::Proceed; // Esc is the frame's: Back
        }
        match name.as_str() {
            "BackSpace" => self.delete(),
            "Return" | "KP_Enter" => self.go(),
            _ if KEYS.contains(&ch.as_str()) || ch == "+" => self.press(&ch),
            // a letter: the contacts' search, starting with it
            _ if ch.chars().count() == 1 && ch.chars().all(char::is_alphabetic) && !self.adding.get() => {
                if let Some(p) = self.people.borrow().clone() {
                    p.search_with(&ch);
                }
            }
            _ => return glib::Propagation::Proceed,
        }
        glib::Propagation::Stop
    }
}

fn build(gtk_app: &gtk::Application) -> AppWindow {
    let window = AppWindow::new(gtk_app, "Phone", Some("…"), None);
    theme::add_css(&WidgetExt::display(&window), CSS);
    let settings_btn = frame::round_button("more", 46.0, Some("Phone settings"));
    window.header().add_action(&settings_btn);

    let keypad_icon = assets::icon("keyboard");
    let recents_icon = assets::icon("clock");
    let tabs = NavSlider::new(&[("Keypad", keypad_icon), ("Recents", recents_icon), ("Contacts", CONTACTS_ICON)], 0);
    tabs.set_margin_bottom(6);
    window.body().append(&tabs);
    let stack = gtk::Stack::new();
    stack.set_transition_type(gtk::StackTransitionType::Crossfade);
    stack.set_vexpand(true);
    stack.set_margin_bottom(12);
    window.body().append(&stack);

    // dial page
    let dial = gtk::Box::new(gtk::Orientation::Vertical, 10);
    let (top, inner) = water::panel((8, 14, 10, 14), 2);
    let num_label = label(" ", "number");
    num_label.set_ellipsize(gtk::pango::EllipsizeMode::Start);
    let hint = label("", "number-hint");
    hint.set_wrap(true);
    let matched = label("", "match");
    matched.set_ellipsize(gtk::pango::EllipsizeMode::End);
    matched.set_visible(false);
    let suggest = GlassButton::new(Some(" ")).with_height(52).with_text_size(18);
    suggest.set_visible(false);
    inner.append(&num_label);
    inner.append(&matched);
    inner.append(&suggest);
    inner.append(&hint);
    dial.append(&top);
    let pad_slot = gtk::Box::new(gtk::Orientation::Vertical, 0);
    pad_slot.set_vexpand(true);
    dial.append(&pad_slot);
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    let fix = GlassButton::new(Some("Turn radio on")).with_height(58);
    fix.set_visible(false);
    row.append(&fix);
    let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    spacer.set_hexpand(true);
    row.append(&spacer);
    let del = GlassButton::new(None).with_icon_name("edit-clear-symbolic").with_height(58);
    del.set_tooltip_text(Some("Delete"));
    row.append(&del);
    let call_btn = GlassButton::new(Some("Call")).with_kind("suggested").with_height(58);
    call_btn.set_size_request(140, -1);
    row.append(&call_btn);
    dial.append(&row);
    stack.add_named(&dial, Some("dial"));

    // call page
    let call = gtk::Box::new(gtk::Orientation::Vertical, 10);
    let (card, inner) = water::panel((10, 14, 16, 14), 4);
    let call_number = label("", "call-number");
    call_number.set_ellipsize(gtk::pango::EllipsizeMode::End);
    let call_sub = label("", "call-sub");
    call_sub.set_visible(false);
    let call_state = label("", "call-state");
    call_state.set_wrap(true);
    let call_time = label("", "call-time");
    // the caller's number as the network verified it (STIR/SHAKEN, through titan-ims)
    let call_badge = label("", "badge");
    call_badge.set_visible(false);
    inner.append(&call_number);
    inner.append(&call_sub);
    inner.append(&call_badge);
    inner.append(&call_state);
    inner.append(&call_time);
    // the drawer the card pulls down (the handle on its edge says it does): a navigation bar
    // between the call's sound statistics and the voice effect
    let stats_grid = gtk::Grid::new();
    stats_grid.set_column_spacing(14);
    stats_grid.set_row_spacing(0);
    stats_grid.set_halign(gtk::Align::Center);
    // five rows, the short ones in pairs (the drawer must leave Hang up on the screen): each
    // key's row and column (0, or 2 for the second of a pair), and whether its value runs the
    // row's width
    const STAT_AT: [(i32, i32, bool); 7] = [(0, 0, true), (1, 0, true), (2, 0, false), (2, 2, false), (3, 0, false), (3, 2, false), (4, 0, true)];
    let mut stat_vals = vec![];
    for (key, &(row, col, wide)) in STAT_KEYS.iter().zip(&STAT_AT) {
        let k = theme::label(key, &["stat-key"], 1.0);
        let v = theme::label("—", &["stat-val"], 0.0);
        // one line (ellipsized), not wrapped: a wrapping label's height at the narrowest width
        // sets the page's, and the drawer pushed Hang up off the screen
        v.set_ellipsize(gtk::pango::EllipsizeMode::End);
        stats_grid.attach(&k, col, row, 1, 1);
        stats_grid.attach(&v, col + 1, row, if wide { 3 } else { 1 }, 1);
        stat_vals.push(v);
    }
    // the voice effect: octave -1 / 0 / +1, pitch -12..+12 semitones
    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 8);
    let orow = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    orow.set_homogeneous(true);
    let octave_btns: Vec<GlassButton> = ["Octave down", "Normal", "Octave up"]
        .iter()
        .enumerate()
        .map(|(i, t)| GlassButton::new(Some(t)).with_toggle(i == 1).with_height(50).with_text_size(16))
        .collect();
    for b in &octave_btns {
        orow.append(b);
    }
    vbox.append(&orow);
    let prow = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    prow.append(&label("Pitch", "stat-key"));
    let voice_scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, -12.0, 12.0, 0.5);
    voice_scale.set_draw_value(false);
    voice_scale.set_hexpand(true);
    voice_scale.add_mark(0.0, gtk::PositionType::Bottom, None);
    prow.append(&voice_scale);
    let voice_value = label("0", "stat-val");
    voice_value.set_width_chars(5);
    prow.append(&voice_value);
    let voice_reset = GlassButton::new(Some("Reset")).with_height(46).with_text_size(16);
    prow.append(&voice_reset);
    vbox.append(&prow);
    let drawer = gtk::Box::new(gtk::Orientation::Vertical, 6);
    drawer.set_margin_top(6);
    let drawer_tabs = NavSlider::new(&[("Call info", assets::icon("info")), ("Voice", assets::icon("mic"))], 0);
    drawer_tabs.set_visible(false); // set_voice_offered() shows it
    drawer.append(&drawer_tabs);
    let drawer_pages = gtk::Stack::new();
    drawer_pages.set_transition_type(gtk::StackTransitionType::Crossfade);
    drawer_pages.add_named(&stats_grid, Some("info"));
    drawer_pages.add_named(&vbox, Some("voice"));
    drawer.append(&drawer_pages);
    let stats = gtk::Revealer::new();
    stats.set_transition_type(gtk::RevealerTransitionType::SlideDown);
    stats.set_child(Some(&drawer));
    inner.append(&stats);
    // the handle: a grip on the card's bottom edge, half over it (the card leaves half its
    // height below it)
    let handle_area = gtk::Box::new(gtk::Orientation::Vertical, 0);
    handle_area.add_css_class("handle-area");
    handle_area.set_tooltip_text(Some("Pull down for call info and voice"));
    handle_area.set_halign(gtk::Align::Center);
    handle_area.set_valign(gtk::Align::End);
    let handle = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    handle.add_css_class("handle");
    handle.set_halign(gtk::Align::Center);
    handle.set_valign(gtk::Align::Center);
    handle.set_vexpand(true);
    handle_area.append(&handle);
    card.set_margin_bottom(13);
    let card_wrap = gtk::Overlay::new();
    card_wrap.set_child(Some(&card));
    card_wrap.add_overlay(&handle_area);
    call.append(&card_wrap);
    // the second call: waiting (answer, decline) or on hold (swap)
    let (other_box, inner) = water::panel((8, 12, 8, 12), 6);
    let other_label = label("", "call-state");
    other_label.set_xalign(0.0);
    other_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    inner.append(&other_label);
    let orow = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    orow.set_homogeneous(true);
    let other_answer = GlassButton::new(Some("Answer, hold this")).with_kind("suggested").with_height(52).with_text_size(17);
    let other_decline = GlassButton::new(Some("Decline")).with_kind("destructive").with_height(52).with_text_size(17);
    let other_swap = GlassButton::new(Some("Swap")).with_height(52).with_text_size(17);
    let other_merge = GlassButton::new(Some("Merge")).with_kind("suggested").with_height(52).with_text_size(17);
    for b in [&other_answer, &other_decline, &other_swap, &other_merge] {
        b.set_hexpand(true);
        orow.append(b);
    }
    inner.append(&orow);
    other_box.set_visible(false);
    call.append(&other_box);
    let dtmf_slot = gtk::Box::new(gtk::Orientation::Vertical, 0);
    dtmf_slot.set_visible(false); // with the keypad (no gap while it's closed)
    call.append(&dtmf_slot);
    let sp = gtk::Box::new(gtk::Orientation::Vertical, 0);
    sp.set_vexpand(true);
    call.append(&sp);
    // two rows, so each keeps its whole label: the call's sound, then what to do with it
    let toggles = gtk::Box::new(gtk::Orientation::Vertical, 8);
    let trow1 = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let trow2 = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    for r in [&trow1, &trow2] {
        r.set_homogeneous(true);
        toggles.append(r);
    }
    let mute_btn = GlassButton::new(Some("Mute")).with_icon_name("microphone-sensitivity-muted-symbolic").with_toggle(false).with_height(58);
    let speaker_btn = GlassButton::new(Some("Speaker")).with_icon_name("audio-volume-high-symbolic").with_toggle(false).with_height(58);
    let keypad_btn = GlassButton::new(Some("Keypad")).with_toggle(false).with_height(58);
    let hold_btn = GlassButton::new(Some("Hold")).with_toggle(false).with_height(58);
    hold_btn.set_visible(false);
    let add_btn = GlassButton::new(Some("Add")).with_height(58);
    add_btn.set_visible(false);
    for (row, b) in [(&trow1, &mute_btn), (&trow1, &speaker_btn), (&trow1, &keypad_btn), (&trow2, &hold_btn), (&trow2, &add_btn)] {
        b.set_hexpand(true);
        row.append(b);
    }
    call.append(&toggles);
    let crow = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    crow.set_homogeneous(true);
    let answer_btn = GlassButton::new(Some("Answer")).with_kind("suggested").with_height(64);
    let hangup_btn = GlassButton::new(Some("Hang up")).with_kind("destructive").with_height(64);
    for b in [&answer_btn, &hangup_btn] {
        b.set_hexpand(true);
        crow.append(b);
    }
    call.append(&crow);
    stack.add_named(&call, Some("call"));

    // USSD page
    let ussd = gtk::Box::new(gtk::Orientation::Vertical, 10);
    let (ucard, inner) = water::panel((10, 14, 10, 14), 6);
    ucard.set_vexpand(true);
    let ussd_code_label = label("", "ussd-code");
    ussd_code_label.set_wrap(true);
    ussd_code_label.set_xalign(0.0);
    let ussd_text = label("", "ussd-text");
    ussd_text.set_wrap(true);
    ussd_text.set_xalign(0.0);
    ussd_text.set_valign(gtk::Align::Start);
    ussd_text.set_selectable(true);
    inner.set_vexpand(true);
    inner.append(&ussd_code_label);
    inner.append(&frame::scroll(&ussd_text, water::ACCENT));
    ussd.append(&ucard);
    let reply_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    let reply = gtk::Entry::new();
    reply.set_hexpand(true);
    reply.set_input_purpose(gtk::InputPurpose::Phone);
    reply.set_placeholder_text(Some("reply"));
    let send = GlassButton::new(Some("Send")).with_kind("suggested").with_height(58);
    reply_row.append(&reply);
    reply_row.append(&send);
    ussd.append(&reply_row);
    let close = GlassButton::new(Some("Close")).with_height(58);
    close.set_halign(gtk::Align::Center);
    ussd.append(&close);
    stack.add_named(&ussd, Some("ussd"));

    // the shield: black, over everything, swallowing touches while the phone is at the ear
    let shield = gtk::Box::new(gtk::Orientation::Vertical, 0);
    shield.add_css_class("shield");
    shield.set_hexpand(true);
    shield.set_vexpand(true);
    shield.set_visible(false);
    let swallow = gtk::GestureClick::new();
    swallow.connect_pressed(|g, _, _, _| {
        g.set_state(gtk::EventSequenceState::Claimed);
    });
    shield.add_controller(swallow);
    window.overlay().add_overlay(&shield);

    // the keypads, wired to the app through a slot filled once it exists
    let me_slot: Rc<RefCell<std::rc::Weak<App>>> = Rc::new(RefCell::new(std::rc::Weak::new()));
    let s = me_slot.clone();
    pad_slot.append(&keypad(68, false, move |k| {
        if let Some(a) = s.borrow().upgrade() {
            a.press(k)
        }
    }));
    let s = me_slot.clone();
    let dtmf = keypad(50, true, move |k| {
        if let Some(a) = s.borrow().upgrade() {
            a.send_dtmf(k)
        }
    });
    dtmf.set_visible(false);
    dtmf_slot.append(&dtmf);
    // the keypad is tall: while it is open the second row (hold, add) and the card's
    // drawer make way, so Hang up stays on the screen
    let (d, ds, r2, st) = (dtmf.clone(), dtmf_slot.clone(), trow2.clone(), stats.clone());
    keypad_btn.connect_toggled(move |_, on| {
        d.set_visible(on);
        ds.set_visible(on);
        r2.set_visible(!on);
        if on {
            st.set_reveal_child(false);
        }
    });

    let mm = Client::new();
    let app = Rc::new(App {
        window: window.clone(),
        mm: mm.clone(),
        stack: stack.clone(),
        shield,
        tabs: tabs.clone(),
        quiet_tabs: Cell::new(false),
        people: RefCell::new(None),
        num_label,
        matched,
        suggest: suggest.clone(),
        suggested: RefCell::new(None),
        hint,
        fix: fix.clone(),
        call_btn: call_btn.clone(),
        call_number,
        call_sub,
        call_badge,
        stats: stats.clone(),
        drawer_tabs: drawer_tabs.clone(),
        drawer_pages,
        stat_vals,
        call_state,
        call_time,
        dtmf,
        toggles,
        mute_btn: mute_btn.clone(),
        speaker_btn: speaker_btn.clone(),
        keypad_btn: keypad_btn.clone(),
        answer_btn: answer_btn.clone(),
        hangup_btn: hangup_btn.clone(),
        hold_btn: hold_btn.clone(),
        add_btn: add_btn.clone(),
        adding: Cell::new(false),
        other_merge: other_merge.clone(),
        merging: Cell::new(false),
        pre_merge: RefCell::new(vec![]),
        other_box,
        other_label,
        other_answer: other_answer.clone(),
        other_decline: other_decline.clone(),
        other_swap: other_swap.clone(),
        other_path: RefCell::new(None),
        ussd_code_label,
        ussd_text,
        reply_row,
        reply: reply.clone(),
        number: RefCell::new(String::new()),
        call_path: RefCell::new(None),
        call_started: Cell::new(None),
        audio: RefCell::new(None),
        device: RefCell::new("earpiece"),
        muted: Cell::new(false),
        ring_id: RefCell::new(None),
        rings: RefCell::new(Vec::new()),
        ussd_code: RefCell::new(String::new()),
        ussd_ims: Cell::new(false),
        prox: RefCell::new(None),
        screen: RefCell::new(proximity::Screen::new()),
        near_timer: RefCell::new(None),
        ignore_toggle: Cell::new(false),
        bt_was: Cell::new(false),
        voice_scale: voice_scale.clone(),
        voice_value: voice_value.clone(),
        octave_btns: octave_btns.clone(),
        voice: Cell::new((0.0, 0)),
        voice_send: RefCell::new(None),
        call_peer: RefCell::new(String::new()),
        outgoing: Cell::new(false),
    });
    *me_slot.borrow_mut() = Rc::downgrade(&app);
    // Recents and Contacts: their Call buttons come back here
    let s = me_slot.clone();
    let people = people::People::new(&window, &stack, move |n| {
        if let Some(a) = s.borrow().upgrade() {
            a.call_from_list(n)
        }
    });
    *app.people.borrow_mut() = Some(people);
    let a = app.clone();
    tabs.connect_changed(move |_, i| {
        if !a.quiet_tabs.get() && a.call_path.borrow().is_none() {
            a.stack.set_visible_child_name(TAB_PAGES[i]);
        }
    });
    let a = Rc::downgrade(&app);
    stack.connect_visible_child_name_notify(move |_| {
        if let Some(a) = a.upgrade() {
            a.page_changed()
        }
    });
    let a = app.clone();
    suggest.connect_clicked(move |_| {
        let n = a.suggested.borrow().clone();
        if let Some(n) = n {
            *a.number.borrow_mut() = n.chars().filter(|c| c.is_ascii_digit() || *c == '+').collect();
            a.show_number();
        }
    });

    let a = app.clone();
    mm.connect(move |e| a.on_event(e));
    let a = Rc::downgrade(&app);
    window.header().set_on_back(move || {
        if let Some(a) = a.upgrade() {
            a.on_back()
        }
    });
    settings_btn.connect_clicked(|_| open_settings());
    let a = app.clone();
    fix.connect_clicked(move |_| a.fix_action());
    let a = app.clone();
    del.connect_clicked(move |_| a.delete());
    let a = app.clone();
    call_btn.connect_clicked(move |_| a.go());
    let a = app.clone();
    answer_btn.connect_clicked(move |_| a.answer());
    let a = app.clone();
    hangup_btn.connect_clicked(move |_| a.hang_up());
    let a = app.clone();
    mute_btn.connect_toggled(move |_, on| {
        if !a.ignore_toggle.get() {
            a.set_mute(on)
        }
    });
    let a = app.clone();
    hold_btn.connect_toggled(move |_, on| {
        if !a.ignore_toggle.get() {
            a.set_hold(on)
        }
    });
    let a = app.clone();
    other_answer.connect_clicked(move |_| a.answer_other());
    let a = app.clone();
    other_decline.connect_clicked(move |_| a.decline_other());
    let a = app.clone();
    other_swap.connect_clicked(move |_| a.swap());
    let a = app.clone();
    other_merge.connect_clicked(move |_| a.merge());
    let a = app.clone();
    add_btn.connect_clicked(move |_| a.add_call());
    // the statistics: a tap on the handle toggles them, a drag down the card opens them, up closes
    let a = app.clone();
    let tap = gtk::GestureClick::new();
    tap.connect_released(move |_, _, _, _| a.show_drawer(if a.stats.reveals_child() { None } else { Some(a.drawer_tabs.index()) }));
    handle_area.add_controller(tap);
    let a = app.clone();
    let drag = gtk::GestureDrag::new();
    drag.connect_drag_end(move |_, _, dy| {
        if dy > 24.0 {
            a.show_drawer(Some(a.drawer_tabs.index()));
        } else if dy < -24.0 {
            a.show_drawer(None);
        }
    });
    card_wrap.add_controller(drag);
    // the navigation bar picks the drawer's page
    let a = app.clone();
    drawer_tabs.connect_changed(move |_, i| {
        if !a.ignore_toggle.get() {
            a.show_drawer(Some(i));
        }
    });
    for (i, b) in octave_btns.iter().enumerate() {
        let a = app.clone();
        b.connect_toggled(move |_, _| {
            if !a.ignore_toggle.get() {
                let (p, _) = a.voice.get();
                a.set_voice(p, i as i64 - 1);
            }
        });
    }
    let a = app.clone();
    voice_scale.connect_value_changed(move |sc| {
        if !a.ignore_toggle.get() {
            let (_, o) = a.voice.get();
            a.set_voice((sc.value() * 2.0).round() / 2.0, o);
        }
    });
    let a = app.clone();
    voice_reset.connect_clicked(move |_| a.set_voice(0.0, 0));
    let a = app.clone();
    speaker_btn.connect_toggled(move |_, _| {
        if !a.ignore_toggle.get() {
            a.next_output()
        }
    });
    let a = app.clone();
    reply.connect_activate(move |_| a.ussd_respond());
    let a = app.clone();
    send.connect_clicked(move |_| a.ussd_respond());
    let a = app.clone();
    close.connect_clicked(move |_| a.ussd_close());

    let keys = gtk::EventControllerKey::new();
    let a = app.clone();
    keys.connect_key_pressed(move |_, key, _, state| a.on_key(key, state));
    window.add_controller(keys);

    let a = app.clone();
    window.connect_close_request(move |_| {
        if a.call_path.borrow().is_some() {
            return glib::Propagation::Stop; // not while a call is up
        }
        a.stop_ringing();
        sound::stop(&mut a.audio.borrow_mut());
        a.prox.borrow_mut().take();
        a.screen.borrow_mut().on();
        glib::Propagation::Proceed
    });
    for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        let a = app.clone();
        glib::unix_signal_add_local(sig, move || {
            // the screen comes back whatever happens to the call
            a.prox.borrow_mut().take();
            a.screen.borrow_mut().on();
            a.window.application().map(|g| g.quit());
            glib::ControlFlow::Break
        });
    }

    app.refresh();
    // a tab or page at start (the headless screenshots): dial, recents, contacts
    if let Ok(p) = std::env::var("TITAN_DIALER_PAGE") {
        if p.contains(':') {
            if let Some(x) = app.people.borrow().clone() {
                x.open(&p);
            }
        } else {
            stack.set_visible_child_name(&p);
        }
    }
    app.page_changed();
    window
}

fn main() -> glib::ExitCode {
    std::env::set_var("GTK_A11Y", "none");
    // one phone app at a time: the lock the Python titan-dialer took too
    app::run("org.titanpocket.dialer", Some("titan-dialer"), build)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ussd_codes() {
        assert!(is_ussd("*100#"));
        assert!(is_ussd("#31#"));
        assert!(is_ussd("*#06#"));
        assert!(!is_ussd("5551234"));
        assert!(!is_ussd("*100"));
        assert!(!is_ussd("#"));
    }

    #[test]
    fn emergency() {
        assert!(is_emergency_in("911", ""));
        assert!(is_emergency_in("1-1-2", ""));
        assert!(!is_emergency_in("9110", ""));
        let list = "# mcc 310 mnc 260\n911 0\n933 0\n";
        assert!(is_emergency_in("933", list));
        assert!(!is_emergency_in("310", list));
    }
}
