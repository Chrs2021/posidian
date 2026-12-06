//! Recents and Contacts: the phone app's other two tabs (titan-contacts' store and call log).
//!
//! - Recents: the calls titan-call-watch logged, newest first, calls in a row from one number
//!   grouped; missed calls in red, marked seen once looked at. A row opens the number's page
//!   (its calls, Call, the contact or Add to contacts, Delete) rather than calling: a stray tap
//!   never dials.
//! - Contacts: search (typing on the keyboard goes straight to it), the list, a contact's page
//!   (each number with its own Call button), edit and add (the name, numbers, email, company,
//!   birthday, note; new ones on this phone or in an account with Contacts on), delete (asked
//!   first). Contacts in an address book that can't be written are shown, not edited.
//! - Sync: titan-contacts-sync runs when the app opens, a few seconds after an edit, on
//!   Refresh and every 15 minutes while the app is in front; the store's file is watched, so
//!   what it (or titan-call-watch, or Messages) writes shows at once.
//!
//! Everything is large: rows 76 px, buttons 58-66 px, nothing on a swipe or a long press.

use gtk::{glib, pango, prelude::*};
use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    process::{Child, Command, Stdio},
    rc::Rc,
    time::{Duration, SystemTime},
};
use titan_account::account::{Accounts, Service};
use titan_contacts::{
    calllog::{self, Call, Kind},
    phone,
    store::{self, Book, Contact, Index, Match},
    vcard::{Date, Edit, TEL_LABELS},
};
use titan_ui::{assets, frame, frame::AppWindow, frame::Choice, glass::GlassButton, theme, water};

