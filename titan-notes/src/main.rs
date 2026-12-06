//! titan-notes: notes for the Titan Pocket (GTK 4, titan-ui).
//!
//! - The list: the chosen source's notes, newest change first (the title, a line of what
//!   follows, when), a search over their text, and the source: the notes kept only on the phone,
//!   or an account's. A tap on the source button goes to the next one.
//! - A tap on a note (or New) opens it to write; the first line is its title. It's saved on the
//!   phone as it's typed; Done (or Back) closes it, and an empty note goes away.
//! - Delete, after asking.
//!
//! The accounts are the Accounts app's (Settings): those with Notes turned on, each with where
//! it keeps them, an IMAP folder ("Notes", as Apple's Notes and other mail apps keep them) or
//! CalDAV journal entries. An account's notes sync when the app opens, after a note is closed,
//! every 5 minutes while the app is in front, and on Refresh; each account on its own thread.
//! What's on the phone shows at once and works offline; a note changed both here and elsewhere
//! is kept twice (the phone's copy marked "(conflict)").
//!
//! Keys (when not typing): N new, R refresh, S next source, / search, 1-9 open the list's first
//! nine, Esc back (in a note: close it).
//!
//! TITAN_NOTES_DIR moves the notes (default ~/.local/share/titan-notes), TITAN_ACCOUNTS_DIR the
//! accounts, TITAN_ACCOUNTS_APP names the Accounts app.

use gtk::{glib, pango, prelude::*};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    path::PathBuf,
    rc::Rc,
    sync::mpsc,
    time::Duration,
};
use titan_account::account::{self, Account, Accounts, Service};
use titan_notes::{
    note::{self, Book, Note, PHONE},
    worker::{self, Done, Job},
};
use titan_ui::{
    app, assets,
    frame::{self, AppWindow},
    glass::GlassButton,
    theme, water,
};

const CSS: &str = "
.ntitle { font-size: 20px; font-weight: bold; }
.nsnip { font-size: 16px; color: rgba(255, 255, 255, 0.78); }
.nwhen { font-size: 14px; color: rgba(255, 255, 255, 0.62); }
.status { font-size: 15px; color: rgba(255, 255, 255, 0.78); }
.empty { font-size: 18px; color: rgba(255, 255, 255, 0.78); }
.ntext { font-size: 20px; }
.ninfo { font-size: 14px; color: rgba(255, 255, 255, 0.62); }
";

const SYNC_EVERY_S: u32 = 300;
const SAVE_AFTER_MS: u64 = 800;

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

fn label(text: &str, css: &[&str], xalign: f32) -> gtk::Label {
    theme::label(text, css, xalign)
}

fn wrapped(text: &str, css: &[&str]) -> gtk::Label {
    let l = label(text, css, 0.0);
    l.set_wrap(true);
    l.set_wrap_mode(pango::WrapMode::WordChar);
    l
}

fn button(text: &str, height: i32) -> GlassButton {
    GlassButton::new(Some(text)).with_height(height).with_text_size(19)
}

fn when_text(ts: i64) -> String {
    let Ok(t) = jiff::Timestamp::from_second(ts) else { return String::new() };
    let z = t.to_zoned(jiff::tz::TimeZone::system());
    let today = jiff::Zoned::now().date();
    if z.date() == today {
        z.strftime("%H:%M").to_string()
    } else if z.year() == today.year() {
        z.strftime("%-d %b").to_string()
    } else {
        z.strftime("%-d %b %Y").to_string()
    }
}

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
    if let Ok(mut ch) = c.spawn() {
        std::thread::spawn(move || ch.wait());
    }
}

/// the notes kept only on the phone, or an account's
#[derive(Clone)]
struct Source {
    id: String,
    title: String,
    acct: Option<Account>,
}

fn sources(dir: &std::path::Path) -> Vec<Source> {
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/root".into()));
    let all = Accounts::load_or_import(dir, &home.join(".config"));
    let mut v = vec![Source { id: PHONE.into(), title: "On this phone".into(), acct: None }];
    for a in all.using(Service::Notes) {
        v.push(Source { id: a.id.clone(), title: a.title(), acct: Some(a) });
    }
    v
}

