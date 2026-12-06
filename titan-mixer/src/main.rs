//! titan-mixer: the Sound app for the Titan Pocket (GTK 4, titan-ui), the Rust port of the Python
//! app of the same name.
//!
//! One row per app that is playing sound (a PipeWire playback stream), with a volume slider and
//! a mute button, plus an "All apps" row for the loudspeaker sink. Rows come and go live as apps
//! start and stop sound.
//!
//! Talks to PipeWire through its PulseAudio interface with pactl: `pactl subscribe` for change
//! events, `pactl -f json list` to read, `pactl set-*` to change. WirePlumber remembers each
//! app's volume and mute by app name, so a setting sticks across restarts of the app.
//!
//! "All apps" is the speaker level: the amp's gain, shared with the volume keys (titan-powerkey)
//! and the panel's volume indicator through /var/lib/titan-audio/volume, so all three always
//! agree, and it also sets the FM radio's loudness. Muting sets it to 0 (the indicator shows a
//! cross); unmute goes back to the level before. PipeWire's own sink volume stays at 100%.
//!
//! "Earpiece" is the level calls play at on the earpiece: the codec's handset gain (MT6358
//! "Handset Volume", -10..+8 dB in 1 dB steps). titan-ims keeps it in
//! /var/lib/titan-ims/earpiece-db and sets it when a call starts; the slider sends it
//! {"cmd": "volume", "db": n}, which keeps it and, in a call on the earpiece, sets the gain at
//! once. The volume keys step it by 2 dB in a call, and the slider follows the file.
//!
//! "Output" picks where sound plays: the phone (its speaker, or the headphones while the jack is
//! in use) or a connected Bluetooth audio device. The pick becomes PipeWire's default sink and
//! the apps playing now move to it; WirePlumber remembers it, and falls back to the phone when
//! the device goes. It shows only while there is more than one place to choose. A pick moves
//! the apps that were following the old default; an app sent somewhere of its own stays there.
//!
//! Each app's row has a "›" button: the app's own page, with its volume and mute and "Play on",
//! where that app alone plays (pactl move-sink-input; WirePlumber remembers it per app, its
//! restore-target). The row says where the app plays while there's a choice.
//!
//! A Bluetooth row's "›" button opens the device's page: its volume and mute, and for AirPods
//! their noise control (Noise Cancellation, Transparency, Adaptive, Off) and batteries, over
//! Apple's accessory protocol (AAP: L2CAP PSM 0x1001, as documented by the LibrePods project),
//! open only while the page is.
//!
//! "Bluetooth" shows only while a Bluetooth audio device (headphones, a headset, a speaker) is
//! connected: one row per device, its PipeWire sink's volume and mute (PipeWire passes the
//! volume on to the device when it takes AVRCP absolute volume). BlueZ (bluetoothd, the system
//! bus) says which devices are connected and are for audio; PipeWire's BlueZ plugin makes the
//! sinks. A device with no sink yet still gets its row, with the slider off and the reason
//! under it.

use gtk::{gio, glib, prelude::*};
use serde_json::Value;
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashMap},
    io::{Read, Write},
    os::unix::{
        io::{AsRawFd, FromRawFd, OwnedFd},
        net::UnixStream,
        process::CommandExt,
    },
    process::{Child, Command, Stdio},
    rc::{Rc, Weak},
    sync::Arc,
    time::{Duration, Instant},
};
use titan_ui::{
    app, assets,
    frame::{self, AppWindow},
    glass::GlassButton,
    radio::WaterRadio,
    slider::WaterSlider,
    theme, water,
};

const PACTL: &str = "pactl";
const REFRESH_DELAY_MS: u64 = 120; // coalesce bursts of change events
const SET_DELAY_MS: u64 = 60; // coalesce slider drags into pactl calls
const USER_HOLD: Duration = Duration::from_millis(600); // don't move a slider the user just touched

// the speaker level, shared with titan-powerkey and the panel indicator
const VOL_FILE: &str = "/var/lib/titan-audio/volume";
const VOL_UNMUTE: &str = "/var/lib/titan-audio/volume.unmute"; // level to restore on unmute
const VOL_OWNER: &str = "/var/lib/titan-audio/volume.output"; // "speaker" / "headphones"
// wired headphones on Linux 6.12: their own sink while plugged in (titan-headphones, on DL2)
const WIRED_SINK: &str = "titan-headphones";
const VOL_CONTROL: &str = "Speaker Amp Volume";
const VOL_MAX: i32 = 224; // same cap as titan-powerkey, shown as 100 %
const VOL_DEFAULT: i32 = 160;
// the amp's volume is 0.5 dB a step: the level goes on a dB curve (titan-powerkey's amp_value;
// also titan-speakerd)
const AMP_RANGE_DB: f64 = 42.0;
const AMP_STEP_DB: f64 = 0.5;

// the earpiece's level in calls, kept by titan-ims (docs/modem.md, "Call volume")
const IMS_CTL: &str = "/run/titan-ims.sock";
const EAR_FILE: &str = "/var/lib/titan-ims/earpiece-db";
const EAR_LO: i32 = -10; // dB, as titan-ims
const EAR_HI: i32 = 8;
const EAR_DEFAULT: i32 = -6;
const EAR_DETAIL: &str = "Calls · volume keys in a call";
const LIVE_DETAIL: &str = "Calls · this call now at ";

// Bluetooth audio devices: BlueZ's objects, PipeWire's bluez5 sinks
const BLUEZ: &str = "org.bluez";
const BT_DEVICE: &str = "org.bluez.Device1";
const BT_PROPS: &str = "org.freedesktop.DBus.Properties";
const BT_OBJECTS: &str = "org.freedesktop.DBus.ObjectManager";
// services a device plays sound for: A2DP sink, headset (HSP), hands-free (HFP)
const BT_AUDIO_UUIDS: [&str; 3] = ["0000110b-", "00001108-", "0000111e-"];
// the phone's own output, before the limiter's direct sink (titan-speakerd, docs/audio.md)
const PHONE_SINKS: [&str; 2] = ["titan-speaker-limited", "titan-speaker"];
const ROUTE_HOLD: Duration = Duration::from_secs(2); // a pick waits this long for PipeWire to agree
// AirPods: Apple's accessory protocol service, in the device's BlueZ UUIDs
const AAP_UUID: &str = "74ec2172-0bad-4d01-8f77-997b2be0722a";
const NOISE_HOLD: Duration = Duration::from_millis(2500); // the AirPods echo a change in ~1 s
// noise control modes, in the page's order: (AAP value, name, note)
const NOISE_MODES: [(u8, &str, &str); 4] = [
    (2, "Noise Cancellation", "Blocks outside sound"),
    (3, "Transparency", "Lets outside sound in"),
    (4, "Adaptive", "Mixes the two as it hears"),
    (1, "Off", "Neither"),
];
// PipeWire's BlueZ plugin (libspa-0.2-bluetooth)
const SPA_BLUEZ: &str = "/usr/lib/aarch64-linux-gnu/spa-0.2/bluez5/libspa-bluez5.so";

const CSS: &str = "
.detail { font-size: 15px; color: rgba(255, 255, 255, 0.78); }
.empty { font-size: 19px; color: rgba(255, 255, 255, 0.78); }
.paused { opacity: 0.55; }
";

const MUTED: &str = "M4 9h4l5-4v14l-5-4H4zM16.5 9.5l5 5M21.5 9.5l-5 5";

// ---- pactl and the level files ----

/// pactl -f json list <what>, or None if the sound server is unreachable
fn pactl_json(what: &str) -> Option<Vec<Value>> {
    let out = Command::new(PACTL).args(["-f", "json", "list", what]).stderr(Stdio::null()).output().ok()?;
    if !out.status.success() {
        return None;
    }
    match serde_json::from_slice(&out.stdout).ok()? {
        Value::Array(a) => Some(a),
        _ => None,
    }
}

fn default_sink() -> Option<String> {
    let out = Command::new(PACTL).arg("get-default-sink").stderr(Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// loudest channel of a pactl volume object, in percent
fn percent(volume: Option<&Value>) -> i32 {
    let vals: Vec<f64> = volume
        .and_then(Value::as_object)
        .map(|o| o.values().map(|ch| ch.get("value").and_then(Value::as_f64).unwrap_or(0.0)).collect())
        .unwrap_or_default();
    match vals.iter().cloned().reduce(f64::max) {
        Some(m) => water::round_half_even(m * 100.0 / 65536.0) as i32,
        None => 0,
    }
}

/// run a program and let it go (a thread reaps it)
fn run_async(args: Vec<String>) {
    let Some((prog, rest)) = args.split_first() else { return };
    let mut c = Command::new(prog);
    c.args(rest).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    if let Ok(mut child) = c.spawn() {
        std::thread::spawn(move || child.wait());
    }
}

fn strings(a: &[&str]) -> Vec<String> {
    a.iter().map(|s| s.to_string()).collect()
}

/// titan-speakerd's level file belongs to the headphones
fn headphones_active() -> bool {
    std::fs::read_to_string(VOL_OWNER).map(|s| s.trim() == "headphones").unwrap_or(false)
}

fn parse_level(s: &str) -> Option<i32> {
    s.trim().parse::<i32>().ok().map(|v| v.clamp(0, VOL_MAX))
}

fn read_level(path: &str, default: i32) -> i32 {
    std::fs::read_to_string(path).ok().and_then(|s| parse_level(&s)).unwrap_or(default)
}

fn write_level(level: i32, path: &str) {
    if let Some(dir) = std::path::Path::new(path).parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = format!("{path}.tmp");
    if std::fs::write(&tmp, format!("{level}\n")).is_ok() {
        let _ = std::fs::rename(&tmp, path); // the panel indicator sees the rename
    }
}

/// the amp's volume for a speaker level (0 mutes)
fn amp_value(level: i32) -> i32 {
    if level <= 0 {
        return 0;
    }
    water::round_half_even(VOL_MAX as f64 - AMP_RANGE_DB * (1.0 - level as f64 / VOL_MAX as f64) / AMP_STEP_DB) as i32
}

fn set_speaker_level(level: i32) {
    write_level(level, VOL_FILE);
    if headphones_active() {
        return; // the headphones' level: titan-headphones (6.12) or titan-speakerd (4.14) applies it
    }
    run_async(strings(&["tinymix", "-D", "0", "set", VOL_CONTROL, &amp_value(level).to_string()]));
}

fn parse_earpiece(s: &str) -> Option<i32> {
    s.trim().parse::<i32>().ok().map(|v| v.clamp(EAR_LO, EAR_HI))
}

fn read_earpiece() -> i32 {
    std::fs::read_to_string(EAR_FILE).ok().and_then(|s| parse_earpiece(&s)).unwrap_or(EAR_DEFAULT)
}

/// titan-ims's answer to {"cmd": "volume", "db": n}: the first "volume" event
fn volume_reply(text: &str) -> Option<Value> {
    text.lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|v| v.get("ev").and_then(Value::as_str) == Some("volume"))
}

/// titan-ims keeps the level and takes it at once in a call on the earpiece; the reply says
/// which, or None without the service
fn set_earpiece(db: i32) -> Option<Value> {
    let mut s = UnixStream::connect(IMS_CTL).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(1))).ok()?;
    s.set_write_timeout(Some(Duration::from_secs(1))).ok()?;
    s.write_all(format!("{}\n", serde_json::json!({"cmd": "volume", "db": db})).as_bytes()).ok()?;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    while !buf.contains(&b'\n') {
        match s.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    volume_reply(&String::from_utf8_lossy(&buf))
}

