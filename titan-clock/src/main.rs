//! titan-clock: alarms and a world clock for the Titan Pocket (GTK 4, titan-ui).
//!
//! Alarms: a list (time, label, days, on or off), and an editor: the time with big buttons
//! (an hour back or on; 5 and 1 minutes back or on) or typed on the keyboard ("0730"), the
//! days it repeats, a label, snooze. The app only edits the alarms' file (alarms.rs); titan-alarmd
//! rings them, waking the phone, and the app follows the file (a one-time alarm turns itself
//! off when it has rung).
//!
//! While an alarm rings (/run/titan-alarm, titan-alarmd's), the app shows it with Snooze and
//! Stop; titan-alarmd starts it with --ringing when the session isn't locked, and it closes
//! again when the alarm is done if that's why it opened.
//!
//! World clock: here, then the chosen cities, each with its time and how it stands to here
//! ("Tomorrow, +14 h"), a tap to remove; Add city searches every zone in the tzdb and big
//! cities that share one (cities.rs). The times move on at each minute.
//!
//! Keys: A a new alarm, W the world clock, L the alarms, Esc back; in the editor digits type the
//! time, Return saves. While ringing: S snooze, Space or Return stop.

use gtk::{gio, glib, pango, prelude::*};
use jiff::{Timestamp, tz::TimeZone};
use std::{
    cell::{Cell, RefCell},
    io::Write,
    path::Path,
    rc::Rc,
    time::Duration,
};
use titan_clock::{
    alarms::{self, ALARMS, Alarm, CTL, DAY_LETTER, RINGING, STATE},
    cities::{self, City},
};
use titan_ui::{
    app, assets,
    check::WaterCheck,
    frame::{self, AppWindow},
    glass::GlassButton,
    nav::NavSlider,
    theme, water,
};

const CSS: &str = "
.bigtime { font-size: 46px; font-weight: bold; }
.edittime { font-size: 84px; font-weight: bold; }
.ringtime { font-size: 110px; font-weight: bold; }
.ringlabel { font-size: 30px; }
.cityname { font-size: 23px; }
.citytime { font-size: 38px; font-weight: bold; }
.here { font-size: 64px; font-weight: bold; }
.title { font-size: 20px; }
.detail { font-size: 16px; color: rgba(255, 255, 255, 0.78); }
.status { font-size: 18px; color: rgba(255, 255, 255, 0.85); }
.empty { font-size: 18px; color: rgba(255, 255, 255, 0.70); }
.off { opacity: 0.5; }
entry.big { min-height: 58px; font-size: 22px; }
list row { min-height: 84px; padding: 0 12px; }
";

/// the navigation's tabs: (name, 24-unit stroke icon)
const TABS: [(&str, &str); 2] = [
    ("Alarms", "M12 21a8 8 0 1 0 0-16a8 8 0 0 0 0 16zM12 9v4l2.5 2M4 6l3-3M20 6l-3-3"),
    ("World clock", "M21 12a9 9 0 1 1-18 0a9 9 0 0 1 18 0zM3 12h18M12 3c3 3 3 15 0 18M12 3c-3 3-3 15 0 18"),
];

fn label(text: &str, css: &[&str], xalign: f32) -> gtk::Label {
    theme::label(text, css, xalign)
}

fn wrapped(text: &str, css: &[&str]) -> gtk::Label {
    let l = label(text, css, 0.0);
    l.set_wrap(true);
    l.set_wrap_mode(pango::WrapMode::WordChar);
    l
}

fn list() -> gtk::ListBox {
    let lb = gtk::ListBox::new();
    lb.set_selection_mode(gtk::SelectionMode::None);
    lb.set_activate_on_single_click(true);
    lb
}

fn clear_list(lb: &gtk::ListBox) {
    while let Some(c) = lb.first_child() {
        lb.remove(&c);
    }
}

fn button(text: &str, height: i32) -> GlassButton {
    GlassButton::new(Some(text)).with_height(height).with_text_size(20)
}

