//! titan-powerkey: power button → screen off + suspend to RAM, volume keys → speaker volume
//! (Titan Pocket).
//!
//! Volume keys (screen on only) step the speaker level (0-VOL_MAX) by VOL_STEP; the FS1860
//! amp ("Speaker Amp Volume", 0-255, 0.5 dB a step) is set on a dB curve from it
//! (amp_value), capped at VOL_MAX so it never goes full blast. Volume keys are read from
//! every input device that has them: the side rocker (the keypad) and a headset's buttons
//! (ACCDET). In a call on the earpiece they step the earpiece's level instead (titan-ims).
//! While the default output is a Bluetooth device's (a bluez5 sink: headphones, a speaker)
//! they step that sink's volume instead, in sixteenths as an iPhone does, without the tones;
//! PipeWire hands it to the device (AVRCP absolute volume) and the Sound app follows it.
//!
//! There is one speaker level, kept in /var/lib/titan-audio/volume and shared with the
//! panel's volume indicator, the Sound app's "All apps" slider (titan-mixer) and
//! titan-speakerd, which re-applies it whenever it powers the amp on (the codec's chip init
//! writes full gain). It's re-read before every step and re-applied at start and after
//! resume. PipeWire's own sink volumes are kept at 100 % (a key press re-pins them) so they
//! can't quietly scale everything down.
//!
//! While an app owns the volume keys (titan-remote sends a TV's volume), it writes its PID
//! into VOL_KEYS_GRABBED; the grab is ignored once that process is gone, so a crashed app
//! can't leave the keys dead.
//!
//!     awake      short press → lock, blank the panel, suspend ("mem", deep); if the kernel
//!                refuses: stay "screen off" and retry every RETRY_S seconds; while a
//!                charger or computer is plugged in, or a userspace wakelock is held, it
//!                doesn't try at all, it looks again every RETRY_S seconds
//!     awake      short press while a call rings in → declines it (titan-call-watch)
//!     awake      held 3 s, unlocked → the power menu (the shell's)
//!     screen off short press → panel on
//!     asleep     the power key wakes the SoC; its press is swallowed and the panel comes
//!                back. Any other wake source (RTC alarm, cable plugged in, ...) → straight
//!                back to sleep, panel stays off: after WAKE_WINDOW_S when the wake came
//!                through the PMIC or keypad, OTHER_WAKE_WINDOW_S otherwise (the modem).
//!                The batched apps (BATCH_DIR) stay frozen while the phone is off and get
//!                BATCH_TURN_S awake every BATCH_EVERY_S, on an RTC alarm.
//!
//! The saved screen brightness (titan-brightness) is applied at start and every time the
//! screen comes back on.
//!
//! A world's keys (docs/worlds.md, "The phone's keys in a world"): while titan-comp shows a
//! world it writes WORLD_FILE (`name=`, `keys=power,volume`, `control=` its socket). With the
//! screen on and the phone unlocked, the keys the world takes are the guest's: a power press
//! released within SHORT_PRESS reaches the guest as `KEY power down` and `KEY power up` on
//! that socket (held longer it stays the phone's: released, the screen off; held HOLD_MENU, the
//! power menu, so a hung guest can always be left); a volume key's press and release reach it
//! as `KEY volume-up|volume-down down|up`, except during a call (titan-call-watch's
//! call= in LOCKINFO), when the earpiece's level stays the phone's; a world with `red` in its
//! keys gets the red key's press and release (`KEY red down|up`); volume up joining it takes
//! the screenshot (the phone's) and lets the red key go in the world.
//!
//! Screenshot: the red key (KEY_RED = 250: mtk-kpd on 4.14, the keypad mt6779-keypad on
//! 6.12, with the volume keys) together with volume up, in either order, while the screen is
//! on. The frame on the panel (fbgrab) is saved as
//! ~/Pictures/Screenshots/Screenshot_<date>_<time>.png, where Photos finds it; the backlight
//! dips for a moment as a shutter. Volume up doesn't change the volume while the red key is
//! held, and a step made just before the red key joined it is undone.
//!
//! Locking: before blanking, the Weston session is asked to lock (the file LOCK_REQUEST,
//! which the compositor takes and deletes) and the panel goes dark once the lock screen is
//! up (LOCKED_FLAG, at most LOCK_WAIT_S), so the lock screen is what's there when it comes
//! back on. The compositor has no power key binding of its own.
//!
//! The power menu: the key held HOLD_MENU_S while the screen is on and the session unlocked
//! clicks the vibration motor and asks the Weston shell for its power menu (the file
//! POWER_MENU_REQUEST, which the compositor takes and deletes). If it's still there after
//! POWER_MENU_WAIT_S, the titan-power-menu app starts instead. Held on the lock screen it
//! does nothing.
//!
//! The compositor asks for the screen off too: when the session goes idle it locks and
//! writes "off" into the FIFO CTL_FIFO, which does what a short press does while the screen
//! is on (and nothing while it's off). titan-call-watch writes "on" for an incoming call.
//!
//! Wakelocks: writing "mem" to /sys/power/state doesn't look at them, so the ones userspace
//! holds (/sys/power/wake_lock) are checked here (titan-gnss-open holds one while the GPS
//! runs, docs/power.md).
//!
//! On Linux 6.12 the screen-off state is a minimal system: the Wi-Fi and Bluetooth functions
//! go off on the chip (Radios) and come back at screen on (only what was on);
//! TITAN_SLEEP_RADIOS=on keeps them. On 4.14 TITAN_SLEEP_WIFI=off takes Wi-Fi down while
//! asleep (experimental). The panel is blanked through mtkfb on 4.14; on 6.12 (Weston holds
//! the DRM card) the backlight's level is set to 0 and the MT6370 boost goes off. Presses
//! between SHORT_PRESS_S and HOLD_MENU_S are left alone; the PMIC resets the phone after
//! holding the key for ~10 s.
//!
//!     titan-powerkey               the service (titan-powerkey.service)
//!     titan-powerkey png RAW OUT   a 720x720 XRGB frame (fbgrab's) as a PNG, to check the encoder
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{exit, Child, Command, Stdio};
use std::sync::Mutex;
use std::thread::{self, sleep};
use std::time::{Duration, Instant, SystemTime};

const EV_KEY: u16 = 1;
const KEY_VOLUMEDOWN: u16 = 114;
const KEY_VOLUMEUP: u16 = 115;
const KEY_POWER: u16 = 116;
const KEY_SPACE: u16 = 57; // the QWERTY: used to find the keyboard device(s) to mute while off
const KEY_RED: u16 = 250; // the red key on the left (mtk-kpd 0xfa)
const EVENT_SIZE: usize = 24; // struct input_event (64-bit)
/// in the session user's home (titan_session::home)
const SHOT_DIR: &str = "Pictures/Screenshots";
const FBGRAB: &str = "/usr/local/bin/fbgrab"; // the panned 720x720 XRGB area of fb0
const SHOT_W: usize = 720;
const SHOT_H: usize = 720;
const BACKLIGHT_LED: &str = "/sys/class/leds/lcd-backlight/brightness";
// Linux 6.12: upstream pwm-backlight, the same PWM high time out of 1023
const BACKLIGHT_612: &str = "/sys/class/backlight/backlight/brightness";
// ... dimming the MT6370's boost (PWM input); at level 0 its driver clears BL_EN, so the
// boost converter is off with the screen
const BOOST_612: &str = "/sys/class/backlight/mt6370-backlight/brightness";
const VOL_CONTROL: &str = "Speaker Amp Volume";
// the amp's volume is 0.5 dB a step (fs1860.c): the level spreads over AMP_RANGE_DB below
// VOL_MAX (1.5 dB a key step). Same curve in titan-mixer and titan-speakerd.
const AMP_RANGE_DB: f64 = 42.0;
const AMP_STEP_DB: f64 = 0.5;
const VOL_FILE: &str = "/var/lib/titan-audio/volume";
const VOL_OWNER: &str = "/var/lib/titan-audio/volume.output"; // "speaker" / "headphones"
const VOL_DEFAULT: i32 = 160;
const VOL_STEP: i32 = 8;
const VOL_MAX: i32 = 224;
// while this file names a live process, that app owns the volume keys
const VOL_KEYS_GRABBED: &str = "/run/titan/volume-keys.grab";
// PipeWire runs in the session user's manager (titan_session); its sinks stay at 100 %. In a
// command's environment this marks a program to run in the session, as its user (cmd).
const IN_SESSION: (&str, &str) = ("XDG_RUNTIME_DIR", "session");
// the volume keys' tones (userspace/debian/sounds/gen-sounds.py); a sleeping speaker (the
// PCM closed) takes ~250 ms to wake (titan-speakerd), so then the copy with silence in front
// (-cold) plays
const SOUNDS: &str = "/usr/local/share/titan/sounds";
const PIPEWIRE_SINKS: [&str; 2] = ["titan-speaker-limited", "titan-speaker"];
// a Bluetooth device's sink (PipeWire's BlueZ plugin); the volume keys step it by a sixteenth
const BT_SINK_PREFIX: &str = "bluez_output.";
const BT_STEP: f64 = 6.25;
const PIN_INTERVAL: Duration = Duration::from_secs(10);
const SHORT_PRESS: Duration = Duration::from_millis(1500);
const HOLD_MENU: Duration = Duration::from_secs(3);
const POWER_MENU: &str = "/usr/local/bin/titan-power-menu"; // if the shell has none
// to the compositor: the power menu (it deletes the file)
const POWER_MENU_REQUEST: &str = "/run/titan/power-menu.request";
const POWER_MENU_WAIT: Duration = Duration::from_secs(1);
const VIBRATE: &str = "/usr/local/bin/titan-vibrate";
// the Weston session (titan-desktop.service, root's)
const WAYLAND_DISPLAY: &str = "wayland-1";
// from the compositor: exists while the lock screen is up
const LOCKED_FLAG: &str = "/run/titan/locked";
// titan-call-watch's lock-screen info, and its decline request: a short press while a call
// rings in declines it instead of locking
const LOCKINFO: &str = "/run/titan-lockinfo";
/// the world titan-comp shows, while it shows one (world.rs)
const WORLD_FILE: &str = "/run/titan/world";
/// how long the guest's power key is held for a short press of the phone's
const GUEST_TAP: Duration = Duration::from_millis(150);
const IMS_CTL: &str = "/run/titan-ims.sock";
const CALL_DECLINE: &str = "/run/titan/call.decline";
// to the compositor: lock now (it deletes the file)
const LOCK_REQUEST: &str = "/run/titan/lock.request";
const LOCK_WAIT: Duration = Duration::from_millis(600);
const LOCK_SETTLE: Duration = Duration::from_millis(80); // a frame or two for the lock screen
const RETRY_S: f64 = 30.0;
// a userspace wakelock is held: how often to look whether it's gone (titan-ims holds one for
// seconds; RETRY_S kept the phone up to 30 s longer than the lock)
const WAKELOCK_RETRY_S: f64 = 2.0;
// while sound plays with the screen off: how often to look whether it has stopped
const AUDIO_RETRY_S: f64 = 10.0;
const WAKE_AT: &str = "/run/titan-wake-at"; // epoch seconds: a service wants the phone awake
const RTC_ALARM: &str = "/sys/class/rtc/rtc0/wakealarm";
const WAKE_WINDOW_S: f64 = 3.0; // wait for the waking key press after resume
// ... after a wake that didn't come through the PMIC (the modem, the connectivity chip): no key
// press to wait for, only time for the apps to answer what woke the phone (2026-11-19: most
// screen-off wakes are the modem's, ~1 a minute, and the 3 s window was most of the time awake)
const OTHER_WAKE_WINDOW_S: f64 = 1.0;
const WAKEUP_IRQ: &str = "/sys/power/pm_wakeup_irq";
// Apps that only get a turn while the screen is off: frozen (systemd's cgroup freezer) between
// turns and thawed for BATCH_TURN_S every BATCH_EVERY_S, an RTC alarm waking the phone for it.
// Their keepalives and reconnects woke the phone every few seconds (2026-11-19). Each app that
// wants it puts a file in BATCH_DIR (NAME.conf) naming its units, one a line; "UNIT pause" for
// those that close their connections on SIGUSR1 and open them again on SIGUSR2: an open socket of
// a frozen app still wakes the phone for each packet its server sends (2026-11-19: a chat
// client's servers pinged every 5 min, 57 wakes in 3 h). Those are signalled before the freeze,
// with PAUSE_CLOSE_S for the sockets to close, and after the thaw.
const BATCH_DIR: &str = "/usr/local/share/titan/batch-units.d";
const PAUSE_CLOSE_S: f64 = 1.5;
const BATCH_EVERY_S: f64 = 300.0;
const BATCH_TURN_S: f64 = 30.0;
// A turn ends sooner once the apps are done: no byte on any network interface for TURN_QUIET_S,
// and at least TURN_MIN_S in. A fixed 30 s turn was 81 % of the time awake with the screen off
// (2026-11-20: 215 of 264 s in half an hour), most of it waiting after the apps had finished.
const TURN_MIN_S: f64 = 5.0;
const TURN_QUIET_S: f64 = 3.0;
const FB_BLANK: &str = "/sys/class/graphics/fb0/blank";
// exists while the screen is off (titan-kbd keeps the keyboard backlight dark)
const SCREEN_OFF_FLAG: &str = "/run/titan/screen.off";
const WLAN_CMD: &str = "/usr/local/bin/titan-wlan-cmd";
const WAKE_LOCKS: &str = "/sys/power/wake_lock"; // the userspace wakelocks held now
const CTL_FIFO: &str = "/run/titan-powerkey.ctl"; // "off" from the compositor (idle)
const WIFI_IF: &str = "wlan0";
const WMT_WIFI: &str = "/dev/wmtWifi";