/// what the earpiece row says after a change
fn earpiece_detail(reply: Option<&Value>, db: i32) -> String {
    match reply {
        None => "Calls · phone service not running, not kept".into(),
        Some(r) if r.get("live").and_then(Value::as_bool) == Some(true) => {
            format!("{LIVE_DETAIL}{:+} dB", r.get("db").and_then(Value::as_i64).unwrap_or(db as i64))
        }
        Some(_) => EAR_DETAIL.into(),
    }
}

/// a stream's property, as a string; pactl's JSON gives "(null)" for a value it can't encode
/// (any non-ASCII, such as the apostrophe in "Name’s AirPods")
fn prop<'a>(props: &'a Value, key: &str) -> Option<&'a str> {
    props.get(key).and_then(Value::as_str).filter(|s| !s.is_empty() && *s != "(null)")
}

/// an app's icon: its client's icon first (an app can set that one with PULSE_PROP_OVERRIDE, as
/// titan-music-player names Chromium "Music"; the stream's own, set by the app's code, would
/// say "chromium-browser"), then the stream's, its program's name, its name
fn app_icon(display: &gtk::gdk::Display, props: &Value, client: Option<&Value>) -> String {
    let theme = gtk::IconTheme::for_display(display);
    let lower = prop(props, "application.name").unwrap_or("").to_lowercase();
    let names = [
        client.and_then(|c| prop(c, "application.icon_name")),
        prop(props, "application.icon_name"),
        prop(props, "application.process.binary"),
        Some(lower.as_str()),
    ];
    for name in names.into_iter().flatten() {
        if !name.is_empty() && theme.has_icon(name) {
            return name.to_string();
        }
    }
    "audio-x-generic".into()
}

/// an app's row: the name, and what it plays when that says more
fn stream_text(props: &Value, corked: bool) -> (String, String) {
    let name = prop(props, "application.name").or(prop(props, "node.name")).unwrap_or("Unknown").to_string();
    let media = prop(props, "media.name").unwrap_or("");
    let mut detail = if ["", "Playback", "playback", name.as_str()].contains(&media) { String::new() } else { media.to_string() };
    if corked {
        detail = if detail.is_empty() { "paused".into() } else { format!("{detail} · paused") };
    }
    (name, detail)
}

fn set_class<W: IsA<gtk::Widget>>(w: &W, class: &str, on: bool) {
    if on {
        w.add_css_class(class);
    } else {
        w.remove_css_class(class);
    }
}

fn detail_label() -> gtk::Label {
    let l = theme::label("", &["detail"], 0.0);
    l.set_ellipsize(gtk::pango::EllipsizeMode::End);
    l
}

/// redraw w and everything in it on the next frame, after its layout: a glass bead or vial bakes
/// the wallpaper's offset under it into its drawing, and GTK keeps a widget's drawing when it only
/// moves (rows coming and going above it)
fn redraw_moved<W: IsA<gtk::Widget>>(w: &W) {
    fn all(w: &gtk::Widget) {
        w.queue_draw();
        let mut c = w.first_child();
        while let Some(ch) = c {
            all(&ch);
            c = ch.next_sibling();
        }
    }
    w.add_tick_callback(|w, _| {
        all(w.upcast_ref());
        glib::ControlFlow::Break
    });
}

/// SIGTERM the child when this app dies, however it dies
fn die_with_parent(c: &mut Command) -> &mut Command {
    unsafe {
        c.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        })
    }
}

// ---- Bluetooth ----

/// a device bluetoothd knows: what the Bluetooth section needs of it
#[derive(Clone, Debug, Default, PartialEq)]
struct BtDevice {
    address: String,
    name: String,
    connected: bool,
    audio: bool,
    aap: bool, // AirPods (or other Apple audio): noise control over AAP
}

impl BtDevice {
    /// Device1's properties (a{sv}), new or changed ones
    fn apply(&mut self, props: &glib::Variant) {
        for i in 0..props.n_children() {
            let e = props.child_value(i);
            let (Some(k), v) = (e.child_value(0).str().map(str::to_string), e.child_value(1).as_variant()) else { continue };
            let Some(v) = v else { continue };
            match k.as_str() {
                "Address" => self.address = v.get().unwrap_or_default(),
                "Alias" => self.name = v.get().unwrap_or_default(),
                "Name" if self.name.is_empty() => self.name = v.get().unwrap_or_default(),
                "Connected" => self.connected = v.get().unwrap_or(false),
                "UUIDs" => {
                    let uuids = v.get::<Vec<String>>().unwrap_or_default();
                    self.audio = is_audio(&uuids);
                    self.aap = uuids.iter().any(|u| u.eq_ignore_ascii_case(AAP_UUID));
                }
                _ => {}
            }
        }
    }
}

fn is_audio(uuids: &[String]) -> bool {
    uuids.iter().any(|u| BT_AUDIO_UUIDS.iter().any(|a| u.to_lowercase().starts_with(a)))
}

/// a{sa{sv}}: Device1's properties, if the object has it
fn device_props(ifaces: &glib::Variant) -> Option<glib::Variant> {
    (0..ifaces.n_children()).map(|j| ifaces.child_value(j)).find(|e| e.child_value(0).str() == Some(BT_DEVICE)).map(|e| e.child_value(1))
}

/// a Bluetooth sink's row: the device, what the sink is for and its codec
fn bt_sink_text(props: &Value) -> (String, String, String) {
    let address = prop(props, "api.bluez5.address").or(prop(props, "device.string")).unwrap_or("").to_uppercase();
    let name = prop(props, "device.description").or(prop(props, "node.description")).unwrap_or("Bluetooth").to_string();
    let profile = prop(props, "api.bluez5.profile").unwrap_or("");
    let what = if profile.starts_with("a2dp") {
        "music"
    } else if profile.starts_with("headset") || profile.starts_with("hfp") || profile.starts_with("hsp") {
        "headset"
    } else {
        ""
    };
    let mut detail = String::from("Bluetooth");
    for part in [what.to_string(), prop(props, "api.bluez5.codec").unwrap_or("").to_uppercase()] {
        if !part.is_empty() {
            detail = format!("{detail} · {part}");
        }
    }
    (address, name, detail)
}

/// the phone's sink of these: the first of PHONE_SINKS there is
fn phone_sink(names: &[&str]) -> Option<String> {
    PHONE_SINKS.iter().find(|p| names.contains(p)).map(|p| p.to_string())
}

/// which output a default sink is: the phone's sinks are all the phone
fn output_index(outputs: &[(String, String, String)], default: Option<&str>) -> usize {
    let Some(d) = default else { return 0 };
    outputs.iter().position(|o| o.0 == d || (PHONE_SINKS.contains(&d) && PHONE_SINKS.contains(&o.0.as_str()))).unwrap_or(0)
}

/// an app's row: what it plays, and where while there's a choice
fn row_detail(detail: &str, outs: &[(String, String, String)], sink: &str) -> String {
    if outs.len() < 2 || sink.is_empty() {
        return detail.to_string();
    }
    let on = &outs[output_index(outs, Some(sink))].1;
    if detail.is_empty() { format!("on {on}") } else { format!("{detail} · on {on}") }
}

/// under an app's "Play on"
fn app_note(app: &str, outputs: usize) -> String {
    if outputs < 2 {
        "Plug in headphones or connect a Bluetooth device to play it there.".into()
    } else {
        format!("Only {app} moves; the phone remembers it for {app}.")
    }
}

/// why a connected audio device has no sink
fn bt_no_sink_detail(plugin: bool) -> &'static str {
    if plugin { "Bluetooth · no sound to it yet" } else { "Bluetooth · no audio: PipeWire's Bluetooth support isn't installed" }
}

// ---- AirPods: Apple's accessory protocol (AAP) ----

/// AAP over L2CAP PSM 0x1001: a handshake, then notifications of settings and batteries.
/// Packets: `04 00 04 00 <op> 00 ...`; op 0x09 is a setting (`.. 09 00 <id> <value> 00 00 00`,
/// id 0x0d the noise control), op 0x04 the batteries (`.. 04 00 <n>`, then per part
/// `<kind> 01 <percent> <status> 01`; kind 2 right, 4 left, 8 case; status 1 charging,
/// 2 not, 4 not there). TITAN_MIX_AAP=<path> talks to a unix seqpacket socket instead (tests).
mod aap {
    use super::*;