/// the phone's zone now (titan-timezone changes /etc/localtime's link)
fn local_tz() -> TimeZone {
    if let Ok(p) = std::fs::read_link("/etc/localtime")
        && let Some(name) = p.to_str().and_then(|s| s.split("zoneinfo/").nth(1))
        && let Ok(tz) = TimeZone::get(name)
    {
        return tz;
    }
    TimeZone::system()
}

fn local_name(tz: &TimeZone) -> String {
    tz.iana_name().map(cities::zone_city).unwrap_or_else(|| "Here".into())
}

/// a command for titan-alarmd
fn tell_alarmd(cmd: &str) {
    if let Ok(mut s) = std::os::unix::net::UnixStream::connect(CTL) {
        let _ = s.write_all(format!("{cmd}\n").as_bytes());
    }
}

/// /run/titan-alarm's lines, while an alarm rings
fn ringing() -> Option<(String, String)> {
    let text = std::fs::read_to_string(RINGING).ok()?;
    let get = |k: &str| text.lines().find_map(|l| l.strip_prefix(&format!("{k}="))).unwrap_or("").to_string();
    (get("ringing") == "1").then(|| (get("time"), get("label")))
}

struct Clock {
    win: AppWindow,
    stack: gtk::Stack,
    tabs: NavSlider,
    alarms: RefCell<Vec<Alarm>>,
    // the alarms page
    next_label: gtk::Label,
    alarm_list: gtk::ListBox,
    alarm_empty: gtk::Label,
    add_alarm: GlassButton,
    // the editor
    editing: RefCell<Option<Alarm>>,
    is_new: Cell<bool>,
    typed: RefCell<String>,
    edit_time: gtk::Label,
    day_btns: Vec<GlassButton>,
    edit_label: gtk::Entry,
    edit_snooze: WaterCheck,
    btn_save: GlassButton,
    btn_delete: GlassButton,
    /// set_active from code: don't take it for a tap
    quiet: Cell<bool>,
    // the world clock
    here_time: gtk::Label,
    here_name: gtk::Label,
    cities: RefCell<Vec<City>>,
    city_list: gtk::ListBox,
    city_empty: gtk::Label,
    add_city: GlassButton,
    // adding a city
    all_cities: RefCell<Vec<City>>,
    search: gtk::Entry,
    results: gtk::ListBox,
    shown_results: RefCell<Vec<City>>,
    // ringing
    ring_time: gtk::Label,
    ring_label: gtk::Label,
    btn_snooze: GlassButton,
    btn_stop: GlassButton,
    /// opened by titan-alarmd for a ringing alarm: closes when it's done
    for_ring: Cell<bool>,
    was_ringing: Cell<bool>,
    _monitors: RefCell<Vec<gio::FileMonitor>>,
}

