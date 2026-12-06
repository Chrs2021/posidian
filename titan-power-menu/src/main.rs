//! titan-power-menu: the power menu as an app, on titan-ui (the Rust port of the Python
//! titan-power-menu in the overlay). titan-shell has its own power menu; titan-powerkey starts
//! this one only when nobody takes /run/titan/power-menu.request within a second (no
//! titan-shell, as under Weston).
//!
//! Power off and Restart ask first; Suspend does what a short press does (titan-powerkey's FIFO);
//! Lock shows the lock screen with the screen left on (the compositor's lock request); Cancel,
//! Back or Esc close it. On the keyboard the arrows and Tab move between the buttons (in the
//! question too), Return or Space presses one, and the first letters (P, R, S, L) pick an
//! action; in a question the same letter again says yes. It closes by itself when the screen
//! goes off or the session locks.
//!
//! --dry-run (or the file /run/titan/power-menu.dry-run) only logs what Power off and Restart
//! would run, for testing.

use gtk::prelude::*;
use gtk::{gdk, glib};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
use titan_ui::{app, assets, frame::AppWindow, glass::GlassButton, theme};

const POWERKEY_CTL: &str = "/run/titan-powerkey.ctl"; // "off": screen off + suspend
const LOCK_REQUEST: &str = "/run/titan/lock.request"; // the compositor locks, deletes it
const LOCKED_FLAG: &str = "/run/titan/locked"; // the lock screen is up
const SCREEN_OFF_FLAG: &str = "/run/titan/screen.off";

// 24-unit stroke icons, as the Python app's
const POWER: &str = "M12 3.5v8M7.2 6.3a7.5 7.5 0 1 0 9.6 0";
const MOON: &str = "M19.5 14.5A8 8 0 0 1 9.5 4.5a8 8 0 1 0 10 10z";

const CSS: &str = "
.hint { font-size: 16px; color: rgba(255, 255, 255, 0.78); }
";

fn dry_run() -> bool {
    std::env::args().skip(1).any(|a| a == "--dry-run") || std::path::Path::new("/run/titan/power-menu.dry-run").exists()
}

/// to the journal (syslog, as titan-power-menu)
fn log(msg: &str) {
    static IDENT: &[u8] = b"titan-power-menu\0";
    let m = std::ffi::CString::new(msg.replace('\0', " ")).unwrap();
    unsafe {
        libc::openlog(IDENT.as_ptr().cast(), 0, libc::LOG_USER);
        libc::syslog(libc::LOG_INFO, c"%s".as_ptr(), m.as_ptr());
    }
}

/// what a key does in the menu: a step between buttons, or an action's letter
#[derive(Debug, PartialEq)]
enum Key {
    Step(i32),
    Letter(char),
    Other,
}

fn key_of(name: &str) -> Key {
    match name {
        "Up" | "Left" | "ISO_Left_Tab" => Key::Step(-1),
        "Down" | "Right" | "Tab" => Key::Step(1),
        n if n.chars().count() == 1 => Key::Letter(n.chars().next().unwrap().to_ascii_lowercase()),
        _ => Key::Other,
    }
}

/// the GlassButtons inside a widget, in order
fn glass_buttons(w: &gtk::Widget) -> Vec<GlassButton> {
    let mut out = Vec::new();
    let mut c = w.first_child();
    while let Some(x) = c {
        match x.clone().downcast::<GlassButton>() {
            Ok(b) => out.push(b),
            Err(x) => out.extend(glass_buttons(&x)),
        }
        c = x.next_sibling();
    }
    out
}

struct Menu {
    win: AppWindow,
    buttons: Vec<GlassButton>,
    busy: Cell<bool>,
    /// the letter of the question open
    asking: Cell<Option<char>>,
    dry: bool,
    weak: RefCell<std::rc::Weak<Menu>>,
}

