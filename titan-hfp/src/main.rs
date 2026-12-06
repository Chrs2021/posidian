//! titan-hfp: Bluetooth headsets for calls. The phone's side of the Hands-Free Profile (the
//! Audio Gateway), between a headset and titan-ims, which has the calls and their sound.
//!
//! - **The profile:** registered with BlueZ (ProfileManager1, the HFP AG UUID, RFCOMM channel
//!   13); bluetoothd hands over each headset's RFCOMM socket (Profile1.NewConnection).
//! - **The control channel** (at.rs): the service level connection, then the headset's buttons
//!   (answer, decline, hang up, redial, hold, DTMF) become titan-ims commands, and the calls'
//!   states go back as indicators, RING with the number, call waiting, volume.
//! - **The voice link** (sco.rs): opened when a call is up (or dialing) and a headset is
//!   connected, after codec negotiation (mSBC when both sides have it, else CVSD); closed when
//!   the calls end, the user picks another output, or the headset hands the sound back. titan-ims
//!   is told `bt-audio` and moves the call's sound to the BTCVSD PCM (its bt.rs).
//!
//! titan-ims's socket: this sends `bt` (headset name), `bt-audio` and the call commands, and
//! reads its `call`/`status` events, `bt-want` (the dialer's output choice) and `bt-volume`
//! (the volume keys). Runs as root beside bluetoothd (titan-hfp.service).
mod at;
mod sco;

use at::{Act, Call, Phone, Slc};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};
use zbus::zvariant::{ObjectPath, OwnedValue, Value as ZValue};

const IMS: &str = "/run/titan-ims.sock";
const HFP_AG_UUID: &str = "0000111f-0000-1000-8000-00805f9b34fb";
const PROFILE_PATH: &str = "/org/titanpocket/hfp";
const CHANNEL: u16 = 13;
const VERSION: u16 = 0x0107;
const LIBSBC: &str = "/usr/lib/aarch64-linux-gnu/libsbc.so.1";
const RING_EVERY: Duration = Duration::from_secs(3);
/// how long a headset has to agree to the offered codec
const CODEC_WAIT: Duration = Duration::from_secs(3);
/// after a voice link fails to open, before the next try
const RETRY_AFTER: Duration = Duration::from_secs(5);

fn log(s: &str) {
    eprintln!("titan-hfp: {s}");
}

/// from the D-Bus thread
enum Bus {
    New(String, OwnedFd),
    Gone(String),
}

struct Profile {
    tx: Sender<Bus>,
}

#[zbus::interface(name = "org.bluez.Profile1")]
impl Profile {
    fn release(&self) {
        log("bluetoothd released the profile");
    }

    fn new_connection(&self, device: ObjectPath<'_>, fd: zbus::zvariant::OwnedFd, _props: HashMap<String, OwnedValue>) {
        let _ = self.tx.send(Bus::New(device.to_string(), fd.into()));
    }

    fn request_disconnection(&self, device: ObjectPath<'_>) {
        let _ = self.tx.send(Bus::Gone(device.to_string()));
    }
}

/// a voice link that opened, or failed, in its thread
struct ScoDone {
    path: String,
    codec: u8,
    fd: std::io::Result<OwnedFd>,
}

struct Hf {
    path: String,
    addr: [u8; 6],
    name: String,
    rfcomm: std::fs::File,
    slc: Slc,
    sco: Option<OwnedFd>,
    /// the codec of the link that is up
    codec: u8,
    /// a link on its way: +BCS sent (since then), or connecting
    offered: Option<Instant>,
    connecting: bool,
    retry_at: Option<Instant>,
}

struct State {
    conn: zbus::blocking::Connection,
    hfs: Vec<Hf>,
    ims: Option<UnixStream>,
    ims_buf: Vec<u8>,
    ims_retry: Instant,
    phone: Phone,
    /// the user moved the sound off the headset for the calls now up (until they end)
    user_off: bool,
    /// incoming calls already announced (first RING / +CCWA), and the next RING
    rung: Vec<u32>,
    ring_next: Instant,
    battery_next: Instant,
    sco_listen: Option<OwnedFd>,
    sco_tx: Sender<ScoDone>,
    sco_rx: Receiver<ScoDone>,
    wb: bool,
}

