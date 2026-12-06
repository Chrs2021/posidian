//! titan-web: the Titan Pocket's browser (GTK 4, titan-ui) around Chromium.
//!
//! Chromium draws the web; this app draws everything else: a bar at the bottom (Back, the
//! address pill, the tabs, the menu: 88 px targets for a shaky hand) and, in its own window, the
//! address page, the tabs and the menu (no popovers). Chromium runs in kiosk mode (no UI of its
//! own) as the browser user through titan-chromium, driven over the DevTools protocol on a pipe
//! (cdp.rs): tabs, navigation, titles and addresses, screenshots for the tab cards.
//!
//! The two windows are put together by titan-comp (its page.rs): told on its page socket that
//! Chromium's window (app_id titan-web-page) is this window's page and where it goes, it keeps it
//! just above this one, over the area above the bar; `show 0` hides it while a page of ours is
//! up. Keys typed on the page go to Chromium; a script in each page hands Ctrl+L / F6 (address),
//! Ctrl+T, Ctrl+W, Alt+Left/Right and F5 to us through a binding.

mod cdp;
mod store;

use base64::Engine as _;
use gtk::{gdk, glib, pango, prelude::*};
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    io::Write,
    os::unix::net::UnixStream,
    rc::Rc,
};
use store::{Store, site, to_url};
use titan_ui::{
    app, assets,
    frame::{self, AppWindow},
    glass::GlassButton,
    theme, water,
};

const ENGINE: &str = "/usr/local/bin/titan-chromium";
const PROFILE: &str = "/var/lib/browser/.titan/web";
/// Chromium's --class: its window's app_id, which titan-comp takes as this window's page
const PAGE_ID: &str = "titan-web-page";
/// the status bar's strip at the top, the bar at the bottom
const BAR_H: i32 = 88;
const BAR_BOTTOM: i32 = 12;
const BAR_GAP: i32 = 8;

const CSS: &str = "
.wtitle { font-size: 20px; }
.wurl { font-size: 15px; color: rgba(255, 255, 255, 0.70); }
.status { font-size: 20px; color: rgba(255, 255, 255, 0.80); }
entry.addr { min-height: 64px; font-size: 22px; }
list row { min-height: 76px; padding: 0 10px; }
.card { border-radius: 18px; background: rgba(255, 255, 255, 0.08); padding: 8px; }
.card.current { box-shadow: inset 0 0 0 3px #FFD24A; }
.thumb { border-radius: 12px; background: rgba(255, 255, 255, 0.10); }
.cardtitle { font-size: 16px; }
";

// 24-unit stroke icons the theme doesn't have
const ICON_TABS: &str = "M8 8h12v12H8zM4 16V4h12";
const ICON_STAR: &str = "M12 3l2.8 5.8 6.2.9-4.5 4.4 1.1 6.3L12 17.4l-5.6 3 1.1-6.3L3 9.7l6.2-.9z";
const ICON_GLOBE: &str = "M21 12a9 9 0 1 1-18 0a9 9 0 0 1 18 0zM3 12h18M12 3c3 3 3 15 0 18M12 3c-3 3-3 15 0 18";

/// what each page runs: some keys go to the bar's actions (a binding, titanWeb)
const KEYS_JS: &str = r#"(() => { if (window.__titanWeb) return; window.__titanWeb = 1;
addEventListener('keydown', e => { const k = (e.key || '').toLowerCase(); let a = null;
 if ((e.ctrlKey && k === 'l') || k === 'f6') a = 'address';
 else if (e.ctrlKey && k === 't') a = 'newtab';
 else if (e.ctrlKey && k === 'w') a = 'close';
 else if (e.altKey && k === 'arrowleft') a = 'back';
 else if (e.altKey && k === 'arrowright') a = 'forward';
 else if (k === 'f5' || (e.ctrlKey && k === 'r')) a = 'reload';
 if (a && window.titanWeb) { e.preventDefault(); e.stopPropagation(); window.titanWeb(a); } }, true); })()"#;

#[derive(Clone, Debug, Default)]
struct Tab {
    id: String,
    session: Option<String>,
    title: String,
    url: String,
    loading: bool,
    opener: Option<String>,
    thumb: Option<gdk::Texture>,
}

struct Web {
    win: AppWindow,
    stack: gtk::Stack,
    status: gtk::Label,
    retry: GlassButton,
    back_btn: GlassButton,
    pill: GlassButton,
    tabs_btn: GlassButton,
    entry: gtk::Entry,
    suggestions: gtk::ListBox,
    tab_grid: gtk::FlowBox,
    bookmark_btn: GlassButton,
    desktop_btn: GlassButton,
    size_choice: frame::Choice,
    bookmarks: gtk::ListBox,
    engine: RefCell<Option<Rc<cdp::Engine>>>,
    tabs: RefCell<Vec<Tab>>,
    active: RefCell<Option<String>>,
    /// the tabs to open once the browser is up (the last session), and which was in front
    restore: RefCell<Option<(Vec<String>, usize)>>,
    comp: RefCell<Option<UnixStream>>,
    store: RefCell<Store>,
    /// Chromium's own user agent (Browser.getVersion), and its major version
    agent: RefCell<(String, String)>,
    page: Cell<bool>,
    quitting: Cell<bool>,
    /// the back swipe has gone far on a tab with nothing to go back to: the tick was given,
    /// letting go closes the browser
    swipe_warned: Cell<bool>,
}

fn text(s: &str, css: &[&str], xalign: f32) -> gtk::Label {
    let l = theme::label(s, css, xalign);
    l.set_ellipsize(pango::EllipsizeMode::End);
    l
}

fn clear(lb: &gtk::ListBox) {
    while let Some(c) = lb.first_child() {
        lb.remove(&c);
    }
}

