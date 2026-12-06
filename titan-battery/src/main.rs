//! titan-battery-gui: the Titan Pocket's Battery app, on titan-ui (the Rust port of the Python
//! titan-battery-gui in the overlay).
//!
//! The battery now (the OZ8806 gauge), a graph of its level over the last day or week, and the
//! charge limit. The history is titan-charge's log (/var/log/titan-charge/YYYY-MM.csv: a line
//! when the percentage changes, at plugging in and out, and every minute while plugged in); the
//! graph shades when the screen was on and when the phone was plugged in. While the phone sleeps
//! nothing is logged, so a drop that happened asleep shows at the next wake.
//!
//! The limit buttons run `titan-charge limit N` (100: none): at the limit charging stops and the
//! phone runs from USB; it resumes 5 % below.

use gtk::prelude::*;
use gtk::{cairo, glib, pango};
use std::{
    cell::{Cell, RefCell},
    ffi::{CStr, CString},
    rc::Rc,
};
use titan_ui::{
    app,
    frame::{self, AppWindow, Choice},
    theme, water,
};

const GAUGE: &str = "/sys/class/power_supply/oz8806-battery/";
const CHARGER_612: &str = "/sys/class/power_supply/mt6370-charger/"; // Linux 6.12
const LOG_DIR: &str = "/var/log/titan-charge";
const TOOL: &str = "/usr/local/bin/titan-charge";
const LIMITS: [i64; 5] = [80, 85, 90, 95, 100];
const CAPACITY_MAH: f64 = 4250.0;
const GREEN: (f64, f64, f64) = (0.48, 0.88, 0.48);
const ACCENT: (f64, f64, f64) = (1.0, 0.82, 0.29);
const RANGES: [i64; 2] = [24, 24 * 7];

const CSS: &str = "
.big { font-size: 46px; font-weight: bold; }
.state { font-size: 20px; }
.key { font-size: 16px; color: rgba(255, 255, 255, 0.78); }
.val { font-family: monospace; font-size: 18px; }
.hint { font-size: 15px; color: rgba(255, 255, 255, 0.78); }
.head { font-size: 20px; font-weight: bold; }
";

