//! titan-accounts: Accounts, on Home's Settings page (GTK 4, titan-ui). One place for the
//! accounts Mail, Calendar, Notes and the phone's Contacts use: Google (one sign-in for the
//! services turned on), iCloud and Fastmail (an app password for mail, CalDAV and CardDAV), any
//! IMAP or POP3 server, any CalDAV / CardDAV server.
//!
//! The navigation slider switches between Accounts (the list, Add account) and a page for each
//! service, where each account that can carry it has a switch. An account opens in a form: the
//! address and password, which services it's used for, the servers (for one of your own), the
//! CalDAV server, where notes are kept; Save signs in to each server first. The files are
//! titan-account's (accounts.json, secrets.json, token-ID.json in ~/.config/titan-accounts);
//! Mail and Calendar read them again when they're next brought to the front.
//!
//! `--edit ID` opens an account's form, `--add` the choice of kinds (Back then closes the app):
//! Mail and Calendar open them so.
//!
//! Accounts by QR code (titan-account's qr module), as WireGuard takes a tunnel: Add account's
//! "Scan QR code" opens the camera to scan (`titan-camera --scan titan-account:`), and the Camera
//! app's "Add account" on such a code starts this with `--import FILE` (a 0600 file in the runtime
//! directory, read and deleted at once: the code may hold a password). Either way the account
//! opens in its form, its password filled in, to be looked over; Save signs in first, as always.
//!
//! TITAN_ACCOUNTS_DIR moves the files; TITAN_MAIL_CA adds a PEM file of trusted roots; TITAN_MAIL_BROWSER
//! names the browser Google's sign-in opens in.

use gtk::{glib, pango, prelude::*};
use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};
use titan_account::{
    account::{self, Account, Accounts, Kind, NotesSource, Secrets, Security, Server, Service},
    dav, google,
};
use titan_contacts::carddav;
use titan_mail::{
    net::Auth,
    sync::{self as mailsync, Creds},
};
use titan_ui::{
    app, assets,
    check::WaterCheck,
    frame::{self, AppWindow, Choice},
    glass::GlassButton,
    nav::NavSlider,
    theme, water,
};

const CSS: &str = "
.acct { font-size: 19px; }
.big { font-size: 23px; font-weight: bold; }
.status { font-size: 16px; color: rgba(255, 255, 255, 0.82); }
.empty { font-size: 18px; color: rgba(255, 255, 255, 0.72); }
.flabel { font-size: 16px; color: rgba(255, 255, 255, 0.78); }
.note { font-size: 15px; color: rgba(255, 255, 255, 0.78); }
.err { font-size: 16px; color: #FF6B7A; }
entry.field, passwordentry.field { font-size: 19px; min-height: 50px; }
list row { min-height: 72px; padding: 4px 12px; }
";

/// the navigation's tabs: (name, 24-unit stroke icon)
const TABS: [(&str, &str); 5] = [
    ("Accounts", "M16 8a4 4 0 1 1-8 0a4 4 0 0 1 8 0zM4.5 20.5a7.5 7.5 0 0 1 15 0"),
    ("Mail", "M3 6h18v12H3zM3 7l9 6 9-6"),
    ("Calendar", "M4 6.5a2 2 0 0 1 2-2h12a2 2 0 0 1 2 2V19a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2zM4 10h16M8.5 3v3M15.5 3v3"),
    ("Notes", "M6 3h9l4 4v14H6zM15 3v4h4M9 12h7M9 16h5"),
    ("Contacts", "M6 3h12a1 1 0 0 1 1 1v16a1 1 0 0 1-1 1H6a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1zM12 8.5a2.5 2.5 0 1 1 0 5a2.5 2.5 0 0 1 0-5zM8 17.5a4 4 0 0 1 8 0"),
];

const SERVICES: [Service; 4] = [Service::Mail, Service::Calendar, Service::Notes, Service::Contacts];

fn service_name(s: Service) -> &'static str {
    match s {
        Service::Mail => "Mail",
        Service::Calendar => "Calendar",
        Service::Notes => "Notes",
        Service::Contacts => "Contacts",
    }
}

fn kind_hint(k: Kind) -> &'static str {
    match k {
        Kind::Google => "Gmail, Google Calendar, Contacts (and Keep for Workspace accounts): sign in with Google",
        Kind::Icloud => "iCloud Mail, Calendar and Contacts, with an app-specific password",
        Kind::Fastmail => "Mail, calendars, contacts and notes, with an app password",
        Kind::Imap => "Any IMAP mail server (CalDAV and CardDAV servers can be added)",
        Kind::Pop => "Mail downloaded to this phone; Inbox only",
        Kind::Caldav => "Calendars, contacts and notes on Nextcloud, Radicale or any CalDAV / CardDAV server",
    }
}

fn label(text: &str, css: &[&str], xalign: f32) -> gtk::Label {
    theme::label(text, css, xalign)
}

fn wrapped(text: &str, css: &[&str]) -> gtk::Label {
    let l = label(text, css, 0.0);
    l.set_wrap(true);
    l.set_wrap_mode(pango::WrapMode::WordChar);
    l
}

fn cut(text: &str, css: &[&str]) -> gtk::Label {
    let l = label(text, css, 0.0);
    l.set_ellipsize(pango::EllipsizeMode::End);
    l.set_hexpand(true);
    l
}

fn new_list() -> gtk::ListBox {
    let lb = gtk::ListBox::new();
    lb.set_selection_mode(gtk::SelectionMode::None);
    lb.set_activate_on_single_click(true);
    lb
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

fn button(text: &str, height: i32) -> GlassButton {
    GlassButton::new(Some(text)).with_height(height).with_text_size(19)
}

fn entry(text: &str, placeholder: &str) -> gtk::Entry {
    let e = gtk::Entry::new();
    e.add_css_class("field");
    e.set_text(text);
    e.set_placeholder_text(Some(placeholder));
    e
}

/// a labelled field: the label over it
fn field<W: IsA<gtk::Widget>>(page: &gtk::Box, name: &str, w: &W) {
    let l = label(name, &["flabel"], 0.0);
    l.set_margin_top(4);
    page.append(&l);
    page.append(w);
}

fn section(page: &gtk::Box, title: &str) {
    let l = frame::section(title);
    l.set_margin_top(14);
    page.append(&l);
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
        Err(e) => eprintln!("titan-accounts: {}: {e}", cmd[0]),
    }
}