/// a list row: a title over an address
fn entry_row(title: &str, url: &str) -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Vertical, 2);
    b.set_valign(gtk::Align::Center);
    b.set_margin_top(6);
    b.set_margin_bottom(6);
    b.append(&text(if title.is_empty() { url } else { title }, &["wtitle"], 0.0));
    b.append(&text(url, &["wurl"], 0.0));
    b
}

/// the pill's words: what's loading, or the site (the title for a page without one)
fn pill_text(t: Option<&Tab>) -> String {
    let Some(t) = t else { return "Search or address".into() };
    if !store::worth_keeping(&t.url) {
        return "Search or address".into();
    }
    let s = site(&t.url);
    let s = if s.is_empty() { t.title.clone() } else { s };
    let mut s: String = s.chars().take(30).collect();
    if t.loading {
        s = format!("{s}  ···");
    }
    s
}

/// The history entry Back goes to: the last one before the current that isn't blank (a tab
/// opened with a session's address first held about:blank: going back there showed an empty,
/// black page). None: nothing to go back to.
fn back_entry(h: &Value) -> Option<Value> {
    let i = h["currentIndex"].as_i64()?.max(0) as usize;
    let entries = h["entries"].as_array()?;
    entries[..i.min(entries.len())]
        .iter()
        .rev()
        .find(|e| !e["url"].as_str().unwrap_or("").starts_with("about:blank"))
        .map(|e| e["id"].clone())
}

/// Chromium's profile; TITAN_WEB_PROFILE: another (tests beside a running browser)
fn profile_dir() -> String {
    std::env::var("TITAN_WEB_PROFILE").unwrap_or_else(|_| PROFILE.into())
}

/// The text size as Chromium's own zoom (Ctrl+Plus's): the profile's default zoom level,
/// log base 1.2 of the factor, in Default/Preferences, which Chromium reads as it starts.
/// Pages are laid out narrower and drawn bigger, filling the page's place (DevTools' device
/// emulation scale was tried first: on real sites Chromium drew the page at its CSS size in
/// the corner). Written as the browser user's, Chromium not running.
fn set_default_zoom(profile: &str, scale: f64) {
    let dir = std::path::Path::new(profile).join("Default");
    let file = dir.join("Preferences");
    let mut v: Value = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_else(|| json!({}));
    if !v.is_object() {
        v = json!({});
    }
    let level = scale.ln() / 1.2f64.ln();
    if !v["partition"].is_object() {
        v["partition"] = json!({});
    }
    if !v["partition"]["default_zoom_level"].is_object() {
        v["partition"]["default_zoom_level"] = json!({});
    }
    v["partition"]["default_zoom_level"]["x"] = json!(level);
    let (uid, gid) = browser_ids();
    let _ = std::fs::create_dir_all(&dir);
    for d in [std::path::Path::new(profile), dir.as_path()] {
        let c = std::ffi::CString::new(d.to_string_lossy().as_bytes()).unwrap_or_default();
        unsafe { libc::chown(c.as_ptr(), uid, gid) };
    }
    let tmp = dir.join("Preferences.titan-web");
    if std::fs::write(&tmp, v.to_string()).is_ok() {
        let c = std::ffi::CString::new(tmp.to_string_lossy().as_bytes()).unwrap_or_default();
        unsafe { libc::chown(c.as_ptr(), uid, gid) };
        let _ = std::fs::rename(&tmp, &file);
    }
}

/// the browser user's uid and gid (titan-chromium runs Chromium as it)
fn browser_ids() -> (libc::uid_t, libc::gid_t) {
    let name = std::ffi::CString::new("browser").unwrap();
    let pw = unsafe { libc::getpwnam(name.as_ptr()) };
    if pw.is_null() { (0, 0) } else { unsafe { ((*pw).pw_uid, (*pw).pw_gid) } }
}

/// the page's place: under the status bar, over the bar
fn page_size() -> (i32, i32) {
    (720, 720 - BAR_BOTTOM - BAR_H - BAR_GAP - frame::edge_top())
}

/// the mobile user agent for Chromium's own (reduced) one: Android, "Mobile"
fn mobile_agent(major: &str) -> String {
    format!("Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{major}.0.0.0 Mobile Safari/537.36")
}

