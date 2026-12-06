//! titan-storage-gui: the Titan Pocket's USB drive app, on titan-ui (the Rust port of the Python
//! titan-storage-gui in the overlay).
//!
//! A switch that lends the microSD card (where Pictures lives) to the computer the phone is
//! plugged into, as a USB drive; the state comes from titan-usb-storage, which does the work
//! (`titan-usb-storage on|off`, its state in /run/titan-usb-storage/state).

use gtk::glib;
use gtk::prelude::*;
use serde_json::Value;
use std::{cell::RefCell, rc::Rc};
use titan_ui::{
    app,
    check::WaterCheck,
    frame::{self, AppWindow},
    theme, water,
};

const TOOL: &str = "/usr/local/sbin/titan-usb-storage";
const STATE: &str = "/run/titan-usb-storage/state";

const CSS: &str = "
.big { font-size: 26px; font-weight: bold; }
.ok { color: #7BE07B; }
.wait { color: #FFD24A; }
.off { color: rgba(255, 255, 255, 0.78); }
.key { font-size: 18px; color: rgba(255, 255, 255, 0.78); }
.val { font-family: monospace; font-size: 20px; }
.hint { font-size: 17px; color: rgba(255, 255, 255, 0.78); }
";

/// what the service's state is called on screen, and its colour
fn state_text(state: &str) -> (String, &'static str) {
    match state {
        "local" => ("On the phone".into(), "off"),
        "shared" => ("Shared with the computer".into(), "ok"),
        "nocard" => ("No card".into(), "off"),
        "busy" => ("Busy".into(), "wait"),
        s => (s.into(), "off"),
    }
}

/// the computer's side of the cable, as the gadget reports it
fn host_text(host: &str) -> String {
    match host {
        "configured" => "computer connected".into(),
        "suspended" => "computer asleep".into(),
        "not attached" => "not plugged in".into(),
        "" => "—".into(),
        h => h.into(),
    }
}

fn gb(n: Option<f64>) -> String {
    n.map_or("—".into(), |n| format!("{:.1} GB", n / 1e9))
}

/// What the screen shows for one reading of the service's state
#[derive(Debug, PartialEq)]
struct View {
    text: String,
    css: &'static str,
    detail: String,
    cable: String,
    size: String,
    free: String,
    can_switch: bool,
    on: bool,
}

fn view(st: Option<&Value>) -> View {
    let Some(st) = st else {
        return View {
            text: "Not running".into(),
            css: "off",
            detail: "titan-usb-storage.service isn't running.".into(),
            cable: "—".into(),
            size: "—".into(),
            free: "—".into(),
            can_switch: false,
            on: false,
        };
    };
    let s = |k: &str| st.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let n = |k: &str| st.get(k).and_then(Value::as_f64);
    let state = {
        let x = s("state");
        if x.is_empty() { "local".to_string() } else { x }
    };
    let (mut text, mut css) = state_text(&state);
    let host = s("host");
    let mut detail = s("detail");
    let want_on = s("want") == "on";
    if want_on && state == "local" {
        text = "Waiting for the computer…".into();
        css = "wait";
        if host != "configured" {
            detail = "Plug the phone into a computer".into();
        }
    }
    View {
        text,
        css,
        detail,
        cable: host_text(&host),
        size: gb(n("size")),
        free: if state == "local" { gb(n("free")) } else { "—".into() },
        can_switch: state != "nocard",
        on: state == "shared" || want_on,
    }
}

fn read_state() -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(STATE).ok()?).ok()
}

struct Storage {
    win: AppWindow,
    switch: WaterCheck,
    state: gtk::Label,
    detail: gtk::Label,
    cable: gtk::Label,
    size: gtk::Label,
    free: gtk::Label,
    /// a titan-usb-storage on|off still running: the switch is the user's until it ends
    pending: RefCell<Option<std::process::Child>>,
    /// the switch's value set by refresh, so its handler can tell a reading from a tap
    syncing: std::cell::Cell<bool>,
}

