//! titan-ui-demo: pages that draw exactly what titan-shell-test's Python pages draw, so the
//! Rust port can be compared with titan_ui4/titan_water4 pixel for pixel
//! (userspace/titan-comp/uirender.sh, pixdiff.py).
//!
//!     titan-ui-demo foundation    a title in the theme, the board's three wallpapers, its 36
//!                                 icons, over the Home wallpaper
//!     titan-ui-demo droplets      still, pressed at the rim, pushed in the middle, and two in a
//!                                 glass panel, one leaning, all held still
//!     titan-ui-demo glass         glass buttons: the kinds, a toggle, icons, pressed, sloshing,
//!                                 disabled, and squeezed in a panel, all held still
//!     titan-ui-demo frame         the app frame: header with actions, a choice, a panel with a
//!                                 section and rows
//!     titan-ui-demo dialog        the same with a question over it
//!     titan-ui-demo water         the navigation, checkboxes (one caught filling), sliders (one
//!                                 held), all held still
//!     titan-ui-demo water2        the pill stretched mid-travel, a radio group (a ring pressed,
//!                                 the choice between rows), a scrolled page with its bar showing

use gtk::{glib, prelude::*};
use titan_ui::{
    assets,
    droplet::Droplet,
    check::WaterCheck,
    frame::{self, AppWindow, Choice},
    nav::NavSlider,
    radio::WaterRadio,
    slider::WaterSlider,
    glass::GlassButton,
    paint, physics, theme, water,
};

fn foundation(app: &gtk::Application) -> gtk::ApplicationWindow {
    let win = gtk::ApplicationWindow::new(app);
    win.set_title(Some("Foundation"));
    win.set_decorated(false);
    win.add_css_class("titan-app");
    theme::install_theme(&WidgetExt::display(&win));
    win.set_size_request(720, 720);
    let root = gtk::Overlay::new();
    root.set_child(Some(&paint::Wallpaper::new(&paint::home_texture(720, 720))));
    let col = gtk::Box::new(gtk::Orientation::Vertical, 16);
    col.set_halign(gtk::Align::Center);
    col.set_valign(gtk::Align::Center);
    col.append(&theme::label("Foundation", &["titan-title"], 0.5));
    let walls = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    walls.set_halign(gtk::Align::Center);
    for name in ["aurora", "lagoon", "dusk"] {
        let pic = gtk::Picture::for_paintable(&paint::wallpaper_texture(name, 200, 110));
        pic.set_content_fit(gtk::ContentFit::Fill);
        pic.set_can_shrink(true);
        pic.set_size_request(200, 110);
        walls.append(&pic);
    }
    col.append(&walls);
    let grid = gtk::Grid::new();
    grid.set_column_spacing(8);
    grid.set_row_spacing(8);
    grid.set_halign(gtk::Align::Center);
    let mut names: Vec<&String> = assets::icons().keys().collect();
    names.sort();
    for (i, name) in names.into_iter().enumerate() {
        let (tex, px) = paint::icon_texture(assets::icon(name), 40, 2.0, "#FFFFFF", true);
        let pic = gtk::Picture::for_paintable(&tex);
        pic.set_content_fit(gtk::ContentFit::Fill);
        pic.set_can_shrink(true);
        pic.set_size_request(px, px);
        grid.attach(&pic, (i % 9) as i32, (i / 9) as i32, 1, 1);
    }
    col.append(&grid);
    root.add_overlay(&col);
    win.set_child(Some(&root));
    win
}

fn window(app: &gtk::Application, title: &str) -> (gtk::ApplicationWindow, gtk::gdk::Texture, gtk::Overlay) {
    let win = gtk::ApplicationWindow::new(app);
    win.set_title(Some(title));
    win.set_decorated(false);
    win.add_css_class("titan-app");
    theme::install_theme(&WidgetExt::display(&win));
    win.set_size_request(720, 720);
    let wall = paint::home_texture(720, 720);
    water::set_window_backdrop(&win, &wall);
    let root = gtk::Overlay::new();
    root.set_child(Some(&paint::Wallpaper::new(&wall)));
    win.set_child(Some(&root));
    (win, wall, root)
}