impl Web {
    fn new(application: &gtk::Application) -> Rc<Web> {
        let win = AppWindow::new(application, "Web", None, None);
        theme::add_css(&WidgetExt::display(&win), CSS);
        let store = Store::open();

        // browsing: the page's place (Chromium's window covers it) and the bar
        let browse = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let hole = gtk::Box::new(gtk::Orientation::Vertical, 14);
        hole.set_vexpand(true);
        hole.set_valign(gtk::Align::Center);
        let status = text("Starting the browser…", &["status"], 0.5);
        status.set_wrap(true);
        status.set_ellipsize(pango::EllipsizeMode::None);
        let retry = GlassButton::new(Some("Start again")).with_height(76).with_text_size(20).with_kind("suggested");
        retry.set_halign(gtk::Align::Center);
        retry.set_visible(false);
        hole.append(&status);
        hole.append(&retry);
        let spacer = gtk::Box::new(gtk::Orientation::Vertical, 0);
        spacer.set_vexpand(true);
        spacer.append(&hole);
        browse.append(&spacer);
        let bar = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        bar.set_margin_bottom(BAR_BOTTOM);
        let back_btn = GlassButton::new(None).with_icon(assets::icon("back")).with_height(BAR_H);
        back_btn.set_size_request(BAR_H, BAR_H);
        let pill = GlassButton::new(Some("Search or address")).with_icon(assets::icon("search")).with_height(BAR_H).with_text_size(20);
        pill.set_hexpand(true);
        let tabs_btn = GlassButton::new(Some("1")).with_icon(ICON_TABS).with_height(BAR_H).with_text_size(20);
        tabs_btn.set_size_request(112, BAR_H);
        let menu_btn = GlassButton::new(None).with_icon(assets::icon("more")).with_height(BAR_H);
        menu_btn.set_size_request(BAR_H, BAR_H);
        bar.append(&back_btn);
        bar.append(&pill);
        bar.append(&tabs_btn);
        bar.append(&menu_btn);
        browse.append(&bar);

        // the address page: what's typed, and what it could be
        let apage = gtk::Box::new(gtk::Orientation::Vertical, 10);
        apage.set_margin_bottom(14);
        let entry = gtk::Entry::new();
        entry.add_css_class("addr");
        entry.set_placeholder_text(Some("Search or type an address"));
        entry.set_input_hints(gtk::InputHints::NO_SPELLCHECK | gtk::InputHints::LOWERCASE);
        entry.set_input_purpose(gtk::InputPurpose::Url);
        apage.append(&entry);
        let suggestions = gtk::ListBox::new();
        suggestions.set_selection_mode(gtk::SelectionMode::None);
        suggestions.set_activate_on_single_click(true);
        apage.append(&suggestions);
        let address_page = frame::scroll(&apage, water::ACCENT);

        // the tabs: a card each, two to a row
        let tpage = gtk::Box::new(gtk::Orientation::Vertical, 12);
        tpage.set_margin_bottom(14);
        let new_tab = GlassButton::new(Some("New tab")).with_icon(assets::icon("plus")).with_height(76).with_text_size(20).with_kind("suggested");
        tpage.append(&new_tab);
        let tab_grid = gtk::FlowBox::new();
        tab_grid.set_selection_mode(gtk::SelectionMode::None);
        tab_grid.set_min_children_per_line(2);
        tab_grid.set_max_children_per_line(2);
        tab_grid.set_homogeneous(true);
        tab_grid.set_row_spacing(12);
        tab_grid.set_column_spacing(12);
        tpage.append(&tab_grid);
        let tabs_page = frame::scroll(&tpage, water::ACCENT);

        // the menu: big buttons, a row each
        let mpage = gtk::Box::new(gtk::Orientation::Vertical, 10);
        mpage.set_margin_bottom(14);
        let big = |label: &str, icon: &str| {
            let b = GlassButton::new(Some(label)).with_icon(icon).with_height(76).with_text_size(20);
            mpage.append(&b);
            b
        };
        let fwd_btn = big("Forward", assets::icon("forward"));
        let reload_btn = big("Reload", assets::icon("refresh"));
        let bookmark_btn = big("Bookmark this page", ICON_STAR);
        let bookmarks_btn = big("Bookmarks", ICON_STAR);
        let desktop_btn = GlassButton::new(Some("Desktop sites")).with_icon(ICON_GLOBE).with_height(76).with_text_size(20).with_toggle(!store.mobile);
        mpage.append(&desktop_btn);
        mpage.append(&frame::section("Text size"));
        let sel = if store.scale < 1.1 { 0 } else if store.scale < 1.4 { 1 } else { 2 };
        let size_choice = frame::Choice::new(&["Small", "Medium", "Large"], sel, true, 64, 19);
        mpage.append(&size_choice);
        let chromium_btn = big("Open in Chromium", ICON_GLOBE);
        let close_btn = big("Close this tab", assets::icon("close"));
        let clear_btn = big("Clear history", assets::icon("trash"));
        let menu_page = frame::scroll(&mpage, water::ACCENT);

        // the bookmarks
        let bpage = gtk::Box::new(gtk::Orientation::Vertical, 10);
        bpage.set_margin_bottom(14);
        let bookmarks = gtk::ListBox::new();
        bookmarks.set_selection_mode(gtk::SelectionMode::None);
        bookmarks.set_activate_on_single_click(true);
        bpage.append(&bookmarks);
        let bookmarks_page = frame::scroll(&bpage, water::ACCENT);

        let stack = gtk::Stack::new();
        stack.set_transition_type(gtk::StackTransitionType::Crossfade);
        stack.set_transition_duration(120);
        stack.set_vexpand(true);
        stack.add_named(&browse, Some("browse"));
        stack.add_named(&address_page, Some("address"));
        stack.add_named(&tabs_page, Some("tabs"));
        stack.add_named(&menu_page, Some("menu"));
        stack.add_named(&bookmarks_page, Some("bookmarks"));
        win.body().append(&stack);
        win.header().set_visible(false);

        let w = Rc::new(Web {
            win,
            stack,
            status,
            retry,
            back_btn,
            pill,
            tabs_btn,
            entry,
            suggestions,
            tab_grid,
            bookmark_btn,
            desktop_btn,
            size_choice,
            bookmarks,
            engine: RefCell::new(None),
            tabs: RefCell::new(Vec::new()),
            active: RefCell::new(None),
            restore: RefCell::new(None),
            comp: RefCell::new(None),
            store: RefCell::new(store),
            agent: RefCell::new((String::new(), "156".into())),
            page: Cell::new(true),
            quitting: Cell::new(false),
            swipe_warned: Cell::new(false),
        });

        macro_rules! on {
            ($btn:expr, $w:ident => $body:expr) => {{
                let weak = Rc::downgrade(&w);
                $btn.connect_clicked(move |_| {
                    if let Some($w) = weak.upgrade() {
                        $body;
                    }
                });
            }};
        }
        on!(w.back_btn, w => w.back());
        on!(w.pill, w => w.show("address"));
        on!(w.tabs_btn, w => w.show("tabs"));
        on!(menu_btn, w => w.show("menu"));
        on!(new_tab, w => w.new_tab());
        on!(fwd_btn, w => { w.forward(); w.show("browse") });
        on!(reload_btn, w => { w.reload(); w.show("browse") });
        on!(w.bookmark_btn, w => w.toggle_bookmark());
        on!(bookmarks_btn, w => w.show("bookmarks"));
        on!(chromium_btn, w => w.open_in_chromium());
        on!(close_btn, w => { if let Some(id) = w.active_id() { w.close_tab(&id) } w.show("browse") });
        on!(clear_btn, w => { w.store.borrow_mut().clear_history(); w.show("browse") });
        on!(w.retry, w => w.start_engine());
        let weak = Rc::downgrade(&w);
        w.desktop_btn.connect_toggled(move |_, on| {
            if let Some(w) = weak.upgrade() {
                w.set_mobile(!on);
            }
        });
        let weak = Rc::downgrade(&w);
        w.size_choice.connect_changed(move |_, i| {
            if let Some(w) = weak.upgrade() {
                w.set_scale([1.0, 1.25, 1.5][i.min(2)]);
            }
        });
        let weak = Rc::downgrade(&w);
        w.entry.connect_changed(move |e| {
            if let Some(w) = weak.upgrade() {
                w.fill_suggestions(&e.text());
            }
        });
        let weak = Rc::downgrade(&w);
        w.entry.connect_activate(move |e| {
            if let Some(w) = weak.upgrade() {
                let t = e.text().to_string();
                if !t.trim().is_empty() {
                    w.go(&t);
                }
            }
        });
        let weak = Rc::downgrade(&w);
        w.win.header().set_on_back(move || {
            if let Some(w) = weak.upgrade() {
                match w.stack.visible_child_name().as_deref() {
                    Some("bookmarks") => w.show("menu"),
                    _ => w.show("browse"),
                }
            }
        });

        w.connect_comp();
        w.start_engine();
        w
    }