impl Clock {
    fn new(application: &gtk::Application, for_ring: bool) -> Rc<Clock> {
        let win = AppWindow::new(application, "Clock", Some(" "), None);
        theme::add_css(&WidgetExt::display(&win), CSS);
        let tabs = NavSlider::new(&TABS, 0);
        tabs.set_margin_bottom(8);
        win.body().append(&tabs);

        // alarms
        let apage = gtk::Box::new(gtk::Orientation::Vertical, 12);
        apage.set_margin_bottom(16);
        let next_label = wrapped("", &["status"]);
        next_label.set_margin_start(8);
        apage.append(&next_label);
        let (p, inner) = water::panel((4, 0, 4, 0), 0);
        let alarm_list = list();
        let alarm_empty = label("No alarms yet", &["empty"], 0.0);
        alarm_empty.set_margin_start(16);
        alarm_empty.set_margin_top(16);
        alarm_empty.set_margin_bottom(16);
        inner.append(&alarm_list);
        inner.append(&alarm_empty);
        apage.append(&p);
        let add_alarm = button("Add alarm", 66).with_icon(assets::icon("plus")).with_kind("suggested");
        apage.append(&add_alarm);
        let alarms_page = frame::scroll(&apage, water::ACCENT);

        // the editor
        let epage = gtk::Box::new(gtk::Orientation::Vertical, 12);
        epage.set_margin_bottom(16);
        let edit_time = label("7:00", &["edittime"], 0.5);
        epage.append(&edit_time);
        let typing = label("or type it: 0730", &["detail"], 0.5);
        epage.append(&typing);
        let hrow = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        hrow.set_homogeneous(true);
        let h_minus = button("Hour \u{2212}", 76);
        let h_plus = button("Hour +", 76);
        hrow.append(&h_minus);
        hrow.append(&h_plus);
        epage.append(&hrow);
        let mrow = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        mrow.set_homogeneous(true);
        let m_btns: Vec<(GlassButton, i32)> =
            [("\u{2212}5 min", -5), ("\u{2212}1", -1), ("+1", 1), ("+5 min", 5)].iter().map(|(t, d)| (button(t, 76), *d)).collect();
        for (b, _) in &m_btns {
            mrow.append(b);
        }
        epage.append(&mrow);
        epage.append(&frame::section("Repeats"));
        let drow = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        drow.set_homogeneous(true);
        let day_btns: Vec<GlassButton> = DAY_LETTER.iter().map(|d| GlassButton::new(Some(d)).with_height(66).with_text_size(21).with_toggle(false)).collect();
        for b in &day_btns {
            drow.append(b);
        }
        epage.append(&drow);
        let (p, inner) = water::panel((10, 14, 10, 14), 8);
        let edit_label = gtk::Entry::new();
        edit_label.add_css_class("big");
        edit_label.set_placeholder_text(Some("Label (Alarm)"));
        edit_label.set_max_length(40);
        inner.append(&edit_label);
        let edit_snooze = WaterCheck::new("Snooze", &format!("{} minutes, from the lock screen too", alarms::SNOOZE_MIN), true);
        inner.append(&edit_snooze);
        epage.append(&p);
        let btn_save = button("Save", 66).with_icon(assets::icon("check")).with_kind("suggested");
        let btn_delete = button("Delete alarm", 66).with_icon(assets::icon("trash")).with_kind("destructive");
        epage.append(&btn_save);
        epage.append(&btn_delete);
        let edit_page = frame::scroll(&epage, water::ACCENT);

        // the world clock
        let wpage = gtk::Box::new(gtk::Orientation::Vertical, 12);
        wpage.set_margin_bottom(16);
        let here_time = label("", &["here"], 0.5);
        let here_name = label("", &["status"], 0.5);
        wpage.append(&here_time);
        wpage.append(&here_name);
        let (p, inner) = water::panel((4, 0, 4, 0), 0);
        let city_list = list();
        let city_empty = label("No cities yet", &["empty"], 0.0);
        city_empty.set_margin_start(16);
        city_empty.set_margin_top(16);
        city_empty.set_margin_bottom(16);
        inner.append(&city_list);
        inner.append(&city_empty);
        wpage.append(&p);
        let add_city = button("Add city", 66).with_icon(assets::icon("plus")).with_kind("suggested");
        wpage.append(&add_city);
        let world_page = frame::scroll(&wpage, water::ACCENT);

        // adding a city
        let spage = gtk::Box::new(gtk::Orientation::Vertical, 12);
        spage.set_margin_bottom(16);
        let search = gtk::Entry::new();
        search.add_css_class("big");
        search.set_placeholder_text(Some("City or region"));
        search.set_input_hints(gtk::InputHints::NO_SPELLCHECK);
        spage.append(&search);
        let (p, inner) = water::panel((4, 0, 4, 0), 0);
        let results = list();
        inner.append(&results);
        spage.append(&p);
        let search_page = frame::scroll(&spage, water::ACCENT);

        // ringing
        let rpage = gtk::Box::new(gtk::Orientation::Vertical, 16);
        rpage.set_margin_bottom(16);
        rpage.set_valign(gtk::Align::Center);
        rpage.set_vexpand(true);
        let ring_time = label("", &["ringtime"], 0.5);
        let ring_label = label("", &["ringlabel"], 0.5);
        ring_label.set_ellipsize(pango::EllipsizeMode::End);
        rpage.append(&ring_time);
        rpage.append(&ring_label);
        let btn_snooze = GlassButton::new(Some("Snooze")).with_height(104).with_text_size(28);
        let btn_stop = GlassButton::new(Some("Stop")).with_height(104).with_text_size(28).with_kind("suggested");
        rpage.append(&btn_snooze);
        rpage.append(&btn_stop);

        let stack = gtk::Stack::new();
        stack.set_transition_type(gtk::StackTransitionType::SlideLeftRight);
        stack.set_vexpand(true);
        stack.add_named(&alarms_page, Some("alarms"));
        stack.add_named(&edit_page, Some("edit"));
        stack.add_named(&world_page, Some("world"));
        stack.add_named(&search_page, Some("search"));
        stack.add_named(&rpage, Some("ringing"));
        win.body().append(&stack);

        let c = Rc::new(Clock {
            win,
            stack,
            tabs,
            alarms: RefCell::new(Vec::new()),
            next_label,
            alarm_list,
            alarm_empty,
            add_alarm,
            editing: RefCell::new(None),
            is_new: Cell::new(false),
            typed: RefCell::new(String::new()),
            edit_time,
            day_btns,
            edit_label,
            edit_snooze,
            btn_save,
            btn_delete,
            quiet: Cell::new(false),
            here_time,
            here_name,
            cities: RefCell::new(cities::load(&cities::cities_path())),
            city_list,
            city_empty,
            add_city,
            all_cities: RefCell::new(Vec::new()),
            search,
            results,
            shown_results: RefCell::new(Vec::new()),
            ring_time,
            ring_label,
            btn_snooze,
            btn_stop,
            for_ring: Cell::new(for_ring),
            was_ringing: Cell::new(false),
            _monitors: RefCell::new(Vec::new()),
        });
        c.wire(&h_minus, &h_plus, &m_btns);
        c.reload_alarms();
        c.show_cities();
        c.tick();
        c.watch();
        c.check_ringing();
        c
    }

