//! The glue for a WebKitGTK 6 web view: page scripts, the message handler (in an isolated script
//! world, top frame only), and an in-window card for what the user sees and answers (the site,
//! "hold your key to the phone", the key's PIN, which account). One request at a time: the keys
//! are shared hardware.
//!
//!     let over = titan_webauthn::webkit::attach(&view);   // pack `over` where the view went

use crate::rp::{Origin, Psl};
use crate::webauthn::{self, Ui};
use gtk::prelude::*;
use gtk::{gio, glib};
use serde_json::{Value as J, json};
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use webkit6::prelude::*;

const PAGE_JS: &str = include_str!("../js/page.js");
const BRIDGE_JS: &str = include_str!("../js/bridge.js");
const WORLD: &str = "titan-webauthn";
const HANDLER: &str = "titanWebAuthn";

const CSS: &str = "
.titan-webauthn-scrim { background: rgba(0, 0, 0, 0.45); }
.titan-webauthn { background: rgba(20, 26, 44, 0.97); color: #FFFFFF; border-radius: 22px;
                  padding: 22px; border: 1px solid rgba(255, 255, 255, 0.25); }
.titan-webauthn .site { font-size: 22px; font-weight: bold; }
.titan-webauthn .status { font-size: 18px; color: rgba(255, 255, 255, 0.85); }
.titan-webauthn .warn { color: #FFD24A; }
.titan-webauthn entry { min-height: 52px; font-size: 22px; }
.titan-webauthn button { min-height: 52px; font-size: 19px; padding: 0 22px; }
.titan-webauthn list row { min-height: 60px; font-size: 19px; padding: 0 12px; }
.titan-webauthn .qr { background: #FFFFFF; border-radius: 12px; padding: 10px; }
";

/// the card on screen while a request runs
struct Card {
    scrim: gtk::Box,
    over: gtk::Overlay,
    status: gtk::Label,
    entry: gtk::PasswordEntry,
    list: gtk::ListBox,
    ok: gtk::Button,
    qr: gtk::Picture,
    cancel: Arc<AtomicBool>,
    pin_tx: Option<mpsc::Sender<Option<String>>>,
    choose_tx: Option<mpsc::Sender<Option<usize>>>,
}

thread_local! {
    static CARD: RefCell<Option<Card>> = const { RefCell::new(None) };
    /// the running request: its page's request number and cancel flag
    static RUNNING: RefCell<Option<(J, Arc<AtomicBool>)>> = const { RefCell::new(None) };
    static STYLED: Cell<bool> = const { Cell::new(false) };
}

/// Give a web view WebAuthn. Returns an overlay holding the view: pack it where the view went
/// (the card for the user is drawn in it, inside the app's own window).
pub fn attach(view: &webkit6::WebView) -> gtk::Overlay {
    let over = gtk::Overlay::new();
    over.set_child(Some(view));
    let ucm = view.user_content_manager().expect("a web view has a user content manager");
    use webkit6::{UserContentInjectedFrames as F, UserScript, UserScriptInjectionTime as T};
    ucm.add_script(&UserScript::new(PAGE_JS, F::TopFrame, T::Start, &[], &[]));
    ucm.add_script(&UserScript::for_world(BRIDGE_JS, F::TopFrame, T::Start, WORLD, &[], &[]));
    ucm.register_script_message_handler_with_reply(HANDLER, Some(WORLD));
    let psl = Arc::new(Psl::load());
    let (v, o) = (view.downgrade(), over.downgrade());
    ucm.connect_script_message_with_reply_received(Some(HANDLER), move |_, value, reply| {
        if let (Some(view), Some(over)) = (v.upgrade(), o.upgrade()) {
            on_message(&view, &over, value, reply, psl.clone());
        }
        true
    });
    // a page that goes away takes its request with it
    view.connect_load_changed(|_, ev| {
        if ev == webkit6::LoadEvent::Started {
            cancel_running(None);
        }
    });
    over
}

fn cancel_running(seq: Option<&J>) {
    RUNNING.with(|r| {
        if let Some((s, flag)) = r.borrow().as_ref() {
            if seq.is_none_or(|q| q == s) {
                flag.store(true, Ordering::SeqCst);
            }
        }
    });
    CARD.with(|c| {
        if let Some(c) = c.borrow_mut().as_mut() {
            if let Some(tx) = c.pin_tx.take() {
                let _ = tx.send(None);
            }
            if let Some(tx) = c.choose_tx.take() {
                let _ = tx.send(None);
            }
        }
    });
}

fn on_message(view: &webkit6::WebView, over: &gtk::Overlay, value: &webkit6::javascriptcore::Value, reply: &webkit6::ScriptMessageReply, psl: Arc<Psl>) {
    let text = value.to_str().to_string();
    let req: J = serde_json::from_str(&text).unwrap_or(J::Null);
    let seq = req.get("seq").cloned().unwrap_or(J::Null);
    let answer = |s: String| {
        if let Some(ctx) = value.context() {
            reply.return_value(&webkit6::javascriptcore::Value::new_string(&ctx, Some(&s)));
        }
    };
    if req.get("type").and_then(J::as_str) == Some("cancel") {
        cancel_running(Some(&seq));
        return answer(String::new());
    }
    let running = RUNNING.with(|r| r.borrow().as_ref().map(|(_, flag)| flag.load(Ordering::SeqCst)));
    match running {
        // a cancelled request is still winding down (the key is answering its cancel): this
        // one waits for it, up to 2 s, as a browser does
        Some(true) => {
            let (view, over, value, reply) = (view.clone(), over.clone(), value.clone(), reply.clone());
            let tries = Cell::new(0);
            glib::timeout_add_local(std::time::Duration::from_millis(50), move || {
                tries.set(tries.get() + 1);
                if RUNNING.with(|r| r.borrow().is_none()) || tries.get() > 40 {
                    on_message(&view, &over, &value, &reply, psl.clone());
                    return glib::ControlFlow::Break;
                }
                glib::ControlFlow::Continue
            });
            return;
        }
        Some(false) => {
            return answer(json!({"seq": seq, "error": {"name": "NotAllowedError", "message": "A request is already pending."}}).to_string());
        }
        None => {}
    }
    // the origin: the web view's, now
    let uri = view.uri().map(|u| u.to_string()).unwrap_or_default();
    let host = Origin::of(&uri).map(|o| o.host).unwrap_or_default();
    let cancel = Arc::new(AtomicBool::new(false));
    RUNNING.with(|r| r.replace(Some((seq, cancel.clone()))));
    show_card(over, &host, cancel.clone());
    let (ctx, reply) = (value.context(), reply.clone());
    glib::MainContext::default().spawn_local(async move {
        let c = cancel.clone();
        let res = gio::spawn_blocking(move || webauthn::handle(&text, &uri, &psl, &ThreadUi, &c))
            .await
            .unwrap_or_else(|_| json!({"error": {"name": "UnknownError", "message": "the request failed"}}).to_string());
        RUNNING.with(|r| r.replace(None));
        hide_card();
        if let Some(ctx) = ctx {
            reply.return_value(&webkit6::javascriptcore::Value::new_string(&ctx, Some(&res)));
        }
    });
}

fn show_card(over: &gtk::Overlay, host: &str, cancel: Arc<AtomicBool>) {
    if !STYLED.with(|s| s.replace(true)) {
        let css = gtk::CssProvider::new();
        css.load_from_data(CSS);
        gtk::style_context_add_provider_for_display(&WidgetExt::display(over), &css, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 1);
    }
    hide_card();
    let scrim = gtk::Box::new(gtk::Orientation::Vertical, 0);
    scrim.add_css_class("titan-webauthn-scrim");
    let card = gtk::Box::new(gtk::Orientation::Vertical, 14);
    card.add_css_class("titan-webauthn");
    card.set_valign(gtk::Align::Center);
    card.set_vexpand(true);
    card.set_margin_start(24);
    card.set_margin_end(24);
    let site = gtk::Label::new(Some(&format!("Security key for {host}")));
    site.add_css_class("site");
    site.set_wrap(true);
    site.set_xalign(0.0);
    let status = gtk::Label::new(Some("Getting your security key ready…"));
    status.add_css_class("status");
    status.set_wrap(true);
    status.set_xalign(0.0);
    let entry = gtk::PasswordEntry::new();
    entry.set_show_peek_icon(true);
    entry.set_visible(false);
    let list = gtk::ListBox::new();
    list.set_visible(false);
    let qr = gtk::Picture::new();
    qr.add_css_class("qr");
    qr.set_halign(gtk::Align::Center);
    qr.set_size_request(320, 320);
    qr.set_visible(false);
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    buttons.set_halign(gtk::Align::End);
    let cancel_b = gtk::Button::with_label("Cancel");
    let ok = gtk::Button::with_label("OK");
    ok.set_visible(false);
    buttons.append(&cancel_b);
    buttons.append(&ok);
    for w in [site.upcast_ref::<gtk::Widget>(), status.upcast_ref(), qr.upcast_ref(), entry.upcast_ref(), list.upcast_ref(), buttons.upcast_ref()] {
        card.append(w);
    }
    scrim.append(&card);
    over.add_overlay(&scrim);
    let c = cancel.clone();
    cancel_b.connect_clicked(move |_| {
        c.store(true, Ordering::SeqCst);
        CARD.with(|k| {
            if let Some(k) = k.borrow().as_ref() {
                k.status.set_text("Cancelling…");
            }
        });
        cancel_running(None);
    });
    let send_pin = || {
        CARD.with(|k| {
            if let Some(k) = k.borrow_mut().as_mut() {
                if let Some(tx) = k.pin_tx.take() {
                    let _ = tx.send(Some(k.entry.text().to_string()));
                    k.entry.set_text("");
                    k.entry.set_visible(false);
                    k.ok.set_visible(false);
                }
            }
        })
    };
    ok.connect_clicked(move |_| send_pin());
    entry.connect_activate(move |_| send_pin());
    list.connect_row_activated(|_, row| {
        CARD.with(|k| {
            if let Some(k) = k.borrow_mut().as_mut() {
                if let Some(tx) = k.choose_tx.take() {
                    let _ = tx.send(Some(row.index().max(0) as usize));
                    k.list.set_visible(false);
                }
            }
        })
    });
    CARD.with(|k| k.replace(Some(Card { scrim, over: over.clone(), status, entry, list, ok, qr, cancel, pin_tx: None, choose_tx: None })));
}

fn hide_card() {
    if let Some(c) = CARD.with(|k| k.borrow_mut().take()) {
        c.over.remove_overlay(&c.scrim);
    }
}

/// the request's `Ui`, from its thread: each call runs on the main loop
struct ThreadUi;

/// a QR code as a texture: black modules on white, 4 modules of quiet zone, `scale` px each
fn qr_texture(text: &str, scale: usize) -> Option<gtk::gdk::Texture> {
    let code = qrcode::QrCode::with_error_correction_level(text.as_bytes(), qrcode::EcLevel::L).ok()?;
    let n = code.width();
    let colors = code.to_colors();
    let side = (n + 8) * scale;
    let mut px = vec![0xFFu8; side * side * 3];
    for y in 0..n {
        for x in 0..n {
            if colors[y * n + x] == qrcode::Color::Dark {
                for dy in 0..scale {
                    let row = ((y + 4) * scale + dy) * side;
                    for dx in 0..scale {
                        let i = (row + (x + 4) * scale + dx) * 3;
                        px[i..i + 3].copy_from_slice(&[0, 0, 0]);
                    }
                }
            }
        }
    }
    let bytes = glib::Bytes::from_owned(px);
    Some(gtk::gdk::MemoryTexture::new(side as i32, side as i32, gtk::gdk::MemoryFormat::R8g8b8, &bytes, side * 3).upcast())
}

fn on_main(f: impl FnOnce(&mut Card) + Send + 'static) {
    glib::MainContext::default().invoke(move || {
        CARD.with(|k| {
            if let Some(c) = k.borrow_mut().as_mut() {
                f(c);
            }
        })
    });
}

impl Ui for ThreadUi {
    fn qr(&self, text: Option<&str>) {
        let t = text.map(str::to_string);
        on_main(move |c| match t.as_deref().and_then(|t| qr_texture(t, 6)) {
            Some(tex) => {
                c.qr.set_paintable(Some(&tex));
                c.qr.set_visible(true);
            }
            None => c.qr.set_visible(false),
        });
    }

    fn status(&self, text: &str) {
        let t = text.to_string();
        on_main(move |c| c.status.set_text(&t));
    }

    fn pin(&self, rp: &str, retries: Option<u64>, wrong: bool) -> Option<String> {
        let (tx, rx) = mpsc::channel();
        let mut t = format!("Enter your security key's PIN to sign in to {rp}.");
        if wrong {
            t = format!("Wrong PIN. {t}");
        }
        if let Some(n) = retries.filter(|n| *n <= 3) {
            t += &format!(" {n} tries left before the key locks.");
        }
        on_main(move |c| {
            if c.cancel.load(Ordering::SeqCst) {
                let _ = tx.send(None);
                return;
            }
            c.status.set_text(&t);
            if wrong {
                c.status.add_css_class("warn");
            } else {
                c.status.remove_css_class("warn");
            }
            c.entry.set_visible(true);
            c.ok.set_visible(true);
            c.entry.grab_focus();
            c.pin_tx = Some(tx);
        });
        rx.recv().ok().flatten()
    }

    fn choose(&self, rp: &str, accounts: &[String]) -> Option<usize> {
        let (tx, rx) = mpsc::channel();
        let t = format!("Which account for {rp}?");
        let accounts = accounts.to_vec();
        on_main(move |c| {
            if c.cancel.load(Ordering::SeqCst) {
                let _ = tx.send(None);
                return;
            }
            c.status.set_text(&t);
            while let Some(r) = c.list.first_child() {
                c.list.remove(&r);
            }
            for a in &accounts {
                let l = gtk::Label::new(Some(a));
                l.set_xalign(0.0);
                c.list.append(&l);
            }
            c.list.set_visible(true);
            c.choose_tx = Some(tx);
        });
        rx.recv().ok().flatten()
    }
}
