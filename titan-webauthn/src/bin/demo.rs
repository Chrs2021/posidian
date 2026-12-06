//! titan-webauthn-demo [URL]: a plain WebKitGTK window with titan-webauthn attached, to try
//! security keys and passkeys on a site (by default webauthn.io). An address line on top.

use gtk::glib;
use gtk::prelude::*;
use webkit6::prelude::*;

fn main() -> glib::ExitCode {
    let url = std::env::args().nth(1).unwrap_or_else(|| "https://webauthn.io/".into());
    let app = gtk::Application::new(Some("org.titanpocket.webauthn-demo"), Default::default());
    app.connect_activate(move |app| {
        let win = gtk::ApplicationWindow::new(app);
        win.set_title(Some("WebAuthn demo"));
        let col = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let address = gtk::Entry::new();
        address.set_text(&url);
        col.append(&address);
        let view = webkit6::WebView::new();
        view.set_vexpand(true);
        let over = titan_webauthn::webkit::attach(&view);
        col.append(&over);
        let v = view.clone();
        address.connect_activate(move |e| v.load_uri(&e.text()));
        let a = address.clone();
        view.connect_uri_notify(move |v| {
            if let Some(u) = v.uri() {
                a.set_text(&u);
            }
        });
        view.load_uri(&url);
        win.set_child(Some(&col));
        win.maximize();
        win.present();
    });
    // GTK mustn't take the URL for one of its own options
    app.run_with_args(&[] as &[&str])
}
