//! titan-timezone: the Titan Pocket's time zone picker, on titan-ui (the Rust port of the Python
//! titan-timezone in the overlay).
//!
//! Sets /etc/localtime (a symlink into /usr/share/zoneinfo) and /etc/timezone, like
//! `timedatectl set-timezone` without systemd-timedated on D-Bus. The panel clock notices the
//! change by itself. The zones are the TZif files under the ten geographic regions, and UTC;
//! each one's offset now comes from the C library (TZ set to the zone, then localtime_r).

use gtk::prelude::*;
use gtk::{glib, pango};
use std::{
    cell::RefCell,
    ffi::{CStr, CString},
    path::Path,
    rc::Rc,
};
use titan_ui::{
    app,
    frame::{self, AppWindow},
    theme, water,
};

unsafe extern "C" {
    fn tzset();
}

const ZONEINFO: &str = "/usr/share/zoneinfo";
const REGIONS: [&str; 10] =
    ["Africa", "America", "Antarctica", "Arctic", "Asia", "Atlantic", "Australia", "Europe", "Indian", "Pacific"];

const CSS: &str = "
.city { font-size: 24px; }
.detail { font-size: 17px; color: rgba(255, 255, 255, 0.78); }
.offset { font-size: 20px; font-family: monospace; color: rgba(255, 255, 255, 0.78); }
entry { min-height: 56px; font-size: 22px; }
list row { min-height: 72px; padding: 0 16px; }
.current { color: #7BE07B; }
";

/// the zone /etc/localtime points at
fn current_zone() -> String {
    match std::fs::read_link("/etc/localtime") {
        Ok(t) => {
            let t = t.to_string_lossy().into_owned();
            match t.split_once("zoneinfo/") {
                Some((_, z)) => z.to_string(),
                None => t,
            }
        }
        Err(_) => "Etc/UTC".into(),
    }
}

fn is_tzif(p: &Path) -> bool {
    use std::io::Read;
    let mut b = [0u8; 4];
    std::fs::File::open(p).and_then(|mut f| f.read_exact(&mut b)).is_ok() && &b == b"TZif"
}

/// every zone under the regions, and UTC, sorted (as Python's zoneinfo.available_timezones gave)
fn all_zones(root: &Path) -> Vec<String> {
    fn walk(dir: &Path, rel: &str, out: &mut Vec<String>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let p = e.path();
            let r = format!("{rel}/{name}");
            if p.is_dir() {
                walk(&p, &r, out);
            } else if is_tzif(&p) {
                out.push(r);
            }
        }
    }
    let mut zones = Vec::new();
    for r in REGIONS {
        walk(&root.join(r), r, &mut zones);
    }
    zones.push("UTC".into());
    zones.sort();
    zones
}

/// the zone's offset from UTC now, in minutes, and the time there formatted with `fmt`
fn zone_now(zone: &str, fmt: &str) -> (i64, String) {
    let tz = if zone == "UTC" { "Etc/UTC" } else { zone };
    let old = std::env::var_os("TZ");
    // SAFETY: the app is single-threaded where this runs (GTK's main thread)
    unsafe { std::env::set_var("TZ", format!(":{tz}")) };
    let (off, text) = unsafe {
        tzset();
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        let mut buf = [0 as libc::c_char; 64];
        let f = CString::new(fmt).unwrap();
        let n = libc::strftime(buf.as_mut_ptr(), buf.len(), f.as_ptr(), &tm);
        let s = if n > 0 { CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned() } else { String::new() };
        (tm.tm_gmtoff / 60, s)
    };
    match old {
        Some(v) => unsafe { std::env::set_var("TZ", v) },
        None => unsafe { std::env::remove_var("TZ") },
    }
    unsafe { tzset() };
    (off, text)
}

/// "UTC+5:30", "UTC−3", "UTC+0"
fn offset_text(minutes: i64) -> String {
    let sign = if minutes >= 0 { "+" } else { "−" };
    let m = minutes.abs();
    if m % 60 != 0 { format!("UTC{sign}{}:{:02}", m / 60, m % 60) } else { format!("UTC{sign}{}", m / 60) }
}

/// "Kolkata", "Asia"; "Argentina / Buenos Aires"...; UTC's region
fn city_region(zone: &str) -> (String, String) {
    let parts: Vec<&str> = zone.split('/').collect();
    let city = parts.last().unwrap().replace('_', " ");
    let region = parts[..parts.len() - 1].iter().map(|p| p.replace('_', " ")).collect::<Vec<_>>().join(" / ");
    (city, if region.is_empty() { "Coordinated Universal Time".into() } else { region })
}

/// what the search box matches against
fn key(zone: &str) -> String {
    zone.to_lowercase().replace('_', " ")
}

fn matches(key: &str, text: &str) -> bool {
    let t = text.trim().to_lowercase();
    t.is_empty() || t.split_whitespace().all(|w| key.contains(w))
}

fn set_zone(zone: &str) -> std::io::Result<()> {
    let path = Path::new(ZONEINFO).join(if zone == "UTC" { "Etc/UTC" } else { zone });
    if !path.is_file() {
        return Err(std::io::Error::other(format!("unknown time zone {zone}")));
    }
    // systemd-timedated sets /etc/localtime and /etc/timezone; the session's user may ask it
    // (polkit, 50-titan-session.rules)
    let zone = if zone == "UTC" { "Etc/UTC" } else { zone };
    let out = std::process::Command::new("timedatectl").args(["set-timezone", zone]).stdin(std::process::Stdio::null()).output()?;
    if out.status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(String::from_utf8_lossy(&out.stderr).trim().to_string()))
    }
}