    pub const HANDSHAKE: [u8; 16] = [0, 0, 4, 0, 1, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    pub const NOTIFY: [u8; 10] = [4, 0, 4, 0, 0x0f, 0, 0xff, 0xff, 0xff, 0xff];
    const PSM: u16 = 0x1001;
    const NOISE: u8 = 0x0d;

    pub fn noise_packet(mode: u8) -> [u8; 11] {
        [4, 0, 4, 0, 0x09, 0, NOISE, mode, 0, 0, 0]
    }

    #[derive(Debug, PartialEq)]
    pub enum Event {
        Noise(u8),
        Battery(Vec<(u8, u8, u8)>), // (kind, percent, status)
    }

    pub fn parse(p: &[u8]) -> Option<Event> {
        if p.len() < 8 || p[..4] != [4, 0, 4, 0] {
            return None;
        }
        match p[4] {
            0x09 if p[6] == NOISE => Some(Event::Noise(p[7])),
            0x04 => {
                let n = p[6] as usize;
                let parts = (0..n).filter_map(|i| p.get(7 + 5 * i..12 + 5 * i)).map(|b| (b[0], b[2], b[3])).collect();
                Some(Event::Battery(parts))
            }
            _ => None,
        }
    }

    /// "Left 95 % · Right 96 % · Case 40 %, charging"; parts not there left out
    pub fn battery_text(parts: &[(u8, u8, u8)]) -> String {
        let mut out = Vec::new();
        for (kind, word) in [(4, "Left"), (2, "Right"), (8, "Case")] {
            if let Some((_, pct, st)) = parts.iter().find(|p| p.0 == kind && p.2 != 4) {
                out.push(format!("{word} {pct} %{}", if *st == 1 { ", charging" } else { "" }));
            }
        }
        out.join(" · ")
    }

    fn timeouts(fd: i32, send: u64, recv: u64) {
        for (opt, secs) in [(libc::SO_SNDTIMEO, send), (libc::SO_RCVTIMEO, recv)] {
            let tv = libc::timeval { tv_sec: secs as _, tv_usec: 0 };
            unsafe { libc::setsockopt(fd, libc::SOL_SOCKET, opt, &tv as *const _ as *const libc::c_void, std::mem::size_of::<libc::timeval>() as u32) };
        }
    }

    #[repr(C)]
    struct SockaddrL2 {
        family: u16,
        psm: u16,
        bdaddr: [u8; 6],
        cid: u16,
        bdaddr_type: u8,
    }

    /// connect to the device at address (blocking: up to 8 s), then the handshake and asking
    /// for notifications
    pub fn connect(address: &str) -> std::io::Result<OwnedFd> {
        let err = std::io::Error::last_os_error;
        let fd = if let Ok(path) = std::env::var("TITAN_MIX_AAP") {
            let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0) };
            if fd < 0 {
                return Err(err());
            }
            let owned = unsafe { OwnedFd::from_raw_fd(fd) };
            let mut sa: libc::sockaddr_un = unsafe { std::mem::zeroed() };
            sa.sun_family = libc::AF_UNIX as u16;
            for (d, s) in sa.sun_path.iter_mut().zip(path.bytes()) {
                *d = s as libc::c_char;
            }
            if unsafe { libc::connect(fd, &sa as *const _ as *const libc::sockaddr, std::mem::size_of::<libc::sockaddr_un>() as u32) } < 0 {
                return Err(err());
            }
            owned
        } else {
            let mut bd = [0u8; 6];
            let parts: Vec<u8> = address.split(':').filter_map(|h| u8::from_str_radix(h, 16).ok()).collect();
            if parts.len() != 6 {
                return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "address"));
            }
            for (i, b) in parts.iter().rev().enumerate() {
                bd[i] = *b;
            }
            let fd = unsafe { libc::socket(libc::AF_BLUETOOTH, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0 /* BTPROTO_L2CAP */) };
            if fd < 0 {
                return Err(err());
            }
            let owned = unsafe { OwnedFd::from_raw_fd(fd) };
            timeouts(fd, 8, 1);
            let sa = SockaddrL2 { family: libc::AF_BLUETOOTH as u16, psm: PSM.to_le(), bdaddr: bd, cid: 0, bdaddr_type: 0 };
            if unsafe { libc::connect(fd, &sa as *const _ as *const libc::sockaddr, std::mem::size_of::<SockaddrL2>() as u32) } < 0 {
                return Err(err());
            }
            owned
        };
        timeouts(fd.as_raw_fd(), 2, 1);
        send(&fd, &HANDSHAKE)?;
        std::thread::sleep(Duration::from_millis(200));
        send(&fd, &NOTIFY)?;
        Ok(fd)
    }

    pub fn send(fd: &OwnedFd, p: &[u8]) -> std::io::Result<()> {
        let n = unsafe { libc::send(fd.as_raw_fd(), p.as_ptr() as *const libc::c_void, p.len(), libc::MSG_NOSIGNAL) };
        if n < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }
    }

    /// a packet, None after a second with none; an error or the end when the link is gone
    pub fn recv(fd: &OwnedFd) -> std::io::Result<Option<Vec<u8>>> {
        let mut buf = vec![0u8; 2048];
        let n = unsafe { libc::recv(fd.as_raw_fd(), buf.as_mut_ptr() as *mut libc::c_void, buf.len(), 0) };
        if n < 0 {
            let e = std::io::Error::last_os_error();
            return match e.kind() {
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut | std::io::ErrorKind::Interrupted => Ok(None),
                _ => Err(e),
            };
        }
        if n == 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "closed"));
        }
        buf.truncate(n as usize);
        Ok(Some(buf))
    }
}

// ---- rows ----

/// the app's icon, a water slider with its name and level (what's playing under it), and a
/// mute button
struct VolumeRow {
    root: gtk::Box,
    icon: gtk::Image,
    slider: WaterSlider,
    detail: gtk::Label,
    mute: GlassButton,
    last_user: Rc<Cell<Option<Instant>>>,
    shown: Cell<bool>, // the first level jumps there, later ones glide
}

type OnOpen = Option<Box<dyn Fn()>>;

impl VolumeRow {
    /// on_open: a "›" button after the mute button (an app's own page)
    fn new<V: Fn(i32) + 'static, M: Fn() + 'static>(on_volume: V, on_mute: M, with_icon: bool, on_open: OnOpen) -> VolumeRow {
        let root = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        let icon = gtk::Image::new();
        icon.set_pixel_size(40);
        icon.set_valign(gtk::Align::Center);
        icon.set_visible(with_icon);
        root.append(&icon);
        let col = gtk::Box::new(gtk::Orientation::Vertical, 0);
        col.set_hexpand(true);
        let slider = WaterSlider::new("", 0.0);
        let last_user: Rc<Cell<Option<Instant>>> = Rc::default();
        let lu = last_user.clone();
        slider.connect_value_changed(move |_, v| {
            lu.set(Some(Instant::now()));
            on_volume(v as i32);
        });
        col.append(&slider);
        let detail = detail_label();
        col.append(&detail);
        root.append(&col);
        let mute = GlassButton::new(None).with_icon(assets::icon("sound")).with_height(52);
        mute.set_valign(gtk::Align::Center);
        mute.connect_clicked(move |_| on_mute());
        root.append(&mute);
        if let Some(f) = on_open {
            let open = GlassButton::new(None).with_icon(assets::icon("forward")).with_height(52);
            open.set_valign(gtk::Align::Center);
            open.connect_clicked(move |_| f());
            root.append(&open);
        }
        VolumeRow { root, icon, slider, detail, mute, last_user, shown: Cell::new(false) }
    }

    fn user_idle(&self) -> bool {
        self.last_user.get().is_none_or(|t| t.elapsed() > USER_HOLD) && !self.slider.held()
    }

    fn update(&self, name: &str, detail: &str, icon: Option<&str>, volume: i32, muted: bool, paused: bool) {
        self.slider.set_label(name);
        self.detail.set_text(detail);
        self.detail.set_visible(!detail.is_empty());
        if let Some(i) = icon {
            self.icon.set_icon_name(Some(i));
        }
        if self.user_idle() {
            self.slider.set_value(volume.min(100) as f64, false, self.shown.get());
            self.shown.set(true);
        }
        self.mute.set_icon(Some(if muted { MUTED } else { assets::icon("sound") }));
        self.mute.set_kind(if muted { "destructive" } else { "" });
        set_class(&self.root, "paused", paused);
    }
}

/// a Bluetooth sink as refresh() found it
struct BtSink {
    address: String,
    name: String,
    detail: String,
    sink: String,
    volume: i32,
    muted: bool,
}

/// a Bluetooth device's row and the sink its slider and mute act on (None: no sink yet)
struct BtRow {
    lrow: gtk::ListBoxRow,
    row: VolumeRow,
    sink: Rc<RefCell<Option<String>>>,
}

/// the earpiece's level in calls: a water slider in dB, and what it does under it
struct EarpieceRow {
    root: gtk::Box,
    slider: WaterSlider,
    detail: gtk::Label,
    last_user: Rc<Cell<Option<Instant>>>,
}

impl EarpieceRow {
    fn new<F: Fn(i32) + 'static>(on_level: F) -> EarpieceRow {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let slider = WaterSlider::with(
            "Earpiece",
            read_earpiece() as f64,
            EAR_LO as f64,
            EAR_HI as f64,
            1.0,
            Some(Box::new(|v| format!("{:+} dB", v.round() as i64))),
        );
        let last_user: Rc<Cell<Option<Instant>>> = Rc::default();
        let lu = last_user.clone();
        slider.connect_value_changed(move |_, v| {
            lu.set(Some(Instant::now()));
            on_level(v.round() as i32);
        });
        root.append(&slider);
        let detail = detail_label();
        detail.set_text(EAR_DETAIL);
        root.append(&detail);
        EarpieceRow { root, slider, detail, last_user }
    }

    fn update(&self, db: i32) {
        if self.last_user.get().is_none_or(|t| t.elapsed() > USER_HOLD) && !self.slider.held() {
            self.slider.set_value(db as f64, false, true);
        }
        // the volume keys in a call: the line under it follows
        if self.detail.text().starts_with(LIVE_DETAIL) {
            self.detail.set_text(&format!("{LIVE_DETAIL}{db:+} dB"));
        }
    }
}

// ---- the window ----

/// a change waiting for the set timer
enum Action {
    Pactl(Vec<String>),
    Speaker(i32),
    Earpiece(i32),
}

/// a playing app, as refresh() found it
#[derive(Clone)]
struct Stream {
    name: String,
    detail: String,
    icon: String,
    volume: i32,
    muted: bool,
    corked: bool,
    sink: String, // the sink it plays to, by name
}

