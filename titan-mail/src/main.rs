//! titan-mail: mail for the Titan Pocket (GTK 4, titan-ui).
//!
//! The navigation slider switches between four sections:
//! - Mail: the chosen folder's messages, newest first (the sender, bold and dotted while unread,
//!   the time, the subject); a tap opens one: who it's from and to, the mail (HTML mail in a
//!   locked-down WebKitGTK view, html.rs: no scripts, no remote images unless asked; plain text
//!   as text), the attachments named, and Reply, Reply all, Forward, Delete, Mark unread.
//! - Folders: each account's folders with their unread counts; a tap shows one.
//! - Write: From (a tap changes the account), To, Cc, Subject and the text; Send.
//! - Accounts: the accounts used for mail. They're kept by the Accounts app (Settings), with
//!   Calendar's and Notes': Add account and a tap on one open it there, and Mail reads them again
//!   when it's next in front.
//!
//! The protocols, the copy kept on the phone and the workers are the library's (lib.rs); each
//! account has a worker thread, whose answers are read here on the main thread. What's on the
//! phone shows at once; the server's answer replaces it. Folders refresh when the app opens,
//! every 5 minutes while it's open, and on request.
//!
//! Keys (when not typing): N write, R refresh (in a message: reply), A reply all, F forward,
//! D or Delete delete, U mark unread, 1-9 open the list's first nine, Esc back. Ctrl+Return sends.
//!
//! TITAN_ACCOUNTS_DIR (the accounts, passwords, tokens) and TITAN_MAIL_CACHE (the copy) move the
//! files; TITAN_MAIL_CA adds a PEM file of trusted roots (a test server's); TITAN_ACCOUNTS_APP
//! names the Accounts app.

mod html;

use gtk::{glib, pango, prelude::*};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::PathBuf,
    rc::Rc,
    sync::mpsc,
    time::Duration,
};
use titan_mail::{
    account::{self, Account, AccountExt, Accounts, Kind, Service},
    google,
    imap::{Folder, Special},
    mime::{self, Detail, Outgoing, Person, Summary},
    net::Error,
    store::{Cache, FolderCache},
    sync::{self, Creds, Done, Job, Reply},
};
use titan_ui::{
    app, assets,
    frame::{self, AppWindow},
    glass::GlassButton,
    nav::NavSlider,
    theme, water,
};