/// a glass panel holding controls (titan_water4.panel): the panel, and the box inside its padding
fn panel(t: i32, r: i32, b: i32, l: i32) -> (gtk::Box, gtk::Box) {
    let p = gtk::Box::new(gtk::Orientation::Vertical, 0);
    p.add_css_class("water-panel");
    let inner = gtk::Box::new(gtk::Orientation::Vertical, 0);
    inner.set_margin_top(t);
    inner.set_margin_end(r);
    inner.set_margin_bottom(b);
    inner.set_margin_start(l);
    p.append(&inner);
    (p, inner)
}

fn droplets(app: &gtk::Application) -> gtk::ApplicationWindow {
    let (win, wall, root) = window(app, "Droplets");
    let make = |icon: &str, poke: Option<(f64, f64)>, lean: Option<(f64, f64)>| {
        let d = Droplet::new(assets::icon(icon));
        d.set_backdrop(&wall, &win);
        if let Some((ux, uy)) = lean {
            d.set_tilt_held(ux, uy);
        }
        if let Some((x, y)) = poke {
            let mut m = d.membrane();
            m.poke_at(x, y, physics::R);
            for _ in 0..12 {
                m.step(1.0 / 60.0);
            }
        }
        d
    };
    let d = [
        make("play", None, None),
        make("search", Some((40.0, 12.0)), None),
        make("refresh", Some((3.0, -2.0)), None),
        make("drop", None, None),
        make("sound", None, Some((0.4, -0.6))),
    ];
    let col = gtk::Box::new(gtk::Orientation::Vertical, 24);
    col.set_halign(gtk::Align::Center);
    col.set_valign(gtk::Align::Center);
    let top = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    top.set_halign(gtk::Align::Center);
    for x in &d[..3] {
        top.append(x);
    }
    col.append(&top);
    let (p, inner) = panel(12, 18, 12, 18);
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row.set_halign(gtk::Align::Center);
    for x in &d[3..] {
        row.append(x);
    }
    inner.append(&row);
    col.append(&p);
    root.add_overlay(&col);
    win
}

/// a glass button in a fixed state: hold (squash, fill, ripple, phase), tilt
#[allow(clippy::too_many_arguments)]
fn held(
    win: &gtk::ApplicationWindow,
    wall: &gtk::gdk::Texture,
    label: Option<&str>,
    icon: Option<&str>,
    kind: &str,
    height: i32,
    toggle: bool,
    hold: Option<(f64, f64, f64, f64)>,
    tilt: Option<(f64, f64)>,
    sensitive: bool,
) -> GlassButton {
    let mut b = GlassButton::new(label).with_kind(kind).with_height(height);
    if let Some(i) = icon {
        b = b.with_icon(assets::icon(i));
    }
    if toggle {
        b = b.with_toggle(true);
    }
    b.set_backdrop(wall, win);
    if let Some((sq, fill, wave, phase)) = hold {
        b.hold(sq, fill, wave, phase);
    }
    if let Some((ux, uy)) = tilt {
        b.set_tilt(ux, uy);
    }
    b.set_sensitive(sensitive);
    b
}