/// the battery's charge as HFP's 0-5
fn battery() -> u8 {
    let Ok(dir) = std::fs::read_dir("/sys/class/power_supply") else { return 5 };
    for e in dir.flatten() {
        let p = e.path();
        if std::fs::read_to_string(p.join("type")).is_ok_and(|t| t.trim() == "Battery") {
            if let Some(c) = std::fs::read_to_string(p.join("capacity")).ok().and_then(|c| c.trim().parse::<u32>().ok()) {
                return ((c + 10) / 20).min(5) as u8;
            }
        }
    }
    5
}

fn addr_of(path: &str) -> Option<[u8; 6]> {
    let tail = path.rsplit('/').next()?.strip_prefix("dev_")?;
    sco::parse_addr(&tail.replace('_', ":"))
}

impl State {
    // ---- titan-ims ----

    fn ims_send(&mut self, v: Value) {
        let failed = match self.ims.as_mut() {
            Some(s) => s.write_all(format!("{v}\n").as_bytes()).is_err(),
            None => false,
        };
        if failed {
            self.ims = None;
        }
    }

    fn ims_connect(&mut self) {
        if self.ims.is_some() || Instant::now() < self.ims_retry {
            return;
        }
        self.ims_retry = Instant::now() + Duration::from_secs(3);
        let Ok(s) = UnixStream::connect(IMS) else { return };
        s.set_nonblocking(true).ok();
        self.ims = Some(s);
        self.ims_buf.clear();
        self.ims_send(json!({"cmd": "status"}));
        let name = self.hfs.iter().rev().find(|h| h.slc.up).map(|h| h.name.clone());
        if let Some(name) = name {
            self.ims_send(json!({"cmd": "bt", "headset": name}));
        }
        let audio = self.hfs.iter().find(|h| h.sco.is_some()).map(|h| h.codec);
        if let Some(codec) = audio {
            self.ims_send(json!({"cmd": "bt-audio", "on": true, "codec": codec_name(codec)}));
        }
    }