    fn wire(self: &Rc<Self>, h_minus: &GlassButton, h_plus: &GlassButton, m_btns: &[(GlassButton, i32)]) {
        macro_rules! weak {
            ($this:expr, $c:ident, |$($a:pat_param),*| $body:expr) => {{
                let w = Rc::downgrade($this);
                move |$($a),*| {
                    if let Some($c) = w.upgrade() {
                        $body;
                    }
                }
            }};
        }
        self.tabs.connect_changed(weak!(self, c, |_, i| c.go(if i == 0 { "alarms" } else { "world" })));
        self.add_alarm.connect_clicked(weak!(self, c, |_| c.new_alarm()));
        self.alarm_list.connect_row_activated(weak!(self, c, |_, row| {
            let a = c.alarms.borrow().get(row.index().max(0) as usize).cloned();
            if let Some(a) = a {
                c.edit(a, false);
            }
        }));
        h_minus.connect_clicked(weak!(self, c, |_| c.nudge(-60)));
        h_plus.connect_clicked(weak!(self, c, |_| c.nudge(60)));
        for (b, d) in m_btns {
            let d = *d;
            b.connect_clicked(weak!(self, c, |_| c.nudge(d)));
        }
        for (i, b) in self.day_btns.iter().enumerate() {
            b.connect_toggled(weak!(self, c, |_, on| {
                if !c.quiet.get()
                    && let Some(a) = c.editing.borrow_mut().as_mut()
                {
                    let d = i as u8 + 1;
                    a.days.retain(|x| *x != d);
                    if on {
                        a.days.push(d);
                        a.days.sort();
                    }
                }
            }));
        }
        self.btn_save.connect_clicked(weak!(self, c, |_| c.save_edit()));
        self.btn_delete.connect_clicked(weak!(self, c, |_| c.delete_edit()));
        self.add_city.connect_clicked(weak!(self, c, |_| c.open_search()));
        self.city_list.connect_row_activated(weak!(self, c, |_, row| c.ask_remove_city(row.index().max(0) as usize)));
        self.search.connect_changed(weak!(self, c, |_| c.show_results()));
        self.search.connect_activate(weak!(self, c, |_| {
            let first = c.shown_results.borrow().first().cloned();
            if let Some(city) = first {
                c.add(city);
            }
        }));
        self.results.connect_row_activated(weak!(self, c, |_, row| {
            let city = c.shown_results.borrow().get(row.index().max(0) as usize).cloned();
            if let Some(city) = city {
                c.add(city);
            }
        }));
        self.btn_snooze.connect_clicked(|_| tell_alarmd("snooze"));
        self.btn_stop.connect_clicked(|_| tell_alarmd("stop"));
        self.win.header().set_on_back(weak!(self, c, | | c.back()));

        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed({
            let w = Rc::downgrade(self);
            move |_, keyval, _, _| {
                let Some(c) = w.upgrade() else { return glib::Propagation::Proceed };
                c.key(keyval)
            }
        });
        self.win.add_controller(keys);
    }