/// the phone's browser: TITAN_MAIL_BROWSER, titan-chromium, else xdg-open
fn open_browser(url: &str) {
    let b = std::env::var("TITAN_MAIL_BROWSER").ok().unwrap_or_else(|| {
        if std::path::Path::new("/usr/local/bin/titan-chromium").exists() { "/usr/local/bin/titan-chromium".into() } else { "xdg-open".into() }
    });
    spawn_detached(&[&b, url]);
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/root".into()))
}

enum Msg {
    /// an account's servers checked (its id; what was found, or what went wrong)
    Checked(String, Result<String, String>),
    /// Google's sign-in (the account's id, the address)
    SignedIn(String, Result<String, String>),
    /// a QR code scanned (its text), or why not
    Scanned(Result<String, String>),
}

/// what was asked at start
#[derive(Clone, PartialEq)]
enum Start {
    List,
    Add,
    Edit(String),
    /// an account code handed over in a file
    Import(PathBuf),
}

struct Form {
    acct: RefCell<Account>,
    is_new: bool,
    name: Option<gtk::Entry>,
    email: Option<gtk::Entry>,
    pass: Option<gtk::PasswordEntry>,
    checks: Vec<(Service, WaterCheck)>,
    in_host: Option<gtk::Entry>,
    in_port: Option<gtk::Entry>,
    in_sec: Option<Choice>,
    in_user: Option<gtk::Entry>,
    out_host: Option<gtk::Entry>,
    out_port: Option<gtk::Entry>,
    out_sec: Option<Choice>,
    out_user: Option<gtk::Entry>,
    save_sent: Option<WaterCheck>,
    dav_url: Option<gtk::Entry>,
    dav_user: Option<gtk::Entry>,
    carddav_url: Option<gtk::Entry>,
    notes_from: Option<(Choice, Vec<NotesSource>)>,
    notes_folder: Option<gtk::Entry>,
    status: gtk::Label,
    save: GlassButton,
    scroller: gtk::ScrolledWindow,
    /// the last check failed: Save now saves without one
    unchecked: Cell<bool>,
}

struct Hub {
    win: AppWindow,
    stack: gtk::Stack,
    tabs: NavSlider,
    quiet: Cell<bool>,
    dir: PathBuf,
    accounts: RefCell<Accounts>,
    start: Start,
    list: gtk::ListBox,
    empty: gtk::Label,
    add: GlassButton,
    svc_boxes: Vec<gtk::Box>,
    add_btns: Vec<(GlassButton, Kind)>,
    edit_box: gtk::Box,
    form: RefCell<Option<Rc<Form>>>,
    tx: mpsc::Sender<Msg>,
    rx: mpsc::Receiver<Msg>,
    waiting: Cell<usize>,
    polling: Cell<bool>,
    signing: RefCell<Option<Arc<AtomicBool>>>,
    /// a scanned code's password, for the next form
    pending_pass: RefCell<Option<String>>,
    add_status: gtk::Label,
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

impl Hub {
    fn new(application: &gtk::Application, start: Start) -> Rc<Hub> {
        let win = AppWindow::new(application, "Accounts", Some("Mail, Calendar, Notes, Contacts"), None);
        theme::add_css(&WidgetExt::display(&win), CSS);
        let tabs = NavSlider::new(&TABS, 0);
        tabs.set_margin_bottom(4);
        win.body().append(&tabs);

        let lpage = gtk::Box::new(gtk::Orientation::Vertical, 12);
        lpage.set_margin_bottom(16);
        let (p, inner) = water::panel((4, 0, 4, 0), 0);
        let list = new_list();
        let empty = wrapped("No accounts yet. Add one for your mail, calendars, notes and contacts.", &["empty"]);
        empty.set_margin_start(16);
        empty.set_margin_end(16);
        empty.set_margin_top(16);
        empty.set_margin_bottom(16);
        inner.append(&list);
        inner.append(&empty);
        lpage.append(&p);
        let add = button("Add account", 66).with_icon(assets::icon("plus")).with_kind("suggested");
        lpage.append(&add);
        let n = wrapped("Passwords and Google sign-ins stay on this phone, readable by root only.", &["note"]);
        n.set_margin_start(8);
        lpage.append(&n);
        let list_page = frame::scroll(&lpage, water::ACCENT);

        let mut svc_pages = Vec::new();
        let mut svc_boxes = Vec::new();
        for _ in SERVICES {
            let b = gtk::Box::new(gtk::Orientation::Vertical, 10);
            b.set_margin_bottom(16);
            svc_pages.push(frame::scroll(&b, water::ACCENT));
            svc_boxes.push(b);
        }

        let addpage = gtk::Box::new(gtk::Orientation::Vertical, 8);
        addpage.set_margin_bottom(16);
        let scan = button("Scan QR code", 64).with_icon(assets::icon("camera")).with_kind("suggested");
        addpage.append(&scan);
        let sh = wrapped("An account code made on a computer (account-qr.py): its settings and password at once.", &["note"]);
        sh.set_margin_start(10);
        sh.set_margin_bottom(6);
        addpage.append(&sh);
        let add_status = wrapped("", &["note"]);
        add_status.set_margin_start(10);
        add_status.set_visible(false);
        addpage.append(&add_status);
        let mut add_btns = Vec::new();
        for kind in Kind::ALL {
            let b = button(kind.label(), 64);
            addpage.append(&b);
            let h = wrapped(kind_hint(kind), &["note"]);
            h.set_margin_start(10);
            h.set_margin_bottom(6);
            addpage.append(&h);
            add_btns.push((b, kind));
        }
        let add_page = frame::scroll(&addpage, water::ACCENT);

        let edit_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        edit_box.set_vexpand(true);

        let stack = gtk::Stack::new();
        stack.set_transition_type(gtk::StackTransitionType::SlideLeftRight);
        stack.set_vexpand(true);
        stack.add_named(&list_page, Some("accounts"));
        for (s, p) in SERVICES.iter().zip(&svc_pages) {
            stack.add_named(p, Some(&service_name(*s).to_lowercase()));
        }
        stack.add_named(&add_page, Some("add"));
        stack.add_named(&edit_box, Some("edit"));
        win.body().append(&stack);

        let dir = account::config_dir();
        let accounts = Accounts::load_or_import(&dir, &home().join(".config"));
        let (tx, rx) = mpsc::channel();
        let h = Rc::new(Hub {
            win,
            stack,
            tabs,
            quiet: Cell::new(false),
            dir,
            accounts: RefCell::new(accounts),
            start: start.clone(),
            list,
            empty,
            add,
            svc_boxes,
            add_btns,
            edit_box,
            form: RefCell::new(None),
            tx,
            rx,
            waiting: Cell::new(0),
            polling: Cell::new(false),
            signing: RefCell::new(None),
            pending_pass: RefCell::new(None),
            add_status,
        });
        h.wire();
        scan.connect_clicked(weak!(&h, h, |_| h.scan()));
        match start {
            Start::List => h.go("accounts"),
            Start::Add => h.go("add"),
            Start::Import(path) => {
                // read and gone at once: it may hold a password
                let text = std::fs::read_to_string(&path).unwrap_or_default();
                let _ = std::fs::remove_file(&path);
                h.go("add");
                h.open_code(&text);
            }
            Start::Edit(id) => {
                let a = h.accounts.borrow().get(&id).cloned();
                match a {
                    Some(a) => h.edit(a, false),
                    None => h.go("accounts"),
                }
            }
        }
        h
    }