fn exists(p: &str) -> bool {
    Path::new(p).exists()
}

/// Linux 6.12 (no lcd-backlight LED)
fn on_612() -> bool {
    !exists(BACKLIGHT_LED)
}

fn backlight() -> &'static str {
    if on_612() { BACKLIGHT_612 } else { BACKLIGHT_LED }
}

fn speaker_pcm() -> &'static str {
    if exists("/proc/asound/titanpocket") {
        "/proc/asound/card0/pcm0p/sub0/status" // 6.12: DL1
    } else {
        "/proc/asound/card0/pcm7p/sub0/status"
    }
}

/// 4.14: off by default: taking wlan0 down before suspend (with Bluetooth on) hung the
/// phone once (hardware watchdog reset, 2026-10-12)
fn wifi_off_in_sleep() -> bool {
    std::env::var("TITAN_SLEEP_WIFI").as_deref() == Ok("off")
}

/// Linux 6.12: with the screen off the Wi-Fi and Bluetooth functions are off on the chip,
/// so CONNSYS stops holding the 26 MHz clock, DRAM and the bus: 7.6 mA less in deep sleep,
/// measured 2026-11-02. TITAN_SLEEP_RADIOS=on keeps them up.
fn radios_off_in_sleep() -> bool {
    std::env::var("TITAN_SLEEP_RADIOS").map_or(true, |v| v == "off")
}

// ---- C library ----

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}
const POLLIN: i16 = 1;

#[repr(C)]
struct Tm {
    sec: i32, min: i32, hour: i32, mday: i32, mon: i32, year: i32, wday: i32, yday: i32, isdst: i32,
    gmtoff: i64,
    zone: *const u8,
}

extern "C" {
    fn poll(fds: *mut PollFd, nfds: u64, timeout: i32) -> i32;
    fn kill(pid: i32, sig: i32) -> i32;
    fn mkfifo(path: *const std::ffi::c_char, mode: u32) -> i32;
    fn openlog(ident: *const std::ffi::c_char, option: i32, facility: i32);
    // ioctl(fd, request, arg): EVIOCGRAB takes it by value
    fn ioctl(fd: i32, request: u64, arg: i64) -> i32;
    fn syslog(priority: i32, format: *const std::ffi::c_char, ...);
    fn localtime_r(t: *const i64, tm: *mut Tm) -> *mut Tm;
    fn sync();
    fn flock(fd: i32, operation: i32) -> i32;
}
const LOCK_EX: i32 = 2;
const LOCK_NB: i32 = 4;
const SIGTERM: i32 = 15;
const EAGAIN: i32 = 11;
const EBUSY: i32 = 16;
const EEXIST: i32 = 17;

fn log(msg: &str) {
    let m = CString::new(msg.replace('\0', "")).unwrap();
    unsafe { syslog(6 /* LOG_INFO */, c"%s".as_ptr(), m.as_ptr()) };
}

/// Ready fds among `fds`, waiting at most `timeout` (None: no limit)
fn wait_fds(fds: &[i32], timeout: Option<Duration>) -> Vec<i32> {
    let mut p: Vec<PollFd> = fds.iter().map(|&fd| PollFd { fd, events: POLLIN, revents: 0 }).collect();
    let ms = timeout.map_or(-1, |t| (t.as_micros().div_ceil(1000)).min(i32::MAX as u128) as i32);
    if unsafe { poll(p.as_mut_ptr(), p.len() as u64, ms) } <= 0 {
        return vec![];
    }
    p.iter().filter(|x| x.revents != 0).map(|x| x.fd).collect()
}

fn now_epoch() -> f64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

// ---- programs ----

/// Wait for a program, at most `secs`; its exit code and output (None: didn't start or ran over)
/// A command; IN_SESSION in `env` runs it in the session, as its user, with its runtime
/// directory, Wayland display and home (titan_session::command)
fn cmd(argv0: &str, env: &[(&str, &str)]) -> Command {
    if env.contains(&IN_SESSION) {
        let mut c = titan_session::command(argv0);
        c.envs(env.iter().copied().filter(|e| *e != IN_SESSION));
        c
    } else {
        let mut c = Command::new(argv0);
        c.envs(env.iter().copied());
        c
    }
}

fn run_wait(argv: &[&str], secs: u64, env: &[(&str, &str)]) -> Option<(i32, Vec<u8>)> {
    let mut child = cmd(argv[0], env)
        .args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut pipe = child.stdout.take().unwrap();
    let reader = thread::spawn(move || {
        let mut v = vec![];
        let _ = pipe.read_to_end(&mut v);
        v
    });
    let end = Instant::now() + Duration::from_secs(secs);
    loop {
        match child.try_wait() {
            Ok(Some(st)) => return Some((st.code().unwrap_or(1), reader.join().unwrap_or_default())),
            Ok(None) if Instant::now() < end => sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return None;
            }
        }
    }
}

/// Start a program without waiting (the screen-on path must stay instant); reaped when it ends
fn background(argv: &[&str], env: &[(&str, &str)]) {
    match cmd(argv[0], env)
        .args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
    {
        Ok(mut c) => {
            thread::spawn(move || c.wait());
        }
        Err(e) => log(&format!("{}: {e}", argv[0])),
    }
}

fn service_active(name: &str) -> bool {
    Command::new("systemctl")
        .args(["is-active", "--quiet", name])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn write(path: &str, value: &str) -> std::io::Result<()> {
    fs::write(path, value)
}

fn touch(path: &str) -> std::io::Result<()> {
    File::create(path).map(|_| ())
}

// ---- input devices ----

/// Does a capabilities/key bitmap (64-bit words, most significant first) have `code`?
fn has_key(caps: &str, code: u16) -> bool {
    let words: Vec<u64> = caps.split_whitespace().rev().map(|w| u64::from_str_radix(w, 16).unwrap_or(0)).collect();
    let (idx, bit) = (code as usize / 64, code as usize % 64);
    idx < words.len() && words[idx] >> bit & 1 == 1
}

/// (path, name) of every input device that can send key `code`
fn key_devices(code: u16) -> Vec<(String, String)> {
    let mut names: Vec<String> = fs::read_dir("/dev/input")
        .map(|d| d.filter_map(|e| e.ok()?.file_name().into_string().ok()).collect())
        .unwrap_or_default();
    names.sort();
    names
        .into_iter()
        .filter(|n| n.starts_with("event"))
        .filter_map(|n| {
            let base = format!("/sys/class/input/{n}/device");
            let caps = fs::read_to_string(format!("{base}/capabilities/key")).ok()?;
            let dev = fs::read_to_string(format!("{base}/name")).ok()?.trim().to_string();
            has_key(&caps, code).then(|| (format!("/dev/input/{n}"), dev))
        })
        .collect()
}

fn find_power_key() -> Option<(String, String)> {
    key_devices(KEY_POWER)
        .into_iter()
        .find(|(_, d)| d == "mtk-kpd" || d == "mtk-pmic-keys" || d.contains("kpd"))
}

/// (type, code, value) of each whole struct input_event in `data`
fn events(data: &[u8]) -> impl Iterator<Item = (u16, u16, i32)> + '_ {
    data.chunks_exact(EVENT_SIZE).map(|e| {
        (
            u16::from_ne_bytes([e[16], e[17]]),
            u16::from_ne_bytes([e[18], e[19]]),
            i32::from_ne_bytes([e[20], e[21], e[22], e[23]]),
        )
    })
}

fn open_nonblock(path: &str, write: bool) -> std::io::Result<File> {
    const O_NONBLOCK: i32 = 0o4000;
    OpenOptions::new().read(true).write(write).custom_flags(O_NONBLOCK).open(path)
}

