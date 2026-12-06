//! "Calls in Calendar" (Call settings): off unless turned on here. On, each call becomes an
//! event in the calendar chosen (who, which way, how long, the number), sent by
//! titan-contacts-sync after the call; only calls after it's turned on. The calendars offered are
//! the writable ones of the accounts with Calendar on (`titan-contacts-sync --calendars`, which
//! signs in to each: in a thread). The choice is titan-contacts' settings.json.
use gtk::{glib, prelude::*};
use serde_json::Value;
use std::{cell::Cell, process::Command, rc::Rc, sync::mpsc, time::Duration};
use titan_contacts::{
    calllog::{CallsCalendar, Settings},
    store,
};
use titan_ui::{check::WaterCheck, frame, glass::GlassButton, theme, water};

const SYNC: &str = "/usr/local/bin/titan-contacts-sync";

pub struct Panel {
    pub root: gtk::Box,
    check: WaterCheck,
    chosen: gtk::Label,
    choices: gtk::Box,
    quiet: Cell<bool>,
    me: std::cell::RefCell<std::rc::Weak<Panel>>,
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

impl Panel {
    pub fn new() -> Rc<Panel> {
        let (root, inner) = water::panel((10, 18, 10, 18), 8);
        inner.append(&frame::section("Calls in Calendar"));
        let check = WaterCheck::new("Keep calls in a calendar", "each call an event: who, when, how long, the number", false);
        inner.append(&check);
        let chosen = theme::label("", &["note"], 0.0);
        chosen.set_wrap(true);
        inner.append(&chosen);
        let choices = gtk::Box::new(gtk::Orientation::Vertical, 8);
        inner.append(&choices);
        let hint = theme::label("Off by default. Only calls after it's turned on go, to the calendar's server: anyone who shares that calendar sees them.", &["note"], 0.0);
        hint.set_wrap(true);
        inner.append(&hint);
        let p = Rc::new(Panel { root, check, chosen, choices, quiet: Cell::new(false), me: Default::default() });
        *p.me.borrow_mut() = Rc::downgrade(&p);
        p.show();
        let w = Rc::downgrade(&p);
        p.check.connect_toggled(move |_, on| {
            let Some(p) = w.upgrade() else { return };
            if p.quiet.get() {
                return;
            }
            if on {
                // on once a calendar is chosen
                p.set_check(false);
                p.offer();
            } else {
                let mut s = Settings::load(&store::data_dir());
                s.calls_calendar = None;
                let _ = s.save(&store::data_dir());
                p.show();
            }
        });
        p
    }

    fn set_check(&self, on: bool) {
        self.quiet.set(true);
        self.check.set_active(on);
        self.quiet.set(false);
    }

    fn clear_choices(&self) {
        while let Some(c) = self.choices.first_child() {
            self.choices.remove(&c);
        }
    }

    /// what's chosen now
    pub fn show(&self) {
        let s = Settings::load(&store::data_dir());
        self.set_check(s.calls_calendar.is_some());
        self.clear_choices();
        match &s.calls_calendar {
            Some(c) => {
                self.chosen.set_text(&format!("Calls go to \u{201c}{}\u{201d}.", c.name));
                let change = GlassButton::new(Some("Choose another calendar")).with_height(54);
                self.choices.append(&change);
                if let Some(me) = self.me.borrow().upgrade() {
                    let w = Rc::downgrade(&me);
                    change.connect_clicked(move |_| {
                        if let Some(p) = w.upgrade() {
                            p.offer();
                        }
                    });
                }
            }
            None => self.chosen.set_text(""),
        }
    }

    /// the calendars to choose from
    pub fn offer(self: &Rc<Self>) {
        self.clear_choices();
        self.chosen.set_text("Finding your calendars…");
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let out = Command::new(SYNC).arg("--calendars").output();
            let _ = tx.send(out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).map_err(|e| e.to_string()));
        });
        let w = Rc::downgrade(self);
        glib::timeout_add_local(Duration::from_millis(150), move || match rx.try_recv() {
            Ok(r) => {
                if let Some(p) = w.upgrade() {
                    p.got(r);
                }
                glib::ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(_) => glib::ControlFlow::Break,
        });
    }

    fn got(self: &Rc<Self>, r: Result<String, String>) {
        self.clear_choices();
        let text = match r {
            Ok(t) => t,
            Err(e) => {
                self.chosen.set_text(&format!("Couldn't ask: {e}"));
                return;
            }
        };
        let mut n = 0;
        let mut errors = Vec::new();
        for line in text.lines() {
            let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
            if let Some(e) = v["error"].as_str() {
                errors.push(e.to_string());
                continue;
            }
            let (acct, cal, name, title) = (v["account"].as_str().unwrap_or(""), v["calendar"].as_str().unwrap_or(""), v["name"].as_str().unwrap_or(""), v["account_title"].as_str().unwrap_or(""));
            let b = GlassButton::new(Some(&format!("{name} \u{b7} {title}"))).with_height(56).with_text_size(17);
            let c = CallsCalendar { account: acct.into(), calendar: cal.into(), name: name.into(), since: 0 };
            let w = Rc::downgrade(self);
            b.connect_clicked(move |_| {
                let Some(p) = w.upgrade() else { return };
                let mut s = Settings::load(&store::data_dir());
                s.calls_calendar = Some(CallsCalendar { since: now(), ..c.clone() });
                if let Err(e) = s.save(&store::data_dir()) {
                    p.chosen.set_text(&format!("Couldn't save: {e}"));
                    return;
                }
                p.show();
            });
            self.choices.append(&b);
            n += 1;
        }
        let mut msg = if n == 0 { "No calendar to choose: turn on Calendar for an account in Settings, Accounts.".to_string() } else { "Choose the calendar for calls:".to_string() };
        if !errors.is_empty() {
            msg.push_str(&format!(" ({})", errors.join("; ")));
        }
        self.chosen.set_text(&msg);
    }
}
