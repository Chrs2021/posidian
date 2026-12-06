//! titan-webkit-app: the Web browser on WebKitGTK 6, on titan-ui. The same screen design as
//! titan-web (private/titan-web.md: the bar at the bottom, the pickers in the window), but the
//! page is a WebKit view inside our own window: no second window for the compositor to pair, no
//! DevTools pipe. Passkeys and security keys come from titan-webauthn (USB, NFC through the
//! bridge, a phone by QR code). Run as the unprivileged browser user by the titan-webkit
//! launcher.
//!
//! A page's own full screen (a video's button, the Fullscreen API) is the window's: WebKit puts
//! the window in full screen (titan-comp then hides the status bar too) and the browser's bar
//! and load line stay away until it ends; Back or Escape leaves it (not the page).
//!
//! Kept in ~/.local/share/titan-webkit (the store's files, titan-web's format: the launcher
//! copies titan-web's bookmarks and history over the first time); the pages' own data (cookies,
//! logins, caches) in ~/.local/share/titan-webkit/web and ~/.cache/titan-webkit.

#[allow(dead_code)]
#[path = "../../titan-web/src/store.rs"]
mod store;

use gtk::{gdk, glib, pango, prelude::*};
use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
};
use store::{Store, site, to_url};
use titan_ui::{
    app, assets,
    frame::{self, AppWindow},
    glass::GlassButton,
    theme, water,
};
use webkit6::prelude::*;

const BAR_H: i32 = 88;
/// the pickers' top: below the floating header (its margin, the status bar's 32 px inset and its
/// own ~60 px end about 104 px down; at 84 the top of each picker was under it, 2026-11-28)
const PICKER_TOP: i32 = 116;
/// the bar goes after this long without a touch, a key or a scroll
const IDLE_HIDE: std::time::Duration = std::time::Duration::from_secs(20);
/// a tap this close to the bottom brings the hidden bar back
const SHOW_STRIP: f64 = 120.0;

/// each page tells the bar which way it scrolls (only that: the worst a page can do with it is
/// hide or show the bar)
const SCROLL_JS: &str = r#"(() => { if (window.__titanUi) return; window.__titanUi = 1;
 let last = scrollY, acc = 0, said = '';
 const say = m => { if (m === said) return; said = m;
  try { window.webkit.messageHandlers.titanWebUi.postMessage(m); } catch (e) {} };
 addEventListener('scroll', () => { const y = scrollY, d = y - last; last = y;
  if (y < 40) { acc = 0; say('top'); return; }
  if ((acc > 0) !== (d > 0)) acc = 0;
  acc += d;
  if (acc > 24) say('down'); else if (acc < -24) say('up'); }, { passive: true }); })()"#;
const BAR_BOTTOM: i32 = 12;