pub const CSS: &str = "
.row-name { font-size: 22px; }
.row-sub { font-size: 16px; color: @titan_dim; }
.row-missed { color: #FF6B7A; }
.big-name { font-size: 30px; font-weight: bold; }
.flabel { font-size: 16px; color: @titan_dim; }
.status-line { font-size: 16px; color: @titan_dim; }
.err-line { font-size: 16px; color: #FF6B7A; }
.empty { font-size: 19px; color: @titan_dim; }
.tel-num { font-size: 22px; }
.tel-label { font-size: 15px; color: @titan_dim; }
list.people row { min-height: 76px; padding: 2px 12px; }
entry.search, entry.field { min-height: 54px; font-size: 21px; }
";

const SYNC: &str = "/usr/local/bin/titan-contacts-sync";
const SYNC_EVERY: Duration = Duration::from_secs(15 * 60);
/// the rows a list shows at most (search finds the rest)
const MAX_ROWS: usize = 300;

fn label(text: &str, css: &[&str], xalign: f32) -> gtk::Label {
    theme::label(text, css, xalign)
}

fn cut(text: &str, css: &[&str]) -> gtk::Label {
    let l = label(text, css, 0.0);
    l.set_ellipsize(pango::EllipsizeMode::End);
    l.set_hexpand(true);
    l
}

fn wrapped(text: &str, css: &[&str]) -> gtk::Label {
    let l = label(text, css, 0.0);
    l.set_wrap(true);
    l.set_wrap_mode(pango::WrapMode::WordChar);
    l
}

fn clear(b: &gtk::Box) {
    while let Some(c) = b.first_child() {
        b.remove(&c);
    }
}

fn clear_list(lb: &gtk::ListBox) {
    while let Some(c) = lb.first_child() {
        lb.remove(&c);
    }
}

fn button(text: &str, h: i32) -> GlassButton {
    GlassButton::new(Some(text)).with_height(h).with_text_size(19)
}

fn entry(text: &str, placeholder: &str) -> gtk::Entry {
    let e = gtk::Entry::new();
    e.add_css_class("field");
    e.set_text(text);
    e.set_placeholder_text(Some(placeholder));
    e
}

// ---- time ----

/// local (year, month, day, hour, minute, weekday 0 = Sunday, day number)
fn local(t: i64) -> (i32, u32, u32, u32, u32, u32, i64) {
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let tt = t as libc::time_t;
    unsafe { libc::localtime_r(&tt, &mut tm) };
    let day = (t + tm.tm_gmtoff as i64).div_euclid(86400);
    (tm.tm_year + 1900, tm.tm_mon as u32 + 1, tm.tm_mday as u32, tm.tm_hour as u32, tm.tm_min as u32, tm.tm_wday as u32, day)
}

const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

/// "14:02", "Yesterday 14:02", "Tue 14:02", "Nov 3", "Nov 3, 2025"
pub fn when(t: i64, now: i64) -> String {
    let (y, mo, d, h, mi, wd, day) = local(t);
    let (ny, .., today) = local(now);
    let hm = format!("{h}:{mi:02}");
    match today - day {
        0 => hm,
        1 => format!("Yesterday {hm}"),
        2..=6 => format!("{} {hm}", DAYS[wd as usize]),
        _ if y == ny => format!("{} {d}", MONTHS[mo as usize - 1]),
        _ => format!("{} {d}, {y}", MONTHS[mo as usize - 1]),
    }
}

/// "3 min ago"
fn ago(t: i64, now: i64) -> String {
    let s = (now - t).max(0);
    match s {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", s / 60),
        3600..=86399 => format!("{} h ago", s / 3600),
        _ => format!("{} days ago", s / 86400),
    }
}

/// calls in a row from one number (and the same day) are one row
pub fn group(calls: &[Call]) -> Vec<Vec<Call>> {
    let mut out: Vec<Vec<Call>> = Vec::new();
    for c in calls {
        if let Some(g) = out.last_mut() {
            let first = &g[0];
            if phone::same(&first.number, &c.number) && first.number.is_empty() == c.number.is_empty() && local(first.start).6 == local(c.start).6 && (first.kind() == Kind::Missed) == (c.kind() == Kind::Missed) {
                g.push(c.clone());
                continue;
            }
        }
        out.push(vec![c.clone()]);
    }
    out
}

/// the form's birthday: "1990-05-17", "05-17", "--05-17", empty
pub fn parse_bday(s: &str) -> Result<Option<Date>, ()> {
    let s = s.trim();
    if s.is_empty() {
        return Ok(None);
    }
    let t = if s.len() <= 5 && !s.starts_with("--") { format!("--{s}") } else { s.to_string() };
    Date::parse(&t).map(Some).ok_or(())
}

struct TelRow {
    root: gtk::Box,
    entry: gtk::Entry,
    kind: Choice,
    labels: Vec<String>,
    gone: Cell<bool>,
}

struct Form {
    id: Option<String>,
    given: gtk::Entry,
    family: gtk::Entry,
    org: gtk::Entry,
    tels: RefCell<Vec<Rc<TelRow>>>,
    tel_box: gtk::Box,
    emails: RefCell<Vec<(gtk::Box, gtk::Entry)>>,
    email_box: gtk::Box,
    bday: gtk::Entry,
    note: gtk::Entry,
    /// new contacts: where (account ids; "" this phone)
    place: Option<(Choice, Vec<String>)>,
    status: gtk::Label,
}

pub struct People {
    window: AppWindow,
    stack: gtk::Stack,
    dir: PathBuf,
    accounts_dir: PathBuf,
    contacts: RefCell<Vec<Contact>>,
    index: RefCell<Index>,
    book: RefCell<Book>,
    calls: RefCell<Vec<Call>>,
    stamps: Cell<(Option<SystemTime>, Option<SystemTime>)>,
    // recents
    recents_list: gtk::ListBox,
    recents_empty: gtk::Label,
    recents_filter: Choice,
    groups: RefCell<Vec<Vec<Call>>>,
    detail_box: gtk::Box,
    // contacts
    search: gtk::Entry,
    list: gtk::ListBox,
    list_empty: gtk::Label,
    shown: RefCell<Vec<String>>,
    status: gtk::Label,
    view_box: gtk::Box,
    current: RefCell<Option<String>>,
    edit_box: gtk::Box,
    form: RefCell<Option<Rc<Form>>>,
    /// where Back from a contact's page goes ("contacts" or "detail")
    view_from: RefCell<String>,
    dial: Box<dyn Fn(&str)>,
    sync: RefCell<Option<Child>>,
    sync_soon: RefCell<Option<glib::SourceId>>,
    last_sync: Cell<Option<std::time::Instant>>,
}

macro_rules! weak {
    ($this:expr, $c:ident, |$($a:pat_param),*| $body:expr) => {{
        let w = Rc::downgrade($this);
        move |$($a),*| {
            if let Some($c) = w.upgrade() {
                $body;
            }
        }
    }};
}

impl People {
    /// the pages, added to the app's stack: "recents", "detail", "contacts", "contact", "edit";
    /// `dial` places a call
    pub fn new(window: &AppWindow, stack: &gtk::Stack, dial: impl Fn(&str) + 'static) -> Rc<People> {
        theme::add_css(&WidgetExt::display(window), CSS);
        // Recents
        let rpage = gtk::Box::new(gtk::Orientation::Vertical, 10);
        let recents_filter = Choice::new(&["All", "Missed"], 0, true, 54, 18);
        rpage.append(&recents_filter);
        let (p, inner) = water::panel((4, 0, 4, 0), 0);
        let recents_list = gtk::ListBox::new();
        recents_list.add_css_class("people");
        recents_list.set_selection_mode(gtk::SelectionMode::None);
        recents_list.set_activate_on_single_click(true);
        let recents_empty = wrapped("No calls yet.", &["empty"]);
        recents_empty.set_margin_start(16);
        recents_empty.set_margin_top(16);
        recents_empty.set_margin_bottom(16);
        inner.append(&recents_list);
        inner.append(&recents_empty);
        rpage.append(&p);
        let clear_all = button("Clear all calls", 58).with_icon(assets::icon("trash"));
        clear_all.set_margin_top(6);
        rpage.append(&clear_all);
        rpage.set_margin_bottom(12);
        stack.add_named(&frame::scroll(&rpage, water::ACCENT), Some("recents"));
        let detail_box = gtk::Box::new(gtk::Orientation::Vertical, 10);
        detail_box.set_margin_bottom(12);
        stack.add_named(&frame::scroll(&detail_box, water::ACCENT), Some("detail"));

        // Contacts
        let cpage = gtk::Box::new(gtk::Orientation::Vertical, 10);
        let top = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        let search = gtk::Entry::new();
        search.add_css_class("search");
        search.set_hexpand(true);
        search.set_placeholder_text(Some("Search names, numbers"));
        search.set_primary_icon_name(Some("system-search-symbolic"));
        let add = GlassButton::new(None).with_icon(assets::icon("plus")).with_height(58).with_kind("suggested");
        add.set_size_request(76, -1);
        add.set_tooltip_text(Some("Add contact"));
        top.append(&search);
        top.append(&add);
        cpage.append(&top);
        let srow = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        let status = cut("", &["status-line"]);
        status.set_margin_start(6);
        let refresh = GlassButton::new(None).with_icon(assets::icon("refresh")).with_height(52);
        refresh.set_size_request(68, -1);
        refresh.set_tooltip_text(Some("Sync now"));
        srow.append(&status);
        srow.append(&refresh);
        cpage.append(&srow);
        let (p, inner) = water::panel((4, 0, 4, 0), 0);
        let list = gtk::ListBox::new();
        list.add_css_class("people");
        list.set_selection_mode(gtk::SelectionMode::None);
        list.set_activate_on_single_click(true);
        let list_empty = wrapped("", &["empty"]);
        list_empty.set_margin_start(16);
        list_empty.set_margin_top(16);
        list_empty.set_margin_bottom(16);
        inner.append(&list);
        inner.append(&list_empty);
        cpage.append(&p);
        cpage.set_margin_bottom(12);
        stack.add_named(&frame::scroll(&cpage, water::ACCENT), Some("contacts"));
        let view_box = gtk::Box::new(gtk::Orientation::Vertical, 10);
        view_box.set_margin_bottom(12);
        stack.add_named(&frame::scroll(&view_box, water::ACCENT), Some("contact"));
        let edit_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        edit_box.set_vexpand(true);
        stack.add_named(&edit_box, Some("edit"));

        let p = Rc::new(People {
            window: window.clone(),
            stack: stack.clone(),
            dir: store::data_dir(),
            accounts_dir: titan_account::account::config_dir(),
            contacts: RefCell::new(vec![]),
            index: RefCell::new(Index::default()),
            book: RefCell::new(Book::default()),
            calls: RefCell::new(vec![]),
            stamps: Cell::new((None, None)),
            recents_list,
            recents_empty,
            recents_filter: recents_filter.clone(),
            groups: RefCell::new(vec![]),
            detail_box,
            search: search.clone(),
            list,
            list_empty,
            shown: RefCell::new(vec![]),
            status,
            view_box,
            current: RefCell::new(None),
            edit_box,
            form: RefCell::new(None),
            view_from: RefCell::new("contacts".into()),
            dial: Box::new(dial),
            sync: RefCell::new(None),
            sync_soon: RefCell::new(None),
            last_sync: Cell::new(None),
        });
        recents_filter.connect_changed(weak!(&p, p, |_, _| p.fill_recents()));
        p.recents_list.connect_row_activated(weak!(&p, p, |_, row| {
            let g = p.groups.borrow().get(row.index().max(0) as usize).cloned();
            if let Some(g) = g {
                p.show_detail(&g[0].number);
            }
        }));
        clear_all.connect_clicked(weak!(&p, p, |_| {
            let p2 = p.clone();
            p.window.confirm("Clear all calls?", "Every call in Recents goes. Contacts stay.", "Clear", true, move || {
                let _ = calllog::clear(&p2.dir);
                p2.reload(true);
            });
        }));
        search.connect_changed(weak!(&p, p, |_| p.fill_contacts()));
        search.connect_activate(weak!(&p, p, |_| {
            let first = p.shown.borrow().first().cloned();
            if let Some(id) = first {
                p.show_contact(&id, "contacts");
            }
        }));
        add.connect_clicked(weak!(&p, p, |_| p.edit(None, None)));
        refresh.connect_clicked(weak!(&p, p, |_| p.start_sync()));
        p.list.connect_row_activated(weak!(&p, p, |_, row| {
            let id = p.shown.borrow().get(row.index().max(0) as usize).cloned();
            if let Some(id) = id {
                p.show_contact(&id, "contacts");
            }
        }));
        p.reload(true);
        // the files: what sync, titan-call-watch or another app wrote; sync's end
        glib::timeout_add_local(Duration::from_millis(1500), weak_tick(&p));
        p.start_sync();
        p
    }

    fn page(&self) -> String {
        self.stack.visible_child_name().map(|s| s.to_string()).unwrap_or_default()
    }

    /// a number's contact, if any
    pub fn lookup(&self, number: &str) -> Option<Match> {
        self.index.borrow().lookup(number)
    }

    /// contacts whose numbers hold these digits (3 or more), for the keypad's suggestion
    pub fn suggest(&self, digits: &str) -> Option<(String, String)> {
        let d = phone::digits(digits);
        let d = d.trim_start_matches('+');
        if d.len() < 3 {
            return None;
        }
        self.contacts.borrow().iter().find_map(|c| c.card.tels().into_iter().find(|t| phone::digits(&t.number).contains(d)).map(|t| (c.name.clone(), t.number)))
    }

    /// the store or the call log changed (or `force`): read again and refill what's on screen
    fn reload(self: &Rc<Self>, force: bool) {
        let now = (Book::stamp(&self.dir), calllog::stamp(&self.dir));
        let old = self.stamps.get();
        if !force && now == old {
            return;
        }
        self.stamps.set(now);
        if force || now.0 != old.0 {
            let b = Book::load(&self.dir);
            let cs = b.contacts();
            *self.index.borrow_mut() = Index::new(&cs);
            *self.contacts.borrow_mut() = cs;
            *self.book.borrow_mut() = b;
        }
        *self.calls.borrow_mut() = calllog::load(&self.dir);
        match self.page().as_str() {
            "recents" => self.fill_recents(),
            "contacts" => self.fill_contacts(),
            "contact" => {
                let id = self.current.borrow().clone();
                if let Some(id) = id {
                    if self.book.borrow().get(&id).is_some_and(|e| !e.deleted) {
                        let from = self.view_from.borrow().clone();
                        self.show_contact(&id, &from);
                    } else {
                        self.stack.set_visible_child_name("contacts");
                        self.fill_contacts();
                    }
                }
            }
            _ => {}
        }
        self.fill_status();
    }

    /// a tab shown: its list filled (missed calls marked seen)
    pub fn shown_tab(self: &Rc<Self>, page: &str) {
        match page {
            "recents" => {
                self.fill_recents();
                if calllog::mark_seen(&self.dir).unwrap_or(false) {
                    self.stamps.set((self.stamps.get().0, calllog::stamp(&self.dir)));
                }
            }
            "contacts" => {
                self.fill_contacts();
                self.fill_status();
            }
            _ => {}
        }
    }

    /// a key typed on the Keypad page that's a letter: the contacts' search starts with it
    pub fn search_with(self: &Rc<Self>, text: &str) {
        self.search.set_text(text);
        self.stack.set_visible_child_name("contacts");
        self.shown_tab("contacts");
        self.search.grab_focus();
        self.search.set_position(-1);
    }

    pub fn unseen_missed(&self) -> usize {
        self.calls.borrow().iter().filter(|c| c.kind() == Kind::Missed && !c.seen).count()
    }

    // ---- Recents ----

    fn who(&self, number: &str) -> (String, Option<Match>) {
        if number.is_empty() {
            return ("Withheld number".into(), None);
        }
        match self.lookup(number) {
            Some(m) => (m.name.clone(), Some(m)),
            None => (phone::pretty(number), None),
        }
    }

    fn fill_recents(self: &Rc<Self>) {
        clear_list(&self.recents_list);
        let missed_only = self.recents_filter.selected() == 1;
        let calls: Vec<Call> = self.calls.borrow().iter().filter(|c| !missed_only || c.kind() == Kind::Missed).cloned().collect();
        let mut groups = group(&calls);
        groups.truncate(MAX_ROWS);
        let now = store::now();
        for g in &groups {
            let c = &g[0];
            let (name, m) = self.who(&c.number);
            let r = gtk::Box::new(gtk::Orientation::Vertical, 2);
            r.set_margin_top(6);
            r.set_margin_bottom(6);
            let n = cut(&if g.len() > 1 { format!("{name}  ({})", g.len()) } else { name }, &["row-name"]);
            let missed = c.kind() == Kind::Missed;
            if missed {
                n.add_css_class("row-missed");
            }
            r.append(&n);
            let mut sub = vec![c.kind_text().to_string()];
            if let Some(m) = m {
                sub.push(m.label);
            }
            sub.push(when(c.start, now));
            if c.duration > 0 {
                sub.push(calllog::duration_text(c.duration));
            }
            let s = cut(&sub.join(" · "), &["row-sub"]);
            if missed {
                s.add_css_class("row-missed");
            }
            r.append(&s);
            self.recents_list.append(&r);
        }
        self.recents_empty.set_text(if missed_only { "No missed calls." } else { "No calls yet. Calls you make and get are listed here." });
        self.recents_empty.set_visible(groups.is_empty());
        *self.groups.borrow_mut() = groups;
    }

    /// a number's page: who, its calls, Call, the contact
    fn show_detail(self: &Rc<Self>, number: &str) {
        clear(&self.detail_box);
        let (name, m) = self.who(number);
        let (p, inner) = water::panel((12, 18, 12, 18), 4);
        inner.append(&wrapped(&name, &["big-name"]));
        if let Some(m) = &m {
            inner.append(&wrapped(&format!("{} · {}", m.label, phone::pretty(number)), &["row-sub"]));
        }
        self.detail_box.append(&p);
        if !number.is_empty() {
            let call = button("Call", 66).with_kind("suggested");
            let n = number.to_string();
            call.connect_clicked(weak!(self, p, |_| (p.dial)(&n)));
            self.detail_box.append(&call);
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            row.set_homogeneous(true);
            match &m {
                Some(m) => {
                    let open = button("Open contact", 58);
                    let id = m.id.clone();
                    open.connect_clicked(weak!(self, p, |_| p.show_contact(&id, "detail")));
                    row.append(&open);
                }
                None => {
                    let add = button("Add to contacts", 58).with_icon(assets::icon("plus"));
                    let n = number.to_string();
                    add.connect_clicked(weak!(self, p, |_| p.edit(None, Some(&n))));
                    row.append(&add);
                }
            }
            self.detail_box.append(&row);
        }
        // its calls
        let calls: Vec<Call> = self.calls.borrow().iter().filter(|c| if number.is_empty() { c.number.is_empty() } else { phone::same(&c.number, number) }).cloned().collect();
        let l = frame::section("Calls");
        l.set_margin_top(8);
        self.detail_box.append(&l);
        let (p, inner) = water::panel((8, 18, 8, 18), 6);
        let now = store::now();
        for c in calls.iter().take(50) {
            let mut t = format!("{} · {}", c.kind_text(), when(c.start, now));
            if c.duration > 0 {
                t.push_str(&format!(" · {}", calllog::duration_text(c.duration)));
            }
            let lab = cut(&t, &["row-sub"]);
            if c.kind() == Kind::Missed {
                lab.add_css_class("row-missed");
            }
            inner.append(&lab);
        }
        self.detail_box.append(&p);
        let del = button("Delete from Recents", 58).with_icon(assets::icon("trash")).with_kind("destructive");
        let ids: Vec<String> = calls.iter().map(|c| c.id.clone()).collect();
        del.connect_clicked(weak!(self, p, |_| {
            let (p2, ids) = (p.clone(), ids.clone());
            p.window.confirm("Delete these calls?", "They go from Recents. The contact stays.", "Delete", true, move || {
                let _ = calllog::delete(&p2.dir, &ids);
                p2.stack.set_visible_child_name("recents");
                p2.reload(true);
            });
        }));
        self.detail_box.append(&del);
        self.stack.set_visible_child_name("detail");
    }

    // ---- Contacts ----

    fn fill_contacts(self: &Rc<Self>) {
        clear_list(&self.list);
        let cs = self.contacts.borrow();
        let q = self.search.text().to_string();
        let found = store::search(&cs, &q);
        let mut ids = Vec::new();
        for c in found.iter().take(MAX_ROWS) {
            let r = gtk::Box::new(gtk::Orientation::Vertical, 2);
            r.set_margin_top(6);
            r.set_margin_bottom(6);
            r.append(&cut(&c.name, &["row-name"]));
            let tels = c.card.tels();
            let sub = match (tels.first(), c.card.org()) {
                (Some(t), _) => format!("{} · {}", t.label, phone::pretty(&t.number)),
                (None, Some(o)) => o,
                (None, None) => c.card.emails().first().cloned().unwrap_or_default(),
            };
            if !sub.is_empty() {
                r.append(&cut(&sub, &["row-sub"]));
            }
            self.list.append(&r);
            ids.push(c.id.clone());
        }
        let msg = if cs.is_empty() {
            "No contacts yet. Add one with +, or turn on Contacts for an account in Settings, Accounts."
        } else if found.is_empty() {
            "No one matches."
        } else if found.len() > MAX_ROWS {
            "Type to find the rest."
        } else {
            ""
        };
        self.list_empty.set_text(msg);
        self.list_empty.set_visible(!msg.is_empty());
        *self.shown.borrow_mut() = ids;
    }

    fn account_title(&self, id: &str) -> String {
        if id.is_empty() {
            return "On this phone".into();
        }
        Accounts::load(&self.accounts_dir).get(id).map(|a| a.title()).unwrap_or_else(|| "An account".into())
    }

    fn fill_status(&self) {
        if self.sync.borrow().is_some() {
            self.status.set_text("Syncing…");
            self.status.remove_css_class("err-line");
            return;
        }
        let b = self.book.borrow();
        let n = self.contacts.borrow().len();
        let mut text = format!("{n} contact{}", if n == 1 { "" } else { "s" });
        let mut err = false;
        let now = store::now();
        if let Some(s) = b.syncs.iter().find(|s| !s.error.is_empty()) {
            text = format!("{}: {}", self.account_title(&s.account), s.error);
            err = true;
        } else if let Some(t) = b.syncs.iter().map(|s| s.ok_at).max().filter(|t| *t > 0) {
            text.push_str(&format!(" · synced {}", ago(t, now)));
        }
        self.status.set_text(&text);
        self.status.set_tooltip_text(Some(&text));
        if err {
            self.status.add_css_class("err-line");
        } else {
            self.status.remove_css_class("err-line");
        }
    }

    fn writable(&self, id: &str) -> bool {
        let b = self.book.borrow();
        let Some(e) = b.get(id) else { return false };
        if e.account.is_empty() || e.book.is_empty() {
            return true;
        }
        b.collections.iter().find(|c| c.url == e.book).is_none_or(|c| c.writable)
    }

    /// a contact's page
    fn show_contact(self: &Rc<Self>, id: &str, from: &str) {
        let Some(c) = self.contacts.borrow().iter().find(|c| c.id == id).cloned() else { return };
        *self.current.borrow_mut() = Some(id.to_string());
        *self.view_from.borrow_mut() = from.to_string();
        clear(&self.view_box);
        let (p, inner) = water::panel((12, 18, 12, 18), 4);
        inner.append(&wrapped(&c.name, &["big-name"]));
        if let Some(o) = c.card.org() {
            inner.append(&wrapped(&o, &["row-sub"]));
        }
        self.view_box.append(&p);
        let tels = c.card.tels();
        if !tels.is_empty() {
            let (p, inner) = water::panel((8, 14, 8, 14), 8);
            for t in tels {
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
                let texts = gtk::Box::new(gtk::Orientation::Vertical, 0);
                texts.set_hexpand(true);
                texts.set_valign(gtk::Align::Center);
                texts.append(&cut(&phone::pretty(&t.number), &["tel-num"]));
                texts.append(&cut(&t.label, &["tel-label"]));
                row.append(&texts);
                let call = button("Call", 58).with_kind("suggested");
                call.set_size_request(150, -1);
                let n = t.number.clone();
                call.connect_clicked(weak!(self, p, |_| (p.dial)(&n)));
                row.append(&call);
                inner.append(&row);
            }
            self.view_box.append(&p);
        }
        let mut facts: Vec<(&str, String)> = Vec::new();
        for e in c.card.emails() {
            facts.push(("Email", e));
        }
        if let Some(d) = c.card.bday() {
            facts.push(("Birthday", match d.year {
                Some(y) => format!("{} {}, {y}", MONTHS[d.month as usize - 1], d.day),
                None => format!("{} {}", MONTHS[d.month as usize - 1], d.day),
            }));
        }
        if let Some(n) = c.card.note() {
            facts.push(("Note", n));
        }
        facts.push(("Kept", self.account_title(&c.account)));
        let (p, inner) = water::panel((8, 18, 10, 18), 2);
        for (k, v) in facts {
            let l = label(k, &["flabel"], 0.0);
            l.set_margin_top(6);
            inner.append(&l);
            let v = wrapped(&v, &["row-name"]);
            v.set_selectable(true);
            inner.append(&v);
        }
        self.view_box.append(&p);
        if self.writable(id) {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            row.set_homogeneous(true);
            let del = button("Delete", 62).with_icon(assets::icon("trash")).with_kind("destructive");
            let ed = button("Edit", 62).with_icon(assets::icon("edit"));
            row.append(&del);
            row.append(&ed);
            let i = id.to_string();
            ed.connect_clicked(weak!(self, p, |_| p.edit(Some(&i), None)));
            let (i, name) = (id.to_string(), c.name.clone());
            del.connect_clicked(weak!(self, p, |_| {
                let (p2, i) = (p.clone(), i.clone());
                p.window.confirm(&format!("Delete {name}?"), "From this phone, and from the account it's kept in.", "Delete", true, move || {
                    let _ = Book::update(&p2.dir, |b| b.delete(&i));
                    p2.current.borrow_mut().take();
                    p2.stack.set_visible_child_name("contacts");
                    p2.reload(true);
                    p2.sync_later();
                });
            }));
            self.view_box.append(&row);
        } else {
            self.view_box.append(&wrapped("This address book can't be changed from here.", &["status-line"]));
        }
        self.stack.set_visible_child_name("contact");
    }

    // ---- the form ----

    fn add_tel_row(self: &Rc<Self>, f: &Rc<Form>, number: &str, label: &str) {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 6);
        root.set_margin_bottom(8);
        let top = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let e = entry(number, "Number");
        e.set_input_purpose(gtk::InputPurpose::Phone);
        e.set_hexpand(true);
        let rm = GlassButton::new(None).with_icon(assets::icon("close")).with_height(54);
        rm.set_size_request(64, -1);
        rm.set_tooltip_text(Some("Remove this number"));
        top.append(&e);
        top.append(&rm);
        root.append(&top);
        let mut labels: Vec<String> = TEL_LABELS.iter().map(|s| s.to_string()).collect();
        let sel = match labels.iter().position(|l| l == label) {
            Some(i) => i,
            None if label.is_empty() || label == "Phone" => 3,
            None => {
                labels.push(label.to_string());
                labels.len() - 1
            }
        };
        let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
        let kind = Choice::new(&refs, sel, true, 50, 16);
        root.append(&kind);
        f.tel_box.append(&root);
        let row = Rc::new(TelRow { root, entry: e, kind, labels, gone: Cell::new(false) });
        let (r, fw) = (row.clone(), Rc::downgrade(f));
        rm.connect_clicked(move |_| {
            r.gone.set(true);
            if let Some(f) = fw.upgrade() {
                f.tel_box.remove(&r.root);
            }
        });
        f.tels.borrow_mut().push(row);
    }

    fn add_email_row(&self, f: &Rc<Form>, addr: &str) {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        row.set_margin_bottom(8);
        let e = entry(addr, "name@example.com");
        e.set_input_purpose(gtk::InputPurpose::Email);
        e.set_hexpand(true);
        let rm = GlassButton::new(None).with_icon(assets::icon("close")).with_height(54);
        rm.set_size_request(64, -1);
        row.append(&e);
        row.append(&rm);
        f.email_box.append(&row);
        let (r, fw) = (row.clone(), Rc::downgrade(f));
        rm.connect_clicked(move |_| {
            if let Some(f) = fw.upgrade() {
                f.email_box.remove(&r);
                f.emails.borrow_mut().retain(|(b, _)| *b != r);
            }
        });
        f.emails.borrow_mut().push((row, e));
    }

    /// the form: a contact's (`id`), or a new one (with a number filled in)
    pub fn edit(self: &Rc<Self>, id: Option<&str>, number: Option<&str>) {
        let card = id.and_then(|i| self.book.borrow().get(i).and_then(|e| e.parsed()));
        let e = card.as_ref().map(|c| c.edit()).unwrap_or_default();
        clear(&self.edit_box);
        let page = gtk::Box::new(gtk::Orientation::Vertical, 6);
        page.set_margin_bottom(16);
        let field = |name: &str, w: &gtk::Widget| {
            let l = label(name, &["flabel"], 0.0);
            l.set_margin_top(6);
            page.append(&l);
            page.append(w);
        };
        let given = entry(&e.given, "First name");
        let family = entry(&e.family, "Last name");
        let org = entry(&e.org, "Company");
        field("First name", given.upcast_ref());
        field("Last name", family.upcast_ref());
        field("Company", org.upcast_ref());
        let s = frame::section("Phone numbers");
        s.set_margin_top(12);
        page.append(&s);
        let tel_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        page.append(&tel_box);
        let add_tel = button("Add a number", 56).with_icon(assets::icon("plus"));
        page.append(&add_tel);
        let s = frame::section("Email");
        s.set_margin_top(12);
        page.append(&s);
        let email_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        page.append(&email_box);
        let add_mail = button("Add an email address", 56).with_icon(assets::icon("plus"));
        page.append(&add_mail);
        let s = frame::section("More");
        s.set_margin_top(12);
        page.append(&s);
        let bday = entry(&e.bday.map(|d| d.text().trim_start_matches("--").to_string()).unwrap_or_default(), "1990-05-17, or 05-17");
        field("Birthday", bday.upcast_ref());
        let note = entry(&e.note, "");
        field("Note", note.upcast_ref());
        let place = if id.is_none() {
            let accts: Vec<(String, String)> = Accounts::load(&self.accounts_dir).using(Service::Contacts).into_iter().map(|a| (a.id.clone(), a.title())).collect();
            if accts.is_empty() {
                None
            } else {
                let mut ids = vec![String::new()];
                let mut names = vec!["This phone".to_string()];
                for (i, t) in accts {
                    ids.push(i);
                    names.push(t);
                }
                let refs: Vec<&str> = names.iter().map(String::as_str).collect();
                // new contacts go where the last one went
                let last = std::fs::read_to_string(self.dir.join("last-place")).unwrap_or_default();
                let sel = ids.iter().position(|i| *i == last.trim()).unwrap_or(1.min(ids.len() - 1));
                let c = Choice::new(&refs, sel, true, 50, 15);
                let s = frame::section("Save in");
                s.set_margin_top(12);
                page.append(&s);
                page.append(&c);
                Some((c, ids))
            }
        } else {
            None
        };
        let status = wrapped("", &["err-line"]);
        status.set_margin_top(8);
        page.append(&status);
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        row.set_margin_top(10);
        row.set_homogeneous(true);
        let cancel = button("Cancel", 64);
        let save = button("Save", 64).with_icon(assets::icon("check")).with_kind("suggested");
        row.append(&cancel);
        row.append(&save);
        page.append(&row);
        let (over, _, _) = titan_ui::scroll::water_scroll(&page, water::ACCENT);
        over.set_vexpand(true);
        self.edit_box.append(&over);

        let f = Rc::new(Form { id: id.map(str::to_string), given: given.clone(), family, org, tels: RefCell::new(vec![]), tel_box, emails: RefCell::new(vec![]), email_box, bday, note, place, status });
        let mut tels = e.tels.clone();
        if let Some(n) = number {
            tels.push((n.to_string(), "Mobile".into()));
        }
        if tels.is_empty() {
            tels.push((String::new(), "Mobile".into()));
        }
        for (n, l) in &tels {
            self.add_tel_row(&f, n, l);
        }
        for m in &e.emails {
            self.add_email_row(&f, m);
        }
        let fw = Rc::downgrade(&f);
        add_tel.connect_clicked(weak!(self, p, |_| {
            if let Some(f) = fw.upgrade() {
                p.add_tel_row(&f, "", "Mobile");
            }
        }));
        let fw = Rc::downgrade(&f);
        add_mail.connect_clicked(weak!(self, p, |_| {
            if let Some(f) = fw.upgrade() {
                p.add_email_row(&f, "");
            }
        }));
        cancel.connect_clicked(weak!(self, p, |_| p.leave_form()));
        save.connect_clicked(weak!(self, p, |_| p.save()));
        *self.form.borrow_mut() = Some(f);
        self.window.header().set_title(if id.is_some() { "Edit contact" } else { "New contact" });
        self.stack.set_visible_child_name("edit");
        given.grab_focus();
    }

    fn read_form(&self, f: &Form) -> Result<Edit, String> {
        let tels: Vec<(String, String)> = f
            .tels
            .borrow()
            .iter()
            .filter(|r| !r.gone.get())
            .map(|r| (r.entry.text().trim().to_string(), r.labels.get(r.kind.selected()).cloned().unwrap_or_default()))
            .filter(|(n, _)| !n.is_empty())
            .collect();
        if let Some((n, _)) = tels.iter().find(|(n, _)| !n.chars().any(|c| c.is_ascii_digit()) || n.chars().any(|c| c.is_alphabetic() && !"pwxPWX".contains(c))) {
            return Err(format!("\u{201c}{n}\u{201d} isn't a phone number."));
        }
        let emails: Vec<String> = f.emails.borrow().iter().map(|(_, e)| e.text().trim().to_string()).filter(|e| !e.is_empty()).collect();
        if let Some(m) = emails.iter().find(|m| !m.contains('@')) {
            return Err(format!("\u{201c}{m}\u{201d} isn't an email address."));
        }
        let bday = parse_bday(&f.bday.text()).map_err(|_| "The birthday is a date: 1990-05-17, or 05-17 without the year.".to_string())?;
        let e = Edit { given: f.given.text().trim().into(), family: f.family.text().trim().into(), org: f.org.text().trim().into(), tels, emails, bday, note: f.note.text().trim().into() };
        if e.given.is_empty() && e.family.is_empty() && e.org.is_empty() && e.tels.is_empty() {
            return Err("Fill in a name or a number.".into());
        }
        Ok(e)
    }

    fn save(self: &Rc<Self>) {
        let Some(f) = self.form.borrow().clone() else { return };
        let e = match self.read_form(&f) {
            Ok(e) => e,
            Err(m) => {
                f.status.set_text(&m);
                return;
            }
        };
        let r = match &f.id {
            Some(id) => Book::update(&self.dir, |b| b.edit(id, &e).then(|| id.clone())),
            None => {
                let place = f.place.as_ref().map(|(c, ids)| ids.get(c.selected()).cloned().unwrap_or_default()).unwrap_or_default();
                let _ = store::write_shared(&self.dir.join("last-place"), place.as_bytes());
                Book::update(&self.dir, |b| Some(b.add(&place, &e)))
            }
        };
        match r {
            Ok(Some(id)) => {
                self.form.borrow_mut().take();
                self.reload(true);
                self.window.header().set_title("Phone");
                self.show_contact(&id, "contacts");
                self.sync_later();
            }
            Ok(None) => f.status.set_text("This contact was deleted meanwhile."),
            Err(err) => f.status.set_text(&format!("Couldn't save: {err}")),
        }
    }

    fn leave_form(self: &Rc<Self>) {
        let id = self.form.borrow_mut().take().and_then(|f| f.id.clone());
        self.window.header().set_title("Phone");
        match id {
            Some(id) => {
                let from = self.view_from.borrow().clone();
                self.show_contact(&id, &from)
            }
            None => {
                self.stack.set_visible_child_name("contacts");
                self.fill_contacts();
            }
        }
    }

    /// Back on one of these pages: where it goes (false: not one of them)
    pub fn back(self: &Rc<Self>) -> bool {
        match self.page().as_str() {
            "edit" => self.leave_form(),
            "contact" => {
                let from = self.view_from.borrow().clone();
                self.stack.set_visible_child_name(&from);
                if from == "contacts" {
                    self.fill_contacts();
                }
            }
            "detail" => {
                self.stack.set_visible_child_name("recents");
                self.fill_recents();
            }
            "contacts" if !self.search.text().is_empty() => self.search.set_text(""),
            _ => return false,
        }
        true
    }

    /// a page by name, for the headless screenshots: "contact:ID", "detail:NUMBER", "new:NUMBER"
    pub fn open(self: &Rc<Self>, what: &str) {
        match what.split_once(':') {
            Some(("contact", id)) => self.show_contact(id, "contacts"),
            Some(("detail", n)) => self.show_detail(n),
            Some(("new", n)) => self.edit(None, Some(n)),
            Some(("edit", id)) => self.edit(Some(id), None),
            _ => {}
        }
    }

    // ---- sync ----

    fn sync_program() -> PathBuf {
        std::env::var_os("TITAN_CONTACTS_SYNC").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(SYNC))
    }

    /// titan-contacts-sync, unless it's running or no account has Contacts on
    pub fn start_sync(self: &Rc<Self>) {
        if self.sync.borrow().is_some() {
            return;
        }
        let prog = Self::sync_program();
        if !prog.exists() || Accounts::load(&self.accounts_dir).using(Service::Contacts).is_empty() {
            return;
        }
        match Command::new(prog).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
            Ok(c) => {
                *self.sync.borrow_mut() = Some(c);
                self.last_sync.set(Some(std::time::Instant::now()));
                self.fill_status();
            }
            Err(e) => eprintln!("titan-dialer: titan-contacts-sync: {e}"),
        }
    }

    /// a sync a few seconds after the last edit
    fn sync_later(self: &Rc<Self>) {
        if let Some(s) = self.sync_soon.borrow_mut().take() {
            s.remove();
        }
        let w = Rc::downgrade(self);
        *self.sync_soon.borrow_mut() = Some(glib::timeout_add_local_once(Duration::from_secs(3), move || {
            if let Some(p) = w.upgrade() {
                p.sync_soon.borrow_mut().take();
                p.start_sync();
            }
        }));
    }

    fn tick(self: &Rc<Self>) {
        let done = self.sync.borrow_mut().as_mut().is_some_and(|c| !matches!(c.try_wait(), Ok(None)));
        if done {
            self.sync.borrow_mut().take();
            self.reload(true);
        } else {
            self.reload(false);
        }
        if self.window.is_active() && self.last_sync.get().is_none_or(|t| t.elapsed() > SYNC_EVERY) {
            self.start_sync();
        }
    }
}