    fn wire(self: &Rc<Self>) {
        self.tabs.connect_changed(weak!(self, h, |_, i| {
            if !h.quiet.get() {
                h.go(["accounts", "mail", "calendar", "notes", "contacts"][i]);
            }
        }));
        self.add.connect_clicked(weak!(self, h, |_| h.go("add")));
        self.list.connect_row_activated(weak!(self, h, |_, row| {
            let a = h.accounts.borrow().accounts.get(row.index().max(0) as usize).cloned();
            if let Some(a) = a {
                h.edit(a, false);
            }
        }));
        for (b, kind) in &self.add_btns {
            let kind = *kind;
            b.connect_clicked(weak!(self, h, |_| h.edit(Account::preset(kind, ""), true)));
        }
        self.win.header().set_on_back(weak!(self, h, | | h.back()));
        // the files may have changed (another app) while it was in the back
        self.win.connect_is_active_notify(weak!(self, h, |w| {
            if w.is_active() && h.form.borrow().is_none() {
                *h.accounts.borrow_mut() = Accounts::load(&h.dir);
                h.refill();
            }
        }));
    }

    fn page(&self) -> String {
        self.stack.visible_child_name().map(|s| s.to_string()).unwrap_or_default()
    }

    fn go(self: &Rc<Self>, name: &str) {
        let tab: usize = match name {
            "mail" => 1,
            "calendar" => 2,
            "notes" => 3,
            "contacts" => 4,
            _ => 0,
        };
        self.stack.set_visible_child_name(name);
        self.refill();
        if self.tabs.index() != tab {
            self.quiet.set(true);
            self.tabs.select(tab as i64, 0.0);
            self.quiet.set(false);
        }
        let h = self.win.header();
        match name {
            "add" => {
                h.set_title("Add account");
                h.set_subtitle(Some(" "));
            }
            "edit" => {}
            _ => {
                h.set_title("Accounts");
                h.set_subtitle(Some("Mail, Calendar, Notes, Contacts"));
            }
        }
    }

    fn refill(self: &Rc<Self>) {
        match self.page().as_str() {
            "accounts" => self.fill_list(),
            "mail" => self.fill_service(Service::Mail),
            "calendar" => self.fill_service(Service::Calendar),
            "notes" => self.fill_service(Service::Notes),
            "contacts" => self.fill_service(Service::Contacts),
            _ => {}
        }
    }

    fn back(self: &Rc<Self>) {
        let page = self.page();
        // opened for one thing (by Mail or Calendar): Back is done
        if self.start != Start::List && (page == "edit" || page == "add") {
            let from_add = self.start == Start::Add && page == "edit" && self.form.borrow().as_ref().is_some_and(|f| f.is_new);
            if !from_add {
                self.win.close();
                return;
            }
        }
        match page.as_str() {
            "accounts" => self.win.close(),
            "edit" => {
                let new = self.form.borrow().as_ref().is_some_and(|f| f.is_new);
                self.cancel_sign_in();
                self.form.borrow_mut().take();
                self.go(if new { "add" } else { "accounts" });
            }
            _ => self.go("accounts"),
        }
    }

    // ---- lists ----

    fn fill_list(&self) {
        clear_list(&self.list);
        let accts = self.accounts.borrow().accounts.clone();
        for a in &accts {
            let r = gtk::Box::new(gtk::Orientation::Vertical, 2);
            r.set_margin_top(8);
            r.set_margin_bottom(8);
            r.append(&cut(&a.title(), &["acct"]));
            let mut hint = format!("{} · {}", a.kind.label(), a.services_text());
            if let Some(why) = self.attention(a) {
                hint = format!("{} · {why}", a.kind.label());
            }
            r.append(&cut(&hint, &["note"]));
            self.list.append(&r);
        }
        self.empty.set_visible(accts.is_empty());
    }

    /// what an account still needs, if anything
    fn attention(&self, a: &Account) -> Option<String> {
        if a.kind == Kind::Google {
            let t = google::Token::load(&self.dir, &a.id);
            return match t {
                None => Some("not signed in".into()),
                Some(t) if !t.covers(a) => Some("sign in again to allow what's turned on".into()),
                _ => None,
            };
        }
        if Secrets::load(&self.dir).get(&a.id).is_none() {
            return Some("no password".into());
        }
        None
    }