// EVIOCGRAB = _IOW('E', 0x90, int): take a device for ourselves (grab) or let it
// go (ungrab). While the screen is off the keyboard is grabbed so the compositor
// never sees a keypress and can't relight the panel; a crash drops the grab (the
// fd closes), so it can never leave the keyboard dead.
const EVIOCGRAB: u64 = 0x4004_4590;
fn set_grab(f: &File, grab: bool) {
    let r = unsafe { ioctl(f.as_raw_fd(), EVIOCGRAB, grab as i64) };
    if r != 0 {
        log(&format!("keyboard {}grab: {}", if grab { "" } else { "un" }, std::io::Error::last_os_error()));
    }
}

/// True while a live app owns the volume keys; clears a stale grab
fn keys_grabbed() -> bool {
    let Ok(data) = fs::read_to_string(VOL_KEYS_GRABBED) else { return false };
    let data = data.trim();
    if let Ok(pid) = data.parse::<i32>() {
        if fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|c| c.windows(12).any(|w| w == b"titan-remote")) {
            return true;
        }
    }
    log(&format!("volume keys: dropping stale grab ({})", if data.is_empty() { "no pid" } else { data }));
    let _ = fs::remove_file(VOL_KEYS_GRABBED);
    false
}

// ---- sound ----

/// The amp's volume for a speaker level (0 mutes); halves round to even, as Python's round
fn amp_value(level: i32) -> i32 {
    if level <= 0 {
        return 0;
    }
    let v = VOL_MAX as f64 - AMP_RANGE_DB * (1.0 - level as f64 / VOL_MAX as f64) / AMP_STEP_DB;
    v.round_ties_even() as i32
}

/// One tone at a time: a new step cuts the last one short (a held key)
struct Tones {
    proc: Option<Child>,
}

impl Tones {
    fn play(&mut self, name: &str) {
        let awake = fs::read_to_string(speaker_pcm()).map_or(true, |s| s.trim() != "closed");
        let path = format!("{SOUNDS}/{name}{}.wav", if awake { "" } else { "-cold" });
        if !exists(&path) {
            return;
        }
        if let Some(mut old) = self.proc.take() {
            if matches!(old.try_wait(), Ok(None)) {
                unsafe { kill(old.id() as i32, SIGTERM) };
            }
            thread::spawn(move || old.wait());
        }
        match cmd("pw-play", &[IN_SESSION])
            .arg(&path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
        {
            Ok(c) => self.proc = Some(c),
            Err(e) => log(&format!("pw-play: {e}")),
        }
    }
}

/// The speaker level (amp gain, 0-VOL_MAX) is shared through VOL_FILE: the volume keys
/// here, the mixer's "All apps" slider (titan-mixer), the panel's volume indicator and
/// titan-speakerd (4.14) or titan-headphones (6.12) all use it. 0 is muted.
struct Volume {
    level: i32,
    pinned_at: Option<Instant>,
}

impl Volume {
    fn new() -> Volume {
        let mut v = Volume { level: VOL_DEFAULT, pinned_at: None };
        v.reload();
        v.apply();
        v
    }

    fn reload(&mut self) {
        if let Some(l) = fs::read_to_string(VOL_FILE).ok().and_then(|s| s.trim().parse::<i32>().ok()) {
            self.level = l.clamp(0, VOL_MAX);
        }
    }

    /// The amp from the level; not while the level is the wired headphones' (titan-headphones
    /// applies that one, and the speaker keeps its own)
    fn apply(&self) {
        if fs::read_to_string(VOL_OWNER).is_ok_and(|s| s.trim() == "headphones") {
            return;
        }
        run_wait(&["tinymix", "-D", "0", "set", VOL_CONTROL, &amp_value(self.level).to_string()], 10, &[]);
    }

    /// Keep PipeWire's sinks at 100 %, unmuted (in the background)
    fn pin_pipewire(&mut self) {
        if self.pinned_at.is_some_and(|t| t.elapsed() < PIN_INTERVAL) {
            return;
        }
        self.pinned_at = Some(Instant::now());
        thread::spawn(|| {
            for sink in PIPEWIRE_SINKS {
                for args in [["set-sink-volume", sink, "100%"], ["set-sink-mute", sink, "0"]] {
                    let argv = ["pactl", args[0], args[1], args[2]];
                    if run_wait(&argv, 3, &[IN_SESSION]).is_none() {
                        return;
                    }
                }
            }
        });
    }

    fn step(&mut self, up: bool) -> bool {
        self.pin_pipewire();
        self.reload(); // the mixer may have changed it
        let new = (self.level + if up { VOL_STEP } else { -VOL_STEP }).clamp(0, VOL_MAX);
        if new == self.level {
            return false;
        }
        self.set(new);
        true
    }

    fn set(&mut self, new: i32) {
        self.level = new;
        self.apply();
        let _ = fs::create_dir_all(Path::new(VOL_FILE).parent().unwrap());
        let tmp = format!("{VOL_FILE}.tmp");
        if fs::write(&tmp, format!("{new}\n")).is_ok() {
            let _ = fs::rename(&tmp, VOL_FILE);
        }
    }
}

/// The default sink when it is a Bluetooth device's ("bluez_output..."), with its volume in
/// percent (the loudest channel) and whether it is muted
fn bluetooth_output() -> Option<(String, f64, bool)> {
    let env = [IN_SESSION];
    let (0, out) = run_wait(&["pactl", "get-default-sink"], 3, &env)? else { return None };
    let sink = String::from_utf8_lossy(&out).trim().to_string();
    if !sink.starts_with(BT_SINK_PREFIX) {
        return None;
    }
    let (0, vol) = run_wait(&["pactl", "get-sink-volume", &sink], 3, &env)? else { return None };
    let pct = sink_percent(&String::from_utf8_lossy(&vol))?;
    let muted = run_wait(&["pactl", "get-sink-mute", &sink], 3, &env).is_some_and(|(c, o)| c == 0 && String::from_utf8_lossy(&o).contains("yes"));
    Some((sink, pct, muted))
}

/// The loudest channel's percent in `pactl get-sink-volume`'s line
/// ("Volume: front-left: 16384 /  25% / -36.12 dB,   front-right: ...")
fn sink_percent(text: &str) -> Option<f64> {
    text.split('/').filter_map(|f| f.trim().strip_suffix('%')?.trim().parse::<f64>().ok()).reduce(f64::max)
}

/// One volume key step on a Bluetooth sink: to the next sixteenth, 0-100 %
fn bluetooth_step_value(pct: f64, up: bool) -> f64 {
    let n = (pct / BT_STEP).round() + if up { 1.0 } else { -1.0 };
    n.clamp(0.0, 100.0 / BT_STEP) * BT_STEP
}

fn bluetooth_step(sink: &str, pct: f64, muted: bool, up: bool) {
    let env = [IN_SESSION];
    let new = bluetooth_step_value(pct, up);
    run_wait(&["pactl", "set-sink-volume", sink, &format!("{new:.2}%")], 3, &env);
    if muted && up {
        run_wait(&["pactl", "set-sink-mute", sink, "0"], 3, &env);
    }
    log(&format!("volume keys: Bluetooth sink {pct:.0}% -> {new:.2}%"));
}

/// A field's raw value in a JSON line: "key": value
fn json_value<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let i = line.find(&format!("\"{key}\""))? + key.len() + 2;
    let rest = line[i..].trim_start().strip_prefix(':')?.trim_start();
    let end = rest.find([',', '}']).unwrap_or(rest.len());
    Some(rest[..end].trim())
}

/// A volume key in a call: titan-ims steps the earpiece's level. False when it isn't on the
/// earpiece (or there's no call), and the key changes PipeWire's volume as ever.
fn call_volume(up: bool) -> bool {
    if !fs::read_to_string(LOCKINFO).is_ok_and(|s| s.contains("call=active\n")) {
        return false;
    }
    let Ok(mut s) = UnixStream::connect(IMS_CTL) else { return false };
    let _ = s.set_read_timeout(Some(Duration::from_secs(1)));
    let _ = s.set_write_timeout(Some(Duration::from_secs(1)));
    if s.write_all(format!("{{\"cmd\": \"volume\", \"up\": {up}}}\n").as_bytes()).is_err() {
        return false;
    }
    // other clients' events may come first
    for line in BufReader::new(s).lines() {
        let Ok(line) = line else { return false };
        if json_value(&line, "ev") != Some("\"volume\"") {
            continue;
        }
        let handled = json_value(&line, "handled") == Some("true");
        if handled {
            log(&format!("call volume: {} dB", json_value(&line, "db").unwrap_or("?")));
        }
        return handled;
    }
    false
}

// ---- a world's keys ----

/// The world shown, from WORLD_FILE's text: the keys it takes and where they go.
#[derive(Debug, PartialEq)]
struct World {
    name: String,
    keys: Vec<String>,
    control: String,
}

fn parse_world(text: &str) -> Option<World> {
    let get = |k: &str| text.lines().find_map(|l| l.split_once('=').filter(|(key, _)| key.trim() == k).map(|(_, v)| v.trim().to_string()));
    let keys: Vec<String> = get("keys").unwrap_or_default().split(',').map(|k| k.trim().to_string()).filter(|k| !k.is_empty()).collect();
    Some(World { name: get("name")?, keys, control: get("control").unwrap_or_default() })
}

fn shown_world() -> Option<World> {
    parse_world(&fs::read_to_string(WORLD_FILE).ok()?)
}

/// a call titan-call-watch knows of (ringing, dialling, active, held): call= but none
fn in_call(lockinfo: &str) -> bool {
    lockinfo.lines().any(|l| l.strip_prefix("call=").is_some_and(|v| !v.is_empty() && v != "none"))
}

/// The world's socket for `key` ("power", "volume", "red"), when the guest takes it now: a world shown
/// that takes it, the screen on, the phone unlocked; for volume, no call.
fn world_takes(world: Option<&World>, key: &str, screen_on: bool, locked: bool, call: bool) -> Option<String> {
    let w = world?;
    if !screen_on || locked || (key == "volume" && call) || w.control.is_empty() || !w.keys.iter().any(|k| k == key) {
        return None;
    }
    Some(w.control.clone())
}

/// What a power release does: the guest's tap (pressed for it, let go within SHORT_PRESS), the
/// phone's short press (screen off), or nothing (held past SHORT_PRESS outside a world, as ever)
#[derive(Debug, PartialEq)]
enum Release {
    Guest,
    Phone,
    Nothing,
}

fn power_release(held: Duration, for_guest: bool) -> Release {
    match (for_guest, held < SHORT_PRESS) {
        (true, true) => Release::Guest,
        (true, false) => Release::Phone, // held: the phone's, so a hung guest can be left
        (false, true) => Release::Phone,
        (false, false) => Release::Nothing,
    }
}

/// lines to a world's control socket, on a thread (a slow guest never holds up the keys); a
/// pause between them when asked, so the guest's keyboard scan sees the key held
fn to_world(sock: String, lines: Vec<&'static str>, pause: Option<Duration>) {
    std::thread::spawn(move || {
        let Ok(mut s) = UnixStream::connect(&sock) else {
            log(&format!("world keys: {sock}: not there"));
            return;
        };
        let _ = s.set_write_timeout(Some(Duration::from_secs(1)));
        for (i, l) in lines.iter().enumerate() {
            if let (true, Some(p)) = (i > 0, pause) {
                std::thread::sleep(p);
            }
            if s.write_all(format!("{l}\n").as_bytes()).is_err() {
                return;
            }
        }
    });
}

