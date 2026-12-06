//! titan-systems: Other systems, on the Settings page (titan-ui). One tile for the systems the
//! phone runs beside Linux, each a world titan-comp fades into. It opens on a list of them, each
//! with its state; a tap shows that system's settings, and Back returns to the list.
//!
//! - Android (Waydroid's container) is built in: its tabs are a page here (android.rs), shown
//!   where titan-waydroid is installed.
//! - Any other system plugs in with a descriptor in /usr/local/share/titan/systems (or
//!   /var/local/share/titan/systems, for one put on an image-mode phone by hand), installed with
//!   it, so the system's own project keeps its settings: `NAME.conf`, key=value lines
//!       name=Retro
//!       icon=/usr/local/share/titan/icons/retro.png
//!       settings=/usr/local/bin/titan-retro-settings
//!       status=/usr/local/bin/titan-retro-settings --status
//!   `status` prints the row's state in a line (run every few seconds while the list shows);
//!   a tap starts `settings`, its own window over this one.
//! A system that isn't installed is left off; with only Android, it opens on Android.
//! `titan-systems android` opens straight on it.

mod android;

use gtk::glib;
use gtk::prelude::*;
use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
    rc::Rc,
};
use titan_ui::{app, frame::AppWindow, theme, water};

const CSS: &str = "
.systems .name { font-size: 21px; font-weight: 600; color: white; }
.systems .state { font-size: 16px; color: rgba(255, 255, 255, 0.75); }
.systems .chevron { font-size: 26px; color: rgba(255, 255, 255, 0.55); }
";

/// where plug-in systems' descriptors are
const SYSTEM_DIRS: [&str; 2] = ["/usr/local/share/titan/systems", "/var/local/share/titan/systems"];
/// where Android's icon is: the image's, else beside a deploy's binaries
const ICON_DIRS: [&str; 2] = ["/usr/local/share/titan/icons", "/var/local/titan-apps"];
const STATUS_SECS: u32 = 3;

/// a plugged-in system, from its descriptor
#[derive(Clone, Debug, PartialEq)]
struct Plugin {
    name: String,
    icon: String,
    settings: Vec<String>,
    status: Vec<String>,
}

fn parse_descriptor(text: &str) -> Option<Plugin> {
    let get = |k: &str| {
        text.lines()
            .map(str::trim)
            .filter(|l| !l.starts_with('#'))
            .find_map(|l| l.split_once('=').filter(|(key, _)| key.trim() == k).map(|(_, v)| v.trim().to_string()))
    };
    let words = |s: Option<String>| s.map(|s| s.split_whitespace().map(str::to_string).collect::<Vec<_>>()).unwrap_or_default();
    let p = Plugin { name: get("name")?, icon: get("icon").unwrap_or_default(), settings: words(get("settings")), status: words(get("status")) };
    (!p.settings.is_empty()).then_some(p)
}

/// the descriptors there are, by file name (one name once: the image's before a hand-put one)
fn plugins(dirs: &[&str]) -> Vec<Plugin> {
    let mut seen = Vec::new();
    let mut out = Vec::new();
    for d in dirs {
        let Ok(rd) = std::fs::read_dir(d) else { continue };
        let mut files: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "conf")).collect();
        files.sort();
        for f in files {
            let stem = f.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            if seen.contains(&stem) {
                continue;
            }
            if let Some(p) = std::fs::read_to_string(&f).ok().as_deref().and_then(parse_descriptor)
                && Path::new(&p.settings[0]).exists()
            {
                seen.push(stem);
                out.push(p);
            }
        }
    }
    out
}

fn android_installed() -> bool {
    Path::new("/usr/local/bin/titan-waydroid").exists() || Path::new("/run/titan/waydroid.sock").exists()
}

fn icon_image(path: Option<PathBuf>) -> gtk::Image {
    let img = path.filter(|p| p.exists()).map(gtk::Image::from_file).unwrap_or_else(gtk::Image::new);
    img.set_pixel_size(56);
    img
}

