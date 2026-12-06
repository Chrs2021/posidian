//! titan-files: Files for the Titan Pocket (GTK 4, titan-ui).
//!
//! - Files: a folder's contents (folders first). A tap opens a folder or views a file; a long
//!   press (or Select) starts choosing, and the bar at the bottom then copies, moves, renames or
//!   deletes what's chosen. Copied or moved items wait in a bar ("Paste here") while you go to
//!   the folder they go into.
//! - Viewing: pictures and text in the window, audio played (pw-play), anything else described;
//!   the same actions as the list.
//! - Places: Home, Pictures, Documents, Videos, Received, the SD card (and how full it is), the
//!   phone's whole file system.
//! - Trash: deleting moves things to the trash (the home's, or the card's own), with Undo for a
//!   while after; here they're restored or deleted for good.
//!
//! Folders are read again when the window comes to the front and after each operation (no file
//! watchers: an open watch on the card would keep it from being lent to a computer). Keys:
//! Backspace up, Return open, Ctrl+A all, Ctrl+C copy, Ctrl+X move, Ctrl+V paste, Delete,
//! F2 rename, Ctrl+N new folder, Ctrl+H hidden files, Esc back. TITAN_FILES_START opens a folder.

use gtk::{gdk, glib, pango, prelude::*};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeSet,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, atomic::Ordering, mpsc},
    time::{Duration, Instant},
};
use titan_files::{self as files, Done, Entry, Look, Op, Progress, Sort};
use titan_ui::{
    app,
    frame::{self, AppWindow},
    glass::GlassButton,
    nav::NavSlider,
    theme, water,
};

const CSS: &str = "
.fname { font-size: 19px; }
.fmeta { font-size: 15px; color: rgba(255, 255, 255, 0.70); }
.glyph { font-size: 26px; }
.check { font-size: 22px; color: #7FD9FF; }
.path { font-size: 16px; color: rgba(255, 255, 255, 0.82); }
.status { font-size: 16px; color: rgba(255, 255, 255, 0.82); }
.empty { font-size: 18px; color: rgba(255, 255, 255, 0.72); }
.err { font-size: 16px; color: #FF6B7A; }
.chosen { background: rgba(127, 217, 255, 0.18); border-radius: 14px; }
.sheet { background: rgba(20, 24, 32, 0.94); border-radius: 22px; padding: 12px; }
.bar { background: rgba(20, 24, 32, 0.88); border-radius: 18px; padding: 8px; }
textview.text, textview.text text { font-family: monospace; font-size: 15px; background: transparent; color: white; }
entry.name { font-size: 19px; min-height: 50px; }
list row { min-height: 72px; padding: 2px 10px; }
";

const TABS: [(&str, &str); 3] = [
    ("Files", "M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"),
    ("Places", "M12 21C12 21 19 14.8 19 9.5A7 7 0 0 0 5 9.5C5 14.8 12 21 12 21zM12 7a2.5 2.5 0 1 0 0 5a2.5 2.5 0 1 0 0-5z"),
    ("Trash", "M4 7h16M9 7V4h6v3M6 7l1 13h10l1-13"),
];

/// the most of a text file shown
const MAX_TEXT: u64 = 2 << 20;
/// how long Undo stays after a delete
const UNDO_SECS: u64 = 10;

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
    l.set_ellipsize(pango::EllipsizeMode::Middle);
    l.set_hexpand(true);
    l
}

fn button(text: &str) -> GlassButton {
    GlassButton::new(Some(text)).with_height(58).with_text_size(18)
}

fn clear_list(l: &gtk::ListBox) {
    while let Some(c) = l.first_child() {
        l.remove(&c);
    }
}

fn clear_box(b: &gtk::Box) {
    while let Some(c) = b.first_child() {
        b.remove(&c);
    }
}

fn when_text(secs: i64) -> String {
    let tz = jiff::tz::TimeZone::system();
    let Ok(t) = jiff::Timestamp::from_second(secs) else { return String::new() };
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

fn glyph(e: &Entry) -> &'static str {
    if e.is_folder() {
        return "📁";
    }
    if e.kind == files::Kind::Link {
        return "🔗";
    }
    let ext = e.path.extension().map(|x| x.to_string_lossy().to_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "heic" | "tif" | "tiff" => "🖼",
        "mp3" | "flac" | "ogg" | "opus" | "wav" | "m4a" | "aac" => "🎵",
        "mp4" | "mkv" | "webm" | "mov" | "avi" | "m4v" => "🎬",
        "zip" | "tar" | "gz" | "xz" | "bz2" | "zst" | "7z" | "tgz" => "🗜",
        "pdf" => "📕",
        "txt" | "md" | "log" | "csv" | "json" | "conf" | "ini" | "toml" | "yaml" | "yml" | "sh" | "py" | "rs" | "c" | "h" => "📝",
        _ => "📄",
    }
}

/// a path as shown: ~ for the home
fn shown(p: &Path) -> String {
    let h = files::home();
    match p.strip_prefix(&h) {
        Ok(r) if r.as_os_str().is_empty() => "~".into(),
        Ok(r) => format!("~/{}", r.display()),
        Err(_) => p.display().to_string(),
    }
}

/// a mounted file system's (free, total) bytes
fn space(p: &Path) -> Option<(u64, u64)> {
    let c = std::ffi::CString::new(p.as_os_str().as_encoded_bytes()).ok()?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
        return None;
    }
    Some((s.f_bavail as u64 * s.f_frsize as u64, s.f_blocks as u64 * s.f_frsize as u64))
}

