//! The TitanWater look for GTK's own widgets (titan_ui4.install_theme, add_css, label, classes;
//! titan_water4.install_css), and the Home wallpaper choice (titan_ui4.home_wallpaper).

use gtk::{gdk, prelude::*};
use std::cell::Cell;

use crate::assets::{asset, wallpapers};

thread_local! {
    static INSTALLED: Cell<bool> = const { Cell::new(false) };
}

/// the theme, under each app's own CSS (APPLICATION - 1: over GTK's dark variant, which loads at
/// SETTINGS when prefer-dark is set), and the glass panels' CSS
pub fn install_theme(display: &gdk::Display) {
    if INSTALLED.with(|i| i.replace(true)) {
        return;
    }
    gtk::Settings::for_display(display).set_gtk_application_prefer_dark_theme(true);
    let css = gtk::CssProvider::new();
    css.load_from_data(&asset("theme4.css"));
    gtk::style_context_add_provider_for_display(display, &css, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION - 1);
    let water = gtk::CssProvider::new();
    water.load_from_data(&asset("water4.css"));
    gtk::style_context_add_provider_for_display(display, &water, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
}

/// an app's own CSS, above the theme
pub fn add_css(display: &gdk::Display, data: &str) {
    let css = gtk::CssProvider::new();
    css.load_from_data(data);
    gtk::style_context_add_provider_for_display(display, &css, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
}

pub fn classes<W: IsA<gtk::Widget>>(w: &W, names: &[&str]) {
    for n in names {
        w.add_css_class(n);
    }
}

/// a label with the given CSS classes (titan_ui4.label)
pub fn label(text: &str, css: &[&str], xalign: f32) -> gtk::Label {
    let l = gtk::Label::new(Some(text));
    l.set_xalign(xalign);
    classes(&l, css);
    l
}

/// The Home screen's wallpaper ([shell] in weston.ini, set by Display)
#[derive(Debug, Clone, PartialEq)]
pub enum HomeWallpaper {
    /// one of the board's, by name
    Wall(String),
    Image(String),
    /// 0xRRGGBB
    Color(u32),
}

fn weston_ini() -> std::path::PathBuf {
    let home = std::env::var("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".config"));
    let user = home.join("weston.ini");
    if user.exists() { user } else { "/etc/xdg/weston/weston.ini".into() }
}

pub fn home_wallpaper() -> HomeWallpaper {
    let mut keys = std::collections::HashMap::new();
    let mut section = String::new();
    for line in std::fs::read_to_string(weston_ini()).unwrap_or_default().lines() {
        let t = line.trim();
        if t.starts_with('[') {
            section = t.trim_matches(|c| c == '[' || c == ']').trim().to_string();
        } else if section == "shell" && t.contains('=') && !t.starts_with('#') {
            let (k, v) = t.split_once('=').unwrap();
            keys.insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    let home = keys.get("home-wallpaper").map(|s| s.to_lowercase()).unwrap_or_else(|| "aurora".into());
    if wallpapers().contains_key(&home) {
        return HomeWallpaper::Wall(home);
    }
    if home == "image" {
        if let Some(img) = keys.get("background-image").filter(|p| std::path::Path::new(p).exists()) {
            return HomeWallpaper::Image(img.clone());
        }
        if let Some(c) = keys.get("background-color")
            && let Ok(v) = u32::from_str_radix(c.trim_start_matches("0x"), 16)
        {
            return HomeWallpaper::Color(v & 0xFF_FFFF);
        }
    }
    HomeWallpaper::Wall("aurora".into())
}
