//! "Call settings": forwarding, call waiting and caller ID, kept by the carrier and changed over
//! XCAP (titan-ims, docs/modem.md: `xcap-get` and `xcap-set` on its control socket; it signs in
//! with the SIM). Every change is the user's tap and goes to the carrier at once; the page shows
//! what the carrier answers back, not what was asked. Numbers stay on the screen: never logged.
use gtk::{glib, prelude::*};
use serde_json::{json, Value};
use std::{
    cell::Cell,
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    rc::Rc,
    sync::mpsc,
    time::Duration,
};
use titan_ui::{assets, check::WaterCheck, frame, glass::GlassButton, theme, water};

const IMS_SOCKET: &str = "/run/titan-ims.sock";
/// the forwarding rules: titan-ims's id, the switch's label
const RULES: [(&str, &str); 4] = [("cfu", "Forward all calls"), ("cfb", "Forward when busy"), ("cfnry", "Forward when unanswered"), ("cfnrc", "Forward when unreachable")];

/// one titan-ims command; done(its `xcap` answer) back on the main loop (the sign-in can take a
/// few seconds, so the request runs in a thread)
fn ims(cmd: Value, done: impl FnOnce(Result<Value, String>) + 'static) {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let r = (|| -> Result<Value, String> {
            let mut s = UnixStream::connect(IMS_SOCKET).map_err(|_| "the phone service isn't running".to_string())?;
            s.set_read_timeout(Some(Duration::from_secs(60))).ok();
            s.write_all(format!("{cmd}\n").as_bytes()).map_err(|e| e.to_string())?;
            for line in BufReader::new(s).lines() {
                let line = line.map_err(|_| "no answer from the carrier".to_string())?;
                if let Ok(v) = serde_json::from_str::<Value>(&line) {
                    if v["ev"] == "xcap" {
                        return if v["ok"] == true { Ok(v["settings"].clone()) } else { Err(v["error"].as_str().unwrap_or("failed").to_string()) };
                    }
                }
            }
            Err("no answer".into())
        })();
        let _ = tx.send(r);
    });
    let mut done = Some(done);
    glib::timeout_add_local(Duration::from_millis(100), move || match rx.try_recv() {
        Ok(r) => {
            if let Some(d) = done.take() {
                d(r);
            }
            glib::ControlFlow::Break
        }
        Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
        Err(_) => glib::ControlFlow::Break,
    });
}

pub struct CallsPage {
    pub root: gtk::Box,
    msg: gtk::Label,
    id_shown: WaterCheck,
    waiting: WaterCheck,
    rows: Vec<(&'static str, WaterCheck, gtk::Entry)>,
    busy: Cell<bool>,
    last: std::cell::RefCell<Value>,
    cal: Rc<crate::callcal::Panel>,
}

impl CallsPage {
    pub fn new() -> Rc<CallsPage> {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 10);
        root.set_margin_bottom(12);
        let (p, inner) = water::panel((10, 18, 10, 18), 6);
        let msg = theme::label("", &["note"], 0.0);
        msg.set_wrap(true);
        inner.append(&msg);
        let refresh = GlassButton::new(Some("Read again")).with_icon(assets::icon("refresh")).with_height(52);
        refresh.set_halign(gtk::Align::Start);
        inner.append(&refresh);
        root.append(&p);

        let (p, inner) = water::panel((4, 8, 4, 8), 0);
        let id_shown = WaterCheck::new("Show my number", "off: callers see \"private\"", true);
        let waiting = WaterCheck::new("Call waiting", "a second call rings during a call", true);
        inner.append(&id_shown);
        inner.append(&waiting);
        root.append(&p);

        let (p, inner) = water::panel((10, 18, 10, 18), 8);
        inner.append(&frame::section("Forwarding"));
        let mut rows = vec![];
        for (id, label) in RULES {
            let check = WaterCheck::new(label, "to the number below", false);
            let number = gtk::Entry::new();
            number.set_placeholder_text(Some("number, e.g. +15551234567"));
            number.set_input_purpose(gtk::InputPurpose::Phone);
            number.set_hexpand(true);
            inner.append(&check);
            inner.append(&number);
            rows.push((id, check, number));
        }
        let hint = theme::label("Unanswered calls go to voicemail unless forwarded. Change a number, then press Enter.", &["note"], 0.0);
        hint.set_wrap(true);
        inner.append(&hint);
        root.append(&p);