    fn ims_read(&mut self) {
        let mut buf = [0u8; 4096];
        loop {
            let r = match self.ims.as_mut() {
                Some(s) => s.read(&mut buf),
                None => return,
            };
            match r {
                Ok(0) => {
                    log("titan-ims went away");
                    self.ims = None;
                    return;
                }
                Ok(n) => self.ims_buf.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(_) => {
                    self.ims = None;
                    return;
                }
            }
        }
        while let Some(i) = self.ims_buf.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.ims_buf.drain(..=i).collect();
            if let Ok(v) = serde_json::from_slice::<Value>(&line) {
                self.ims_event(&v);
            }
        }
    }

    fn ims_event(&mut self, v: &Value) {
        let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        match s("ev").as_str() {
            "status" => {
                self.phone.registered = v.get("registered").and_then(Value::as_bool).unwrap_or(false);
                self.phone.calls = v
                    .get("calls")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().map(call_of).collect())
                    .unwrap_or_default();
                self.phone_changed();
            }
            "call" => {
                let c = call_of(v);
                if !c.incoming && c.state == "dialing" && !c.number.is_empty() {
                    self.phone.last_dialed = Some(c.number.clone());
                }
                self.phone.calls.retain(|x| x.id != c.id);
                if c.state != "ended" {
                    self.phone.calls.push(c);
                }
                self.phone.calls.sort_by_key(|c| c.id);
                self.phone_changed();
            }
            "bt-want" => {
                let on = v.get("on").and_then(Value::as_bool).unwrap_or(false);
                self.user_off = !on;
                if on {
                    self.retry_now();
                } else {
                    self.close_audio("the user picked another output");
                }
                self.audio_policy();
            }
            "bt-volume" => {
                let up = v.get("up").and_then(Value::as_bool).unwrap_or(false);
                if let Some(i) = self.audio_hf() {
                    let out = self.hfs[i].slc.volume(up);
                    self.hf_write(i, &out);
                }
            }
            _ => {}
        }
    }

    /// the calls changed: indicators, rings, the voice link
    fn phone_changed(&mut self) {
        self.phone.battery = battery();
        let live: Vec<u32> = self.phone.calls.iter().map(|c| c.id).collect();
        self.rung.retain(|id| live.contains(id));
        if self.phone.calls.is_empty() {
            self.user_off = false;
        }
        for i in 0..self.hfs.len() {
            let out = self.hfs[i].slc.update(&self.phone);
            self.hf_write(i, &out);
        }
        // a new call ringing in: announce it now
        let fresh: Vec<Call> = self.phone.calls.iter().filter(|c| c.incoming && matches!(c.state.as_str(), "incoming" | "waiting") && !self.rung.contains(&c.id)).cloned().collect();
        for c in fresh {
            self.rung.push(c.id);
            self.ring_all(&c, true);
            self.ring_next = Instant::now() + RING_EVERY;
        }
        self.audio_policy();
    }

    fn ring_all(&mut self, c: &Call, first: bool) {
        for i in 0..self.hfs.len() {
            let out = self.hfs[i].slc.ring(c, first);
            self.hf_write(i, &out);
        }
    }

    // ---- headsets ----

    fn hf_write(&mut self, i: usize, out: &str) {
        if out.is_empty() {
            return;
        }
        if self.hfs[i].rfcomm.write_all(out.as_bytes()).is_err() {
            log(&format!("{}: write failed", self.hfs[i].name));
        }
    }

    fn alias(&self, path: &str) -> String {
        zbus::blocking::Proxy::new(&self.conn, "org.bluez", path, "org.bluez.Device1")
            .ok()
            .and_then(|p| p.get_property::<String>("Alias").ok())
            .unwrap_or_else(|| "headset".into())
    }

    fn hf_new(&mut self, path: String, fd: OwnedFd) {
        let Some(addr) = addr_of(&path) else {
            log(&format!("no address in {path}"));
            return;
        };
        self.hf_gone(&path, "connected again");
        let name = self.alias(&path);
        let rfcomm = std::fs::File::from(fd);
        unsafe {
            let fl = libc::fcntl(rfcomm.as_raw_fd(), libc::F_GETFL);
            libc::fcntl(rfcomm.as_raw_fd(), libc::F_SETFL, fl | libc::O_NONBLOCK);
        }
        log(&format!("{name}: connected"));
        self.hfs.push(Hf { path, addr, name, rfcomm, slc: Slc::new(self.wb), sco: None, codec: at::CODEC_CVSD, offered: None, connecting: false, retry_at: None });
    }

    fn hf_gone(&mut self, path: &str, why: &str) {
        let Some(i) = self.hfs.iter().position(|h| h.path == path) else { return };
        let h = self.hfs.remove(i);
        log(&format!("{}: {why}", h.name));
        if h.sco.is_some() {
            self.ims_send(json!({"cmd": "bt-audio", "on": false}));
        }
        if h.slc.up {
            let next = self.hfs.iter().rev().find(|h| h.slc.up).map(|h| h.name.clone()).unwrap_or_default();
            self.ims_send(json!({"cmd": "bt", "headset": next}));
        }
    }

    fn hf_read(&mut self, i: usize) {
        let mut buf = [0u8; 1024];
        let mut data = vec![];
        let mut closed = false;
        loop {
            match self.hfs[i].rfcomm.read(&mut buf) {
                Ok(0) => {
                    closed = true;
                    break;
                }
                Ok(n) => data.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(_) => {
                    closed = true;
                    break;
                }
            }
        }
        if !data.is_empty() {
            let (out, acts) = self.hfs[i].slc.feed(&data, &self.phone);
            self.hf_write(i, &out);
            for a in acts {
                self.act(i, a);
            }
        }
        if closed {
            let path = self.hfs[i].path.clone();
            self.hf_gone(&path, "disconnected");
        }
    }

    fn act(&mut self, i: usize, a: Act) {
        match a {
            Act::Connected => {
                let name = self.hfs[i].name.clone();
                // the headset's codecs (AT+BAC: 1 CVSD, 2 mSBC, 3 LC3-SWB) and features, to know
                // what a given headset could do
                let s = &self.hfs[i].slc;
                log(&format!("{name}: service level connection up, features {:#x}, codecs {:?}{}", s.hf_features, s.hf_codecs, if s.wideband() { ", wideband" } else { "" }));
                self.ims_send(json!({"cmd": "bt", "headset": name}));
                self.audio_policy();
            }
            Act::Answer(id) => self.ims_send(json!({"cmd": "answer", "id": id})),
            Act::Hangup(id) => self.ims_send(json!({"cmd": "hangup", "id": id})),
            Act::Dial(n) => {
                // a call from the headset's button: its sound on the headset
                self.user_off = false;
                self.ims_send(json!({"cmd": "dial", "number": n}));
            }
            Act::Hold(id, on) => self.ims_send(json!({"cmd": "hold", "id": id, "on": on})),
            Act::Swap => self.ims_send(json!({"cmd": "swap"})),
            Act::Merge => self.ims_send(json!({"cmd": "merge"})),
            Act::Dtmf(d) => self.ims_send(json!({"cmd": "dtmf", "digit": d.to_string()})),
            Act::AudioWanted => {
                self.user_off = false;
                self.retry_now();
                self.audio_policy();
                if !self.wants_audio() {
                    log("the headset asked for sound with no call up");
                }
            }
            Act::Codec(c) => {
                self.hfs[i].offered = None;
                self.sco_open(i, c);
            }
            Act::SpeakerGain(_) => {}
        }
    }

    // ---- the voice link ----

    /// a call up, dialing or ringing out, and the user hasn't moved it off the headset
    fn wants_audio(&self) -> bool {
        !self.user_off && self.phone.calls.iter().any(|c| !(c.incoming && matches!(c.state.as_str(), "incoming" | "waiting")))
    }

    /// the headset that has (or should have) the sound: the last one connected
    fn audio_hf(&self) -> Option<usize> {
        self.hfs.iter().rposition(|h| h.sco.is_some()).or_else(|| self.hfs.iter().rposition(|h| h.slc.up))
    }

    fn retry_now(&mut self) {
        self.hfs.iter_mut().for_each(|h| h.retry_at = None);
    }

    fn audio_policy(&mut self) {
        let want = self.wants_audio();
        if !want {
            if self.phone.calls.is_empty() {
                self.close_audio("the calls ended");
            }
            return;
        }
        let Some(i) = self.audio_hf() else { return };
        let h = &self.hfs[i];
        if h.sco.is_some() || h.connecting || h.offered.is_some() || h.retry_at.is_some_and(|t| Instant::now() < t) {
            return;
        }
        match self.hfs[i].slc.offer_codec() {
            Some(out) => {
                self.hfs[i].offered = Some(Instant::now());
                self.hf_write(i, &out);
            }
            None => self.sco_open(i, at::CODEC_CVSD),
        }
    }

    fn sco_open(&mut self, i: usize, codec: u8) {
        let h = &mut self.hfs[i];
        if h.sco.is_some() || h.connecting {
            return;
        }
        h.connecting = true;
        let (path, addr, tx) = (h.path.clone(), h.addr, self.sco_tx.clone());
        log(&format!("{}: opening the voice link ({})", h.name, codec_name(codec)));
        std::thread::spawn(move || {
            let voice = if codec == at::CODEC_MSBC { sco::VOICE_TRANSPARENT } else { sco::VOICE_CVSD };
            let _ = tx.send(ScoDone { path, codec, fd: sco::connect(addr, voice) });
        });
    }

    fn sco_done(&mut self, d: ScoDone) {
        let Some(i) = self.hfs.iter().position(|h| h.path == d.path) else { return };
        self.hfs[i].connecting = false;
        match d.fd {
            Ok(fd) if self.wants_audio() => self.audio_up(i, fd, d.codec),
            Ok(_) => {} // not wanted any more: dropped, so closed
            Err(e) => {
                log(&format!("{}: the voice link failed: {e}", self.hfs[i].name));
                self.hfs[i].retry_at = Some(Instant::now() + RETRY_AFTER);
            }
        }
    }

    fn audio_up(&mut self, i: usize, fd: OwnedFd, codec: u8) {
        unsafe {
            let fl = libc::fcntl(fd.as_raw_fd(), libc::F_GETFL);
            libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, fl | libc::O_NONBLOCK);
        }
        let h = &mut self.hfs[i];
        h.sco = Some(fd);
        h.codec = codec;
        log(&format!("{}: voice link up ({})", h.name, codec_name(codec)));
        self.ims_send(json!({"cmd": "bt-audio", "on": true, "codec": codec_name(codec)}));
    }

    fn close_audio(&mut self, why: &str) {
        let mut any = false;
        for h in self.hfs.iter_mut() {
            h.offered = None;
            h.slc.pending_codec = None;
            if h.sco.take().is_some() {
                log(&format!("{}: voice link closed: {why}", h.name));
                any = true;
            }
        }
        if any {
            self.ims_send(json!({"cmd": "bt-audio", "on": false}));
        }
    }

    /// the link went from the headset's side (its button hands the sound back to the phone)
    fn sco_closed(&mut self, i: usize) {
        if self.hfs[i].sco.take().is_some() {
            log(&format!("{}: the headset closed the voice link", self.hfs[i].name));
            if !self.phone.calls.is_empty() {
                self.user_off = true;
            }
            self.ims_send(json!({"cmd": "bt-audio", "on": false}));
        }
    }

    fn sco_drain(&mut self, i: usize) {
        // sound shouldn't come through the socket here; read it away (and say so once)
        let Some(fd) = self.hfs[i].sco.as_ref() else { return };
        let mut buf = [0u8; 512];
        let n = unsafe { libc::read(fd.as_raw_fd(), buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
        if n == 0 {
            self.sco_closed(i);
        }
    }

    fn sco_accept(&mut self) {
        let Some(l) = self.sco_listen.as_ref() else { return };
        let Ok((fd, addr)) = sco::accept(l) else { return };
        match self.hfs.iter().position(|h| h.addr == addr && h.slc.up) {
            Some(i) if self.hfs[i].sco.is_none() => {
                self.user_off = false;
                let codec = self.hfs[i].slc.codec;
                self.audio_up(i, fd, codec);
            }
            _ => log("a voice link from a device without a service level connection: refused"),
        }
    }

    // ---- timers ----

    fn tick(&mut self) {
        let now = Instant::now();
        if now >= self.ring_next {
            self.ring_next = now + RING_EVERY;
            let ringing: Vec<Call> = self.phone.calls.iter().filter(|c| c.incoming && c.state == "incoming").cloned().collect();
            for c in ringing {
                self.ring_all(&c, false);
            }
        }
        if now >= self.battery_next {
            self.battery_next = now + Duration::from_secs(60);
            self.phone.battery = battery();
            for i in 0..self.hfs.len() {
                let out = self.hfs[i].slc.update(&self.phone);
                self.hf_write(i, &out);
            }
        }
        // a headset that never answered +BCS: CVSD without asking again
        let late: Vec<usize> = (0..self.hfs.len()).filter(|&i| self.hfs[i].offered.is_some_and(|t| now - t > CODEC_WAIT)).collect();
        for i in late {
            log(&format!("{}: no answer to the codec offer: CVSD", self.hfs[i].name));
            self.hfs[i].offered = None;
            self.hfs[i].slc.pending_codec = None;
            self.sco_open(i, at::CODEC_CVSD);
        }
        if self.hfs.iter().any(|h| h.retry_at.is_some_and(|t| now >= t)) {
            self.hfs.iter_mut().for_each(|h| {
                if h.retry_at.is_some_and(|t| now >= t) {
                    h.retry_at = None;
                }
            });
            self.audio_policy();
        }
        self.ims_connect();
    }
}

fn codec_name(c: u8) -> &'static str {
    if c == at::CODEC_MSBC { "msbc" } else { "cvsd" }
}

