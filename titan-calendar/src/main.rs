//! titan-calendar: a calendar for the Titan Pocket (GTK 4, titan-ui) that syncs with Google
//! Calendar and CalDAV servers (iCloud, Fastmail, Nextcloud, ...) (docs/desktop.md, "Calendar").
//!
//! The month as a grid (a dot an event, in its calendar's colour) over the chosen day's events;
//! an event opens in a form to change it or delete it, + adds one (once, or repeating daily,
//! weekly, monthly or yearly). Everything works offline: changes apply to the phone's copy at
//! once and are sent at the next sync (store.rs, sync.rs). The accounts are the Accounts app's
//! (titan-accounts, in Settings: those with Calendar turned on); the account page lists each
//! one's calendars to pick those shown, and opens the Accounts app.
//!
//! A change to an occurrence of a repeating event changes that occurrence only (an exception:
//! Google's, or a RECURRENCE-ID in the CalDAV object); a new repeating event takes the rule. Times are shown and
//! entered in the phone's time zone.
//!
//! Keys on the month: arrows move a day or a week, Page Up/Down a month, T today, N a new
//! event, Return the day's first event, A the account page, R sync now.
//!
//! TITAN_CALENDAR_FAKE=1 shows demo calendars and sends nothing (TITAN_CALENDAR_TODAY=YYYY-MM-DD
//! fixes today); TITAN_CALENDAR_DIR keeps the copy there; TITAN_ACCOUNTS_DIR the accounts.

mod birthdays;
mod caldav;
mod google;
mod model;
mod store;
mod sync;

use gtk::{cairo, gdk, glib, pango, prelude::*};
use jiff::{
    ToSpan, Zoned,
    civil::{Date, Time},
    tz::TimeZone,
};
use model::{When, grid_start};
use titan_account::account::{Account, Accounts, Kind, Secrets, Service};
use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
    sync::mpsc,
    time::Duration,
};
use store::{Op, Store};
use titan_ui::{
    app,
    check::WaterCheck,
    frame::{self, AppWindow, Choice},
    glass::GlassButton,
    theme, water,
};

const CSS: &str = "
.month { font-size: 25px; font-weight: bold; }
.wday { font-size: 14px; font-weight: bold; color: rgba(255, 255, 255, 0.62); }
.daytitle { font-size: 19px; font-weight: bold; }
.event { background-color: rgba(255, 255, 255, 0.10); border: 1px solid rgba(255, 255, 255, 0.16); border-radius: 20px; padding: 8px 14px 8px 10px; }
.etime { font-size: 15px; color: rgba(255, 255, 255, 0.76); }
.etitle { font-size: 20px; font-weight: bold; }
.eplace { font-size: 15px; color: rgba(255, 255, 255, 0.72); }
.empty { font-size: 18px; color: rgba(255, 255, 255, 0.76); }
.flabel { font-size: 16px; color: rgba(255, 255, 255, 0.78); }
.note { font-size: 16px; color: rgba(255, 255, 255, 0.82); }
.err { font-size: 16px; color: #FF6B7A; }
entry.field { font-size: 19px; min-height: 46px; }
textview.notes { font-size: 18px; min-height: 110px; }
";

const ICON_ACCOUNT: &str = "M16 8a4 4 0 1 1-8 0a4 4 0 0 1 8 0zM4.5 20.5a7.5 7.5 0 0 1 15 0";
const FONT: &str = "Atkinson Hyperlegible";
const ACCENT: (f64, f64, f64) = (0.50, 0.85, 1.0); // water::ACCENT
const INK: (f64, f64, f64) = (0.08, 0.10, 0.16);
const SYNC_EVERY_S: u32 = 900;
const REPEATS: [(&str, Option<&str>); 5] = [("Once", None), ("Daily", Some("DAILY")), ("Weekly", Some("WEEKLY")), ("Monthly", Some("MONTHLY")), ("Yearly", Some("YEARLY"))];

enum Msg {
    Synced(sync::Outcome),
}

/// the accounts with Calendar on (the Accounts app's; Calendar's own Google sign-in brought in
/// the first time)
fn calendar_accounts(dir: &std::path::Path) -> Vec<Account> {
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/root".into()));
    Accounts::load_or_import(dir, &home.join(".config")).using(Service::Calendar)
}

/// the copy kept to these accounts; what Calendar kept before accounts goes to the Google account
/// brought in from its own sign-in
fn keep_accounts(st: &mut Store, accounts: &[Account], dir: &std::path::Path) {
    let mut ids: Vec<String> = accounts.iter().map(|a| a.id.clone()).collect();
    // the contacts' birthdays: a calendar of the phone's own
    ids.push(birthdays::ACCOUNT.into());
    let old = accounts.iter().find(|a| a.kind == Kind::Google && titan_account::google::Token::load(dir, &a.id).is_some_and(|t| t.email.is_empty())).map(|a| a.id.clone());
    st.keep_accounts(&ids, old.as_deref());
}

/// the event form's fields
struct Form {
    title: gtk::Entry,
    cals: Vec<(String, String)>,
    cal_i: Cell<usize>,
    all_day: WaterCheck,
    sd: gtk::Entry,
    st: gtk::Entry,
    ed: gtk::Entry,
    et: gtk::Entry,
    repeat: Option<Choice>,
    place: gtk::Entry,
    notes: gtk::TextView,
    err: gtk::Label,
    /// (calendar, event) when it's a change
    existing: Option<(String, String)>,
    occurrence: bool,
}

struct Cal {
    win: AppWindow,
    tz: TimeZone,
    dir: PathBuf,
    fake: bool,
    today: Cell<Date>,
    month: Cell<Date>,
    sel: Cell<Date>,
    store: RefCell<Store>,
    stack: gtk::Stack,
    actions: Vec<gtk::Widget>,
    grid: gtk::DrawingArea,
    month_label: gtk::Label,
    day_title: gtk::Label,
    list: gtk::Box,
    edit_page: gtk::Box,
    acct_page: gtk::Box,
    form: RefCell<Option<Rc<Form>>>,
    syncing: Cell<bool>,
    again: Cell<bool>,
    soon: RefCell<Option<glib::SourceId>>,
    /// the last sync's trouble: (what, an error)
    note: RefCell<Option<(String, bool)>>,
    /// the accounts with Calendar on (the Accounts app's), and when their file was read
    accounts: RefCell<Vec<Account>>,
    /// when the contacts' file was last made into Birthdays
    bday_stamp: Cell<Option<std::time::SystemTime>>,
    stamp: Cell<Option<std::time::SystemTime>>,
    /// each account's trouble at the last sync
    troubles: RefCell<Vec<(String, sync::Trouble)>>,
    tx: mpsc::Sender<Msg>,
    rx: mpsc::Receiver<Msg>,
    workers: Cell<u32>,
    polling: Cell<bool>,
}

fn label(text: &str, css: &str, xalign: f32) -> gtk::Label {
    theme::label(text, &[css], xalign)
}

fn entry(text: &str, placeholder: &str, chars: i32) -> gtk::Entry {
    let e = gtk::Entry::new();
    e.set_text(text);
    e.set_placeholder_text(Some(placeholder));
    e.add_css_class("field");
    if chars > 0 {
        e.set_width_chars(chars);
        e.set_max_width_chars(chars);
    }
    e
}

fn clear(b: &gtk::Box) {
    while let Some(c) = b.first_child() {
        b.remove(&c);
    }
}

/// "9", "930", "09:30", "9.30", "9h30"
fn parse_time(s: &str) -> Option<Time> {
    let s = s.trim();
    let (h, m) = match s.find([':', '.', 'h']) {
        Some(i) => (&s[..i], &s[i + 1..]),
        None if s.len() > 2 => (&s[..s.len() - 2], &s[s.len() - 2..]),
        None => (s, "0"),
    };
    Time::new(h.trim().parse().ok()?, m.trim().parse().ok()?, 0, 0).ok()
}

fn parse_date(s: &str) -> Option<Date> {
    s.trim().parse().ok()
}

fn hm(t: Time) -> String {
    format!("{:02}:{:02}", t.hour(), t.minute())
}

fn rounded(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let r = r.min(w / 2.0).min(h / 2.0);
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -std::f64::consts::FRAC_PI_2, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, std::f64::consts::FRAC_PI_2);
    cr.arc(x + r, y + h - r, r, std::f64::consts::FRAC_PI_2, std::f64::consts::PI);
    cr.arc(x + r, y + r, r, std::f64::consts::PI, 1.5 * std::f64::consts::PI);
    cr.close_path();
}

