//! A world's radio, bridged to the phone's (the worlds' counterpart of titan-waydroid's ril.rs).
//! The emulated modem answers its guest by itself; what it can't know comes from here over its
//! control socket, and what the guest does there comes back as `EV` lines on a `WATCH`
//! connection:
//! - Calls go to titan-ims (its control socket, /run/titan-ims.sock): the guest's dial, answer,
//!   hang-up, hold, DTMF, mute and USSD codes, a three-way call's join (`conference on=1`, as
//!   merge); titan-ims's call events become the network's side of the guest's calls (`CALL`,
//!   `ANSWER` for the far end picking up, `HANGUP`). Sound stays with titan-ims (the earpiece),
//!   as with Android.
//! - Emergency numbers are refused (emergency.rs): the guest's dial is hung up at once and
//!   titan-ims never hears of it.
//! - Texts: the guest's SMS-SUBMIT PDUs are read (smspdu.rs: GSM 7-bit, UCS-2, long texts
//!   joined) and sent as text, as is a CDMA guest's plain text (`sms-submit-text`); texts
//!   received become SMS-DELIVER PDUs (`SMS pdu=`).
//! - Voicemail: titan-ims's count becomes `MWI new=N` for a modem that takes it (`mwi`).
//!   The guest takes a text as sent once the modem has it: a failure at titan-ims isn't told
//!   back (the modem has no way to say it later).
//! - Registration, the network's MCC/MNC and name follow titan-ims and /run/titan-carrier; the
//!   signal the phone's bars (/run/titan-signal); battery the phone's. The IMEI and the IMSI's
//!   MSIN are made up and kept by the world (identity.rs); no phone number.
//! - Mobile data needs nothing here: the guest's PPP session ends in QEMU's user network, so its
//!   traffic leaves through the phone's own route like any app's.
//!
//! One limit of the modem: the network's `HANGUP` releases every call the guest has, so with a
//! call waiting beside another, the far end of either hanging up ends both in the guest.