    // ---- titan-comp: where the page goes, and whether it shows ----

    fn connect_comp(self: &Rc<Self>) {
        let dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
        let path = std::env::var("TITAN_COMP_PAGE_SOCK").unwrap_or_else(|_| format!("{dir}/titan-comp-page.sock"));
        match UnixStream::connect(&path) {
            Ok(s) => {
                // titan-comp's word on the back swipe over the page (its page.rs)
                if let Ok(mut r) = s.try_clone() {
                    let _ = r.set_nonblocking(true);
                    let fd = std::os::fd::AsRawFd::as_raw_fd(&r);
                    let weak = Rc::downgrade(self);
                    let mut buf: Vec<u8> = Vec::new();
                    glib::unix_fd_add_local(fd, glib::IOCondition::IN | glib::IOCondition::HUP, move |_, _| {
                        let Some(w) = weak.upgrade() else { return glib::ControlFlow::Break };
                        let mut b = [0u8; 256];
                        match std::io::Read::read(&mut r, &mut b) {
                            Ok(0) => return glib::ControlFlow::Break,
                            Ok(n) => buf.extend_from_slice(&b[..n]),
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                            Err(_) => return glib::ControlFlow::Break,
                        }
                        while let Some(i) = buf.iter().position(|c| *c == b'\n') {
                            let line: Vec<u8> = buf.drain(..=i).collect();
                            match String::from_utf8_lossy(&line).trim() {
                                "swipe far" => w.swipe(true),
                                "swipe near" => w.swipe_warned.set(false),
                                "swipe done" => w.swipe(false),
                                _ => {}
                            }
                        }
                        glib::ControlFlow::Continue
                    });
                }
                self.comp.replace(Some(s));
                let (w, h) = page_size();
                self.to_comp(&format!("page {PAGE_ID} 0 {} {w} {h}", frame::edge_top()));
                self.to_comp("show 1");
            }
            Err(e) => eprintln!("titan-web: {path}: {e} (not under titan-comp: the page can't be placed)"),
        }
    }

    fn to_comp(&self, line: &str) {
        let mut c = self.comp.borrow_mut();
        if let Some(s) = c.as_mut()
            && s.write_all(format!("{line}\n").as_bytes()).is_err()
        {
            *c = None;
        }
    }

    fn set_page_shown(&self, on: bool) {
        if self.page.replace(on) != on {
            self.to_comp(if on { "show 1" } else { "show 0" });
        }
    }

    // ---- the browser ----

    fn engine(&self) -> Option<Rc<cdp::Engine>> {
        self.engine.borrow().clone().filter(|e| e.alive())
    }

    fn call(&self, session: Option<&str>, method: &str, params: Value) {
        if let Some(e) = self.engine() {
            e.call(session, method, params, None);
        }
    }