    fn key(self: &Rc<Self>, keyval: gtk::gdk::Key) -> glib::Propagation {
        let ch = keyval.to_unicode().map(|c| c.to_ascii_lowercase());
        let name = keyval.name().map(|n| n.to_string()).unwrap_or_default();
        match self.page().as_str() {
            "ringing" => match (ch, name.as_str()) {
                (Some('s'), _) => tell_alarmd("snooze"),
                (Some(' '), _) | (_, "Return") | (_, "KP_Enter") => tell_alarmd("stop"),
                _ => return glib::Propagation::Proceed,
            },
            "edit" if !self.edit_label.has_focus() => match (ch, name.as_str()) {
                (Some(d @ '0'..='9'), _) => self.type_digit(d),
                (_, "BackSpace") => {
                    self.typed.borrow_mut().pop();
                }
                (_, "Return") | (_, "KP_Enter") => self.save_edit(),
                _ => return glib::Propagation::Proceed,
            },
            "alarms" | "world" => match ch {
                Some('a') => self.new_alarm(),
                Some('w') => self.pick_tab(1),
                Some('l') => self.pick_tab(0),
                _ => return glib::Propagation::Proceed,
            },
            _ => return glib::Propagation::Proceed,
        }
        glib::Propagation::Stop
    }

    /// a tab from the keyboard: the pill travels there, and the page follows
    fn pick_tab(&self, i: usize) {
        self.tabs.select(i as i64, 0.0);
        self.go(if i == 0 { "alarms" } else { "world" });
    }

    fn page(&self) -> String {
        self.stack.visible_child_name().map(|s| s.to_string()).unwrap_or_default()
    }

    fn go(&self, name: &str) {
        self.stack.set_visible_child_name(name);
        self.tabs.set_visible(matches!(name, "alarms" | "world"));
        if name == "search" {
            self.search.grab_focus();
        }
    }

    fn back(self: &Rc<Self>) {
        match self.page().as_str() {
            "edit" => self.go("alarms"),
            "search" => self.go("world"),
            "ringing" => {} // Snooze or Stop
            _ => self.win.close(),
        }
    }

    // ---- files ----

    /// the file monitors: the alarms (titan-alarmd turns a one-time one off) and the ringing
    fn watch(self: &Rc<Self>) {
        let mut mons = Vec::new();
        for (path, f) in [(ALARMS, 0), (RINGING, 1), (STATE, 0)] {
            let Ok(m) = gio::File::for_path(path).monitor_file(gio::FileMonitorFlags::NONE, None::<&gio::Cancellable>) else { continue };
            let w = Rc::downgrade(self);
            m.connect_changed(move |_, _, _, _| {
                if let Some(c) = w.upgrade() {
                    if f == 0 { c.reload_alarms() } else { c.check_ringing() }
                }
            });
            mons.push(m);
        }
        *self._monitors.borrow_mut() = mons;
    }

    fn reload_alarms(self: &Rc<Self>) {
        let mut l = alarms::load(Path::new(ALARMS));
        l.sort_by_key(|a| (a.hour, a.minute, a.id));
        *self.alarms.borrow_mut() = l;
        self.show_alarms();
    }

    fn write_alarms(self: &Rc<Self>) {
        if let Err(e) = alarms::save(Path::new(ALARMS), &self.alarms.borrow()) {
            self.win.header().set_subtitle(Some(&format!("Not saved: {e}")));
        }
        self.show_alarms();
    }

    // ---- the alarms ----

