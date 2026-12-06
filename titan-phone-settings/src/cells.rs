//! The Cells page: the cell the phone is camped on and the neighbours the modem lists, with
//! everything it reports about them (private/phone-apps.md, "Cell towers").
//!
//! The data comes from `titan-cellloc cells --json SECS` (titan-phone), which asks the modem on
//! titan-cellloc's own AT channel and prints a line of JSON every SECS seconds until its stdin
//! closes. The page runs it only while it is on screen, so it costs nothing otherwise; leaving
//! the page or closing the app ends it.
//!
//! With a tower database on the phone the report also says where each tower is, and the last
//! GPS position; the map (map.rs) shows them, and the serving cell's rows say how far it is.
//!
//! Cell id, TAC and PCI locate the phone: they show masked until "Show cell identities" is on,
//! and nothing here logs them or the positions.
use gtk::{glib, prelude::*};
use serde_json::Value;
use std::{
    cell::{Cell, RefCell},
    io::Read,
    os::unix::io::AsRawFd,
    process::{Child, Command, Stdio},
    rc::{Rc, Weak},
    time::{SystemTime, UNIX_EPOCH},
};
use crate::map::{self, TowerMap};
use titan_ui::{check::WaterCheck, frame, theme, water};

const CELLLOC: &str = "titan-cellloc";
const EVERY: u32 = 3; // seconds between reports while the page shows
const TA_M: f64 = 78.12; // LTE timing advance step, one way

pub const CSS: &str = "
.cell-value { font-size: 19px; color: rgba(255, 255, 255, 0.88); }
.cell-key { font-size: 17px; color: rgba(255, 255, 255, 0.70); }
.cell-head { font-size: 20px; font-weight: bold; color: white; }
.cell-note { font-size: 16px; color: #9FE3FF; }
.cell-err { color: #FF6B7A; }
";

/// the serving cell's rows, in order
const SERVING: &[&str] = &["Technology", "Band", "EARFCN", "Frequency", "Bandwidth", "PCI", "Cell ID", "TAC", "MCC / MNC", "RSRP", "RSRQ", "SINR", "RSSI", "Timing advance", "CQI", "Tower", "Distance"];

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn int(v: &Value, k: &str) -> Option<i64> {
    v.get(k).and_then(Value::as_i64)
}

fn float(v: &Value, k: &str) -> Option<f64> {
    v.get(k).and_then(Value::as_f64)
}

fn text<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str)
}

/// an identity, hidden but for its last two digits unless shown
fn ident(s: String, reveal: bool) -> String {
    match (reveal, s.len()) {
        (true, _) => s,
        (false, n) if n <= 3 => "•••".into(),
        (false, n) => format!("•••{}", &s[n - 2..]),
    }
}

fn km(m: f64) -> String {
    if m < 1000.0 { format!("{:.0} m", (m / 10.0).round() * 10.0) } else { format!("{:.1} km", m / 1000.0) }
}

fn age(s: i64) -> String {
    match s {
        ..120 => "just now".into(),
        ..7200 => format!("{} min ago", s / 60),
        ..172800 => format!("{} h ago", s / 3600),
        _ => format!("{} days ago", s / 86400),
    }
}

/// How far a cell's tower is from the phone's last GPS position, and how old that is
fn tower_distance(c: &Value, report: &Value) -> Option<(f64, i64)> {
    let site = c.get("site")?;
    let phone = report.get("phone")?;
    let d = map::dist((float(phone, "lat")?, float(phone, "lon")?), (float(site, "lat")?, float(site, "lon")?));
    Some((d, int(phone, "age").unwrap_or(0)))
}

fn mhz(khz: i64) -> String {
    if khz % 1000 == 0 { format!("{} MHz", khz / 1000) } else { format!("{:.1} MHz", khz as f64 / 1000.0) }
}

fn rat(act: i64) -> &'static str {
    match act {
        0 | 1 | 3 => "GSM",
        2 | 4 | 5 | 6 => "UMTS",
        7 => "LTE",
        _ => "?",
    }
}