    fn call_then<F: FnOnce(&Rc<Web>, Result<Value, String>) + 'static>(self: &Rc<Self>, session: Option<&str>, method: &str, params: Value, f: F) {
        let Some(e) = self.engine() else { return };
        let weak = Rc::downgrade(self);
        e.call(session, method, params, Some(Box::new(move |r| {
            if let Some(w) = weak.upgrade() {
                f(&w, r)
            }
        })));
    }

    fn start_engine(self: &Rc<Self>) {
        if self.engine().is_some() {
            return;
        }
        self.tabs.borrow_mut().clear();
        self.active.replace(None);
        if self.restore.borrow().is_none() {
            let s = self.store.borrow().session();
            self.restore.replace(Some(s));
        }
        self.status.set_text("Starting the browser…");
        self.retry.set_visible(false);
        set_default_zoom(&profile_dir(), self.store.borrow().scale);
        let args: Vec<String> = vec![
            format!("--user-data-dir={}", profile_dir()),
            "--kiosk".into(),
            format!("--class={PAGE_ID}"),
            "--remote-debugging-pipe".into(),
            // no theme extension: in kiosk mode its "Installed theme" bar would show on the page
            // (titan-chromium reads TITAN_CHROMIUM_THEME)
            // GPU compositing shows stale frames with Mesa 22.3's Panfrost (private/titan-web.md)
            "--disable-gpu-compositing".into(),
            "--no-first-run".into(),
            "--noerrdialogs".into(),
            "--hide-crash-restore-bubble".into(),
            "--enable-features=OverlayScrollbar".into(),
            "about:blank".into(),
        ];
        let program = std::env::var("TITAN_WEB_ENGINE").unwrap_or_else(|_| ENGINE.into());
        let (weak, weak2) = (Rc::downgrade(self), Rc::downgrade(self));
        let on_event: cdp::OnEvent = Box::new(move |m, p, s| {
            if let Some(w) = weak.upgrade() {
                w.on_event(m, p, s);
            }
        });
        let on_exit: Box<dyn Fn()> = Box::new(move || {
            if let Some(w) = weak2.upgrade() {
                w.engine_gone();
            }
        });
        match cdp::Engine::start(&program, &args, on_event, on_exit) {
            Ok(e) => {
                self.engine.replace(Some(e));
                self.call_then(None, "Browser.getVersion", json!({}), |w, r| {
                    if let Ok(v) = r {
                        let ua = v["userAgent"].as_str().unwrap_or("").to_string();
                        let major = v["product"].as_str().and_then(|p| p.split('/').nth(1)).and_then(|v| v.split('.').next()).unwrap_or("156").to_string();
                        w.agent.replace((ua, major));
                    }
                });
                self.call(None, "Target.setDiscoverTargets", json!({ "discover": true }));
                self.call(None, "Target.setAutoAttach", json!({ "autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true }));
            }
            Err(e) => {
                self.status.set_text(&format!("The browser didn't start: {e}"));
                self.retry.set_visible(true);
            }
        }
    }

    fn engine_gone(self: &Rc<Self>) {
        self.save_session();
        self.engine.replace(None);
        self.tabs.borrow_mut().clear();
        self.active.replace(None);
        if self.quitting.get() {
            return;
        }
        self.status.set_text("The browser stopped.");
        self.retry.set_visible(true);
        self.show("browse");
        self.update_bar();
    }

    /// a new tab's session: the keys script, the user agent, then it may run
    fn setup_session(&self, sid: &str) {
        self.call(Some(sid), "Page.enable", json!({}));
        self.call(Some(sid), "Runtime.addBinding", json!({ "name": "titanWeb" }));
        self.call(Some(sid), "Page.addScriptToEvaluateOnNewDocument", json!({ "source": KEYS_JS }));
        self.call(Some(sid), "Runtime.evaluate", json!({ "expression": KEYS_JS }));
        self.apply_agent(sid);
        self.call(Some(sid), "Runtime.runIfWaitingForDebugger", json!({}));
    }

    fn apply_agent(&self, sid: &str) {
        let (ua, major) = self.agent.borrow().clone();
        if self.store.borrow().mobile {
            let meta = json!({ "brands": [{ "brand": "Chromium", "version": major }], "fullVersion": format!("{major}.0.0.0"),
                "platform": "Android", "platformVersion": "10", "architecture": "", "model": "K", "mobile": true });
            self.call(Some(sid), "Emulation.setUserAgentOverride", json!({ "userAgent": mobile_agent(&major), "userAgentMetadata": meta }));
        } else if !ua.is_empty() {
            self.call(Some(sid), "Emulation.setUserAgentOverride", json!({ "userAgent": ua }));
        }
    }

    fn on_event(self: &Rc<Self>, m: &str, p: &Value, session: Option<&str>) {
        match m {
            "Target.attachedToTarget" => {
                let info = &p["targetInfo"];
                let sid = p["sessionId"].as_str().unwrap_or("").to_string();
                if info["type"] != "page" {
                    // not a tab (Chromium's own pages, workers): let it run, unwatched
                    self.call(Some(&sid), "Runtime.runIfWaitingForDebugger", json!({}));
                    return;
                }
                let id = info["targetId"].as_str().unwrap_or("").to_string();
                let opener = info["openerId"].as_str().map(str::to_string);
                let first = self.tabs.borrow().is_empty();
                {
                    let mut tabs = self.tabs.borrow_mut();
                    let t = Tab {
                        id: id.clone(),
                        session: Some(sid.clone()),
                        title: info["title"].as_str().unwrap_or("").to_string(),
                        url: info["url"].as_str().unwrap_or("").to_string(),
                        opener: opener.clone(),
                        ..Default::default()
                    };
                    match tabs.iter_mut().find(|t| t.id == id) {
                        Some(old) => *old = t,
                        None => tabs.push(t),
                    }
                }
                self.setup_session(&sid);
                // a tab a page opened (a link to a new window) comes to the front, as Chromium shows it
                if self.active.borrow().is_none() || opener.is_some() {
                    self.active.replace(Some(id.clone()));
                }
                if first {
                    self.status.set_text("");
                    self.restore_session(&sid);
                }
                self.update_bar();
            }
            "Target.targetInfoChanged" => {
                let info = &p["targetInfo"];
                let id = info["targetId"].as_str().unwrap_or("");
                let (url, title) = (info["url"].as_str().unwrap_or(""), info["title"].as_str().unwrap_or(""));
                let mut changed = false;
                if let Some(t) = self.tabs.borrow_mut().iter_mut().find(|t| t.id == id) {
                    changed = t.url != url;
                    t.url = url.to_string();
                    t.title = title.to_string();
                }
                if changed {
                    self.save_session();
                }
                self.update_bar();
            }
            "Target.targetDestroyed" | "Target.detachedFromTarget" => {
                let id = p["targetId"].as_str().map(str::to_string).or_else(|| {
                    let sid = p["sessionId"].as_str()?;
                    self.tabs.borrow().iter().find(|t| t.session.as_deref() == Some(sid)).map(|t| t.id.clone())
                });
                let Some(id) = id else { return };
                let (i, opener) = {
                    let tabs = self.tabs.borrow();
                    let Some(i) = tabs.iter().position(|t| t.id == id) else { return };
                    (i, tabs[i].opener.clone())
                };
                self.tabs.borrow_mut().remove(i);
                if self.active.borrow().as_deref() == Some(id.as_str()) {
                    let next = {
                        let tabs = self.tabs.borrow();
                        opener.filter(|o| tabs.iter().any(|t| &t.id == o)).or_else(|| tabs.get(i.min(tabs.len().saturating_sub(1))).map(|t| t.id.clone()))
                    };
                    self.active.replace(None);
                    match next {
                        Some(n) => self.activate(&n),
                        None if !self.quitting.get() && self.engine().is_some() => self.new_tab(),
                        None => {}
                    }
                }
                self.save_session();
                self.update_bar();
                if self.stack.visible_child_name().as_deref() == Some("tabs") {
                    self.fill_tabs();
                }
            }
            "Page.frameStartedLoading" | "Page.frameStoppedLoading" => {
                let loading = m == "Page.frameStartedLoading";
                let frame = p["frameId"].as_str().unwrap_or("");
                let mut visit = None;
                if let Some(t) = self.tabs.borrow_mut().iter_mut().find(|t| t.session.as_deref() == session && t.id == frame) {
                    t.loading = loading;
                    if !loading {
                        visit = Some((t.url.clone(), t.title.clone()));
                    }
                }
                if let Some((u, t)) = visit {
                    self.store.borrow_mut().visited(&u, &t);
                }
                self.update_bar();
            }
            "Runtime.bindingCalled" if p["name"] == "titanWeb" => match p["payload"].as_str().unwrap_or("") {
                "address" => self.show("address"),
                "newtab" => self.new_tab(),
                "close" => {
                    if let Some(id) = self.active_id() {
                        self.close_tab(&id)
                    }
                }
                "back" => self.back(),
                "forward" => self.forward(),
                "reload" => self.reload(),
                _ => {}
            },
            _ => {}
        }
    }

    /// the first tab is up: the last session's tabs come back into it and after it
    fn restore_session(self: &Rc<Self>, first_sid: &str) {
        let Some((urls, active)) = self.restore.take() else { return };
        if urls.is_empty() {
            // nothing to come back to: what to open?
            self.show("address");
            return;
        }
        self.call(Some(first_sid), "Page.navigate", json!({ "url": urls[0] }));
        for u in urls.iter().skip(1) {
            self.call(None, "Target.createTarget", json!({ "url": u, "background": true }));
        }
        if active > 0 {
            // the one in front once they're all there
            let weak = Rc::downgrade(self);
            glib::timeout_add_local_once(std::time::Duration::from_millis(1500), move || {
                if let Some(w) = weak.upgrade() {
                    let id = w.tabs.borrow().get(active).map(|t| t.id.clone());
                    if let Some(id) = id {
                        w.activate(&id);
                    }
                }
            });
        } else {
            let id = self.tabs.borrow().first().map(|t| t.id.clone());
            if let Some(id) = id {
                self.activate(&id);
            }
        }
    }

    fn save_session(&self) {
        let tabs = self.tabs.borrow();
        if tabs.is_empty() {
            return; // the browser gone: what was saved stays
        }
        let active = self.active.borrow().clone();
        let keep: Vec<&Tab> = tabs.iter().filter(|t| store::worth_keeping(&t.url)).collect();
        let urls: Vec<String> = keep.iter().map(|t| t.url.clone()).collect();
        let a = keep.iter().position(|t| Some(&t.id) == active.as_ref()).unwrap_or(0);
        self.store.borrow().save_session(&urls, a);
    }

    fn active_id(&self) -> Option<String> {
        self.active.borrow().clone()
    }

    fn active_tab(&self) -> Option<Tab> {
        let id = self.active_id()?;
        self.tabs.borrow().iter().find(|t| t.id == id).cloned()
    }

    fn active_session(&self) -> Option<String> {
        self.active_tab().and_then(|t| t.session)
    }

    fn update_bar(&self) {
        let t = self.active_tab();
        self.pill.set_label(Some(&pill_text(t.as_ref())));
        self.tabs_btn.set_label(Some(&self.tabs.borrow().len().max(1).to_string()));
    }

    // ---- what the bar and the pages do ----

    /// one of the app's pages: "browse" (the web, the bar) or a picker over the hidden page
    fn show(self: &Rc<Self>, name: &str) {
        if name == "browse" {
            self.win.header().set_visible(false);
            self.stack.set_visible_child_name("browse");
            self.set_page_shown(true);
            return;
        }
        // the tab cards want a picture of the page in front, taken while it shows
        if name == "tabs" && self.page.get() && let Some(sid) = self.active_session() {
            let id = self.active_id().unwrap_or_default();
            self.call_then(Some(&sid), "Page.captureScreenshot", json!({ "format": "jpeg", "quality": 55, "optimizeForSpeed": true }), move |w, r| {
                if let Some(tex) = r.ok().and_then(|v| v["data"].as_str().map(str::to_string)).and_then(|d| base64::engine::general_purpose::STANDARD.decode(d).ok()).and_then(|b| gdk::Texture::from_bytes(&glib::Bytes::from_owned(b)).ok()) {
                    if let Some(t) = w.tabs.borrow_mut().iter_mut().find(|t| t.id == id) {
                        t.thumb = Some(tex);
                    }
                }
                w.show_picker("tabs");
            });
            return;
        }
        self.show_picker(name);
    }

    fn show_picker(self: &Rc<Self>, name: &str) {
        let h = self.win.header();
        match name {
            "address" => {
                h.set_title("Go to");
                let url = self.active_tab().map(|t| t.url).filter(|u| store::worth_keeping(u)).unwrap_or_default();
                self.entry.set_text(&url);
                self.fill_suggestions(&url);
            }
            "tabs" => {
                h.set_title("Tabs");
                self.fill_tabs();
            }
            "menu" => {
                h.set_title("Browser");
                let on = self.active_tab().is_some_and(|t| self.store.borrow().is_bookmarked(&t.url));
                self.bookmark_btn.set_label(Some(if on { "Remove bookmark" } else { "Bookmark this page" }));
            }
            "bookmarks" => {
                h.set_title("Bookmarks");
                self.fill_bookmarks();
            }
            _ => {}
        }
        h.set_subtitle(None);
        h.set_visible(true);
        self.set_page_shown(false);
        self.stack.set_visible_child_name(name);
        if name == "address" {
            let e = self.entry.clone();
            glib::idle_add_local_once(move || {
                e.grab_focus();
                e.select_region(0, -1);
            });
        }
    }

    fn fill_suggestions(self: &Rc<Self>, typed: &str) {
        let lb = &self.suggestions;
        clear(lb);
        let t = typed.trim();
        let mut rows: Vec<(String, String, String)> = Vec::new(); // title, shown address, url
        if !t.is_empty() {
            let search = self.store.borrow().search.clone();
            let url = to_url(t, &search);
            if url.starts_with(&search) {
                rows.push((format!("Search for “{t}”"), site(&search), url));
            } else {
                rows.push((format!("Go to {}", site(&url)), url.clone(), url));
            }
        }
        for e in self.store.borrow().suggest(t, 8) {
            rows.push((e.title.clone(), e.url.clone(), e.url));
        }
        for (title, shown, url) in rows {
            let r = gtk::ListBoxRow::new();
            r.set_child(Some(&entry_row(&title, &shown)));
            r.set_widget_name(&url);
            lb.append(&r);
        }
        if lb.first_child().is_none() {
            let r = gtk::ListBoxRow::new();
            r.set_child(Some(&text("Type a search or an address, then Enter", &["wurl"], 0.0)));
            r.set_activatable(false);
            lb.append(&r);
        }
        let weak = Rc::downgrade(self);
        // one handler: rows are rebuilt as the text changes
        if !lb.has_css_class("wired") {
            lb.add_css_class("wired");
            lb.connect_row_activated(move |_, row| {
                if let Some(w) = weak.upgrade() {
                    let url = row.widget_name().to_string();
                    if !url.is_empty() {
                        w.go(&url);
                    }
                }
            });
        }
    }

    fn fill_tabs(self: &Rc<Self>) {
        let grid = &self.tab_grid;
        while let Some(c) = grid.first_child() {
            grid.remove(&c);
        }
        let active = self.active_id();
        for t in self.tabs.borrow().iter() {
            let card = gtk::Box::new(gtk::Orientation::Vertical, 6);
            card.add_css_class("card");
            if Some(&t.id) == active.as_ref() {
                card.add_css_class("current");
            }
            let over = gtk::Overlay::new();
            let pic = gtk::Picture::new();
            pic.add_css_class("thumb");
            pic.set_size_request(312, 251); // the page's shape (720 x 580)
            pic.set_content_fit(gtk::ContentFit::Cover);
            pic.set_can_shrink(true);
            if let Some(tex) = &t.thumb {
                pic.set_paintable(Some(tex));
            }
            over.set_child(Some(&pic));
            if t.thumb.is_none() {
                // only the tab in front can be pictured: the others show their site
                let s = site(&t.url);
                let name = text(if store::worth_keeping(&t.url) { &s } else { "New tab" }, &["wtitle"], 0.5);
                name.set_valign(gtk::Align::Center);
                name.set_margin_start(12);
                name.set_margin_end(12);
                over.add_overlay(&name);
            }
            let x = GlassButton::new(None).with_icon(assets::icon("close")).with_height(64);
            x.set_size_request(64, 64);
            x.set_halign(gtk::Align::End);
            x.set_valign(gtk::Align::Start);
            over.add_overlay(&x);
            card.append(&over);
            let title = if t.title.is_empty() { site(&t.url) } else { t.title.clone() };
            card.append(&text(if title.is_empty() { "New tab" } else { &title }, &["cardtitle"], 0.0));
            let click = gtk::GestureClick::new();
            let (weak, id) = (Rc::downgrade(self), t.id.clone());
            click.connect_released(move |g, _, _, _| {
                g.set_state(gtk::EventSequenceState::Claimed);
                if let Some(w) = weak.upgrade() {
                    w.activate(&id);
                    w.show("browse");
                }
            });
            pic.add_controller(click);
            let (weak, id) = (Rc::downgrade(self), t.id.clone());
            x.connect_clicked(move |_| {
                if let Some(w) = weak.upgrade() {
                    w.close_tab(&id);
                }
            });
            grid.insert(&card, -1);
        }
    }

    fn fill_bookmarks(self: &Rc<Self>) {
        let lb = &self.bookmarks;
        clear(lb);
        let list = self.store.borrow().bookmarks.clone();
        if list.is_empty() {
            let r = gtk::ListBoxRow::new();
            r.set_child(Some(&text("No bookmarks yet: Bookmark this page, in the menu", &["wurl"], 0.0)));
            r.set_activatable(false);
            lb.append(&r);
        }
        for b in list {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            let texts = entry_row(&b.title, &b.url);
            texts.set_hexpand(true);
            row.append(&texts);
            let x = GlassButton::new(None).with_icon(assets::icon("trash")).with_height(64);
            x.set_size_request(64, 64);
            x.set_valign(gtk::Align::Center);
            let (weak, url, title) = (Rc::downgrade(self), b.url.clone(), b.title.clone());
            x.connect_clicked(move |_| {
                if let Some(w) = weak.upgrade() {
                    w.store.borrow_mut().toggle_bookmark(&url, &title);
                    w.fill_bookmarks();
                }
            });
            row.append(&x);
            let r = gtk::ListBoxRow::new();
            r.set_child(Some(&row));
            r.set_widget_name(&b.url);
            lb.append(&r);
        }
        if !lb.has_css_class("wired") {
            lb.add_css_class("wired");
            let weak = Rc::downgrade(self);
            lb.connect_row_activated(move |_, row| {
                if let Some(w) = weak.upgrade() {
                    let url = row.widget_name().to_string();
                    if !url.is_empty() {
                        w.go(&url);
                    }
                }
            });
        }
    }

    /// what was typed or picked, in the tab in front
    fn go(self: &Rc<Self>, typed: &str) {
        let url = to_url(typed, &self.store.borrow().search.clone());
        match self.active_session() {
            Some(sid) => self.call(Some(&sid), "Page.navigate", json!({ "url": url })),
            None => self.call(None, "Target.createTarget", json!({ "url": url })),
        }
        self.show("browse");
    }

    fn back(self: &Rc<Self>) {
        let Some(t) = self.active_tab() else { return };
        let Some(sid) = t.session.clone() else { return };
        self.call_then(Some(&sid.clone()), "Page.getNavigationHistory", json!({}), move |w, r| {
            let Ok(h) = r else { return };
            if let Some(id) = back_entry(&h) {
                w.call(Some(&sid), "Page.navigateToHistoryEntry", json!({ "entryId": id }));
            } else if t.opener.is_some() {
                // the first page of a tab a link opened: back to where it came from
                w.close_tab(&t.id);
            }
        });
    }

    /// The back swipe, a finger moving right over the page (titan-comp reports it): gone far
    /// (`far`) or let go there. With history, Chromium goes back itself, no tick. With nothing
    /// to go back to, going far gives a tick, a warning that letting go closes the browser, and
    /// letting go then does; on a tab a link opened, letting go closes the tab, as Back does.
    fn swipe(self: &Rc<Self>, far: bool) {
        let Some(t) = self.active_tab() else { return };
        let Some(sid) = t.session.clone() else { return };
        self.call_then(Some(&sid), "Page.getNavigationHistory", json!({}), move |w, r| {
            let Ok(h) = r else { return };
            if std::env::var_os("TITAN_WEB_DEBUG").is_some() {
                eprintln!("titan-web: swipe {} at history {} opener {} warned {}", if far { "far" } else { "done" }, h["currentIndex"], t.opener.is_some(), w.swipe_warned.get());
            }
            if back_entry(&h).is_some() {
                w.swipe_warned.set(false);
                return;
            }
            if t.opener.is_some() {
                if !far {
                    w.close_tab(&t.id);
                }
                return;
            }
            if far {
                if !w.swipe_warned.replace(true) {
                    let _ = std::process::Command::new("titan-vibrate").arg("tick").spawn();
                }
            } else if w.swipe_warned.replace(false) {
                w.win.close();
            }
        });
    }

    fn forward(self: &Rc<Self>) {
        let Some(sid) = self.active_session() else { return };
        self.call_then(Some(&sid.clone()), "Page.getNavigationHistory", json!({}), move |w, r| {
            let Ok(h) = r else { return };
            let i = h["currentIndex"].as_i64().unwrap_or(0) as usize;
            if let Some(e) = h["entries"].get(i + 1) {
                w.call(Some(&sid), "Page.navigateToHistoryEntry", json!({ "entryId": e["id"] }));
            }
        });
    }

    fn reload(&self) {
        if let Some(sid) = self.active_session() {
            self.call(Some(&sid), "Page.reload", json!({}));
        }
    }

    fn new_tab(self: &Rc<Self>) {
        self.call_then(None, "Target.createTarget", json!({ "url": "about:blank" }), |w, r| {
            if let Some(id) = r.ok().and_then(|v| v["targetId"].as_str().map(str::to_string)) {
                w.active.replace(Some(id));
                w.update_bar();
            }
            w.show("address");
        });
    }

    fn activate(self: &Rc<Self>, id: &str) {
        self.active.replace(Some(id.to_string()));
        self.call(None, "Target.activateTarget", json!({ "targetId": id }));
        self.update_bar();
        self.save_session();
    }

    fn close_tab(&self, id: &str) {
        self.call(None, "Target.closeTarget", json!({ "targetId": id }));
    }

    fn toggle_bookmark(self: &Rc<Self>) {
        if let Some(t) = self.active_tab().filter(|t| store::worth_keeping(&t.url)) {
            let title = if t.title.is_empty() { site(&t.url) } else { t.title.clone() };
            self.store.borrow_mut().toggle_bookmark(&t.url, &title);
        }
        self.show("browse");
    }

    fn set_mobile(self: &Rc<Self>, mobile: bool) {
        {
            let mut s = self.store.borrow_mut();
            s.mobile = mobile;
            s.save_settings();
        }
        let sessions: Vec<String> = self.tabs.borrow().iter().filter_map(|t| t.session.clone()).collect();
        for s in &sessions {
            self.apply_agent(s);
        }
        self.reload();
        self.show("browse");
    }

    /// a new text size: Chromium's default zoom, which it reads as it starts, so it starts
    /// again with the tabs kept
    fn set_scale(self: &Rc<Self>, scale: f64) {
        {
            let mut s = self.store.borrow_mut();
            if (s.scale - scale).abs() < 0.01 {
                return;
            }
            s.scale = scale;
            s.save_settings();
        }
        self.save_session();
        self.restore.replace(None);
        if let Some(e) = self.engine.take() {
            self.quitting.set(true);
            e.stop(3000);
            self.quitting.set(false);
        }
        self.tabs.borrow_mut().clear();
        self.start_engine();
        self.show("browse");
    }

    fn open_in_chromium(self: &Rc<Self>) {
        let url = self.active_tab().map(|t| t.url).filter(|u| store::worth_keeping(u));
        let mut cmd = std::process::Command::new(ENGINE);
        if let Some(u) = url {
            cmd.arg(u);
        }
        if let Err(e) = cmd.spawn() {
            eprintln!("titan-web: {ENGINE}: {e}");
        }
        self.show("browse");
    }

    fn quit(&self) {
        self.quitting.set(true);
        self.save_session();
        if let Some(e) = self.engine.take() {
            e.stop(2500);
        }
    }
}

fn main() -> glib::ExitCode {
    app::run("org.titanpocket.web", Some("titan-web"), |a| {
        let w = Web::new(a);
        let win = w.win.clone();
        // the window keeps the app (its callbacks hold weak references); closing it closes Chromium
        let keep: RefCell<Option<Rc<Web>>> = RefCell::new(Some(w));
        win.connect_close_request(move |_| {
            if let Some(w) = keep.borrow_mut().take() {
                w.quit();
            }
            glib::Propagation::Proceed
        });
        win
    })
}