fn read(path: &str) -> Option<String> {
    std::fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

fn read_int(path: &str) -> Option<i64> {
    read(path)?.parse().ok()
}

fn now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

/// Python's round(): halves to even
fn round_half_even(x: f64) -> f64 {
    let r = x.round();
    if (x - x.trunc()).abs() == 0.5 && r % 2.0 != 0.0 { r - x.signum() } else { r }
}

fn fmt_hours(h: Option<f64>) -> String {
    let Some(h) = h.filter(|&h| h > 0.0 && h <= 24.0 * 30.0) else { return "—".into() };
    if h < 1.0 {
        format!("{} min", round_half_even(h * 60.0) as i64)
    } else if h < 48.0 {
        format!("{} h {:02} min", h as i64, (round_half_even((h - h.trunc()) * 60.0) as i64) % 60)
    } else {
        format!("{:.1} days", h / 24.0)
    }
}

/// seconds since the epoch from "2026-11-23T12:30:55-05:00" (or with a fraction, or Z, or none:
/// local time)
fn parse_time(s: &str) -> Option<f64> {
    let (date, rest) = s.split_once('T')?;
    let d: Vec<i32> = date.split('-').map(|x| x.parse().ok()).collect::<Option<_>>()?;
    if d.len() != 3 {
        return None;
    }
    let tz_at = rest.find(['+', '-', 'Z']);
    let (clock, tz) = match tz_at {
        Some(i) => (&rest[..i], Some(&rest[i..])),
        None => (rest, None),
    };
    let c: Vec<f64> = clock.split(':').map(|x| x.parse().ok()).collect::<Option<_>>()?;
    if c.len() < 2 {
        return None;
    }
    let sec = c.get(2).copied().unwrap_or(0.0);
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    tm.tm_year = d[0] - 1900;
    tm.tm_mon = d[1] - 1;
    tm.tm_mday = d[2];
    tm.tm_hour = c[0] as i32;
    tm.tm_min = c[1] as i32;
    tm.tm_sec = 0;
    match tz {
        None => {
            tm.tm_isdst = -1;
            Some(unsafe { libc::mktime(&mut tm) } as f64 + sec)
        }
        Some(z) => {
            let off = if z == "Z" {
                0
            } else {
                let sign = if z.starts_with('-') { -1 } else { 1 };
                let hm: Vec<i64> = z[1..].split(':').map(|x| x.parse().ok()).collect::<Option<_>>()?;
                sign * (hm[0] * 3600 + hm.get(1).copied().unwrap_or(0) * 60)
            };
            Some(unsafe { libc::timegm(&mut tm) } as f64 + sec - off as f64)
        }
    }
}

/// one line of the log: (time, percent, plugged, screen on)
type Row = (f64, i64, bool, bool);

/// the log's rows since `since`, in time order
fn load_history(dir: &str, since: f64) -> Vec<Row> {
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .map(|r| r.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "csv")).collect())
        .unwrap_or_default();
    files.sort();
    let mut rows = Vec::new();
    for f in files {
        let Ok(text) = std::fs::read(&f) else { continue };
        let text = String::from_utf8_lossy(&text);
        let mut lines = text.lines();
        let Some(head) = lines.next() else { continue };
        let cols: Vec<&str> = head.split(',').collect();
        let col = |n: &str| cols.iter().position(|c| *c == n);
        let (Some(it), Some(ip)) = (col("time"), col("percent")) else { continue };
        let (ipl, isc) = (col("plugged"), col("screen"));
        for l in lines {
            if l.contains('\0') {
                continue; // a reset mid-write leaves NULs
            }
            let v: Vec<&str> = l.split(',').collect();
            let get = |i: Option<usize>| i.and_then(|i| v.get(i)).copied().unwrap_or("");
            let Some(t) = parse_time(get(Some(it))) else { continue };
            let Ok(p) = get(Some(ip)).parse::<i64>() else { continue };
            if t < since {
                continue;
            }
            rows.push((t, p, get(ipl) == "1", get(isc) == "on"));
        }
    }
    rows.sort_by(|a, b| a.partial_cmp(b).unwrap());
    rows
}

/// % an hour on battery over the last 12 h of unplugged stretches
fn drain_rate(rows: &[Row], now: f64) -> Option<f64> {
    let (mut used, mut hours) = (0.0, 0.0);
    let since = now - 12.0 * 3600.0;
    let mut run: Option<(f64, i64)> = None;
    for &(t, pct, plugged, _) in rows {
        if t < since {
            continue;
        }
        if plugged {
            run = None;
            continue;
        }
        if let Some((t0, p0)) = run {
            if pct <= p0 {
                used += (p0 - pct) as f64;
                hours += (t - t0) / 3600.0;
            }
        }
        run = Some((t, pct));
    }
    (hours > 0.5 && used > 0.0).then(|| used / hours)
}

fn limit() -> i64 {
    read("/var/lib/titan-charge/limit").and_then(|s| s.parse().ok()).unwrap_or(100).clamp(50, 100)
}

/// charging stopped at the limit (titan-charge): MediaTek's cmd_discharging on 4.14, the
/// charger's charge_behaviour on 6.12
fn held() -> bool {
    if std::path::Path::new(CHARGER_612).exists() {
        return read(&format!("{CHARGER_612}charge_behaviour")).unwrap_or_default().contains("[inhibit-charge]");
    }
    let v = read("/proc/mtk_battery_cmd/current_cmd").unwrap_or_default();
    v.split_whitespace().nth(1) == Some("1")
}

/// local time pieces and strftime, through the C library (as Python's time module)
fn localtime(t: f64) -> libc::tm {
    let tt = t as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&tt, &mut tm) };
    tm
}

fn strftime(fmt: &str, t: f64) -> String {
    let tm = localtime(t);
    let mut buf = [0 as libc::c_char; 64];
    let f = CString::new(fmt).unwrap();
    let n = unsafe { libc::strftime(buf.as_mut_ptr(), buf.len(), f.as_ptr(), &tm) };
    if n == 0 { String::new() } else { unsafe { CStr::from_ptr(buf.as_ptr()) }.to_string_lossy().into_owned() }
}