/// a program, in its own session (the browser)
fn spawn_detached(cmd: &[&str]) {
    use std::os::unix::process::CommandExt;
    let mut c = std::process::Command::new(cmd[0]);
    c.args(&cmd[1..]).stdin(std::process::Stdio::null());
    unsafe {
        c.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    match c.spawn() {
        Ok(mut ch) => {
            std::thread::spawn(move || ch.wait());
        }
        Err(e) => eprintln!("titan-calendar: {}: {e}", cmd[0]),
    }
}


impl Cal {
    fn new(app: &gtk::Application) -> Rc<Cal> {
        let tz = TimeZone::system();
        let fake = std::env::var("TITAN_CALENDAR_FAKE").is_ok_and(|v| v == "1");
        let dir = titan_account::account::config_dir();
        let today = sync::today(&tz);
        let mut st = if fake && std::env::var_os("TITAN_CALENDAR_DIR").is_none() { Store::default() } else { Store::load(&Store::path()) };
        let accounts = if fake { vec![] } else { calendar_accounts(&dir) };
        if fake {
            if st.calendars.is_empty() {
                let (c, e) = sync::demo(today, &tz);
                let c = c.into_iter().map(|mut x| { x.id = model::qid("demo", &x.id); x }).collect();
                let e = e.into_iter().map(|(k, v)| (model::qid("demo", &k), v)).collect();
                st.fetched("demo", c, e, jiff::Timestamp::now().as_second());
            }
        } else {
            keep_accounts(&mut st, &accounts, &dir);
        }

        let win = AppWindow::new(app, "Calendar", None, None);
        theme::add_css(&WidgetExt::display(&win), CSS);
        let add = frame::round_button("plus", 46.0, Some("New event (N)"));
        let acct = frame::round_button(ICON_ACCOUNT, 46.0, Some("Account and calendars (A)"));
        win.header().add_action(&add);
        win.header().add_action(&acct);

        // the month: its name and the arrows, the weekdays, the grid
        let page = gtk::Box::new(gtk::Orientation::Vertical, 8);
        page.set_margin_start(frame::MARGIN);
        page.set_margin_end(frame::MARGIN);
        page.set_margin_bottom(frame::MARGIN);
        let nav = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let month_label = label("", "month", 0.0);
        month_label.set_hexpand(true);
        month_label.set_margin_start(6);
        let prev = frame::round_button("back", 42.0, Some("Previous month (Page Up)"));
        let next = frame::round_button("forward", 42.0, Some("Next month (Page Down)"));
        let today_btn = GlassButton::new(Some("Today")).with_height(42).with_text_size(16);
        nav.append(&month_label);
        nav.append(&prev);
        nav.append(&next);
        nav.append(&today_btn);
        page.append(&nav);
        let wdays = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        wdays.set_homogeneous(true);
        for d in ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"] {
            wdays.append(&label(d, "wday", 0.5));
        }
        page.append(&wdays);
        let grid = gtk::DrawingArea::new();
        grid.set_content_height(6 * 44);
        grid.set_hexpand(true);
        page.append(&grid);
        let day_title = label("", "daytitle", 0.0);
        day_title.set_margin_top(4);
        day_title.set_margin_start(6);
        page.append(&day_title);
        let list = gtk::Box::new(gtk::Orientation::Vertical, 8);
        list.set_margin_bottom(8);
        page.append(&frame::scroll(&list, water::ACCENT));

        let stack = gtk::Stack::new();
        stack.set_vexpand(true);
        stack.add_named(&page, Some("main"));
        let edit_page = gtk::Box::new(gtk::Orientation::Vertical, 0);
        stack.add_named(&edit_page, Some("edit"));
        let acct_page = gtk::Box::new(gtk::Orientation::Vertical, 0);
        stack.add_named(&acct_page, Some("account"));
        win.body().append(&stack);

        let (tx, rx) = mpsc::channel();
        let stamp = Accounts::stamp(&dir);
        let c = Rc::new(Cal {
            win,
            tz,
            dir,
            fake,
            today: Cell::new(today),
            month: Cell::new(today.first_of_month()),
            sel: Cell::new(today),
            store: RefCell::new(st),
            stack,
            actions: vec![add.clone().upcast::<gtk::Widget>(), acct.clone().upcast::<gtk::Widget>()],
            grid,
            month_label,
            day_title,
            list,
            edit_page,
            acct_page,
            form: RefCell::new(None),
            syncing: Cell::new(false),
            again: Cell::new(false),
            soon: RefCell::new(None),
            note: RefCell::new(None),
            accounts: RefCell::new(accounts),
            bday_stamp: Cell::new(None),
            stamp: Cell::new(stamp),
            troubles: RefCell::new(Vec::new()),
            tx,
            rx,
            workers: Cell::new(0),
            polling: Cell::new(false),
        });

        let w = Rc::downgrade(&c);
        c.win.header().set_on_back(move || {
            let Some(c) = w.upgrade() else { return };
            if c.stack.visible_child_name().as_deref() == Some("main") {
                c.win.close();
            } else {
                c.show_main();
            }
        });
        let w = Rc::downgrade(&c);
        add.connect_clicked(move |_| {
            if let Some(c) = w.upgrade() {
                c.open_form(None);
            }
        });
        let w = Rc::downgrade(&c);
        acct.connect_clicked(move |_| {
            if let Some(c) = w.upgrade() {
                c.open_account();
            }
        });
        let w = Rc::downgrade(&c);
        prev.connect_clicked(move |_| {
            if let Some(c) = w.upgrade() {
                c.shift_month(-1);
            }
        });
        let w = Rc::downgrade(&c);
        next.connect_clicked(move |_| {
            if let Some(c) = w.upgrade() {
                c.shift_month(1);
            }
        });
        let w = Rc::downgrade(&c);
        today_btn.connect_clicked(move |_| {
            if let Some(c) = w.upgrade() {
                c.select(c.today.get());
            }
        });

        let w = Rc::downgrade(&c);
        c.grid.set_draw_func(move |_, cr, width, height| {
            if let Some(c) = w.upgrade() {
                c.draw_grid(cr, width as f64, height as f64);
            }
        });
        // a tap picks a day; a sideways swipe turns the month
        let drag = gtk::GestureDrag::new();
        let w = Rc::downgrade(&c);
        drag.connect_drag_end(move |g, dx, dy| {
            let (Some(c), Some((x, y))) = (w.upgrade(), g.start_point()) else { return };
            if dx.abs() < 16.0 && dy.abs() < 16.0 {
                c.tap_grid(x, y);
            } else if dx.abs() > 50.0 && dx.abs() > dy.abs() * 1.3 {
                c.shift_month(if dx < 0.0 { 1 } else { -1 });
            }
        });
        c.grid.add_controller(drag);

        // before the focused button: Return and the arrows are the month's
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let w = Rc::downgrade(&c);
        keys.connect_key_pressed(move |_, key, _, mods| {
            let Some(c) = w.upgrade() else { return glib::Propagation::Proceed };
            if c.key(key, mods) { glib::Propagation::Stop } else { glib::Propagation::Proceed }
        });
        c.win.add_controller(keys);

        // back in front: the Accounts app may have changed the accounts
        let w = Rc::downgrade(&c);
        c.win.connect_is_active_notify(move |win| {
            if let Some(c) = w.upgrade()
                && win.is_active()
            {
                c.reload_accounts();
            }
        });

        // today moves at midnight; Google is asked again now and then
        let w = Rc::downgrade(&c);
        glib::timeout_add_seconds_local(60, move || {
            let Some(c) = w.upgrade() else { return glib::ControlFlow::Break };
            let t = sync::today(&c.tz);
            if t != c.today.get() {
                let follow = c.sel.get() == c.today.get();
                c.today.set(t);
                if follow {
                    c.select(t);
                } else {
                    c.refresh();
                }
            }
            glib::ControlFlow::Continue
        });
        let w = Rc::downgrade(&c);
        glib::timeout_add_seconds_local(SYNC_EVERY_S, move || {
            let Some(c) = w.upgrade() else { return glib::ControlFlow::Break };
            c.sync_now();
            glib::ControlFlow::Continue
        });

        c.refresh();
        c.sync_now();
        c
    }

    fn signed_in(&self) -> bool {
        self.fake || !self.accounts.borrow().is_empty()
    }

    /// the Accounts app (`args`: --add, --edit ID); this app reads the accounts again when it's
    /// next in front
    fn open_accounts(&self, args: &[&str]) {
        let bin = std::env::var("TITAN_ACCOUNTS_APP").unwrap_or_else(|_| "/usr/local/bin/titan-accounts".into());
        let mut cmd = vec![bin.as_str()];
        cmd.extend_from_slice(args);
        spawn_detached(&cmd);
    }

    /// the accounts as the Accounts app left them, if they changed
    fn reload_accounts(self: &Rc<Self>) {
        if self.fake {
            return;
        }
        // the contacts' birthdays, if they changed
        let mut bs = self.bday_stamp.get();
        let (from, to) = sync::window(self.today.get());
        let changed = birthdays::apply(&mut self.store.borrow_mut(), from, to, &mut bs, false);
        self.bday_stamp.set(bs);
        if changed {
            let _ = self.store.borrow().save();
            self.refresh();
        }
        let stamp = Accounts::stamp(&self.dir);
        if stamp == self.stamp.get() {
            return;
        }
        self.stamp.set(stamp);
        let accounts = calendar_accounts(&self.dir);
        {
            let mut st = self.store.borrow_mut();
            keep_accounts(&mut st, &accounts, &self.dir);
            let _ = st.save();
        }
        *self.accounts.borrow_mut() = accounts;
        self.troubles.borrow_mut().clear();
        if self.stack.visible_child_name().as_deref() == Some("account") {
            self.fill_account();
        }
        self.refresh();
        self.sync_now();
    }

    // ---- the month ----

    fn draw_grid(&self, cr: &cairo::Context, w: f64, h: f64) {
        let month = self.month.get();
        let start = grid_start(month);
        let end = start.checked_add(41.days()).unwrap_or(start);
        let colours = self.store.borrow().colours(start, end, &self.tz);
        let (cw, ch) = (w / 7.0, h / 6.0);
        cr.select_font_face(FONT, cairo::FontSlant::Normal, cairo::FontWeight::Bold);
        for i in 0..42i64 {
            let Ok(d) = start.checked_add(i.days()) else { continue };
            let (x, y) = ((i % 7) as f64 * cw, (i / 7) as f64 * ch);
            let (sel, today, inside) = (d == self.sel.get(), d == self.today.get(), d.month() == month.month());
            rounded(cr, x + 2.5, y + 2.5, cw - 5.0, ch - 5.0, 13.0);
            if sel {
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.88);
            } else {
                cr.set_source_rgba(1.0, 1.0, 1.0, if inside { 0.08 } else { 0.03 });
            }
            let _ = cr.fill_preserve();
            if today && !sel {
                cr.set_source_rgba(ACCENT.0, ACCENT.1, ACCENT.2, 0.95);
                cr.set_line_width(2.5);
            } else {
                cr.set_source_rgba(1.0, 1.0, 1.0, if sel { 0.0 } else { 0.14 });
                cr.set_line_width(1.0);
            }
            let _ = cr.stroke();
            let n = d.day().to_string();
            cr.set_font_size(17.0);
            let ext = cr.text_extents(&n).ok();
            let tw = ext.map_or(10.0, |e| e.x_advance());
            if sel {
                cr.set_source_rgb(INK.0, INK.1, INK.2);
            } else if today {
                cr.set_source_rgb(ACCENT.0, ACCENT.1, ACCENT.2);
            } else {
                cr.set_source_rgba(1.0, 1.0, 1.0, if inside { 0.95 } else { 0.38 });
            }
            cr.move_to(x + (cw - tw) / 2.0, y + ch * 0.5);
            let _ = cr.show_text(&n);
            // a dot an event (four at most), in its calendar's colour
            if let Some(cs) = colours.get(&d) {
                let k = cs.len().min(4);
                let gap = 9.0;
                let x0 = x + cw / 2.0 - gap * (k as f64 - 1.0) / 2.0;
                for (j, (r, g, b)) in cs.iter().take(k).enumerate() {
                    cr.new_path();
                    cr.arc(x0 + gap * j as f64, y + ch - 11.0, 3.4, 0.0, 2.0 * std::f64::consts::PI);
                    cr.set_source_rgba(*r, *g, *b, if inside || sel { 1.0 } else { 0.5 });
                    let _ = cr.fill();
                }
            }
        }
    }

    fn tap_grid(self: &Rc<Self>, x: f64, y: f64) {
        let (w, h) = (self.grid.width() as f64, self.grid.height() as f64);
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let col = ((x / (w / 7.0)) as i64).clamp(0, 6);
        let row = ((y / (h / 6.0)) as i64).clamp(0, 5);
        if let Ok(d) = grid_start(self.month.get()).checked_add((row * 7 + col).days()) {
            self.select(d);
        }
    }

    fn select(self: &Rc<Self>, d: Date) {
        self.sel.set(d);
        if d.first_of_month() != self.month.get() {
            self.month.set(d.first_of_month());
        }
        self.refresh();
    }

    fn shift_month(self: &Rc<Self>, n: i64) {
        let m = self.month.get().checked_add(n.months()).unwrap_or(self.month.get());
        // the same day of the month there (or its last)
        let day = self.sel.get().day().min(m.days_in_month());
        self.select(m.with().day(day).build().unwrap_or(m));
    }

    fn refresh(self: &Rc<Self>) {
        let (m, d, today) = (self.month.get(), self.sel.get(), self.today.get());
        self.month_label.set_text(&m.strftime("%B %Y").to_string());
        let mut t = d.strftime("%A %-d %B").to_string();
        if d.year() != today.year() {
            t.push_str(&format!(" {}", d.year()));
        }
        if d == today {
            t.push_str(" \u{b7} Today");
        }
        self.day_title.set_text(&t);
        self.grid.queue_draw();
        self.fill_list();
        self.show_status();
    }

    fn fill_list(self: &Rc<Self>) {
        clear(&self.list);
        let st = self.store.borrow();
        let day = st.day(self.sel.get(), &self.tz);
        if day.is_empty() {
            let msg = if self.signed_in() { "No events. Tap + to add one." } else { "No calendar account yet: tap the account button to add one." };
            let l = label(msg, "empty", 0.0);
            l.set_wrap(true);
            l.set_margin_start(6);
            l.set_margin_top(6);
            self.list.append(&l);
            return;
        }
        let me = Rc::downgrade(self);
        for (cal, ev, span) in day {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
            row.add_css_class("event");
            let bar = gtk::DrawingArea::new();
            bar.set_content_width(7);
            let rgb = cal.rgb();
            bar.set_draw_func(move |_, cr, w, h| {
                rounded(cr, 0.0, 2.0, w as f64, h as f64 - 4.0, 3.5);
                cr.set_source_rgb(rgb.0, rgb.1, rgb.2);
                let _ = cr.fill();
            });
            row.append(&bar);
            let texts = gtk::Box::new(gtk::Orientation::Vertical, 1);
            texts.set_hexpand(true);
            let mut when = span.label(self.sel.get());
            if ev.repeats() {
                when.push_str(" \u{b7} Repeats");
            }
            texts.append(&label(&when, "etime", 0.0));
            let t = label(ev.title(), "etitle", 0.0);
            t.set_ellipsize(pango::EllipsizeMode::End);
            texts.append(&t);
            if let Some(p) = ev.location.as_deref().filter(|p| !p.trim().is_empty()) {
                let l = label(p, "eplace", 0.0);
                l.set_ellipsize(pango::EllipsizeMode::End);
                texts.append(&l);
            }
            row.append(&texts);
            let click = gtk::GestureClick::new();
            let (cid, eid) = (cal.id.clone(), ev.id.clone());
            let w = me.clone();
            click.connect_released(move |_, _, _, _| {
                if let Some(c) = w.upgrade() {
                    let key = Some((cid.clone(), eid.clone()));
                    glib::idle_add_local_once(move || c.open_form(key));
                }
            });
            row.add_controller(click);
            self.list.append(&row);
        }
    }

    fn show_status(&self) {
        let st = self.store.borrow();
        let mut s = if self.fake {
            "Demo calendars".to_string()
        } else if !self.signed_in() {
            "No account".to_string()
        } else if self.syncing.get() {
            "Syncing\u{2026}".to_string()
        } else if let Some((n, _)) = self.note.borrow().as_ref() {
            n.clone()
        } else if let Some(t) = st.synced_at {
            let z = jiff::Timestamp::from_second(t).unwrap_or_default().to_zoned(self.tz.clone());
            if z.date() == self.today.get() { format!("Synced {}", z.strftime("%H:%M")) } else { format!("Synced {}", z.strftime("%-d %b")) }
        } else {
            "Not synced yet".to_string()
        };
        let n = st.pending.len();
        if n > 0 && !self.fake {
            s.push_str(&format!(" \u{b7} {n} change{} waiting", if n == 1 { "" } else { "s" }));
        }
        if self.stack.visible_child_name().as_deref() == Some("main") {
            self.win.header().set_subtitle(Some(&s));
        }
    }

    fn show_main(self: &Rc<Self>) {
        // (leaving the account page doesn't stop a sign-in under way)
        self.form.replace(None);
        self.stack.set_visible_child_name("main");
        self.win.header().set_title("Calendar");
        for a in &self.actions {
            a.set_visible(true);
        }
        self.refresh();
    }

    fn show_page(&self, name: &str, title: &str, subtitle: Option<&str>) {
        self.stack.set_visible_child_name(name);
        self.win.header().set_title(title);
        self.win.header().set_subtitle(subtitle);
        for a in &self.actions {
            a.set_visible(false);
        }
    }

    fn key(self: &Rc<Self>, key: gdk::Key, mods: gdk::ModifierType) -> bool {
        if self.stack.visible_child_name().as_deref() != Some("main") || mods.intersects(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::ALT_MASK) {
            return false;
        }
        let d = self.sel.get();
        let step = |n: i64| d.checked_add(n.days()).unwrap_or(d);
        match key.name().as_deref().unwrap_or("") {
            "Left" => self.select(step(-1)),
            "Right" => self.select(step(1)),
            "Up" => self.select(step(-7)),
            "Down" => self.select(step(7)),
            "Page_Up" => self.shift_month(-1),
            "Page_Down" => self.shift_month(1),
            "Return" | "KP_Enter" => {
                let first = self.store.borrow().day(d, &self.tz).first().map(|(c, e, _)| (c.id.clone(), e.id.clone()));
                if let Some(k) = first {
                    self.open_form(Some(k));
                }
            }
            _ => match key.to_unicode().map(|c| c.to_ascii_lowercase()) {
                Some('t') => self.select(self.today.get()),
                Some('n') => self.open_form(None),
                Some('a') => self.open_account(),
                Some('r') => {
                    self.note.replace(None);
                    self.sync_now();
                }
                _ => return false,
            },
        }
        true
    }

    // ---- the event form ----

    fn open_form(self: &Rc<Self>, key: Option<(String, String)>) {
        let st = self.store.borrow();
        let writable: Vec<(String, String)> = st.calendars.iter().filter(|c| c.writable()).map(|c| (c.id.clone(), c.name().to_string())).collect();
        let found = key.as_ref().and_then(|(c, e)| Some((st.calendar(c)?.clone(), st.event(c, e)?.clone())));
        if key.is_some() && found.is_none() {
            return;
        }
        if found.is_none() && writable.is_empty() {
            drop(st);
            self.note.replace(Some((if self.signed_in() { "No calendar to add to" } else { "Add an account to add events" }.into(), true)));
            self.show_status();
            return;
        }
        drop(st);
        let tz = &self.tz;
        // what it starts with: the event's, or the chosen day at the next hour (9:00 on another day)
        let (title, place, notes, all_day, sd, st_t, ed, et_t, cal_id, read_only, occurrence) = match &found {
            Some((cal, ev)) => {
                let span = ev.span(tz).unwrap_or(model::Span { start: Zoned::now(), end: Zoned::now(), all_day: false });
                let (a, b) = span.days();
                (
                    ev.summary.clone().unwrap_or_default(),
                    ev.location.clone().unwrap_or_default(),
                    ev.description.clone().unwrap_or_default(),
                    span.all_day,
                    a,
                    span.start.time(),
                    if span.all_day { b } else { span.end.date() },
                    span.end.time(),
                    cal.id.clone(),
                    !cal.writable(),
                    ev.recurring_event_id.is_some(),
                )
            }
            None => {
                let d = self.sel.get();
                let now = Zoned::now().with_time_zone(tz.clone());
                let h = if d == self.today.get() { (now.hour() + 1).min(23) } else { 9 };
                let s = Time::new(h, 0, 0, 0).unwrap_or(Time::midnight());
                let e = Time::new((h + 1).min(23), if h == 23 { 59 } else { 0 }, 0, 0).unwrap_or(s);
                let primary = self.store.borrow().calendars.iter().find(|c| c.writable() && c.primary == Some(true)).map(|c| c.id.clone());
                (String::new(), String::new(), String::new(), false, d, s, d, e, primary.unwrap_or_else(|| writable[0].0.clone()), false, false)
            }
        };
        let cals = if found.is_some() {
            let name = self.store.borrow().calendar(&cal_id).map(|c| c.name().to_string()).unwrap_or_default();
            vec![(cal_id.clone(), name)]
        } else {
            writable
        };
        let cal_i = cals.iter().position(|c| c.0 == cal_id).unwrap_or(0);

        clear(&self.edit_page);
        let page = gtk::Box::new(gtk::Orientation::Vertical, 10);
        page.set_margin_start(frame::MARGIN + 4);
        page.set_margin_end(frame::MARGIN + 4);
        page.set_margin_bottom(frame::MARGIN);
        let title_e = entry(&title, "Title", 0);
        page.append(&title_e);
        let cal_btn = GlassButton::new(Some(&format!("Calendar: {}", cals[cal_i].1))).with_height(46).with_text_size(17);
        cal_btn.set_sensitive(cals.len() > 1);
        page.append(&cal_btn);
        let all_day_c = WaterCheck::new("All day", "", all_day);
        page.append(&all_day_c);
        let when_row = |name: &str, d: Date, t: Time| {
            let r = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let l = label(name, "flabel", 0.0);
            l.set_width_chars(6);
            r.append(&l);
            let de = entry(&d.to_string(), "YYYY-MM-DD", 11);
            de.set_hexpand(true);
            let te = entry(&hm(t), "HH:MM", 5);
            r.append(&de);
            r.append(&te);
            (r, de, te)
        };
        let (r1, sd_e, st_e) = when_row("Starts", sd, st_t);
        let (r2, ed_e, et_e) = when_row("Ends", ed, et_t);
        st_e.set_visible(!all_day);
        et_e.set_visible(!all_day);
        page.append(&r1);
        page.append(&r2);
        let repeat = if found.is_none() {
            let r = gtk::Box::new(gtk::Orientation::Vertical, 4);
            r.append(&label("Repeats", "flabel", 0.0));
            let ch = Choice::new(&REPEATS.map(|x| x.0), 0, true, 44, 15);
            r.append(&ch);
            page.append(&r);
            Some(ch)
        } else {
            None
        };
        if occurrence {
            let n = label("Part of a repeating event: changes here apply to this occurrence only.", "note", 0.0);
            n.set_wrap(true);
            page.append(&n);
        }
        let place_e = entry(&place, "Place", 0);
        page.append(&place_e);
        page.append(&label("Notes", "flabel", 0.0));
        let notes_v = gtk::TextView::new();
        notes_v.add_css_class("notes");
        notes_v.set_wrap_mode(gtk::WrapMode::WordChar);
        notes_v.set_top_margin(8);
        notes_v.set_bottom_margin(8);
        notes_v.set_left_margin(10);
        notes_v.set_right_margin(10);
        notes_v.buffer().set_text(&notes);
        page.append(&notes_v);
        let err = label("", "err", 0.0);
        err.set_wrap(true);
        err.set_visible(false);
        page.append(&err);
        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        buttons.set_margin_top(4);
        if read_only {
            let n = label("This calendar is read only.", "note", 0.0);
            n.set_hexpand(true);
            buttons.append(&n);
            for w in [title_e.upcast_ref::<gtk::Widget>(), all_day_c.upcast_ref(), sd_e.upcast_ref(), st_e.upcast_ref(), ed_e.upcast_ref(), et_e.upcast_ref(), place_e.upcast_ref()] {
                w.set_sensitive(false);
            }
            notes_v.set_editable(false);
        } else {
            if found.is_some() {
                let del = GlassButton::new(Some("Delete")).with_icon(titan_ui::assets::icon("trash")).with_height(50).with_text_size(17).with_kind("destructive");
                let w = Rc::downgrade(self);
                del.connect_clicked(move |_| {
                    if let Some(c) = w.upgrade() {
                        c.delete_event();
                    }
                });
                buttons.append(&del);
            }
            let save = GlassButton::new(Some("Save")).with_icon(titan_ui::assets::icon("check")).with_height(50).with_text_size(17).with_kind("suggested");
            save.set_hexpand(true);
            let w = Rc::downgrade(self);
            save.connect_clicked(move |_| {
                if let Some(c) = w.upgrade() {
                    c.save_event();
                }
            });
            buttons.append(&save);
        }
        page.append(&buttons);
        self.edit_page.append(&frame::scroll(&page, water::ACCENT));

        let form = Rc::new(Form {
            title: title_e.clone(),
            cals,
            cal_i: Cell::new(cal_i),
            all_day: all_day_c.clone(),
            sd: sd_e,
            st: st_e.clone(),
            ed: ed_e,
            et: et_e.clone(),
            repeat,
            place: place_e,
            notes: notes_v,
            err,
            existing: key,
            occurrence,
        });
        let f = Rc::downgrade(&form);
        cal_btn.connect_clicked(move |b| {
            let Some(f) = f.upgrade() else { return };
            let i = (f.cal_i.get() + 1) % f.cals.len();
            f.cal_i.set(i);
            b.set_label(Some(&format!("Calendar: {}", f.cals[i].1)));
        });
        all_day_c.connect_toggled(move |_, on| {
            st_e.set_visible(!on);
            et_e.set_visible(!on);
        });
        // Return in the title saves
        let w = Rc::downgrade(self);
        title_e.connect_activate(move |_| {
            if let Some(c) = w.upgrade() {
                c.save_event();
            }
        });
        self.form.replace(Some(form));
        let heading = if read_only {
            "Event"
        } else if found.is_some() {
            "Edit event"
        } else {
            "New event"
        };
        // a change: which calendar it's in (a new one's is on its button)
        let sub = found.as_ref().map(|(c, _)| c.name().to_string());
        self.show_page("edit", heading, sub.as_deref());
        if !read_only && found.is_none() {
            title_e.grab_focus();
        } else {
            // not the title, all selected: a key would replace it
            gtk::prelude::GtkWindowExt::set_focus(&self.win, None::<&gtk::Widget>);
        }
    }

    fn form_error(&self, f: &Form, msg: &str) {
        f.err.set_text(msg);
        f.err.set_visible(true);
    }

    fn save_event(self: &Rc<Self>) {
        let Some(f) = self.form.borrow().clone() else { return };
        let (Some(sd), Some(ed)) = (parse_date(&f.sd.text()), parse_date(&f.ed.text())) else {
            return self.form_error(&f, "Dates are year-month-day, like 2026-11-12.");
        };
        let all_day = f.all_day.is_active();
        let (start, end) = if all_day {
            if ed < sd {
                return self.form_error(&f, "It ends before it starts.");
            }
            (When::day(sd), When::day(ed.tomorrow().unwrap_or(ed)))
        } else {
            let (Some(st), Some(et)) = (parse_time(&f.st.text()), parse_time(&f.et.text())) else {
                return self.form_error(&f, "Times are hours and minutes, like 09:30.");
            };
            let (Ok(zs), Ok(ze)) = (sd.to_datetime(st).to_zoned(self.tz.clone()), ed.to_datetime(et).to_zoned(self.tz.clone())) else {
                return self.form_error(&f, "That time doesn't exist here (a clock change).");
            };
            if ze < zs {
                return self.form_error(&f, "It ends before it starts.");
            }
            (When::at(&zs), When::at(&ze))
        };
        let b = f.notes.buffer();
        let notes = b.text(&b.start_iter(), &b.end_iter(), false).to_string();
        let rrule = f.repeat.as_ref().and_then(|c| REPEATS[c.selected()].1).map(|r| format!("RRULE:FREQ={r}"));
        let body = sync::body(&f.title.text(), &f.place.text(), &notes, start, end, rrule.as_deref(), f.existing.is_some());
        {
            let mut st = self.store.borrow_mut();
            match &f.existing {
                Some((cal, id)) => st.queue(Op::Patch { cal: cal.clone(), id: id.clone(), body }),
                None => {
                    let id = st.new_local_id();
                    st.queue(Op::Insert { cal: f.cals[f.cal_i.get()].0.clone(), id, body });
                }
            }
            let _ = st.save();
        }
        self.sel.set(sd);
        self.month.set(sd.first_of_month());
        self.show_main();
        self.sync_soon();
    }

    fn delete_event(self: &Rc<Self>) {
        let Some(f) = self.form.borrow().clone() else { return };
        let Some((cal, id)) = f.existing.clone() else { return };
        let title = f.title.text().to_string();
        let w = Rc::downgrade(self);
        self.win.confirm(
            if f.occurrence { "Delete this occurrence?" } else { "Delete this event?" },
            if title.trim().is_empty() { "" } else { &title },
            "Delete",
            true,
            move || {
                let Some(c) = w.upgrade() else { return };
                {
                    let mut st = c.store.borrow_mut();
                    st.queue(Op::Delete { cal: cal.clone(), id: id.clone() });
                    let _ = st.save();
                }
                c.show_main();
                c.sync_soon();
            },
        );
    }

    // ---- the account page ----

    fn open_account(self: &Rc<Self>) {
        self.fill_account();
        self.show_page("account", "Accounts", Some(if self.fake { "Demo" } else { "Calendars shown" }));
    }

    fn fill_account(self: &Rc<Self>) {
        clear(&self.acct_page);
        let page = gtk::Box::new(gtk::Orientation::Vertical, 10);
        page.set_margin_start(frame::MARGIN + 4);
        page.set_margin_end(frame::MARGIN + 4);
        page.set_margin_bottom(frame::MARGIN);
        let note = |t: &str, css: &str| {
            let l = label(t, css, 0.0);
            l.set_wrap(true);
            l
        };
        let st = self.store.borrow();
        // each account (the demo's calendars without one), its calendars to show or hide
        let mut groups: Vec<(String, String, String)> = self.accounts.borrow().iter().map(|a| (a.id.clone(), a.title(), a.kind.label().to_string())).collect();
        if self.fake {
            groups.push(("demo".into(), "Demo calendars".into(), "nothing is sent anywhere".into()));
        }
        if groups.is_empty() {
            page.append(&note("No account has Calendar turned on. Accounts are kept in Settings, Accounts: Google, iCloud, Fastmail, or any CalDAV server (Nextcloud, Radicale, ...).", "note"));
        }
        for (id, title, kind) in &groups {
            let s = frame::section(&format!("{title} \u{b7} {kind}"));
            s.set_margin_top(6);
            page.append(&s);
            if let Some((_, t)) = self.troubles.borrow().iter().find(|(a, _)| a == id) {
                let text = match t {
                    sync::Trouble::Offline(_) => "Offline: it syncs when there's a connection.".to_string(),
                    sync::Trouble::SignIn(m) => format!("Sign-in refused ({m}): open it in Accounts."),
                    sync::Trouble::Other(m) => m.clone(),
                };
                page.append(&note(&text, if matches!(t, sync::Trouble::Offline(_)) { "note" } else { "err" }));
            }
            let cals: Vec<&model::Calendar> = st.calendars.iter().filter(|c| model::split_qid(&c.id).0 == id).collect();
            if cals.is_empty() {
                page.append(&note("No calendars yet (not synced).", "note"));
            }
            for cal in cals {
                let hint = match cal.access_role.as_deref() {
                    Some("owner") | Some("writer") => "",
                    Some("freeBusyReader") => "Free/busy only",
                    _ => "Read only",
                };
                let chk = WaterCheck::new(cal.name(), hint, !st.hidden.contains(&cal.id));
                let chk = match &cal.background_color {
                    Some(c) => chk.with_accent(c),
                    None => chk,
                };
                let w = Rc::downgrade(self);
                let cid = cal.id.clone();
                chk.connect_toggled(move |_, on| {
                    let Some(c) = w.upgrade() else { return };
                    let mut st = c.store.borrow_mut();
                    if on {
                        st.hidden.remove(&cid);
                    } else {
                        st.hidden.insert(cid.clone());
                    }
                    let _ = st.save();
                });
                page.append(&chk);
            }
            if !self.fake && id != "demo" {
                let open = GlassButton::new(Some("Account settings")).with_height(50).with_text_size(17);
                let w = Rc::downgrade(self);
                let aid = id.clone();
                open.connect_clicked(move |_| {
                    if let Some(c) = w.upgrade() {
                        c.open_accounts(&["--edit", &aid]);
                    }
                });
                page.append(&open);
            }
        }
        if !self.fake {
            page.append(&frame::section("Sync"));
            let when = match st.synced_at {
                Some(t) => {
                    let z = jiff::Timestamp::from_second(t).unwrap_or_default().to_zoned(self.tz.clone());
                    format!("Last synced {}.", z.strftime("%-d %B, %H:%M"))
                }
                None => "Not synced yet.".into(),
            };
            let n = st.pending.len();
            let waiting = if n > 0 { format!(" {n} change{} waiting to be sent.", if n == 1 { "" } else { "s" }) } else { String::new() };
            page.append(&note(&format!("{when}{waiting}"), "note"));
            if let Some((msg, true)) = self.note.borrow().as_ref() {
                page.append(&note(msg, "err"));
            }
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            row.set_homogeneous(true);
            let now = GlassButton::new(Some("Sync now")).with_icon(titan_ui::assets::icon("refresh")).with_height(50).with_text_size(17);
            let w = Rc::downgrade(self);
            now.connect_clicked(move |_| {
                if let Some(c) = w.upgrade() {
                    c.note.replace(None);
                    c.sync_now();
                }
            });
            let add = GlassButton::new(Some("Add account")).with_icon(titan_ui::assets::icon("plus")).with_height(50).with_text_size(17).with_kind("suggested");
            let w = Rc::downgrade(self);
            add.connect_clicked(move |_| {
                if let Some(c) = w.upgrade() {
                    c.open_accounts(&["--add"]);
                }
            });
            row.append(&now);
            row.append(&add);
            page.append(&row);
        }
        drop(st);
        self.acct_page.append(&frame::scroll(&page, water::ACCENT));
    }

    // ---- syncing ----

    /// a change was made: sync shortly (changes made together go together)
    fn sync_soon(self: &Rc<Self>) {
        if let Some(id) = self.soon.take() {
            id.remove();
        }
        let w = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(Duration::from_millis(1500), move || {
            if let Some(c) = w.upgrade() {
                c.soon.replace(None);
                c.sync_now();
            }
        });
        self.soon.replace(Some(id));
    }

    /// where each account's calendars come from (its password read now)
    fn sources(&self) -> Vec<sync::Source> {
        let secrets = Secrets::load(&self.dir);
        self.accounts
            .borrow()
            .iter()
            .map(|a| {
                let src = if a.kind == Kind::Google {
                    sync::Src::Google(google::Api::for_account(self.dir.clone(), a.id.clone()))
                } else {
                    sync::Src::Dav(titan_account::dav::Client::new(&a.dav_user(), secrets.get(&a.id).unwrap_or("")), a.dav.url.clone())
                };
                sync::Source { account: a.id.clone(), src }
            })
            .collect()
    }

    fn sync_now(self: &Rc<Self>) {
        if self.syncing.get() {
            self.again.set(true);
            return;
        }
        if self.fake {
            // demo: every change "goes", events made here get ids
            let mut st = self.store.borrow_mut();
            let renamed: Vec<_> = st.pending.iter().filter_map(|o| matches!(o, Op::Insert { .. }).then(|| (o.cal().to_string(), o.id().to_string(), format!("demo-{}", o.id())))).collect();
            let n: Vec<usize> = (0..st.pending.len()).collect();
            st.sent(&n, &renamed);
            st.synced_at = Some(jiff::Timestamp::now().as_second());
            let _ = st.save();
            return;
        }
        if !self.signed_in() {
            self.show_status();
            return;
        }
        let ops = {
            let mut st = self.store.borrow_mut();
            st.in_flight = st.pending.len();
            st.pending.clone()
        };
        self.syncing.set(true);
        self.show_status();
        let mut sources = self.sources();
        let (tx, tz, today) = (self.tx.clone(), self.tz.clone(), self.today.get());
        std::thread::spawn(move || {
            let _ = tx.send(Msg::Synced(sync::run(&mut sources, &ops, today, &tz)));
        });
        self.watch();
    }

    /// a worker started: its answer is read on the main thread
    fn watch(self: &Rc<Self>) {
        self.workers.set(self.workers.get() + 1);
        if self.polling.replace(true) {
            return;
        }
        let w = Rc::downgrade(self);
        glib::timeout_add_local(Duration::from_millis(100), move || {
            let Some(c) = w.upgrade() else { return glib::ControlFlow::Break };
            while let Ok(m) = c.rx.try_recv() {
                c.workers.set(c.workers.get().saturating_sub(1));
                c.took(m);
            }
            if c.workers.get() == 0 {
                c.polling.set(false);
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
    }

    fn took(self: &Rc<Self>, m: Msg) {
        match m {
            Msg::Synced(o) => {
                self.syncing.set(false);
                {
                    let mut st = self.store.borrow_mut();
                    st.sent(&o.done, &o.renamed);
                    for f in o.fetched {
                        st.fetched(&f.account, f.calendars, f.events, o.at);
                    }
                    let _ = st.save();
                }
                // a trouble's note: all offline is "Offline"; a refused sign-in names the account
                let names: std::collections::HashMap<String, String> = self.accounts.borrow().iter().map(|a| (a.id.clone(), a.title())).collect();
                let n = self.accounts.borrow().len();
                let offline = o.troubles.iter().filter(|(_, t)| matches!(t, sync::Trouble::Offline(_))).count();
                let note = if n > 0 && offline == n {
                    Some(("Offline".to_string(), false))
                } else if let Some((a, t)) = o.troubles.iter().find(|(_, t)| !matches!(t, sync::Trouble::Offline(_))) {
                    let who = names.get(a).cloned().unwrap_or_default();
                    Some((match t {
                        sync::Trouble::SignIn(_) => format!("{who}: sign in again (Accounts)"),
                        sync::Trouble::Other(m) => format!("{who}: {m}"),
                        sync::Trouble::Offline(_) => unreachable!(),
                    }, true))
                } else {
                    o.refused.first().map(|r| (r.clone(), true))
                };
                for (a, t) in &o.troubles {
                    eprintln!("titan-calendar: {a}: {t:?}");
                }
                for r in &o.refused {
                    eprintln!("titan-calendar: {r}");
                }
                *self.troubles.borrow_mut() = o.troubles;
                self.note.replace(note);
                if self.stack.visible_child_name().as_deref() == Some("main") {
                    self.refresh();
                } else if self.stack.visible_child_name().as_deref() == Some("account") {
                    self.fill_account();
                }
                if self.again.replace(false) {
                    self.sync_now();
                }
            }
        }
    }
}

fn main() -> glib::ExitCode {
    app::run("org.titanpocket.calendar", Some("titan-calendar"), |a| {
        let c = Cal::new(a);
        let win = c.win.clone();
        // the window keeps the app (its callbacks hold weak references)
        win.connect_close_request(move |_| {
            let _ = c.store.borrow().save();
            glib::Propagation::Proceed
        });
        win
    })
}