struct Notes {
    win: AppWindow,
    stack: gtk::Stack,
    data: PathBuf,
    cfg: PathBuf,
    sources: RefCell<Vec<Source>>,
    cur: Cell<usize>,
    books: RefCell<HashMap<String, Book>>,
    workers: RefCell<HashMap<String, mpsc::Sender<Job>>>,
    tx: mpsc::Sender<Done>,
    rx: mpsc::Receiver<Done>,
    syncing: RefCell<HashSet<String>>,
    status: RefCell<HashMap<String, String>>,
    stamp: Cell<Option<std::time::SystemTime>>,
    polling: Cell<bool>,
    /// the note open, and its source
    open: RefCell<Option<(String, String)>>,
    quiet: Cell<bool>,
    save_due: Cell<bool>,
    rows: RefCell<Vec<String>>,
    // the list
    src_btn: GlassButton,
    search: gtk::SearchEntry,
    list_status: gtk::Label,
    list: gtk::ListBox,
    empty: gtk::Label,
    accounts_note: gtk::Box,
    // a note
    text: gtk::TextView,
    info: gtk::Label,
    delete: GlassButton,
    done: GlassButton,
}

impl Notes {
    fn new(application: &gtk::Application) -> Rc<Notes> {
        let win = AppWindow::new(application, "Notes", Some(" "), None);
        theme::add_css(&WidgetExt::display(&win), CSS);
        let new_btn = frame::round_button("plus", 46.0, Some("New note (N)"));
        let refresh = frame::round_button("refresh", 46.0, Some("Refresh (R)"));
        win.header().add_action(&new_btn);
        win.header().add_action(&refresh);

        // the list
        let lpage = gtk::Box::new(gtk::Orientation::Vertical, 10);
        lpage.set_margin_bottom(16);
        let src_btn = button("", 58);
        lpage.append(&src_btn);
        let search = gtk::SearchEntry::new();
        search.set_placeholder_text(Some("Search notes"));
        search.add_css_class("field");
        lpage.append(&search);
        let list_status = wrapped("", &["status"]);
        list_status.set_margin_start(8);
        lpage.append(&list_status);
        let (p, inner) = water::panel((4, 0, 4, 0), 0);
        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::None);
        list.set_activate_on_single_click(true);
        let empty = wrapped("No notes yet. New makes one.", &["empty"]);
        empty.set_margin_start(16);
        empty.set_margin_end(16);
        empty.set_margin_top(16);
        empty.set_margin_bottom(16);
        inner.append(&list);
        inner.append(&empty);
        lpage.append(&p);
        let accounts_note = gtk::Box::new(gtk::Orientation::Vertical, 8);
        let n = wrapped(
            "To keep notes with an account (a mail folder, as other mail apps do, or CalDAV), turn Notes on for it in Settings, Accounts.",
            &["status"],
        );
        n.set_margin_start(8);
        accounts_note.append(&n);
        let acct_btn = button("Accounts", 58);
        accounts_note.append(&acct_btn);
        lpage.append(&accounts_note);
        let list_page = frame::scroll(&lpage, water::ACCENT);

        // a note
        let epage = gtk::Box::new(gtk::Orientation::Vertical, 8);
        epage.set_margin_bottom(12);
        let text = gtk::TextView::new();
        text.add_css_class("ntext");
        text.set_wrap_mode(gtk::WrapMode::WordChar);
        text.set_top_margin(10);
        text.set_bottom_margin(10);
        text.set_left_margin(10);
        text.set_right_margin(10);
        text.set_vexpand(true);
        let (tp, tinner) = water::panel((4, 4, 4, 4), 0);
        tp.set_vexpand(true);
        tinner.set_vexpand(true);
        tinner.append(&text);
        epage.append(&frame::scroll(&tp, water::ACCENT));
        let info = label("", &["ninfo"], 0.0);
        info.set_margin_start(8);
        epage.append(&info);
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        let delete = button("Delete", 62).with_icon(assets::icon("trash")).with_kind("destructive");
        let done = button("Done", 62).with_icon(assets::icon("check")).with_kind("suggested");
        done.set_hexpand(true);
        row.append(&delete);
        row.append(&done);
        epage.append(&row);