/// a system's row on the list: its icon, name and state, the whole panel a button
fn row(name: &str, icon: Option<PathBuf>) -> (gtk::Box, gtk::Label) {
    let (p, inner) = water::panel((14, 18, 14, 18), 0);
    let line = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    line.append(&icon_image(icon));
    let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
    text.set_valign(gtk::Align::Center);
    text.set_hexpand(true);
    text.append(&theme::label(name, &["name"], 0.0));
    let state = theme::label("…", &["state"], 0.0);
    state.set_ellipsize(gtk::pango::EllipsizeMode::End);
    text.append(&state);
    line.append(&text);
    let chev = theme::label("›", &["chevron"], 1.0);
    chev.set_valign(gtk::Align::Center);
    line.append(&chev);
    inner.append(&line);
    (p, state)
}

fn on_tap(w: &impl IsA<gtk::Widget>, f: impl Fn() + 'static) {
    let tap = gtk::GestureClick::new();
    tap.connect_released(move |_, _, _, _| f());
    w.add_controller(tap);
}

/// a program in a session of its own, as Home starts apps
fn spawn(cmd: &[String]) {
    use std::os::unix::process::CommandExt;
    let mut c = Command::new(&cmd[0]);
    c.args(&cmd[1..]).stdin(Stdio::null());
    unsafe {
        c.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    match c.spawn() {
        Ok(mut ch) => {
            std::thread::spawn(move || ch.wait());
        }
        Err(e) => eprintln!("titan-systems: {}: {e}", cmd[0]),
    }
}

/// a plug-in's status line, on a worker thread, then on `label`
fn poll_status(cmd: Vec<String>, label: glib::WeakRef<gtk::Label>) {
    if cmd.is_empty() {
        return;
    }
    glib::spawn_future_local(async move {
        let out = gtk::gio::spawn_blocking(move || {
            Command::new(&cmd[0]).args(&cmd[1..]).stdin(Stdio::null()).stderr(Stdio::null()).output().ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().lines().next().unwrap_or("").to_string())
        })
        .await;
        if let (Ok(Some(text)), Some(l)) = (out, label.upgrade()) {
            l.set_text(&text);
        }
    });
}

struct Systems {
    win: AppWindow,
    stack: gtk::Stack,
    android: Option<Rc<android::Android>>,
    /// the list is there (more than Android alone): Back goes to it
    has_list: bool,
}

impl Systems {
    fn showing_android(&self) -> bool {
        self.stack.visible_child_name().as_deref() == Some("android")
    }

    fn show(&self, android: bool) {
        let h = self.win.header();
        if android {
            self.stack.set_visible_child_name("android");
            h.set_title("Android");
            h.set_subtitle(Some(&self.android.as_ref().map(|a| a.status()).unwrap_or_default()));
        } else {
            self.stack.set_visible_child_name("list");
            h.set_title("Other systems");
            h.set_subtitle(Some("Beside Linux, each in a world of its own"));
        }
    }

    fn back(&self) {
        if self.has_list && self.showing_android() {
            self.show(false);
        } else {
            self.win.close();
        }
    }
}