    fn fill_service(self: &Rc<Self>, s: Service) {
        let b = &self.svc_boxes[SERVICES.iter().position(|x| *x == s).unwrap()];
        clear(b);
        let intro = match s {
            Service::Mail => "The accounts Mail shows. Each keeps its own folders.",
            Service::Calendar => "The accounts Calendar shows: Google's calendars, and CalDAV's (iCloud, Fastmail, Nextcloud, ...).",
            Service::Contacts => "The accounts the Phone app's contacts sync with, both ways, over CardDAV: Google, iCloud, Fastmail, Nextcloud, Radicale or any CardDAV server. Contacts kept only on this phone stay there.",
            Service::Notes => "Where the Notes app keeps this account's notes: a mail folder (IMAP; Gmail's \u{201c}Notes\u{201d} label, other mail apps' notes), or CalDAV journal entries. Google Keep serves Google Workspace accounts only.",
        };
        let l = wrapped(intro, &["note"]);
        l.set_margin_start(8);
        b.append(&l);
        let accts: Vec<Account> = self.accounts.borrow().accounts.iter().filter(|a| a.kind.offers(s)).cloned().collect();
        if accts.is_empty() {
            let e = wrapped("No account can carry this yet: add one under Accounts.", &["empty"]);
            e.set_margin_start(8);
            e.set_margin_top(8);
            b.append(&e);
            return;
        }
        let (p, inner) = water::panel((6, 18, 8, 18), 4);
        for a in accts {
            let mut hint = a.kind.label().to_string();
            if a.kind == Kind::Google && google::Token::load(&self.dir, &a.id).is_none() {
                hint = format!("{hint} · not signed in");
            }
            let mut usable = true;
            match s {
                Service::Calendar if a.kind != Kind::Google && a.dav.url.is_empty() => {
                    hint = format!("{hint} · no CalDAV server: add one in the account");
                    usable = false;
                }
                Service::Contacts if a.kind != Kind::Google && a.carddav_url().is_empty() => {
                    hint = format!("{hint} · no CardDAV server: add one in the account");
                    usable = false;
                }
                Service::Notes => {
                    if let Some(src) = a.notes_in() {
                        hint = format!("{hint} · {}", src.label());
                        if src == NotesSource::Keep {
                            hint = format!("{hint} (Workspace accounts only)");
                        }
                        if src == NotesSource::ImapFolder {
                            hint = format!("{hint} \u{201c}{}\u{201d}", a.notes_folder);
                        }
                    }
                }
                _ => {}
            }
            if a.kind == Kind::Google
                && a.services.get(s)
                && google::Token::load(&self.dir, &a.id).is_some_and(|t| !t.allows(&a, s))
            {
                hint = format!("{hint} · sign in again to allow it");
            }
            let c = WaterCheck::new(&a.title(), &hint, a.uses(s) || (a.services.get(s) && !usable));
            c.set_sensitive(usable);
            let id = a.id.clone();
            c.connect_toggled(weak!(self, h, |_, on| h.set_service(&id, s, on)));
            inner.append(&c);
        }
        b.append(&p);
    }