struct Mixer {
    win: AppWindow,
    page: gtk::Box,
    stack: gtk::Stack,
    // an app's own page
    app_row: VolumeRow,
    app_out_inner: gtk::Box,
    app_note: gtk::Label,
    app_radio: RefCell<Option<(WaterRadio, Vec<String>)>>,
    app_idx: Cell<Option<i64>>, // its sink input, while the page is open
    app_picked: Cell<Option<Instant>>,
    streams: RefCell<HashMap<i64, Stream>>,
    // a Bluetooth device's own page
    dev_row: VolumeRow,
    dev_noise: gtk::Box, // the noise control section (AirPods)
    dev_noise_inner: gtk::Box,
    dev_note: gtk::Label,
    dev_radio: RefCell<Option<WaterRadio>>,
    dev_key: RefCell<Option<String>>, // its address, while the page is open
    bt_state: RefCell<BTreeMap<String, (String, String, Option<(String, i32, bool)>)>>, // address -> (name, detail, sink)
    aap_fd: RefCell<Option<Arc<OwnedFd>>>,
    aap_gen: Cell<u64>, // a new link or a closed page ends the old one's reader
    noise: Cell<Option<u8>>,
    noise_picked: Cell<Option<Instant>>,
    battery: RefCell<String>,
    output_section: gtk::Box,
    output_inner: gtk::Box,
    output_radio: RefCell<Option<(WaterRadio, Vec<String>)>>, // the radio, and what it was built from
    outputs: RefCell<Vec<(String, String, String)>>,         // (sink, name, note), as the radio
    wired: Cell<bool>,                                       // the headphones' sink is there
    phone: RefCell<Option<String>>,
    default: RefCell<Option<String>>,
    picked: Cell<Option<Instant>>,
    master: VolumeRow,
    earpiece: EarpieceRow,
    list: gtk::ListBox,
    empty: gtk::Label,
    rows: RefCell<HashMap<i64, (gtk::ListBoxRow, VolumeRow)>>, // sink-input index -> row
    bt_section: gtk::Box,
    bt_list: gtk::ListBox,
    bt_rows: RefCell<BTreeMap<String, BtRow>>,       // device address -> row
    bt_devices: RefCell<HashMap<String, BtDevice>>, // BlueZ object path -> device
    bt_sinks: RefCell<Vec<BtSink>>,
    bt_conn: RefCell<Option<gio::DBusConnection>>,
    pending: RefCell<Vec<(String, Action)>>,                   // flushed by a timer
    set_timer: RefCell<Option<glib::SourceId>>,
    refresh_timer: RefCell<Option<glib::SourceId>>,
    subscriber: RefCell<Option<Child>>,
    sub_buf: RefCell<Vec<u8>>,
    monitors: RefCell<Vec<gio::FileMonitor>>,
}

impl Mixer {
    fn new(app: &gtk::Application) -> Rc<Mixer> {
        // the sound server's state is the header's subtitle
        let win = AppWindow::new(app, "Sound", Some(""), None);
        theme::add_css(&WidgetExt::display(&win), CSS);

        Rc::new_cyclic(|weak: &Weak<Mixer>| {
            let w = weak.clone();
            let w2 = weak.clone();
            let master = VolumeRow::new(
                move |v| {
                    if let Some(m) = w.upgrade() {
                        m.set_master_volume(v)
                    }
                },
                move || {
                    if let Some(m) = w2.upgrade() {
                        m.toggle_master_mute()
                    }
                },
                false,
                None,
            );
            let main = gtk::Box::new(gtk::Orientation::Vertical, 0);
            let (p, inner) = water::panel((4, 18, 8, 18), 0);
            inner.append(&master.root);
            main.append(&p);

            let page = gtk::Box::new(gtk::Orientation::Vertical, 8);
            page.set_margin_bottom(18);
            // where sound plays, while there's a choice
            let output_section = gtk::Box::new(gtk::Orientation::Vertical, 8);
            output_section.append(&frame::section("Output"));
            let (p, output_inner) = water::panel((12, 18, 10, 18), 0);
            output_section.append(&p);
            output_section.set_visible(false);
            page.append(&output_section);
            // only while a Bluetooth audio device is connected
            let bt_section = gtk::Box::new(gtk::Orientation::Vertical, 8);
            bt_section.append(&frame::section("Bluetooth"));
            let (p, inner) = water::panel((4, 18, 4, 18), 0);
            let bt_list = gtk::ListBox::new();
            bt_list.set_selection_mode(gtk::SelectionMode::None);
            inner.append(&bt_list);
            bt_section.append(&p);
            bt_section.set_visible(false);
            page.append(&bt_section);
            page.append(&frame::section("Calls"));
            let w = weak.clone();
            let earpiece = EarpieceRow::new(move |db| {
                if let Some(m) = w.upgrade() {
                    m.queue("earpiece", Action::Earpiece(db))
                }
            });
            let (p, inner) = water::panel((4, 18, 8, 18), 0);
            inner.append(&earpiece.root);
            page.append(&p);
            page.append(&frame::section("Apps"));
            let (p, inner) = water::panel((4, 18, 4, 18), 0);
            let list = gtk::ListBox::new();
            list.set_selection_mode(gtk::SelectionMode::None);
            inner.append(&list);
            let empty = theme::label("No apps are playing sound", &["empty"], 0.0);
            empty.set_margin_top(14);
            empty.set_margin_bottom(14);
            inner.append(&empty);
            page.append(&p);
            main.append(&frame::scroll(&page, water::ACCENT));

            // an app's own page: its volume and mute, and where it plays
            let app_page = gtk::Box::new(gtk::Orientation::Vertical, 8);
            app_page.set_margin_bottom(18);
            let (w, w2) = (weak.clone(), weak.clone());
            let app_row = VolumeRow::new(
                move |v| {
                    if let Some(m) = w.upgrade()
                        && let Some(idx) = m.app_idx.get()
                    {
                        m.queue(&format!("vol{idx}"), Action::Pactl(strings(&["set-sink-input-volume", &idx.to_string(), &format!("{v}%")])))
                    }
                },
                move || {
                    if let Some(idx) = w2.upgrade().and_then(|m| m.app_idx.get()) {
                        run_async(strings(&[PACTL, "set-sink-input-mute", &idx.to_string(), "toggle"]))
                    }
                },
                true,
                None,
            );
            let (p, inner) = water::panel((4, 18, 8, 18), 0);
            inner.append(&app_row.root);
            app_page.append(&p);
            app_page.append(&frame::section("Output"));
            let (p, app_out_inner) = water::panel((12, 18, 10, 18), 0);
            let app_note = detail_label();
            app_note.set_wrap(true);
            app_note.set_ellipsize(gtk::pango::EllipsizeMode::None);
            app_note.set_margin_top(6);
            app_out_inner.append(&app_note);
            app_page.append(&p);

            // a Bluetooth device's own page: its volume and mute; AirPods' noise control
            let dev_page = gtk::Box::new(gtk::Orientation::Vertical, 8);
            dev_page.set_margin_bottom(18);
            let (w, w2) = (weak.clone(), weak.clone());
            let dev_row = VolumeRow::new(
                move |v| {
                    if let Some(m) = w.upgrade()
                        && let Some(sink) = m.dev_sink()
                    {
                        m.queue(&format!("bt{sink}"), Action::Pactl(strings(&["set-sink-volume", &sink, &format!("{v}%")])))
                    }
                },
                move || {
                    if let Some(sink) = w2.upgrade().and_then(|m| m.dev_sink()) {
                        run_async(strings(&[PACTL, "set-sink-mute", &sink, "toggle"]))
                    }
                },
                true,
                None,
            );
            dev_row.icon.set_icon_name(Some("audio-headphones"));
            let (p, inner) = water::panel((4, 18, 8, 18), 0);
            inner.append(&dev_row.root);
            dev_page.append(&p);
            let dev_noise = gtk::Box::new(gtk::Orientation::Vertical, 8);
            dev_noise.append(&frame::section("Noise control"));
            let (p, dev_noise_inner) = water::panel((12, 18, 10, 18), 0);
            let dev_note = detail_label();
            dev_note.set_wrap(true);
            dev_note.set_ellipsize(gtk::pango::EllipsizeMode::None);
            dev_note.set_margin_top(6);
            dev_noise_inner.append(&dev_note);
            dev_noise.append(&p);
            dev_page.append(&dev_noise);

            let stack = gtk::Stack::new();
            stack.set_transition_type(gtk::StackTransitionType::SlideLeftRight);
            stack.set_vexpand(true);
            stack.add_named(&main, Some("main"));
            stack.add_named(&frame::scroll(&app_page, water::ACCENT), Some("app"));
            stack.add_named(&frame::scroll(&dev_page, water::ACCENT), Some("device"));
            win.body().append(&stack);
            let w = weak.clone();
            win.header().set_on_back(move || {
                if let Some(m) = w.upgrade() {
                    m.back()
                }
            });
            let page = page.clone();

            Mixer {
                win,
                page,
                stack,
                app_row,
                app_out_inner,
                app_note,
                app_radio: RefCell::default(),
                app_idx: Cell::new(None),
                app_picked: Cell::new(None),
                streams: RefCell::default(),
                dev_row,
                dev_noise,
                dev_noise_inner,
                dev_note,
                dev_radio: RefCell::default(),
                dev_key: RefCell::default(),
                bt_state: RefCell::default(),
                aap_fd: RefCell::default(),
                aap_gen: Cell::new(0),
                noise: Cell::new(None),
                noise_picked: Cell::new(None),
                battery: RefCell::default(),
                output_section,
                output_inner,
                output_radio: RefCell::default(),
                outputs: RefCell::default(),
                wired: Cell::new(false),
                phone: RefCell::default(),
                default: RefCell::default(),
                picked: Cell::new(None),
                master,
                earpiece,
                list,
                empty,
                rows: RefCell::default(),
                bt_section,
                bt_list,
                bt_rows: RefCell::default(),
                bt_devices: RefCell::default(),
                bt_sinks: RefCell::default(),
                bt_conn: RefCell::default(),
                pending: RefCell::default(),
                set_timer: RefCell::default(),
                refresh_timer: RefCell::default(),
                subscriber: RefCell::default(),
                sub_buf: RefCell::default(),
                monitors: RefCell::default(),
            }
        })
    }

