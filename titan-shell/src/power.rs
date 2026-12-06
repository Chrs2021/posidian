//! The power menu (Weston's titan_power, ported call for call; docs/desktop.md, "The power
//! menu"): titan-powerkey asks for it when the power key is held 3 s (the screen on, the session
//! unlocked) with /run/titan/power-menu.request, which is taken and deleted here (left there, after
//! 1 s titan-powerkey starts the old titan-power-menu app instead). It is a full-screen sheet of
//! dark glass on the overlay layer, over everything but the lock screen (apps, Home, the top
//! bar), with the keyboard while it's up. Five buttons: Power off and Restart ask first, Suspend
//! does what a short press does (titan-powerkey's FIFO), Lock shows the lock screen with the
//! screen left on, Cancel closes it. It goes at once when the session locks.
//!
//! It falls in from above, along the z axis: the glass darkens over the screen while the menu
//! drops onto it from near the eye, big and faint at first (HIGH: 55 % bigger), shrinking and
//! coming into view on a gravity curve (FALL_MS), and lands with a small squash (SETTLE_MS); its
//! buttons' shadows lie on the screen under them, far down, wide, soft and faint while they're
//! high, tightening as they land. Dismissed, it lifts back off the same way (RISE_MS, slow then
//! quick), fading as the glass clears. Drawn inside a full-screen transparent surface, so the
//! compositor needs nothing for it but the frost: titan-comp blurs what's behind it (blur.rs,
//! the "titan-power" namespace) wherever the sheet has alpha.
//!
//! For shaky hands: a button acts on release, if the finger is still within SLOP px of it
//! (sliding further off cancels, sliding back arms it again); one finger at a time; touches are
//! ignored while it moves and for GUARD_MS after the menu or a question comes up, so a second tap
//! can't answer a question it just opened. The question's buttons sit at the bottom, away from
//! Power off and Restart.
//!
//! Keyboard: Up/Down, Left/Right and Tab move (a ring shows), Return or Space presses the focused
//! button (Cancel at first), P, R, S, L pick an action and in a question the same letter again
//! says yes; Escape or Back closes the question, then the menu.
//!
//! The file /run/titan/power-menu.dry-run makes Power off and Restart only log what they would
//! run (journalctl -t titan-power-menu).

use gtk::{
    cairo::{self, Context},
    gdk, gio, glib, graphene,
    prelude::*,
    subclass::prelude::*,
};
use std::{
    cell::RefCell,
    f64::consts::PI,
    path::Path,
    rc::Rc,
    time::Duration,
};

use crate::{
    draw::{FONT, baseline, font, inset, rounded_rect, shadow, svg_icon, text_draw, text_width},
    layer::{self, Edge, Keyboard, Layer},
};

const REQUEST: &str = "/run/titan/power-menu.request";
const CTL: &str = "/run/titan-powerkey.ctl"; // "off": suspend
const LOCK: &str = "/run/titan/lock.request";
const DRY_RUN: &str = "/run/titan/power-menu.dry-run";
const BTN_H: f64 = 72.0;
const GAP: f64 = 12.0;
const MARGIN: f64 = 32.0;
const SLOP: f64 = 24.0; // px a finger may stray off a button
const GUARD_MS: f64 = 350.0; // touches ignored after a view comes up
const MAX: usize = 5;
const FALL_MS: f64 = 450.0; // from above the screen down onto it
const SETTLE_MS: f64 = 200.0; // landed: a small squash
const SQUASH: f64 = 0.025;
const RISE_MS: f64 = 340.0; // dismissed: lifted back off
const HIGH: f64 = 0.55; // at its highest the content looks this much bigger (it's nearer)

// 24-unit stroke icons, as titan_ui4's
const ICON_POWER: &str = "M12 3.5v8M7.2 6.3a7.5 7.5 0 1 0 9.6 0";
const ICON_RESTART: &str = "M19.5 12a7.5 7.5 0 1 1-2.2-5.3M19.5 4.5v4.5H15";
const ICON_MOON: &str = "M19.5 14.5A8 8 0 0 1 9.5 4.5a8 8 0 1 0 10 10z";
const ICON_LOCK: &str = "M7 11V8a5 5 0 0 1 10 0v3M5.5 11h13v9h-13z";
const ICON_CLOSE: &str = "M6 6l12 12M18 6L6 18";