/// text at (x, y) the way the Python app drew it (PangoCairo, "Sans N" in points)
fn text(cr: &cairo::Context, s: &str, x: f64, y: f64, size: i32, align: f64, rgba: (f64, f64, f64, f64)) {
    let layout = pangocairo::functions::create_layout(cr);
    layout.set_font_description(Some(&pango::FontDescription::from_string(&format!("Sans {size}"))));
    layout.set_text(s);
    let (w, _) = layout.pixel_size();
    cr.set_source_rgba(rgba.0, rgba.1, rgba.2, rgba.3);
    cr.move_to(x - w as f64 * align, y);
    pangocairo::functions::show_layout(cr, &layout);
}

const DIM: (f64, f64, f64, f64) = (1.0, 1.0, 1.0, 0.7);

fn draw_graph(cr: &cairo::Context, w: f64, h: f64, rows: &[Row], range_h: i64) {
    let (left, right, top, bottom) = (70.0, 8.0, 8.0, 56.0); // below: time labels, two rows
    let (gw, gh) = (w - left - right, h - top - bottom);
    let now = now();
    let t0 = now - range_h as f64 * 3600.0;
    let x = |t: f64| left + (t - t0) / (now - t0) * gw;
    let y = |p: f64| top + (1.0 - p / 100.0) * gh;
    cr.set_line_width(1.0);
    for p in [0, 25, 50, 75, 100] {
        cr.set_source_rgba(1.0, 1.0, 1.0, if p % 50 != 0 { 0.12 } else { 0.22 });
        cr.move_to(left, y(p as f64));
        cr.line_to(left + gw, y(p as f64));
        let _ = cr.stroke();
        text(cr, &p.to_string(), left - 6.0, y(p as f64) - 9.0, 11, 1.0, DIM);
    }
    // time ticks: every 6 h for a day, every day for a week
    let step = if range_h <= 24 { 6.0 * 3600.0 } else { 24.0 * 3600.0 };
    let mut lt = localtime(t0);
    lt.tm_hour = 0;
    lt.tm_min = 0;
    lt.tm_sec = 0;
    lt.tm_isdst = -1;
    let mut tt = unsafe { libc::mktime(&mut lt) } as f64;
    while tt <= now {
        if tt >= t0 {
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.10);
            cr.move_to(x(tt), top);
            cr.line_to(x(tt), top + gh);
            let _ = cr.stroke();
            let lab = strftime(if range_h <= 24 { "%H:%M" } else { "%a" }, tt);
            text(cr, &lab, x(tt), top + gh + 4.0, 11, 0.5, DIM);
        }
        tt += step;
    }
    let rows: Vec<Row> = rows.iter().copied().filter(|r| r.0 >= t0 - 3600.0).collect();
    if rows.is_empty() {
        text(cr, "No history yet", left + gw / 2.0, top + gh / 2.0 - 10.0, 14, 0.5, DIM);
        return;
    }
    // two rows under the graph, as Android does: charging and screen on
    let rows_y = [("Charging", top + gh + 22.0), ("Screen on", top + gh + 38.0)];
    for (name, ry) in rows_y {
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.07);
        cr.rectangle(left, ry, gw, 9.0);
        let _ = cr.fill();
        text(cr, name, left - 6.0, ry - 3.0, 10, 1.0, (1.0, 1.0, 1.0, 0.55));
    }
    for (i, &(ta, _, pl, sc)) in rows.iter().enumerate() {
        let tb = rows.get(i + 1).map_or(now, |r| r.0);
        let (xa, xb) = (x(ta).max(left), x(tb).min(left + gw));
        if xb <= xa {
            continue;
        }
        if pl {
            cr.set_source_rgba(GREEN.0, GREEN.1, GREEN.2, 0.85);
            cr.rectangle(xa, rows_y[0].1, xb - xa, 9.0);
            let _ = cr.fill();
        }
        if sc {
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.75);
            cr.rectangle(xa, rows_y[1].1, xb - xa, 9.0);
            let _ = cr.fill();
        }
    }
    // the level: a step line (the percentage holds until it changes)
    cr.set_line_width(2.4);
    cr.set_line_join(cairo::LineJoin::Round);
    let mut prev = 0.0;
    for (i, &(t, p, _, _)) in rows.iter().enumerate() {
        let xt = x(t).max(left);
        if i == 0 {
            cr.move_to(xt, y(p as f64));
        } else {
            cr.line_to(xt, y(prev));
            cr.line_to(xt, y(p as f64));
        }
        prev = p as f64;
    }
    cr.line_to(left + gw, y(prev));
    let path = cr.copy_path().ok();
    cr.set_source_rgba(ACCENT.0, ACCENT.1, ACCENT.2, 0.95);
    let _ = cr.stroke();
    // fill under the line
    if let Some(path) = path {
        cr.append_path(&path);
    }
    cr.line_to(left + gw, y(0.0));
    cr.line_to(x(rows[0].0).max(left), y(0.0));
    cr.close_path();
    let g = cairo::LinearGradient::new(0.0, top, 0.0, top + gh);
    g.add_color_stop_rgba(0.0, ACCENT.0, ACCENT.1, ACCENT.2, 0.25);
    g.add_color_stop_rgba(1.0, ACCENT.0, ACCENT.1, ACCENT.2, 0.02);
    let _ = cr.set_source(&g);
    let _ = cr.fill();
}