fn call_of(v: &Value) -> Call {
    Call {
        id: v.get("id").and_then(Value::as_u64).unwrap_or(0) as u32,
        state: v.get("state").and_then(Value::as_str).unwrap_or("").into(),
        incoming: v.get("dir").and_then(Value::as_str) == Some("in"),
        number: v.get("number").and_then(Value::as_str).unwrap_or("").into(),
    }
}

fn register(conn: &zbus::blocking::Connection, wb: bool) -> zbus::Result<()> {
    let pm = zbus::blocking::Proxy::new(conn, "org.bluez", "/org/bluez", "org.bluez.ProfileManager1")?;
    let mut opts: HashMap<&str, ZValue> = HashMap::new();
    opts.insert("Name", ZValue::from("Hands-Free Voice gateway"));
    opts.insert("Role", ZValue::from("server"));
    opts.insert("Channel", ZValue::from(CHANNEL));
    opts.insert("Version", ZValue::from(VERSION));
    opts.insert("Features", ZValue::from(at::sdp_features(wb)));
    opts.insert("RequireAuthentication", ZValue::from(true));
    opts.insert("AutoConnect", ZValue::from(true));
    pm.call_method("RegisterProfile", &(ObjectPath::try_from(PROFILE_PATH)?, HFP_AG_UUID, opts))?;
    Ok(())
}

