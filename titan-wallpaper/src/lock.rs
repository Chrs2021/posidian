//! Display's Lock tab (once its own app, titan-lock-settings): sets, changes or removes the lock
//! screen's PIN or password, through titan-authd (userspace/titan-auth: the hash stays with
//! root), and shows the fingerprint's state.
//!
//! Changing or removing one asks for the current one (titan-authd checks it, with the same
//! wrong-try waits as the lock screen). The new one is typed twice. Forgotten: over ssh, as root,
//! `titan-auth clear --force`.

use gtk::prelude::*;
use std::rc::Rc;
use titan_auth::{Kind, Reply};
use titan_ui::{frame, theme, water};

pub const CSS: &str = "
.lockset entry { min-height: 56px; font-size: 22px; }
.lockset button { min-height: 60px; font-size: 20px; padding: 0 22px; }
.lockset .kind:checked { background: rgba(255, 210, 74, 0.35); }
.lockset .msg { font-size: 19px; color: rgba(255, 255, 255, 0.85); }
.lockset .bad { color: #FF8C80; }
";

pub struct LockPage {
    /// the panels, for the tab's page (after its "Lock after")
    pub root: gtk::Box,
    state: gtk::Label,
    pin: gtk::ToggleButton,
    pw: gtk::ToggleButton,
    current: gtk::PasswordEntry,
    current_row: gtk::Box,
    new1: gtk::PasswordEntry,
    new2: gtk::PasswordEntry,
    remove: gtk::Button,
    msg: gtk::Label,
    fp: gtk::Label,
    /// PIN, Password or Off, for the header while the tab shows
    kind_text: std::cell::RefCell<&'static str>,
    on_kind: Box<dyn Fn(&str)>,
}

fn entry(placeholder: &str) -> gtk::PasswordEntry {
    let e = gtk::PasswordEntry::new();
    e.set_hexpand(true);
    e.set_property("placeholder-text", placeholder);
    e.set_show_peek_icon(true);
    e
}

pub fn reply_text(r: &Reply, what: &str) -> (String, bool) {
    match r {
        Reply::Ok => (what.to_string(), false),
        Reply::Wrong(0) => ("The current one is wrong".into(), true),
        Reply::Wrong(w) | Reply::Wait(w) => (format!("Wrong too often: try again in {}", titan_auth::wait_text(*w)), true),
        Reply::NoSecret => ("No PIN or password is set".into(), true),
        Reply::Bad(why) => (why.clone(), true),
        Reply::Down(_) => ("The lock service isn't running (titan-authd)".into(), true),
        r => (r.line(), true),
    }
}

impl LockPage {
    /// `on_kind`: told PIN / Password / Off whenever that's (re)read
    pub fn new(on_kind: impl Fn(&str) + 'static) -> Rc<LockPage> {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 14);
        root.add_css_class("lockset");

        let (p, inner) = water::panel((18, 16, 18, 16), 12);
        inner.append(&frame::section("PIN or password"));
        let state = theme::label("", &["titan-row"], 0.0);
        inner.append(&state);
        let kinds = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        let pin = gtk::ToggleButton::with_label("PIN");
        let pw = gtk::ToggleButton::with_label("Password");
        pw.set_group(Some(&pin));
        for b in [&pin, &pw] {
            b.add_css_class("kind");
            b.set_hexpand(true);
            kinds.append(b);
        }
        pin.set_active(true);
        inner.append(&kinds);
        let current = entry("Current PIN or password");
        let current_row = gtk::Box::new(gtk::Orientation::Vertical, 0);
        current_row.append(&current);
        inner.append(&current_row);
        let new1 = entry("New");
        let new2 = entry("New, again");
        inner.append(&new1);
        inner.append(&new2);
        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        let save = gtk::Button::with_label("Save");
        save.set_hexpand(true);
        let remove = gtk::Button::with_label("Remove");
        remove.set_hexpand(true);
        buttons.append(&save);
        buttons.append(&remove);
        inner.append(&buttons);
        let msg = theme::label("", &["msg"], 0.0);
        msg.set_wrap(true);
        inner.append(&msg);
        root.append(&p);

        let (p2, inner2) = water::panel((18, 16, 18, 16), 8);
        inner2.append(&frame::section("Fingerprint"));
        let fp = theme::label("", &["msg"], 0.0);
        fp.set_wrap(true);
        inner2.append(&fp);
        root.append(&p2);
        let hint = theme::label("Forgotten? Over ssh, as root: titan-auth clear --force", &["msg"], 0.0);
        hint.set_wrap(true);
        root.append(&hint);

        let pg = Rc::new(LockPage {
            root,
            state,
            pin,
            pw,
            current,
            current_row,
            new1,
            new2,
            remove,
            msg,
            fp,
            kind_text: std::cell::RefCell::new(""),
            on_kind: Box::new(on_kind),
        });
        let w = Rc::downgrade(&pg);
        save.connect_clicked(move |_| {
            if let Some(pg) = w.upgrade() {
                pg.save();
            }
        });
        let w = Rc::downgrade(&pg);
        pg.remove.connect_clicked(move |_| {
            if let Some(pg) = w.upgrade() {
                pg.clear();
            }
        });
        for e in [&pg.new1, &pg.new2, &pg.current] {
            let w = Rc::downgrade(&pg);
            e.connect_activate(move |_| {
                if let Some(pg) = w.upgrade() {
                    pg.save();
                }
            });
        }
        pg.refresh();
        pg
    }

    pub fn kind_text(&self) -> &'static str {
        *self.kind_text.borrow()
    }

    fn say(&self, text: &str, bad: bool) {
        self.msg.set_text(text);
        if bad {
            self.msg.add_css_class("bad");
        } else {
            self.msg.remove_css_class("bad");
        }
    }

    pub fn refresh(&self) {
        let st = titan_auth::status();
        let kind = st.as_ref().ok().and_then(|s| s.kind).or_else(titan_auth::kind);
        let (text, sub) = match kind {
            Some(Kind::Pin) => ("A PIN locks the screen", "PIN"),
            Some(Kind::Password) => ("A password locks the screen", "Password"),
            None => ("No PIN or password: pulling the bubble unlocks", "Off"),
        };
        self.state.set_text(text);
        self.kind_text.replace(sub);
        (self.on_kind)(sub);
        if kind == Some(Kind::Password) {
            self.pw.set_active(true);
        }
        self.current_row.set_visible(kind.is_some());
        self.remove.set_sensitive(kind.is_some());
        self.fp.set_text(match st.as_ref().map(|s| s.fp.as_str()) {
            Ok("enrolled") => "Enrolled: a finger on the sensor unlocks the lock screen",
            Ok("none") => "Nothing enrolled",
            Ok(_) => "Not available yet: the sensor (a Sunwave SW8201) answers, but reading prints isn't done",
            Err(_) => "The lock service isn't running (titan-authd)",
        });
        if st.is_err() {
            self.say("The lock service isn't running (titan-authd)", true);
        }
    }

    fn clear_fields(&self) {
        for e in [&self.current, &self.new1, &self.new2] {
            e.set_text("");
        }
    }

    fn save(&self) {
        let kind = if self.pin.is_active() { Kind::Pin } else { Kind::Password };
        let (a, b) = (self.new1.text().to_string(), self.new2.text().to_string());
        if a != b {
            self.say("The two new ones differ", true);
            return;
        }
        if let Some(why) = kind.check(&a) {
            self.say(&why, true);
            return;
        }
        let cur = self.current.text().to_string();
        let r = titan_auth::set(kind, titan_auth::kind().map(|_| cur.as_str()), &a);
        let (t, bad) = reply_text(&r, if kind == Kind::Pin { "PIN saved" } else { "Password saved" });
        self.say(&t, bad);
        if r == Reply::Ok {
            self.clear_fields();
        }
        self.refresh();
        if r == Reply::Ok {
            self.say(&t, false);
        }
    }

    fn clear(&self) {
        let r = titan_auth::clear(&self.current.text());
        let (t, bad) = reply_text(&r, "Removed: pulling the bubble unlocks");
        if r == Reply::Ok {
            self.clear_fields();
        }
        self.refresh();
        self.say(&t, bad);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replies() {
        assert_eq!(reply_text(&Reply::Ok, "PIN saved"), ("PIN saved".into(), false));
        assert!(reply_text(&Reply::Wrong(30), "").0.contains("30 s"));
        assert!(reply_text(&Reply::Wrong(0), "").1);
    }
}