fn weak_tick(p: &Rc<People>) -> impl FnMut() -> glib::ControlFlow + 'static {
    let w = Rc::downgrade(p);
    move || match w.upgrade() {
        Some(p) => {
            p.tick();
            glib::ControlFlow::Continue
        }
        None => glib::ControlFlow::Break,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use titan_contacts::calllog::{Dir, Live};

    #[test]
    fn grouping_and_dates() {
        let mk = |n: &str, t: i64, ans: bool| {
            let mut l = Live::new("k", Dir::In, n, "volte");
            l.start = t;
            if ans {
                l.answered_at = Some(t);
            }
            let mut c = l.ended(t + 30);
            c.id = format!("{t}");
            c
        };
        let base = 1795000000;
        let calls = vec![mk("+15550100001", base + 300, true), mk("5550100001", base + 200, true), mk("5550100001", base + 100, false), mk("611", base, true)];
        let g = group(&calls);
        assert_eq!(g.iter().map(|x| x.len()).collect::<Vec<_>>(), [2, 1, 1]);
        assert_eq!(parse_bday("05-17").unwrap().unwrap().text(), "--05-17");
        assert_eq!(parse_bday("1990-05-17").unwrap().unwrap().year, Some(1990));
        assert_eq!(parse_bday(""), Ok(None));
        assert!(parse_bday("May 17").is_err());
        let now = base + 3 * 86400;
        assert!(when(now - 60, now).contains(':') && !when(now - 60, now).contains(' '));
        assert!(when(now - 86400, now).starts_with("Yesterday "));
        assert!(when(now - 40 * 86400, now).starts_with("Oct "));
        assert_eq!(ago(now - 120, now), "2 min ago");
    }
}