/// The text for each of a cell's fields (SERVING's names), from one cell of the report and,
/// for the serving cell, the report's signal and bandwidth
pub fn cell_fields(c: &Value, report: Option<&Value>, reveal: bool) -> Vec<(&'static str, String)> {
    let act = int(c, "act").unwrap_or(-1);
    let mut f: Vec<(&'static str, String)> = vec![("Technology", text(c, "rat").unwrap_or("?").to_string())];
    if let Some(b) = int(c, "band") {
        f.push(("Band", format!("B{b}")));
    }
    if let Some(a) = int(c, "arfcn") {
        f.push((if act == 7 { "EARFCN" } else { "Channel" }, a.to_string()));
    }
    if let Some(m) = float(c, "dl_mhz") {
        f.push(("Frequency", format!("{m:.1} MHz down")));
    }
    if let Some(r) = report {
        match (int(r, "bw_khz"), int(r, "scell_bw_khz")) {
            (Some(p), Some(s)) => f.push(("Bandwidth", format!("{} + {} (CA)", mhz(p), mhz(s)))),
            (Some(p), None) => f.push(("Bandwidth", mhz(p))),
            _ => {}
        }
    }
    if let Some(p) = int(c, "pci") {
        f.push((if act == 7 { "PCI" } else { "PSC" }, if reveal { p.to_string() } else { "•••".into() }));
    }
    if let Some(ci) = int(c, "ci") {
        let mut s = ident(format!("{ci:X}"), reveal);
        if act == 7 && reveal {
            s += &format!("  (eNB {}, sector {})", ci >> 8, ci & 0xff);
        }
        f.push(("Cell ID", s));
    }
    if let Some(a) = int(c, "area") {
        f.push((if act == 7 { "TAC" } else { "LAC" }, ident(format!("{a:X}"), reveal)));
    }
    if let Some(mcc) = int(c, "mcc") {
        f.push(("MCC / MNC", format!("{mcc:03} / {}", text(c, "mnc").unwrap_or("?"))));
    }
    if let Some(v) = float(c, "rsrp") {
        f.push(("RSRP", format!("{v:.1} dBm")));
    }
    if let Some(v) = float(c, "rsrq") {
        f.push(("RSRQ", format!("{v:.1} dB")));
    }
    if let Some(v) = int(c, "rssnr") {
        f.push(("SINR", format!("{v} (RSSNR)")));
    }
    if let Some(v) = report.and_then(|r| float(r, "rssi")) {
        f.push(("RSSI", format!("{v:.0} dBm")));
    }
    if let Some(t) = int(c, "ta") {
        f.push(("Timing advance", format!("{t}  (about {:.0} m)", t as f64 * TA_M)));
    }
    if let Some(q) = int(c, "cqi") {
        f.push(("CQI", q.to_string()));
    }
    if let Some(r) = report {
        let tower = match c.get("site") {
            Some(s) => {
                let how = match text(s, "how") {
                    Some("site") => "on the map (another sector of its site)",
                    Some("pci") => "on the map (the nearest with its PCI)",
                    Some("beacondb") => "on the map, roughly (BeaconDB's estimate)",
                    _ => "on the map",
                };
                match float(s, "range").filter(|&m| m > 0.0) {
                    Some(m) => format!("{how}, spread {}", km(m)),
                    None => how.to_string(),
                }
            }
            None if r.get("tower_db").is_some() => {
                let db = if r.get("tower_db").and_then(Value::as_bool) == Some(false) { "no tower database on the phone" } else { "not in the tower database" };
                match text(r, "beacondb") {
                    Some("unknown") => format!("{db}; BeaconDB doesn't know it"),
                    Some("failed") => format!("{db}; BeaconDB didn't answer"),
                    _ => db.to_string(),
                }
            }
            None => return f,
        };
        f.push(("Tower", tower));
        if let Some((d, a)) = tower_distance(c, r) {
            f.push(("Distance", format!("{} from the last GPS position ({})", km(d), age(a))));
        }
    }
    f
}

/// A neighbour's two lines: what it is, and its signal
pub fn neighbour_lines(c: &Value, report: Option<&Value>, reveal: bool) -> (String, String) {
    let act = int(c, "act").unwrap_or(-1);
    let mut head = vec![text(c, "rat").unwrap_or("?").to_string()];
    if let Some(p) = int(c, "pci") {
        head.push(format!("{} {}", if act == 7 { "PCI" } else { "PSC" }, if reveal { p.to_string() } else { "•••".into() }));
    }
    if let Some(b) = int(c, "band") {
        head.push(format!("B{b}"));
    }
    if let Some(a) = int(c, "arfcn") {
        head.push(format!("{} {a}", if act == 7 { "EARFCN" } else { "ch" }));
    }
    if let Some(ci) = int(c, "ci") {
        head.push(format!("cell {}", ident(format!("{ci:X}"), reveal)));
    }
    let mut sig = vec![];
    if let Some(v) = float(c, "rsrp") {
        sig.push(format!("RSRP {v:.1} dBm"));
    }
    if let Some(v) = float(c, "rsrq") {
        sig.push(format!("RSRQ {v:.1} dB"));
    }
    if let Some(v) = int(c, "rssnr") {
        sig.push(format!("RSSNR {v}"));
    }
    if sig.is_empty() {
        sig.push("no signal reported".into());
    }
    if let Some((d, _)) = report.and_then(|r| tower_distance(c, r)) {
        sig.push(format!("tower {}", km(d)));
    }
    (head.join("  ·  "), sig.join("  ·  "))
}

/// The network lines above the cells
pub fn network_fields(r: &Value) -> Vec<(&'static str, String)> {
    let mut f = vec![];
    f.push(("Registration", text(r, "reg_text").unwrap_or("—").to_string()));
    let code = text(r, "operator");
    let op = match (text(r, "carrier"), code) {
        (Some(n), Some(c)) if n != c => format!("{n} ({c})"),
        (_, Some(c)) => c.to_string(),
        _ => "—".into(),
    };
    f.push(("Operator", op));
    if let Some(a) = int(r, "cops_act") {
        f.push(("Technology", rat(a).to_string()));
    }
    f
}

pub struct CellsPage {
    pub root: gtk::Box,
    status: gtk::Label,
    net: gtk::Box,
    map: Rc<TowerMap>,
    map_panel: gtk::Widget,
    serving: gtk::Box,
    neigh_title: gtk::Label,
    neighbours: gtk::Box,
    reveal: Cell<bool>,
    report: RefCell<Option<Value>>,
    child: RefCell<Option<Child>>,
    watch: RefCell<Option<glib::SourceId>>,
    tick: RefCell<Option<glib::SourceId>>,
    buf: RefCell<Vec<u8>>,
}

/// a key and its value in a row; the value wraps under narrow widths
fn kv(key: &str, value: &str) -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    b.set_margin_top(3);
    b.set_margin_bottom(3);
    let k = theme::label(key, &["cell-key"], 0.0);
    k.set_valign(gtk::Align::Start);
    let v = theme::label(value, &["cell-value"], 1.0);
    v.set_hexpand(true);
    v.set_wrap(true);
    v.set_selectable(false);
    b.append(&k);
    b.append(&v);
    b
}