/// whether the card is mounted here (it isn't while it's lent to a computer)
fn card_mounted() -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata("/media/sdcard"), std::fs::metadata("/media")) {
        (Ok(a), Ok(b)) => a.dev() != b.dev(),
        _ => false,
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Pending {
    Copy,
    Move,
}

/// what the sheet asks for
enum Ask {
    Rename(PathBuf),
    NewFolder,
}

struct Ui {
    win: AppWindow,
    tabs: NavSlider,
    stack: gtk::Stack,
    path_label: gtk::Label,
    list: gtk::ListBox,
    empty: gtk::Label,
    places: gtk::ListBox,
    trash_list: gtk::ListBox,
    trash_empty: gtk::Label,
    trash_actions: gtk::Box,
    // the viewer
    view_box: gtk::Box,
    // bars over the pages
    select_bar: gtk::Box,
    select_label: gtk::Label,
    rename_btn: GlassButton,
    paste_bar: gtk::Box,
    paste_label: gtk::Label,
    progress_bar: gtk::Box,
    progress_label: gtk::Label,
    progress: gtk::ProgressBar,
    note_bar: gtk::Box,
    note_label: gtk::Label,
    undo_btn: GlassButton,
    sheet: gtk::Revealer,
    sheet_box: gtk::Box,
    // state
    dir: RefCell<PathBuf>,
    entries: RefCell<Vec<Entry>>,
    chosen: RefCell<BTreeSet<PathBuf>>,
    choosing: Cell<bool>,
    trash_chosen: RefCell<BTreeSet<PathBuf>>,
    pending: RefCell<Option<(Pending, Vec<PathBuf>)>>,
    show_hidden: Cell<bool>,
    sort: Cell<Sort>,
    viewing: RefCell<Option<PathBuf>>,
    work: RefCell<Option<(Arc<Progress>, mpsc::Receiver<Done>, String)>>,
    undo: RefCell<Option<(Vec<(PathBuf, PathBuf)>, Instant)>>,
    player: RefCell<Option<std::process::Child>>,
    /// where each folder was scrolled to, to come back to
    history: RefCell<Vec<PathBuf>>,
}

macro_rules! weak {
    ($s:expr, $u:ident, $body:expr) => {{
        let w = Rc::downgrade($s);
        move |_| {
            if let Some($u) = w.upgrade() {
                $body
            }
        }
    }};
}

impl Ui {
    fn new(application: &gtk::Application) -> Rc<Ui> {
        let win = AppWindow::new(application, "Files", Some(" "), None);
        theme::add_css(&WidgetExt::display(&win), CSS);
        let more = frame::round_button("more", 46.0, Some("New folder, sorting, hidden files"));
        win.header().add_action(&more);
        let tabs = NavSlider::new(&TABS, 0);
        tabs.set_margin_bottom(4);
        win.body().append(&tabs);

        let list_panel = |empty: &str| {
            let (p, inner) = water::panel((4, 0, 4, 0), 0);
            let l = gtk::ListBox::new();
            l.set_selection_mode(gtk::SelectionMode::None);
            l.set_activate_on_single_click(true);
            inner.append(&l);
            let e = label(empty, &["empty"], 0.0);
            e.set_margin_start(16);
            e.set_margin_top(16);
            e.set_margin_bottom(16);
            e.set_visible(false);
            inner.append(&e);
            (p, l, e)
        };

        // files
        let fpage = gtk::Box::new(gtk::Orientation::Vertical, 8);
        fpage.set_margin_bottom(90);
        let top = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let up = frame::round_button("up", 46.0, Some("Up (Backspace)"));
        top.append(&up);
        let path_label = cut("", &["path"]);
        top.append(&path_label);
        fpage.append(&top);
        let (p, list, empty) = list_panel("Nothing here");
        fpage.append(&p);
        let files_page = frame::scroll(&fpage, water::ACCENT);

        // places
        let ppage = gtk::Box::new(gtk::Orientation::Vertical, 8);
        ppage.set_margin_bottom(16);
        let (p, places, _) = list_panel("");
        ppage.append(&p);
        let places_page = frame::scroll(&ppage, water::ACCENT);

        // trash
        let tpage = gtk::Box::new(gtk::Orientation::Vertical, 8);
        tpage.set_margin_bottom(16);
        let (p, trash_list, trash_empty) = list_panel("The trash is empty");
        let trash_actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        trash_actions.set_homogeneous(true);
        tpage.append(&trash_actions);
        tpage.append(&p);
        let trash_page = frame::scroll(&tpage, water::ACCENT);

        // the viewer
        let view_box = gtk::Box::new(gtk::Orientation::Vertical, 8);
        view_box.set_vexpand(true);

        let stack = gtk::Stack::new();
        stack.set_transition_type(gtk::StackTransitionType::SlideLeftRight);
        stack.set_vexpand(true);
        stack.add_named(&files_page, Some("files"));
        stack.add_named(&places_page, Some("places"));
        stack.add_named(&trash_page, Some("trash"));
        stack.add_named(&view_box, Some("view"));

        // the bars at the bottom, over the pages
        let bottom = gtk::Box::new(gtk::Orientation::Vertical, 6);
        bottom.set_valign(gtk::Align::End);
        bottom.set_margin_start(8);
        bottom.set_margin_end(8);
        bottom.set_margin_bottom(10);
        let bar = || {
            let b = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            b.add_css_class("bar");
            b.set_visible(false);
            b
        };
        let note_bar = bar();
        let note_label = wrapped("", &["status"]);
        note_label.set_hexpand(true);
        note_bar.append(&note_label);
        let undo_btn = button("Undo");
        note_bar.append(&undo_btn);
        let progress_bar = gtk::Box::new(gtk::Orientation::Vertical, 6);
        progress_bar.add_css_class("bar");
        progress_bar.set_visible(false);
        let prow = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let progress_label = cut("", &["status"]);
        prow.append(&progress_label);
        let cancel = button("Cancel");
        prow.append(&cancel);
        progress_bar.append(&prow);
        let progress = gtk::ProgressBar::new();
        progress_bar.append(&progress);
        let paste_bar = bar();
        let paste_label = cut("", &["status"]);
        paste_bar.append(&paste_label);
        let paste = button("Paste here");
        let paste_cancel = button("Cancel");
        paste_bar.append(&paste);
        paste_bar.append(&paste_cancel);
        let select_bar = gtk::Box::new(gtk::Orientation::Vertical, 6);
        select_bar.add_css_class("bar");
        select_bar.set_visible(false);
        let select_label = label("", &["status"], 0.0);
        select_bar.append(&select_label);
        let srow = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        srow.set_homogeneous(true);
        let copy_btn = button("Copy");
        let move_btn = button("Move");
        let rename_btn = button("Rename");
        let delete_btn = button("Delete").with_kind("destructive");
        for b in [&copy_btn, &move_btn, &rename_btn, &delete_btn] {
            srow.append(b);
        }
        select_bar.append(&srow);
        let srow2 = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        srow2.set_homogeneous(true);
        let all_btn = button("All");
        let done_btn = button("Done");
        srow2.append(&all_btn);
        srow2.append(&done_btn);
        select_bar.append(&srow2);
        for b in [&note_bar, &progress_bar, &paste_bar, &select_bar] {
            bottom.append(b);
        }
        // the sheet: names, and the More choices
        let sheet_box = gtk::Box::new(gtk::Orientation::Vertical, 10);
        sheet_box.add_css_class("sheet");
        sheet_box.set_margin_start(10);
        sheet_box.set_margin_end(10);
        sheet_box.set_margin_bottom(10);
        let sheet = gtk::Revealer::new();
        sheet.set_transition_type(gtk::RevealerTransitionType::SlideUp);
        sheet.set_child(Some(&sheet_box));
        sheet.set_valign(gtk::Align::End);

        let over = gtk::Overlay::new();
        over.set_child(Some(&stack));
        over.add_overlay(&bottom);
        over.add_overlay(&sheet);
        over.set_vexpand(true);
        win.body().append(&over);

        let start = std::env::var("TITAN_FILES_START").map(PathBuf::from).unwrap_or_else(|_| files::home());
        let ui = Rc::new(Ui {
            win,
            tabs,
            stack,
            path_label,
            list,
            empty,
            places,
            trash_list,
            trash_empty,
            trash_actions,
            view_box,
            select_bar,
            select_label,
            rename_btn: rename_btn.clone(),
            paste_bar,
            paste_label,
            progress_bar,
            progress_label,
            progress,
            note_bar,
            note_label,
            undo_btn: undo_btn.clone(),
            sheet,
            sheet_box,
            dir: RefCell::new(start),
            entries: RefCell::new(Vec::new()),
            chosen: RefCell::new(BTreeSet::new()),
            choosing: Cell::new(false),
            trash_chosen: RefCell::new(BTreeSet::new()),
            pending: RefCell::new(None),
            show_hidden: Cell::new(false),
            sort: Cell::new(Sort::Name),
            viewing: RefCell::new(None),
            work: RefCell::new(None),
            undo: RefCell::new(None),
            player: RefCell::new(None),
            history: RefCell::new(Vec::new()),
        });

        ui.tabs.connect_changed({
            let w = Rc::downgrade(&ui);
            move |_, i| {
                if let Some(u) = w.upgrade() {
                    u.tab(i);
                }
            }
        });
        up.connect_clicked(weak!(&ui, u, u.go_up()));
        more.connect_clicked(weak!(&ui, u, u.more()));
        ui.list.connect_row_activated({
            let w = Rc::downgrade(&ui);
            move |_, row| {
                if let Some(u) = w.upgrade() {
                    u.activate(row.index());
                }
            }
        });
        ui.places.connect_row_activated({
            let w = Rc::downgrade(&ui);
            move |_, row| {
                if let Some(u) = w.upgrade() {
                    let p = PathBuf::from(row.widget_name().as_str());
                    u.tabs.select(0, 0.0);
                    u.cd(p);
                }
            }
        });
        ui.trash_list.connect_row_activated({
            let w = Rc::downgrade(&ui);
            move |_, row| {
                if let Some(u) = w.upgrade() {
                    let p = PathBuf::from(row.widget_name().as_str());
                    {
                        let mut c = u.trash_chosen.borrow_mut();
                        if !c.remove(&p) {
                            c.insert(p);
                        }
                    }
                    u.show_trash();
                }
            }
        });
        copy_btn.connect_clicked(weak!(&ui, u, u.hold(Pending::Copy)));
        move_btn.connect_clicked(weak!(&ui, u, u.hold(Pending::Move)));
        rename_btn.connect_clicked(weak!(&ui, u, u.ask_rename()));
        delete_btn.connect_clicked(weak!(&ui, u, u.delete_chosen()));
        all_btn.connect_clicked(weak!(&ui, u, u.choose_all()));
        done_btn.connect_clicked(weak!(&ui, u, u.stop_choosing()));
        paste.connect_clicked(weak!(&ui, u, u.paste()));
        paste_cancel.connect_clicked(weak!(&ui, u, {
            *u.pending.borrow_mut() = None;
            u.bars();
        }));
        cancel.connect_clicked(weak!(&ui, u, {
            if let Some((p, _, _)) = u.work.borrow().as_ref() {
                p.cancel.store(true, Ordering::Relaxed);
            }
        }));
        undo_btn.connect_clicked(weak!(&ui, u, u.do_undo()));
        ui.win.header().set_on_back({
            let w = Rc::downgrade(&ui);
            move || {
                if let Some(u) = w.upgrade() {
                    u.back();
                }
            }
        });
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        keys.connect_key_pressed({
            let w = Rc::downgrade(&ui);
            move |_, key, _, mods| match w.upgrade() {
                Some(u) => u.key(key, mods),
                None => glib::Propagation::Proceed,
            }
        });
        ui.win.add_controller(keys);
        ui.win.connect_is_active_notify(weak!(&ui, u, {
            if u.win.is_active() && u.work.borrow().is_none() {
                u.refresh();
            }
        }));
        glib::timeout_add_local(Duration::from_millis(100), {
            let w = Rc::downgrade(&ui);
            move || match w.upgrade() {
                Some(u) => {
                    u.tick();
                    glib::ControlFlow::Continue
                }
                None => glib::ControlFlow::Break,
            }
        });
        let d = ui.dir.borrow().clone();
        ui.cd(d);
        ui
    }

    // ---- moving around ----

    fn tab(self: &Rc<Self>, i: usize) {
        self.stop_player();
        *self.viewing.borrow_mut() = None;
        match i {
            0 => {
                self.stack.set_visible_child_name("files");
                self.refresh();
            }
            1 => {
                self.show_places();
                self.stack.set_visible_child_name("places");
                self.win.header().set_subtitle(Some("Places"));
            }
            _ => {
                self.trash_chosen.borrow_mut().clear();
                self.show_trash();
                self.stack.set_visible_child_name("trash");
                self.win.header().set_subtitle(Some("Trash"));
            }
        }
        self.bars();
    }

    fn cd(self: &Rc<Self>, p: PathBuf) {
        let old = self.dir.replace(p);
        if old != *self.dir.borrow() {
            self.history.borrow_mut().push(old);
            self.chosen.borrow_mut().clear();
            self.choosing.set(false);
        }
        *self.viewing.borrow_mut() = None;
        self.stop_player();
        self.stack.set_visible_child_name("files");
        self.refresh();
    }

    fn go_up(self: &Rc<Self>) {
        let d = self.dir.borrow().clone();
        if let Some(p) = d.parent() {
            self.cd(p.to_path_buf());
        }
    }

    fn back(self: &Rc<Self>) {
        if self.sheet.reveals_child() {
            self.sheet.set_reveal_child(false);
            return;
        }
        if self.viewing.borrow().is_some() {
            self.stop_player();
            *self.viewing.borrow_mut() = None;
            self.stack.set_visible_child_name("files");
            self.refresh();
            return;
        }
        if self.choosing.get() {
            self.stop_choosing();
            return;
        }
        if self.tabs.index() != 0 {
            self.tabs.select(0, 0.0);
            self.tab(0);
            return;
        }
        let prev = self.history.borrow_mut().pop();
        match prev {
            Some(p) if p.is_dir() => {
                *self.dir.borrow_mut() = p;
                self.chosen.borrow_mut().clear();
                self.choosing.set(false);
                self.refresh();
            }
            _ => self.win.close(),
        }
    }

    fn key(self: &Rc<Self>, key: gdk::Key, mods: gdk::ModifierType) -> glib::Propagation {
        // typing in a name field: only Esc is ours
        if self.sheet.reveals_child() && key != gdk::Key::Escape {
            return glib::Propagation::Proceed;
        }
        let ctrl = mods.contains(gdk::ModifierType::CONTROL_MASK);
        let lower = key.to_lower();
        let in_files = self.stack.visible_child_name().as_deref() == Some("files");
        match key {
            gdk::Key::Escape => self.back(),
            gdk::Key::BackSpace if in_files => self.go_up(),
            gdk::Key::Delete if in_files || self.viewing.borrow().is_some() => self.delete_chosen(),
            gdk::Key::F2 => self.ask_rename(),
            _ if ctrl && lower == gdk::Key::a && in_files => self.choose_all(),
            _ if ctrl && lower == gdk::Key::c => self.hold(Pending::Copy),
            _ if ctrl && lower == gdk::Key::x => self.hold(Pending::Move),
            _ if ctrl && lower == gdk::Key::v => self.paste(),
            _ if ctrl && lower == gdk::Key::n => self.ask_new_folder(),
            _ if ctrl && lower == gdk::Key::h => {
                self.show_hidden.set(!self.show_hidden.get());
                self.refresh();
            }
            _ => return glib::Propagation::Proceed,
        }
        glib::Propagation::Stop
    }

    // ---- the list ----

    fn refresh(self: &Rc<Self>) {
        if self.stack.visible_child_name().as_deref() == Some("trash") {
            self.show_trash();
            return;
        }
        if self.viewing.borrow().is_some() {
            return;
        }
        let dir = self.dir.borrow().clone();
        self.path_label.set_text(&shown(&dir));
        clear_list(&self.list);
        match files::list(&dir, self.show_hidden.get(), self.sort.get()) {
            Ok(v) => {
                // what was chosen and is gone stops being chosen
                self.chosen.borrow_mut().retain(|p| v.iter().any(|e| &e.path == p));
                self.empty.set_text(if dir.starts_with("/media/sdcard") && !card_mounted() { "The SD card is lent to a computer (USB drive)" } else { "Nothing here" });
                self.empty.set_visible(v.is_empty());
                for e in &v {
                    self.list.append(&self.row(e));
                }
                let n = if v.len() == 1 { "1 item".to_string() } else { format!("{} items", v.len()) };
                let free = space(&dir).map(|(f, _)| format!(" · {} free", files::human_size(f))).unwrap_or_default();
                self.win.header().set_subtitle(Some(&format!("{n}{free}")));
                *self.entries.borrow_mut() = v;
            }
            Err(e) => {
                self.empty.set_text(&format!("Can't open this folder: {e}"));
                self.empty.set_visible(true);
                self.entries.borrow_mut().clear();
            }
        }
        self.bars();
    }

    fn row(self: &Rc<Self>, e: &Entry) -> gtk::ListBoxRow {
        let row = gtk::ListBoxRow::new();
        let h = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        let chosen = self.chosen.borrow().contains(&e.path);
        if chosen {
            row.add_css_class("chosen");
        }
        let g = label(if self.choosing.get() { if chosen { "☑" } else { "☐" } } else { glyph(e) }, &[if self.choosing.get() { "check" } else { "glyph" }], 0.5);
        g.set_size_request(40, -1);
        h.append(&g);
        let v = gtk::Box::new(gtk::Orientation::Vertical, 2);
        v.set_hexpand(true);
        v.set_valign(gtk::Align::Center);
        v.append(&cut(&e.name, &["fname"]));
        let meta = if e.is_folder() { when_text(e.modified) } else { format!("{} · {}", files::human_size(e.size), when_text(e.modified)) };
        v.append(&label(&meta, &["fmeta"], 0.0));
        h.append(&v);
        row.set_child(Some(&h));
        // a long press starts choosing (and chooses this one)
        let lp = gtk::GestureLongPress::new();
        let (w, path) = (Rc::downgrade(self), e.path.clone());
        lp.connect_pressed(move |g, _, _| {
            if let Some(u) = w.upgrade() {
                g.set_state(gtk::EventSequenceState::Claimed);
                u.choosing.set(true);
                u.chosen.borrow_mut().insert(path.clone());
                u.refresh();
            }
        });
        row.add_controller(lp);
        row
    }

    fn activate(self: &Rc<Self>, i: i32) {
        let Some(e) = self.entries.borrow().get(i.max(0) as usize).cloned() else { return };
        if self.choosing.get() {
            {
                let mut c = self.chosen.borrow_mut();
                if !c.remove(&e.path) {
                    c.insert(e.path.clone());
                }
            }
            if self.chosen.borrow().is_empty() {
                self.choosing.set(false);
            }
            self.refresh();
            return;
        }
        if e.is_folder() {
            self.cd(e.path.clone());
        } else {
            self.view(&e);
        }
    }

    fn choose_all(self: &Rc<Self>) {
        self.choosing.set(true);
        let all: BTreeSet<PathBuf> = self.entries.borrow().iter().map(|e| e.path.clone()).collect();
        *self.chosen.borrow_mut() = all;
        self.refresh();
    }

    fn stop_choosing(self: &Rc<Self>) {
        self.choosing.set(false);
        self.chosen.borrow_mut().clear();
        self.refresh();
    }

    /// what the actions act on: the chosen, or the file being viewed
    fn targets(&self) -> Vec<PathBuf> {
        if let Some(v) = self.viewing.borrow().as_ref() {
            return vec![v.clone()];
        }
        self.chosen.borrow().iter().cloned().collect()
    }

    /// show the bars that apply now
    fn bars(&self) {
        let page = self.stack.visible_child_name().unwrap_or_default();
        let busy = self.work.borrow().is_some();
        self.progress_bar.set_visible(busy);
        let n = self.chosen.borrow().len();
        self.select_bar.set_visible(!busy && page == "files" && self.choosing.get());
        self.select_label.set_text(&match n {
            0 => "Tap to choose".to_string(),
            1 => "1 chosen".into(),
            n => format!("{n} chosen"),
        });
        self.rename_btn.set_sensitive(n == 1);
        match self.pending.borrow().as_ref() {
            Some((kind, items)) if !busy && page == "files" && !self.choosing.get() => {
                let what = if items.len() == 1 { files::name_of(&items[0]) } else { format!("{} items", items.len()) };
                self.paste_label.set_text(&format!("{} {what}", if *kind == Pending::Copy { "Copy" } else { "Move" }));
                self.paste_bar.set_visible(true);
            }
            _ => self.paste_bar.set_visible(false),
        }
        let undo_live = self.undo.borrow().as_ref().is_some_and(|(_, t)| t.elapsed() < Duration::from_secs(UNDO_SECS));
        self.undo_btn.set_visible(undo_live);
    }

    fn note(&self, text: &str, error: bool) {
        self.note_label.set_text(text);
        if error {
            self.note_label.add_css_class("err");
        } else {
            self.note_label.remove_css_class("err");
        }
        self.note_bar.set_visible(true);
        let nb = self.note_bar.clone();
        let t = text.to_string();
        let nl = self.note_label.clone();
        glib::timeout_add_local_once(Duration::from_secs(UNDO_SECS), move || {
            if nl.text() == t {
                nb.set_visible(false);
            }
        });
    }

    // ---- actions ----

    /// copy or move: the items wait for "Paste here"
    fn hold(self: &Rc<Self>, kind: Pending) {
        let items = self.targets();
        if items.is_empty() {
            return;
        }
        *self.pending.borrow_mut() = Some((kind, items));
        if self.viewing.borrow_mut().take().is_some() {
            self.stop_player();
            self.stack.set_visible_child_name("files");
        }
        self.choosing.set(false);
        self.chosen.borrow_mut().clear();
        self.refresh();
    }

    fn paste(self: &Rc<Self>) {
        let Some((kind, items)) = self.pending.borrow_mut().take() else { return };
        let dir = self.dir.borrow().clone();
        let verb = if kind == Pending::Copy { "Copying" } else { "Moving" };
        self.start(if kind == Pending::Copy { Op::Copy(items, dir) } else { Op::Move(items, dir) }, verb);
    }

    fn delete_chosen(self: &Rc<Self>) {
        let items = self.targets();
        if items.is_empty() {
            return;
        }
        if self.viewing.borrow_mut().take().is_some() {
            self.stop_player();
            self.stack.set_visible_child_name("files");
        }
        self.choosing.set(false);
        self.chosen.borrow_mut().clear();
        self.start(Op::Trash(items), "Moving to the trash");
    }

    fn do_undo(self: &Rc<Self>) {
        let Some((items, _)) = self.undo.borrow_mut().take() else { return };
        self.note_bar.set_visible(false);
        self.start(Op::Restore(items), "Putting back");
    }

    /// run an operation on a worker
    fn start(self: &Rc<Self>, op: Op, verb: &str) {
        if self.work.borrow().is_some() {
            self.note("Wait for the current one to finish", true);
            return;
        }
        let pr = Arc::new(Progress::default());
        let (tx, rx) = mpsc::channel();
        let p2 = pr.clone();
        std::thread::spawn(move || {
            let _ = tx.send(files::run(op, &p2));
        });
        *self.work.borrow_mut() = Some((pr, rx, verb.to_string()));
        self.progress.set_fraction(0.0);
        self.progress_label.set_text(&format!("{verb}…"));
        self.bars();
    }

    fn tick(self: &Rc<Self>) {
        let done = {
            let w = self.work.borrow();
            let Some((pr, rx, verb)) = w.as_ref() else {
                if self.undo_btn.is_visible() {
                    self.bars();
                }
                return;
            };
            let (d, t) = (pr.done.load(Ordering::Relaxed), pr.total.load(Ordering::Relaxed));
            if t > 0 {
                self.progress.set_fraction((d as f64 / t as f64).min(1.0));
                let cur = pr.current.lock().unwrap().clone();
                self.progress_label.set_text(&format!("{verb} {cur} · {} of {}", files::human_size(d), files::human_size(t)));
            } else {
                self.progress.pulse();
            }
            match rx.try_recv() {
                Ok(d) => Some(d),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => Some(Done::Failed("the operation stopped".into())),
            }
        };
        let Some(done) = done else { return };
        *self.work.borrow_mut() = None;
        let count = |n: usize| if n == 1 { "1 item".to_string() } else { format!("{n} items") };
        match done {
            Done::Copied(v) => self.note(&format!("Copied {}", count(v.len())), false),
            Done::Moved(v) => self.note(&format!("Moved {}", count(v.len())), false),
            Done::Trashed(v) => {
                let n = v.len();
                *self.undo.borrow_mut() = Some((v, Instant::now()));
                self.note(&format!("Moved {} to the trash", count(n)), false);
            }
            Done::Restored(v) => self.note(&format!("Put back {}", count(v.len())), false),
            Done::Purged(n) => self.note(&format!("Deleted {} for good", count(n)), false),
            Done::Failed(e) => self.note(&e, true),
        }
        self.refresh();
    }

    // ---- the sheet: names and choices ----

    fn open_sheet(&self) {
        self.sheet.set_reveal_child(true);
    }

    fn ask_rename(self: &Rc<Self>) {
        let t = self.targets();
        if t.len() != 1 {
            return;
        }
        self.ask(Ask::Rename(t[0].clone()));
    }

    fn ask_new_folder(self: &Rc<Self>) {
        if self.stack.visible_child_name().as_deref() == Some("files") {
            self.ask(Ask::NewFolder);
        }
    }

    fn ask(self: &Rc<Self>, what: Ask) {
        clear_box(&self.sheet_box);
        let (title, text) = match &what {
            Ask::Rename(p) => ("Rename", files::name_of(p)),
            Ask::NewFolder => ("New folder", String::new()),
        };
        self.sheet_box.append(&label(title, &["fname"], 0.0));
        let entry = gtk::Entry::new();
        entry.add_css_class("name");
        entry.set_text(&text);
        self.sheet_box.append(&entry);
        let err = wrapped("", &["err"]);
        err.set_visible(false);
        self.sheet_box.append(&err);
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        row.set_homogeneous(true);
        let cancel = button("Cancel");
        let ok = button(if matches!(what, Ask::NewFolder) { "Make" } else { "Rename" });
        row.append(&cancel);
        row.append(&ok);
        self.sheet_box.append(&row);
        let what = Rc::new(what);
        let go = {
            let (w, e, err, what) = (Rc::downgrade(self), entry.clone(), err.clone(), what.clone());
            move || {
                let Some(u) = w.upgrade() else { return };
                let name = e.text().to_string();
                let r = match &*what {
                    Ask::Rename(p) => files::rename(p, &name),
                    Ask::NewFolder => files::new_folder(&u.dir.borrow(), &name),
                };
                match r {
                    Ok(newp) => {
                        u.sheet.set_reveal_child(false);
                        if u.viewing.borrow().is_some() {
                            *u.viewing.borrow_mut() = Some(newp.clone());
                            u.win.header().set_title(&files::name_of(&newp));
                        }
                        u.chosen.borrow_mut().clear();
                        u.choosing.set(false);
                        u.refresh();
                    }
                    Err(x) => {
                        err.set_text(&x.to_string());
                        err.set_visible(true);
                    }
                }
            }
        };
        let go = Rc::new(go);
        {
            let g = go.clone();
            ok.connect_clicked(move |_| g());
        }
        {
            let g = go.clone();
            entry.connect_activate(move |_| g());
        }
        cancel.connect_clicked(weak!(self, u, u.sheet.set_reveal_child(false)));
        self.open_sheet();
        // the name without its extension chosen, ready to type over
        let e2 = entry.clone();
        glib::idle_add_local_once(move || {
            e2.grab_focus();
            let t = e2.text();
            let end = t.rfind('.').filter(|i| *i > 0).map(|i| t[..i].chars().count() as i32).unwrap_or(-1);
            e2.select_region(0, end);
        });
    }

    fn more(self: &Rc<Self>) {
        clear_box(&self.sheet_box);
        let in_files = self.stack.visible_child_name().as_deref() == Some("files");
        if in_files {
            let nf = button("New folder");
            nf.connect_clicked(weak!(self, u, u.ask_new_folder()));
            self.sheet_box.append(&nf);
            let sel = button("Choose files");
            sel.connect_clicked(weak!(self, u, {
                u.sheet.set_reveal_child(false);
                u.choosing.set(true);
                u.refresh();
            }));
            self.sheet_box.append(&sel);
        }
        self.sheet_box.append(&label("Sort by", &["fmeta"], 0.0));
        let sorts = frame::Choice::new(&["Name", "Newest", "Largest"], match self.sort.get() {
            Sort::Name => 0,
            Sort::Newest => 1,
            Sort::Largest => 2,
        }, true, 52, 17);
        sorts.connect_changed({
            let w = Rc::downgrade(self);
            move |_, i| {
                if let Some(u) = w.upgrade() {
                    u.sort.set([Sort::Name, Sort::Newest, Sort::Largest][i.min(2)]);
                    u.refresh();
                }
            }
        });
        self.sheet_box.append(&sorts);
        let hidden = button(if self.show_hidden.get() { "Hide hidden files" } else { "Show hidden files" });
        hidden.connect_clicked(weak!(self, u, {
            u.show_hidden.set(!u.show_hidden.get());
            u.sheet.set_reveal_child(false);
            u.refresh();
        }));
        self.sheet_box.append(&hidden);
        let close = button("Close");
        close.connect_clicked(weak!(self, u, u.sheet.set_reveal_child(false)));
        self.sheet_box.append(&close);
        self.open_sheet();
    }

    // ---- viewing ----

    fn view(self: &Rc<Self>, e: &Entry) {
        *self.viewing.borrow_mut() = Some(e.path.clone());
        clear_box(&self.view_box);
        self.win.header().set_title(&e.name);
        self.win.header().set_subtitle(Some(&format!("{} · {}", files::human_size(e.size), when_text(e.modified))));
        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        actions.set_homogeneous(true);
        actions.set_margin_start(6);
        actions.set_margin_end(6);
        actions.set_margin_bottom(10);
        let look = files::look(&e.path);
        match look {
            Look::Image => {
                let pic = gtk::Picture::for_filename(&e.path);
                pic.set_content_fit(gtk::ContentFit::Contain);
                pic.set_vexpand(true);
                self.view_box.append(&pic);
                let photos = button("Photos");
                let p = e.path.clone();
                photos.connect_clicked(move |_| {
                    let _ = std::process::Command::new("/usr/local/bin/titan-gallery").arg(&p).spawn();
                });
                actions.append(&photos);
            }
            Look::Text => {
                let tv = gtk::TextView::new();
                tv.add_css_class("text");
                tv.set_editable(false);
                tv.set_cursor_visible(false);
                tv.set_wrap_mode(gtk::WrapMode::WordChar);
                tv.set_left_margin(8);
                tv.set_right_margin(8);
                let mut data = Vec::new();
                let big = e.size > MAX_TEXT;
                if let Ok(f) = std::fs::File::open(&e.path) {
                    use std::io::Read;
                    let _ = f.take(MAX_TEXT).read_to_end(&mut data);
                }
                let mut text = String::from_utf8_lossy(&data).into_owned();
                if big {
                    text.push_str(&format!("\n\n… (the first {} of {})", files::human_size(MAX_TEXT), files::human_size(e.size)));
                }
                tv.buffer().set_text(&text);
                let sw = frame::scroll(&tv, water::ACCENT);
                self.view_box.append(&sw);
            }
            Look::Audio | Look::Video | Look::Other => {
                let v = gtk::Box::new(gtk::Orientation::Vertical, 10);
                v.set_valign(gtk::Align::Center);
                v.set_vexpand(true);
                let big = label(glyph(e), &["glyph"], 0.5);
                v.append(&big);
                v.append(&wrapped(&e.name, &["fname"]));
                v.append(&wrapped(&format!("{} · modified {}", files::human_size(e.size), when_text(e.modified)), &["fmeta"]));
                v.append(&wrapped(&shown(e.path.parent().unwrap_or(Path::new("/"))), &["fmeta"]));
                if look == Look::Video {
                    v.append(&wrapped("Videos can't be played here yet", &["fmeta"]));
                } else if look == Look::Other {
                    v.append(&wrapped("This kind of file can't be shown here", &["fmeta"]));
                }
                self.view_box.append(&v);
                if look == Look::Audio {
                    let play = button("Play");
                    let (w, p) = (Rc::downgrade(self), e.path.clone());
                    play.connect_clicked(move |b| {
                        let Some(u) = w.upgrade() else { return };
                        if u.player.borrow().is_some() {
                            u.stop_player();
                            b.set_label(Some("Play"));
                        } else if let Ok(c) = std::process::Command::new("pw-play").arg(&p).spawn() {
                            *u.player.borrow_mut() = Some(c);
                            b.set_label(Some("Stop"));
                        }
                    });
                    actions.append(&play);
                }
            }
        }
        let copy = button("Copy");
        copy.connect_clicked(weak!(self, u, u.hold(Pending::Copy)));
        let mv = button("Move");
        mv.connect_clicked(weak!(self, u, u.hold(Pending::Move)));
        let rn = button("Rename");
        rn.connect_clicked(weak!(self, u, u.ask_rename()));
        let del = button("Delete").with_kind("destructive");
        del.connect_clicked(weak!(self, u, u.delete_chosen()));
        for b in [&copy, &mv, &rn, &del] {
            actions.append(b);
        }
        self.view_box.append(&actions);
        self.stack.set_visible_child_name("view");
        self.bars();
    }

    fn stop_player(&self) {
        if let Some(mut c) = self.player.borrow_mut().take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        if self.viewing.borrow().is_none() {
            self.win.header().set_title("Files");
        }
    }

    // ---- places and the trash ----

    fn show_places(self: &Rc<Self>) {
        clear_list(&self.places);
        let h = files::home();
        let mut v: Vec<(String, PathBuf, String)> = vec![("Home".into(), h.clone(), "🏠".into())];
        for (n, sub, g) in [("Pictures", "Pictures", "🖼"), ("Documents", "Documents", "📄"), ("Videos", "Videos", "🎬"), ("Received (AirDrop)", "Documents/Received", "📥")] {
            let p = h.join(sub);
            if p.is_dir() {
                v.push((n.into(), p, g.into()));
            }
        }
        v.push(("SD card".into(), PathBuf::from("/media/sdcard"), "💾".into()));
        v.push(("Phone".into(), PathBuf::from("/"), "📱".into()));
        for (name, p, g) in v {
            let row = gtk::ListBoxRow::new();
            row.set_widget_name(&p.to_string_lossy());
            let hb = gtk::Box::new(gtk::Orientation::Horizontal, 12);
            let gl = label(&g, &["glyph"], 0.5);
            gl.set_size_request(40, -1);
            hb.append(&gl);
            let vb = gtk::Box::new(gtk::Orientation::Vertical, 2);
            vb.set_valign(gtk::Align::Center);
            vb.append(&cut(&name, &["fname"]));
            let meta = if p == Path::new("/media/sdcard") && !card_mounted() {
                "Lent to a computer (USB drive)".to_string()
            } else if p == Path::new("/media/sdcard") || p == Path::new("/") {
                space(&p).map(|(f, t)| format!("{} free of {}", files::human_size(f), files::human_size(t))).unwrap_or_default()
            } else {
                shown(&p)
            };
            vb.append(&label(&meta, &["fmeta"], 0.0));
            hb.append(&vb);
            row.set_child(Some(&hb));
            self.places.append(&row);
        }
    }

    fn show_trash(self: &Rc<Self>) {
        clear_list(&self.trash_list);
        clear_box(&self.trash_actions);
        let items = files::trashed();
        self.trash_chosen.borrow_mut().retain(|p| items.iter().any(|i| &i.path == p));
        self.trash_empty.set_visible(items.is_empty());
        let n = self.trash_chosen.borrow().len();
        if n > 0 {
            let restore = button("Restore");
            restore.connect_clicked(weak!(self, u, {
                let items: Vec<(PathBuf, PathBuf)> = files::trashed().into_iter().filter(|t| u.trash_chosen.borrow().contains(&t.path)).map(|t| (t.path, t.original)).collect();
                u.trash_chosen.borrow_mut().clear();
                u.start(Op::Restore(items), "Restoring");
            }));
            let forget = button("Delete for good").with_kind("destructive");
            forget.connect_clicked(weak!(self, u, {
                let items: Vec<PathBuf> = u.trash_chosen.borrow().iter().cloned().collect();
                let n = items.len();
                let w2 = Rc::downgrade(&u);
                u.win.confirm(
                    &format!("Delete {} for good?", if n == 1 { "this item".to_string() } else { format!("these {n} items") }),
                    "They can't be brought back.",
                    "Delete",
                    true,
                    move || {
                        if let Some(u) = w2.upgrade() {
                            u.trash_chosen.borrow_mut().clear();
                            u.start(Op::Purge(items.clone()), "Deleting");
                        }
                    },
                );
            }));
            self.trash_actions.append(&restore);
            self.trash_actions.append(&forget);
        } else if !items.is_empty() {
            let empty = button("Empty the trash").with_kind("destructive");
            empty.connect_clicked(weak!(self, u, {
                let all: Vec<PathBuf> = files::trashed().into_iter().map(|t| t.path).collect();
                let n = all.len();
                let w2 = Rc::downgrade(&u);
                u.win.confirm(&format!("Empty the trash ({n})?"), "Everything in it is deleted for good.", "Empty", true, move || {
                    if let Some(u) = w2.upgrade() {
                        u.start(Op::Purge(all.clone()), "Emptying the trash");
                    }
                });
            }));
            self.trash_actions.append(&empty);
        }
        for t in &items {
            let row = gtk::ListBoxRow::new();
            row.set_widget_name(&t.path.to_string_lossy());
            let chosen = self.trash_chosen.borrow().contains(&t.path);
            if chosen {
                row.add_css_class("chosen");
            }
            let hb = gtk::Box::new(gtk::Orientation::Horizontal, 12);
            let gl = label(if chosen { "☑" } else { "☐" }, &["check"], 0.5);
            gl.set_size_request(40, -1);
            hb.append(&gl);
            let vb = gtk::Box::new(gtk::Orientation::Vertical, 2);
            vb.set_hexpand(true);
            vb.set_valign(gtk::Align::Center);
            vb.append(&cut(&format!("{}{}", if t.folder { "📁 " } else { "" }, files::name_of(&t.original)), &["fname"]));
            let when = t.deleted.replace('T', " ");
            vb.append(&cut(&format!("{} · from {} · {}", files::human_size(t.size), shown(t.original.parent().unwrap_or(Path::new("/"))), when.get(..16).unwrap_or(&when)), &["fmeta"]));
            hb.append(&vb);
            row.set_child(Some(&hb));
            self.trash_list.append(&row);
        }
        self.bars();
    }
}

fn main() -> glib::ExitCode {
    app::run("org.titan.files", Some("titan-files"), |application| {
        let ui = Ui::new(application);
        let win = ui.win.clone();
        unsafe { win.set_data("ui", ui) };
        win
    })
}