    fn show_alarms(self: &Rc<Self>) {
        clear_list(&self.alarm_list);
        let list = self.alarms.borrow().clone();
        self.alarm_empty.set_visible(list.is_empty());
        for a in &list {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
            row.set_margin_top(6);
            row.set_margin_bottom(6);
            let texts = gtk::Box::new(gtk::Orientation::Vertical, 0);
            texts.set_hexpand(true);
            texts.set_valign(gtk::Align::Center);
            texts.append(&label(&a.time_text(), &["bigtime"], 0.0));
            let d = label(&format!("{} \u{00b7} {}", a.title(), alarms::days_text(&a.days)), &["detail"], 0.0);
            d.set_ellipsize(pango::EllipsizeMode::End);
            texts.append(&d);
            if !a.enabled {
                texts.add_css_class("off");
            }
            row.append(&texts);
            let sw = GlassButton::new(Some(if a.enabled { "On" } else { "Off" })).with_height(62).with_text_size(19).with_toggle(a.enabled);
            sw.set_size_request(104, -1);
            sw.set_valign(gtk::Align::Center);
            let id = a.id;
            let w = Rc::downgrade(self);
            sw.connect_toggled(move |b, on| {
                b.set_label(Some(if on { "On" } else { "Off" }));
                if let Some(c) = w.upgrade() {
                    if let Some(x) = c.alarms.borrow_mut().iter_mut().find(|x| x.id == id) {
                        x.enabled = on;
                    }
                    // switched off: its snooze goes too
                    if !on {
                        let mut st = alarms::load_state(Path::new(STATE));
                        if st.snoozed.as_ref().is_some_and(|s| s.id == id) {
                            st.snoozed = None;
                            let _ = alarms::save_state(Path::new(STATE), &st);
                        }
                    }
                    c.write_alarms();
                }
            });
            row.append(&sw);
            self.alarm_list.append(&row);
        }
        self.show_next();
    }

    /// "Next: Tue 7:00, in 7 h 12 min" (the header and the page)
    fn show_next(&self) {
        let now = Timestamp::now().to_zoned(local_tz());
        let st = alarms::load_state(Path::new(STATE));
        let text = match alarms::next_of(&self.alarms.borrow(), st.snoozed.as_ref(), &now) {
            Some((a, z)) => {
                let day = if z.date() == now.date() { "Today".to_string() } else { z.strftime("%A").to_string() };
                format!("Next: {} {}, {}", day, a.time_text_at(&z), alarms::until_text(z.timestamp().as_second() - now.timestamp().as_second()))
            }
            None => "No alarm is on".into(),
        };
        self.next_label.set_text(&text);
        if self.page() != "ringing" {
            self.win.header().set_subtitle(Some(&text));
        }
    }

    fn new_alarm(self: &Rc<Self>) {
        let id = alarms::new_id(&self.alarms.borrow());
        let now = Timestamp::now().to_zoned(local_tz());
        // the next full hour, a start most alarms are near
        let a = Alarm::new(id, ((now.hour() as u8) + 1) % 24, 0);
        self.edit(a, true);
    }

    fn edit(self: &Rc<Self>, a: Alarm, is_new: bool) {
        self.is_new.set(is_new);
        self.typed.borrow_mut().clear();
        self.quiet.set(true);
        for (i, b) in self.day_btns.iter().enumerate() {
            b.set_active(a.days.contains(&(i as u8 + 1)));
        }
        self.edit_snooze.set_active(a.snooze > 0);
        self.quiet.set(false);
        self.edit_label.set_text(&a.label);
        self.btn_delete.set_visible(!is_new);
        *self.editing.borrow_mut() = Some(a);
        self.show_edit_time();
        self.win.header().set_subtitle(Some(if is_new { "New alarm" } else { "Edit alarm" }));
        self.go("edit");
    }

    fn show_edit_time(&self) {
        if let Some(a) = self.editing.borrow().as_ref() {
            self.edit_time.set_text(&a.time_text());
        }
    }

    /// minutes on (or back), round the clock
    fn nudge(&self, delta: i32) {
        self.typed.borrow_mut().clear();
        if let Some(a) = self.editing.borrow_mut().as_mut() {
            let m = (a.hour as i32 * 60 + a.minute as i32 + delta).rem_euclid(24 * 60);
            a.hour = (m / 60) as u8;
            a.minute = (m % 60) as u8;
        }
        self.show_edit_time();
    }