fn call_ringing() -> bool {
    fs::read_to_string(LOCKINFO).is_ok_and(|s| s.contains("call=ringing\n"))
}

// ---- screenshots ----

fn crc32(chunks: &[&[u8]]) -> u32 {
    let mut table = [0u32; 256];
    for (n, t) in table.iter_mut().enumerate() {
        let mut c = n as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
        }
        *t = c;
    }
    let mut c = 0xffff_ffffu32;
    for b in chunks.iter().flat_map(|c| c.iter()) {
        c = table[((c ^ *b as u32) & 0xff) as usize] ^ (c >> 8);
    }
    c ^ 0xffff_ffff
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for chunk in data.chunks(5552) {
        for &x in chunk {
            a += x as u32;
            b += a;
        }
        a %= 65521;
        b %= 65521;
    }
    b << 16 | a
}

/// Deflate's bit stream: least significant bit first; Huffman codes most significant first
struct Bits {
    out: Vec<u8>,
    acc: u64,
    n: u32,
}

impl Bits {
    fn put(&mut self, v: u32, len: u32) {
        self.acc |= (v as u64) << self.n;
        self.n += len;
        while self.n >= 8 {
            self.out.push(self.acc as u8);
            self.acc >>= 8;
            self.n -= 8;
        }
    }

    fn code(&mut self, code: u32, len: u32) {
        self.put(code.reverse_bits() >> (32 - len), len);
    }

    /// A literal or length symbol in the fixed Huffman code
    fn sym(&mut self, s: u32) {
        match s {
            0..=143 => self.code(0x30 + s, 8),
            144..=255 => self.code(0x190 + s - 144, 9),
            256..=279 => self.code(s - 256, 7),
            _ => self.code(0xc0 + s - 280, 8),
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.n > 0 {
            self.out.push(self.acc as u8);
        }
        self.out
    }
}

const LEN_BASE: [u16; 29] =
    [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258];
const LEN_EXTRA: [u8; 29] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097,
    6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] =
    [0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13];

/// zlib stream of `data`: one fixed-Huffman deflate block, LZ77 over hash chains (a
/// screenshot is mostly flat colour, which this packs about as well as zlib's level 6)
fn zlib(data: &[u8]) -> Vec<u8> {
    const WINDOW: usize = 32768;
    const HBITS: u32 = 15;
    const TRIES: usize = 32;
    let hash = |i: usize| -> usize {
        let v = (data[i] as u32) << 16 | (data[i + 1] as u32) << 8 | data[i + 2] as u32;
        (v.wrapping_mul(2_654_435_761) >> (32 - HBITS)) as usize
    };
    let mut head = vec![usize::MAX; 1 << HBITS];
    let mut prev = vec![usize::MAX; data.len()];
    let mut bits = Bits { out: vec![0x78, 0x01], acc: 0, n: 0 };
    bits.put(1, 1); // the last block
    bits.put(1, 2); // fixed Huffman codes
    let insert = |i: usize, head: &mut Vec<usize>, prev: &mut Vec<usize>| {
        if i + 2 < data.len() {
            let h = hash(i);
            prev[i] = head[h];
            head[h] = i;
        }
    };
    let mut i = 0;
    while i < data.len() {
        let (mut best, mut dist) = (0usize, 0usize);
        if i + 2 < data.len() {
            let mut cand = head[hash(i)];
            let max = (data.len() - i).min(258);
            for _ in 0..TRIES {
                if cand == usize::MAX || i - cand > WINDOW {
                    break;
                }
                let mut l = 0;
                while l < max && data[cand + l] == data[i + l] {
                    l += 1;
                }
                if l > best {
                    best = l;
                    dist = i - cand;
                    if l == max {
                        break;
                    }
                }
                cand = prev[cand];
            }
        }
        if best >= 3 {
            let li = LEN_BASE.iter().rposition(|&b| b as usize <= best).unwrap();
            bits.sym(257 + li as u32);
            bits.put((best - LEN_BASE[li] as usize) as u32, LEN_EXTRA[li] as u32);
            let di = DIST_BASE.iter().rposition(|&b| b as usize <= dist).unwrap();
            bits.code(di as u32, 5);
            bits.put((dist - DIST_BASE[di] as usize) as u32, DIST_EXTRA[di] as u32);
            for k in i..i + best {
                insert(k, &mut head, &mut prev);
            }
            i += best;
        } else {
            bits.sym(data[i] as u32);
            insert(i, &mut head, &mut prev);
            i += 1;
        }
    }
    bits.sym(256);
    let mut out = bits.finish();
    out.extend_from_slice(&adler32(data).to_be_bytes());
    out
}