use std::{
    collections::{BTreeMap, HashMap},
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    sync::mpsc::{Receiver, Sender, channel},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde_json::{Value, json};

use crate::{emergency, line as control, smspdu};

const IMS_SOCK: &str = "/run/titan-ims.sock";
const SIGNAL: &str = "/run/titan-signal";
const CARRIER: &str = "/run/titan-carrier";
const POWER: &str = "/sys/class/power_supply";

/// what the bridge asks for: a line to the emulator, or a command to titan-ims
#[derive(Debug, PartialEq)]
pub enum Out {
    Guest(String),
    Ims(Value),
}

/// one of the guest's calls, as the bridge follows it
#[derive(Debug, Default)]
struct GuestCall {
    status: u32,
    outgoing: bool,
    /// titan-ims's call, once known
    ims: Option<u64>,
}

/// the phone's side of things that becomes the modem's `SET` line
#[derive(Debug, Default, PartialEq, Clone)]
pub struct Network {
    pub registered: bool,
    pub mccmnc: String,
    pub operator: String,
    pub bars: i32,
    pub battery: u32,
    pub charging: bool,
}

#[derive(Default)]
pub struct Bridge {
    /// the world's short name: in the log and the text tags
    world: String,
    /// the modem takes `MWI new=N` (not every emulator's does)
    mwi: bool,
    imei: String,
    msin: String,
    net: Network,
    /// the last SET sent, so only a change is sent again
    sent: Option<Network>,
    /// the guest's call id -> its state
    calls: BTreeMap<u32, GuestCall>,
    /// titan-ims's call id -> (state, incoming)
    ims_calls: BTreeMap<u64, (String, bool)>,
    /// the guest dialled: its call id, until titan-ims's call shows up
    dialing: Option<u32>,
    /// titan-ims's incoming call sent to the guest as `CALL`, until the guest's id shows up
    ringing: Option<u64>,
    /// guest calls the network ended (its HANGUP): their release isn't a hang-up to send back
    ended_here: Vec<u32>,
    /// a long text's parts: (to, reference) -> (count, seq -> text)
    parts: HashMap<(String, u16), (u8, BTreeMap<u8, String>)>,
    next_tag: u64,
    deliver_ref: u8,
}

/// the phone's bars (0..4) as the modem's RSSI (0..31): the middle of each band the guest's RIL
/// shows as that many bars plus one
pub fn rssi(bars: i32) -> u32 {
    match bars {
        ..=0 => 2,
        1 => 8,
        2 => 15,
        3 => 23,
        _ => 30,
    }
}

impl Bridge {
    pub fn new(world: &str, imei: &str, msin: &str) -> Bridge {
        Bridge { world: world.into(), imei: imei.into(), msin: msin.into(), ..Default::default() }
    }

    /// voicemail counts for the guest (`MWI new=N`)
    pub fn with_mwi(mut self) -> Bridge {
        self.mwi = true;
        self
    }

    /// The `SET` line for the phone's state, when it changed since the last.
    pub fn network(&mut self, net: Network) -> Vec<Out> {
        self.net = net;
        if self.sent.as_ref() == Some(&self.net) {
            return vec![];
        }
        let n = &self.net;
        let mut q = vec![
            format!("registration={}", if n.registered { "registered" } else { "searching" }),
            "sim=ready".into(),
            format!("voice={}", n.registered as u8),
            format!("attached={}", n.registered as u8),
            // the guest's RIL knows GSM's families only: LTE shows as its fastest, HSDPA
            format!("bearer={}", if n.registered { "hsdpa" } else { "none" }),
            format!("rssi={}", if n.registered { rssi(n.bars) } else { 0 }),
            format!("imei={}", self.imei),
            format!("battery={}", n.battery.min(100)),
            format!("charging={}", n.charging as u8),
        ];
        if n.mccmnc.len() >= 5 {
            q.push(format!("numeric={}", n.mccmnc));
            q.push(format!("imsi={}{}", n.mccmnc, &self.msin[..15 - n.mccmnc.len().min(6)]));
        }
        if !n.operator.is_empty() {
            q.push(format!("operator={}", control::escape(&n.operator)));
        }
        self.sent = Some(self.net.clone());
        vec![Out::Guest(format!("SET {}", q.join("&")))]
    }

    /// titan-ims's socket went away: the guest's network with it
    pub fn ims_lost(&mut self) -> Vec<Out> {
        let mut n = self.net.clone();
        n.registered = false;
        self.network(n)
    }

    /// One of titan-ims's events.
    pub fn ims_event(&mut self, v: &Value) -> Vec<Out> {
        let mut out = Vec::new();
        match v["ev"].as_str().unwrap_or("") {
            "status" => {
                let mut n = self.net.clone();
                n.registered = v["registered"].as_bool().unwrap_or(false);
                if let Some(m) = v["mccmnc"].as_str().filter(|m| !m.is_empty()) {
                    n.mccmnc = m.to_string();
                }
                out.extend(self.network(n));
                if let Some(list) = v["calls"].as_array() {
                    for c in list {
                        out.extend(self.ims_call(c));
                    }
                }
            }
            "registered" => {
                let mut n = self.net.clone();
                n.registered = true;
                out.extend(self.network(n));
            }
            "call" => out.extend(self.ims_call(v)),
            "sms" => {
                let (Some(from), Some(text)) = (v["from"].as_str(), v["text"].as_str()) else { return out };
                let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                self.deliver_ref = self.deliver_ref.wrapping_add(1);
                for pdu in smspdu::deliver(from, text, utc(now), self.deliver_ref) {
                    // in capitals: the guest's RIL drops a +CMT whose PDU is in small letters
                    out.push(Out::Guest(format!("SMS pdu={}", smspdu::hex(&pdu).to_uppercase())));
                }
            }
            "voicemail" if self.mwi => {
                let n = if v["waiting"].as_bool() == Some(false) { 0 } else { v["new"].as_u64().unwrap_or(0).max(1) };
                out.push(Out::Guest(format!("MWI new={}", n.min(99))));
            }
            "ussd" => {
                let text = v["text"].as_str().unwrap_or("");
                out.push(Out::Guest(match v["state"].as_str().unwrap_or("") {
                    "failed" | "ended" => "USSD".into(),
                    _ if text.is_empty() => "USSD".into(),
                    _ => format!("USSD text={}", control::escape(text)),
                }));
            }
            _ => {}
        }
        out
    }

    fn guest_for(&self, ims: u64) -> Option<u32> {
        self.calls.iter().find(|(_, c)| c.ims == Some(ims)).map(|(id, _)| *id)
    }

    /// the network ends the guest's calls (see the module's note on HANGUP)
    fn hang_up_guest(&mut self) -> Out {
        self.ended_here.extend(self.calls.keys().copied());
        Out::Guest("HANGUP".into())
    }

    fn ims_call(&mut self, v: &Value) -> Vec<Out> {
        let mut out = Vec::new();
        let Some(id) = v["id"].as_u64() else { return out };
        let state = v["state"].as_str().unwrap_or("").to_string();
        let incoming = v["dir"].as_str() == Some("in");
        let number = v["number"].as_str().unwrap_or("");
        let was = self.ims_calls.get(&id).map(|(s, _)| s.clone());
        if was.as_deref() == Some(state.as_str()) {
            return out;
        }
        if state == "ended" {
            self.ims_calls.remove(&id);
            if self.ringing == Some(id) {
                self.ringing = None;
            }
            if self.guest_for(id).is_some() {
                out.push(self.hang_up_guest());
            }
            if !incoming && let Some(g) = self.dialing.take() {
                // the dial failed before titan-ims had a call for it
                if self.calls.contains_key(&g) {
                    out.push(self.hang_up_guest());
                }
            }
            return out;
        }
        self.ims_calls.insert(id, (state.clone(), incoming));
        if incoming {
            match (was.is_none(), state.as_str()) {
                // a new call for the guest to ring for (or, beside another, to show waiting)
                (true, "incoming" | "waiting") => {
                    self.ringing = Some(id);
                    out.push(Out::Guest(format!("CALL number={}", control::escape(number))));
                }
                // answered, but not by the guest (Titan's own dialer): it stops ringing there
                (_, "active") => {
                    if let Some(g) = self.guest_for(id)
                        && self.calls.get(&g).is_some_and(|c| matches!(c.status, 5 | 6))
                    {
                        out.push(self.hang_up_guest());
                    }
                }
                _ => {}
            }
        } else {
            if was.is_none()
                && let Some(g) = self.dialing.take()
                && let Some(c) = self.calls.get_mut(&g)
            {
                c.ims = Some(id);
            }
            // the far end picked up
            if state == "active"
                && let Some(g) = self.guest_for(id)
                && self.calls.get(&g).is_some_and(|c| matches!(c.status, 1 | 2))
            {
                out.push(Out::Guest("ANSWER".into()));
            }
        }
        out
    }

    /// One of the guest's `EV` lines (without the `EV `).
    pub fn guest_event(&mut self, line: &str) -> Vec<Out> {
        let mut out = Vec::new();
        let (kind, rest) = line.split_once(' ').unwrap_or((line, ""));
        let f = control::fields(rest, ' ');
        match kind {
            "call" => {
                let (Some(id), Some(status)) =
                    (f.get("id").and_then(|v| v.parse::<u32>().ok()), f.get("status").and_then(|v| v.parse::<u32>().ok()))
                else {
                    return out;
                };
                let outgoing = f.get("dir").is_some_and(|d| d == "out");
                let number = f.get("number").cloned().unwrap_or_default();
                let known = self.calls.contains_key(&id);
                if status == 0 {
                    // released
                    let c = self.calls.remove(&id);
                    let here = self.ended_here.iter().position(|g| *g == id).map(|i| self.ended_here.remove(i));
                    if self.dialing == Some(id) {
                        self.dialing = None;
                    }
                    if here.is_none()
                        && let Some(ims) = c.and_then(|c| c.ims)
                    {
                        out.push(Out::Ims(json!({"cmd": "hangup", "id": ims})));
                    }
                    return out;
                }
                let prev = self.calls.get(&id).map(|c| c.status).unwrap_or(0);
                let c = self.calls.entry(id).or_insert_with(|| GuestCall { outgoing, ..Default::default() });
                c.status = status;
                if !known && outgoing && status == 1 && emergency::is_emergency(&number) {
                    // never through a world: the dial fails at once, titan-ims never asked
                    eprintln!("titan-{}: radio: refused an emergency number", self.world);
                    out.push(self.hang_up_guest());
                } else if !known && outgoing && status == 1 {
                    // the guest dialled
                    self.dialing = Some(id);
                    out.push(Out::Ims(json!({"cmd": "dial", "number": number})));
                } else if !known && !outgoing {
                    // the call the bridge gave it
                    c.ims = self.ringing.take();
                } else if let Some(ims) = c.ims {
                    match (prev, status) {
                        (5 | 6, 3) if !c.outgoing => out.push(Out::Ims(json!({"cmd": "answer", "id": ims}))),
                        (3, 4) => out.push(Out::Ims(json!({"cmd": "hold", "id": ims, "on": true}))),
                        (4, 3) => out.push(Out::Ims(json!({"cmd": "hold", "id": ims, "on": false}))),
                        _ => {}
                    }
                }
            }
            "sms-submit" => {
                let Some(pdu) = f.get("pdu").and_then(|h| smspdu::unhex(h)) else { return out };
                // the SMSC's address first: its length, then that many octets
                let Some(tpdu) = pdu.first().map(|l| *l as usize + 1).and_then(|n| pdu.get(n..)) else { return out };
                let Some(sub) = smspdu::read_submit(tpdu) else { return out };
                let text = match sub.part {
                    None => sub.text,
                    Some((r, count, seq)) => {
                        let key = (sub.to.clone(), r);
                        let e = self.parts.entry(key.clone()).or_insert((count, BTreeMap::new()));
                        e.1.insert(seq, sub.text);
                        if (e.1.len() as u8) < e.0 {
                            return out;
                        }
                        self.parts.remove(&key).unwrap_or_default().1.into_values().collect()
                    }
                };
                self.next_tag += 1;
                out.push(Out::Ims(json!({"cmd": "sms", "to": sub.to, "text": text, "tag": format!("{}-{}", self.world, self.next_tag)})));
            }
            // a CDMA guest's text, already plain (values %XX-escaped)
            "sms-submit-text" => {
                let (Some(to), Some(text)) = (f.get("to"), f.get("text")) else { return out };
                let (to, text) = (control::unescape(to), control::unescape(text));
                if to.is_empty() {
                    return out;
                }
                self.next_tag += 1;
                out.push(Out::Ims(json!({"cmd": "sms", "to": to, "text": text, "tag": format!("{}-{}", self.world, self.next_tag)})));
            }
            // the guest joined its calls (a three-way call's flash); leaving one is its release
            "conference" if f.get("on").is_some_and(|v| v == "1") => out.push(Out::Ims(json!({"cmd": "merge"}))),
            "dtmf" => {
                if let Some(d) = f.get("digit") {
                    out.push(Out::Ims(json!({"cmd": "dtmf", "digit": d})));
                }
            }
            // the RIL sets it at start and between calls too: only a call's is titan-ims's
            "mute" if self.calls.values().any(|c| c.ims.is_some()) => {
                out.push(Out::Ims(json!({"cmd": "mute", "on": f.get("on").is_some_and(|v| v == "1")})))
            }
            "ussd" => {
                if let Some(code) = f.get("code").filter(|c| !c.is_empty()) {
                    out.push(Out::Ims(json!({"cmd": "ussd", "code": code})));
                }
            }
            _ => {}
        }
        out
    }
}

/// (year, month, day, hour, minute, second), UTC
fn utc(secs: u64) -> (u32, u32, u32, u32, u32, u32) {
    let days = (secs / 86400) as i64;
    let rem = secs % 86400;
    // civil from days (Howard Hinnant's algorithm)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + (m <= 2) as i64;
    (y as u32, m as u32, d as u32, (rem / 3600) as u32, (rem / 60 % 60) as u32, (rem % 60) as u32)
}

/// the phone's state the bridge reads from files: bars, the carrier's name, the battery
fn read_phone(net: &mut Network) {
    net.bars = std::fs::read_to_string(SIGNAL).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(2).clamp(0, 4);
    if let Ok(c) = std::fs::read_to_string(CARRIER) {
        net.operator = c.trim().to_string();
    }
    let (level, external) = power(Path::new(POWER));
    net.battery = level.unwrap_or(net.battery.max(50));
    net.charging = external;
}

/// The phone's charge and whether it's on external power, from the power-supply class: the
/// battery is whichever supply has type Battery (oz8806-battery here, not "battery"), and
/// external power is any other supply online (the MT6370 charger; plugged in but held at its
/// charge limit counts, as the guest's battery driver means "on external power"), or the battery
/// itself saying it's charging.
fn power(dir: &Path) -> (Option<u32>, bool) {
    let read = |p: &Path, f: &str| std::fs::read_to_string(p.join(f)).map(|s| s.trim().to_string()).unwrap_or_default();
    let (mut level, mut external) = (None, false);
    let mut supplies: Vec<_> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).collect();
    supplies.sort();
    for s in supplies {
        if read(&s, "type") == "Battery" {
            if level.is_none() {
                level = read(&s, "capacity").parse().ok();
            }
            external |= matches!(read(&s, "status").as_str(), "Charging" | "Full");
        } else {
            external |= read(&s, "online") == "1";
        }
    }
    (level, external)
}