impl Menu {
    fn new(app: &gtk::Application) -> Rc<Self> {
        let dry = dry_run();
        let win = AppWindow::new(app, "Power", if dry { Some("Dry run") } else { None }, None);
        theme::add_css(&WidgetExt::display(&win), CSS);
        let col = gtk::Box::new(gtk::Orientation::Vertical, 12);
        col.set_valign(gtk::Align::Center);
        col.set_vexpand(true);
        col.set_margin_bottom(24);
        let specs: [(&str, &str, &str); 5] = [
            ("Power off", POWER, "destructive"),
            ("Restart", assets::icon("refresh"), ""),
            ("Suspend", MOON, ""),
            ("Lock", assets::icon("lock"), ""),
            ("Cancel", assets::icon("close"), ""),
        ];
        let mut buttons = Vec::new();
        for (text, icon, kind) in specs {
            let mut b = GlassButton::new(Some(text)).with_icon(icon).with_height(72).with_text_size(21);
            if !kind.is_empty() {
                b = b.with_kind(kind);
            }
            b.set_hexpand(true);
            col.append(&b);
            buttons.push(b);
        }
        win.body().append(&col);
        let m = Rc::new(Menu {
            win,
            buttons,
            busy: Cell::new(false),
            asking: Cell::new(None),
            dry,
            weak: RefCell::new(std::rc::Weak::new()),
        });
        m.weak.replace(Rc::downgrade(&m));
        for (i, b) in m.buttons.iter().enumerate() {
            let w = Rc::downgrade(&m);
            b.connect_clicked(move |_| {
                if let Some(m) = w.upgrade() {
                    if !m.busy.get() {
                        m.action(i);
                    }
                }
            });
        }
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let w = Rc::downgrade(&m);
        keys.connect_key_pressed(move |_, keyval, _, _| match w.upgrade() {
            Some(m) => m.on_key(keyval),
            None => glib::Propagation::Proceed,
        });
        m.win.add_controller(keys);
        let cancel = m.buttons[4].clone();
        m.win.connect_map(move |_| {
            let c = cancel.clone();
            glib::idle_add_local_once(move || {
                c.grab_focus();
            });
        });
        let w = Rc::downgrade(&m);
        glib::timeout_add_local(std::time::Duration::from_millis(500), move || match w.upgrade() {
            Some(m) => m.watch(),
            None => glib::ControlFlow::Break,
        });
        m
    }

    /// the question's scrim, while one is open
    fn dialog(&self) -> Option<gtk::Widget> {
        let mut c = self.win.overlay().first_child();
        while let Some(x) = c {
            if x.has_css_class("titan-scrim") {
                return Some(x);
            }
            c = x.next_sibling();
        }
        None
    }

    fn on_key(&self, keyval: gdk::Key) -> glib::Propagation {
        if self.busy.get() {
            return glib::Propagation::Proceed;
        }
        let name = keyval.name().map(|n| n.to_string()).unwrap_or_default();
        let dialog = self.dialog();
        // the question's Cancel and yes, or the menu's buttons
        let buttons = match &dialog {
            Some(d) => glass_buttons(d),
            None => self.buttons.clone(),
        };
        match key_of(&name) {
            Key::Step(step) if !buttons.is_empty() => {
                let focus = gtk::prelude::GtkWindowExt::focus(&self.win);
                let n = buttons.len() as i32;
                let i = focus
                    .and_then(|f| buttons.iter().position(|b| b.upcast_ref::<gtk::Widget>() == &f))
                    .map_or(n - 1, |i| i as i32);
                buttons[((i + step).rem_euclid(n)) as usize].grab_focus();
                self.win.set_focus_visible(true);
                glib::Propagation::Stop
            }
            Key::Letter(c) if dialog.is_some() => {
                if Some(c) == self.asking.get() {
                    if let Some(yes) = buttons.last() {
                        yes.activate_button(); // the letter again: yes
                    }
                    glib::Propagation::Stop
                } else {
                    glib::Propagation::Proceed
                }
            }
            Key::Letter(c) if dialog.is_none() => match "prsl".find(c) {
                Some(i) => {
                    self.action(i);
                    glib::Propagation::Stop
                }
                None => glib::Propagation::Proceed,
            },
            _ => glib::Propagation::Proceed,
        }
    }