fn build(app: &gtk::Application) -> AppWindow {
    let win = AppWindow::new(app, "Other systems", Some(" "), None);
    theme::add_css(&WidgetExt::display(&win), CSS);
    win.body().add_css_class("systems");
    let stack = gtk::Stack::new();
    stack.set_transition_type(gtk::StackTransitionType::SlideLeftRight);
    stack.set_vexpand(true);

    let has_android = android_installed();
    let plugs = plugins(&SYSTEM_DIRS);
    let list = gtk::Box::new(gtk::Orientation::Vertical, 12);
    list.set_margin_top(6);
    stack.add_named(&list, Some("list"));
    let android = has_android.then(|| android::Android::new(&win));
    if let Some(a) = &android {
        stack.add_named(&a.root, Some("android"));
    }
    win.body().append(&stack);
    let sys = Rc::new(Systems { win: win.clone(), stack, android, has_list: !plugs.is_empty() });

    if let Some(a) = &sys.android {
        let icon = ICON_DIRS.iter().map(|d| Path::new(d).join("android.png")).find(|p| p.exists());
        let (p, state) = row("Android", icon);
        list.append(&p);
        let weak = Rc::downgrade(&sys);
        let st = state.clone();
        let update = move || {
            if let Some(s) = weak.upgrade()
                && let Some(a) = &s.android
            {
                st.set_text(&a.status());
                if s.showing_android() {
                    s.win.header().set_subtitle(Some(&a.status()));
                }
            }
        };
        update();
        a.on_status(update);
        let weak = Rc::downgrade(&sys);
        on_tap(&p, move || {
            if let Some(s) = weak.upgrade() {
                s.show(true);
            }
        });
    }
    let mut polled = Vec::new();
    for plug in plugs {
        let (p, state) = row(&plug.name, Some(PathBuf::from(&plug.icon)));
        list.append(&p);
        let cmd = plug.settings.clone();
        on_tap(&p, move || spawn(&cmd));
        poll_status(plug.status.clone(), state.downgrade());
        polled.push((plug.status, state.downgrade()));
    }
    if sys.android.is_none() && polled.is_empty() {
        let (p, inner) = water::panel((14, 18, 14, 18), 0);
        let l = theme::label("No other system is installed on this phone.", &["state"], 0.0);
        l.set_wrap(true);
        inner.append(&l);
        list.append(&p);
    }
    // the plug-ins' states follow while the list shows
    if !polled.is_empty() {
        let weak = Rc::downgrade(&sys);
        glib::timeout_add_seconds_local(STATUS_SECS, move || {
            let Some(s) = weak.upgrade() else { return glib::ControlFlow::Break };
            if !s.showing_android() {
                for (cmd, l) in &polled {
                    poll_status(cmd.clone(), l.clone());
                }
            }
            glib::ControlFlow::Continue
        });
    }
    let weak = Rc::downgrade(&sys);
    win.header().set_on_back(move || {
        if let Some(s) = weak.upgrade() {
            s.back();
        }
    });

    // where it opens: Android if asked or if it's all there is, else the list
    let asked = std::env::args().nth(1).as_deref() == Some("android");
    sys.show(sys.android.is_some() && (asked || !sys.has_list));

    // the window keeps the pages alive
    win.connect_destroy(move |_| {
        let _ = &sys;
    });
    win
}

fn main() -> glib::ExitCode {
    app::run("org.titanpocket.systems", Some("titan-systems"), build)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptors() {
        let p = parse_descriptor("# a comment\nname = Retro\nicon=/i/retro.png\nsettings=/bin/titan-retro-settings\nstatus=/bin/titan-retro-settings --status\n").unwrap();
        assert_eq!(p.name, "Retro");
        assert_eq!(p.settings, vec!["/bin/titan-retro-settings"]);
        assert_eq!(p.status, vec!["/bin/titan-retro-settings", "--status"]);
        assert!(parse_descriptor("name=X\n").is_none());
        assert!(parse_descriptor("settings=/x\n").is_none());
    }

    #[test]
    fn descriptor_dirs() {
        let d = std::env::temp_dir().join(format!("titan-systems-test-{}", std::process::id()));
        let (a, b) = (d.join("a"), d.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        // settings must exist: /bin/sh does
        std::fs::write(a.join("retro.conf"), "name=One\nsettings=/bin/sh\n").unwrap();
        std::fs::write(b.join("retro.conf"), "name=Two\nsettings=/bin/sh\n").unwrap();
        std::fs::write(b.join("gone.conf"), "name=Gone\nsettings=/nonexistent/x\n").unwrap();
        let got = plugins(&[a.to_str().unwrap(), b.to_str().unwrap()]);
        std::fs::remove_dir_all(&d).unwrap();
        assert_eq!(got.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), vec!["One"]);
    }
}