struct Row {
    zone: String,
    key: String,
    row: gtk::ListBoxRow,
    name: gtk::Label,
}

struct Timezone {
    win: AppWindow,
    rows: Vec<Row>,
    current: RefCell<String>,
}

impl Timezone {
    fn new(app: &gtk::Application) -> Rc<Self> {
        // the zone and the time are the header's subtitle
        let win = AppWindow::new(app, "Time zone", Some(" "), None);
        theme::add_css(&WidgetExt::display(&win), CSS);
        let search = gtk::SearchEntry::new();
        search.set_placeholder_text(Some("Search city or region"));
        win.body().append(&search);
        let listbox = gtk::ListBox::new();
        listbox.set_selection_mode(gtk::SelectionMode::None);
        listbox.set_activate_on_single_click(true);
        let (p, inner) = water::panel((4, 0, 4, 0), 0);
        p.set_margin_bottom(14);
        inner.append(&listbox);
        win.body().append(&frame::scroll(&p, water::ACCENT));

        let current = current_zone();
        let mut rows = Vec::new();
        for zone in all_zones(Path::new(ZONEINFO)) {
            let (city, region) = city_region(&zone);
            let row = gtk::ListBoxRow::new();
            let hb = gtk::Box::new(gtk::Orientation::Horizontal, 12);
            let vb = gtk::Box::new(gtk::Orientation::Vertical, 0);
            vb.set_valign(gtk::Align::Center);
            vb.set_hexpand(true);
            let name = theme::label(&city, &["city"], 0.0);
            name.set_ellipsize(pango::EllipsizeMode::End);
            vb.append(&name);
            let r = theme::label(&region, &["detail"], 0.0);
            r.set_ellipsize(pango::EllipsizeMode::End);
            vb.append(&r);
            hb.append(&vb);
            hb.append(&theme::label(&offset_text(zone_now(&zone, "").0), &["offset"], 0.0));
            row.set_child(Some(&hb));
            if zone == current {
                name.add_css_class("current");
            }
            listbox.append(&row);
            rows.push(Row { key: key(&zone), zone, row, name });
        }
        let s = Rc::new(Timezone { win, rows, current: RefCell::new(current) });

        let w = Rc::downgrade(&s);
        let se = search.clone();
        listbox.set_filter_func(move |row| {
            let Some(s) = w.upgrade() else { return true };
            s.rows.iter().find(|r| &r.row == row).is_none_or(|r| matches(&r.key, &se.text()))
        });
        let lb = listbox.clone();
        search.connect_search_changed(move |_| lb.invalidate_filter());
        let w = Rc::downgrade(&s);
        listbox.connect_row_activated(move |_, row| {
            if let Some(s) = w.upgrade() {
                s.on_row(row);
            }
        });
        s.update_status();
        let w = Rc::downgrade(&s);
        glib::timeout_add_seconds_local(15, move || match w.upgrade() {
            Some(s) => {
                s.update_status();
                glib::ControlFlow::Continue
            }
            None => glib::ControlFlow::Break,
        });
        search.grab_focus();
        s
    }

    fn update_status(&self) {
        let cur = self.current.borrow().clone();
        let (_, now) = zone_now(&cur, "%a %d %b, %H:%M");
        self.win.header().set_subtitle(Some(&format!("{}  ·  {}", cur.replace('_', " "), now)));
    }

    fn on_row(&self, row: &gtk::ListBoxRow) {
        let Some(r) = self.rows.iter().find(|r| &r.row == row) else { return };
        if let Err(e) = set_zone(&r.zone) {
            self.win.header().set_subtitle(Some(&e.to_string()));
            return;
        }
        for x in &self.rows {
            if x.zone == r.zone {
                x.name.add_css_class("current");
            } else {
                x.name.remove_css_class("current");
            }
        }
        self.current.replace(r.zone.clone());
        self.update_status();
    }
}

fn main() -> glib::ExitCode {
    app::run("org.titanpocket.timezone", Some("titan-timezone"), move |a| {
        let s = Timezone::new(a);
        let win = s.win.clone();
        win.connect_close_request(move |_| {
            let _ = &s;
            glib::Propagation::Proceed
        });
        win
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offsets_and_names() {
        assert_eq!(offset_text(330), "UTC+5:30");
        assert_eq!(offset_text(-180), "UTC−3");
        assert_eq!(offset_text(0), "UTC+0");
        assert_eq!(offset_text(-570), "UTC−9:30");
        assert_eq!(city_region("America/Argentina/Buenos_Aires"), ("Buenos Aires".into(), "America / Argentina".into()));
        assert_eq!(city_region("UTC"), ("UTC".into(), "Coordinated Universal Time".into()));
        assert!(matches(&key("America/New_York"), "new york"));
        assert!(matches(&key("America/New_York"), "  "));
        assert!(!matches(&key("Europe/Paris"), "new"));
        assert_eq!(zone_now("Asia/Kolkata", "").0, 330);
        assert_eq!(zone_now("UTC", "").0, 0);
        let z = all_zones(Path::new(ZONEINFO));
        assert!(z.contains(&"Europe/Paris".to_string()) && z.contains(&"UTC".to_string()));
        assert!(!z.iter().any(|x| x.starts_with("Etc/") || x.starts_with("posix")));
    }
}