enum Msg {
    Guest(String),
    GuestGone,
    Ims(Value),
    ImsWriter(Option<UnixStream>),
    Tick,
}

/// Run the bridge until the emulator's socket goes away: threads for the guest's events,
/// titan-ims's, and a tick for the files.
///
/// `world` names it in the log (`titan-WORLD: radio ...`) and text tags; `mwi` passes voicemail
/// counts on to a modem that takes them.
pub fn run(sock: PathBuf, imei: String, msin: String, world: &str, mwi: bool) {
    let (tx, rx) = channel();
    {
        let tx = tx.clone();
        let sock = sock.clone();
        let world = world.to_string();
        std::thread::spawn(move || watch(&sock, tx, &world));
    }
    {
        let tx = tx.clone();
        std::thread::spawn(move || ims_link(tx));
    }
    std::thread::spawn(move || {
        while tx.send(Msg::Tick).is_ok() {
            std::thread::sleep(Duration::from_secs(10));
        }
    });
    let b = Bridge::new(world, &imei, &msin);
    worker(rx, &sock, if mwi { b.with_mwi() } else { b });
}

fn worker(rx: Receiver<Msg>, sock: &Path, mut b: Bridge) {
    let mut ims: Option<UnixStream> = None;
    let mut net = Network::default();
    for m in rx {
        let out = match m {
            Msg::Guest(line) => {
                let (kind, rest) = line.split_once(' ').unwrap_or((&line, ""));
                let status = control::fields(rest, ' ').get("status").map(|s| format!(" status={s}")).unwrap_or_default();
                eprintln!("titan-{}: radio <- guest: {kind}{status}", b.world);
                b.guest_event(&line)
            }
            Msg::GuestGone => return,
            Msg::Ims(v) => {
                if let Some(n) = v["mccmnc"].as_str() {
                    net.mccmnc = n.to_string();
                }
                b.ims_event(&v)
            }
            Msg::ImsWriter(w) => {
                let lost = w.is_none() && ims.is_some();
                ims = w;
                if lost { b.ims_lost() } else { vec![] }
            }
            Msg::Tick => {
                let mut n = b.net.clone();
                read_phone(&mut n);
                b.network(n)
            }
        };
        for o in out {
            match o {
                Out::Guest(line) => {
                    eprintln!("titan-{}: radio -> guest: {}", b.world, mask(&line));
                    if let Err(e) = control::request(sock, &line) {
                        eprintln!("titan-{}: radio: {e}", b.world);
                    }
                }
                Out::Ims(v) => {
                    eprintln!("titan-{}: radio -> titan-ims: {}", b.world, v["cmd"].as_str().unwrap_or("?"));
                    if let Some(w) = ims.as_mut() {
                        let _ = writeln!(w, "{v}");
                    }
                }
            }
        }
    }
}