/// XRGB8888 (B, G, R, X bytes) as an RGB PNG
fn png(w: usize, h: usize, xrgb: &[u8]) -> Vec<u8> {
    let mut raw = Vec::with_capacity(h * (w * 3 + 1));
    for row in xrgb.chunks_exact(w * 4).take(h) {
        raw.push(0); // filter: none
        for px in row.chunks_exact(4) {
            raw.extend_from_slice(&[px[2], px[1], px[0]]);
        }
    }
    let chunk = |out: &mut Vec<u8>, kind: &[u8], body: &[u8]| {
        out.extend_from_slice(&(body.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out.extend_from_slice(&crc32(&[kind, body]).to_be_bytes());
    };
    let mut ihdr = vec![];
    ihdr.extend_from_slice(&(w as u32).to_be_bytes());
    ihdr.extend_from_slice(&(h as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &zlib(&raw));
    chunk(&mut out, b"IEND", b"");
    out
}

/// Screenshot_<date>_<time>.png in local time
fn shot_name() -> String {
    let t = now_epoch() as i64;
    let mut tm: Tm = unsafe { std::mem::zeroed() };
    unsafe { localtime_r(&t, &mut tm) };
    format!(
        "Screenshot_{:04}-{:02}-{:02}_{:02}-{:02}-{:02}.png",
        tm.year + 1900, tm.mon + 1, tm.mday, tm.hour, tm.min, tm.sec
    )
}

/// Grab the panel now, save it in the background (written whole then renamed, so a folder
/// watcher never sees half a file), dip the backlight
fn screenshot() {
    let frame = match run_wait(&[FBGRAB], 5, &[]) {
        Some((_, f)) => f,
        None => {
            log("screenshot: fbgrab failed");
            return;
        }
    };
    if frame.len() < SHOT_W * SHOT_H * 4 {
        log(&format!("screenshot: short frame ({} bytes)", frame.len()));
        return;
    }
    thread::spawn(move || {
        let name = shot_name();
        let dir = titan_session::home().join(SHOT_DIR);
        let tmp = dir.join(format!(".{name}.tmp"));
        // the user's own file, in the user's own folder
        let owner = titan_session::user().map(|u| (u.uid, u.gid));
        let own = |p: &Path| owner.map_or(Ok(()), |(u, g)| std::os::unix::fs::chown(p, Some(u), Some(g)));
        let r = fs::create_dir_all(&dir)
            .and_then(|_| own(&dir))
            .and_then(|_| fs::write(&tmp, png(SHOT_W, SHOT_H, &frame)))
            .and_then(|_| own(&tmp))
            .and_then(|_| fs::rename(&tmp, dir.join(&name)));
        match r {
            Ok(()) => log(&format!("screenshot: {name}")),
            Err(e) => log(&format!("screenshot: {e}")),
        }
    });
    // the shutter: the backlight dips, then the saved level comes back
    if let Some(level) = fs::read_to_string(backlight()).ok().and_then(|s| s.trim().parse::<i32>().ok()) {
        if write(backlight(), &(level / 5).max(1).to_string()).is_ok() {
            sleep(Duration::from_millis(120));
        }
    }
    brightness();
}

// ---- the screen and the radios ----

/// The Wi-Fi driver's suspend mode, as Android sets it with the screen off: the firmware
/// gets the IP addresses (it answers ARP and neighbour solicitations itself and drops those
/// for other hosts), and multicast narrows to IPv6 router advertisements. Without it every
/// broadcast on the network wakes the SoC while asleep.
fn wifi_suspend_mode(on: bool) {
    if !exists("/sys/class/net/wlan0") {
        return;
    }
    if run_wait(&[WLAN_CMD, "SETSUSPENDMODE", if on { "1" } else { "0" }], 5, &[]).is_none() {
        log("wifi suspend mode: failed");
    }
}

/// systemd-timesyncd off while the screen is off. Every resume counts as a clock change, so
/// it sends an NTP query after each wake; the phone is back asleep before the reply arrives,
/// and the reply (a legitimate WoWLAN wake) wakes it again: a loop of ~0.7 s sleeps. The RTC
/// keeps time meanwhile; it syncs at screen-on.
fn time_sync(on: bool) {
    if run_wait(&["systemctl", if on { "start" } else { "stop" }, "systemd-timesyncd"], 10, &[]).is_none() {
        log("time sync: failed");
    }
}

/// The MT6370 boost's level while the screen is off
static BOOST_LEVEL: Mutex<Option<String>> = Mutex::new(None);

/// 6.12: the backlight boost off with the screen, back at its level
fn boost(on: bool) {
    if !exists(BOOST_612) {
        return;
    }
    let mut saved = BOOST_LEVEL.lock().unwrap();
    let r = if on {
        let r = saved.as_deref().map_or(Ok(()), |l| write(BOOST_612, l));
        *saved = None;
        r
    } else {
        fs::read_to_string(BOOST_612).and_then(|l| {
            let l = l.trim();
            if l != "0" {
                *saved = Some(l.to_string());
            }
            write(BOOST_612, "0")
        })
    };
    if let Err(e) = r {
        log(&format!("backlight boost {}: {e}", if on { "on" } else { "off" }));
    }
}

fn panel(on: bool) {
    let _ = if on { fs::remove_file(SCREEN_OFF_FLAG) } else { touch(SCREEN_OFF_FLAG) };
    let r = if !on_612() {
        write(FB_BLANK, if on { "0" } else { "4" })
    } else if !on {
        let r = write(BACKLIGHT_612, "0"); // on: brightness() below restores it
        boost(false);
        r
    } else {
        boost(true);
        Ok(())
    };
    if let Err(e) = r {
        log(&format!("panel {}: {e}", if on { "on" } else { "off" }));
    }
    if on {
        // light first: the panel stays black until the backlight is set, and a second press
        // during that gap turned the screen off again
        brightness();
        if exists("/sys/class/net/wlan0") {
            background(&[WLAN_CMD, "SETSUSPENDMODE", "0"], &[]);
        }
        background(&["systemctl", "start", "systemd-timesyncd"], &[]);
    } else {
        // these must be done before the SoC sleeps
        wifi_suspend_mode(true);
        time_sync(false);
    }
}

/// Re-apply the saved screen brightness (titan-brightness). On 4.14, 0 to the LED first:
/// the display driver caches the level and the PWM's enable bit and skips writes that match
/// its cache, so a restore of the same level left the panel dark.
fn brightness() {
    if !on_612() {
        let _ = write(BACKLIGHT_LED, "0");
    }
    run_wait(&["/usr/local/bin/titan-brightness", "apply"], 5, &[]);
}

/// The modem's reports while the screen is off, as MediaTek's radio layer does on Android
/// (libmtk-ril, setUnsolResponseFilterNetworkState / SignalStrength): registration reports
/// without the cell (CREG, CGREG, CEREG mode 2 -> 1, so a cell change on a train is no longer a
/// wake), no indicator events (+CIEV: CMER's <ind> 1 -> 0) and no emergency number lists
/// (+CEN1/+CEN2: AT+CEN=0). These settings are the modem's,
/// shared by every AT channel (a channel nobody set reads what ModemManager and titan-ims set),
/// so they go out on cmd2, which nobody holds. What was on comes back at screen on. On this
/// modem CGREG and CEREG are one setting (setting either sets both), so the log may list CEREG
/// under CGREG.
const REPORTS_PORT: &str = "/dev/radio/cmd2";

struct ModemReports {
    restore: Vec<String>, // the commands that put back what screen off changed
}

/// One AT command on a short-lived port, its lines until OK or ERROR (at most `secs`)
fn at_lines(port: &mut File, cmd: &str, secs: f64) -> Vec<String> {
    if port.write_all(format!("{cmd}\r").as_bytes()).is_err() {
        return vec![];
    }
    let end = Instant::now() + Duration::from_secs_f64(secs);
    let mut buf = String::new();
    while Instant::now() < end {
        let mut b = [0u8; 1024];
        match port.read(&mut b) {
            Ok(n) if n > 0 => buf += &String::from_utf8_lossy(&b[..n]),
            _ => sleep(Duration::from_millis(20)),
        }
        if buf.contains("OK\r\n") || buf.contains("ERROR") {
            break;
        }
    }
    buf.split(['\r', '\n']).map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect()
}

fn reports_port() -> Option<File> {
    if !service_active("titan-modem") {
        return None;
    }
    const O_NOCTTY: i32 = 0o400;
    const O_NONBLOCK: i32 = 0o4000;
    let mut f = OpenOptions::new().read(true).write(true)
        .custom_flags(O_NOCTTY | O_NONBLOCK).open(REPORTS_PORT).ok()?;
    at_lines(&mut f, "ATE0", 1.0);
    Some(f)
}

/// The first number after "+CEREG: " and the like
fn report_mode(lines: &[String], prefix: &str) -> Option<u32> {
    lines.iter().find_map(|l| l.strip_prefix(prefix)?.split(',').next()?.trim().parse().ok())
}

impl ModemReports {
    fn quiet() -> ModemReports {
        let mut restore = vec![];
        let Some(mut port) = reports_port() else { return ModemReports { restore } };
        for (set, prefix) in [("CREG", "+CREG: "), ("CGREG", "+CGREG: "), ("CEREG", "+CEREG: ")] {
            let r = at_lines(&mut port, &format!("AT+{set}?"), 2.0);
            if let Some(n) = report_mode(&r, prefix).filter(|&n| n >= 2) {
                // put back whatever the reply: a missed OK must not leave the reports down
                at_lines(&mut port, &format!("AT+{set}=1"), 2.0);
                restore.push(format!("AT+{set}={n}"));
            }
        }
        // +CMER: <mode>,<keyp>,<disp>,<ind>,<bfr>[,...]
        let r = at_lines(&mut port, "AT+CMER?", 2.0);
        if let Some(f) = r.iter().find_map(|l| l.strip_prefix("+CMER: ")) {
            let v: Vec<&str> = f.split(',').map(str::trim).collect();
            if v.len() >= 4 && v[3] != "0" {
                at_lines(&mut port, &format!("AT+CMER={},{},{},0", v[0], v[1], v[2]), 2.0);
                restore.push(format!("AT+CMER={},{},{},{}", v[0], v[1], v[2], v[3]));
            }
        }
        // +CEN1: <reporting>,<mcc>[,<mnc>]: the emergency numbers' reports (+CEN1/+CEN2), which
        // come with each new cell and woke the phone (2026-11-19: 70 at screen-off wakes in a
        // day). titan-ims reads the list itself (AT+CEN?) at each registration.
        let r = at_lines(&mut port, "AT+CEN?", 2.0);
        if let Some(n) = report_mode(&r, "+CEN1: ").filter(|&n| n != 0) {
            at_lines(&mut port, "AT+CEN=0", 2.0);
            restore.push(format!("AT+CEN={n}"));
        }
        log(&format!("modem reports quiet; back at screen on: {}", restore.join(" ")));
        ModemReports { restore }
    }

    /// In the background: the screen-on path must stay instant
    fn restore(self) {
        if self.restore.is_empty() {
            return;
        }
        thread::spawn(move || {
            if let Some(mut port) = reports_port() {
                for c in &self.restore {
                    at_lines(&mut port, c, 2.0);
                }
            }
        });
    }
}

/// The radios while the screen is off: on 6.12 their functions go off on the chip and only
/// what was on comes back; on 4.14 wlan0 goes down (TITAN_SLEEP_WIFI=off) or nothing changes.
/// Bluetooth stays on while a device is connected (headphones on pause, a speaker, a watch),
/// so it isn't dropped and its buttons still reach the phone; Wi-Fi goes off as before.
struct Radios {
    wifi: bool,
    bt: bool,
}

impl Radios {
    fn off(&mut self) {
        if on_612() && radios_off_in_sleep() {
            self.wifi = exists(&format!("/sys/class/net/{WIFI_IF}"));
            let bt_on = service_active("titan-bt");
            let keep_bt = bt_on && bt_connected();
            self.bt = bt_on && !keep_bt; // what goes off here comes back at screen on
            if self.bt && run_wait(&["systemctl", "stop", "titan-bt"], 20, &[]).is_none() {
                log("radios off: stopping titan-bt failed");
            }
            if self.wifi {
                if let Err(e) = write(WMT_WIFI, "0") {
                    log(&format!("radios off: {e}"));
                }
            }
            log(&format!(
                "radios off (wifi {}, bt {}){}",
                py_bool(self.wifi),
                py_bool(self.bt),
                if keep_bt { ": Bluetooth kept on, a device is connected" } else { "" }
            ));
        } else if wifi_off_in_sleep() && exists(&format!("/sys/class/net/{WIFI_IF}")) {
            run_wait(&["ip", "link", "set", WIFI_IF, "down"], 10, &[]);
        }
    }

    fn on(&self) {
        if on_612() && radios_off_in_sleep() {
            let mut cmds = vec![];
            if self.wifi {
                cmds.push("systemctl restart titan-wifi");
            }
            if self.bt {
                cmds.push("systemctl start titan-bt");
            }
            if !cmds.is_empty() {
                background(&["sh", "-c", &cmds.join("; ")], &[]);
            }
        } else if wifi_off_in_sleep() && exists(&format!("/sys/class/net/{WIFI_IF}")) {
            run_wait(&["ip", "link", "set", WIFI_IF, "up"], 10, &[]);
        }
    }
}

/// Is a Bluetooth device connected (BlueZ: `bluetoothctl devices Connected`, "Device ADDR NAME"
/// lines)? If BlueZ can't be asked, a Bluetooth audio sink in PipeWire counts.
fn bt_connected() -> bool {
    match run_wait(&["bluetoothctl", "devices", "Connected"], 4, &[]) {
        Some((0, out)) => String::from_utf8_lossy(&out).lines().any(|l| l.starts_with("Device ")),
        _ => run_wait(&["pactl", "list", "short", "sinks"], 3, &[IN_SESSION])
            .is_some_and(|(c, o)| c == 0 && String::from_utf8_lossy(&o).contains(BT_SINK_PREFIX)),
    }
}

/// True/False, as the log has always said it
fn py_bool(b: bool) -> &'static str {
    if b { "True" } else { "False" }
}

// ---- locking, the power menu, sleeping ----

fn session_up() -> bool {
    titan_session::runtime_dir().join(WAYLAND_DISPLAY).exists()
}

/// Ask Weston to lock and wait until its lock screen is up, so that's what the panel shows
/// when it comes back on
fn lock_session() {
    if exists(LOCKED_FLAG) || !session_up() {
        return;
    }
    if let Err(e) = touch(LOCK_REQUEST) {
        log(&format!("lock: {e}"));
        return;
    }
    let deadline = Instant::now() + LOCK_WAIT;
    while !exists(LOCKED_FLAG) {
        if Instant::now() > deadline {
            log(&format!("lock: no lock screen after {:.1} s", LOCK_WAIT.as_secs_f64()));
            return;
        }
        sleep(Duration::from_millis(20));
    }
    sleep(LOCK_SETTLE);
}

/// The key held while the screen is on: the power menu, unless locked
fn power_menu() {
    if exists(LOCKED_FLAG) {
        log("power key held on the lock screen: ignored");
        return;
    }
    if !session_up() {
        log("power key held: no Weston session");
        return;
    }
    log("power key held: power menu");
    background(&[VIBRATE, "click"], &[]);
    if let Err(e) = touch(POWER_MENU_REQUEST) {
        log(&format!("power menu: {e}"));
        return;
    }
    thread::spawn(|| {
        sleep(POWER_MENU_WAIT);
        if fs::remove_file(POWER_MENU_REQUEST).is_err() {
            return; // taken
        }
        // the shell didn't take it: the app
        log(&format!("power menu: no shell menu, starting {POWER_MENU}"));
        background(
            &[POWER_MENU],
            &[IN_SESSION],
        );
    });
}

/// A charger or computer on the USB port: any online USB or mains supply (4.14 names them
/// "usb" and "ac" and refuses suspend then; 6.12 names them after the drivers and suspends,
/// which drops the USB shell)
fn plugged() -> bool {
    let base = "/sys/class/power_supply";
    let Ok(dir) = fs::read_dir(base) else { return false };
    dir.filter_map(|e| e.ok()).any(|e| {
        let p = e.path();
        let kind = fs::read_to_string(p.join("type")).unwrap_or_default();
        matches!(kind.trim(), "USB" | "Mains") && fs::read_to_string(p.join("online")).is_ok_and(|s| s.trim() == "1")
    })
}

/// Is any sound playing? A PipeWire sink is RUNNING while a stream feeds it: the speaker,
/// wired headphones and a Bluetooth headset alike (`pactl list short sinks`, the state column). A
/// paused or finished stream leaves its sink IDLE, then SUSPENDED. If PipeWire can't be
/// asked, the speaker's PCM itself (not "closed") counts, as it always did.
fn audio_playing() -> bool {
    match run_wait(&["pactl", "list", "short", "sinks"], 3, &[IN_SESSION]) {
        Some((0, out)) => String::from_utf8_lossy(&out).lines().any(|l| l.split('\t').any(|f| f == "RUNNING")),
        _ => fs::read_to_string(speaker_pcm()).map_or(false, |s| s.contains("RUNNING")),
    }
}

/// The big cluster (the CPUs with the highest cpu_capacity, the A73s) off line, or every
/// present CPU back on line.
/// With the screen off, music needs little (decoding, PipeWire, the Bluetooth codec): the
/// A53s carry it and the empty A73 cluster is powered down (mtk-mcdi). Returns how many
/// changed state.
fn big_cores(online: bool) -> usize {
    let set = |n: usize, v: &str| -> bool {
        let path = format!("/sys/devices/system/cpu/cpu{n}/online");
        fs::read_to_string(&path).map_or(false, |cur| cur.trim() != v) && fs::write(&path, v).is_ok()
    };
    if online {
        // every present CPU back: an offline CPU has no cpu_capacity, so it can't be told
        // from a little one then (the first version looked and brought none back)
        let present = fs::read_to_string("/sys/devices/system/cpu/present").unwrap_or_default();
        return cpu_list(present.trim()).into_iter().filter(|&n| set(n, "1")).count();
    }
    let caps: Vec<(usize, u32)> = (0..16)
        .filter_map(|n| {
            let c = fs::read_to_string(format!("/sys/devices/system/cpu/cpu{n}/cpu_capacity")).ok()?;
            Some((n, c.trim().parse().ok()?))
        })
        .collect();
    let max = caps.iter().map(|c| c.1).max().unwrap_or(0);
    if caps.iter().all(|c| c.1 == max) {
        return 0; // one kind of core on line: nothing to take off
    }
    caps.iter().filter(|c| c.1 == max).filter(|&&(n, _)| set(n, "0")).count()
}

/// "0-3,5,7-8" -> [0, 1, 2, 3, 5, 7, 8]
fn cpu_list(s: &str) -> Vec<usize> {
    s.split(',')
        .filter_map(|r| {
            let (a, b) = r.split_once('-').unwrap_or((r, r));
            Some(a.trim().parse::<usize>().ok()?..=b.trim().parse::<usize>().ok()?)
        })
        .flatten()
        .collect()
}

#[cfg(test)]
#[test]
fn report_modes() {
    let r = vec!["+CEREG: 2,1,\"0000\",\"00000000\",7".to_string(), "OK".to_string()];
    assert_eq!(report_mode(&r, "+CEREG: "), Some(2));
    assert_eq!(report_mode(&["+CREG: 1,1".to_string()], "+CREG: "), Some(1));
    assert_eq!(report_mode(&["OK".to_string()], "+CGREG: "), None);
}

#[cfg(test)]
#[test]
fn batch_unit_files() {
    let u = parse_batch_units("# a chat client\nchatd.service pause\n\nsync.service  # no pause\n");
    assert_eq!(u, vec![("chatd.service".to_string(), true), ("sync.service".to_string(), false)]);
    assert!(parse_batch_units("# nothing\n").is_empty());
}

#[cfg(test)]
#[test]
fn cpu_lists() {
    assert_eq!(cpu_list("0-7"), (0..8).collect::<Vec<_>>());
    assert_eq!(cpu_list("0-3,5,7-8"), vec![0, 1, 2, 3, 5, 7, 8]);
    assert_eq!(cpu_list(""), Vec::<usize>::new());
}

/// The names of the userspace wakelocks held now
fn wake_locks() -> Vec<String> {
    fs::read_to_string(WAKE_LOCKS).map(|s| s.split_whitespace().map(String::from).collect()).unwrap_or_default()
}

/// Whether the last wake came through the PMIC (power key, RTC alarm, charger) or the keypad:
/// the IRQ the kernel recorded as the wake (none recorded: the SPM's own sources, the modem)
fn woken_by_key_irq() -> bool {
    let Some(irq) = fs::read_to_string(WAKEUP_IRQ).ok().and_then(|s| s.trim().parse::<u32>().ok()) else { return false };
    let actions = fs::read_to_string(format!("/sys/kernel/irq/{irq}/actions")).unwrap_or_default();
    actions.contains("mt6358") || actions.contains("kpd") || actions.contains("keys")
}

/// (unit, pauses): the batched apps' units, from BATCH_DIR's files (read once)
fn batch_units() -> &'static [(String, bool)] {
    static UNITS: std::sync::OnceLock<Vec<(String, bool)>> = std::sync::OnceLock::new();
    UNITS.get_or_init(|| {
        let mut files: Vec<_> = fs::read_dir(BATCH_DIR)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "conf"))
            .collect();
        files.sort();
        files.iter().filter_map(|f| fs::read_to_string(f).ok()).flat_map(|s| parse_batch_units(&s)).collect()
    })
}