struct Battery {
    win: AppWindow,
    pct: gtk::Label,
    state: gtk::Label,
    est: gtk::Label,
    cur: gtk::Label,
    volt: gtk::Label,
    temp: gtk::Label,
    graph: gtk::DrawingArea,
    rate: gtk::Label,
    limits: Choice,
    rows: Rc<RefCell<Vec<Row>>>,
    range_h: Rc<Cell<i64>>,
    rate_pph: Cell<Option<f64>>,
    /// set_selected from refresh: not the user's choice
    syncing: Cell<bool>,
}

impl Battery {
    fn new(app: &gtk::Application) -> Rc<Self> {
        let win = AppWindow::new(app, "Battery", Some(""), None);
        theme::add_css(&WidgetExt::display(&win), CSS);
        let page = gtk::Box::new(gtk::Orientation::Vertical, 12);
        page.set_margin_bottom(18);

        // now
        let (now_p, inner) = water::panel((12, 18, 12, 18), 0);
        let line = gtk::Box::new(gtk::Orientation::Horizontal, 16);
        let left = gtk::Box::new(gtk::Orientation::Vertical, 0);
        left.set_hexpand(true);
        let pct = theme::label("", &["big"], 0.0);
        left.append(&pct);
        let state = theme::label("", &["state"], 0.0);
        left.append(&state);
        line.append(&left);
        let grid = gtk::Grid::new();
        grid.set_column_spacing(14);
        grid.set_row_spacing(4);
        grid.set_valign(gtk::Align::Center);
        let mut vals = Vec::new();
        for (i, name) in ["Estimate", "Current", "Voltage", "Temperature"].iter().enumerate() {
            grid.attach(&theme::label(name, &["key"], 0.0), 0, i as i32, 1, 1);
            let v = theme::label("—", &["val"], 0.0);
            grid.attach(&v, 1, i as i32, 1, 1);
            vals.push(v);
        }
        line.append(&grid);
        inner.append(&line);
        page.append(&now_p);

        // the graph
        let (gpanel, inner) = water::panel((10, 18, 12, 18), 6);
        let bar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let title = theme::label("Battery level", &["head"], 0.0);
        title.set_hexpand(true);
        bar.append(&title);
        let range = Choice::new(&["24 h", "7 days"], 0, false, 42, 16);
        bar.append(&range);
        inner.append(&bar);
        let graph = gtk::DrawingArea::new();
        graph.set_content_height(250);
        inner.append(&graph);
        let rate = theme::label("", &["hint"], 0.0);
        inner.append(&rate);
        page.append(&gpanel);

        // the limit
        let (lpanel, inner) = water::panel((10, 18, 12, 18), 8);
        inner.append(&theme::label("Charge limit", &["head"], 0.0));
        let names: Vec<String> = LIMITS.iter().map(|&n| if n == 100 { "Off".into() } else { format!("{n} %") }).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let limits = Choice::new(&refs, 0, true, 48, 17);
        inner.append(&limits);
        let hint = theme::label(
            "Charging stops at the limit and the phone runs from USB; it resumes 5 % below. Keeping \
             the battery below full makes it last longer.",
            &["hint"],
            0.0,
        );
        hint.set_wrap(true);
        inner.append(&hint);
        page.append(&lpanel);
        win.body().append(&frame::scroll(&page, water::ACCENT));

        let rows = Rc::new(RefCell::new(Vec::new()));
        let range_h = Rc::new(Cell::new(24));
        let (r, rh) = (rows.clone(), range_h.clone());
        graph.set_draw_func(move |_, cr, w, h| draw_graph(cr, w as f64, h as f64, &r.borrow(), rh.get()));
        let b = Rc::new(Battery {
            win,
            pct,
            state,
            est: vals[0].clone(),
            cur: vals[1].clone(),
            volt: vals[2].clone(),
            temp: vals[3].clone(),
            graph,
            rate,
            limits,
            rows,
            range_h,
            rate_pph: Cell::new(None),
            syncing: Cell::new(false),
        });
        let w = Rc::downgrade(&b);
        range.connect_changed(move |_, i| {
            if let Some(b) = w.upgrade() {
                b.range_h.set(RANGES[i.min(1)]);
                b.graph.queue_draw();
            }
        });
        let w = Rc::downgrade(&b);
        b.limits.connect_changed(move |_, i| {
            if let Some(b) = w.upgrade() {
                if b.syncing.get() {
                    return;
                }
                let _ = std::process::Command::new(TOOL)
                    .args(["limit", &LIMITS[i.min(LIMITS.len() - 1)].to_string()])
                    .stdout(std::process::Stdio::null())
                    .status();
                b.refresh();
            }
        });
        b.refresh_history();
        b.refresh();
        let w = Rc::downgrade(&b);
        glib::timeout_add_seconds_local(10, move || match w.upgrade() {
            Some(b) => {
                b.refresh();
                glib::ControlFlow::Continue
            }
            None => glib::ControlFlow::Break,
        });
        let w = Rc::downgrade(&b);
        glib::timeout_add_seconds_local(60, move || match w.upgrade() {
            Some(b) => {
                b.refresh_history();
                glib::ControlFlow::Continue
            }
            None => glib::ControlFlow::Break,
        });
        b
    }