    /// a typed digit: up to four make the time (parse_typed)
    fn type_digit(&self, d: char) {
        let mut t = self.typed.borrow_mut();
        if t.len() >= 4 {
            t.clear();
        }
        t.push(d);
        if let Some((h, m)) = parse_typed(&t)
            && let Some(a) = self.editing.borrow_mut().as_mut()
        {
            a.hour = h;
            a.minute = m;
        }
        drop(t);
        self.show_edit_time();
    }

    fn save_edit(self: &Rc<Self>) {
        let Some(mut a) = self.editing.borrow_mut().take() else { return };
        a.label = self.edit_label.text().trim().chars().take(40).collect();
        a.snooze = if self.edit_snooze.is_active() { alarms::SNOOZE_MIN } else { 0 };
        a.enabled = true; // saving means it's wanted
        {
            let mut l = self.alarms.borrow_mut();
            match l.iter_mut().find(|x| x.id == a.id) {
                Some(x) => *x = a,
                None => l.push(a),
            }
            l.sort_by_key(|a| (a.hour, a.minute, a.id));
        }
        self.write_alarms();
        self.go("alarms");
    }

    fn delete_edit(self: &Rc<Self>) {
        let Some(a) = self.editing.borrow().clone() else { return };
        let w = Rc::downgrade(self);
        self.win.confirm(&format!("Delete the {} alarm?", a.time_text()), &a.title(), "Delete", true, move || {
            if let Some(c) = w.upgrade() {
                c.alarms.borrow_mut().retain(|x| x.id != a.id);
                c.editing.borrow_mut().take();
                c.write_alarms();
                c.go("alarms");
            }
        });
    }

    // ---- the world clock ----

    fn show_cities(self: &Rc<Self>) {
        clear_list(&self.city_list);
        let list = self.cities.borrow().clone();
        self.city_empty.set_visible(list.is_empty());
        let now = Timestamp::now();
        let here = local_tz();
        for city in &list {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
            row.set_margin_top(6);
            row.set_margin_bottom(6);
            let texts = gtk::Box::new(gtk::Orientation::Vertical, 2);
            texts.set_hexpand(true);
            texts.set_valign(gtk::Align::Center);
            let (time, rel) = cities::describe(&city.zone, now, &here).unwrap_or_else(|| ("?".into(), city.zone.clone()));
            let n = label(&city.name, &["cityname"], 0.0);
            n.set_ellipsize(pango::EllipsizeMode::End);
            texts.append(&n);
            texts.append(&label(&rel, &["detail"], 0.0));
            row.append(&texts);
            let t = label(&time, &["citytime"], 1.0);
            t.set_valign(gtk::Align::Center);
            row.append(&t);
            self.city_list.append(&row);
        }
        let z = now.to_zoned(here.clone());
        self.here_time.set_text(&format!("{}:{:02}", z.hour(), z.minute()));
        self.here_name.set_text(&format!("{} \u{00b7} {}", local_name(&here), z.strftime("%A, %B %-d")));
    }

    fn ask_remove_city(self: &Rc<Self>, i: usize) {
        let Some(city) = self.cities.borrow().get(i).cloned() else { return };
        let w = Rc::downgrade(self);
        self.win.confirm(&format!("Remove {}?", city.name), &city.region(), "Remove", true, move || {
            if let Some(c) = w.upgrade() {
                c.cities.borrow_mut().retain(|x| x != &city);
                let _ = cities::save(&cities::cities_path(), &c.cities.borrow());
                c.show_cities();
            }
        });
    }

    fn open_search(self: &Rc<Self>) {
        if self.all_cities.borrow().is_empty() {
            *self.all_cities.borrow_mut() = cities::all();
        }
        self.search.set_text("");
        self.show_results();
        self.win.header().set_subtitle(Some("Add a city"));
        self.go("search");
    }