/// A BATCH_DIR file: "UNIT" or "UNIT pause" a line, # comments
fn parse_batch_units(text: &str) -> Vec<(String, bool)> {
    text.lines()
        .filter_map(|l| {
            let mut w = l.split('#').next().unwrap_or("").split_whitespace();
            let unit = w.next()?.to_string();
            Some((unit, w.any(|x| x == "pause")))
        })
        .collect()
}

/// The batched apps' freezer state and the time of their next turn (epoch seconds, 0: none)
struct Batch {
    frozen: bool,
    next: f64,
}

impl Batch {
    fn set(&mut self, freeze: bool) {
        if self.frozen == freeze {
            return;
        }
        let signal = |sig: &str| {
            for (u, _) in batch_units().iter().filter(|(_, pause)| *pause) {
                if service_active(u) {
                    let _ = run_wait(&["systemctl", "kill", "--kill-whom=main", "-s", sig, u], 5, &[]);
                }
            }
        };
        if freeze {
            signal("SIGUSR1");
            std::thread::sleep(Duration::from_secs_f64(PAUSE_CLOSE_S));
        }
        for (u, _) in batch_units() {
            if service_active(u) && run_wait(&["systemctl", if freeze { "freeze" } else { "thaw" }, u], 10, &[]).is_none_or(|(c, _)| c != 0) {
                log(&format!("{} {u} failed", if freeze { "freeze" } else { "thaw" }));
            }
        }
        if !freeze {
            signal("SIGUSR2");
        }
        self.frozen = freeze;
    }

    /// Thaw whatever a crashed or restarted titan-powerkey left frozen
    fn thaw_all() {
        for (u, _) in batch_units() {
            let _ = run_wait(&["systemctl", "thaw", u], 10, &[]);
        }
        for (u, _) in batch_units().iter().filter(|(_, pause)| *pause) {
            if service_active(u) {
                let _ = run_wait(&["systemctl", "kill", "--kill-whom=main", "-s", "SIGUSR2", u], 5, &[]);
            }
        }
    }
}

/// Bytes moved on all network interfaces but the loopback (/proc/net/dev: received + sent)
fn net_bytes() -> u64 {
    let Ok(s) = fs::read_to_string("/proc/net/dev") else { return 0 };
    s.lines()
        .skip(2)
        .filter_map(|l| l.split_once(':'))
        .filter(|(name, _)| name.trim() != "lo")
        .map(|(_, v)| {
            let f: Vec<u64> = v.split_whitespace().filter_map(|x| x.parse().ok()).collect();
            f.first().copied().unwrap_or(0) + f.get(8).copied().unwrap_or(0)
        })
        .sum()
}

/// The batched apps' turn, thawed: until the network has been quiet for TURN_QUIET_S (at least
/// TURN_MIN_S in), at most BATCH_TURN_S; true when a key press ended it
fn batch_turn(key: &mut PowerKey) -> bool {
    let start = Instant::now();
    let (mut bytes, mut active) = (net_bytes(), Instant::now());
    loop {
        if key.wait_press(Some(1.0)) || key.pressed_at.is_some() {
            return true;
        }
        let b = net_bytes();
        if b != bytes {
            bytes = b;
            active = Instant::now();
        }
        let t = start.elapsed().as_secs_f64();
        if t >= BATCH_TURN_S || (t >= TURN_MIN_S && active.elapsed().as_secs_f64() >= TURN_QUIET_S) {
            log(&format!("turn: {t:.0} s"));
            return false;
        }
    }
}

/// The alarm a service asked for (titan-ims, to renew its registration) or the batched apps'
/// next turn, whichever is first
fn set_wake_alarm(batch_at: Option<i64>) {
    let asked = fs::read_to_string(WAKE_AT).ok().and_then(|s| s.trim().parse::<i64>().ok());
    let Some(at) = [asked, batch_at].into_iter().flatten().min() else { return };
    let now = now_epoch() as i64;
    let when = if at > now + 5 { at } else { now + 30 }; // overdue: not a wake loop
    if let Err(e) = write(RTC_ALARM, "0").and_then(|_| write(RTC_ALARM, &when.to_string())) {
        log(&format!("wake alarm: {e}"));
    }
}

/// True after a real suspend/resume cycle, false if the kernel refused
fn suspend(batch_at: Option<i64>) -> bool {
    set_wake_alarm(batch_at);
    unsafe { sync() };
    match write("/sys/power/state", "mem") {
        Ok(()) => true,
        Err(e) => {
            if !matches!(e.raw_os_error(), Some(EBUSY) | Some(EAGAIN)) {
                log(&format!("suspend: {e}"));
            }
            false
        }
    }
}

/// The compositor's FIFO, opened read-write so it never reads EOF. A FIFO already at the path is
/// opened as it is: deleting it (as this did until 2026-11-17) left whoever was reading it on a
/// FIFO nobody can open any more, and the writers' requests (the idle screen off, the screen on
/// for a call or an alarm) were lost. Anything else there (a regular file an `echo off >` made
/// while the FIFO was missing) is replaced.
fn open_ctl() -> Option<File> {
    use std::os::unix::fs::FileTypeExt;
    if fs::symlink_metadata(CTL_FIFO).is_ok_and(|m| !m.file_type().is_fifo()) {
        let _ = fs::remove_file(CTL_FIFO);
    }
    let c = CString::new(CTL_FIFO).unwrap();
    if unsafe { mkfifo(c.as_ptr(), 0o600) } != 0 {
        let e = std::io::Error::last_os_error();
        if e.raw_os_error() != Some(EEXIST) {
            log(&format!("{CTL_FIFO}: {e}"));
            return None;
        }
    }
    // the shell, the power menu and the clock write to it from the session (the titan group)
    let _ = titan_session::share(CTL_FIFO, 0o660, 0o600);
    open_nonblock(CTL_FIFO, true).map_err(|e| log(&format!("{CTL_FIFO}: {e}"))).ok()
}