        let stack = gtk::Stack::new();
        stack.set_transition_type(gtk::StackTransitionType::SlideLeftRight);
        stack.set_vexpand(true);
        stack.add_named(&list_page, Some("list"));
        stack.add_named(&epage, Some("note"));
        win.body().append(&stack);

        let cfg = account::config_dir();
        let (tx, rx) = mpsc::channel();
        let n = Rc::new(Notes {
            win,
            stack,
            data: note::data_dir(),
            sources: RefCell::new(sources(&cfg)),
            stamp: Cell::new(Accounts::stamp(&cfg)),
            cfg,
            cur: Cell::new(0),
            books: RefCell::new(HashMap::new()),
            workers: RefCell::new(HashMap::new()),
            tx,
            rx,
            syncing: RefCell::new(HashSet::new()),
            status: RefCell::new(HashMap::new()),
            polling: Cell::new(false),
            open: RefCell::new(None),
            quiet: Cell::new(false),
            save_due: Cell::new(false),
            rows: RefCell::new(Vec::new()),
            src_btn,
            search,
            list_status,
            list,
            empty,
            accounts_note,
            text,
            info,
            delete,
            done,
        });
        n.wire(&new_btn, &refresh, &acct_btn);
        n.show_list();
        n.sync_all();
        let w = Rc::downgrade(&n);
        glib::timeout_add_seconds_local(SYNC_EVERY_S, move || {
            let Some(n) = w.upgrade() else { return glib::ControlFlow::Break };
            if n.win.is_active() {
                n.sync_all();
            }
            glib::ControlFlow::Continue
        });
        n
    }

    fn wire(self: &Rc<Self>, new_btn: &titan_ui::droplet::Droplet, refresh: &titan_ui::droplet::Droplet, acct_btn: &GlassButton) {
        new_btn.connect_clicked(weak!(self, n, |_| n.new_note()));
        refresh.connect_clicked(weak!(self, n, |_| {
            n.reload_accounts();
            n.sync_all();
        }));
        acct_btn.connect_clicked(weak!(self, n, |_| n.open_accounts()));
        self.src_btn.connect_clicked(weak!(self, n, |_| n.next_source()));
        self.search.connect_search_changed(weak!(self, n, |_| n.show_list()));
        self.list.connect_row_activated(weak!(self, n, |_, row| n.open_row(row.index().max(0) as usize)));
        self.text.buffer().connect_changed(weak!(self, n, |_| n.typed()));
        self.done.connect_clicked(weak!(self, n, |_| n.close_note()));
        self.delete.connect_clicked(weak!(self, n, |_| n.ask_delete()));
        self.win.header().set_on_back(weak!(self, n, | | n.back()));
        self.win.connect_is_active_notify(weak!(self, n, |w| if w.is_active() {
            n.reload_accounts();
        }));
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let w = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, k, _, s| match w.upgrade() {
            Some(n) => n.key(k, s),
            None => glib::Propagation::Proceed,
        });
        self.win.add_controller(keys);
    }

    // ---- sources and their notes ----

    fn source(&self) -> Source {
        self.sources.borrow()[self.cur.get().min(self.sources.borrow().len() - 1)].clone()
    }

    fn book_path(&self, id: &str) -> PathBuf {
        note::book_path(&self.data, id)
    }

    /// a source's notes (read from disk the first time)
    fn with_book<R>(&self, id: &str, f: impl FnOnce(&mut Book) -> R) -> R {
        let mut books = self.books.borrow_mut();
        let b = books.entry(id.to_string()).or_insert_with(|| Book::load(&self.book_path(id)));
        f(b)
    }

    fn save(&self, id: &str) {
        let path = self.book_path(id);
        let res = self.with_book(id, |b| b.save(&path));
        if let Err(e) = res {
            self.status.borrow_mut().insert(id.into(), format!("Couldn't save the notes on the phone: {e}"));
        }
    }

    fn next_source(self: &Rc<Self>) {
        if self.sources.borrow().len() > 1 {
            self.cur.set((self.cur.get() + 1) % self.sources.borrow().len());
            self.show_list();
            self.sync(&self.source().id);
        }
    }

    /// the accounts as the Accounts app left them, when they changed
    fn reload_accounts(self: &Rc<Self>) {
        let stamp = Accounts::stamp(&self.cfg);
        if stamp == self.stamp.get() {
            return;
        }
        self.stamp.set(stamp);
        let cur_id = self.source().id;
        let fresh = sources(&self.cfg);
        // an account changed or gone: its worker goes, a new one starts when needed
        let old: HashMap<String, Option<Account>> = self.sources.borrow().iter().map(|s| (s.id.clone(), s.acct.clone())).collect();
        for s in &fresh {
            if old.get(&s.id).is_some_and(|a| *a != s.acct) {
                self.workers.borrow_mut().remove(&s.id);
            }
        }
        self.workers.borrow_mut().retain(|id, _| fresh.iter().any(|s| &s.id == id));
        self.cur.set(fresh.iter().position(|s| s.id == cur_id).unwrap_or(0));
        *self.sources.borrow_mut() = fresh;
        if self.page() == "list" {
            self.show_list();
        }
        self.sync_all();
    }

    fn open_accounts(&self) {
        let bin = std::env::var("TITAN_ACCOUNTS_APP").unwrap_or_else(|_| "/usr/local/bin/titan-accounts".into());
        spawn_detached(&[bin.as_str()]);
    }

    // ---- the list ----

    fn page(&self) -> String {
        self.stack.visible_child_name().map(|s| s.to_string()).unwrap_or_default()
    }

    fn show_list(self: &Rc<Self>) {
        let src = self.source();
        let many = self.sources.borrow().len() > 1;
        self.src_btn.set_label(Some(&if many { format!("{} (tap to change)", src.title) } else { src.title.clone() }));
        self.accounts_note.set_visible(!many);
        self.win.header().set_subtitle(Some(&src.title));
        let q = self.search.text().to_lowercase();
        while let Some(c) = self.list.first_child() {
            self.list.remove(&c);
        }
        let mut ids = Vec::new();
        self.with_book(&src.id, |b| {
            for n in b.shown() {
                if !q.is_empty() && !n.text.to_lowercase().contains(&q) {
                    continue;
                }
                let row = gtk::Box::new(gtk::Orientation::Vertical, 2);
                row.set_margin_start(14);
                row.set_margin_end(14);
                row.set_margin_top(10);
                row.set_margin_bottom(10);
                let top = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                let t = n.title();
                let title = label(if t.is_empty() { "New note" } else { &t }, &["ntitle"], 0.0);
                title.set_hexpand(true);
                title.set_ellipsize(pango::EllipsizeMode::End);
                top.append(&title);
                let mark = if n.dirty || n.remote.as_ref().is_some_and(|r| r.key.is_empty()) { " \u{2022}" } else { "" };
                top.append(&label(&format!("{}{mark}", when_text(n.modified)), &["nwhen"], 1.0));
                row.append(&top);
                let snip = n.snippet(90);
                if !snip.is_empty() {
                    let s = label(&snip, &["nsnip"], 0.0);
                    s.set_ellipsize(pango::EllipsizeMode::End);
                    row.append(&s);
                }
                self.list.append(&row);
                ids.push(n.id.clone());
            }
        });
        self.empty.set_visible(ids.is_empty());
        self.empty.set_text(if q.is_empty() { "No notes yet. New makes one." } else { "No note has that." });
        *self.rows.borrow_mut() = ids;
        self.show_status();
    }

    fn show_status(&self) {
        let src = self.source();
        let text = if self.syncing.borrow().contains(&src.id) {
            "Syncing\u{2026}".to_string()
        } else {
            self.status.borrow().get(&src.id).cloned().unwrap_or_default()
        };
        self.list_status.set_text(&text);
        self.list_status.set_visible(!text.is_empty());
    }

    fn open_row(self: &Rc<Self>, i: usize) {
        let id = self.rows.borrow().get(i).cloned();
        if let Some(id) = id {
            self.open_note(&self.source().id, &id);
        }
    }

    // ---- a note ----

    fn open_note(self: &Rc<Self>, src: &str, id: &str) {
        let Some(text) = self.with_book(src, |b| b.get(id).map(|n| n.text.clone())) else { return };
        *self.open.borrow_mut() = Some((src.to_string(), id.to_string()));
        self.quiet.set(true);
        self.text.buffer().set_text(&text);
        self.quiet.set(false);
        self.show_info();
        self.stack.set_visible_child_name("note");
        let w = Rc::downgrade(self);
        // the cursor at the end once the page is shown (GTK 4.8 fills a TextView only then)
        glib::timeout_add_local_once(Duration::from_millis(self.stack.transition_duration() as u64 + 50), move || {
            if let Some(n) = w.upgrade() {
                let b = n.text.buffer();
                b.place_cursor(&b.end_iter());
                n.text.grab_focus();
            }
        });
    }

    fn show_info(&self) {
        let Some((src, id)) = self.open.borrow().clone() else { return };
        let title = self.sources.borrow().iter().find(|s| s.id == src).map(|s| s.title.clone()).unwrap_or_default();
        let t = self.with_book(&src, |b| b.get(&id).map(|n| (n.modified, n.dirty)));
        if let Some((m, dirty)) = t {
            let where_ = if src == PHONE { "on this phone".to_string() } else { format!("{title}{}", if dirty { ", not yet synced" } else { "" }) };
            self.info.set_text(&format!("{} \u{b7} {where_}", when_text(m)));
        }
    }

    fn new_note(self: &Rc<Self>) {
        if self.page() == "note" {
            self.close_note();
        }
        let src = self.source().id;
        let n = Note::new("");
        let id = n.id.clone();
        self.with_book(&src, |b| b.notes.push(n));
        self.open_note(&src, &id);
    }

    fn buffer_text(&self) -> String {
        let b = self.text.buffer();
        b.text(&b.start_iter(), &b.end_iter(), false).to_string()
    }

    /// a change to the open note: kept at once, written to disk a moment after typing stops
    fn typed(self: &Rc<Self>) {
        if self.quiet.get() {
            return;
        }
        let Some((src, id)) = self.open.borrow().clone() else { return };
        let text = self.buffer_text();
        self.with_book(&src, |b| {
            if let Some(n) = b.get_mut(&id) {
                n.edit(&text);
            }
        });
        if !self.save_due.replace(true) {
            let w = Rc::downgrade(self);
            glib::timeout_add_local_once(Duration::from_millis(SAVE_AFTER_MS), move || {
                if let Some(n) = w.upgrade() {
                    n.save_due.set(false);
                    n.save(&src);
                    n.show_info();
                }
            });
        }
    }

    fn close_note(self: &Rc<Self>) {
        let Some((src, id)) = self.open.borrow_mut().take() else {
            self.stack.set_visible_child_name("list");
            return;
        };
        let text = self.buffer_text();
        self.with_book(&src, |b| {
            if text.trim().is_empty() {
                b.delete(&id);
            } else if let Some(n) = b.get_mut(&id) {
                n.edit(&text);
            }
        });
        self.save(&src);
        self.text.buffer().set_text("");
        self.stack.set_visible_child_name("list");
        self.show_list();
        self.sync(&src);
    }

    fn ask_delete(self: &Rc<Self>) {
        let Some((src, id)) = self.open.borrow().clone() else { return };
        let title = self.with_book(&src, |b| b.get(&id).map(|n| n.title())).unwrap_or_default();
        let on = if src == PHONE { "from this phone".to_string() } else { "here and from the account".to_string() };
        let w = Rc::downgrade(self);
        self.win.confirm(
            "Delete this note?",
            &format!("\u{201c}{}\u{201d} goes {on}.", if title.is_empty() { "New note" } else { &title }),
            "Delete",
            true,
            move || {
                if let Some(n) = w.upgrade() {
                    n.open.borrow_mut().take();
                    n.with_book(&src, |b| b.delete(&id));
                    n.save(&src);
                    n.text.buffer().set_text("");
                    n.stack.set_visible_child_name("list");
                    n.show_list();
                    n.sync(&src);
                }
            },
        );
    }

    fn back(self: &Rc<Self>) {
        if self.page() == "note" {
            self.close_note();
        } else {
            self.win.close();
        }
    }

    fn typing(&self) -> bool {
        gtk::prelude::GtkWindowExt::focus(&self.win).is_some_and(|f| f.is::<gtk::Text>() || f.is::<gtk::TextView>() || f.is::<gtk::Entry>())
    }

    fn key(self: &Rc<Self>, keyval: gtk::gdk::Key, _state: gtk::gdk::ModifierType) -> glib::Propagation {
        let name = keyval.name().map(|n| n.to_string()).unwrap_or_default();
        if name == "Escape" {
            if self.page() == "list" && !self.search.text().is_empty() {
                self.search.set_text("");
                return glib::Propagation::Stop;
            }
            self.back();
            return glib::Propagation::Stop;
        }
        if self.typing() {
            return glib::Propagation::Proceed;
        }
        let ch = keyval.to_unicode().map(|c| c.to_ascii_lowercase());
        match (self.page().as_str(), ch) {
            (_, Some('n')) => self.new_note(),
            ("list", Some('r')) => self.sync_all(),
            ("list", Some('s')) => self.next_source(),
            ("list", Some('/')) => {
                self.search.grab_focus();
            }
            ("list", Some(d @ '1'..='9')) => self.open_row(d as usize - '1' as usize),
            _ => return glib::Propagation::Proceed,
        }
        glib::Propagation::Stop
    }

    // ---- sync ----

    fn sync_all(self: &Rc<Self>) {
        let ids: Vec<String> = self.sources.borrow().iter().filter(|s| s.acct.is_some()).map(|s| s.id.clone()).collect();
        for id in ids {
            self.sync(&id);
        }
    }

    fn sync(self: &Rc<Self>, id: &str) {
        let Some(acct) = self.sources.borrow().iter().find(|s| s.id == id).and_then(|s| s.acct.clone()) else { return };
        if !self.syncing.borrow_mut().insert(id.to_string()) {
            return;
        }
        let tx = self
            .workers
            .borrow_mut()
            .entry(id.to_string())
            .or_insert_with(|| worker::spawn(acct, self.cfg.clone(), self.tx.clone()))
            .clone();
        let book = self.with_book(id, |b| b.clone());
        if tx.send(Job { book, since: note::now() }).is_err() {
            self.workers.borrow_mut().remove(id);
            self.syncing.borrow_mut().remove(id);
            return;
        }
        self.show_status();
        self.watch();
    }

    fn watch(self: &Rc<Self>) {
        if self.polling.replace(true) {
            return;
        }
        let w = Rc::downgrade(self);
        glib::timeout_add_local(Duration::from_millis(100), move || {
            let Some(n) = w.upgrade() else { return glib::ControlFlow::Break };
            while let Ok(d) = n.rx.try_recv() {
                n.synced(d);
            }
            if n.syncing.borrow().is_empty() {
                n.polling.set(false);
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
    }

    fn synced(self: &Rc<Self>, d: Done) {
        self.syncing.borrow_mut().remove(&d.source);
        let msg = match d.result {
            Ok((mut book, rep)) => {
                // what changed on the phone during the sync stays (the open note among it)
                let current = self.with_book(&d.source, |b| b.clone());
                book.keep_newer(&current, d.since);
                self.books.borrow_mut().insert(d.source.clone(), book);
                self.save(&d.source);
                format!("Synced {}: {}", when_text(note::now()), rep.text())
            }
            Err(e) => format!("Not synced: {e}"),
        };
        self.status.borrow_mut().insert(d.source.clone(), msg);
        if self.page() == "list" {
            if self.source().id == d.source {
                self.show_list();
            }
        } else {
            self.show_info();
        }
    }
}

fn main() -> glib::ExitCode {
    app::run("org.titanpocket.notes", Some("titan-notes"), |a| {
        let n = Notes::new(a);
        let win = n.win.clone();
        // the window keeps the app (its callbacks hold weak references); the open note is
        // written before it goes
        win.connect_close_request(move |_| {
            if let Some((src, _)) = n.open.borrow().clone() {
                n.save(&src);
            }
            n.workers.borrow_mut().clear();
            glib::Propagation::Proceed
        });
        win
    })
}