fn main() {
    let wb = std::path::Path::new(LIBSBC).exists();
    let (bus_tx, bus_rx) = channel::<Bus>();
    let conn = match zbus::blocking::connection::Builder::system().and_then(|b| b.serve_at(PROFILE_PATH, Profile { tx: bus_tx })).and_then(|b| b.build()) {
        Ok(c) => c,
        Err(e) => {
            log(&format!("D-Bus: {e}"));
            std::process::exit(1);
        }
    };
    if let Err(e) = register(&conn, wb) {
        // most likely another Audio Gateway (PipeWire's HFP roles) has the UUID
        log(&format!("RegisterProfile: {e}"));
        std::process::exit(1);
    }
    log(&format!("HFP Audio Gateway registered (channel {CHANNEL}, {})", if wb { "mSBC and CVSD" } else { "CVSD only: no libsbc" }));
    let sco_listen = sco::listen().map_err(|e| log(&format!("SCO listen: {e}"))).ok();
    let (sco_tx, sco_rx) = channel();
    let now = Instant::now();
    let mut st = State {
        conn,
        hfs: vec![],
        ims: None,
        ims_buf: vec![],
        ims_retry: now,
        phone: Phone { battery: battery(), ..Default::default() },
        user_off: false,
        rung: vec![],
        ring_next: now + RING_EVERY,
        battery_next: now + Duration::from_secs(60),
        sco_listen,
        sco_tx,
        sco_rx,
        wb,
    };
    st.ims_connect();
    loop {
        // what to wait on: titan-ims, each headset's RFCOMM and voice link, the SCO listener
        #[derive(Clone, Copy)]
        enum Src {
            Ims,
            Rfcomm(usize),
            Sco(usize),
            Listen,
        }
        let mut fds: Vec<libc::pollfd> = vec![];
        let mut srcs: Vec<Src> = vec![];
        let mut add = |fd: i32, s: Src| {
            fds.push(libc::pollfd { fd, events: libc::POLLIN, revents: 0 });
            srcs.push(s);
        };
        if let Some(s) = &st.ims {
            add(s.as_raw_fd(), Src::Ims);
        }
        for (i, h) in st.hfs.iter().enumerate() {
            add(h.rfcomm.as_raw_fd(), Src::Rfcomm(i));
            if let Some(s) = &h.sco {
                add(s.as_raw_fd(), Src::Sco(i));
            }
        }
        if let Some(l) = &st.sco_listen {
            add(l.as_raw_fd(), Src::Listen);
        }
        unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, 250) };
        // headsets go away in the middle of this; handle the last ones first so indexes hold
        for (k, f) in fds.iter().enumerate().rev() {
            if f.revents == 0 {
                continue;
            }
            let hup = f.revents & (libc::POLLHUP | libc::POLLERR) != 0;
            match srcs[k] {
                Src::Ims => st.ims_read(),
                Src::Rfcomm(i) if i < st.hfs.len() => st.hf_read(i),
                Src::Sco(i) if i < st.hfs.len() => {
                    if hup { st.sco_closed(i) } else { st.sco_drain(i) }
                }
                Src::Listen => st.sco_accept(),
                _ => {}
            }
        }
        while let Ok(b) = bus_rx.try_recv() {
            match b {
                Bus::New(path, fd) => st.hf_new(path, fd),
                Bus::Gone(path) => st.hf_gone(&path, "disconnect asked"),
            }
        }
        while let Ok(d) = st.sco_rx.try_recv() {
            st.sco_done(d);
        }
        st.tick();
    }
}