#[derive(Clone, Copy, PartialEq)]
enum Act {
    PowerOff,
    Restart,
    Suspend,
    Lock,
    Cancel,
    Back,
    Yes,
}

struct Button {
    label: &'static str,
    icon: &'static str,
    /// picks it from the keyboard
    letter: Option<char>,
    destructive: bool,
    act: Act,
}

const MENU: &[Button] = &[
    Button { label: "Power off", icon: ICON_POWER, letter: Some('p'), destructive: true, act: Act::PowerOff },
    Button { label: "Restart", icon: ICON_RESTART, letter: Some('r'), destructive: false, act: Act::Restart },
    Button { label: "Suspend", icon: ICON_MOON, letter: Some('s'), destructive: false, act: Act::Suspend },
    Button { label: "Lock", icon: ICON_LOCK, letter: Some('l'), destructive: false, act: Act::Lock },
    Button { label: "Cancel", icon: ICON_CLOSE, letter: None, destructive: false, act: Act::Cancel },
];
const ASK_POWER_OFF: &[Button] = &[
    Button { label: "Cancel", icon: ICON_CLOSE, letter: None, destructive: false, act: Act::Back },
    Button { label: "Power off", icon: ICON_POWER, letter: None, destructive: true, act: Act::Yes },
];
const ASK_RESTART: &[Button] = &[
    Button { label: "Cancel", icon: ICON_CLOSE, letter: None, destructive: false, act: Act::Back },
    Button { label: "Restart", icon: ICON_RESTART, letter: None, destructive: false, act: Act::Yes },
];

fn now_ms() -> f64 {
    glib::monotonic_time() as f64 / 1000.0
}

/// to the journal as titan-power-menu (as the app it replaces)
fn log(msg: &str) {
    static IDENT: &[u8] = b"titan-power-menu\0";
    let m = std::ffi::CString::new(msg.replace('\0', "")).unwrap_or_default();
    unsafe {
        libc::openlog(IDENT.as_ptr() as *const libc::c_char, 0, libc::LOG_USER);
        libc::syslog(libc::LOG_INFO, c"%s".as_ptr(), m.as_ptr());
        libc::closelog();
    }
}

#[derive(Clone, Copy)]
struct Pose {
    z: f64,
    content: f64,
    glass: f64,
    squash: f64,
    #[allow(dead_code)]
    moving: bool,
}