    fn show_results(self: &Rc<Self>) {
        clear_list(&self.results);
        let q = self.search.text().to_string();
        let all = self.all_cities.borrow();
        let hits: Vec<City> = cities::search(&all, &q).into_iter().take(40).cloned().collect();
        drop(all);
        let now = Timestamp::now();
        let here = local_tz();
        for city in &hits {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
            let texts = gtk::Box::new(gtk::Orientation::Vertical, 2);
            texts.set_hexpand(true);
            texts.set_valign(gtk::Align::Center);
            texts.append(&label(&city.name, &["title"], 0.0));
            let r = label(&city.region(), &["detail"], 0.0);
            r.set_ellipsize(pango::EllipsizeMode::End);
            texts.append(&r);
            row.append(&texts);
            if let Some((t, _)) = cities::describe(&city.zone, now, &here) {
                let l = label(&t, &["title"], 1.0);
                l.set_valign(gtk::Align::Center);
                row.append(&l);
            }
            self.results.append(&row);
        }
        *self.shown_results.borrow_mut() = hits;
    }

    fn add(self: &Rc<Self>, city: City) {
        if !self.cities.borrow().contains(&city) {
            self.cities.borrow_mut().push(city);
            let _ = cities::save(&cities::cities_path(), &self.cities.borrow());
        }
        self.show_cities();
        self.show_next();
        self.go("world");
    }

    /// at each new minute: the world's times and "in 7 h 12 min"
    fn tick(self: &Rc<Self>) {
        let secs = Timestamp::now().as_second().rem_euclid(60);
        let w = Rc::downgrade(self);
        glib::timeout_add_local_once(Duration::from_millis(((60 - secs) * 1000 + 50) as u64), move || {
            if let Some(c) = w.upgrade() {
                c.show_cities();
                c.show_next();
                c.tick();
            }
        });
    }

    // ---- ringing ----

    fn check_ringing(self: &Rc<Self>) {
        match ringing() {
            Some((time, lbl)) => {
                self.was_ringing.set(true);
                self.ring_time.set_text(&time);
                self.ring_label.set_text(&lbl);
                self.win.header().set_subtitle(Some("Alarm"));
                self.go("ringing");
                self.win.present();
            }
            None if self.was_ringing.replace(false) => {
                if self.for_ring.get() {
                    self.win.close();
                    return;
                }
                self.tabs.select(0, 0.0);
                self.go("alarms");
                self.show_next();
            }
            None => {}
        }
    }
}

/// typed digits as a time: one or two are the hour ("7" 7:00, "19" 19:00), three or four the
/// hour and minutes ("730" and "0730" 7:30, "1945" 19:45)
fn parse_typed(t: &str) -> Option<(u8, u8)> {
    let n: u32 = t.parse().ok()?;
    let (h, m) = match t.len() {
        1 | 2 => (n, 0),
        3 => (n / 100, n % 100),
        4 => (n / 100, n % 100),
        _ => return None,
    };
    (h < 24 && m < 60).then_some((h as u8, m as u8))
}

trait TimeAt {
    fn time_text_at(&self, z: &jiff::Zoned) -> String;
}

impl TimeAt for Alarm {
    /// the time it rings (a snooze's own time, not the alarm's)
    fn time_text_at(&self, z: &jiff::Zoned) -> String {
        format!("{}:{:02}", z.hour(), z.minute())
    }
}

fn main() -> glib::ExitCode {
    let for_ring = std::env::args().any(|a| a == "--ringing");
    app::run("org.titanpocket.clock", Some("titan-clock"), move |a| {
        let c = Clock::new(a, for_ring);
        if !for_ring {
            c.go("alarms");
        }
        let win = c.win.clone();
        // the window keeps the app (its callbacks hold weak references)
        win.connect_close_request(move |_| {
            let _ = &c;
            glib::Propagation::Proceed
        });
        win
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_times() {
        assert_eq!(parse_typed("7"), Some((7, 0)));
        assert_eq!(parse_typed("19"), Some((19, 0)));
        assert_eq!(parse_typed("730"), Some((7, 30)));
        assert_eq!(parse_typed("0730"), Some((7, 30)));
        assert_eq!(parse_typed("1945"), Some((19, 45)));
        assert_eq!(parse_typed("25"), None);
        assert_eq!(parse_typed("799"), None);
    }
}