    fn action(&self, i: usize) {
        match i {
            0 => self.ask(
                'p',
                "Power off?",
                "The phone switches off. Press the power key to start it again.",
                "Power off",
                ("Powering off…", "poweroff"),
            ),
            1 => self.ask(
                'r',
                "Restart?",
                "The phone restarts; the desktop is back in about half a minute.",
                "Restart",
                ("Restarting…", "reboot"),
            ),
            2 => self.suspend(),
            3 => self.lock(),
            _ => self.win.close(),
        }
    }

    fn ask(&self, letter: char, title: &str, detail: &str, ok: &str, run: (&'static str, &'static str)) {
        self.asking.set(Some(letter));
        let w = self.weak.borrow().clone();
        self.win.confirm(title, detail, ok, letter == 'p', move || {
            if let Some(m) = w.upgrade() {
                m.run(run.0, run.1);
            }
        });
    }

    /// the screen went off or the session locked: nothing to choose
    fn watch(&self) -> glib::ControlFlow {
        let p = |f: &str| std::path::Path::new(f).exists();
        if !self.busy.get() && (p(SCREEN_OFF_FLAG) || p(LOCKED_FLAG)) {
            self.win.close();
            return glib::ControlFlow::Break;
        }
        glib::ControlFlow::Continue
    }

    fn run(&self, text: &str, verb: &str) {
        let cmd = format!("systemctl {verb}");
        if self.dry {
            log(&format!("dry run: {cmd}"));
            self.win.header().set_subtitle(Some(&format!("Dry run: {cmd}")));
            let win = self.win.clone();
            glib::timeout_add_local_once(std::time::Duration::from_millis(1500), move || win.close());
            return;
        }
        log(&cmd);
        self.busy.set(true);
        self.win.header().set_subtitle(Some(text));
        for b in &self.buttons {
            b.set_sensitive(false);
        }
        let r = std::process::Command::new("systemctl")
            .arg(verb)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .process_group(0)
            .spawn();
        if let Err(e) = r {
            log(&format!("{verb}: {e}"));
            self.busy.set(false);
            self.win.header().set_subtitle(Some(&e.to_string()));
            for b in &self.buttons {
                b.set_sensitive(true);
            }
        }
    }

    fn suspend(&self) {
        log("suspend");
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let r = std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(POWERKEY_CTL)
            .and_then(|mut f| f.write_all(b"off\n"));
        if let Err(e) = r {
            log(&format!("{POWERKEY_CTL}: {e}"));
            self.win.header().set_subtitle(Some("titan-powerkey isn't running"));
            return;
        }
        self.win.close();
    }

    fn lock(&self) {
        log("lock");
        if let Err(e) = std::fs::File::create(LOCK_REQUEST) {
            log(&format!("{LOCK_REQUEST}: {e}"));
            return;
        }
        self.win.close();
    }
}

use std::os::unix::process::CommandExt;

fn main() -> glib::ExitCode {
    // GTK must not see --dry-run as one of its own options
    app::run("org.titanpocket.power", Some("titan-power-menu"), move |a| {
        let m = Menu::new(a);
        let win = m.win.clone();
        win.connect_close_request(move |_| {
            let _ = &m;
            glib::Propagation::Proceed
        });
        win
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys() {
        assert_eq!(key_of("Tab"), Key::Step(1));
        assert_eq!(key_of("ISO_Left_Tab"), Key::Step(-1));
        assert_eq!(key_of("P"), Key::Letter('p'));
        assert_eq!(key_of("r"), Key::Letter('r'));
        assert_eq!(key_of("Return"), Key::Other);
        assert_eq!("prsl".find('s'), Some(2));
    }
}