/// a line for the log with numbers, texts and identities left out
fn mask(line: &str) -> String {
    match line.split_once(' ') {
        Some(("SET", rest)) => format!("SET {}", rest.split('&').filter(|kv| kv.starts_with("registration") || kv.starts_with("rssi")).collect::<Vec<_>>().join("&")),
        Some((cmd, _)) => format!("{cmd} …"),
        None => line.to_string(),
    }
}

/// the guest's events: a WATCH connection, kept until the emulator goes
fn watch(sock: &Path, tx: Sender<Msg>, world: &str) {
    let mut tries = 0;
    let s = loop {
        match UnixStream::connect(sock) {
            Ok(s) => break s,
            Err(_) if tries < 120 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(500));
            }
            Err(e) => {
                eprintln!("titan-{world}: radio: {}: {e}", sock.display());
                let _ = tx.send(Msg::GuestGone);
                return;
            }
        }
    };
    let mut w = s.try_clone().unwrap();
    let _ = writeln!(w, "WATCH");
    let mut seen_ok = false;
    for line in BufReader::new(s).lines() {
        let Ok(line) = line else { break };
        // the backlog from before this connection is history, not news
        if line == "OK watching" {
            seen_ok = true;
            continue;
        }
        if let (true, Some(ev)) = (seen_ok, line.strip_prefix("EV ")) {
            let _ = tx.send(Msg::Guest(ev.to_string()));
        }
    }
    let _ = tx.send(Msg::GuestGone);
}