fn glass(app: &gtk::Application) -> gtk::ApplicationWindow {
    let (win, wall, root) = window(app, "Glass");
    let b = |label, icon, kind, height, toggle, hold, tilt, sensitive| held(&win, &wall, label, icon, kind, height, toggle, hold, tilt, sensitive);
    let rows = [
        vec![
            b(Some("Clear"), None, "", 52, false, None, None, true),
            b(Some("Suggested"), None, "suggested", 52, false, None, None, true),
            b(Some("Delete"), None, "destructive", 52, false, None, None, true),
        ],
        vec![
            b(Some("Lit"), None, "", 52, true, None, None, true),
            b(None, Some("search"), "", 52, false, None, None, true),
            b(Some("Refresh"), Some("refresh"), "", 52, false, None, None, true),
        ],
        vec![
            b(Some("Pressed"), None, "", 52, false, Some((1.0, 0.72, 8.0, 40.0)), None, true),
            b(Some("Sloshing"), None, "", 52, false, Some((0.3, 0.85, 12.0, 100.0)), Some((0.4, -0.6)), true),
            b(Some("Disabled"), None, "", 52, false, None, None, false),
        ],
        vec![
            b(Some("In a panel"), None, "", 46, false, None, None, true),
            b(Some("A label much too long for its share"), None, "", 46, false, None, None, true),
            b(Some("Play"), Some("play"), "", 46, false, None, None, true),
        ],
    ];
    let col = gtk::Box::new(gtk::Orientation::Vertical, 18);
    col.set_valign(gtk::Align::Center);
    col.set_margin_start(30);
    col.set_margin_end(30);
    for r in &rows[..3] {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        row.set_halign(gtk::Align::Center);
        for x in r {
            row.append(x);
        }
        col.append(&row);
    }
    let (p, inner) = panel(12, 18, 12, 18);
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    row.set_homogeneous(true);
    for x in &rows[3] {
        row.append(x);
    }
    inner.append(&row);
    col.append(&p);
    root.add_overlay(&col);
    win
}

fn frame_page(app: &gtk::Application, dialog: bool) -> gtk::ApplicationWindow {
    let win = AppWindow::new(app, "Frame", Some("titan_ui4's app frame"), None);
    win.header().add_action(&GlassButton::new(None).with_icon(assets::icon("search")).with_height(46));
    win.header().add_action(&frame::round_button("refresh", 46.0, None));
    win.body().append(&Choice::new(&["Day", "Week", "Month", "Year"], 1, true, 46, 17));
    let (p, inner) = water::panel((8, 18, 8, 18), 8);
    inner.append(&frame::section("A section"));
    let action = GlassButton::new(Some("Action")).with_height(46);
    inner.append(&frame::row("A row", Some(action.upcast_ref()), Some("With a hint under it")));
    let sizes = Choice::new(&["S", "M", "L"], 2, false, 46, 17);
    inner.append(&frame::row("Another row", Some(sizes.upcast_ref()), None));
    win.body().append(&p);
    if dialog {
        win.confirm("Delete this message?", "It can't be brought back.", "Delete", true, || {});
    }
    win.upcast()
}

const TABS: [(&str, &str); 3] = [("Photos", "photo"), ("Music", "sound"), ("Radio", "radio")];

fn tabs() -> Vec<(&'static str, &'static str)> {
    TABS.iter().map(|(n, i)| (*n, assets::icon(i))).collect()
}

fn water_page(app: &gtk::Application) -> gtk::ApplicationWindow {
    let win = AppWindow::new(app, "Water", Some("titan_water4 controls"), Some("lagoon"));
    win.body().append(&NavSlider::new(&tabs(), 1));
    let (checks, inner) = water::panel((4, 18, 4, 18), 0);
    inner.append(&WaterCheck::new("Wi-Fi", "Connected to Home", true));
    inner.append(&WaterCheck::new("Bluetooth", "", false));
    let half = WaterCheck::new("Location", "Caught filling", false);
    half.hold(0.6, 1.5, 10.0);
    inner.append(&half);
    win.body().append(&checks);
    let (sliders, inner) = water::panel((2, 18, 6, 18), 0);
    inner.append(&WaterSlider::new("Brightness", 40.0));
    let held = WaterSlider::new("Volume", 70.0);
    held.hold(70.0, 1.0, true);
    {
        let mut skin = held.skin();
        skin.poke = Some((0.0, -0.5, 0.7, 0.0));
        for _ in 0..12 {
            skin.step(1.0 / 60.0);
        }
    }
    inner.append(&held);
    win.body().append(&sliders);
    win.upcast()
}