    fn start(self: &Rc<Self>) {
        // the volume keys (titan-powerkey) change the level file; titan-ims rewrites the
        // earpiece's (volume keys in a call)
        let w = Rc::downgrade(self);
        self.watch(VOL_FILE, move || {
            if let Some(m) = w.upgrade() {
                m.update_master()
            }
        });
        let w = Rc::downgrade(self);
        self.watch(EAR_FILE, move || {
            if let Some(m) = w.upgrade() {
                m.earpiece.update(read_earpiece())
            }
        });
        // the level file changes hands (titan-headphones: the default output's)
        let w = Rc::downgrade(self);
        self.watch(VOL_OWNER, move || {
            if let Some(m) = w.upgrade() {
                m.update_master()
            }
        });
        self.update_master();

        let w = Rc::downgrade(self);
        self.win.connect_close_request(move |_| {
            if let Some(m) = w.upgrade() {
                m.on_quit();
            }
            glib::Propagation::Proceed
        });
        self.start_subscriber();
        self.refresh();
        self.start_bluez();
    }

    fn watch<F: Fn() + 'static>(&self, path: &str, f: F) {
        if let Ok(mon) = gio::File::for_path(path).monitor_file(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE) {
            mon.connect_changed(move |_, _, _, _| f());
            self.monitors.borrow_mut().push(mon);
        }
    }

    // ---- reading ----

    fn update_master(&self) {
        let level = read_level(VOL_FILE, VOL_DEFAULT);
        self.master.update(
            "All apps",
            if headphones_active() { "Headphones · volume keys" } else { "Speaker · volume keys" },
            None,
            water::round_half_even(level as f64 * 100.0 / VOL_MAX as f64) as i32,
            level == 0,
            false,
        );
    }

    fn refresh(self: &Rc<Self>) {
        self.refresh_timer.take();
        let (Some(sinks), Some(inputs)) = (pactl_json("sinks"), pactl_json("sink-inputs")) else {
            self.win.header().set_subtitle(Some("sound server not running"));
            return;
        };
        // the streams' clients' properties, by index (a stream names its client as a string)
        let clients: HashMap<String, Value> = if inputs.is_empty() {
            HashMap::new()
        } else {
            pactl_json("clients")
                .unwrap_or_default()
                .into_iter()
                .filter_map(|c| Some((c.get("index").map(|i| i.to_string().trim_matches('"').to_string())?, c.get("properties")?.clone())))
                .collect()
        };
        self.win.header().set_subtitle(Some(""));

        // the speaker level is the master; keep the speaker's PipeWire sink at 100 %, except
        // with headphones in on Linux 4.14, where titan-speakerd uses that sink's volume for
        // the headphones' fine steps (docs/audio.md, "Headphones"). The 6.12 headphones' own
        // sink carries theirs (titan-headphones).
        let name = default_sink();
        let sink = sinks.iter().find(|s| name.is_some() && s.get("name").and_then(Value::as_str) == name.as_deref());
        let bluetooth = |s: &Value| s.get("properties").and_then(|p| prop(p, "device.api")) == Some("bluez5");
        let names: Vec<&str> = sinks.iter().filter_map(|s| s.get("name").and_then(Value::as_str)).collect();
        *self.phone.borrow_mut() = phone_sink(&names);
        *self.default.borrow_mut() = name.clone();
        self.wired.set(names.contains(&WIRED_SINK));
        let speaker = |s: &&Value| s.get("name").and_then(Value::as_str).is_some_and(|n| PHONE_SINKS.contains(&n));
        if let Some(sink) = sink.filter(|s| !bluetooth(s)).filter(speaker) {
            let mute = sink.get("mute").and_then(Value::as_bool).unwrap_or(false);
            if (self.wired.get() || !headphones_active()) && (percent(sink.get("volume")) != 100 || mute) {
                let n = sink.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                run_async(strings(&[PACTL, "set-sink-volume", &n, "100%"]));
                run_async(strings(&[PACTL, "set-sink-mute", &n, "0"]));
            }
        }

        *self.bt_sinks.borrow_mut() = sinks
            .iter()
            .filter(|s| bluetooth(s))
            .map(|s| {
                let props = s.get("properties").cloned().unwrap_or(Value::Null);
                let (address, name, detail) = bt_sink_text(&props);
                BtSink {
                    address,
                    name,
                    detail,
                    sink: s.get("name").and_then(Value::as_str).unwrap_or("").to_string(),
                    volume: percent(s.get("volume")),
                    muted: s.get("mute").and_then(Value::as_bool).unwrap_or(false),
                }
            })
            .collect();
        self.update_bluetooth();

        let sink_names: HashMap<i64, String> = sinks
            .iter()
            .filter_map(|s| Some((s.get("index")?.as_i64()?, s.get("name")?.as_str()?.to_string())))
            .collect();
        let outs = self.outputs.borrow().clone();
        let display = WidgetExt::display(&self.win);
        let mut streams = HashMap::new();
        let mut seen = Vec::new();
        let mut added = false;
        for si in &inputs {
            let Some(idx) = si.get("index").and_then(Value::as_i64) else { continue };
            let props = si.get("properties").cloned().unwrap_or(Value::Null);
            if prop(&props, "node.passive") == Some("true") {
                continue; // PipeWire plumbing (the limiter's output), not an app
            }
            seen.push(idx);
            if !self.rows.borrow().contains_key(&idx) {
                let (w, w2, w3) = (Rc::downgrade(self), Rc::downgrade(self), Rc::downgrade(self));
                let vrow = VolumeRow::new(
                    move |v| {
                        if let Some(m) = w.upgrade() {
                            m.queue(&format!("vol{idx}"), Action::Pactl(strings(&["set-sink-input-volume", &idx.to_string(), &format!("{v}%")])))
                        }
                    },
                    move || {
                        if w2.upgrade().is_some() {
                            run_async(strings(&[PACTL, "set-sink-input-mute", &idx.to_string(), "toggle"]))
                        }
                    },
                    true,
                    Some(Box::new(move || {
                        if let Some(m) = w3.upgrade() {
                            m.open_app(idx)
                        }
                    })),
                );
                let lrow = gtk::ListBoxRow::new();
                lrow.set_activatable(false);
                lrow.set_child(Some(&vrow.root));
                self.list.append(&lrow);
                self.rows.borrow_mut().insert(idx, (lrow, vrow));
                added = true;
            }
            let corked = si.get("corked").and_then(Value::as_bool).unwrap_or(false);
            let (name, detail) = stream_text(&props, corked);
            let sink = si.get("sink").and_then(Value::as_i64).and_then(|i| sink_names.get(&i).cloned()).unwrap_or_default();
            let st = Stream {
                name,
                detail,
                icon: app_icon(&display, &props, si.get("client").map(|c| c.to_string().trim_matches('"').to_string()).and_then(|c| clients.get(&c))),
                volume: percent(si.get("volume")),
                muted: si.get("mute").and_then(Value::as_bool).unwrap_or(false),
                corked,
                sink,
            };
            let rows = self.rows.borrow();
            rows[&idx].1.update(&st.name, &row_detail(&st.detail, &outs, &st.sink), Some(&st.icon), st.volume, st.muted, corked);
            streams.insert(idx, st);
        }
        *self.streams.borrow_mut() = streams;
        let gone: Vec<i64> = self.rows.borrow().keys().filter(|i| !seen.contains(i)).cloned().collect();
        if added || !gone.is_empty() {
            redraw_moved(&self.page);
        }
        for idx in gone {
            if let Some((lrow, _)) = self.rows.borrow_mut().remove(&idx) {
                self.list.remove(&lrow);
            }
        }
        self.empty.set_visible(self.rows.borrow().is_empty());
        self.update_app();
    }

    // ---- an app's own page ----

    fn open_app(self: &Rc<Self>, idx: i64) {
        self.app_idx.set(Some(idx));
        self.app_picked.set(None);
        if let Some((old, _)) = self.app_radio.take() {
            self.app_out_inner.remove(&old);
        }
        self.app_row.shown.set(false); // its level jumps there
        self.update_app();
        self.stack.set_visible_child_name("app");
    }

    fn back(self: &Rc<Self>) {
        if self.app_idx.get().is_some() || self.dev_key.borrow().is_some() {
            self.show_main();
        } else {
            self.win.close();
        }
    }

    fn show_main(self: &Rc<Self>) {
        self.app_idx.set(None);
        if self.dev_key.take().is_some() {
            self.stop_aap();
        }
        self.stack.set_visible_child_name("main");
        self.win.header().set_title("Sound");
    }

    /// the open app's page from what refresh() found; the app gone (it stopped), back to the list
    fn update_app(self: &Rc<Self>) {
        let Some(idx) = self.app_idx.get() else { return };
        let Some(st) = self.streams.borrow().get(&idx).cloned() else {
            self.show_main();
            return;
        };
        self.win.header().set_title(&st.name);
        self.app_row.update("Volume", &st.detail, Some(&st.icon), st.volume, st.muted, st.corked);
        let outs = self.outputs.borrow().clone();
        self.app_note.set_text(&app_note(&st.name, outs.len()));
        let sel = output_index(&outs, Some(&st.sink));
        let sig: Vec<String> = outs.iter().map(|o| format!("{}\t{}\t{}", o.0, o.1, o.2)).collect();
        let picking = self.app_picked.get().is_some_and(|t| t.elapsed() < ROUTE_HOLD);
        let rebuild = match &*self.app_radio.borrow() {
            Some((r, was)) => *was != sig || (!picking && r.selected() != sel),
            None => true,
        };
        if !rebuild || outs.is_empty() {
            return;
        }
        if let Some((old, _)) = self.app_radio.take() {
            self.app_out_inner.remove(&old);
        }
        let opts: Vec<(&str, &str)> = outs.iter().map(|o| (o.1.as_str(), o.2.as_str())).collect();
        let radio = WaterRadio::new("Play on", &opts, sel);
        radio.set_hexpand(true);
        let w = Rc::downgrade(self);
        radio.connect_changed(move |_, i| {
            if let Some(m) = w.upgrade() {
                m.route_app(i)
            }
        });
        self.app_out_inner.prepend(&radio);
        *self.app_radio.borrow_mut() = Some((radio, sig));
        redraw_moved(&self.app_out_inner);
    }

    /// the open app alone to output i (WirePlumber remembers it for the app)
    fn route_app(self: &Rc<Self>, i: usize) {
        let (Some(idx), Some((sink, _, _))) = (self.app_idx.get(), self.outputs.borrow().get(i).cloned()) else { return };
        self.app_picked.set(Some(Instant::now()));
        run_async(strings(&[PACTL, "move-sink-input", &idx.to_string(), &sink]));
    }

    fn schedule_refresh(self: &Rc<Self>) {
        if self.refresh_timer.borrow().is_some() {
            return;
        }
        let w = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(Duration::from_millis(REFRESH_DELAY_MS), move || {
            if let Some(m) = w.upgrade() {
                m.refresh()
            }
        });
        *self.refresh_timer.borrow_mut() = Some(id);
    }

    fn start_subscriber(self: &Rc<Self>) {
        let mut c = Command::new(PACTL);
        c.arg("subscribe").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
        let child = match die_with_parent(&mut c).spawn() {
            Ok(ch) => ch,
            Err(_) => {
                self.retry_subscriber_later();
                return;
            }
        };
        let fd = child.stdout.as_ref().unwrap().as_raw_fd();
        unsafe {
            let fl = libc::fcntl(fd, libc::F_GETFL);
            libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK);
        }
        *self.subscriber.borrow_mut() = Some(child);
        self.sub_buf.borrow_mut().clear();
        let w = Rc::downgrade(self);
        glib::unix_fd_add_local(fd, glib::IOCondition::IN | glib::IOCondition::HUP, move |_, _| match w.upgrade() {
            Some(m) => m.on_events(),
            None => glib::ControlFlow::Break,
        });
    }

    fn retry_subscriber_later(self: &Rc<Self>) {
        let w = Rc::downgrade(self);
        glib::timeout_add_seconds_local_once(2, move || {
            if let Some(m) = w.upgrade() {
                m.start_subscriber();
                m.refresh();
            }
        });
    }

    /// "Event 'change' on sink-input #49", "... on sink #30", "... on server"
    fn on_events(self: &Rc<Self>) -> glib::ControlFlow {
        let mut eof = false;
        {
            let mut sub = self.subscriber.borrow_mut();
            let Some(child) = sub.as_mut() else { return glib::ControlFlow::Break };
            let out = child.stdout.as_mut().unwrap();
            let mut chunk = [0u8; 4096];
            loop {
                match out.read(&mut chunk) {
                    Ok(0) => {
                        eof = true;
                        break;
                    }
                    Ok(n) => self.sub_buf.borrow_mut().extend_from_slice(&chunk[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => {
                        eof = true;
                        break;
                    }
                }
            }
        }
        let mut any = false;
        {
            let mut buf = self.sub_buf.borrow_mut();
            while let Some(nl) = buf.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = buf.drain(..=nl).collect();
                let line = String::from_utf8_lossy(&line);
                any |= line.contains(" sink") || line.contains("server");
            }
        }
        if any {
            self.schedule_refresh();
        }
        if eof {
            // sound server restarted or went away: reconnect
            if let Some(mut child) = self.subscriber.take() {
                let _ = child.wait();
            }
            self.win.header().set_subtitle(Some("reconnecting…"));
            self.retry_subscriber_later();
            return glib::ControlFlow::Break;
        }
        glib::ControlFlow::Continue
    }

    // ---- Bluetooth ----

    /// follow bluetoothd's devices (connected or not, for audio or not); no bus, no BlueZ:
    /// the sinks alone
    fn start_bluez(self: &Rc<Self>) {
        let w = Rc::downgrade(self);
        gio::bus_get(gio::BusType::System, gio::Cancellable::NONE, move |r| {
            let (Some(m), Ok(conn)) = (w.upgrade(), r) else { return };
            let w = Rc::downgrade(&m);
            conn.signal_subscribe(Some(BLUEZ), Some(BT_OBJECTS), Some("InterfacesAdded"), Some("/"), None, gio::DBusSignalFlags::NONE, move |_, _, _, _, _, p| {
                if let (Some(m), Some(path), Some(props)) = (w.upgrade(), p.child_value(0).str(), device_props(&p.child_value(1))) {
                    m.bt_devices.borrow_mut().entry(path.to_string()).or_default().apply(&props);
                    m.update_bluetooth();
                }
            });
            let w = Rc::downgrade(&m);
            conn.signal_subscribe(Some(BLUEZ), Some(BT_OBJECTS), Some("InterfacesRemoved"), Some("/"), None, gio::DBusSignalFlags::NONE, move |_, _, _, _, _, p| {
                let gone: Vec<String> = p.child_value(1).get().unwrap_or_default();
                if let (Some(m), Some(path)) = (w.upgrade(), p.child_value(0).str()) {
                    if gone.iter().any(|i| i == BT_DEVICE) {
                        m.bt_devices.borrow_mut().remove(path);
                        m.update_bluetooth();
                    }
                }
            });
            let w = Rc::downgrade(&m);
            conn.signal_subscribe(Some(BLUEZ), Some(BT_PROPS), Some("PropertiesChanged"), None, Some(BT_DEVICE), gio::DBusSignalFlags::NONE, move |_, _, path, _, _, p| {
                let Some(m) = w.upgrade() else { return };
                if p.child_value(0).str() != Some(BT_DEVICE) {
                    return;
                }
                if let Some(dev) = m.bt_devices.borrow_mut().get_mut(path) {
                    dev.apply(&p.child_value(1));
                }
                m.update_bluetooth();
            });
            // bluetoothd (re)starting: load everything again; stopping: nothing is connected
            let w = Rc::downgrade(&m);
            conn.signal_subscribe(Some("org.freedesktop.DBus"), Some("org.freedesktop.DBus"), Some("NameOwnerChanged"), None, Some(BLUEZ), gio::DBusSignalFlags::NONE, move |_, _, _, _, _, p| {
                let Some(m) = w.upgrade() else { return };
                m.bt_devices.borrow_mut().clear();
                if p.child_value(2).str().is_some_and(|o| !o.is_empty()) {
                    m.load_bluez();
                }
                m.update_bluetooth();
            });
            *m.bt_conn.borrow_mut() = Some(conn);
            m.load_bluez();
        });
    }

    fn load_bluez(self: &Rc<Self>) {
        let Some(conn) = self.bt_conn.borrow().clone() else { return };
        let w = Rc::downgrade(self);
        conn.call(Some(BLUEZ), "/", BT_OBJECTS, "GetManagedObjects", None, None, gio::DBusCallFlags::NONE, 10_000, gio::Cancellable::NONE, move |r| {
            let (Some(m), Ok(v)) = (w.upgrade(), r) else { return };
            let objs = v.child_value(0);
            let mut devs = m.bt_devices.borrow_mut();
            for i in 0..objs.n_children() {
                let e = objs.child_value(i);
                if let (Some(path), Some(props)) = (e.child_value(0).str(), device_props(&e.child_value(1))) {
                    devs.entry(path.to_string()).or_default().apply(&props);
                }
            }
            drop(devs);
            m.update_bluetooth();
        });
    }

    /// a row per Bluetooth sink, and per connected audio device without one; the section only
    /// with rows
    fn update_bluetooth(self: &Rc<Self>) {
        let mut want: BTreeMap<String, (String, String, Option<(String, i32, bool)>)> = BTreeMap::new();
        let plugin = std::path::Path::new(SPA_BLUEZ).exists();
        for d in self.bt_devices.borrow().values().filter(|d| d.connected && d.audio && !d.address.is_empty()) {
            let name = if d.name.is_empty() { d.address.clone() } else { d.name.clone() };
            want.insert(d.address.to_uppercase(), (name, bt_no_sink_detail(plugin).to_string(), None));
        }
        for s in self.bt_sinks.borrow().iter() {
            let key = if s.address.is_empty() { s.sink.clone() } else { s.address.clone() };
            // BlueZ's name (the alias the user gave it) over PipeWire's
            let name = want.get(&key).map(|w| w.0.clone()).unwrap_or_else(|| s.name.clone());
            want.insert(key, (name, s.detail.clone(), Some((s.sink.clone(), s.volume, s.muted))));
        }

        let gone: Vec<String> = self.bt_rows.borrow().keys().filter(|k| !want.contains_key(*k)).cloned().collect();
        if !gone.is_empty() || want.keys().any(|k| !self.bt_rows.borrow().contains_key(k)) {
            redraw_moved(&self.page); // the rows under them move
        }
        for k in gone {
            if let Some(r) = self.bt_rows.borrow_mut().remove(&k) {
                self.bt_list.remove(&r.lrow);
            }
        }
        for (key, (name, detail, sink)) in &want {
            if !self.bt_rows.borrow().contains_key(key) {
                let target: Rc<RefCell<Option<String>>> = Rc::default();
                let (t, t2, w) = (target.clone(), target.clone(), Rc::downgrade(self));
                let key2 = key.clone();
                let row = VolumeRow::new(
                    move |v| {
                        if let (Some(m), Some(sink)) = (w.upgrade(), t.borrow().clone()) {
                            m.queue(&format!("bt{key2}"), Action::Pactl(strings(&["set-sink-volume", &sink, &format!("{v}%")])))
                        }
                    },
                    move || {
                        if let Some(sink) = t2.borrow().clone() {
                            run_async(strings(&[PACTL, "set-sink-mute", &sink, "toggle"]))
                        }
                    },
                    true,
                    Some(Box::new({
                        let (w, key) = (Rc::downgrade(self), key.clone());
                        move || {
                            if let Some(m) = w.upgrade() {
                                m.open_device(&key)
                            }
                        }
                    })),
                );
                row.icon.set_icon_name(Some("audio-headphones"));
                let lrow = gtk::ListBoxRow::new();
                lrow.set_activatable(false);
                lrow.set_child(Some(&row.root));
                // in address order, as the map
                let pos = self.bt_rows.borrow().keys().filter(|k| *k < key).count();
                self.bt_list.insert(&lrow, pos as i32);
                self.bt_rows.borrow_mut().insert(key.clone(), BtRow { lrow, row, sink: target });
            }
            let rows = self.bt_rows.borrow();
            let r = &rows[key];
            *r.sink.borrow_mut() = sink.as_ref().map(|s| s.0.clone());
            let (volume, muted) = sink.as_ref().map(|s| (s.1, s.2)).unwrap_or((0, false));
            r.row.update(name, detail, None, volume, muted, false);
            r.row.slider.set_sensitive(sink.is_some());
            r.row.mute.set_sensitive(sink.is_some());
            set_class(&r.row.root, "paused", sink.is_none());
        }
        self.bt_section.set_visible(!want.is_empty());
        *self.bt_state.borrow_mut() = want;
        self.update_outputs();
        self.update_device();
    }

    // ---- a Bluetooth device's own page ----

    fn dev_sink(&self) -> Option<String> {
        let key = self.dev_key.borrow().clone()?;
        self.bt_state.borrow().get(&key)?.2.as_ref().map(|s| s.0.clone())
    }

    fn dev_device(&self) -> Option<BtDevice> {
        let key = self.dev_key.borrow().clone()?;
        self.bt_devices.borrow().values().find(|d| d.address.eq_ignore_ascii_case(&key)).cloned()
    }

    fn open_device(self: &Rc<Self>, key: &str) {
        *self.dev_key.borrow_mut() = Some(key.to_string());
        self.dev_row.shown.set(false);
        self.noise.set(None);
        self.battery.borrow_mut().clear();
        if let Some(r) = self.dev_radio.take() {
            self.dev_noise_inner.remove(&r);
        }
        let aap = self.dev_device().is_some_and(|d| d.aap);
        self.dev_noise.set_visible(aap);
        if aap {
            self.dev_note.set_text("Connecting to them…");
            self.start_aap(key);
        }
        self.update_device();
        self.stack.set_visible_child_name("device");
    }

    /// the open device's page; the device gone, back to the list
    fn update_device(self: &Rc<Self>) {
        let Some(key) = self.dev_key.borrow().clone() else { return };
        let Some((name, detail, sink)) = self.bt_state.borrow().get(&key).cloned() else {
            self.show_main();
            return;
        };
        self.win.header().set_title(&name);
        let battery = self.battery.borrow().clone();
        let (volume, muted) = sink.as_ref().map(|s| (s.1, s.2)).unwrap_or((0, false));
        self.dev_row.update("Volume", if battery.is_empty() { &detail } else { &battery }, None, volume, muted, sink.is_none());
        self.dev_row.slider.set_sensitive(sink.is_some());
        self.dev_row.mute.set_sensitive(sink.is_some());
    }

    /// AAP to the device, off the main thread; then its packets, a second at a time, until the
    /// page closes or the link drops
    fn start_aap(self: &Rc<Self>, address: &str) {
        self.aap_fd.take();
        let link = self.aap_gen.get() + 1;
        self.aap_gen.set(link);
        let (w, address) = (Rc::downgrade(self), address.to_string());
        glib::MainContext::default().spawn_local(async move {
            let r = gio::spawn_blocking(move || aap::connect(&address)).await;
            let Some(m) = w.upgrade() else { return };
            if m.aap_gen.get() != link {
                return; // the page closed meanwhile (the link closes with fd)
            }
            let fd = match r {
                Ok(Ok(fd)) => Arc::new(fd),
                Ok(Err(e)) => {
                    m.dev_note.set_text(&format!("Couldn't reach them for noise control ({e})."));
                    return;
                }
                Err(_) => return,
            };
            *m.aap_fd.borrow_mut() = Some(fd.clone());
            m.dev_note.set_text("Also the stem: press and hold to switch.");
            drop(m);
            loop {
                let f = fd.clone();
                let r = gio::spawn_blocking(move || aap::recv(&f)).await;
                let Some(m) = w.upgrade() else { return };
                if m.aap_gen.get() != link {
                    return;
                }
                match r {
                    Ok(Ok(Some(p))) => m.on_aap(&p),
                    Ok(Ok(None)) => {}
                    _ => {
                        m.aap_fd.take();
                        m.dev_note.set_text("Lost the link for noise control.");
                        return;
                    }
                }
            }
        });
    }

    fn stop_aap(&self) {
        self.aap_gen.set(self.aap_gen.get() + 1);
        self.aap_fd.take(); // closes once its reader's second is up
    }

    fn on_aap(self: &Rc<Self>, p: &[u8]) {
        match aap::parse(p) {
            Some(aap::Event::Noise(mode)) => {
                self.noise.set(Some(mode));
                self.update_noise();
            }
            Some(aap::Event::Battery(parts)) => {
                *self.battery.borrow_mut() = aap::battery_text(&parts);
                self.update_device();
            }
            None => {}
        }
    }

    /// the noise control radio at the AirPods' mode; built again when they change it (the stem),
    /// not while a pick is on its way
    fn update_noise(self: &Rc<Self>) {
        let Some(mode) = self.noise.get() else { return };
        let Some(sel) = NOISE_MODES.iter().position(|m| m.0 == mode) else { return };
        let picking = self.noise_picked.get().is_some_and(|t| t.elapsed() < NOISE_HOLD);
        if self.dev_radio.borrow().as_ref().is_some_and(|r| r.selected() == sel || picking) {
            return;
        }
        if let Some(r) = self.dev_radio.take() {
            self.dev_noise_inner.remove(&r);
        }
        let opts: Vec<(&str, &str)> = NOISE_MODES.iter().map(|m| (m.1, m.2)).collect();
        let radio = WaterRadio::new("Listening mode", &opts, sel);
        radio.set_hexpand(true);
        let w = Rc::downgrade(self);
        radio.connect_changed(move |_, i| {
            if let Some(m) = w.upgrade() {
                m.set_noise(i)
            }
        });
        self.dev_noise_inner.prepend(&radio);
        *self.dev_radio.borrow_mut() = Some(radio);
        redraw_moved(&self.dev_noise_inner);
    }

    fn set_noise(self: &Rc<Self>, i: usize) {
        let mode = NOISE_MODES[i].0;
        self.noise_picked.set(Some(Instant::now()));
        self.noise.set(Some(mode));
        if let Some(fd) = self.aap_fd.borrow().as_ref()
            && let Err(e) = aap::send(fd, &aap::noise_packet(mode))
        {
            self.dev_note.set_text(&format!("Couldn't tell them ({e})."));
        }
    }

    /// the Output radio: the phone and each Bluetooth sink, the default chosen; built again when
    /// they change, or when the default moves by itself (not while a pick is under way)
    fn update_outputs(self: &Rc<Self>) {
        let mut outs: Vec<(String, String, String)> = Vec::new();
        if let Some(p) = self.phone.borrow().clone() {
            // Linux 4.14: the headphones share the speaker's sink (titan-speakerd switches)
            let shared = headphones_active() && !self.wired.get();
            let (name, note) = if shared { ("Headphones", "Wired, in the jack") } else { ("Phone speaker", "The loudspeaker") };
            outs.push((p, name.into(), note.into()));
        }
        if self.wired.get() {
            outs.push((WIRED_SINK.into(), "Headphones".into(), "Wired, in the jack".into()));
        }
        let devs = self.bt_devices.borrow();
        for s in self.bt_sinks.borrow().iter() {
            // BlueZ's name (the alias the user gave it) over PipeWire's
            let name = devs.values().find(|d| !s.address.is_empty() && d.address.eq_ignore_ascii_case(&s.address) && !d.name.is_empty()).map(|d| d.name.clone()).unwrap_or_else(|| s.name.clone());
            outs.push((s.sink.clone(), name, s.detail.clone()));
        }
        drop(devs);
        let show = outs.len() > 1;
        if show != self.output_section.is_visible() {
            redraw_moved(&self.page);
        }
        self.output_section.set_visible(show);
        let sel = output_index(&outs, self.default.borrow().as_deref());
        let sig: Vec<String> = outs.iter().map(|o| format!("{}\t{}\t{}", o.0, o.1, o.2)).collect();
        let picking = self.picked.get().is_some_and(|t| t.elapsed() < ROUTE_HOLD);
        let rebuild = match &*self.output_radio.borrow() {
            Some((r, was)) => *was != sig || (!picking && r.selected() != sel),
            None => true,
        };
        *self.outputs.borrow_mut() = outs.clone();
        if !show || !rebuild {
            return;
        }
        if let Some((old, _)) = self.output_radio.take() {
            self.output_inner.remove(&old);
            redraw_moved(&self.page); // the radio's height follows its rows
        }
        let opts: Vec<(&str, &str)> = outs.iter().map(|o| (o.1.as_str(), o.2.as_str())).collect();
        let radio = WaterRadio::new("Play sound on", &opts, sel);
        radio.set_hexpand(true);
        let w = Rc::downgrade(self);
        radio.connect_changed(move |_, i| {
            if let Some(m) = w.upgrade() {
                m.route_to(i)
            }
        });
        self.output_inner.append(&radio);
        *self.output_radio.borrow_mut() = Some((radio, sig));
    }

    /// play on output i: PipeWire's default sink, and the apps following the default moved there
    fn route_to(self: &Rc<Self>, i: usize) {
        let outs = self.outputs.borrow().clone();
        let Some((sink, _, _)) = outs.get(i).cloned() else { return };
        self.picked.set(Some(Instant::now()));
        let mut cmds = vec![strings(&[PACTL, "set-default-sink", &sink])];
        // the apps on the old default follow it; one sent elsewhere stays
        let was = output_index(&outs, self.default.borrow().as_deref());
        let to = output_index(&outs, Some(&sink));
        for (idx, st) in self.streams.borrow().iter() {
            if was != to && output_index(&outs, Some(&st.sink)) == was {
                cmds.push(strings(&[PACTL, "move-sink-input", &idx.to_string(), &sink]));
            }
        }
        // in order, off the main thread; the change events refresh the window
        std::thread::spawn(move || {
            for c in cmds {
                let _ = Command::new(&c[0]).args(&c[1..]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
            }
        });
    }

    // ---- changing ----

    fn queue(self: &Rc<Self>, key: &str, action: Action) {
        {
            let mut p = self.pending.borrow_mut();
            match p.iter_mut().find(|(k, _)| k == key) {
                Some(slot) => slot.1 = action,
                None => p.push((key.to_string(), action)),
            }
        }
        if self.set_timer.borrow().is_some() {
            return;
        }
        let w = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(Duration::from_millis(SET_DELAY_MS), move || {
            if let Some(m) = w.upgrade() {
                m.flush()
            }
        });
        *self.set_timer.borrow_mut() = Some(id);
    }

    fn flush(self: &Rc<Self>) {
        self.set_timer.take();
        let actions: Vec<(String, Action)> = self.pending.borrow_mut().drain(..).collect();
        for (_, action) in actions {
            match action {
                Action::Pactl(args) => run_async([vec![PACTL.to_string()], args].concat()),
                Action::Speaker(level) => set_speaker_level(level),
                Action::Earpiece(db) => self.set_earpiece_level(db),
            }
        }
    }

    fn set_master_volume(self: &Rc<Self>, value: i32) {
        let level = water::round_half_even(value as f64 * VOL_MAX as f64 / 100.0) as i32;
        self.queue("master", Action::Speaker(level));
    }

    fn toggle_master_mute(&self) {
        let level = read_level(VOL_FILE, VOL_DEFAULT);
        if level > 0 {
            write_level(level, VOL_UNMUTE);
            set_speaker_level(0);
        } else {
            let back = read_level(VOL_UNMUTE, VOL_DEFAULT);
            set_speaker_level(if back > 0 { back } else { VOL_DEFAULT });
        }
    }

    /// off the main thread (a socket round trip to titan-ims), the answer back in the row
    fn set_earpiece_level(self: &Rc<Self>, db: i32) {
        let w = Rc::downgrade(self);
        glib::MainContext::default().spawn_local(async move {
            let reply = gio::spawn_blocking(move || set_earpiece(db)).await.ok().flatten();
            if let Some(m) = w.upgrade() {
                m.earpiece.detail.set_text(&earpiece_detail(reply.as_ref(), db));
            }
        });
    }

    fn on_quit(&self) {
        if let Some(mut child) = self.subscriber.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// `titan-mixer --aap ADDRESS [MODE]`: the AirPods link without the window (a check of the AAP
/// code on the phone): reports the noise control and batteries for 3 s; with MODE (1-4), sets
/// it and reports again
fn aap_check(address: &str, mode: Option<u8>) -> glib::ExitCode {
    let fd = match aap::connect(address) {
        Ok(fd) => fd,
        Err(e) => {
            eprintln!("aap: {e}");
            return glib::ExitCode::FAILURE;
        }
    };
    let report = |secs: u64| {
        let end = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < end {
            match aap::recv(&fd) {
                Ok(Some(p)) => match aap::parse(&p) {
                    Some(aap::Event::Noise(m)) => println!("noise control {m}"),
                    Some(aap::Event::Battery(b)) => println!("battery {}", aap::battery_text(&b)),
                    None => {}
                },
                Ok(None) => {}
                Err(e) => {
                    println!("link: {e}");
                    return;
                }
            }
        }
    };
    report(3);
    if let Some(m) = mode {
        let _ = aap::send(&fd, &aap::noise_packet(m)).map_err(|e| eprintln!("send: {e}"));
        println!("sent {m}");
        report(3);
    }
    glib::ExitCode::SUCCESS
}

fn main() -> glib::ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--aap") {
        return match args.get(2) {
            Some(a) => aap_check(a, args.get(3).and_then(|m| m.parse().ok())),
            None => glib::ExitCode::FAILURE,
        };
    }
    app::run("org.titanpocket.mixer", Some("titan-mixer"), |app| {
        let m = Mixer::new(app);
        m.start();
        // the window holds the app (its widgets hold only weak references to it)
        let win = m.win.clone();
        unsafe { win.set_data("titan-mixer", m) };
        win
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn amp_curve_matches_powerkey() {
        assert_eq!(amp_value(0), 0);
        assert_eq!(amp_value(VOL_MAX), VOL_MAX);
        assert_eq!(amp_value(160), 200); // 224 - 84 * (64 / 224) = 200
        assert_eq!(amp_value(1), 140);
    }

    #[test]
    fn percent_takes_the_loudest_channel() {
        let v = json!({"front-left": {"value": 32768}, "front-right": {"value": 65536}});
        assert_eq!(percent(Some(&v)), 100);
        assert_eq!(percent(Some(&json!({"mono": {"value": 32768}}))), 50);
        assert_eq!(percent(None), 0);
    }

    #[test]
    fn levels_clamp() {
        assert_eq!(parse_level("300\n"), Some(VOL_MAX));
        assert_eq!(parse_level("-4"), Some(0));
        assert_eq!(parse_level("x"), None);
        assert_eq!(parse_earpiece("12"), Some(EAR_HI));
        assert_eq!(parse_earpiece("-14\n"), Some(EAR_LO));
        assert_eq!(parse_earpiece("-3"), Some(-3));
    }

    #[test]
    fn earpiece_replies() {
        let r = volume_reply("{\"ev\": \"call\"}\n{\"ev\": \"volume\", \"handled\": true, \"db\": -3, \"live\": true}\n");
        assert_eq!(earpiece_detail(r.as_ref(), -3), "Calls · this call now at -3 dB");
        let r = volume_reply("{\"ev\": \"volume\", \"handled\": true, \"db\": 2, \"live\": false}\n");
        assert_eq!(earpiece_detail(r.as_ref(), 2), EAR_DETAIL);
        assert!(earpiece_detail(None, 0).contains("not running"));
        assert_eq!(earpiece_detail(volume_reply("{\"ev\": \"volume\", \"live\": true, \"db\": 4}").as_ref(), 0), "Calls · this call now at +4 dB");
    }

    #[test]
    fn bluetooth_sinks() {
        let p = json!({"device.api": "bluez5", "api.bluez5.address": "aa:bb:cc:dd:ee:ff", "device.description": "WH-1000XM4",
                       "api.bluez5.profile": "a2dp-sink", "api.bluez5.codec": "aac"});
        assert_eq!(bt_sink_text(&p), ("AA:BB:CC:DD:EE:FF".into(), "WH-1000XM4".into(), "Bluetooth · music · AAC".into()));
        let p = json!({"api.bluez5.address": "11:22:33:44:55:66", "api.bluez5.profile": "headset-head-unit"});
        assert_eq!(bt_sink_text(&p).2, "Bluetooth · headset");
        assert_eq!(bt_sink_text(&json!({"device.description": "(null)"})).1, "Bluetooth");
        assert!(is_audio(&["0000110B-0000-1000-8000-00805F9B34FB".into()]));
        assert!(is_audio(&["0000111e-0000-1000-8000-00805f9b34fb".into()]));
        assert!(!is_audio(&["00001124-0000-1000-8000-00805f9b34fb".into(), "0000110a-0000-1000-8000-00805f9b34fb".into()]));
    }

    #[test]
    fn bluetooth_device_props() {
        let dict = |kv: &[(&str, glib::Variant)]| kv.iter().map(|(k, v)| (k.to_string(), v.clone())).collect::<HashMap<String, glib::Variant>>().to_variant();
        let props = dict(&[
            ("Address", "AA:BB:CC:DD:EE:FF".to_variant()),
            ("Name", "Speaker".to_variant()),
            ("Alias", "Kitchen".to_variant()),
            ("Connected", true.to_variant()),
            ("UUIDs", vec!["0000110b-0000-1000-8000-00805f9b34fb".to_string()].to_variant()),
        ]);
        let mut d = BtDevice::default();
        d.apply(&props);
        assert_eq!(d, BtDevice { address: "AA:BB:CC:DD:EE:FF".into(), name: "Kitchen".into(), connected: true, audio: true, aap: false });
        d.apply(&dict(&[("Connected", false.to_variant())]));
        assert!(!d.connected);
    }

    #[test]
    fn outputs() {
        assert_eq!(phone_sink(&["titan-speaker", "titan-speaker-limited", "bluez_output.x.1"]), Some("titan-speaker-limited".into()));
        assert_eq!(phone_sink(&["titan-speaker"]), Some("titan-speaker".into()));
        assert_eq!(phone_sink(&["bluez_output.x.1"]), None);
        let o = |s: &str| (s.to_string(), String::new(), String::new());
        let outs = [o("titan-speaker-limited"), o("bluez_output.a.1"), o("bluez_output.b.1")];
        assert_eq!(output_index(&outs, Some("bluez_output.b.1")), 2);
        assert_eq!(output_index(&outs, Some("titan-speaker")), 0); // the direct sink is the phone too
        assert_eq!(output_index(&outs, Some("gone")), 0);
        assert_eq!(output_index(&outs, None), 0);
        let named = [("titan-speaker-limited".to_string(), "Phone speaker".to_string(), String::new()), ("bluez_output.a.1".into(), "AirPods".into(), String::new())];
        assert_eq!(row_detail("99.5 MHz", &named, "bluez_output.a.1"), "99.5 MHz · on AirPods");
        assert_eq!(row_detail("", &named, "titan-speaker"), "on Phone speaker");
        assert_eq!(row_detail("x", &named[..1], "titan-speaker"), "x");
    }

    #[test]
    fn aap_packets() {
        assert_eq!(aap::parse(&[4, 0, 4, 0, 9, 0, 0x0d, 3, 0, 0, 0]), Some(aap::Event::Noise(3)));
        assert_eq!(aap::parse(&[4, 0, 4, 0, 9, 0, 0x28, 2, 0, 0, 0]), None);
        assert_eq!(aap::noise_packet(2), [4, 0, 4, 0, 9, 0, 0x0d, 2, 0, 0, 0]);
        let bat = [4, 0, 4, 0, 4, 0, 3, 4, 1, 95, 2, 1, 2, 1, 96, 2, 1, 8, 1, 0, 4, 1];
        let Some(aap::Event::Battery(parts)) = aap::parse(&bat) else { panic!() };
        assert_eq!(parts, vec![(4, 95, 2), (2, 96, 2), (8, 0, 4)]);
        assert_eq!(aap::battery_text(&parts), "Left 95 % · Right 96 %");
        assert_eq!(aap::battery_text(&[(8, 40, 1), (2, 50, 2)]), "Right 50 % · Case 40 %, charging");
        assert_eq!(aap::parse(&[1, 0, 4, 0, 9, 0, 0x0d, 3]), None);
    }

    #[test]
    fn stream_rows() {
        let p = json!({"application.name": "Firefox", "media.name": "Playback"});
        assert_eq!(stream_text(&p, false), ("Firefox".into(), "".into()));
        let p = json!({"node.name": "pw-cat", "media.name": "Phone call"});
        assert_eq!(stream_text(&p, true), ("pw-cat".into(), "Phone call · paused".into()));
        assert_eq!(stream_text(&json!({}), true), ("Unknown".into(), "paused".into()));
    }
}