/// titan-ims's socket, connected again when titan-ims restarts
fn ims_link(tx: Sender<Msg>) {
    let path = std::env::var("TITAN_IMS_SOCK").unwrap_or_else(|_| IMS_SOCK.into());
    loop {
        if let Ok(s) = UnixStream::connect(&path) {
            if tx.send(Msg::ImsWriter(s.try_clone().ok())).is_err() {
                return;
            }
            if let Ok(mut w) = s.try_clone() {
                let _ = writeln!(w, "{}", json!({"cmd": "status"}));
            }
            for line in BufReader::new(s).lines() {
                let Ok(line) = line else { break };
                if let Ok(v) = serde_json::from_str::<Value>(&line)
                    && tx.send(Msg::Ims(v)).is_err()
                {
                    return;
                }
            }
            if tx.send(Msg::ImsWriter(None)).is_err() {
                return;
            }
        }
        std::thread::sleep(Duration::from_secs(5));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn guest(o: &[Out]) -> Vec<&str> {
        o.iter().filter_map(|o| if let Out::Guest(l) = o { Some(l.as_str()) } else { None }).collect()
    }

    fn ims(o: &[Out]) -> Vec<String> {
        o.iter().filter_map(|o| if let Out::Ims(v) = o { Some(v["cmd"].as_str().unwrap().to_string()) } else { None }).collect()
    }

    fn net() -> Network {
        Network { registered: true, mccmnc: "00101".into(), operator: "Test Net".into(), bars: 3, battery: 80, charging: false }
    }

    #[test]
    fn network_state_once() {
        let mut b = Bridge::new("retro", "350000000000008", "0123456789");
        let o = b.network(net());
        let l = guest(&o)[0];
        assert!(l.starts_with("SET registration=registered&sim=ready&voice=1&attached=1&bearer=hsdpa&rssi=23&imei=350000000000008"));
        assert!(l.contains("&numeric=00101&imsi=001010123456789&operator=Test%20Net"));
        assert!(b.network(net()).is_empty());
        assert!(guest(&b.ims_lost())[0].starts_with("SET registration=searching"));
    }

    #[test]
    fn guest_dials_and_hangs_up() {
        let mut b = Bridge::new("retro", "", "0123456789");
        // the RIL's mute at start isn't a call's
        assert!(b.guest_event("mute on=0").is_empty());
        let o = b.guest_event("call id=1 status=1 cause=0 dir=out number=5551234");
        assert_eq!(o, vec![Out::Ims(json!({"cmd": "dial", "number": "5551234"}))]);
        assert!(b.ims_event(&json!({"ev": "call", "id": 7, "state": "dialing", "dir": "out", "number": "5551234"})).is_empty());
        b.guest_event("call id=1 status=2 cause=0 dir=out number=5551234");
        assert!(b.ims_event(&json!({"ev": "call", "id": 7, "state": "ringing", "dir": "out"})).is_empty());
        assert_eq!(guest(&b.ims_event(&json!({"ev": "call", "id": 7, "state": "active", "dir": "out"}))), ["ANSWER"]);
        b.guest_event("call id=1 status=3 cause=0 dir=out number=5551234");
        assert_eq!(ims(&b.guest_event("call id=1 status=4 cause=0 dir=out number=5551234")), ["hold"]);
        assert_eq!(ims(&b.guest_event("call id=1 status=3 cause=0 dir=out number=5551234")), ["hold"]);
        assert_eq!(ims(&b.guest_event("dtmf digit=5")), ["dtmf"]);
        assert_eq!(ims(&b.guest_event("mute on=1")), ["mute"]);
        let o = b.guest_event("call id=1 status=0 cause=16 dir=out number=5551234");
        assert_eq!(o, vec![Out::Ims(json!({"cmd": "hangup", "id": 7}))]);
    }

    #[test]
    fn far_end_hangs_up() {
        let mut b = Bridge::new("retro", "", "0123456789");
        b.guest_event("call id=1 status=1 cause=0 dir=out number=5551234");
        b.ims_event(&json!({"ev": "call", "id": 7, "state": "dialing", "dir": "out"}));
        assert_eq!(guest(&b.ims_event(&json!({"ev": "call", "id": 7, "state": "ended", "dir": "out"}))), ["HANGUP"]);
        // the guest's release that follows isn't sent back
        assert!(b.guest_event("call id=1 status=0 cause=16 dir=out number=5551234").is_empty());
    }

    #[test]
    fn incoming_answered_by_the_guest() {
        let mut b = Bridge::new("retro", "", "0123456789");
        let o = b.ims_event(&json!({"ev": "call", "id": 9, "state": "incoming", "dir": "in", "number": "+15550001111"}));
        assert_eq!(guest(&o), ["CALL number=%2B15550001111"]);
        assert!(b.guest_event("call id=2 status=6 cause=0 dir=in number=+15550001111").is_empty());
        let o = b.guest_event("call id=2 status=3 cause=0 dir=in number=+15550001111");
        assert_eq!(o, vec![Out::Ims(json!({"cmd": "answer", "id": 9}))]);
        assert!(b.ims_event(&json!({"ev": "call", "id": 9, "state": "active", "dir": "in"})).is_empty());
    }

    #[test]
    fn incoming_answered_elsewhere() {
        let mut b = Bridge::new("retro", "", "0123456789");
        b.ims_event(&json!({"ev": "call", "id": 9, "state": "incoming", "dir": "in", "number": "+15550001111"}));
        b.guest_event("call id=2 status=6 cause=0 dir=in number=+15550001111");
        assert_eq!(guest(&b.ims_event(&json!({"ev": "call", "id": 9, "state": "active", "dir": "in"}))), ["HANGUP"]);
        assert!(b.guest_event("call id=2 status=0 cause=16 dir=in number=+15550001111").is_empty());
    }

    #[test]
    fn texts_both_ways() {
        let mut b = Bridge::new("retro", "", "0123456789");
        // an SMS-SUBMIT as the guest sends it: to +15551234567, "Hello" in GSM 7-bit
        let o = b.guest_event("sms-submit ref=1 pdu=0011000B915155214365F70000AA05C8329BFD06");
        let Out::Ims(v) = &o[0] else { panic!() };
        assert_eq!(v["to"], "+15551234567");
        assert_eq!(v["text"], "Hello");
        let o = b.ims_event(&json!({"ev": "sms", "from": "+15550001111", "text": "Hi ☺"}));
        let l = guest(&o)[0];
        assert!(l.starts_with("SMS pdu=00"), "{l}");
        assert!(!l["SMS pdu=".len()..].bytes().any(|c| c.is_ascii_lowercase()), "{l}");
        // UCS-2 (data coding scheme 08) for the face
        let pdu = smspdu::unhex(l.strip_prefix("SMS pdu=").unwrap()).unwrap();
        assert!(pdu.windows(2).any(|w| w == [0x26, 0x3a]));
    }

    #[test]
    fn ussd() {
        let mut b = Bridge::new("retro", "", "0123456789");
        assert_eq!(ims(&b.guest_event("ussd code=*123#")), ["ussd"]);
        assert_eq!(guest(&b.ims_event(&json!({"ev": "ussd", "state": "done", "text": "Balance: 5"}))), ["USSD text=Balance%3A%205"]);
        assert_eq!(guest(&b.ims_event(&json!({"ev": "ussd", "state": "failed"}))), ["USSD"]);
    }

    #[test]
    fn phone_power() {
        let d = std::env::temp_dir().join(format!("titan-radio-bridge-power-{}", std::process::id()));
        let put = |s: &str, f: &str, v: &str| {
            std::fs::create_dir_all(d.join(s)).unwrap();
            std::fs::write(d.join(s).join(f), format!("{v}\n")).unwrap();
        };
        put("oz8806-battery", "type", "Battery");
        put("oz8806-battery", "capacity", "89");
        put("oz8806-battery", "status", "Not charging");
        put("mt6370-charger", "type", "USB");
        put("mt6370-charger", "online", "0");
        assert_eq!(power(&d), (Some(89), false));
        // plugged in but held at the charge limit: still external power
        put("mt6370-charger", "online", "1");
        assert_eq!(power(&d), (Some(89), true));
        put("mt6370-charger", "online", "0");
        put("oz8806-battery", "status", "Charging");
        assert_eq!(power(&d), (Some(89), true));
        std::fs::remove_dir_all(&d).unwrap();
        assert_eq!(power(&d), (None, false));
    }

    #[test]
    fn dates() {
        assert_eq!(utc(0), (1970, 1, 1, 0, 0, 0));
        assert_eq!(utc(1_784_073_600), (2026, 7, 15, 0, 0, 0));
    }

    #[test]
    fn emergency_numbers_refused() {
        // offline only: the dial never reaches titan-ims, the guest's call is hung up
        for n in ["911", "112", "999", "000", "08", "110", "118", "119", "+911", "*31#112"] {
            let mut b = Bridge::new("retro", "", "0123456789");
            let o = b.guest_event(&format!("call id=1 status=1 cause=0 dir=out number={n}"));
            assert_eq!(o, vec![Out::Guest("HANGUP".into())], "{n}");
            // its release isn't a hang-up for titan-ims either
            assert!(b.guest_event(&format!("call id=1 status=0 cause=16 dir=out number={n}")).is_empty());
        }
        // an ordinary number still dials
        let mut b = Bridge::new("retro", "", "0123456789");
        assert_eq!(ims(&b.guest_event("call id=1 status=1 cause=0 dir=out number=5559110")), ["dial"]);
    }

    #[test]
    fn cdma_guest_texts_conference_and_voicemail() {
        let mut b = Bridge::new("handheld", "", "0123456789").with_mwi();
        let o = b.guest_event("sms-submit-text ref=3 to=5551234 text=Hi%20there");
        assert_eq!(o, vec![Out::Ims(json!({"cmd": "sms", "to": "5551234", "text": "Hi there", "tag": "handheld-1"}))]);
        assert_eq!(ims(&b.guest_event("conference on=1")), ["merge"]);
        assert!(b.guest_event("conference on=0").is_empty());
        assert_eq!(guest(&b.ims_event(&json!({"ev": "voicemail", "waiting": true, "new": 3, "old": 1}))), ["MWI new=3"]);
        assert_eq!(guest(&b.ims_event(&json!({"ev": "voicemail", "waiting": false, "new": 0, "old": 2}))), ["MWI new=0"]);
        // a modem without MWI isn't told
        let mut w = Bridge::new("retro", "", "0123456789");
        assert!(w.ims_event(&json!({"ev": "voicemail", "waiting": true, "new": 3, "old": 1})).is_empty());
    }

}