fn water2_page(app: &gtk::Application) -> gtk::ApplicationWindow {
    let win = AppWindow::new(app, "Water", Some("more titan_water4 controls"), Some("dusk"));
    let nav = NavSlider::new(&tabs(), 0);
    win.body().append(&nav);
    let (radios, inner) = water::panel((12, 18, 10, 18), 0);
    let rd = WaterRadio::new("Screen timeout", &[("30 seconds", "Saves the most"), ("1 minute", "Default"), ("Never", "Charging only")], 1);
    rd.hold_blob(1.6, 0.0);
    {
        let (_, mut rings) = rd.skins();
        rings[0].poke = Some((0.0, 0.0, 0.5, 0.14));
        for _ in 0..12 {
            rings[0].step(1.0 / 60.0);
        }
    }
    inner.append(&rd);
    win.body().append(&radios);
    let rows = gtk::Box::new(gtk::Orientation::Vertical, 8);
    for i in 0..14 {
        rows.append(&frame::row(&format!("Row {}", i + 1), None, Some("In a scrolled page")));
    }
    let (sc, _, bar) = titan_ui::scroll::water_scroll(&rows, water::ACCENT);
    sc.set_vexpand(true);
    win.body().append(&sc);
    // once laid out: the pill held stretched, the bar held showing
    glib::timeout_add_local_once(std::time::Duration::from_millis(1500), move || {
        nav.hold(120.0, 420.0, 0.3, 0.3, 2.5, 12.0);
        bar.hold(1.0, 8.0);
    });
    win.upcast()
}

/// glass buttons side by side, in a few arrangements (the "only the last of a row is glass" bug)
fn rows_page(app: &gtk::Application) -> gtk::ApplicationWindow {
    let win = AppWindow::new(app, "Rows", Some("glass buttons side by side"), Some("lagoon"));
    let row = |spacing: i32, homogeneous: bool, n: usize, wrap: bool| {
        let r = gtk::Box::new(gtk::Orientation::Horizontal, spacing);
        r.set_homogeneous(homogeneous);
        for i in 0..n {
            let b = GlassButton::new(Some(&format!("B{}", i + 1))).with_height(60);
            b.set_hexpand(true);
            if wrap {
                let w = gtk::Box::new(gtk::Orientation::Horizontal, 0);
                w.set_hexpand(true);
                w.append(&b);
                r.append(&w);
            } else {
                r.append(&b);
            }
        }
        r
    };
    let page = gtk::Box::new(gtk::Orientation::Vertical, 14);
    page.append(&frame::section("homogeneous, 10 px"));
    page.append(&row(10, true, 3, false));
    page.append(&frame::section("homogeneous, 40 px"));
    page.append(&row(40, true, 3, false));
    page.append(&frame::section("hexpand, 10 px"));
    page.append(&row(10, false, 3, false));
    page.append(&frame::section("each in a box, 10 px"));
    page.append(&row(10, true, 3, true));
    // TITAN_UI_ROWS_SLIDE=1: the rows slide in from another page (a Gtk.Stack), as an app's pages do
    if std::env::var("TITAN_UI_ROWS_SLIDE").is_ok_and(|v| v == "1") {
        let stack = gtk::Stack::new();
        stack.set_transition_type(gtk::StackTransitionType::SlideLeftRight);
        stack.set_vexpand(true);
        stack.add_named(&gtk::Label::new(Some("first page")), Some("first"));
        stack.add_named(&page, Some("rows"));
        win.body().append(&stack);
        let st = stack.clone();
        glib::timeout_add_local_once(std::time::Duration::from_millis(1500), move || st.set_visible_child_name("rows"));
    } else {
        win.body().append(&page);
    }
    win.upcast()
}

fn main() -> glib::ExitCode {
    let page = std::env::args().nth(1).unwrap_or_else(|| "foundation".into());
    let app = gtk::Application::builder()
        .application_id("org.titanpocket.UiDemo")
        .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.connect_activate(move |app| {
        let win = match page.as_str() {
            "droplets" => droplets(app),
            "glass" => glass(app),
            "frame" => frame_page(app, false),
            "dialog" => frame_page(app, true),
            "water" => water_page(app),
            "water2" => water2_page(app),
            "rows" => rows_page(app),
            _ => foundation(app),
        };
        win.present();
    });
    app.run_with_args::<&str>(&[])
}
