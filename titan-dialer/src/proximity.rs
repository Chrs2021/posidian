//! The proximity sensor and the screen during a call.
//!
//! Proximity sits behind the SCP sensor hub; on Linux 6.12 it's the IIO device `scp-proximity`
//! of our driver (docs/hardware.md, docs/mainline.md): 0 near, 1 far, reported only on change.
//! It's read through titan-sensord when that runs (docs/sensord.md; subscribed with keep, so it
//! goes on while the screen is dark), else directly, a buffer of our own (titan_sensors::Source).
//! The state before the first change comes with the server's answer, or from `in_proximity_raw`
//! (a direct read, only possible while no buffer runs, so it's read before ours starts).
//!
//! Near during a call on the earpiece, the panel goes dark the way titan-powerkey's screen off
//! does on 6.12 (backlight level 0, the MT6370 boost off) but without locking or suspending, and
//! the app swallows touches. Far restores it (the boost's level, then titan-brightness apply).
//! A guard shell restores the screen if this process dies while it's dark.
use gtk::glib;
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::process::{Child, Command, Stdio};

const BACKLIGHT: &str = "/sys/class/backlight/backlight/brightness";
const BOOST: &str = "/sys/class/backlight/mt6370-backlight/brightness";
const BRIGHTNESS: &str = "/usr/local/bin/titan-brightness";
/// exists while the call has the screen dark (for other programs to see)
const FLAG: &str = "/run/titan/proximity.off";
/// titan-powerkey's screen off: then far doesn't light the panel (the power key has it)
const POWERKEY_OFF: &str = "/run/titan/screen.off";

pub struct Proximity {
    source: Option<glib::SourceId>,
}

impl Proximity {
    /// start reading; `on_change(near)` on the main loop, first with the current state
    pub fn start(on_change: impl Fn(bool) + 'static) -> Option<Proximity> {
        // the state before the first change: read directly, possible only while no buffer of
        // the sensor runs (with titan-sensord the server's answer has it, if it could read it)
        let near0 = titan_sensors::iio::kind("prox").and_then(titan_sensors::iio::direct).map(|v| v == 0.0);
        // kept on while the screen is dark: that's when it matters
        let mut src = titan_sensors::Source::open("prox", 0, true)?;
        let first = src.read().unwrap_or_default().last().map(|(_, v)| v[0] == 0.0);
        on_change(first.or(near0).unwrap_or(false));
        let source = glib::source::unix_fd_add_local(src.fd(), glib::IOCondition::IN | glib::IOCondition::HUP, move |_, _| {
            match src.read() {
                Some(v) => {
                    if let Some((_, x)) = v.last() {
                        on_change(x[0] == 0.0);
                    }
                    glib::ControlFlow::Continue
                }
                None => {
                    // titan-sensord stopped: far, so the screen isn't left dark
                    eprintln!("titan-dialer: the proximity sensor went away");
                    on_change(false);
                    glib::ControlFlow::Break
                }
            }
        });
        Some(Proximity { source: Some(source) })
    }
}

impl Drop for Proximity {
    fn drop(&mut self) {
        if let Some(s) = self.source.take() {
            s.remove();
        }
    }
}

/// the panel dark while the phone is at the ear
pub struct Screen {
    boost: Option<String>,
    guard: Option<Child>,
}

impl Screen {
    pub fn new() -> Screen {
        Screen { boost: None, guard: None }
    }

    pub fn dark(&self) -> bool {
        self.guard.is_some()
    }

    pub fn off(&mut self) {
        if self.dark() || !Path::new(BACKLIGHT).exists() {
            return;
        }
        let level = fs::read_to_string(BOOST).map(|l| l.trim().to_string()).unwrap_or_default();
        let level = if level.is_empty() || level == "0" { "1023".to_string() } else { level };
        // restores the screen when its stdin closes: on(), or this process dying
        self.guard = Command::new("sh")
            .arg("-c")
            .arg(format!(
                "cat > /dev/null; if [ -e {FLAG} ] && [ ! -e {POWERKEY_OFF} ]; then echo {level} > {BOOST}; {BRIGHTNESS} apply; fi; rm -f {FLAG}"
            ))
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok();
        if self.guard.is_none() {
            return;
        }
        let _ = File::create(FLAG);
        self.boost = Some(level);
        let _ = fs::write(BACKLIGHT, "0");
        let _ = fs::write(BOOST, "0");
    }

    pub fn on(&mut self) {
        if let Some(mut g) = self.guard.take() {
            // the guard restores the boost level and the brightness (it holds the flag check)
            if let Some(mut s) = g.stdin.take() {
                let _ = s.flush();
            }
            let _ = g.wait();
        }
        self.boost = None;
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        self.on();
    }
}