fn clear(b: &gtk::Box) {
    while let Some(c) = b.first_child() {
        b.remove(&c);
    }
}

impl CellsPage {
    pub fn new() -> Rc<CellsPage> {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 8);
        root.set_margin_bottom(18);

        let (p, inner) = water::panel((10, 18, 10, 18), 2);
        let status = theme::label("", &["cell-note"], 0.0);
        status.set_wrap(true);
        inner.append(&status);
        let net = gtk::Box::new(gtk::Orientation::Vertical, 0);
        inner.append(&net);
        root.append(&p);

        // the map, when there's a tower or the phone to put on it
        let map = TowerMap::new();
        let (map_panel, inner) = water::panel((6, 6, 6, 6), 0);
        inner.append(&map.root);
        let legend = theme::label(
            "Orange: the serving tower · purple: neighbours · blue: the phone's last GPS position. Map tiles come from OpenStreetMap's server, which sees the area shown, as in Maps.",
            &["cell-key"],
            0.0,
        );
        legend.set_wrap(true);
        legend.set_margin_start(10);
        legend.set_margin_end(10);
        legend.set_margin_top(6);
        legend.set_margin_bottom(4);
        inner.append(&legend);
        map_panel.set_visible(false);
        root.append(&map_panel);

        root.append(&frame::section("Serving cell"));
        let (p, serving) = water::panel((10, 18, 10, 18), 0);
        root.append(&p);