fn smooth(a: f64, b: f64, t: f64) -> f64 {
    let t = ((t - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[derive(Clone, Copy, PartialEq)]
enum Motion {
    Hidden,
    Falling(f64),
    Shown,
    Rising(f64),
}

pub struct Power {
    width: f64,
    height: f64,
    /// 0: the menu; 'p' or 'r': its question
    asking: char,
    buttons: &'static [Button],
    /// the keyboard's button
    focus: usize,
    /// the focus ring shows (a key moved it)
    ring: bool,
    /// the touched button, and whether the finger is still on it
    pressed: Option<usize>,
    armed: bool,
    shown_at: f64,
    /// powering off or restarting
    busy: bool,
    dry_run: bool,
    /// under the title
    status: String,
    motion: Motion,
}

impl Power {
    fn new() -> Power {
        let mut p = Power {
            width: 720.0,
            height: 720.0,
            asking: '\0',
            buttons: MENU,
            focus: 0,
            ring: false,
            pressed: None,
            armed: false,
            shown_at: 0.0,
            busy: false,
            dry_run: false,
            status: String::new(),
            motion: Motion::Hidden,
        };
        p.view('\0');
        p
    }

    /// a view comes up: the menu ('\0') or a question
    fn view(&mut self, asking: char) {
        self.asking = asking;
        self.buttons = match asking {
            'p' => ASK_POWER_OFF,
            'r' => ASK_RESTART,
            _ => MENU,
        };
        self.focus = if asking != '\0' { 0 } else { self.buttons.len() - 1 }; // Cancel
        self.pressed = None;
        self.armed = false;
        self.shown_at = now_ms();
    }

    /// button i of the view on screen (x, y, w)
    fn rect(&self, i: usize) -> (f64, f64, f64) {
        let full = self.width - 2.0 * MARGIN;
        if self.asking != '\0' {
            // side by side, at the bottom
            let w = (full - 16.0) / 2.0;
            (MARGIN + i as f64 * (w + 16.0), self.height - BTN_H - 64.0, w)
        } else {
            // a column, a little below the middle
            let col = MAX as f64 * BTN_H + (MAX - 1) as f64 * GAP;
            (MARGIN, (112.0f64).max(((self.height - col) / 2.0).trunc() + 24.0) + i as f64 * (BTN_H + GAP), full)
        }
    }

    /// the button at (x, y), slop px around each counting
    fn hit(&self, x: f64, y: f64, slop: f64) -> Option<usize> {
        (0..self.buttons.len()).find(|&i| {
            let (bx, by, bw) = self.rect(i);
            x >= bx - slop && x < bx + bw + slop && y >= by - slop && y < by + BTN_H + slop
        })
    }

    /// where the menu is in its fall (z axis: 0 on the screen, 1 at its highest, nearest the
    /// eye), how much of the content and of the glass shows, a squash factor, and whether it moves
    fn pose(&mut self, now: f64) -> Pose {
        let still = Pose { z: 0.0, content: 1.0, glass: 1.0, squash: 1.0, moving: false };
        match self.motion {
            Motion::Hidden => Pose { z: 1.0, content: 0.0, glass: 0.0, squash: 1.0, moving: false },
            Motion::Shown => still,
            Motion::Falling(t0) => {
                let t = now - t0;
                if t < FALL_MS {
                    // dropping: gravity (slow, then quick); it comes into view as it nears
                    let u = t / FALL_MS;
                    Pose { z: 1.0 - u * u, content: smooth(0.0, 0.55, u), glass: smooth(0.0, 0.8, u), squash: 1.0, moving: true }
                } else if t < FALL_MS + SETTLE_MS {
                    let v = (t - FALL_MS) / SETTLE_MS;
                    Pose { squash: 1.0 - SQUASH * (PI * v).sin(), moving: true, ..still }
                } else {
                    self.motion = Motion::Shown;
                    self.shown_at = now; // the guard starts when it's still
                    still
                }
            }
            Motion::Rising(t0) => {
                let v = ((now - t0) / RISE_MS).min(1.0);
                if v >= 1.0 {
                    self.motion = Motion::Hidden;
                    return Pose { z: 1.0, content: 0.0, glass: 0.0, squash: 1.0, moving: false };
                }
                // lifted off: slow, then quick, fading as it goes
                Pose { z: v * v, content: 1.0 - smooth(0.15, 1.0, v), glass: 1.0 - smooth(0.0, 1.0, v), squash: 1.0, moving: true }
            }
        }
    }

    /// a button (its shadow is drawn apart, on the screen under it)
    fn draw_button(cr: &Context, b: &Button, x: f64, y: f64, w: f64, pressed: bool, ring: bool) {
        let (h, isz, gap) = (BTN_H, 28.0, 14.0);
        let r = h / 2.0;
        rounded_rect(cr, x, y, w, h, r);
        if b.destructive {
            cr.set_source_rgba(0.86, 0.22, 0.22, if pressed { 0.62 } else { 0.42 });
        } else {
            cr.set_source_rgba(1.0, 1.0, 1.0, if pressed { 0.28 } else { 0.13 });
        }
        let _ = cr.fill();
        inset(cr, x, y, w, h, r, 1.5, 0.32);
        rounded_rect(cr, x + 0.5, y + 0.5, w - 1.0, h - 1.0, r - 0.5);
        cr.set_line_width(1.0);
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.22);
        let _ = cr.stroke();
        if ring {
            rounded_rect(cr, x - 5.0, y - 5.0, w + 10.0, h + 10.0, r + 5.0);
            cr.set_line_width(3.0);
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.9);
            let _ = cr.stroke();
        }
        // the icon and the label, centred together
        font(cr, FONT, true, 21.0);
        let tw = text_width(cr, b.label, 0.0);
        let cx = x + (w - (isz + gap + tw)) / 2.0;
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.95);
        svg_icon(cr, b.icon, cx, y + (h - isz) / 2.0, isz, 2.0);
        let base = baseline(cr, y, h);
        text_draw(cr, b.label, cx + isz + gap, base, 0.0, 0.97, 1.0, 3.0, 0.35);
    }

    /// centred lines of text, wrapped at maxw, from baseline y
    fn wrap(cr: &Context, text: &str, cx: f64, mut y: f64, maxw: f64, lh: f64, alpha: f64) {
        let mut line = String::new();
        for word in text.split_whitespace() {
            if !line.is_empty() {
                let next = format!("{line} {word}");
                if text_width(cr, &next, 0.0) <= maxw {
                    line = next;
                    continue;
                }
                text_draw(cr, &line, cx - text_width(cr, &line, 0.0) / 2.0, y, 0.0, alpha, 1.0, 3.0, 0.3);
                y += lh;
            }
            line = word.to_string();
        }
        if !line.is_empty() {
            text_draw(cr, &line, cx - text_width(cr, &line, 0.0) / 2.0, y, 0.0, alpha, 1.0, 3.0, 0.3);
        }
    }

    pub fn redraw(&mut self, cr: &Context, w: f64, h: f64) {
        if w <= 0.0 {
            return;
        }
        self.width = w;
        self.height = h;
        let p = self.pose(now_ms());
        cr.set_operator(cairo::Operator::Source);
        cr.set_source_rgba(0.0, 0.0, 0.0, 0.0);
        let _ = cr.paint();
        cr.set_operator(cairo::Operator::Over);
        if p.content <= 0.0 && p.glass <= 0.0 {
            return;
        }
        // the glass, in place on the screen, darkening as the menu comes down: Weston's dark
        // glass over titan-comp's blur (blur.rs: it frosts what's behind wherever this has alpha,
        // so the frost comes and goes with the glass)
        let g = cairo::LinearGradient::new(0.0, 0.0, 0.0, h);
        g.add_color_stop_rgba(0.0, 0.06, 0.07, 0.10, 0.58 * p.glass);
        g.add_color_stop_rgba(1.0, 0.02, 0.02, 0.04, 0.74 * p.glass);
        cr.rectangle(0.0, 0.0, w, h);
        let _ = cr.set_source(&g);
        let _ = cr.fill();

        // the content above the screen: nearer the eye it looks bigger (about the middle)
        let k = (1.0 + HIGH * p.z) * p.squash;
        let (cx, cy) = (w / 2.0, h / 2.0);
        let proj = |x: f64, y: f64| (cx + (x - cx) * k, cy + (y - cy) * k);
        // its shadows fall on the screen under it: the higher, the further down, the wider and
        // softer, the fainter
        for i in 0..self.buttons.len() {
            let (x, y, bw) = self.rect(i);
            let (px, py) = proj(x, y);
            let (pw, ph) = (bw * k, BTN_H * k);
            shadow(cr, px, py, pw, ph, ph / 2.0, 4.0 + 46.0 * p.z, 14.0 + 50.0 * p.z, 0.35 * (1.0 - 0.7 * p.z) * p.content);
        }
        cr.push_group();
        cr.translate(cx, cy);
        cr.scale(k, k);
        cr.translate(-cx, -cy);
        if self.asking == '\0' {
            font(cr, FONT, true, 30.0);
            text_draw(cr, "Power", MARGIN, 66.0, 0.0, 0.97, 1.0, 4.0, 0.35);
        } else {
            let q = if self.asking == 'p' { "Power off?" } else { "Restart?" };
            font(cr, FONT, true, 34.0);
            text_draw(cr, q, (w - text_width(cr, q, 0.0)) / 2.0, h * 0.36, 0.0, 0.97, 1.0, 4.0, 0.35);
            font(cr, FONT, false, 21.0);
            let say = if self.asking == 'p' {
                "The phone switches off. Press the power key to start it again."
            } else {
                "The phone restarts; the desktop is back in about half a minute."
            };
            Self::wrap(cr, say, w / 2.0, h * 0.36 + 52.0, w - 120.0, 30.0, 0.8);
        }
        if !self.status.is_empty() {
            font(cr, FONT, false, 17.0);
            text_draw(cr, &self.status, MARGIN, 96.0, 0.0, 0.72, 1.0, 3.0, 0.3);
        }
        if self.busy {
            cr.push_group();
        }
        for (i, b) in self.buttons.iter().enumerate() {
            let (x, y, bw) = self.rect(i);
            Self::draw_button(cr, b, x, y, bw, self.pressed == Some(i) && self.armed, self.ring && i == self.focus);
        }
        if self.busy {
            let _ = cr.pop_group_to_source();
            let _ = cr.paint_with_alpha(0.4);
        }
        let _ = cr.pop_group_to_source();
        cr.identity_matrix();
        let _ = cr.paint_with_alpha(p.content);
    }

    fn still(&self) -> bool {
        self.motion == Motion::Shown
    }

    fn down(&mut self, x: f64, y: f64) {
        if self.busy || !self.still() || now_ms() - self.shown_at < GUARD_MS {
            return;
        }
        self.pressed = self.hit(x, y, 4.0);
        self.armed = self.pressed.is_some();
        self.ring = false;
    }

    fn moved(&mut self, x: f64, y: f64) {
        if let Some(p) = self.pressed {
            self.armed = self.hit(x, y, SLOP) == Some(p);
        }
    }

    /// the finger lifted: the button it was on, if it still is
    fn up(&mut self) -> Option<Act> {
        let p = self.pressed.take();
        let armed = std::mem::take(&mut self.armed);
        p.filter(|_| armed).map(|i| self.buttons[i].act)
    }
}