const CSS: &str = "
.from { font-size: 19px; }
.unread { font-weight: bold; }
.dot { font-size: 14px; color: #7FD9FF; }
.when { font-size: 15px; color: rgba(255, 255, 255, 0.72); }
.subj { font-size: 16px; color: rgba(255, 255, 255, 0.80); }
.msubj { font-size: 23px; font-weight: bold; }
.meta { font-size: 16px; color: rgba(255, 255, 255, 0.80); }
.mbody { font-size: 18px; }
.status { font-size: 16px; color: rgba(255, 255, 255, 0.82); }
.empty { font-size: 18px; color: rgba(255, 255, 255, 0.72); }
.flabel { font-size: 16px; color: rgba(255, 255, 255, 0.78); }
.note { font-size: 15px; color: rgba(255, 255, 255, 0.78); }
.err { font-size: 16px; color: #FF6B7A; }
.fname { font-size: 19px; }
.fcount { font-size: 17px; font-weight: bold; color: #7FD9FF; }
.acct { font-size: 19px; }
entry.field, passwordentry.field { font-size: 19px; min-height: 50px; }
textview.body { font-size: 18px; min-height: 200px; }
list row { min-height: 72px; padding: 4px 12px; }
";

/// the navigation's tabs: (name, 24-unit stroke icon)
const TABS: [(&str, &str); 4] = [
    ("Mail", "M3 6h18v12H3zM3 7l9 6 9-6"),
    ("Folders", "M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"),
    ("Write", "M4 20h4L19 9l-4-4L4 16zM13.5 6.5l4 4"),
    ("Accounts", "M16 8a4 4 0 1 1-8 0a4 4 0 0 1 8 0zM4.5 20.5a7.5 7.5 0 0 1 15 0"),
];

const REFRESH_EVERY_S: u32 = 300;
/// list rows shown at first (more as asked)
const SHOW: usize = 100;
/// the reader shows at most this much of a message's text
const MAX_TEXT: usize = 60_000;

fn section_of(page: &str) -> usize {
    match page {
        "folders" => 1,
        "compose" => 2,
        "accounts" => 3,
        _ => 0,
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

fn when_text(ts: i64) -> String {
    let tz = jiff::tz::TimeZone::system();
    let Ok(t) = jiff::Timestamp::from_second(ts) else { return String::new() };
    if ts == 0 {
        return String::new();
    }
    let z = t.to_zoned(tz.clone());
    let now = jiff::Zoned::now().with_time_zone(tz);
    if z.date() == now.date() {
        z.strftime("%H:%M").to_string()
    } else if z.year() == now.year() {
        z.strftime("%-d %b").to_string()
    } else {
        z.strftime("%-d %b %Y").to_string()
    }
}

fn size_text(n: usize) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1024 * 1024 {
        format!("{} KB", n.div_ceil(1024))
    } else {
        format!("{:.1} MB", n as f64 / 1048576.0)
    }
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
        Err(e) => eprintln!("titan-mail: {}: {e}", cmd[0]),
    }
}


/// the accounts used for mail (the Accounts app's; Mail's and Calendar's own brought in the
/// first time)
fn mail_accounts(dir: &std::path::Path) -> Accounts {
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/root".into()));
    let all = Accounts::load_or_import(dir, &home.join(".config"));
    Accounts { accounts: all.using(Service::Mail) }
}

struct Mail {
    win: AppWindow,
    stack: gtk::Stack,
    tabs: NavSlider,
    /// the slider moved from code: not a tap
    quiet: Cell<bool>,
    dir: PathBuf,
    cache: Cache,
    accounts: RefCell<Accounts>,
    workers: RefCell<HashMap<String, mpsc::Sender<Job>>>,
    tx: mpsc::Sender<Reply>,
    rx: mpsc::Receiver<Reply>,
    /// accounts.json when last read
    stamp: Cell<Option<std::time::SystemTime>>,
    waiting: Cell<usize>,
    polling: Cell<bool>,
    /// what the list shows: (account, folder)
    cur: RefCell<(String, String)>,
    folders: RefCell<HashMap<String, Vec<Folder>>>,
    listing: RefCell<FolderCache>,
    shown: Cell<usize>,
    /// each account's last error (None: fine)
    errors: RefCell<HashMap<String, String>>,
    refreshing: Cell<bool>,
    // the list
    list_status: gtk::Label,
    list: gtk::ListBox,
    list_empty: gtk::Label,
    older: GlassButton,
    rows: RefCell<Vec<Summary>>,
    // the reader
    open: RefCell<Option<(String, String, String)>>,
    detail: RefCell<Option<Detail>>,
    m_subject: gtk::Label,
    m_from: gtk::Label,
    m_to: gtk::Label,
    m_date: gtk::Label,
    m_attach: gtk::Label,
    m_note: gtk::Label,
    m_body: gtk::Label,
    m_unread: GlassButton,
    /// the reader's two forms: "text" (the scrolling page) and "html" (the header over a web view)
    m_forms: gtk::Stack,
    m_head: gtk::Box,
    m_page: gtk::Box,
    m_html_page: gtk::Box,
    /// made at the first HTML message (html.rs)
    m_html: RefCell<Option<html::HtmlView>>,
    /// "Load images" (the network's), for the message open
    m_remote: GlassButton,
    /// over the web view: Load remote images and Mark unread side by side
    m_html_bar: gtk::Box,
    m_reply: GlassButton,
    m_all: GlassButton,
    m_fwd: GlassButton,
    m_delete: GlassButton,
    // folders
    folders_box: gtk::Box,
    // writing
    c_from: GlassButton,
    c_from_i: Cell<usize>,
    c_to: gtk::Entry,
    c_cc: gtk::Entry,
    c_subject: gtk::Entry,
    c_body: gtk::TextView,
    c_status: gtk::Label,
    c_send: GlassButton,
    c_discard: GlassButton,
    /// a reply's In-Reply-To and References, and the message answered (account, folder, key)
    c_thread: RefCell<(String, Vec<String>, Option<(String, String, String)>)>,
    sending: Cell<bool>,
    // accounts
    acct_list: gtk::ListBox,
    acct_empty: gtk::Label,
    acct_add: GlassButton,
    acct_manage: GlassButton,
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

impl Mail {
    fn new(application: &gtk::Application) -> Rc<Mail> {
        let win = AppWindow::new(application, "Mail", Some(" "), None);
        theme::add_css(&WidgetExt::display(&win), CSS);
        let refresh = frame::round_button("refresh", 46.0, Some("Refresh (R)"));
        win.header().add_action(&refresh);
        let tabs = NavSlider::new(&TABS, 0);
        tabs.set_margin_bottom(4);
        win.body().append(&tabs);

        // the list
        let lpage = gtk::Box::new(gtk::Orientation::Vertical, 10);
        lpage.set_margin_bottom(16);
        let list_status = wrapped("", &["status"]);
        list_status.set_margin_start(8);
        lpage.append(&list_status);
        let (p, inner) = water::panel((4, 0, 4, 0), 0);
        let list = new_list();
        let list_empty = label("No messages", &["empty"], 0.0);
        list_empty.set_margin_start(16);
        list_empty.set_margin_top(16);
        list_empty.set_margin_bottom(16);
        inner.append(&list);
        inner.append(&list_empty);
        lpage.append(&p);
        let older = button("Older messages", 60);
        lpage.append(&older);
        let list_page = frame::scroll(&lpage, water::ACCENT);

        // the reader
        let mpage = gtk::Box::new(gtk::Orientation::Vertical, 8);
        mpage.set_margin_bottom(16);
        mpage.set_margin_start(6);
        mpage.set_margin_end(6);
        let m_subject = wrapped("", &["msubj"]);
        let m_from = wrapped("", &["meta"]);
        let m_to = wrapped("", &["meta"]);
        let m_date = wrapped("", &["meta"]);
        let m_attach = wrapped("", &["meta"]);
        let m_note = wrapped("", &["status"]);
        let m_body = wrapped("", &["mbody"]);
        m_body.set_margin_top(10);
        m_body.set_valign(gtk::Align::Start);
        // the header: on the text page, or over the web view for an HTML message (show_message)
        let m_head = gtk::Box::new(gtk::Orientation::Vertical, 8);
        for w in [&m_subject, &m_from, &m_to, &m_date, &m_attach, &m_note] {
            m_head.append(w);
        }
        mpage.append(&m_head);
        mpage.append(&m_body);
        let m_unread = button("Mark unread", 56);
        m_unread.set_margin_top(12);
        mpage.append(&m_unread);
        let m_html_page = gtk::Box::new(gtk::Orientation::Vertical, 8);
        m_html_page.set_margin_start(6);
        m_html_page.set_margin_end(6);
        let m_remote = button("Load images", 56);
        let m_html_bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        m_html_bar.set_homogeneous(true);
        m_html_bar.append(&m_remote);
        m_html_page.append(&m_html_bar);
        let m_forms = gtk::Stack::new();
        m_forms.set_vexpand(true);
        m_forms.add_named(&frame::scroll(&mpage, water::ACCENT), Some("text"));
        m_forms.add_named(&m_html_page, Some("html"));
        let reader = gtk::Box::new(gtk::Orientation::Vertical, 10);
        reader.append(&m_forms);
        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        actions.set_homogeneous(true);
        actions.set_margin_bottom(12);
        let m_reply = button("Reply", 62);
        let m_all = button("All", 62);
        let m_fwd = button("Forward", 62);
        let m_delete = button("Delete", 62).with_kind("destructive");
        for b in [&m_reply, &m_all, &m_fwd, &m_delete] {
            actions.append(b);
        }
        reader.append(&actions);

        // folders
        let folders_box = gtk::Box::new(gtk::Orientation::Vertical, 10);
        folders_box.set_margin_bottom(16);
        let folders_page = frame::scroll(&folders_box, water::ACCENT);

        // writing
        let cpage = gtk::Box::new(gtk::Orientation::Vertical, 6);
        cpage.set_margin_bottom(16);
        let c_from = button("", 56);
        field(&cpage, "From (tap to change)", &c_from);
        let c_to = entry("", "name@example.com, ...");
        c_to.set_input_purpose(gtk::InputPurpose::Email);
        field(&cpage, "To", &c_to);
        let c_cc = entry("", "");
        c_cc.set_input_purpose(gtk::InputPurpose::Email);
        field(&cpage, "Cc", &c_cc);
        let c_subject = entry("", "");
        field(&cpage, "Subject", &c_subject);
        let c_body = gtk::TextView::new();
        c_body.add_css_class("body");
        c_body.set_wrap_mode(gtk::WrapMode::WordChar);
        c_body.set_top_margin(10);
        c_body.set_bottom_margin(10);
        c_body.set_left_margin(10);
        c_body.set_right_margin(10);
        c_body.set_margin_top(8);
        cpage.append(&c_body);
        let c_status = wrapped("", &["status"]);
        c_status.set_visible(false);
        cpage.append(&c_status);
        let crow = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        crow.set_margin_top(6);
        let c_discard = button("Discard", 64);
        let c_send = button("Send", 64).with_icon(assets::icon("check")).with_kind("suggested");
        c_send.set_hexpand(true);
        crow.append(&c_discard);
        crow.append(&c_send);
        cpage.append(&crow);
        let compose_page = frame::scroll(&cpage, water::ACCENT);

        // accounts
        let apage = gtk::Box::new(gtk::Orientation::Vertical, 12);
        apage.set_margin_bottom(16);
        let (p, inner) = water::panel((4, 0, 4, 0), 0);
        let acct_list = new_list();
        let acct_empty = wrapped("No accounts yet. Add one to read your mail.", &["empty"]);
        acct_empty.set_margin_start(16);
        acct_empty.set_margin_top(16);
        acct_empty.set_margin_bottom(16);
        acct_empty.set_margin_end(16);
        inner.append(&acct_list);
        inner.append(&acct_empty);
        apage.append(&p);
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        row.set_homogeneous(true);
        let acct_manage = button("All accounts", 66);
        let acct_add = button("Add account", 66).with_icon(assets::icon("plus")).with_kind("suggested");
        row.append(&acct_manage);
        row.append(&acct_add);
        apage.append(&row);
        let n = wrapped("Accounts are kept in Settings, Accounts, with Calendar's and Notes'. A tap here opens one there.", &["note"]);
        n.set_margin_start(8);
        apage.append(&n);
        let accounts_page = frame::scroll(&apage, water::ACCENT);

        let stack = gtk::Stack::new();
        stack.set_transition_type(gtk::StackTransitionType::SlideLeftRight);
        stack.set_vexpand(true);
        stack.add_named(&list_page, Some("list"));
        stack.add_named(&reader, Some("message"));
        stack.add_named(&folders_page, Some("folders"));
        stack.add_named(&compose_page, Some("compose"));
        stack.add_named(&accounts_page, Some("accounts"));
        win.body().append(&stack);

        let dir = account::config_dir();
        let (tx, rx) = mpsc::channel();
        let m = Rc::new(Mail {
            win,
            stack,
            tabs,
            quiet: Cell::new(false),
            dir: dir.clone(),
            cache: Cache::new(Cache::default_root()),
            accounts: RefCell::new(mail_accounts(&dir)),
            workers: RefCell::new(HashMap::new()),
            tx,
            rx,
            stamp: Cell::new(Accounts::stamp(&dir)),
            waiting: Cell::new(0),
            polling: Cell::new(false),
            cur: RefCell::new((String::new(), "INBOX".into())),
            folders: RefCell::new(HashMap::new()),
            listing: RefCell::new(FolderCache::default()),
            shown: Cell::new(SHOW),
            errors: RefCell::new(HashMap::new()),
            refreshing: Cell::new(false),
            list_status,
            list,
            list_empty,
            older,
            rows: RefCell::new(Vec::new()),
            open: RefCell::new(None),
            detail: RefCell::new(None),
            m_subject,
            m_from,
            m_to,
            m_date,
            m_attach,
            m_note,
            m_body,
            m_unread,
            m_forms,
            m_head,
            m_page: mpage,
            m_html_page,
            m_html: RefCell::new(None),
            m_remote,
            m_html_bar,
            m_reply,
            m_all,
            m_fwd,
            m_delete,
            folders_box,
            c_from,
            c_from_i: Cell::new(0),
            c_to,
            c_cc,
            c_subject,
            c_body,
            c_status,
            c_send,
            c_discard,
            c_thread: RefCell::new((String::new(), Vec::new(), None)),
            sending: Cell::new(false),
            acct_list,
            acct_empty,
            acct_add,
            acct_manage,
        });
        m.wire(&refresh);
        let ids: Vec<String> = m.accounts.borrow().accounts.iter().map(|a| a.id.clone()).collect();
        for id in &ids {
            m.folders.borrow_mut().insert(id.clone(), m.cache.folders(id));
        }
        if let Some(first) = ids.first() {
            m.show_folder(first, "INBOX");
            m.go("list");
            m.refresh_all();
        } else {
            m.go("accounts");
        }
        m.fill_from();
        let w = Rc::downgrade(&m);
        glib::timeout_add_seconds_local(REFRESH_EVERY_S, move || {
            let Some(m) = w.upgrade() else { return glib::ControlFlow::Break };
            if m.win.is_active() {
                m.refresh_all();
            }
            glib::ControlFlow::Continue
        });
        m
    }

    fn wire(self: &Rc<Self>, refresh: &titan_ui::droplet::Droplet) {
        self.tabs.connect_changed(weak!(self, m, |_, i| {
            if !m.quiet.get() {
                m.go(["list", "folders", "compose", "accounts"][i]);
            }
        }));
        refresh.connect_clicked(weak!(self, m, |_| m.refresh_all()));
        self.list.connect_row_activated(weak!(self, m, |_, row| m.open_row(row.index().max(0) as usize)));
        self.older.connect_clicked(weak!(self, m, |_| m.more()));
        self.m_reply.connect_clicked(weak!(self, m, |_| m.answer(Some(false))));
        self.m_all.connect_clicked(weak!(self, m, |_| m.answer(Some(true))));
        self.m_fwd.connect_clicked(weak!(self, m, |_| m.answer(None)));
        self.m_delete.connect_clicked(weak!(self, m, |_| m.delete_open()));
        self.m_unread.connect_clicked(weak!(self, m, |_| m.mark_unread()));
        self.m_remote.connect_clicked(weak!(self, m, |_| m.show_html(true)));
        self.c_from.connect_clicked(weak!(self, m, |_| {
            let n = m.accounts.borrow().accounts.len().max(1);
            m.c_from_i.set((m.c_from_i.get() + 1) % n);
            m.fill_from();
        }));
        self.c_send.connect_clicked(weak!(self, m, |_| m.send()));
        self.c_discard.connect_clicked(weak!(self, m, |_| m.discard()));
        self.acct_add.connect_clicked(weak!(self, m, |_| m.open_accounts(&["--add"])));
        self.acct_manage.connect_clicked(weak!(self, m, |_| m.open_accounts(&[])));
        self.acct_list.connect_row_activated(weak!(self, m, |_, row| {
            let a = m.accounts.borrow().accounts.get(row.index().max(0) as usize).cloned();
            if let Some(a) = a {
                m.open_accounts(&["--edit", &a.id]);
            }
        }));
        // back in front: the Accounts app may have changed them
        self.win.connect_is_active_notify(weak!(self, m, |w| {
            if w.is_active() {
                m.reload_accounts();
            }
        }));
        self.win.header().set_on_back(weak!(self, m, | | m.back()));
        // in the capture phase, so Ctrl+Return reaches it before the text view takes it as a new
        // line; anything typed into a field is left to the field
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        keys.connect_key_pressed({
            let w = Rc::downgrade(self);
            move |_, keyval, _, state| {
                let Some(m) = w.upgrade() else { return glib::Propagation::Proceed };
                m.key(keyval, state)
            }
        });
        self.win.add_controller(keys);
    }

    // ---- pages ----

    fn page(&self) -> String {
        self.stack.visible_child_name().map(|s| s.to_string()).unwrap_or_default()
    }

    fn go(self: &Rc<Self>, name: &str) {
        match name {
            "folders" => self.fill_folders(),
            "accounts" => self.fill_accounts(),
            "compose" => self.fill_from(),
            _ => {}
        }
        self.stack.set_visible_child_name(name);
        let tab = section_of(name);
        if self.tabs.index() != tab {
            self.quiet.set(true);
            self.tabs.select(tab as i64, 0.0);
            self.quiet.set(false);
        }
        self.show_title();
    }

    fn back(self: &Rc<Self>) {
        match self.page().as_str() {
            "list" => self.win.close(),
            "accounts" if self.accounts.borrow().accounts.is_empty() => self.win.close(),
            _ => self.go("list"),
        }
    }

    fn typing(&self) -> bool {
        gtk::prelude::GtkWindowExt::focus(&self.win).is_some_and(|f| f.is::<gtk::Text>() || f.is::<gtk::TextView>() || f.is::<gtk::Entry>() || f.is::<gtk::PasswordEntry>())
    }

    fn key(self: &Rc<Self>, keyval: gtk::gdk::Key, state: gtk::gdk::ModifierType) -> glib::Propagation {
        let name = keyval.name().map(|n| n.to_string()).unwrap_or_default();
        let page = self.page();
        if page == "compose" && state.contains(gtk::gdk::ModifierType::CONTROL_MASK) && matches!(name.as_str(), "Return" | "KP_Enter") {
            self.send();
            return glib::Propagation::Stop;
        }
        if self.typing() {
            return glib::Propagation::Proceed;
        }
        let ch = keyval.to_unicode().map(|c| c.to_ascii_lowercase());
        match (page.as_str(), ch, name.as_str()) {
            ("list", Some('r'), _) | ("folders", Some('r'), _) => self.refresh_all(),
            ("list", Some(d @ '1'..='9'), _) => self.open_row(d as usize - '1' as usize),
            ("message", Some('r'), _) => self.answer(Some(false)),
            ("message", Some('a'), _) => self.answer(Some(true)),
            ("message", Some('f'), _) => self.answer(None),
            ("message", Some('d'), _) | ("message", _, "Delete") => self.delete_open(),
            ("message", Some('u'), _) => self.mark_unread(),
            (_, Some('n'), _) => self.new_message(),
            _ => return glib::Propagation::Proceed,
        }
        glib::Propagation::Stop
    }

    fn show_title(&self) {
        let page = self.page();
        let h = self.win.header();
        let (acct, folder) = self.cur.borrow().clone();
        let email = self.accounts.borrow().get(&acct).map(|a| a.email.clone()).unwrap_or_default();
        match page.as_str() {
            "list" | "message" => {
                let name = self.folder_name(&acct, &folder);
                let unseen = self.folders.borrow().get(&acct).and_then(|f| f.iter().find(|x| x.name == folder).and_then(|x| x.unseen));
                let unseen = unseen.map(|n| n as usize).unwrap_or_else(|| self.listing.borrow().unseen());
                h.set_title(&name);
                let mut sub = email;
                if unseen > 0 {
                    sub = format!("{sub} · {unseen} unread");
                }
                h.set_subtitle(Some(&sub));
            }
            "folders" => {
                h.set_title("Folders");
                h.set_subtitle(Some(" "));
            }
            "compose" => {
                h.set_title("New message");
                h.set_subtitle(Some(" "));
            }
            _ => {
                h.set_title("Accounts");
                h.set_subtitle(Some(" "));
            }
        }
    }

    fn folder_name(&self, acct: &str, folder: &str) -> String {
        self.folders
            .borrow()
            .get(acct)
            .and_then(|f| f.iter().find(|x| x.name == folder).map(|x| x.display.clone()))
            .unwrap_or_else(|| if folder.eq_ignore_ascii_case("INBOX") { "Inbox".into() } else { titan_mail::imap::decode_mutf7(folder) })
    }

    // ---- the workers ----

    fn worker(&self, id: &str) -> Option<mpsc::Sender<Job>> {
        if let Some(w) = self.workers.borrow().get(id) {
            return Some(w.clone());
        }
        let a = self.accounts.borrow().get(id).cloned()?;
        let w = sync::spawn(a, Creds::Config(self.dir.clone()), self.cache.clone(), self.tx.clone());
        self.workers.borrow_mut().insert(id.to_string(), w.clone());
        Some(w)
    }

    fn job(self: &Rc<Self>, id: &str, job: Job) {
        let Some(w) = self.worker(id) else { return };
        if w.send(job.clone()).is_err() {
            // the thread ended: a new one
            self.workers.borrow_mut().remove(id);
            match self.worker(id) {
                Some(w) if w.send(job).is_ok() => {}
                _ => return,
            }
        }
        self.watch();
    }

    /// a worker has a job: its answer is read on the main thread
    fn watch(self: &Rc<Self>) {
        self.waiting.set(self.waiting.get() + 1);
        if self.polling.replace(true) {
            return;
        }
        let w = Rc::downgrade(self);
        glib::timeout_add_local(Duration::from_millis(80), move || {
            let Some(m) = w.upgrade() else { return glib::ControlFlow::Break };
            while let Ok(r) = m.rx.try_recv() {
                m.waiting.set(m.waiting.get().saturating_sub(1));
                m.took(r);
            }
            if m.waiting.get() == 0 {
                m.polling.set(false);
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
    }

    fn refresh_all(self: &Rc<Self>) {
        let ids: Vec<String> = self.accounts.borrow().accounts.iter().map(|a| a.id.clone()).collect();
        let (cur, folder) = self.cur.borrow().clone();
        for id in &ids {
            self.job(id, Job::Folders);
            if *id == cur {
                self.job(id, Job::Refresh(folder.clone()));
            } else {
                // the others' inboxes, so their counts are right
                self.job(id, Job::Refresh("INBOX".into()));
            }
        }
        if !ids.is_empty() {
            self.refreshing.set(true);
            self.show_status();
        }
    }

    fn took(self: &Rc<Self>, r: Reply) {
        let (cur, folder) = self.cur.borrow().clone();
        let mine = r.account == cur;
        match (r.job, r.result) {
            (Job::Folders, Ok(Done::Folders(f))) => {
                self.folders.borrow_mut().insert(r.account.clone(), f);
                if self.page() == "folders" {
                    self.fill_folders();
                }
                self.show_title();
            }
            (_, Ok(Done::Listed(name, c))) => {
                self.errors.borrow_mut().remove(&r.account);
                // the folder's unread count stays STATUS's: the copy knows only the newest pages
                if let Some(f) = self.folders.borrow_mut().get_mut(&r.account).and_then(|v| v.iter_mut().find(|x| x.name == name)) {
                    f.total = Some(c.exists);
                }
                if mine && name == folder {
                    self.refreshing.set(false);
                    *self.listing.borrow_mut() = c;
                    self.fill_list();
                }
                self.show_title();
                self.show_status();
            }
            (Job::Open { folder: f, key }, result) => {
                let open = self.open.borrow().clone();
                if open.as_ref() != Some(&(r.account.clone(), f.clone(), key.clone())) {
                    return;
                }
                match result {
                    Ok(Done::Opened { raw, .. }) => self.show_message(&raw),
                    Err(e) => {
                        self.m_note.set_text(&format!("Couldn't open it. {e}"));
                        self.m_note.set_visible(true);
                    }
                    _ => {}
                }
            }
            (Job::Send { .. }, result) => {
                self.sending.set(false);
                self.c_send.set_sensitive(true);
                match result {
                    Ok(Done::Sent(kept)) => {
                        let answered = self.c_thread.borrow().2.clone();
                        if let Some((a, f, k)) = answered {
                            if (a.clone(), f.clone()) == *self.cur.borrow()
                                && let Some(m) = self.listing.borrow_mut().find_mut(&k)
                            {
                                m.answered = true;
                            }
                            self.fill_list();
                            self.job(&a, Job::Flag { folder: f, key: k, flag: "\\Answered", on: true });
                        }
                        self.clear_compose();
                        let note = match kept {
                            Ok(()) => "Sent.".to_string(),
                            Err(e) => format!("Sent, but no copy was kept in Sent ({e})."),
                        };
                        self.list_status.set_text(&note);
                        self.list_status.set_visible(true);
                        self.go("list");
                        let w = Rc::downgrade(self);
                        glib::timeout_add_seconds_local_once(4, move || {
                            if let Some(m) = w.upgrade() {
                                m.show_status();
                            }
                        });
                    }
                    Err(e) => {
                        self.c_status.set_text(&format!("Not sent. {e}"));
                        self.c_status.add_css_class("err");
                        self.c_status.set_visible(true);
                    }
                    _ => {}
                }
            }
            (job, Err(e)) => {
                if mine && matches!(&job, Job::Refresh(f) | Job::Older(f) if *f == folder) {
                    self.refreshing.set(false);
                }
                eprintln!("titan-mail: {}: {job:?}: {e}", r.account);
                let text = match &e {
                    Error::Auth(_) => format!("{e}. Check the account (Accounts)."),
                    _ => e.to_string(),
                };
                self.errors.borrow_mut().insert(r.account.clone(), text);
                self.show_status();
            }
            _ => {}
        }
    }

    fn show_status(&self) {
        let (cur, _) = self.cur.borrow().clone();
        let err = self.errors.borrow().get(&cur).cloned();
        let text = if let Some(e) = err {
            e
        } else if self.refreshing.get() {
            "Updating…".to_string()
        } else {
            let at = self.listing.borrow().updated;
            if at > 0 { format!("Updated {}", when_text(at)) } else { String::new() }
        };
        self.list_status.set_text(&text);
        self.list_status.set_visible(!text.is_empty());
        if self.errors.borrow().contains_key(&cur) {
            self.list_status.add_css_class("err");
        } else {
            self.list_status.remove_css_class("err");
        }
    }

    // ---- the list ----

    fn show_folder(self: &Rc<Self>, acct: &str, folder: &str) {
        *self.cur.borrow_mut() = (acct.to_string(), folder.to_string());
        *self.listing.borrow_mut() = self.cache.folder(acct, folder);
        self.shown.set(SHOW);
        self.fill_list();
        self.show_status();
        self.show_title();
    }

    fn fill_list(&self) {
        clear_list(&self.list);
        let l = self.listing.borrow();
        let n = l.messages.len().min(self.shown.get());
        let rows: Vec<Summary> = l.messages[..n].to_vec();
        for s in &rows {
            let r = gtk::Box::new(gtk::Orientation::Vertical, 2);
            r.set_margin_top(6);
            r.set_margin_bottom(6);
            let top = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            if !s.seen {
                top.append(&label("●", &["dot"], 0.0));
            }
            let from = if s.from.is_empty() { "(no sender)" } else { &s.from };
            let f = cut(from, &["from"]);
            if !s.seen {
                f.add_css_class("unread");
            }
            top.append(&f);
            let mut when = when_text(s.date);
            if s.attach {
                when = format!("📎 {when}");
            }
            top.append(&label(&when, &["when"], 1.0));
            r.append(&top);
            let mut subj = if s.subject.is_empty() { "(no subject)".to_string() } else { s.subject.clone() };
            if s.answered {
                subj = format!("↩ {subj}");
            }
            r.append(&cut(&subj, &["subj"]));
            self.list.append(&r);
        }
        self.list_empty.set_visible(rows.is_empty());
        self.list_empty.set_text(if l.updated == 0 && rows.is_empty() { "Nothing here yet" } else { "No messages" });
        self.older.set_visible(!rows.is_empty() && (l.messages.len() > n || (l.messages.len() as u32) < l.exists));
        *self.rows.borrow_mut() = rows;
    }

    /// more rows: those here not shown yet, else older ones from the server
    fn more(self: &Rc<Self>) {
        let have = self.listing.borrow().messages.len();
        if have > self.shown.get() {
            self.shown.set(self.shown.get() + SHOW);
            self.fill_list();
            return;
        }
        self.shown.set(self.shown.get() + sync::PAGE as usize);
        let (a, f) = self.cur.borrow().clone();
        self.refreshing.set(true);
        self.show_status();
        self.job(&a, Job::Older(f));
    }

    // ---- the reader ----

    fn open_row(self: &Rc<Self>, i: usize) {
        let Some(s) = self.rows.borrow().get(i).cloned() else { return };
        let (a, f) = self.cur.borrow().clone();
        *self.open.borrow_mut() = Some((a.clone(), f.clone(), s.key.clone()));
        *self.detail.borrow_mut() = None;
        self.m_subject.set_text(if s.subject.is_empty() { "(no subject)" } else { &s.subject });
        self.m_from.set_text(&format!("From {} <{}>", s.from, s.from_addr));
        self.m_to.set_text(&format!("To {}", s.to));
        self.m_to.set_visible(!s.to.is_empty());
        self.m_date.set_text(&mime::date_text(s.date));
        self.m_attach.set_visible(false);
        self.m_body.set_text("");
        self.reader_form(false);
        self.m_note.set_text("Loading…");
        self.m_note.set_visible(true);
        self.m_unread.set_visible(false);
        match self.cache.body(&a, &f, &s.key) {
            Some(raw) => self.show_message(&raw),
            None => self.job(&a, Job::Open { folder: f.clone(), key: s.key.clone() }),
        }
        if !s.seen {
            self.set_seen(&a, &f, &s.key, true);
        }
        self.go("message");
    }

    fn set_seen(self: &Rc<Self>, a: &str, f: &str, key: &str, on: bool) {
        if let Some(m) = self.listing.borrow_mut().find_mut(key) {
            m.seen = on;
        }
        if let Some(x) = self.folders.borrow_mut().get_mut(a).and_then(|v| v.iter_mut().find(|x| x.name == f))
            && let Some(u) = x.unseen.as_mut()
        {
            *u = if on { u.saturating_sub(1) } else { *u + 1 };
        }
        self.job(a, Job::Flag { folder: f.to_string(), key: key.to_string(), flag: "\\Seen", on });
        self.fill_list();
        self.show_title();
    }

    fn show_message(self: &Rc<Self>, raw: &[u8]) {
        let d = mime::detail(raw);
        self.m_subject.set_text(if d.subject.is_empty() { "(no subject)" } else { &d.subject });
        self.m_from.set_text(&format!("From {}", d.from.full()));
        let to: Vec<String> = d.to.iter().map(Person::full).collect();
        let cc: Vec<String> = d.cc.iter().map(Person::full).collect();
        let mut t = format!("To {}", to.join(", "));
        if !cc.is_empty() {
            t = format!("{t}\nCc {}", cc.join(", "));
        }
        self.m_to.set_text(&t);
        self.m_to.set_visible(!to.is_empty() || !cc.is_empty());
        self.m_date.set_text(&mime::date_text(d.date));
        if d.attachments.is_empty() {
            self.m_attach.set_visible(false);
        } else {
            let names: Vec<String> = d.attachments.iter().map(|(n, s)| format!("{n} ({})", size_text(*s))).collect();
            self.m_attach.set_text(&format!("📎 {}", names.join(", ")));
            self.m_attach.set_visible(true);
        }
        let mut text = d.text.clone();
        if text.len() > MAX_TEXT {
            let mut cut = MAX_TEXT;
            while !text.is_char_boundary(cut) {
                cut -= 1;
            }
            let more = text.len() - cut;
            text.truncate(cut);
            text.push_str(&format!("\n\n… ({more} more characters not shown)"));
        }
        if text.is_empty() {
            text = "(no text)".into();
        }
        self.m_body.set_text(&text);
        self.m_note.set_visible(false);
        self.m_unread.set_visible(true);
        let html = d.html.is_some();
        // HTML: the header made short, so the page gets the height (720 px share it with the
        // app's bar, the header, the buttons): the subject, then who from and when on one line
        let from_when = format!("From {} · {}", d.from.short(), mime::date_text(d.date));
        *self.detail.borrow_mut() = Some(d);
        self.reader_form(html);
        if html {
            self.m_from.set_text(&from_when);
            self.m_to.set_visible(false);
            self.m_date.set_visible(false);
            self.show_html(false);
        }
    }

    /// the reader as text, or as the header over the web view (its header and Mark unread go to
    /// the form shown)
    fn reader_form(&self, html: bool) {
        let to = if html { &self.m_html_page } else { &self.m_page };
        if self.m_head.parent().as_ref() != Some(to.upcast_ref()) {
            self.m_head.unparent();
            to.prepend(&self.m_head);
            self.m_unread.unparent();
            if html {
                self.m_html_bar.append(&self.m_unread);
            } else {
                to.append(&self.m_unread);
            }
        }
        self.m_date.set_visible(true);
        // side by side with Load images there, under the text here
        self.m_unread.set_margin_top(if html { 0 } else { 12 });
        // the subject on at most two lines over a web view
        self.m_subject.set_lines(if html { 2 } else { -1 });
        self.m_subject.set_ellipsize(if html { pango::EllipsizeMode::End } else { pango::EllipsizeMode::None });
        if !html && let Some(v) = self.m_html.borrow().as_ref() {
            v.clear();
        }
        self.m_forms.set_visible_child_name(if html { "html" } else { "text" });
    }

    /// the open message's HTML in the web view; `remote`: with the network's images
    fn show_html(self: &Rc<Self>, remote: bool) {
        let Some(d) = self.detail.borrow().clone() else { return };
        let Some(h) = d.html.as_deref() else { return };
        if self.m_html.borrow().is_none() {
            let w = Rc::downgrade(self);
            let w2 = w.clone();
            let v = html::HtmlView::new(
                move |addr| {
                    if let Some(m) = w.upgrade() {
                        let acct = m.cur.borrow().0.clone();
                        let o = Outgoing { to: vec![Person::new("", addr)], ..Default::default() };
                        m.compose_with(o, &acct, None);
                    }
                },
                // the Web app takes a second or two to come up: said at once
                move || {
                    let Some(m) = w2.upgrade() else { return };
                    m.m_note.set_text("Opening in Web…");
                    m.m_note.set_visible(true);
                    let w3 = Rc::downgrade(&m);
                    glib::timeout_add_local_once(Duration::from_secs(4), move || {
                        if let Some(m) = w3.upgrade()
                            && m.m_note.text() == "Opening in Web…"
                        {
                            m.m_note.set_visible(false);
                        }
                    });
                },
            );
            // under the header and its buttons
            self.m_html_page.insert_child_after(&v.view, Some(&self.m_html_bar));
            *self.m_html.borrow_mut() = Some(v);
        }
        self.m_remote.set_visible(!remote && html::has_remote(h));
        if let Some(v) = self.m_html.borrow().as_ref() {
            v.show(h, &d.inline, remote);
        }
    }

    fn mark_unread(self: &Rc<Self>) {
        let Some((a, f, k)) = self.open.borrow().clone() else { return };
        self.set_seen(&a, &f, &k, false);
        self.go("list");
    }

    fn trash_of(&self, acct: &str) -> Option<String> {
        self.folders.borrow().get(acct)?.iter().find(|f| f.special == Some(Special::Trash)).map(|f| f.name.clone())
    }

    fn delete_open(self: &Rc<Self>) {
        let Some((a, f, k)) = self.open.borrow().clone() else { return };
        let pop = self.accounts.borrow().get(&a).is_some_and(Account::is_pop);
        let trash = self.trash_of(&a).filter(|t| *t != f && !pop);
        let w = Rc::downgrade(self);
        let done = move |job: Job| {
            let Some(m) = w.upgrade() else { return };
            {
                let mut l = m.listing.borrow_mut();
                let before = l.messages.len();
                l.messages.retain(|x| x.key != k);
                if l.messages.len() < before {
                    l.exists = l.exists.saturating_sub(1);
                }
            }
            m.fill_list();
            m.job(&a, job);
            m.go("list");
        };
        match trash {
            Some(t) => done(Job::Move { folder: f.clone(), key: self.open.borrow().as_ref().unwrap().2.clone(), to: t }),
            None => {
                let key = self.open.borrow().as_ref().unwrap().2.clone();
                let detail = if pop { "It's deleted from the server too." } else { "It can't be brought back." };
                self.win.confirm("Delete this message for good?", detail, "Delete", true, move || done(Job::Delete { folder: f.clone(), key: key.clone() }));
            }
        }
    }

    // ---- writing ----

    fn fill_from(&self) {
        let accts = self.accounts.borrow();
        let n = accts.accounts.len();
        if n == 0 {
            self.c_from.set_label(Some("No account"));
            self.c_send.set_sensitive(false);
            return;
        }
        self.c_send.set_sensitive(!self.sending.get());
        let i = self.c_from_i.get().min(n - 1);
        self.c_from_i.set(i);
        self.c_from.set_label(Some(&accts.accounts[i].me().full()));
    }

    fn compose_with(self: &Rc<Self>, o: Outgoing, acct: &str, answered: Option<(String, String, String)>) {
        let i = self.accounts.borrow().accounts.iter().position(|a| a.id == acct).unwrap_or(0);
        self.c_from_i.set(i);
        let people = |v: &[Person]| v.iter().map(Person::full).collect::<Vec<_>>().join(", ");
        self.c_to.set_text(&people(&o.to));
        self.c_cc.set_text(&people(&o.cc));
        self.c_subject.set_text(&o.subject);
        *self.c_thread.borrow_mut() = (o.in_reply_to, o.references, answered);
        self.c_status.set_visible(false);
        // the text goes in once the page has slid in: a text view filled while its page has
        // never been shown measures itself after the page's layout, and GTK 4.8 then leaves
        // the whole page unallocated (blank) until something else changes
        self.c_body.buffer().set_text("");
        self.go("compose");
        let to_body = !o.to.is_empty();
        let body = o.body;
        let w = Rc::downgrade(self);
        glib::timeout_add_local_once(Duration::from_millis(self.stack.transition_duration() as u64 + 50), move || {
            if let Some(m) = w.upgrade()
                && m.page() == "compose"
            {
                // the cursor at the top, over the quote, or in To for a forward
                let b = m.c_body.buffer();
                b.set_text(&body);
                b.place_cursor(&b.start_iter());
                if to_body {
                    m.c_body.grab_focus();
                } else {
                    m.c_to.grab_focus();
                }
            }
        });
    }

    fn new_message(self: &Rc<Self>) {
        let has_draft = !self.c_to.text().is_empty() || !self.c_subject.text().is_empty() || self.c_body.buffer().char_count() > 0;
        if !has_draft {
            let acct = self.cur.borrow().0.clone();
            *self.c_thread.borrow_mut() = (String::new(), Vec::new(), None);
            let i = self.accounts.borrow().accounts.iter().position(|a| a.id == acct).unwrap_or(0);
            self.c_from_i.set(i);
        }
        self.go("compose");
        self.c_to.grab_focus();
    }

    /// reply (Some(all)) or forward (None) the message open
    fn answer(self: &Rc<Self>, all: Option<bool>) {
        let Some(d) = self.detail.borrow().clone() else { return };
        let Some((a, f, k)) = self.open.borrow().clone() else { return };
        let me = self.accounts.borrow().get(&a).map(Account::me).unwrap_or_default();
        match all {
            Some(all) => self.compose_with(mime::reply(&d, &me, all), &a, Some((a.clone(), f, k))),
            None => self.compose_with(mime::forward(&d, &me), &a, None),
        }
    }

    fn clear_compose(&self) {
        self.c_to.set_text("");
        self.c_cc.set_text("");
        self.c_subject.set_text("");
        self.c_body.buffer().set_text("");
        *self.c_thread.borrow_mut() = (String::new(), Vec::new(), None);
        self.c_status.set_visible(false);
    }

    fn discard(self: &Rc<Self>) {
        let empty = self.c_to.text().is_empty() && self.c_subject.text().is_empty() && self.c_body.buffer().char_count() == 0;
        if empty {
            self.go("list");
            return;
        }
        let w = Rc::downgrade(self);
        self.win.confirm("Discard this message?", "", "Discard", true, move || {
            if let Some(m) = w.upgrade() {
                m.clear_compose();
                m.go("list");
            }
        });
    }

    fn compose_error(&self, text: &str) {
        self.c_status.set_text(text);
        self.c_status.add_css_class("err");
        self.c_status.set_visible(true);
    }

    fn send(self: &Rc<Self>) {
        if self.sending.get() {
            return;
        }
        let Some(acct) = self.accounts.borrow().accounts.get(self.c_from_i.get()).cloned() else {
            self.compose_error("Add an account first (Accounts).");
            return;
        };
        let to = match mime::parse_people(&self.c_to.text()) {
            Ok(v) => v,
            Err(bad) => return self.compose_error(&format!("Not an address: {bad}")),
        };
        let cc = match mime::parse_people(&self.c_cc.text()) {
            Ok(v) => v,
            Err(bad) => return self.compose_error(&format!("Not an address: {bad}")),
        };
        if to.is_empty() && cc.is_empty() {
            return self.compose_error("Who to? Fill in To.");
        }
        let b = self.c_body.buffer();
        let (irt, refs, _) = self.c_thread.borrow().clone();
        let o = Outgoing {
            from: acct.me(),
            to,
            cc,
            bcc: Vec::new(),
            subject: self.c_subject.text().to_string(),
            body: b.text(&b.start_iter(), &b.end_iter(), false).to_string(),
            in_reply_to: irt,
            references: refs,
        };
        let raw = mime::build_now(&o);
        self.sending.set(true);
        self.c_send.set_sensitive(false);
        self.c_status.remove_css_class("err");
        self.c_status.set_text("Sending…");
        self.c_status.set_visible(true);
        self.job(&acct.id, Job::Send { raw, from: acct.email.clone(), rcpts: o.recipients() });
    }

    // ---- folders ----

    fn fill_folders(self: &Rc<Self>) {
        clear(&self.folders_box);
        let accts = self.accounts.borrow().accounts.clone();
        if accts.is_empty() {
            let l = wrapped("No accounts yet.", &["empty"]);
            l.set_margin_start(8);
            self.folders_box.append(&l);
            return;
        }
        for a in &accts {
            let s = frame::section(&format!("{} · {}", a.title(), a.kind.label()));
            s.set_margin_start(8);
            s.set_margin_top(6);
            self.folders_box.append(&s);
            let (p, inner) = water::panel((4, 0, 4, 0), 0);
            let lb = new_list();
            let fs: Vec<Folder> = self.folders.borrow().get(&a.id).cloned().unwrap_or_default().into_iter().filter(|f| !f.noselect).collect();
            let fs = if fs.is_empty() {
                vec![Folder { name: "INBOX".into(), display: "Inbox".into(), special: Some(Special::Inbox), noselect: false, total: None, unseen: None }]
            } else {
                fs
            };
            let cur = self.cur.borrow().clone();
            for f in &fs {
                let r = gtk::Box::new(gtk::Orientation::Horizontal, 10);
                let n = cut(&f.display, &["fname"]);
                if cur == (a.id.clone(), f.name.clone()) {
                    n.add_css_class("unread");
                }
                r.append(&n);
                if let Some(u) = f.unseen.filter(|u| *u > 0) {
                    r.append(&label(&u.to_string(), &["fcount"], 1.0));
                }
                lb.append(&r);
            }
            let id = a.id.clone();
            lb.connect_row_activated(weak!(self, m, |_, row| {
                if let Some(f) = fs.get(row.index().max(0) as usize) {
                    m.show_folder(&id, &f.name);
                    m.go("list");
                    m.refreshing.set(true);
                    m.show_status();
                    m.job(&id, Job::Refresh(f.name.clone()));
                }
            }));
            inner.append(&lb);
            self.folders_box.append(&p);
        }
    }

    // ---- accounts ----

    fn fill_accounts(&self) {
        clear_list(&self.acct_list);
        let accts = self.accounts.borrow().accounts.clone();
        for a in &accts {
            let r = gtk::Box::new(gtk::Orientation::Vertical, 2);
            r.set_margin_top(8);
            r.set_margin_bottom(8);
            r.append(&cut(&a.title(), &["acct"]));
            let mut hint = format!("{} · {}", a.kind.label(), a.incoming.host);
            if a.kind == Kind::Google && google::Token::load(&self.dir, &a.id).is_none() {
                hint = "Google · not signed in".into();
            }
            if let Some(e) = self.errors.borrow().get(&a.id) {
                hint = format!("{hint} · {e}");
            }
            let h = cut(&hint, &["note"]);
            r.append(&h);
            self.acct_list.append(&r);
        }
        self.acct_empty.set_visible(accts.is_empty());
    }

    /// the Accounts app: (arguments: --add, --edit ID); this app reads the accounts again when
    /// it's next in front
    fn open_accounts(&self, args: &[&str]) {
        let bin = std::env::var("TITAN_ACCOUNTS_APP").unwrap_or_else(|_| "/usr/local/bin/titan-accounts".into());
        let mut cmd = vec![bin.as_str()];
        cmd.extend_from_slice(args);
        spawn_detached(&cmd);
    }

    /// the accounts as the Accounts app left them (when they changed): workers for changed or
    /// removed accounts stop, new ones start when needed
    fn reload_accounts(self: &Rc<Self>) {
        let stamp = Accounts::stamp(&self.dir);
        if stamp == self.stamp.get() {
            return;
        }
        self.stamp.set(stamp);
        let new = mail_accounts(&self.dir);
        let old = std::mem::replace(&mut *self.accounts.borrow_mut(), new.clone());
        for a in &old.accounts {
            if new.get(&a.id) != Some(a) {
                self.workers.borrow_mut().remove(&a.id);
                self.errors.borrow_mut().remove(&a.id);
            }
        }
        self.folders.borrow_mut().retain(|id, _| new.get(id).is_some());
        for a in &new.accounts {
            if !self.folders.borrow().contains_key(&a.id) {
                self.folders.borrow_mut().insert(a.id.clone(), self.cache.folders(&a.id));
            }
        }
        let cur = self.cur.borrow().0.clone();
        if new.get(&cur).is_none() {
            match new.accounts.first().map(|a| a.id.clone()) {
                Some(f) => self.show_folder(&f, "INBOX"),
                None => {
                    *self.cur.borrow_mut() = (String::new(), "INBOX".into());
                    *self.listing.borrow_mut() = FolderCache::default();
                    self.fill_list();
                }
            }
        }
        self.c_from_i.set(0);
        self.fill_from();
        let p = self.page();
        if p == "accounts" || p == "folders" {
            self.go(&p);
        }
        if new.accounts.iter().any(|a| old.get(&a.id) != Some(a)) {
            self.refresh_all();
        }
    }
}

/// No capabilities: the session's services give their children CAP_WAKE_ALARM as an ambient
/// capability, and WebKit's sandbox (bubblewrap) refuses to start with any ("Unexpected
/// capabilities but not setuid"), so the HTML view's page process never came up and Mail
/// aborted (2026-11-28). Mail needs none: the ambient set cleared (what its children would get)
/// and its own sets emptied.
fn drop_capabilities() {
    #[repr(C)]
    struct Header {
        version: u32,
        pid: i32,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Data {
        effective: u32,
        permitted: u32,
        inheritable: u32,
    }
    let h = Header { version: 0x2008_0522, pid: 0 }; // _LINUX_CAPABILITY_VERSION_3
    let d = [Data { effective: 0, permitted: 0, inheritable: 0 }; 2];
    unsafe {
        libc::prctl(libc::PR_CAP_AMBIENT, libc::PR_CAP_AMBIENT_CLEAR_ALL as libc::c_ulong, 0, 0, 0);
        libc::syscall(libc::SYS_capset, &h as *const Header, d.as_ptr());
    }
}

fn main() -> glib::ExitCode {
    drop_capabilities();
    // WebKit on Panfrost without AFBC, as the Web app runs it (its launcher, titan-webkit); set
    // before any thread starts
    if std::env::var_os("PAN_MESA_DEBUG").is_none() {
        unsafe { std::env::set_var("PAN_MESA_DEBUG", "noafbc") };
    }
    app::run("org.titanpocket.mail", Some("titan-mail"), |a| {
        let m = Mail::new(a);
        let win = m.win.clone();
        // the window keeps the app (its callbacks hold weak references)
        win.connect_close_request(move |_| {
            m.workers.borrow_mut().clear();
            glib::Propagation::Proceed
        });
        win
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texts() {
        assert_eq!(size_text(900), "900 B");
        assert_eq!(size_text(1500), "2 KB");
        assert_eq!(size_text(3 * 1048576), "3.0 MB");
        assert_eq!(section_of("accounts"), 3);
        assert_eq!(section_of("message"), 0);
        assert_eq!(when_text(0), "");
    }
}