        let neigh_title = frame::section("Neighbours");
        root.append(&neigh_title);
        let (p, neighbours) = water::panel((10, 18, 10, 18), 10);
        root.append(&p);

        let (p, inner) = water::panel((4, 8, 4, 8), 0);
        let show = WaterCheck::new("Show cell identities", "cell ID, TAC and PCI in full", false);
        inner.append(&show);
        root.append(&p);

        let page = Rc::new(CellsPage {
            root,
            status,
            net,
            map,
            map_panel: map_panel.upcast(),
            serving,
            neigh_title,
            neighbours,
            reveal: Cell::new(false),
            report: RefCell::default(),
            child: RefCell::default(),
            watch: RefCell::default(),
            tick: RefCell::default(),
            buf: RefCell::default(),
        });
        let w = Rc::downgrade(&page);
        show.connect_toggled(move |_, on| {
            if let Some(p) = w.upgrade() {
                p.reveal.set(on);
                p.show();
            }
        });
        page.show();
        page
    }

    /// on screen or not: the reports run only while it is
    pub fn set_active(self: &Rc<Self>, on: bool) {
        if on && self.child.borrow().is_none() {
            self.start();
        } else if !on {
            self.stop();
        }
    }

    fn start(self: &Rc<Self>) {
        let bin = std::env::var("TITAN_CELLLOC").unwrap_or_else(|_| CELLLOC.into());
        let child = Command::new(&bin)
            .args(["cells", "--json", &EVERY.to_string()])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        let child = match child {
            Ok(c) => c,
            Err(e) => {
                self.say(&format!("{bin}: {e}"), true);
                return;
            }
        };
        let fd = child.stdout.as_ref().unwrap().as_raw_fd();
        *self.child.borrow_mut() = Some(child);
        self.buf.borrow_mut().clear();
        if self.report.borrow().is_none() {
            self.say("asking the modem…", false);
        }
        let w: Weak<Self> = Rc::downgrade(self);
        let id = glib::unix_fd_add_local(fd, glib::IOCondition::IN | glib::IOCondition::HUP, move |_, _| match w.upgrade() {
            Some(p) => p.read(),
            None => glib::ControlFlow::Break,
        });
        *self.watch.borrow_mut() = Some(id);
        // the age of the last report
        let w: Weak<Self> = Rc::downgrade(self);
        let id = glib::timeout_add_seconds_local(1, move || match w.upgrade() {
            Some(p) => {
                p.show_age();
                glib::ControlFlow::Continue
            }
            None => glib::ControlFlow::Break,
        });
        *self.tick.borrow_mut() = Some(id);
    }

    fn stop(&self) {
        if let Some(id) = self.watch.take() {
            id.remove();
        }
        if let Some(id) = self.tick.take() {
            id.remove();
        }
        if let Some(mut c) = self.child.take() {
            drop(c.stdin.take()); // its end of input: it stops after the report it's on
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    fn read(self: &Rc<Self>) -> glib::ControlFlow {
        let mut chunk = [0u8; 8192];
        let n = {
            let mut child = self.child.borrow_mut();
            let Some(out) = child.as_mut().and_then(|c| c.stdout.as_mut()) else { return glib::ControlFlow::Break };
            out.read(&mut chunk).unwrap_or(0)
        };
        if n == 0 {
            self.watch.take();
            self.stop();
            self.say("the cell report stopped", true);
            return glib::ControlFlow::Break;
        }
        let lines: Vec<Vec<u8>> = {
            let mut buf = self.buf.borrow_mut();
            buf.extend_from_slice(&chunk[..n]);
            let mut lines = vec![];
            while let Some(i) = buf.iter().position(|&b| b == b'\n') {
                lines.push(buf.drain(..=i).collect());
            }
            lines
        };
        if let Some(v) = lines.iter().rev().find_map(|l| serde_json::from_slice::<Value>(l).ok()) {
            *self.report.borrow_mut() = Some(v);
            self.show();
        }
        glib::ControlFlow::Continue
    }

    fn say(&self, text: &str, error: bool) {
        self.status.set_text(text);
        if error {
            self.status.add_css_class("cell-err");
        } else {
            self.status.remove_css_class("cell-err");
        }
    }

    fn show_age(&self) {
        let r = self.report.borrow();
        let Some(r) = r.as_ref() else { return };
        let errors: Vec<&str> = r.get("errors").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
        let age = now().saturating_sub(int(r, "time").unwrap_or(0) as u64);
        let when = if age < 2 { "updated now".to_string() } else { format!("updated {age} s ago") };
        if errors.is_empty() {
            self.say(&when, false);
        } else {
            self.say(&format!("{when}; {}", errors.join("; ")), true);
        }
    }

    /// the last report on the page
    fn show(&self) {
        let reveal = self.reveal.get();
        clear(&self.net);
        clear(&self.serving);
        clear(&self.neighbours);
        let r = self.report.borrow();
        let Some(r) = r.as_ref() else {
            self.serving.append(&theme::label("—", &["cell-value"], 0.0));
            self.neighbours.append(&theme::label("—", &["cell-value"], 0.0));
            return;
        };
        for (k, v) in network_fields(r) {
            self.net.append(&kv(k, &v));
        }
        let marks = map::marks(r);
        self.map_panel.set_visible(!marks.is_empty());
        let towers = marks.iter().any(|m| m.kind != map::Kind::Phone);
        self.map.set(marks, (!towers).then_some("No tower position: only the phone's last GPS position"));
        let cells: Vec<&Value> = r.get("cells").and_then(Value::as_array).map(|a| a.iter().collect()).unwrap_or_default();
        match cells.iter().find(|c| c.get("serving").and_then(Value::as_bool) == Some(true)) {
            Some(s) => {
                let mut fields = cell_fields(s, Some(r), reveal);
                fields.sort_by_key(|(k, _)| SERVING.iter().position(|n| n == k).unwrap_or(usize::MAX));
                for (k, v) in fields {
                    self.serving.append(&kv(k, &v));
                }
            }
            None => self.serving.append(&theme::label("The modem lists no serving cell", &["cell-value"], 0.0)),
        }
        let neigh: Vec<&&Value> = cells.iter().filter(|c| c.get("serving").and_then(Value::as_bool) != Some(true)).collect();
        self.neigh_title.set_text(&format!("NEIGHBOURS ({})", neigh.len()));
        if neigh.is_empty() {
            self.neighbours.append(&theme::label("None listed", &["cell-value"], 0.0));
        }
        for c in neigh {
            let (head, sig) = neighbour_lines(c, Some(r), reveal);
            let b = gtk::Box::new(gtk::Orientation::Vertical, 2);
            let h = theme::label(&head, &["cell-head"], 0.0);
            h.set_wrap(true);
            b.append(&h);
            let s = theme::label(&sig, &["cell-value"], 0.0);
            s.set_wrap(true);
            b.append(&s);
            self.neighbours.append(&b);
        }
        self.show_age();
    }
}

impl Drop for CellsPage {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // made-up values only
    const REPORT: &str = r#"{"time":1,"reg":1,"reg_text":"registered, home","operator":"00101","carrier":"Test Net","cops_act":7,
        "rssi":-65.00,"bw_khz":20000,
        "cells":[{"serving":true,"rat":"LTE","act":7,"ci":27440068,"area":94,"mcc":1,"mnc":"01","pci":101,"arfcn":66486,"band":66,"dl_mhz":2115.00,"rsrp":-95.00,"rsrq":-10.00,"ta":5,"rssnr":12,"cqi":15},
                 {"serving":false,"rat":"LTE","act":7,"pci":202,"arfcn":66486,"band":66,"dl_mhz":2115.00,"rsrp":-105.00,"rsrq":-12.50}],"errors":[]}"#;

    fn get<'a>(f: &'a [(&str, String)], k: &str) -> &'a str {
        f.iter().find(|(n, _)| *n == k).map(|(_, v)| v.as_str()).unwrap_or("")
    }

    #[test]
    fn serving_fields() {
        let r: Value = serde_json::from_str(REPORT).unwrap();
        let s = &r["cells"][0];
        let f = cell_fields(s, Some(&r), false);
        assert_eq!(get(&f, "Band"), "B66");
        assert_eq!(get(&f, "EARFCN"), "66486");
        assert_eq!(get(&f, "Bandwidth"), "20 MHz");
        assert_eq!(get(&f, "PCI"), "•••");
        assert_eq!(get(&f, "Cell ID"), "•••C4");
        assert_eq!(get(&f, "TAC"), "•••");
        assert_eq!(get(&f, "MCC / MNC"), "001 / 01");
        assert_eq!(get(&f, "SINR"), "12 (RSSNR)");
        assert_eq!(get(&f, "RSSI"), "-65 dBm");
        assert_eq!(get(&f, "Timing advance"), "5  (about 391 m)");
        let f = cell_fields(s, Some(&r), true);
        assert_eq!(get(&f, "PCI"), "101");
        assert_eq!(get(&f, "Cell ID"), "1A2B3C4  (eNB 107187, sector 196)");
    }

    #[test]
    fn neighbours_and_network() {
        let r: Value = serde_json::from_str(REPORT).unwrap();
        let (h, s) = neighbour_lines(&r["cells"][1], None, false);
        assert_eq!(h, "LTE  ·  PCI •••  ·  B66  ·  EARFCN 66486");
        assert_eq!(s, "RSRP -105.0 dBm  ·  RSRQ -12.5 dB");
        let n = network_fields(&r);
        assert_eq!(get(&n, "Operator"), "Test Net (00101)");
        assert_eq!(get(&n, "Registration"), "registered, home");
    }

    #[test]
    fn tower_rows() {
        // made-up places, about 1.1 km apart
        let r: Value = serde_json::from_str(
            r#"{"tower_db":true,"phone":{"lat":10.01,"lon":20.0,"age":300},
                "cells":[{"serving":true,"act":7,"site":{"lat":10.0,"lon":20.0,"range":800,"how":"site"}},
                         {"serving":false,"act":7,"rsrp":-100.0,"site":{"lat":10.0,"lon":20.02,"range":0,"how":"pci"}}]}"#,
        )
        .unwrap();
        let f = cell_fields(&r["cells"][0], Some(&r), false);
        assert_eq!(get(&f, "Tower"), "on the map (another sector of its site), spread 800 m");
        assert_eq!(get(&f, "Distance"), "1.1 km from the last GPS position (5 min ago)");
        let (_, sig) = neighbour_lines(&r["cells"][1], Some(&r), false);
        assert_eq!(sig, "RSRP -100.0 dBm  ·  tower 2.5 km");
        let none: Value = serde_json::from_str(r#"{"tower_db":false,"cells":[{"serving":true,"act":7}]}"#).unwrap();
        assert_eq!(get(&cell_fields(&none["cells"][0], Some(&none), false), "Tower"), "no tower database on the phone");
        let unk: Value = serde_json::from_str(r#"{"tower_db":true,"beacondb":"unknown","cells":[{"serving":true,"act":7}]}"#).unwrap();
        assert_eq!(get(&cell_fields(&unk["cells"][0], Some(&unk), false), "Tower"), "not in the tower database; BeaconDB doesn't know it");
        let old: Value = serde_json::from_str(r#"{"cells":[{"serving":true,"act":7}]}"#).unwrap();
        assert_eq!(get(&cell_fields(&old["cells"][0], Some(&old), false), "Tower"), "");
    }
}