// ---- the widget and the window ----

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct PowerView {
        pub power: RefCell<Option<super::Power>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PowerView {
        const NAME: &'static str = "TitanPowerView";
        type Type = super::PowerView;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for PowerView {}

    impl WidgetImpl for PowerView {
        fn snapshot(&self, s: &gtk::Snapshot) {
            let obj = self.obj();
            let (w, h) = (obj.width() as f64, obj.height() as f64);
            let cr = s.append_cairo(&graphene::Rect::new(0.0, 0.0, w as f32, h as f32));
            if let Some(p) = self.power.borrow_mut().as_mut() {
                p.redraw(&cr, w, h);
            }
        }
    }
}

glib::wrapper! {
    pub struct PowerView(ObjectSubclass<imp::PowerView>) @extends gtk::Widget;
}

pub struct PowerMenu {
    win: gtk::ApplicationWindow,
    view: PowerView,
    anim: RefCell<Option<glib::SourceId>>,
    close_timer: RefCell<Option<glib::SourceId>>,
    /// the session is locked (the lock screen's): no menu then
    pub locked: Rc<dyn Fn() -> bool>,
    _watch: RefCell<Option<gio::FileMonitor>>,
}

impl PowerMenu {
    fn with<R>(&self, f: impl FnOnce(&mut Power) -> R) -> R {
        f(self.view.imp().power.borrow_mut().as_mut().unwrap())
    }

    pub fn shown(&self) -> bool {
        self.win.is_visible() && self.with(|p| matches!(p.motion, Motion::Falling(_) | Motion::Shown))
    }

    /// frames while the sheet moves
    fn animate(self: &Rc<Self>) {
        self.view.queue_draw();
        if self.anim.borrow().is_some() {
            return;
        }
        let me = Rc::downgrade(self);
        let id = glib::timeout_add_local(Duration::from_millis(16), move || {
            let Some(pm) = me.upgrade() else { return glib::ControlFlow::Break };
            pm.view.queue_draw();
            let m = pm.with(|p| {
                p.pose(now_ms());
                p.motion
            });
            match m {
                Motion::Falling(_) | Motion::Rising(_) => glib::ControlFlow::Continue,
                Motion::Hidden => {
                    pm.win.set_visible(false);
                    pm.anim.replace(None);
                    glib::ControlFlow::Break
                }
                Motion::Shown => {
                    pm.anim.replace(None);
                    glib::ControlFlow::Break
                }
            }
        });
        self.anim.replace(Some(id));
    }

    /// the power key was held: it falls in from above
    pub fn show(self: &Rc<Self>) {
        if (self.locked)() || self.shown() {
            return;
        }
        let dry = Path::new(DRY_RUN).exists();
        self.with(|p| {
            *p = Power::new();
            p.dry_run = dry;
            if dry {
                p.status = "Dry run".into();
            }
            p.motion = Motion::Falling(now_ms());
        });
        self.win.set_visible(true);
        self.animate();
    }

    /// dismissed: back up the way it came
    pub fn dismiss(self: &Rc<Self>) {
        if !self.win.is_visible() {
            return;
        }
        if let Some(id) = self.close_timer.take() {
            id.remove();
        }
        self.with(|p| {
            if !matches!(p.motion, Motion::Rising(_) | Motion::Hidden) {
                p.motion = Motion::Rising(now_ms());
                p.pressed = None;
            }
        });
        self.animate();
    }

    /// at once (the session locks)
    pub fn close_now(&self) {
        if let Some(id) = self.anim.take() {
            id.remove();
        }
        if let Some(id) = self.close_timer.take() {
            id.remove();
        }
        self.with(|p| p.motion = Motion::Hidden);
        self.win.set_visible(false);
    }

    fn act(self: &Rc<Self>, a: Act) {
        if self.with(|p| p.busy) {
            return;
        }
        match a {
            Act::PowerOff => self.with(|p| p.view('p')),
            Act::Restart => self.with(|p| p.view('r')),
            Act::Back => self.with(|p| p.view('\0')),
            Act::Cancel => self.dismiss(),
            Act::Suspend => {
                use std::{io::Write, os::unix::fs::OpenOptionsExt};
                log("suspend");
                let r = std::fs::OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open(CTL).and_then(|mut f| f.write_all(b"off\n"));
                match r {
                    Ok(()) => self.dismiss(),
                    Err(e) => {
                        log(&format!("{CTL}: {e}"));
                        self.with(|p| p.status = "titan-powerkey isn't running".into());
                    }
                }
            }
            Act::Lock => {
                log("lock");
                match std::fs::File::create(LOCK) {
                    Ok(_) => self.dismiss(), // (the lock closes it at once anyway)
                    Err(e) => log(&format!("{LOCK}: {e}")),
                }
            }
            Act::Yes => {
                let verb = if self.with(|p| p.asking == 'p') { "poweroff" } else { "reboot" };
                self.with(|p| p.view('\0'));
                if self.with(|p| p.dry_run) {
                    log(&format!("dry run: systemctl {verb}"));
                    self.with(|p| p.status = format!("Dry run: systemctl {verb}"));
                    let me = Rc::downgrade(self);
                    let id = glib::timeout_add_local_once(Duration::from_millis(1500), move || {
                        if let Some(pm) = me.upgrade() {
                            pm.close_timer.replace(None);
                            pm.dismiss();
                        }
                    });
                    self.close_timer.replace(Some(id));
                } else {
                    log(&format!("systemctl {verb}"));
                    use std::os::unix::process::CommandExt;
                    let mut c = std::process::Command::new("systemctl");
                    c.arg(verb);
                    unsafe {
                        c.pre_exec(|| {
                            libc::setsid();
                            Ok(())
                        });
                    }
                    match c.spawn() {
                        Ok(_) => self.with(|p| {
                            p.busy = true;
                            p.status = if verb == "poweroff" { "Powering off…" } else { "Restarting…" }.into();
                        }),
                        Err(e) => {
                            log(&format!("systemctl: {e}"));
                            self.with(|p| p.status = e.to_string());
                        }
                    }
                }
            }
        }
        self.view.queue_draw();
    }

    fn key(self: &Rc<Self>, keyval: gdk::Key, code: u32) -> bool {
        if !self.shown() || self.with(|p| p.busy) {
            return false;
        }
        const KEY_BACK: u32 = 158 + 8; // as an X keycode
        let name = keyval.name().map(|n| n.to_string()).unwrap_or_default();
        let step = match name.as_str() {
            "Up" | "Left" | "ISO_Left_Tab" => -1,
            "Down" | "Right" | "Tab" => 1,
            _ => 0,
        };
        if step != 0 {
            self.with(|p| {
                let n = p.buttons.len() as i64;
                p.focus = ((p.focus as i64 + step + n) % n) as usize;
                p.ring = true;
            });
            self.view.queue_draw();
        } else if matches!(name.as_str(), "Return" | "KP_Enter" | "space") {
            let a = self.with(|p| p.buttons[p.focus].act);
            self.act(a);
        } else if code == KEY_BACK || name == "Escape" {
            if self.with(|p| p.asking != '\0') {
                self.act(Act::Back);
            } else {
                self.dismiss();
            }
        } else if let Some(c) = keyval.to_unicode().filter(|c| c.is_ascii_alphabetic()) {
            let c = c.to_ascii_lowercase();
            let a = self.with(|p| {
                if p.asking != '\0' {
                    // the letter again: yes
                    (c == p.asking).then(|| p.buttons[p.buttons.len() - 1].act)
                } else {
                    p.buttons.iter().find(|b| b.letter == Some(c)).map(|b| b.act)
                }
            });
            if let Some(a) = a {
                self.act(a);
            }
        } else {
            return false;
        }
        true
    }

    /// titan-powerkey's request: there now, or when it comes
    fn take_request(self: &Rc<Self>) {
        if Path::new(REQUEST).exists() && !(self.locked)() && std::fs::remove_file(REQUEST).is_ok() {
            self.show();
        }
    }
}

pub fn power_menu(app: &gtk::Application, locked: impl Fn() -> bool + 'static) -> Rc<PowerMenu> {
    let win = gtk::ApplicationWindow::new(app);
    win.set_title(Some("titan-power"));
    // over everything but the lock screen (mapped after the top bar, so over it too), the
    // whole screen, the keyboard while it's up
    layer::init(&win, Layer::Overlay, "titan-power", &[Edge::Top, Edge::Bottom, Edge::Left, Edge::Right], -1, Keyboard::Exclusive);
    win.set_default_size(720, 720);
    // see-through: it draws its own sheet
    win.add_css_class("titan-power");
    let css = gtk::CssProvider::new();
    css.load_from_data("window.titan-power { background: transparent; }");
    gtk::style_context_add_provider_for_display(&WidgetExt::display(&win), &css, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    let view: PowerView = glib::Object::new();
    view.set_hexpand(true);
    view.set_vexpand(true);
    view.imp().power.replace(Some(Power::new()));
    win.set_child(Some(&view));
    let pm = Rc::new(PowerMenu {
        win: win.clone(),
        view: view.clone(),
        anim: RefCell::new(None),
        close_timer: RefCell::new(None),
        locked: Rc::new(locked),
        _watch: RefCell::new(None),
    });

    // the finger (or the pointer): acts on release, still on the button
    let drag = gtk::GestureDrag::new();
    let me = Rc::downgrade(&pm);
    drag.connect_drag_begin(move |_, x, y| {
        if let Some(pm) = me.upgrade() {
            pm.with(|p| p.down(x, y));
            pm.view.queue_draw();
        }
    });
    let me = Rc::downgrade(&pm);
    drag.connect_drag_update(move |g, dx, dy| {
        let Some(pm) = me.upgrade() else { return };
        let Some((x0, y0)) = g.start_point() else { return };
        pm.with(|p| p.moved(x0 + dx, y0 + dy));
        pm.view.queue_draw();
    });
    let me = Rc::downgrade(&pm);
    drag.connect_drag_end(move |g, dx, dy| {
        let Some(pm) = me.upgrade() else { return };
        if let Some((x0, y0)) = g.start_point() {
            pm.with(|p| p.moved(x0 + dx, y0 + dy));
        }
        let a = pm.with(|p| p.up());
        pm.view.queue_draw();
        if let Some(a) = a {
            pm.act(a);
        }
    });
    let me = Rc::downgrade(&pm);
    drag.connect_cancel(move |_, _| {
        if let Some(pm) = me.upgrade() {
            pm.with(|p| {
                p.pressed = None;
                p.armed = false;
            });
            pm.view.queue_draw();
        }
    });
    view.add_controller(drag);
    let keys = gtk::EventControllerKey::new();
    let me = Rc::downgrade(&pm);
    keys.connect_key_pressed(move |_, keyval, code, _| {
        let Some(pm) = me.upgrade() else { return glib::Propagation::Proceed };
        if pm.key(keyval, code) { glib::Propagation::Stop } else { glib::Propagation::Proceed }
    });
    win.add_controller(keys);

    // titan-powerkey's request file
    match gio::File::for_path(REQUEST).monitor_file(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE) {
        Ok(m) => {
            let me = Rc::downgrade(&pm);
            m.connect_changed(move |_, _, _, ev| {
                if matches!(ev, gio::FileMonitorEvent::Created | gio::FileMonitorEvent::ChangesDoneHint)
                    && let Some(pm) = me.upgrade()
                {
                    pm.take_request();
                }
            });
            pm._watch.replace(Some(m));
        }
        Err(e) => eprintln!("titan-shell: {REQUEST}: {e}"),
    }
    pm.take_request();
    pm
}