const CSS: &str = "
.wtitle { font-size: 20px; }
.wurl { font-size: 15px; color: rgba(255, 255, 255, 0.70); }
entry.addr { min-height: 64px; font-size: 22px; }
list row { min-height: 76px; padding: 0 10px; }
.card { border-radius: 18px; background: rgba(255, 255, 255, 0.08); padding: 8px; }
.card.current { box-shadow: inset 0 0 0 3px #FFD24A; }
.thumb { border-radius: 12px; background: rgba(255, 255, 255, 0.10); }
.cardtitle { font-size: 16px; }
.loadbar { background: #7FD8FF; min-height: 3px; }
";

const ICON_TABS: &str = "M8 8h12v12H8zM4 16V4h12";
const ICON_STAR: &str = "M12 3l2.8 5.8 6.2.9-4.5 4.4 1.1 6.3L12 17.4l-5.6 3 1.1-6.3L3 9.7l6.2-.9z";
const ICON_GLOBE: &str = "M21 12a9 9 0 1 1-18 0a9 9 0 0 1 18 0zM3 12h18M12 3c3 3 3 15 0 18M12 3c-3 3-3 15 0 18";

/// sites as on a phone: a mobile WebKit user agent (Safari's form, as sites expect of WebKit)
const MOBILE_AGENT: &str = "Mozilla/5.0 (Linux; Android 14; Titan Pocket) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Mobile Safari/605.1.15";

fn data_dir() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/root".into())).join(".local/share/titan-webkit")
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

struct Tab {
    id: u32,
    view: webkit6::WebView,
    /// what goes in the tab stack: the view inside titan-webauthn's overlay
    widget: gtk::Overlay,
    /// the tab a link opened this one from
    opener: Option<u32>,
    thumb: RefCell<Option<gdk::Texture>>,
}

impl Tab {
    fn url(&self) -> String {
        self.view.uri().map(|u| u.to_string()).unwrap_or_default()
    }
    fn title(&self) -> String {
        self.view.title().map(|u| u.to_string()).unwrap_or_default()
    }
}

struct Web {
    win: AppWindow,
    stack: gtk::Stack,
    pages: gtk::Stack,
    loadbar: gtk::ProgressBar,
    back_btn: GlassButton,
    pill: GlassButton,
    tabs_btn: GlassButton,
    entry: gtk::Entry,
    suggestions: gtk::ListBox,
    tab_grid: gtk::FlowBox,
    bookmark_btn: GlassButton,
    /// the header's + on the tabs page (only there)
    new_tab_btn: gtk::Widget,
    bookmarks: gtk::ListBox,
    bar_rev: gtk::Revealer,
    /// a page is in its own full screen (page_fullscreen)
    fullscreen: Cell<bool>,
    last_activity: Cell<std::time::Instant>,
    session: webkit6::NetworkSession,
    settings: webkit6::Settings,
    tabs: RefCell<Vec<Rc<Tab>>>,
    active: Cell<u32>,
    next_id: Cell<u32>,
    store: RefCell<Store>,
    weak: RefCell<std::rc::Weak<Web>>,
}

impl Web {
    fn new(application: &gtk::Application) -> Rc<Web> {
        let win = AppWindow::new(application, "Web", None, None);
        theme::add_css(&WidgetExt::display(&win), CSS);
        let store = Store::at(data_dir());
        let dir = data_dir();
        let cache = PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".cache/titan-webkit");
        let session = webkit6::NetworkSession::new(Some(dir.join("web").to_str().unwrap()), Some(cache.to_str().unwrap()));
        let settings = webkit6::Settings::new();
        settings.set_enable_back_forward_navigation_gestures(true);
        settings.set_enable_developer_extras(false);
        settings.set_javascript_can_open_windows_automatically(false);
        if store.mobile {
            settings.set_user_agent(Some(MOBILE_AGENT));
        }

        // browsing: the tab in front over the whole app area (under the status bar), a thin
        // load line at its top, and the bar floating over its bottom: it slides away when the
        // page scrolls down or after IDLE_HIDE without a touch, and back on scrolling up
        let browse = gtk::Overlay::new();
        let pages = gtk::Stack::new();
        pages.set_vexpand(true);
        pages.set_hexpand(true);
        browse.set_child(Some(&pages));
        let loadbar = gtk::ProgressBar::new();
        loadbar.add_css_class("loadbar");
        loadbar.set_valign(gtk::Align::Start);
        loadbar.set_visible(false);
        loadbar.set_can_target(false);
        browse.add_overlay(&loadbar);
        let bar = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        bar.set_margin_start(frame::MARGIN);
        bar.set_margin_end(frame::MARGIN);
        bar.set_margin_bottom(BAR_BOTTOM);
        let back_btn = GlassButton::new(None).with_icon(assets::icon("back")).with_height(BAR_H);
        back_btn.set_size_request(BAR_H, BAR_H);
        let pill = GlassButton::new(Some("Search or address")).with_icon(assets::icon("search")).with_height(BAR_H).with_text_size(20);
        pill.set_hexpand(true);
        let tabs_btn = GlassButton::new(Some("1")).with_icon(ICON_TABS).with_height(BAR_H).with_text_size(20);
        tabs_btn.set_size_request(112, BAR_H);
        let menu_btn = GlassButton::new(None).with_icon(assets::icon("more")).with_height(BAR_H);
        menu_btn.set_size_request(BAR_H, BAR_H);
        for b in [&back_btn, &pill, &tabs_btn, &menu_btn] {
            bar.append(b);
        }
        let bar_rev = gtk::Revealer::new();
        bar_rev.set_transition_type(gtk::RevealerTransitionType::SlideUp);
        bar_rev.set_transition_duration(180);
        bar_rev.set_valign(gtk::Align::End);
        bar_rev.set_reveal_child(true);
        bar_rev.set_child(Some(&bar));
        browse.add_overlay(&bar_rev);

        // the address page
        let apage = gtk::Box::new(gtk::Orientation::Vertical, 10);
        apage.set_margin_bottom(14);
        apage.set_margin_top(PICKER_TOP);
        apage.set_margin_start(frame::MARGIN);
        apage.set_margin_end(frame::MARGIN);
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

        // the tabs: a card each, two to a row
        let tpage = gtk::Box::new(gtk::Orientation::Vertical, 12);
        tpage.set_margin_bottom(14);
        tpage.set_margin_top(PICKER_TOP);
        tpage.set_margin_start(frame::MARGIN);
        tpage.set_margin_end(frame::MARGIN);
        // New tab: the header's + (on the right, as Mail's refresh), shown on this page only; a
        // button at the page's top sat under the floating header (2026-11-28)
        let new_tab = frame::round_button("plus", 46.0, Some("New tab"));
        new_tab.set_visible(false);
        let tab_grid = gtk::FlowBox::new();
        tab_grid.set_selection_mode(gtk::SelectionMode::None);
        tab_grid.set_min_children_per_line(2);
        tab_grid.set_max_children_per_line(2);
        tab_grid.set_homogeneous(true);
        tab_grid.set_row_spacing(12);
        tab_grid.set_column_spacing(12);
        tpage.append(&tab_grid);

        // the menu
        let mpage = gtk::Box::new(gtk::Orientation::Vertical, 10);
        mpage.set_margin_bottom(14);
        mpage.set_margin_top(PICKER_TOP);
        mpage.set_margin_start(frame::MARGIN);
        mpage.set_margin_end(frame::MARGIN);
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
        let close_btn = big("Close this tab", assets::icon("close"));
        let clear_btn = big("Clear history", assets::icon("trash"));

        // the bookmarks
        let bpage = gtk::Box::new(gtk::Orientation::Vertical, 10);
        bpage.set_margin_bottom(14);
        bpage.set_margin_top(PICKER_TOP);
        bpage.set_margin_start(frame::MARGIN);
        bpage.set_margin_end(frame::MARGIN);
        let bookmarks = gtk::ListBox::new();
        bookmarks.set_selection_mode(gtk::SelectionMode::None);
        bookmarks.set_activate_on_single_click(true);
        bpage.append(&bookmarks);

        let stack = gtk::Stack::new();
        stack.set_transition_type(gtk::StackTransitionType::Crossfade);
        stack.set_transition_duration(120);
        stack.set_vexpand(true);
        stack.add_named(&browse, Some("browse"));
        stack.add_named(&frame::scroll(&apage, water::ACCENT), Some("address"));
        stack.add_named(&frame::scroll(&tpage, water::ACCENT), Some("tabs"));
        stack.add_named(&frame::scroll(&mpage, water::ACCENT), Some("menu"));
        stack.add_named(&frame::scroll(&bpage, water::ACCENT), Some("bookmarks"));
        // edge to edge in the app's area; the header floats over the pickers only
        win.float_over(&stack);
        win.header().set_visible(false);
        win.header().add_action(&new_tab);

        let w = Rc::new(Web {
            win,
            stack,
            pages,
            loadbar,
            back_btn,
            pill,
            tabs_btn,
            entry,
            suggestions,
            tab_grid,
            bookmark_btn,
            new_tab_btn: new_tab.clone().upcast(),
            bookmarks,
            bar_rev,
            fullscreen: Cell::new(false),
            last_activity: Cell::new(std::time::Instant::now()),
            session,
            settings,
            tabs: RefCell::new(Vec::new()),
            active: Cell::new(0),
            next_id: Cell::new(1),
            store: RefCell::new(store),
            weak: RefCell::new(std::rc::Weak::new()),
        });
        w.weak.replace(Rc::downgrade(&w));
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
        on!(new_tab, w => { w.new_tab(None, None); w.show("address") });
        on!(fwd_btn, w => { if let Some(t) = w.tab() { t.view.go_forward() } w.show("browse") });
        on!(reload_btn, w => { if let Some(t) = w.tab() { t.view.reload() } w.show("browse") });
        on!(w.bookmark_btn, w => w.toggle_bookmark());
        on!(bookmarks_btn, w => w.show("bookmarks"));
        on!(close_btn, w => { w.close_tab(w.active.get()); w.show("browse") });
        on!(clear_btn, w => { w.store.borrow_mut().clear_history(); w.show("browse") });
        let weak = Rc::downgrade(&w);
        desktop_btn.connect_toggled(move |_, on| {
            if let Some(w) = weak.upgrade() {
                w.set_mobile(!on);
            }
        });
        let weak = Rc::downgrade(&w);
        size_choice.connect_changed(move |_, i| {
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
        w.suggestions.connect_row_activated(move |_, row| {
            if let Some(w) = weak.upgrade() {
                let url = row.widget_name().to_string();
                if !url.is_empty() {
                    w.go(&url);
                }
            }
        });
        let weak = Rc::downgrade(&w);
        w.bookmarks.connect_row_activated(move |_, row| {
            if let Some(w) = weak.upgrade() {
                let url = row.widget_name().to_string();
                if !url.is_empty() {
                    w.go(&url);
                }
            }
        });
        let weak = Rc::downgrade(&w);
        w.win.header().set_on_back(move || {
            if let Some(w) = weak.upgrade() {
                // Back or Escape in a page's full screen: out of it, not off the page
                if w.fullscreen.get() {
                    w.exit_fullscreen();
                    return;
                }
                match w.stack.visible_child_name().as_deref() {
                    Some("bookmarks") => w.show("menu"),
                    _ => w.show("browse"),
                }
            }
        });
        // the keys titan-web's page script caught: here the window has them first
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(&w);
        keys.connect_key_pressed(move |_, k, _, m| match weak.upgrade() {
            Some(w) => w.on_key(k, m),
            None => glib::Propagation::Proceed,
        });
        w.win.add_controller(keys);
        // any touch, key or scroll is activity; a tap near the bottom brings a hidden bar back
        let legacy = gtk::EventControllerLegacy::new();
        legacy.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(&w);
        legacy.connect_event(move |_, ev| {
            let Some(w) = weak.upgrade() else { return glib::Propagation::Proceed };
            use gdk::EventType as E;
            match ev.event_type() {
                E::TouchBegin | E::ButtonPress => {
                    w.last_activity.set(std::time::Instant::now());
                    if let Some((_, y)) = ev.position() {
                        if y > w.win.height() as f64 - SHOW_STRIP && w.browsing() {
                            w.show_bar(true);
                        }
                    }
                }
                E::TouchUpdate | E::Scroll | E::KeyPress => w.last_activity.set(std::time::Instant::now()),
                _ => {}
            }
            glib::Propagation::Proceed
        });
        w.win.add_controller(legacy);
        let weak = Rc::downgrade(&w);
        glib::timeout_add_seconds_local(1, move || match weak.upgrade() {
            Some(w) => {
                if w.browsing() && w.bar_rev.reveals_child() && w.last_activity.get().elapsed() > IDLE_HIDE {
                    w.show_bar(false);
                }
                glib::ControlFlow::Continue
            }
            None => glib::ControlFlow::Break,
        });
        let weak = Rc::downgrade(&w);
        w.win.connect_close_request(move |_| {
            if let Some(w) = weak.upgrade() {
                w.save_session();
            }
            glib::Propagation::Proceed
        });

        // the last session's tabs, or one for the address page; an address given opens too
        let (urls, front) = w.store.borrow().session();
        let given = std::env::args().nth(1);
        if let Some(u) = given {
            for u in &urls {
                w.new_tab(Some(u), None);
            }
            w.new_tab(Some(&u), None);
            w.show("browse");
        } else if urls.is_empty() {
            w.new_tab(None, None);
            w.show("address");
        } else {
            for u in &urls {
                w.new_tab(Some(u), None);
            }
            let id = w.tabs.borrow().get(front.min(urls.len() - 1)).map(|t| t.id);
            if let Some(id) = id {
                w.activate(id);
            }
            w.show("browse");
        }
        w
    }

    fn browsing(&self) -> bool {
        self.stack.visible_child_name().as_deref() == Some("browse")
    }

    /// the floating bar in or out (it stays while a picker shows; away in a page's full screen)
    fn show_bar(&self, on: bool) {
        if on && self.fullscreen.get() {
            return;
        }
        if on {
            self.last_activity.set(std::time::Instant::now());
        }
        if self.bar_rev.reveals_child() != on {
            self.bar_rev.set_reveal_child(on);
            eprintln!("titan-webkit: bar {}", if on { "shown" } else { "hidden" });
        }
    }

    fn me(&self) -> std::rc::Weak<Web> {
        self.weak.borrow().clone()
    }

    fn tab(&self) -> Option<Rc<Tab>> {
        self.tab_by(self.active.get())
    }

    fn tab_by(&self, id: u32) -> Option<Rc<Tab>> {
        self.tabs.borrow().iter().find(|t| t.id == id).cloned()
    }

    // ---- tabs ----

    /// a tab: a fresh view, or the one WebKit asks for (a link opening a window); its URL
    fn new_tab(&self, url: Option<&str>, related: Option<&webkit6::WebView>) -> Rc<Tab> {
        let view = match related {
            Some(r) => glib::Object::builder::<webkit6::WebView>().property("related-view", r).build(),
            None => webkit6::WebView::builder().network_session(&self.session).build(),
        };
        view.set_settings(&self.settings);
        view.set_zoom_level(self.store.borrow().scale);
        view.set_vexpand(true);
        let widget = titan_webauthn::webkit::attach(&view);
        let id = self.next_id.get();
        self.next_id.set(id + 1);
        let opener = related.and_then(|r| self.tabs.borrow().iter().find(|t| &t.view == r).map(|t| t.id));
        let tab = Rc::new(Tab { id, view: view.clone(), widget: widget.clone(), opener, thumb: RefCell::new(None) });
        self.pages.add_named(&widget, Some(&id.to_string()));
        self.tabs.borrow_mut().push(tab.clone());
        self.wire(&tab);
        if let Some(u) = url {
            view.load_uri(&to_url(u, &self.store.borrow().search.clone()));
        }
        self.activate(id);
        tab
    }

    fn wire(&self, tab: &Rc<Tab>) {
        let v = &tab.view;
        if let Some(ucm) = v.user_content_manager() {
            use webkit6::{UserContentInjectedFrames as F, UserScript, UserScriptInjectionTime as T};
            ucm.add_script(&UserScript::new(SCROLL_JS, F::TopFrame, T::End, &[], &[]));
            ucm.register_script_message_handler("titanWebUi", None);
            let (w, id) = (self.me(), tab.id);
            ucm.connect_script_message_received(Some("titanWebUi"), move |_, value| {
                let Some(w) = w.upgrade() else { return };
                if w.active.get() != id || !w.browsing() {
                    return;
                }
                match value.to_str().as_str() {
                    "down" => w.show_bar(false),
                    "up" | "top" => w.show_bar(true),
                    _ => {}
                }
            });
        }
        let (w, id) = (self.me(), tab.id);
        let refresh = move || {
            if let Some(w) = w.upgrade() {
                if w.active.get() == id {
                    w.update_bar();
                }
            }
        };
        let r = refresh.clone();
        v.connect_uri_notify(move |_| r());
        let r = refresh.clone();
        v.connect_title_notify(move |_| r());
        let r = refresh.clone();
        v.connect_is_loading_notify(move |_| r());
        let r = refresh;
        v.connect_estimated_load_progress_notify(move |_| r());
        let w = self.me();
        v.connect_load_changed(move |view, ev| {
            if ev == webkit6::LoadEvent::Started {
                if let Some(w) = w.upgrade() {
                    if w.tab().is_some_and(|t| &t.view == view) {
                        w.show_bar(true);
                    }
                }
                return;
            }
            if ev != webkit6::LoadEvent::Finished {
                return;
            }
            if let Some(w) = w.upgrade() {
                let (url, title) = (view.uri().map(|u| u.to_string()).unwrap_or_default(), view.title().map(|t| t.to_string()).unwrap_or_default());
                if store::worth_keeping(&url) {
                    w.store.borrow_mut().visited(&url, &title);
                }
                w.save_session();
            }
        });
        // a link that opens a window: a new tab, Back closes it
        let w = self.me();
        v.connect_create(move |view, _| match w.upgrade() {
            Some(w) => {
                let t = w.new_tab(None, Some(view));
                w.show("browse");
                t.view.clone().upcast()
            }
            // the browser is going: a view nobody shows
            None => glib::Object::builder::<webkit6::WebView>().property("related-view", view).build().upcast(),
        });
        let w = self.me();
        v.connect_close(move |view| {
            if let Some(w) = w.upgrade() {
                let id = w.tabs.borrow().iter().find(|t| &t.view == view).map(|t| t.id);
                if let Some(id) = id {
                    w.close_tab(id);
                }
            }
        });
        // the page's own full screen (a video's button): WebKit makes the window full screen when
        // this returns false; the bar and the load line go meanwhile
        let (w, id) = (self.me(), tab.id);
        v.connect_enter_fullscreen(move |_| {
            if let Some(w) = w.upgrade() {
                if w.active.get() == id {
                    w.page_fullscreen(true);
                }
            }
            false
        });
        let w = self.me();
        v.connect_leave_fullscreen(move |_| {
            if let Some(w) = w.upgrade() {
                w.page_fullscreen(false);
            }
            false
        });
        // location, camera, microphone, notifications: not given (no prompt to answer yet)
        v.connect_permission_request(|_, req| {
            req.deny();
            true
        });
    }

    fn activate(&self, id: u32) {
        if self.tab_by(id).is_none() {
            return;
        }
        self.active.set(id);
        self.pages.set_visible_child_name(&id.to_string());
        self.update_bar();
        self.show_bar(true);
    }

    fn close_tab(&self, id: u32) {
        let Some(t) = self.tab_by(id) else { return };
        let i = self.tabs.borrow().iter().position(|x| x.id == id).unwrap_or(0);
        self.tabs.borrow_mut().retain(|x| x.id != id);
        self.pages.remove(&t.widget);
        t.view.try_close();
        if self.tabs.borrow().is_empty() {
            self.new_tab(None, None);
            self.show("address");
        } else if self.active.get() == id {
            let next = t.opener.filter(|o| self.tab_by(*o).is_some()).unwrap_or_else(|| {
                let tabs = self.tabs.borrow();
                tabs[i.min(tabs.len() - 1)].id
            });
            self.activate(next);
        }
        self.update_bar();
        self.save_session();
        if self.stack.visible_child_name().as_deref() == Some("tabs") {
            self.fill_tabs();
        }
    }

    fn save_session(&self) {
        let tabs = self.tabs.borrow();
        let urls: Vec<String> = tabs.iter().map(|t| t.url()).filter(|u| store::worth_keeping(u)).collect();
        let front = tabs.iter().filter(|t| store::worth_keeping(&t.url())).position(|t| t.id == self.active.get()).unwrap_or(0);
        self.store.borrow().save_session(&urls, front);
    }

    fn update_bar(&self) {
        let t = self.tab();
        let pill = match &t {
            Some(t) if store::worth_keeping(&t.url()) => {
                let s = site(&t.url());
                let s = if s.is_empty() { t.title() } else { s };
                let mut s: String = s.chars().take(30).collect();
                if t.view.is_loading() {
                    s = format!("{s}  ···");
                }
                s
            }
            _ => "Search or address".into(),
        };
        self.pill.set_label(Some(&pill));
        self.tabs_btn.set_label(Some(&self.tabs.borrow().len().max(1).to_string()));
        match &t {
            Some(t) if t.view.is_loading() && !self.fullscreen.get() => {
                self.loadbar.set_visible(true);
                self.loadbar.set_fraction(t.view.estimated_load_progress());
            }
            _ => self.loadbar.set_visible(false),
        }
    }

    // ---- the pages of the app ----

    fn show(&self, name: &str) {
        if name == "browse" {
            self.win.header().set_visible(false);
            self.stack.set_visible_child_name("browse");
            self.show_bar(true);
            if let Some(t) = self.tab() {
                t.view.grab_focus();
            }
            return;
        }
        // the tab cards want a picture of the page in front, taken while it shows
        if name == "tabs" && self.stack.visible_child_name().as_deref() == Some("browse") {
            if let Some(t) = self.tab() {
                let (w, tab) = (self.me(), t.clone());
                t.view.snapshot(webkit6::SnapshotRegion::Visible, webkit6::SnapshotOptions::NONE, None::<&gtk::gio::Cancellable>, move |r| {
                    if let Ok(tex) = r {
                        tab.thumb.replace(Some(tex));
                    }
                    if let Some(w) = w.upgrade() {
                        w.show_picker("tabs");
                    }
                });
                return;
            }
        }
        self.show_picker(name);
    }

    fn show_picker(&self, name: &str) {
        let h = self.win.header();
        self.new_tab_btn.set_visible(name == "tabs");
        match name {
            "address" => {
                h.set_title("Go to");
                let url = self.tab().map(|t| t.url()).filter(|u| store::worth_keeping(u)).unwrap_or_default();
                self.entry.set_text(&url);
                self.fill_suggestions(&url);
            }
            "tabs" => {
                h.set_title("Tabs");
                self.fill_tabs();
            }
            "menu" => {
                h.set_title("Browser");
                let on = self.tab().is_some_and(|t| self.store.borrow().is_bookmarked(&t.url()));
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
        self.stack.set_visible_child_name(name);
        if name == "address" {
            let e = self.entry.clone();
            glib::idle_add_local_once(move || {
                e.grab_focus();
                e.select_region(0, -1);
            });
        }
    }

    fn fill_suggestions(&self, typed: &str) {
        let lb = &self.suggestions;
        clear(lb);
        let t = typed.trim();
        let mut rows: Vec<(String, String, String)> = Vec::new();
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
    }

    fn fill_tabs(&self) {
        let grid = &self.tab_grid;
        while let Some(c) = grid.first_child() {
            grid.remove(&c);
        }
        let active = self.active.get();
        for t in self.tabs.borrow().iter() {
            let card = gtk::Box::new(gtk::Orientation::Vertical, 6);
            card.add_css_class("card");
            if t.id == active {
                card.add_css_class("current");
            }
            let over = gtk::Overlay::new();
            let pic = gtk::Picture::new();
            pic.add_css_class("thumb");
            pic.set_size_request(312, 251);
            pic.set_content_fit(gtk::ContentFit::Cover);
            pic.set_can_shrink(true);
            let thumb = t.thumb.borrow().clone();
            if let Some(tex) = &thumb {
                pic.set_paintable(Some(tex));
            }
            over.set_child(Some(&pic));
            if thumb.is_none() {
                let url = t.url();
                let s = site(&url);
                let name = text(if store::worth_keeping(&url) { &s } else { "New tab" }, &["wtitle"], 0.5);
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
            let title = t.title();
            let title = if title.is_empty() { site(&t.url()) } else { title };
            card.append(&text(if title.is_empty() { "New tab" } else { &title }, &["cardtitle"], 0.0));
            let click = gtk::GestureClick::new();
            let (w, id) = (self.me(), t.id);
            click.connect_released(move |g, _, _, _| {
                g.set_state(gtk::EventSequenceState::Claimed);
                if let Some(w) = w.upgrade() {
                    w.activate(id);
                    w.show("browse");
                }
            });
            pic.add_controller(click);
            let (w, id) = (self.me(), t.id);
            x.connect_clicked(move |_| {
                if let Some(w) = w.upgrade() {
                    w.close_tab(id);
                }
            });
            grid.insert(&card, -1);
        }
    }

    fn fill_bookmarks(&self) {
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
            let (w, url, title) = (self.me(), b.url.clone(), b.title.clone());
            x.connect_clicked(move |_| {
                if let Some(w) = w.upgrade() {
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
    }

    // ---- what the bar and the keys do ----

    fn go(&self, typed: &str) {
        let url = to_url(typed, &self.store.borrow().search.clone());
        match self.tab() {
            Some(t) => t.view.load_uri(&url),
            None => {
                self.new_tab(Some(&url), None);
            }
        }
        self.show("browse");
    }

    /// a page's full screen began or ended (WebKit's signals): the window with it, the bar and
    /// the load line away meanwhile
    fn page_fullscreen(&self, on: bool) {
        if self.fullscreen.replace(on) == on {
            return;
        }
        eprintln!("titan-webkit: page full screen {}", if on { "on" } else { "off" });
        if on {
            self.show_bar(false);
            self.loadbar.set_visible(false);
            self.win.fullscreen();
        } else {
            self.win.unfullscreen();
            self.show_bar(true);
            self.update_bar();
        }
    }

    /// leave the page's full screen as the page's own button would (WebKit then says
    /// leave-fullscreen)
    fn exit_fullscreen(&self) {
        if let Some(t) = self.tab() {
            t.view.evaluate_javascript(
                "document.fullscreenElement && document.exitFullscreen()",
                None,
                None,
                gtk::gio::Cancellable::NONE,
                |_| {},
            );
        }
    }

    /// back in the tab's history; on a tab a link opened, with nothing to go back to, close it
    /// and return to the one that opened it
    fn back(&self) {
        let Some(t) = self.tab() else { return };
        if t.view.can_go_back() {
            t.view.go_back();
        } else if t.opener.is_some() {
            self.close_tab(t.id);
        }
    }

    fn toggle_bookmark(&self) {
        if let Some(t) = self.tab() {
            self.store.borrow_mut().toggle_bookmark(&t.url(), &t.title());
        }
        self.show("browse");
    }

    fn set_mobile(&self, mobile: bool) {
        self.store.borrow_mut().mobile = mobile;
        self.store.borrow().save_settings();
        self.settings.set_user_agent(if mobile { Some(MOBILE_AGENT) } else { None });
        if let Some(t) = self.tab() {
            t.view.reload();
        }
        self.show("browse");
    }

    /// the text size: WebKit's zoom, on every tab at once (no restart, unlike Chromium's)
    fn set_scale(&self, scale: f64) {
        self.store.borrow_mut().scale = scale;
        self.store.borrow().save_settings();
        for t in self.tabs.borrow().iter() {
            t.view.set_zoom_level(scale);
        }
    }

    fn on_key(&self, k: gdk::Key, m: gdk::ModifierType) -> glib::Propagation {
        let ctrl = m.contains(gdk::ModifierType::CONTROL_MASK);
        let alt = m.contains(gdk::ModifierType::ALT_MASK);
        let browsing = self.stack.visible_child_name().as_deref() == Some("browse");
        use gdk::Key as K;
        match k {
            K::l | K::L if ctrl => self.show("address"),
            K::F6 => self.show("address"),
            K::t | K::T if ctrl => {
                self.new_tab(None, None);
                self.show("address");
            }
            K::w | K::W if ctrl => self.close_tab(self.active.get()),
            K::Left if alt && browsing => self.back(),
            K::Right if alt && browsing => {
                if let Some(t) = self.tab() {
                    t.view.go_forward();
                }
            }
            K::F5 => {
                if let Some(t) = self.tab() {
                    t.view.reload();
                }
            }
            K::r | K::R if ctrl => {
                if let Some(t) = self.tab() {
                    t.view.reload();
                }
            }
            _ => return glib::Propagation::Proceed,
        }
        glib::Propagation::Stop
    }
}

/// Start with no capabilities. Started from Home, the app inherits titan-comp's ambient ones
/// (CAP_WAKE_ALARM), and WebKit's sandbox, bubblewrap, refuses to run with any ("Unexpected
/// capabilities but not setuid"): its D-Bus proxy fails and the page never loads. Mail does the same.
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
    app::run("org.titanpocket.webkit", Some("titan-webkit"), move |a| {
        let w = Web::new(a);
        let win = w.win.clone();
        win.connect_destroy(move |_| {
            let _ = &w;
        });
        win
    })
}