        // kept on the phone, not by the carrier: calls copied to a calendar (opt-in)
        let cal = crate::callcal::Panel::new();
        root.append(&cal.root);
        let page = Rc::new(CallsPage { root, msg, id_shown, waiting, rows, busy: Cell::new(false), last: Default::default(), cal });
        let w = Rc::downgrade(&page);
        refresh.connect_clicked(move |_| if let Some(p) = w.upgrade() { p.load() });
        let w = Rc::downgrade(&page);
        page.id_shown.connect_toggled(move |_, on| if let Some(p) = w.upgrade() { p.set(json!({"what": "id", "on": on})) });
        let w = Rc::downgrade(&page);
        page.waiting.connect_toggled(move |_, on| if let Some(p) = w.upgrade() { p.set(json!({"what": "waiting", "on": on})) });
        for (id, check, number) in &page.rows {
            let id = *id;
            let (w, n) = (Rc::downgrade(&page), number.clone());
            check.connect_toggled(move |c, on| {
                let Some(p) = w.upgrade() else { return };
                let num = n.text().to_string();
                if on && num.chars().filter(|c| c.is_ascii_digit()).count() < 3 {
                    c.set_active(false);
                    p.say("Enter the number to forward to first.", true);
                    return;
                }
                p.set(json!({"what": "forward", "rule": id, "on": on, "number": num}));
            });
            let (w, c) = (Rc::downgrade(&page), check.clone());
            number.connect_activate(move |e| {
                let Some(p) = w.upgrade() else { return };
                let num = e.text().to_string();
                if num.chars().filter(|c| c.is_ascii_digit()).count() < 3 {
                    p.say("That number is too short.", true);
                    return;
                }
                // a new number takes effect at once if forwarding is on; otherwise it is kept for
                // when it's switched on
                if c.is_active() {
                    p.set(json!({"what": "forward", "rule": id, "on": true, "number": num}));
                } else {
                    p.say("Number kept: switch forwarding on to use it.", false);
                }
            });
        }
        page
    }

    fn say(&self, text: &str, error: bool) {
        self.msg.set_text(text);
        if error {
            self.msg.add_css_class("err");
        } else {
            self.msg.remove_css_class("err");
        }
    }

    /// read the settings from the carrier
    pub fn load(self: &Rc<Self>) {
        self.cal.show();
        if self.busy.replace(true) {
            return;
        }
        self.say("Reading your settings from the carrier…", false);
        let w = Rc::downgrade(self);
        ims(json!({"cmd": "xcap-get"}), move |r| {
            if let Some(p) = w.upgrade() {
                p.busy.set(false);
                p.done(r, "Your settings, as the carrier has them.");
            }
        });
    }

    /// change one setting; the switches show what comes back
    fn set(self: &Rc<Self>, mut change: Value) {
        if self.busy.replace(true) {
            // one change at a time: put the switch back
            self.apply(&self.last.borrow().clone());
            self.say("Still waiting for the carrier…", false);
            return;
        }
        change["cmd"] = json!("xcap-set");
        self.say("Saving with the carrier…", false);
        let w = Rc::downgrade(self);
        ims(change, move |r| {
            if let Some(p) = w.upgrade() {
                p.busy.set(false);
                p.done(r, "Saved.");
            }
        });
    }

    fn done(&self, r: Result<Value, String>, ok: &str) {
        match r {
            Ok(v) => {
                self.apply(&v);
                *self.last.borrow_mut() = v;
                self.say(ok, false);
            }
            Err(e) => {
                self.apply(&self.last.borrow().clone());
                self.say(&format!("The carrier didn't take it: {e}"), true);
            }
        }
    }

    fn apply(&self, v: &Value) {
        if v.is_null() {
            return;
        }
        self.id_shown.set_active(v["id_shown"].as_bool().unwrap_or(true));
        self.waiting.set_active(v["waiting"].as_bool().unwrap_or(true));
        for (id, check, number) in &self.rows {
            let f = &v["forward"][*id];
            check.set_active(f["on"].as_bool().unwrap_or(false));
            let n = f["number"].as_str().unwrap_or("");
            if !n.is_empty() {
                number.set_text(n);
            }
        }
    }
}