/// Is our FIFO no longer the one at the path (deleted, replaced, never opened)?
fn ctl_stale(ctl: Option<&File>) -> bool {
    use std::os::unix::fs::MetadataExt;
    let (Some(f), Ok(at)) = (ctl, fs::metadata(CTL_FIFO)) else { return true };
    f.metadata().map_or(true, |m| m.ino() != at.ino() || m.dev() != at.dev())
}

/// How often the FIFO is checked against the path while waiting for the keys
const CTL_CHECK: Duration = Duration::from_secs(10);

/// One titan-powerkey at a time: a second one took over the FIFO (above) and would take the keys.
/// The lock is held for the life of the process (the file is never closed).
const LOCK_FILE: &str = "/run/titan-powerkey.lock";

fn single_instance() {
    let f = match OpenOptions::new().create(true).write(true).truncate(false).open(LOCK_FILE) {
        Ok(f) => f,
        Err(e) => {
            log(&format!("{LOCK_FILE}: {e}"));
            return;
        }
    };
    if unsafe { flock(f.as_raw_fd(), LOCK_EX | LOCK_NB) } != 0 {
        eprintln!("titan-powerkey: already running ({LOCK_FILE} is locked)");
        exit(1);
    }
    std::mem::forget(f);
}

/// Is a FIFO message one of these? ("on" doesn't count inside "off")
fn ctl_says(msg: &str, what: &str) -> bool {
    if what == "on" { msg.replace("off", "").contains("on") } else { msg.contains(what) }
}

// ---- the keys ----

struct PowerKey {
    key: File,
    ctl: Option<File>,
    others: Vec<File>, // other devices with volume keys (headset buttons); volume only
    kbd: Vec<File>,    // the QWERTY keyboard(s): grabbed while the screen is off so they can't wake it
    screen_on: bool,   // "off" requests count only while on
    pressed_at: Option<Instant>,
    hold_menu: bool,   // the power menu once the key is held HOLD_MENU
    volume_on: bool,   // the volume keys step the volume
    power_world: Option<String>, // the power press began as the shown world's (its socket)
    vol_world: Vec<(u16, String)>, // volume keys down that went to the world, and where
    volume: Volume,
    tones: Tones,
    // the screenshot chord: red key + volume up
    red_down: bool,
    red_world: Option<String>, // the red press began as the shown world's (its socket)
    volup_down: bool,
    last_up: Option<(Instant, i32)>, // (when, level before) of the last up step
}

impl PowerKey {
    fn read_events(f: &mut File) -> Vec<(u16, u16, i32)> {
        let mut buf = [0u8; EVENT_SIZE * 64];
        match f.read(&mut buf) {
            Ok(n) => events(&buf[..n]).collect(),
            Err(_) => vec![],
        }
    }

    fn drain(&mut self) {
        let mut buf = [0u8; EVENT_SIZE * 64];
        for f in std::iter::once(&mut self.key).chain(self.others.iter_mut()).chain(self.kbd.iter_mut()) {
            while matches!(f.read(&mut buf), Ok(n) if n > 0) {}
        }
        self.pressed_at = None;
    }

    fn volume_event(&mut self, code: u16, value: i32) {
        // the shown world's, its press and release (the guest repeats a held key itself); the
        // screenshot chord stays the phone's
        if let Some(i) = self.vol_world.iter().position(|(c, _)| *c == code) {
            if value == 0 {
                let (_, sock) = self.vol_world.remove(i);
                to_world(sock, vec![if code == KEY_VOLUMEUP { "KEY volume-up up" } else { "KEY volume-down up" }], None);
            }
            return;
        }
        if value == 1 && !self.red_down {
            let call = in_call(&fs::read_to_string(LOCKINFO).unwrap_or_default());
            if let Some(sock) = world_takes(shown_world().as_ref(), "volume", self.screen_on, exists(LOCKED_FLAG), call) {
                to_world(sock.clone(), vec![if code == KEY_VOLUMEUP { "KEY volume-up down" } else { "KEY volume-down down" }], None);
                self.vol_world.push((code, sock));
                return;
            }
        }
        if code == KEY_VOLUMEUP {
            self.volup_down = value != 0;
            if self.red_down {
                // the chord: no volume change, and the red key is let go in the world
                if let Some(sock) = self.red_world.take() {
                    to_world(sock, vec!["KEY red up"], None);
                }
                if value == 1 && self.screen_on {
                    screenshot();
                }
                return;
            }
        }
        if matches!(value, 1 | 2) && call_volume(code == KEY_VOLUMEUP) {
            return; // the earpiece, in a call
        }
        if self.volume_on && matches!(value, 1 | 2) && !keys_grabbed() {
            // press, autorepeat
            if let Some((sink, pct, muted)) = bluetooth_output() {
                // sound goes to Bluetooth: its volume, no tone (it would play in the ears)
                bluetooth_step(&sink, pct, muted, code == KEY_VOLUMEUP);
                return;
            }
            let before = self.volume.level;
            let up = code == KEY_VOLUMEUP;
            if self.volume.step(up) {
                if self.screen_on && self.volume.level > 0 {
                    // muted: nothing to hear
                    self.tones.play(if up { "vol-up" } else { "vol-down" });
                }
                if up {
                    self.last_up = Some((Instant::now(), before));
                }
            }
        }
    }

    fn red_event(&mut self, value: i32) {
        self.red_down = value != 0;
        // a world that takes the red key gets its press and release (for a guest key that acts
        // while held); volume up joining it lets it go (volume_event)
        if value == 0 {
            if let Some(sock) = self.red_world.take() {
                to_world(sock, vec!["KEY red up"], None);
            }
            return;
        }
        if value == 1 && !self.volup_down {
            self.red_world = world_takes(shown_world().as_ref(), "red", self.screen_on, exists(LOCKED_FLAG), false);
            if let Some(sock) = &self.red_world {
                to_world(sock.clone(), vec!["KEY red down"], None);
            }
        }
        if value != 1 || !self.volup_down || !self.screen_on {
            return;
        }
        // volume up came first: undo the step it just made, then shoot
        if let Some((when, before)) = self.last_up {
            if self.volume_on && when.elapsed() < Duration::from_secs(2) {
                self.volume.set(before);
            }
        }
        self.last_up = None;
        screenshot();
    }