    fn set_service(self: &Rc<Self>, id: &str, s: Service, on: bool) {
        {
            let mut accts = self.accounts.borrow_mut();
            let Some(a) = accts.accounts.iter_mut().find(|a| a.id == id) else { return };
            if a.services.get(s) == on {
                return;
            }
            a.services.set(s, on);
            if let Err(e) = accts.save(&self.dir) {
                eprintln!("titan-accounts: saving: {e}");
            }
        }
        // a Google account may need another sign-in for it: the hint says so
        let w = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            if let Some(h) = w.upgrade() {
                h.fill_service(s);
            }
        });
    }

    // ---- the form ----

    fn edit(self: &Rc<Self>, a: Account, is_new: bool) {
        clear(&self.edit_box);
        let k = a.kind;
        let page = gtk::Box::new(gtk::Orientation::Vertical, 6);
        page.set_margin_bottom(16);
        page.append(&label(&if is_new { format!("New {} account", k.label()) } else { a.title() }, &["big"], 0.0));
        let name = k.offers(Service::Mail).then(|| {
            let e = entry(&a.name, "Your name, as people see it");
            field(&page, "Your name", &e);
            e
        });
        let email = (k != Kind::Caldav).then(|| {
            let e = entry(&a.email, if k == Kind::Google { "Filled in when you sign in" } else { "you@example.com" });
            e.set_input_purpose(gtk::InputPurpose::Email);
            field(&page, "Email address", &e);
            e
        });
        let (mut dav_url, mut dav_user) = (None, None);
        if k == Kind::Caldav {
            let u = entry(&a.dav.url, "https://cloud.example.com/remote.php/dav");
            u.set_input_purpose(gtk::InputPurpose::Url);
            field(&page, "Server address", &u);
            let n = entry(&a.dav.user, "");
            field(&page, "User name", &n);
            dav_url = Some(u);
            dav_user = Some(n);
        }
        let saved_pass = Secrets::load(&self.dir).get(&a.id).is_some();
        let pass = k.has_password().then(|| {
            let p = gtk::PasswordEntry::new();
            p.add_css_class("field");
            p.set_show_peek_icon(true);
            p.set_placeholder_text(Some(if saved_pass { "Saved (leave empty to keep it)" } else { "" }));
            let what = match k {
                Kind::Icloud => "App-specific password",
                Kind::Fastmail => "App password",
                _ => "Password",
            };
            if let Some(scanned) = self.pending_pass.borrow_mut().take() {
                p.set_text(&scanned);
            }
            field(&page, what, &p);
            let hint = match k {
                Kind::Icloud => Some("Make one at account.apple.com: Sign-In and Security, App-Specific Passwords. Your Apple ID password won't work here."),
                Kind::Fastmail => Some("Make one in Fastmail's Settings, Privacy & Security, App passwords, with mail and calendars allowed."),
                _ => None,
            };
            if let Some(hint) = hint {
                page.append(&wrapped(hint, &["note"]));
            }
            p
        });

        section(&page, "Use it for");
        let mut checks = Vec::new();
        for s in SERVICES {
            if !k.offers(s) {
                continue;
            }
            let hint = match (s, k) {
                (Service::Notes, Kind::Google) if a.is_personal_google() => "Gmail's \u{201c}Notes\u{201d} label",
                (Service::Notes, Kind::Google) => "Gmail's \u{201c}Notes\u{201d} label, or Google Keep (Workspace accounts only)",
                (Service::Notes, Kind::Icloud) => "iCloud's mail folder \u{201c}Notes\u{201d}: older notes only (newer iCloud Notes have no open protocol)",
                (Service::Notes, _) => "Kept on this account's server",
                (Service::Calendar, Kind::Imap) => "Needs the CalDAV server below",
                (Service::Contacts, Kind::Google) => "Google Contacts, both ways (CardDAV)",
                (Service::Contacts, Kind::Imap) => "Needs a CardDAV or CalDAV server below",
                (Service::Contacts, _) => "Both ways, over CardDAV",
                _ => "",
            };
            let c = WaterCheck::new(service_name(s), hint, a.services.get(s));
            page.append(&c);
            checks.push((s, c));
        }

        let server = |page: &gtk::Box, title: &str, s: &Server| {
            section(page, title);
            let host = entry(&s.host, "mail.example.com");
            field(page, "Server", &host);
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            let port = entry(&s.port.to_string(), "");
            port.set_input_purpose(gtk::InputPurpose::Digits);
            port.set_width_chars(5);
            port.set_max_width_chars(5);
            let sec = Choice::new(&Security::ALL.map(|x| x.label()), Security::ALL.iter().position(|x| *x == s.security).unwrap_or(0), true, 50, 15);
            sec.set_hexpand(true);
            row.append(&port);
            row.append(&sec);
            field(page, "Port and security", &row);
            let user = entry(&s.user, "Usually the email address");
            field(page, "User name", &user);
            (host, port, sec, user)
        };
        let (mut in_host, mut in_port, mut in_sec, mut in_user) = (None, None, None, None);
        let (mut out_host, mut out_port, mut out_sec, mut out_user) = (None, None, None, None);
        let mut save_sent = None;
        if matches!(k, Kind::Imap | Kind::Pop) {
            let (h, p, s, u) = server(&page, if a.is_pop() { "Incoming mail (POP3)" } else { "Incoming mail (IMAP)" }, &a.incoming);
            (in_host, in_port, in_sec, in_user) = (Some(h), Some(p), Some(s), Some(u));
            let (h, p, s, u) = server(&page, "Sending (SMTP)", &a.smtp);
            (out_host, out_port, out_sec, out_user) = (Some(h), Some(p), Some(s), Some(u));
            if !a.is_pop() {
                let c = WaterCheck::new("Keep sent mail in Sent", "Off if the server keeps its own copy", a.save_sent);
                c.set_margin_top(8);
                page.append(&c);
                save_sent = Some(c);
            }
        }
        if k == Kind::Imap {
            section(&page, "Calendars (CalDAV)");
            let u = entry(&a.dav.url, "https://dav.example.com/ (optional)");
            u.set_input_purpose(gtk::InputPurpose::Url);
            field(&page, "CalDAV server", &u);
            page.append(&wrapped("Signs in with the same user name and password as the mail.", &["note"]));
            dav_url = Some(u);
        }
        let mut carddav_url = None;
        if matches!(k, Kind::Imap | Kind::Caldav) {
            section(&page, "Contacts (CardDAV)");
            let u = entry(&a.carddav.url, "Empty: the CalDAV server's");
            u.set_input_purpose(gtk::InputPurpose::Url);
            field(&page, "CardDAV server", &u);
            page.append(&wrapped("Most servers (Nextcloud, Radicale) keep contacts at the same address as calendars: leave it empty for those.", &["note"]));
            carddav_url = Some(u);
        }
        let srcs = a.notes_sources();
        let mut notes_from = None;
        let mut notes_folder = None;
        if !srcs.is_empty() {
            section(&page, "Notes");
            if srcs.len() > 1 {
                let labels: Vec<&str> = srcs.iter().map(|s| s.label()).collect();
                let i = a.notes_in().and_then(|x| srcs.iter().position(|y| *y == x)).unwrap_or(0);
                let c = Choice::new(&labels, i, true, 50, 15);
                field(&page, "Kept in", &c);
                notes_from = Some((c, srcs.to_vec()));
            }
            if srcs.contains(&NotesSource::ImapFolder) {
                let e = entry(&a.notes_folder, "Notes");
                field(&page, "Mail folder", &e);
                notes_folder = Some(e);
            }
        }

        let status = wrapped("", &["status"]);
        status.set_margin_top(10);
        page.append(&status);
        if k == Kind::Google {
            let signin = button("Sign in with Google", 66).with_kind("suggested");
            signin.set_margin_top(6);
            page.append(&signin);
            page.append(&wrapped(
                "Opens Google's sign-in in the browser, asking for what's turned on above. It needs your own OAuth client (a \"Desktop app\" client from the Google Cloud console) saved as client.json in ~/.config/titan-accounts. For Contacts, turn on the Google CardDAV API for that client's project.",
                &["note"],
            ));
            signin.connect_clicked(weak!(self, h, |_| h.sign_in()));
        }
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        row.set_margin_top(10);
        if !is_new {
            let rm = button("Remove", 64).with_icon(assets::icon("trash")).with_kind("destructive");
            rm.connect_clicked(weak!(self, h, |_| h.remove_account()));
            row.append(&rm);
        }
        let save = button("Save", 64).with_icon(assets::icon("check")).with_kind("suggested");
        save.set_hexpand(true);
        save.connect_clicked(weak!(self, h, |_| h.save_account()));
        row.append(&save);
        page.append(&row);
        let (over, scroller, _) = titan_ui::scroll::water_scroll(&page, water::ACCENT);
        over.set_vexpand(true);
        self.edit_box.append(&over);

        let form = Rc::new(Form {
            acct: RefCell::new(a.clone()),
            is_new,
            name,
            email,
            pass,
            checks,
            in_host,
            in_port,
            in_sec,
            in_user,
            out_host,
            out_port,
            out_sec,
            out_user,
            save_sent,
            dav_url,
            dav_user,
            carddav_url,
            notes_from,
            notes_folder,
            status,
            save,
            scroller,
            unchecked: Cell::new(false),
        });
        // Return in a field saves
        let mut fields: Vec<gtk::Entry> = Vec::new();
        fields.extend([&form.name, &form.email, &form.in_host, &form.in_port, &form.in_user, &form.out_host, &form.out_port, &form.out_user, &form.dav_url, &form.dav_user, &form.carddav_url, &form.notes_folder].into_iter().flatten().cloned());
        for e in fields {
            e.connect_activate(weak!(self, h, |_| h.save_account()));
        }
        if let Some(p) = &form.pass {
            p.connect_activate(weak!(self, h, |_| h.save_account()));
        }
        // a new account's servers follow the address typed, until they're changed by hand
        if is_new && matches!(k, Kind::Imap | Kind::Pop | Kind::Icloud | Kind::Fastmail)
            && let Some(email) = &form.email
        {
            let f = Rc::downgrade(&form);
            let guessed = Rc::new(RefCell::new(Account::preset(k, "")));
            email.connect_changed(move |e| {
                let Some(f) = f.upgrade() else { return };
                let next = Account::preset(k, &e.text());
                let mut g = guessed.borrow_mut();
                for (w, old, new) in [
                    (&f.in_host, &g.incoming.host, &next.incoming.host),
                    (&f.in_user, &g.incoming.user, &next.incoming.user),
                    (&f.out_host, &g.smtp.host, &next.smtp.host),
                    (&f.out_user, &g.smtp.user, &next.smtp.user),
                ] {
                    if let Some(w) = w
                        && (w.text() == old.as_str() || w.text().is_empty())
                    {
                        w.set_text(new);
                    }
                }
                *g = next;
            });
        }
        // the port follows the security, unless it was changed by hand
        for (sec, port, pop, smtp) in [(&form.in_sec, &form.in_port, a.is_pop(), false), (&form.out_sec, &form.out_port, false, true)] {
            if let (Some(sec), Some(port)) = (sec, port) {
                let port = port.clone();
                let last = Rc::new(Cell::new(sec.selected()));
                sec.connect_changed(move |_, i| {
                    let def = |k: usize| if smtp { account::default_smtp_port(Security::ALL[k]) } else { account::default_port(pop, Security::ALL[k]) };
                    if port.text() == def(last.get()).to_string() {
                        port.set_text(&def(i).to_string());
                    }
                    last.set(i);
                });
            }
        }
        if k == Kind::Google {
            let t = google::Token::load(&self.dir, &a.id);
            let text = match &t {
                Some(t) if t.covers(&a) => format!("Signed in{}.", if t.email.is_empty() { String::new() } else { format!(" as {}", t.email) }),
                Some(_) => "Signed in, but not for everything turned on: sign in again.".into(),
                None if google::Client::load(&self.dir).is_none() => "No OAuth client yet: see below.".into(),
                None => "Not signed in.".into(),
            };
            form.status.set_text(&text);
        }
        self.win.header().set_title(if is_new { "Add account" } else { "Account" });
        self.win.header().set_subtitle(Some(a.kind.label()));
        *self.form.borrow_mut() = Some(form);
        self.go("edit");
    }

    fn form_status(&self, f: &Form, text: &str, err: bool) {
        f.status.set_text(text);
        if err {
            f.status.add_css_class("err");
        } else {
            f.status.remove_css_class("err");
        }
        // to the end, where the status and Save are, once the text is laid out
        let sw = f.scroller.downgrade();
        glib::timeout_add_local_once(Duration::from_millis(60), move || {
            if let Some(sw) = sw.upgrade() {
                let a = sw.vadjustment();
                a.set_value(a.upper() - a.page_size());
            }
        });
    }

    /// the form as an account, or what's wrong with it
    fn read_form(&self, f: &Form) -> Result<Account, String> {
        let mut a = f.acct.borrow().clone();
        if let Some(n) = &f.name {
            a.name = n.text().trim().to_string();
        }
        if let Some(e) = &f.email {
            a.email = e.text().trim().to_string();
        }
        for (s, c) in &f.checks {
            a.services.set(*s, c.is_active());
        }
        let needs_addr = a.kind != Kind::Caldav && (a.kind != Kind::Google || google::Token::load(&self.dir, &a.id).is_some());
        if needs_addr && !titan_mail::mime::valid_addr(&a.email) {
            return Err(if a.kind == Kind::Google { "Sign in with Google first.".into() } else { "Fill in the email address.".into() });
        }
        if matches!(a.kind, Kind::Icloud | Kind::Fastmail | Kind::Google) {
            a.incoming.user = a.email.clone();
            a.smtp.user = a.email.clone();
            a.dav.user = a.email.clone();
        }
        let srv = |host: &Option<gtk::Entry>, port: &Option<gtk::Entry>, sec: &Option<Choice>, user: &Option<gtk::Entry>, s: &mut Server, what: &str| -> Result<(), String> {
            if let Some(h) = host {
                s.host = h.text().trim().to_string();
                if s.host.is_empty() || s.host.contains(' ') {
                    return Err(format!("Fill in the {what} server."));
                }
            }
            if let Some(p) = port {
                s.port = p.text().trim().parse().ok().filter(|p| *p > 0).ok_or(format!("The {what} port is a number."))?;
            }
            if let Some(c) = sec {
                s.security = Security::ALL[c.selected()];
            }
            if let Some(u) = user {
                s.user = u.text().trim().to_string();
            }
            Ok(())
        };
        if a.kind.offers(Service::Mail) {
            srv(&f.in_host, &f.in_port, &f.in_sec, &f.in_user, &mut a.incoming, "incoming")?;
            srv(&f.out_host, &f.out_port, &f.out_sec, &f.out_user, &mut a.smtp, "sending")?;
        }
        if a.incoming.user.is_empty() {
            a.incoming.user = a.email.clone();
        }
        if a.smtp.user.is_empty() {
            a.smtp.user = a.email.clone();
        }
        if let Some(c) = &f.save_sent {
            a.save_sent = c.is_active();
        }
        if let Some(u) = &f.dav_url {
            let u = u.text().trim().to_string();
            a.dav.url = if u.is_empty() || u.contains("://") { u } else { format!("https://{u}") };
        }
        if let Some(u) = &f.dav_user {
            a.dav.user = u.text().trim().to_string();
        }
        if a.kind == Kind::Imap {
            a.dav.user = a.incoming.user.clone();
        }
        if let Some(u) = &f.carddav_url {
            let u = u.text().trim().to_string();
            a.carddav.url = if u.is_empty() || u.contains("://") { u } else { format!("https://{u}") };
        }
        if matches!(a.kind, Kind::Icloud | Kind::Fastmail) {
            a.carddav.user = a.email.clone();
        }
        if a.kind == Kind::Caldav && (a.dav.url.is_empty() || a.dav.user.is_empty()) {
            return Err("Fill in the server address and user name.".into());
        }
        if let Some((c, srcs)) = &f.notes_from {
            a.notes_source = srcs.get(c.selected()).copied();
        }
        // a place this account can't use (Keep, on a personal Google account): where they really are
        a.notes_source = a.notes_in();
        if let Some(e) = &f.notes_folder {
            let t = e.text().trim().to_string();
            a.notes_folder = if t.is_empty() { "Notes".into() } else { t };
        }
        if a.services.contacts && a.kind == Kind::Imap && a.carddav_url().is_empty() {
            return Err("Contacts need a CardDAV (or CalDAV) server: fill it in, or turn Contacts off.".into());
        }
        if a.services.calendar && a.kind == Kind::Imap && a.dav.url.is_empty() {
            return Err("Calendar needs a CalDAV server: fill it in, or turn Calendar off.".into());
        }
        if a.services.notes && a.notes_source == Some(NotesSource::Journal) && a.dav.url.is_empty() {
            return Err("Notes in CalDAV need a CalDAV server: fill it in, or keep them in a mail folder.".into());
        }
        Ok(a)
    }

    fn save_account(self: &Rc<Self>) {
        let Some(f) = self.form.borrow().clone() else { return };
        let a = match self.read_form(&f) {
            Ok(a) => a,
            Err(e) => return self.form_status(&f, &e, true),
        };
        let typed = f.pass.as_ref().map(|p| p.text().to_string()).unwrap_or_default();
        let saved = Secrets::load(&self.dir).get(&a.id).map(str::to_string);
        if a.kind == Kind::Google {
            match google::Token::load(&self.dir, &a.id) {
                None => return self.form_status(&f, "Sign in with Google first.", true),
                Some(t) if !t.covers(&a) => return self.form_status(&f, "Sign in with Google again, to allow what's turned on.", true),
                _ => {}
            }
        } else if typed.is_empty() && saved.is_none() {
            return self.form_status(&f, "Fill in the password.", true);
        }
        *f.acct.borrow_mut() = a.clone();
        if f.unchecked.get() {
            // the check failed and Save was pressed again: keep it as it is
            self.keep_account(&a, &typed);
            return;
        }
        self.form_status(&f, "Checking the servers…", false);
        f.save.set_sensitive(false);
        let pass = if typed.is_empty() { saved.unwrap_or_default() } else { typed };
        let (tx, dir) = (self.tx.clone(), self.dir.clone());
        std::thread::spawn(move || {
            let _ = tx.send(Msg::Checked(a.id.clone(), check(&a, &pass, &dir)));
        });
        self.watch();
    }

    /// save the account (and its password, if one was typed)
    fn keep_account(self: &Rc<Self>, a: &Account, pass: &str) {
        if !pass.is_empty() {
            let mut s = Secrets::load(&self.dir);
            s.set(&a.id, pass);
            if let Err(e) = s.save(&self.dir) {
                eprintln!("titan-accounts: saving the password: {e}");
            }
        }
        // the file may have changed since it was read (a service switched in another app)
        let mut all = Accounts::load(&self.dir);
        all.put(a.clone());
        if let Err(e) = all.save(&self.dir) {
            eprintln!("titan-accounts: saving the accounts: {e}");
        }
        *self.accounts.borrow_mut() = all;
        self.form.borrow_mut().take();
        if self.start != Start::List {
            self.win.close();
            return;
        }
        self.go("accounts");
    }

    fn remove_account(self: &Rc<Self>) {
        let Some(f) = self.form.borrow().clone() else { return };
        let id = f.acct.borrow().id.clone();
        let w = Rc::downgrade(self);
        self.win.confirm(
            "Remove this account?",
            "Its mail, calendars and notes are removed from this phone (not from the server), with its password or sign-in.",
            "Remove",
            true,
            move || {
                let Some(h) = w.upgrade() else { return };
                let mut all = Accounts::load(&h.dir);
                all.remove(&id);
                let _ = all.save(&h.dir);
                *h.accounts.borrow_mut() = all;
                let mut s = Secrets::load(&h.dir);
                s.remove(&id);
                let _ = s.save(&h.dir);
                let _ = std::fs::remove_file(google::Token::path(&h.dir, &id));
                // Mail's copy (Calendar drops an account's calendars when it next looks)
                let _ = std::fs::remove_dir_all(home().join(".cache/titan-mail").join(&id));
                h.form.borrow_mut().take();
                if h.start != Start::List {
                    h.win.close();
                    return;
                }
                h.go("accounts");
            },
        );
    }

    fn sign_in(self: &Rc<Self>) {
        let Some(f) = self.form.borrow().clone() else { return };
        let Some(client) = google::Client::load(&self.dir) else {
            return self.form_status(&f, "No OAuth client: save Google's \"Desktop app\" client JSON as ~/.config/titan-accounts/client.json.", true);
        };
        // the scopes for what's ticked now
        let mut a = f.acct.borrow().clone();
        for (s, c) in &f.checks {
            a.services.set(*s, c.is_active());
        }
        let hint = f.email.as_ref().map(|e| e.text().trim().to_string()).unwrap_or_default();
        let s = match google::begin_sign_in(&client, google::AUTH_URL, &hint, &google::scopes_for(&a)) {
            Ok(s) => s,
            Err(e) => return self.form_status(&f, &e.to_string(), true),
        };
        self.cancel_sign_in();
        open_browser(&s.url);
        self.form_status(&f, "Finish signing in in the browser…", false);
        let cancel = Arc::new(AtomicBool::new(false));
        *self.signing.borrow_mut() = Some(cancel.clone());
        let (tx, dir, id) = (self.tx.clone(), self.dir.clone(), a.id.clone());
        std::thread::spawn(move || {
            let r = google::finish_sign_in(s, &client, google::TOKEN_URL, Duration::from_secs(300), &cancel)
                .and_then(|t| t.save(&dir, &id).map(|_| t.email).map_err(|e| google::Error::Other(e.to_string())))
                .map_err(|e| e.to_string());
            let _ = tx.send(Msg::SignedIn(id, r));
        });
        self.watch();
    }

    fn cancel_sign_in(&self) {
        if let Some(c) = self.signing.borrow_mut().take() {
            c.store(true, Ordering::Relaxed);
        }
    }

    /// the camera, scanning: the first account code it sees comes back on its output
    fn scan(self: &Rc<Self>) {
        self.add_status.set_text("Point the camera at the account\u{2019}s QR code\u{2026}");
        self.add_status.set_visible(true);
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let r = std::process::Command::new("/usr/local/bin/titan-camera")
                .args(["--scan", titan_account::qr::PREFIX])
                .stdin(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .output();
            let _ = tx.send(Msg::Scanned(match r {
                Ok(o) => {
                    let t = String::from_utf8_lossy(&o.stdout).trim().to_string();
                    if t.is_empty() { Err("No code was scanned (if the Camera app was open, close it and try again)".into()) } else { Ok(t) }
                }
                Err(e) => Err(format!("The camera didn\u{2019}t start: {e}")),
            }));
        });
        self.watch();
    }

    /// an account code: its form, filled in, to look over and save
    fn open_code(self: &Rc<Self>, text: &str) {
        match titan_account::qr::parse(text) {
            Ok((a, pass)) => {
                self.add_status.set_visible(false);
                *self.pending_pass.borrow_mut() = pass;
                self.edit(a, true);
                if let Some(f) = self.form.borrow().as_ref() {
                    self.form_status(f, "From a QR code: look it over, then Save (it signs in first).", false);
                }
            }
            Err(e) => {
                self.add_status.set_text(&e);
                self.add_status.set_visible(true);
            }
        }
    }

    fn watch(self: &Rc<Self>) {
        self.waiting.set(self.waiting.get() + 1);
        if self.polling.replace(true) {
            return;
        }
        let w = Rc::downgrade(self);
        glib::timeout_add_local(Duration::from_millis(100), move || {
            let Some(h) = w.upgrade() else { return glib::ControlFlow::Break };
            while let Ok(m) = h.rx.try_recv() {
                h.waiting.set(h.waiting.get().saturating_sub(1));
                h.took(m);
            }
            if h.waiting.get() == 0 {
                h.polling.set(false);
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
    }

    fn took(self: &Rc<Self>, m: Msg) {
        let f = self.form.borrow().clone();
        match m {
            Msg::Checked(id, r) => {
                let Some(f) = f.filter(|f| f.acct.borrow().id == id) else { return };
                f.save.set_sensitive(true);
                match r {
                    Ok(_) => {
                        let a = f.acct.borrow().clone();
                        let pass = f.pass.as_ref().map(|p| p.text().to_string()).unwrap_or_default();
                        self.keep_account(&a, &pass);
                    }
                    Err(e) => {
                        self.form_status(&f, &format!("{e}\nCheck the settings, or press Save again to keep them anyway."), true);
                        f.unchecked.set(true);
                        f.save.set_label(Some("Save anyway"));
                    }
                }
            }
            Msg::Scanned(r) => {
                self.win.present();
                match r {
                    Ok(t) => self.open_code(&t),
                    Err(e) => {
                        self.add_status.set_text(&e);
                        self.add_status.set_visible(true);
                    }
                }
            }
            Msg::SignedIn(id, r) => {
                self.signing.borrow_mut().take();
                let Some(f) = f.filter(|f| f.acct.borrow().id == id) else { return };
                match r {
                    Ok(email) => {
                        if let Some(e) = &f.email
                            && !email.is_empty()
                        {
                            e.set_text(&email);
                        }
                        self.form_status(&f, &format!("Signed in{}. Save to finish.", if email.is_empty() { String::new() } else { format!(" as {email}") }), false);
                    }
                    Err(e) if e == "cancelled" => {}
                    Err(e) => self.form_status(&f, &format!("Sign-in didn't finish: {e}"), true),
                }
            }
        }
    }
}

/// sign in to each server the account is used with (nothing is fetched or sent): what was
/// found ("3 calendars"), or what went wrong
fn check(a: &Account, pass: &str, dir: &std::path::Path) -> Result<String, String> {
    let mut found = Vec::new();
    if a.uses(Service::Mail) || (a.uses(Service::Notes) && a.notes_in() == Some(NotesSource::ImapFolder)) {
        let creds = if a.kind == Kind::Google { Creds::Config(dir.to_path_buf()) } else { Creds::Fixed(Auth::Password { user: String::new(), pass: pass.to_string() }) };
        mailsync::check(a, &creds).map_err(|e| format!("Mail: {e}"))?;
        found.push("mail signed in".to_string());
    }
    let wants_dav = a.kind != Kind::Google && (a.uses(Service::Calendar) || (a.uses(Service::Notes) && a.notes_in() == Some(NotesSource::Journal)));
    if wants_dav {
        let cals = dav::check(&a.dav.url, &a.dav_user(), pass).map_err(|e| format!("Calendars: {e}"))?;
        found.push(format!("{} calendars", cals.len()));
    }
    if a.kind != Kind::Google && a.uses(Service::Contacts) {
        let c = dav::Client::new(&a.carddav_user(), pass);
        let books = carddav::discover(&c, &a.carddav_url()).map_err(|e| format!("Contacts: {e}"))?;
        found.push(if books.is_empty() { "contacts signed in (an address book is made at the first sync)".into() } else { format!("{} address book{}", books.len(), if books.len() == 1 { "" } else { "s" }) });
    }
    Ok(found.join(", "))
}

fn main() -> glib::ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let start = if let Some(i) = args.iter().position(|a| a == "--edit") {
        Start::Edit(args.get(i + 1).cloned().unwrap_or_default())
    } else if let Some(i) = args.iter().position(|a| a == "--import") {
        Start::Import(PathBuf::from(args.get(i + 1).cloned().unwrap_or_default()))
    } else if args.iter().any(|a| a == "--add") {
        Start::Add
    } else {
        Start::List
    };
    app::run("org.titanpocket.accounts", Some("titan-accounts"), move |a| {
        let h = Hub::new(a, start.clone());
        let win = h.win.clone();
        // the window keeps the app (its callbacks hold weak references)
        win.connect_close_request(move |_| {
            h.cancel_sign_in();
            glib::Propagation::Proceed
        });
        win
    })
}