    fn refresh_history(&self) {
        let dir = std::env::var("TITAN_BATTERY_LOG").unwrap_or_else(|_| LOG_DIR.into());
        let rows = load_history(&dir, now() - 7.0 * 24.0 * 3600.0 - 3600.0);
        let rate = drain_rate(&rows, now());
        self.rows.replace(rows);
        self.rate_pph.set(rate);
        self.rate.set_text(&match rate {
            Some(r) => format!("On battery: {r:.1} % an hour (last 12 h)"),
            None => "On battery: not enough recent data for a rate yet".into(),
        });
        self.graph.queue_draw();
    }

    fn refresh(&self) {
        let g = |f: &str| format!("{GAUGE}{f}");
        let pct = read_int(&g("capacity"));
        let status = read(&g("status")).unwrap_or_default();
        let ma = read_int(&g("current_now"));
        let mv = read_int(&g("voltage_now"));
        let temp = read_int(&g("temp"));
        let plugged = read("/sys/class/power_supply/usb/online").as_deref() == Some("1")
            || read("/sys/class/power_supply/ac/online").as_deref() == Some("1")
            || read(&format!("{CHARGER_612}online")).as_deref() == Some("1");
        let lim = limit();
        let held = held();
        self.pct.set_text(&pct.map_or("—".into(), |p| format!("{p} %")));
        let (st, col) = if plugged && held {
            (format!("Held at the {lim} % limit"), GREEN)
        } else if plugged && (status == "Full" || pct.unwrap_or(0) >= 100) {
            ("Full".into(), GREEN)
        } else if plugged {
            ("Charging".into(), ACCENT)
        } else {
            ("On battery".into(), (1.0, 1.0, 1.0))
        };
        let c = |v: f64| (v * 255.0) as u8;
        self.state.set_markup(&format!(
            "<span foreground=\"#{:02x}{:02x}{:02x}\">{}</span>",
            c(col.0),
            c(col.1),
            c(col.2),
            glib::markup_escape_text(&st)
        ));
        self.win
            .header()
            .set_subtitle(Some(&if lim >= 100 { "Limit off".to_string() } else { format!("Limit {lim} %") }));
        let ma_v = ma.map(|m| m as f64 / 1000.0);
        self.cur.set_text(&ma_v.map_or("—".into(), |m| format!("{:+}", round_half_even(m) as i64) + " mA"));
        self.volt.set_text(&mv.map_or("—".into(), |v| format!("{:.2} V", v as f64 / 1e6)));
        self.temp.set_text(&temp.map_or("—".into(), |t| format!("{:.1} °C", t as f64 / 10.0)));
        // estimate: to full (or the limit) from the current; left from the rate
        let mut est = "—".to_string();
        if plugged && held {
            est = "holding".into();
        } else if plugged && !held && ma_v.is_some_and(|m| m > 20.0) && pct.is_some() {
            let target = lim.min(100);
            let p = pct.unwrap();
            if p < target {
                est = fmt_hours(Some((target - p) as f64 / 100.0 * CAPACITY_MAH / ma_v.unwrap())) + &format!(" to {target} %");
            }
        } else if !plugged && pct.is_some() && self.rate_pph.get().is_some() {
            est = fmt_hours(Some(pct.unwrap() as f64 / self.rate_pph.get().unwrap())) + " left";
        }
        self.est.set_text(&est);
        let i = LIMITS.iter().enumerate().min_by_key(|(_, n)| (*n - lim).abs()).map_or(0, |(i, _)| i);
        if self.limits.selected() != i {
            self.syncing.set(true);
            self.limits.set_selected(i);
            self.syncing.set(false);
        }
    }
}