impl Storage {
    fn new(app: &gtk::Application) -> Rc<Self> {
        let win = AppWindow::new(app, "USB drive", Some("Pictures on the microSD card"), None);
        theme::add_css(&WidgetExt::display(&win), CSS);
        let page = gtk::Box::new(gtk::Orientation::Vertical, 12);
        page.set_margin_bottom(18);

        let (p, inner) = water::panel((4, 18, 4, 18), 0);
        let switch = WaterCheck::new("Share with the computer", "The computer sees the card as a drive", false);
        inner.append(&switch);
        page.append(&p);

        let (p, inner) = water::panel((14, 18, 14, 18), 8);
        let state = theme::label("", &["big"], 0.0);
        inner.append(&state);
        let detail = theme::label("", &["hint"], 0.0);
        detail.set_wrap(true);
        inner.append(&detail);
        let grid = gtk::Grid::new();
        grid.set_column_spacing(16);
        grid.set_row_spacing(6);
        grid.set_margin_top(4);
        let mut vals = Vec::new();
        for (i, name) in ["USB", "Card", "Free"].iter().enumerate() {
            grid.attach(&theme::label(name, &["key"], 0.0), 0, i as i32, 1, 1);
            let v = theme::label("—", &["val"], 0.0);
            grid.attach(&v, 1, i as i32, 1, 1);
            vals.push(v);
        }
        inner.append(&grid);
        page.append(&p);

        let hint = theme::label(
            "While it's shared the computer has the card: photos and screenshots taken meanwhile \
             are added to it when it comes back. Eject the drive on the computer before switching off.",
            &["hint"],
            0.0,
        );
        hint.set_wrap(true);
        page.append(&hint);
        win.body().append(&frame::scroll(&page, water::ACCENT));

        let s = Rc::new(Storage {
            win,
            switch,
            state,
            detail,
            cable: vals[0].clone(),
            size: vals[1].clone(),
            free: vals[2].clone(),
            pending: RefCell::new(None),
            syncing: std::cell::Cell::new(false),
        });
        let w = Rc::downgrade(&s);
        s.switch.connect_toggled(move |_, on| {
            if let Some(s) = w.upgrade() {
                s.on_switch(on);
            }
        });
        s.refresh();
        let w = Rc::downgrade(&s);
        glib::timeout_add_local(std::time::Duration::from_millis(500), move || match w.upgrade() {
            Some(s) => {
                s.refresh();
                glib::ControlFlow::Continue
            }
            None => glib::ControlFlow::Break,
        });
        s
    }

    fn refresh(&self) {
        // a finished on|off: the switch follows the service again
        let done = matches!(self.pending.borrow_mut().as_mut().map(|c| c.try_wait()), Some(Ok(Some(_))));
        if done {
            self.pending.replace(None);
        }
        let v = view(read_state().as_ref());
        self.state.set_text(&v.text);
        for c in ["ok", "wait", "off"] {
            self.state.remove_css_class(c);
        }
        self.state.add_css_class(v.css);
        self.detail.set_text(&v.detail);
        self.detail.set_visible(!v.detail.is_empty());
        self.cable.set_text(&v.cable);
        self.size.set_text(&v.size);
        self.free.set_text(&v.free);
        self.switch.set_sensitive(v.can_switch);
        if self.pending.borrow().is_none() && self.switch.is_active() != v.on {
            self.syncing.set(true);
            self.switch.set_active(v.on);
            self.syncing.set(false);
        }
    }

    fn on_switch(&self, on: bool) {
        if self.syncing.get() {
            return;
        }
        let child = std::process::Command::new(TOOL)
            .arg(if on { "on" } else { "off" })
            .stdout(std::process::Stdio::null())
            .spawn()
            .ok();
        self.pending.replace(child);
    }
}

fn main() -> glib::ExitCode {
    app::run("org.titanpocket.storage", Some("titan-storage"), move |a| {
        let s = Storage::new(a);
        let win = s.win.clone();
        win.connect_close_request(move |_| {
            let _ = &s;
            glib::Propagation::Proceed
        });
        win
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn views() {
        let v = view(None);
        assert_eq!((v.text.as_str(), v.can_switch), ("Not running", false));
        let st: Value = serde_json::from_str(
            r#"{"state": "local", "want": "on", "host": "not attached", "size": 31914983424, "free": 31300000000}"#,
        )
        .unwrap();
        let v = view(Some(&st));
        assert_eq!(v.text, "Waiting for the computer…");
        assert_eq!(v.detail, "Plug the phone into a computer");
        assert_eq!((v.size.as_str(), v.free.as_str(), v.on), ("31.9 GB", "31.3 GB", true));
        let st: Value = serde_json::from_str(r#"{"state": "shared", "host": "configured", "size": 3.2e10}"#).unwrap();
        let v = view(Some(&st));
        assert_eq!((v.text.as_str(), v.css, v.free.as_str(), v.cable.as_str()), ("Shared with the computer", "ok", "—", "computer connected"));
        let st: Value = serde_json::from_str(r#"{"state": "nocard"}"#).unwrap();
        assert!(!view(Some(&st)).can_switch);
    }
}