    /// Wait for a short press (on release); false on timeout. A key held HOLD_MENU (with
    /// hold_menu set) opens the power menu and its release is ignored.
    fn wait_press(&mut self, timeout: Option<f64>) -> bool {
        let deadline = timeout.map(|t| Instant::now() + Duration::from_secs_f64(t));
        loop {
            if ctl_stale(self.ctl.as_ref()) {
                log(&format!("{CTL_FIFO}: not the FIFO at the path any more, opening it again"));
                self.ctl = open_ctl();
            }
            let now = Instant::now();
            let mut left = deadline.map(|d| d.saturating_duration_since(now));
            let mut hold = None;
            if let (true, Some(p)) = (self.hold_menu, self.pressed_at) {
                let h = (p + HOLD_MENU).saturating_duration_since(now);
                hold = Some(h);
                left = Some(left.map_or(h, |l| l.min(h)));
            }
            // wake now and then to check the FIFO (an empty return just loops)
            let left = Some(left.map_or(CTL_CHECK, |l| l.min(CTL_CHECK)));
            let key_fd = self.key.as_raw_fd();
            let ctl_fd = self.ctl.as_ref().map(|f| f.as_raw_fd());
            let mut fds = vec![key_fd];
            fds.extend(self.others.iter().map(|f| f.as_raw_fd()));
            fds.extend(ctl_fd);
            let ready = wait_fds(&fds, left);
            if ready.is_empty() {
                if let (Some(_), Some(p)) = (hold, self.pressed_at) {
                    if Instant::now() >= p + HOLD_MENU {
                        self.pressed_at = None; // the release does nothing
                        power_menu();
                        continue;
                    }
                }
                if deadline.is_some_and(|d| Instant::now() >= d) {
                    return false;
                }
                continue;
            }
            if ctl_fd.is_some_and(|fd| ready.contains(&fd)) {
                let mut b = [0u8; 256];
                let n = self.ctl.as_mut().unwrap().read(&mut b).unwrap_or(0);
                let msg = String::from_utf8_lossy(&b[..n]).into_owned();
                if ctl_says(&msg, "off") && self.screen_on {
                    log("idle: screen off");
                    return true; // as a press would
                }
                if ctl_says(&msg, "on") && !self.screen_on {
                    log("screen on for a call");
                    return true; // as a press would
                }
            }
            for i in 0..self.others.len() {
                if !ready.contains(&self.others[i].as_raw_fd()) {
                    continue;
                }
                for (typ, code, value) in Self::read_events(&mut self.others[i]) {
                    if typ == EV_KEY && (code == KEY_VOLUMEUP || code == KEY_VOLUMEDOWN) {
                        self.volume_event(code, value);
                    } else if typ == EV_KEY && code == KEY_RED {
                        // on 6.12 the red key is the keypad's (mt6779-keypad), with the
                        // volume keys, not the power key's device
                        self.red_event(value);
                    }
                }
            }
            if !ready.contains(&key_fd) {
                continue;
            }
            for (typ, code, value) in Self::read_events(&mut self.key) {
                if typ != EV_KEY {
                    continue;
                }
                match code {
                    KEY_VOLUMEUP | KEY_VOLUMEDOWN => self.volume_event(code, value),
                    KEY_RED => self.red_event(value),
                    KEY_POWER if value == 1 => {
                        self.pressed_at = Some(Instant::now());
                        self.power_world = world_takes(shown_world().as_ref(), "power", self.screen_on, exists(LOCKED_FLAG), false);
                    }
                    KEY_POWER if value == 0 => {
                        let world = self.power_world.take();
                        if let Some(p) = self.pressed_at.take() {
                            match power_release(p.elapsed(), world.is_some()) {
                                Release::Guest => {
                                    log("power: the world's");
                                    to_world(world.unwrap(), vec!["KEY power down", "KEY power up"], Some(GUEST_TAP));
                                }
                                Release::Phone => return true,
                                Release::Nothing => {}
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

fn main() {
    // a check of the screenshot encoder: titan-powerkey png RAW OUT (720x720 XRGB, as fbgrab)
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let [cmd, raw, out] = &args[..] {
        if cmd == "png" {
            let frame = fs::read(raw).unwrap_or_else(|e| {
                eprintln!("{raw}: {e}");
                exit(1)
            });
            fs::write(out, png(SHOT_W, SHOT_H, &frame)).unwrap_or_else(|e| eprintln!("{out}: {e}"));
            return;
        }
    }
    single_instance();
    let Some((path, name)) = find_power_key() else {
        eprintln!("titan-powerkey: no input device with KEY_POWER");
        exit(1);
    };
    unsafe { openlog(c"titan-powerkey".as_ptr(), 0, 8 /* LOG_USER */) };
    log(&format!("power key: {path} ({name})"));
    let volume = Volume::new();
    brightness();
    time_sync(true); // in case a restart left it stopped (screen off)
    let mut others = vec![];
    for (p, _) in key_devices(KEY_VOLUMEUP).into_iter().filter(|(p, _)| *p != path) {
        log(&format!("volume keys also from {p}"));
        match open_nonblock(&p, false) {
            Ok(f) => others.push(f),
            Err(e) => log(&format!("volume keys: {p}: {e}")),
        }
    }
    // the QWERTY keyboard(s): any device with the space bar, except the power key's
    let mut kbd = vec![];
    for (p, n) in key_devices(KEY_SPACE).into_iter().filter(|(p, _)| *p != path) {
        match open_nonblock(&p, false) {
            Ok(f) => {
                log(&format!("keyboard (muted while off): {p} ({n})"));
                kbd.push(f);
            }
            Err(e) => log(&format!("keyboard {p}: {e}")),
        }
    }
    let key = open_nonblock(&path, false).unwrap_or_else(|e| {
        log(&format!("{path}: {e}"));
        exit(1)
    });
    let mut key = PowerKey {
        key,
        ctl: open_ctl(),
        others,
        kbd,
        screen_on: true,
        pressed_at: None,
        hold_menu: false,
        volume_on: false,
        power_world: None,
        vol_world: Vec::new(),
        volume,
        tones: Tones { proc: None },
        red_down: false,
        red_world: None,
        volup_down: false,
        last_up: None,
    };
    let mut radios = Radios { wifi: false, bt: false };
    Batch::thaw_all();
    let mut batch = Batch { frozen: false, next: 0.0 };
    loop {
        key.volume_on = true; // screen on: volume keys work
        key.screen_on = true;
        key.hold_menu = true;
        key.wait_press(None);
        key.hold_menu = false;
        key.volume_on = false;
        key.screen_on = false;
        if call_ringing() {
            match touch(CALL_DECLINE) {
                Ok(()) => log("short press: declining the ringing call"),
                Err(e) => log(&format!("decline: {e}")),
            }
            continue;
        }
        lock_session();
        log("screen off, suspending");
        panel(false);
        let reports = ModemReports::quiet();
        for f in &key.kbd {
            set_grab(f, true); // the keyboard can't relight the panel while off
        }
        let mut radios_down = false;
        let mut playing_logged = false;
        let mut held_before: Vec<String> = vec![];
        batch.next = now_epoch() + BATCH_EVERY_S;
        loop {
            // plugged in: don't even try (each refused attempt froze every process,
            // suspended every device and dropped the Wi-Fi connection); look again every
            // RETRY_S
            if plugged() {
                batch.set(false); // awake anyway
                if key.wait_press(Some(RETRY_S)) {
                    break;
                }
                continue;
            }
            // sound playing (the speaker, headphones or Bluetooth): stay awake with the
            // radios as they are, so the music and a Bluetooth headset keep going; look
            // again every AUDIO_RETRY_S. The radios go off and the phone sleeps once it stops
            if audio_playing() {
                if !playing_logged {
                    let n = big_cores(false);
                    log(&format!("not suspending: audio playing ({n} big cores off)"));
                    playing_logged = true;
                }
                batch.set(false);
                if key.wait_press(Some(AUDIO_RETRY_S)) {
                    break;
                }
                continue;
            }
            if playing_logged {
                log("audio stopped");
                playing_logged = false;
            }
            if !radios_down {
                radios.off();
                radios_down = true;
            }
            let held = wake_locks();
            if !held.is_empty() {
                if held != held_before {
                    log(&format!("not suspending: wakelock {}", held.join(" ")));
                }
                held_before = held;
                if key.wait_press(Some(WAKELOCK_RETRY_S)) {
                    break;
                }
                continue;
            }
            batch.set(true);
            let t0 = now_epoch();
            if suspend(Some(batch.next as i64)) {
                log(&format!("slept {:.1} s", now_epoch() - t0));
                if now_epoch() >= batch.next - 5.0 {
                    // the batched apps' turn; a key press during it ends it
                    batch.set(false);
                    let pressed = batch_turn(&mut key);
                    batch.next = now_epoch() + BATCH_EVERY_S;
                    if pressed {
                        key.drain();
                        break;
                    }
                    continue; // frozen again before the next suspend
                }
                // woke up: was it the power key?
                let window = if woken_by_key_irq() { WAKE_WINDOW_S } else { OTHER_WAKE_WINDOW_S };
                if key.wait_press(Some(window)) || key.pressed_at.is_some() {
                    key.drain();
                    break;
                }
                log("woken by something else, back to sleep");
                continue;
            }
            // suspend refused (USB connected, ...): screen stays off
            if key.wait_press(Some(RETRY_S)) {
                break;
            }
        }
        for f in &key.kbd {
            set_grab(f, false);
        }
        batch.set(false);
        key.drain(); // discard anything typed while off
        if radios_down {
            radios.on();
        }
        big_cores(true); // back for the screen, after music played with it off
        reports.restore();
        panel(true);
        brightness(); // the display driver may restore its own level
        key.volume.reload(); // the amp may have lost power while asleep
        key.volume.apply();
        log("screen on");
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn world_keys() {
        let w = parse_world("name=handheld\nkeys=power,volume\ncontrol=/run/user/1000/titan-handheld-keys.sock\n").unwrap();
        assert_eq!(w.keys, ["power", "volume"]);
        let wr = parse_world("name=handheld\nkeys=power,volume,red\ncontrol=/run/x.sock\n").unwrap();
        assert_eq!(world_takes(Some(&wr), "red", true, false, false).as_deref(), Some("/run/x.sock"));
        assert_eq!(world_takes(Some(&wr), "red", true, true, false), None); // locked
        let sock = Some("/run/user/1000/titan-handheld-keys.sock".to_string());
        // shown, screen on, unlocked: the guest's
        assert_eq!(world_takes(Some(&w), "power", true, false, false), sock);
        assert_eq!(world_takes(Some(&w), "volume", true, false, false), sock);
        assert_eq!(world_takes(Some(&w), "red", true, false, false), None); // not in its keys
        // in a call the volume keys stay the phone's; power is still the guest's
        assert_eq!(world_takes(Some(&w), "volume", true, false, true), None);
        assert_eq!(world_takes(Some(&w), "power", true, false, true), sock);
        // the screen off or locked: the phone's
        assert_eq!(world_takes(Some(&w), "power", false, false, false), None);
        assert_eq!(world_takes(Some(&w), "volume", true, true, false), None);
        // no world, or one that takes nothing (Android)
        assert_eq!(world_takes(None, "power", true, false, false), None);
        let a = parse_world("name=android\nkeys=\ncontrol=\n").unwrap();
        assert_eq!(world_takes(Some(&a), "power", true, false, false), None);
        let v = parse_world("name=x\nkeys=volume\ncontrol=/s\n").unwrap();
        assert_eq!(world_takes(Some(&v), "power", true, false, false), None);
        assert_eq!(parse_world("keys=power\n"), None);
    }

    #[test]
    fn calls_from_lockinfo() {
        assert!(!in_call("call=none\ntexts=0\nunread=0\n"));
        assert!(in_call("call=ringing\ntexts=0\nunread=0\ncaller=+1 555 0100\n"));
        assert!(in_call("call=active\ntexts=0\n"));
        assert!(!in_call(""));
    }

    #[test]
    fn power_press_and_hold() {
        let ms = Duration::from_millis;
        // a world's: a short press is the guest's; held 1.5 s it's the phone's (screen off)
        assert_eq!(power_release(ms(200), true), Release::Guest);
        assert_eq!(power_release(ms(1499), true), Release::Guest);
        assert_eq!(power_release(ms(1500), true), Release::Phone);
        assert_eq!(power_release(ms(2800), true), Release::Phone);
        // the phone's, as ever: short, screen off; longer, nothing (3 s is the power menu's)
        assert_eq!(power_release(ms(200), false), Release::Phone);
        assert_eq!(power_release(ms(2000), false), Release::Nothing);
    }

    use super::*;

    #[test]
    fn amp_curve() {
        assert_eq!(amp_value(0), 0);
        assert_eq!(amp_value(224), 224);
        assert_eq!(amp_value(160), 200);
        assert_eq!(amp_value(8), 143);
        assert_eq!(amp_value(4), 142); // 141.5: to even, as Python
        assert_eq!(amp_value(12), 144); // 144.5
    }

    #[test]
    fn bluetooth_steps() {
        let line = "Volume: front-left: 16384 /  25% / -36.12 dB,   front-right: 20000 /  31% / -30.6 dB\n";
        assert_eq!(sink_percent(line), Some(31.0));
        assert_eq!(sink_percent("nothing"), None);
        assert_eq!(bluetooth_step_value(25.0, true), 31.25);
        assert_eq!(bluetooth_step_value(31.0, true), 37.5); // pactl's rounded 31 is 31.25
        assert_eq!(bluetooth_step_value(25.0, false), 18.75);
        assert_eq!(bluetooth_step_value(100.0, true), 100.0);
        assert_eq!(bluetooth_step_value(3.0, false), 0.0);
    }

    #[test]
    fn key_bitmap() {
        // KEY_POWER (116) is word 1 bit 52; words are listed most significant first
        assert!(has_key("10000000000000 0", 116));
        assert!(!has_key("10000000000000 0", 115));
        assert!(has_key("400000000000000 0 0 0", 250)); // 250 = 3*64 + 58
        assert!(!has_key("", 116));
    }

    #[test]
    fn input_events() {
        let mut e = vec![0u8; 48];
        e[16..18].copy_from_slice(&1u16.to_ne_bytes());
        e[18..20].copy_from_slice(&116u16.to_ne_bytes());
        e[20..24].copy_from_slice(&1i32.to_ne_bytes());
        let v: Vec<_> = events(&e).collect();
        assert_eq!(v, vec![(1, 116, 1), (0, 0, 0)]);
    }

    #[test]
    fn messages() {
        assert!(ctl_says("off\n", "off"));
        assert!(!ctl_says("off\n", "on"));
        assert!(ctl_says("on\n", "on"));
        let l = r#"{"ev": "volume", "handled": true, "device": "earpiece", "db": -4}"#;
        assert_eq!(json_value(l, "ev"), Some("\"volume\""));
        assert_eq!(json_value(l, "handled"), Some("true"));
        assert_eq!(json_value(l, "db"), Some("-4"));
        assert_eq!(json_value(r#"{"ev": "volume", "handled": false}"#, "handled"), Some("false"));
    }

    #[test]
    fn checksums() {
        assert_eq!(crc32(&[b"IEND"]), 0xae42_6082);
        assert_eq!(adler32(b"Wikipedia"), 0x11e6_0398);
        let z = zlib(b"");
        assert_eq!(&z[..2], &[0x78, 0x01]);
        assert_eq!((0x78u32 * 256 + 0x01) % 31, 0);
    }
}