fn main() -> glib::ExitCode {
    app::run("org.titanpocket.battery", Some("titan-battery"), move |a| {
        let b = Battery::new(a);
        let win = b.win.clone();
        win.connect_close_request(move |_| {
            let _ = &b;
            glib::Propagation::Proceed
        });
        win
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hours_and_times() {
        assert_eq!(fmt_hours(None), "—");
        assert_eq!(fmt_hours(Some(0.5)), "30 min");
        assert_eq!(fmt_hours(Some(2.25)), "2 h 15 min");
        assert_eq!(fmt_hours(Some(50.0)), "2.1 days");
        assert_eq!(fmt_hours(Some(1000.0)), "—");
        assert_eq!(parse_time("2026-11-23T12:30:55-05:00"), Some(1795455055.0));
        assert_eq!(parse_time("2026-11-23T17:30:55Z"), Some(1795455055.0));
        assert_eq!(round_half_even(2.5), 2.0);
        assert_eq!(round_half_even(3.5), 4.0);
    }

    #[test]
    fn rate() {
        let t = 1_000_000.0;
        let rows = vec![(t - 7200.0, 80, false, false), (t - 3600.0, 79, false, true), (t, 78, false, false)];
        assert_eq!(drain_rate(&rows, t), Some(1.0));
        let rows = vec![(t - 7200.0, 80, true, false), (t, 78, true, false)];
        assert_eq!(drain_rate(&rows, t), None);
    }

    #[test]
    fn log_lines() {
        let d = std::env::temp_dir().join("titan-battery-test");
        let _ = std::fs::create_dir_all(&d);
        std::fs::write(
            d.join("2026-11.csv"),
            "time,event,plugged,status,percent,voltage_mV,current_mA,screen\n\
             2026-11-23T12:00:00-05:00,pct,0,Discharging,80,4100,-40,off\n\
             \0\0\0garbage\n\
             2026-11-23T13:00:00-05:00,pct,1,Charging,81,4200,700,on\n",
        )
        .unwrap();
        let rows = load_history(d.to_str().unwrap(), 0.0);
        assert_eq!(rows.len(), 2);
        assert_eq!((rows[1].1, rows[1].2, rows[1].3), (81, true, true));
    }
}
