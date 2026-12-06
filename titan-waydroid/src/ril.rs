//! Android's radio: Android 13's radio HAL (the seven `android.hardware.radio.*` AIDL services,
//! version 1) served from the session's binder, over the phone's own stack instead of a modem.
//!
//! - Calls and texts go to titan-ims (its control socket, /run/titan-ims.sock): Android's dial,
//!   answer, hang-up, hold, conference, DTMF and mute become its commands, and its call events
//!   Android's call list (`getCurrentCalls`, `callStateChanged`). The call's sound stays where
//!   titan-ims puts it (earpiece, speaker, headset), as a modem's would.
//! - Android's SMS-SUBMIT PDUs are read (titan-radio-bridge's smspdu.rs), a long text's parts
//!   joined, and the text sent; the texts titan-ims receives are handed to Android as
//!   SMS-DELIVER PDUs (`newSms`).
//! - Emergency numbers are refused (`emergencyDial`, and a dial of one on titan-radio-bridge's
//!   list): pOSidian doesn't place emergency calls from a world; titan-ims is never asked.
//! - The SIM, the phone and the network are made up but consistent: Android's own IMEI, ICCID
//!   and IMSI (conf.rs, made at its first start and dropped with its data), the real network's
//!   MCC and MNC and carrier name (so Android's carrier settings fit), no phone number. The
//!   signal follows the phone's (/run/titan-signal), registration titan-ims's.
//! - Mobile data: a data call is the container's second interface, rmnet0 (lxc.rs), at
//!   MOBILE_ADDR on the same bridge, so Android has a cellular network whose traffic leaves
//!   through the phone's own route like the rest.
//!
//! Requests come in on libgbinder's thread (`transact`), are read there and handed to one worker
//! thread that owns the state and answers (`respond`) on the response objects Android gave
//! (`setResponseFunctions`). Methods not handled answer REQUEST_NOT_SUPPORTED.

use std::{
    collections::{BTreeMap, HashMap},
    ffi::{c_int, c_uint, c_void},
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    sync::{
        Mutex, OnceLock,
        mpsc::{self, Receiver, Sender},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde_json::{Value, json};

use crate::{
    gbinder::{self, Client, GBinderLocalObject, GBinderLocalReply, GBinderRemoteRequest, Reader, ServiceManager},
    parcel::{INT_MAX, P, Read},
    ril_tables as t, smspdu,
};

const IMS_SOCK: &str = "/run/titan-ims.sock";
const SIGNAL: &str = "/run/titan-signal";
const CARRIER: &str = "/run/titan-carrier";
/// the data call's interface and address (the daemon's DHCP range leaves it out, daemon.rs)
pub const MOBILE_IF: &str = "rmnet0";
pub const MOBILE_ADDR: &str = "192.168.240.2";
const GATEWAY: &str = "192.168.240.1";
/// a USIM application's AID (ETSI TS 101 220: RID A000000087, 1002 = USIM)
const USIM_AID: &str = "a0000000871002ff86ff0389ffffffff";

// RadioError
const NONE: i32 = 0;
const GENERIC_FAILURE: i32 = 2;
const REQUEST_NOT_SUPPORTED: i32 = 6;
const INVALID_STATE: i32 = 41;
const SMS_SEND_FAIL_RETRY: i32 = 10;

/// the seven interfaces: package, and the instance the framework asks for
const IFACES: [(&str, &str, &str); 7] = [
    ("config", "IRadioConfig", "default"),
    ("modem", "IRadioModem", "slot1"),
    ("sim", "IRadioSim", "slot1"),
    ("network", "IRadioNetwork", "slot1"),
    ("data", "IRadioData", "slot1"),
    ("messaging", "IRadioMessaging", "slot1"),
    ("voice", "IRadioVoice", "slot1"),
];
const CONFIG: usize = 0;
const MODEM: usize = 1;
const SIM: usize = 2;
const NETWORK: usize = 3;
const DATA: usize = 4;
const MESSAGING: usize = 5;
const VOICE: usize = 6;

fn req(i: usize) -> &'static [&'static str] {
    [t::CONFIG_REQ, t::MODEM_REQ, t::SIM_REQ, t::NETWORK_REQ, t::DATA_REQ, t::MESSAGING_REQ, t::VOICE_REQ][i]
}
fn answer(i: usize) -> &'static [Option<u32>] {
    [t::CONFIG_ANSWER, t::MODEM_ANSWER, t::SIM_ANSWER, t::NETWORK_ANSWER, t::DATA_ANSWER, t::MESSAGING_ANSWER, t::VOICE_ANSWER][i]
}
fn ind(i: usize) -> &'static [&'static str] {
    [t::CONFIG_IND, t::MODEM_IND, t::SIM_IND, t::NETWORK_IND, t::DATA_IND, t::MESSAGING_IND, t::VOICE_IND][i]
}
fn hash(i: usize) -> &'static str {
    [t::CONFIG_HASH, t::MODEM_HASH, t::SIM_HASH, t::NETWORK_HASH, t::DATA_HASH, t::MESSAGING_HASH, t::VOICE_HASH][i]
}
fn descriptor(i: usize, suffix: &str) -> String {
    let (pkg, name, _) = IFACES[i];
    format!("android.hardware.radio.{pkg}.{name}{suffix}")
}
/// the names the framework looks the services up by (and the VINTF manifest declares)
pub fn service_names() -> Vec<String> {
    (0..7).map(|i| format!("{}/{}", descriptor(i, ""), IFACES[i].2)).collect()
}

/// Android's own identities (the daemon's, `prepare`)
#[derive(Clone, Debug, Default)]
pub struct Ids {
    pub imei: String,
    pub iccid: String,
    /// the IMSI's subscriber part (MSIN); the MCC and MNC are the network's
    pub msin: String,
}

/// what a request carries, read on libgbinder's thread
enum Arg {
    None,
    Int(i32),
    Bool(bool),
    Str(String),
    Callbacks(Client, Client),
    IccIo { command: i32, file: i32, p1: i32, p2: i32, p3: i32 },
    Sms(String),
}

enum Msg {
    Req { ifc: usize, name: &'static str, serial: i32, arg: Arg },
    Ims(Value),
    ImsWriter(Option<UnixStream>),
    Tick,
}

static TX: OnceLock<Mutex<Sender<Msg>>> = OnceLock::new();

fn send(m: Msg) {
    if let Some(tx) = TX.get() {
        let _ = tx.lock().map(|t| t.send(m));
    }
}

/// the services' local objects, for the session to add to the service manager: (name, object)
pub fn start(sm: &ServiceManager, ids: Ids) -> Vec<(&'static str, usize)> {
    let (tx, rx) = mpsc::channel();
    let _ = TX.set(Mutex::new(tx));
    std::thread::spawn(move || worker(rx, ids));
    std::thread::spawn(ims_link);
    std::thread::spawn(|| {
        loop {
            std::thread::sleep(Duration::from_secs(10));
            send(Msg::Tick);
        }
    });
    let names: &'static Vec<String> = Box::leak(Box::new(service_names()));
    (0..7)
        .map(|i| {
            let obj = sm.local_object(&descriptor(i, ""), transact, i as *mut c_void);
            unsafe { gbinder::set_vintf(obj) };
            (names[i].as_str(), obj as usize)
        })
        .collect()
}

/// a parcelable argument's fields, after its null marker and size
fn parcelable(r: &mut Reader) -> bool {
    Read::parcelable(r)
}

unsafe extern "C" fn transact(
    obj: *mut GBinderLocalObject,
    rq: *mut GBinderRemoteRequest,
    code: c_uint,
    _flags: c_uint,
    status: *mut c_int,
    user: *mut c_void,
) -> *mut GBinderLocalReply {
    let ifc = user as usize;
    unsafe { *status = 0 };
    if code == gbinder::GET_INTERFACE_VERSION {
        return unsafe { gbinder::reply_ok(obj, &[1]) };
    }
    if code == gbinder::GET_INTERFACE_HASH {
        let mut p = P::new();
        p.i32(0).s(hash(ifc));
        return unsafe { gbinder::reply_raw(obj, &p.0) };
    }
    let Some(&name) = (code as usize).checked_sub(1).and_then(|i| req(ifc).get(i)) else {
        eprintln!("titan-waydroid: radio: {} transaction {code:#x}?", IFACES[ifc].1);
        return std::ptr::null_mut();
    };
    let mut r = unsafe { Reader::of_request(rq) };
    if name == "setResponseFunctions" {
        let (a, b) = (r.client(&descriptor(ifc, "Response")), r.client(&descriptor(ifc, "Indication")));
        match (a, b) {
            (Some(a), Some(b)) => send(Msg::Req { ifc, name, serial: 0, arg: Arg::Callbacks(a, b) }),
            _ => eprintln!("titan-waydroid: radio: {}: setResponseFunctions without its objects", IFACES[ifc].1),
        }
        return std::ptr::null_mut();
    }
    if name == "responseAcknowledgement" {
        return std::ptr::null_mut();
    }
    let serial = r.i32().unwrap_or(0);
    let arg = match (ifc, name) {
        (VOICE, "dial" | "emergencyDial") => {
            if parcelable(&mut r) {
                Arg::Str(r.string16().unwrap_or_default())
            } else {
                Arg::None
            }
        }
        (VOICE, "hangup" | "separateConnection") => Arg::Int(r.i32().unwrap_or(0)),
        (VOICE, "sendDtmf" | "startDtmf" | "sendUssd") => Arg::Str(r.string16().unwrap_or_default()),
        (VOICE, "setMute") | (MODEM, "setRadioPower") => Arg::Bool(r.bool().unwrap_or(false)),
        (SIM, "iccIoForApp") => {
            if parcelable(&mut r) {
                let command = r.i32().unwrap_or(0);
                let file = r.i32().unwrap_or(0);
                let _path = r.string16();
                let (p1, p2, p3) = (r.i32().unwrap_or(0), r.i32().unwrap_or(0), r.i32().unwrap_or(0));
                Arg::IccIo { command, file, p1, p2, p3 }
            } else {
                Arg::None
            }
        }
        (MESSAGING, "sendSms" | "sendSmsExpectMore") => {
            if parcelable(&mut r) {
                let _smsc = r.string16();
                Arg::Sms(r.string16().unwrap_or_default())
            } else {
                Arg::None
            }
        }
        (DATA, "deactivateDataCall") => Arg::Int(r.i32().unwrap_or(0)),
        _ => Arg::None,
    };
    send(Msg::Req { ifc, name, serial, arg });
    std::ptr::null_mut()
}

/// titan-ims's control socket: its events to the worker, and the worker's commands to it;
/// connected again when titan-ims restarts
fn ims_link() {
    loop {
        if let Ok(s) = UnixStream::connect(IMS_SOCK) {
            send(Msg::ImsWriter(s.try_clone().ok()));
            if let Ok(mut w) = s.try_clone() {
                let _ = writeln!(w, "{}", json!({"cmd": "status"}));
            }
            for line in BufReader::new(s).lines() {
                let Ok(line) = line else { break };
                if let Ok(v) = serde_json::from_str::<Value>(&line) {
                    send(Msg::Ims(v));
                }
            }
            send(Msg::ImsWriter(None));
        }
        std::thread::sleep(Duration::from_secs(5));
    }
}

/// a call as Android sees it
#[derive(Clone, Debug)]
struct Call {
    /// Android's index (1..7), kept for the call's life
    index: i32,
    state: String,
    incoming: bool,
    number: String,
}

struct State {
    cb: [Option<(Client, Client)>; 7],
    ids: Ids,
    mccmnc: String,
    power: bool,
    registered: bool,
    signal: i32,
    /// titan-ims's call id -> Android's view
    calls: BTreeMap<u64, Call>,
    last_fail: i32,
    muted: bool,
    /// a dial answered once titan-ims says its call exists (or failed)
    dialing: Option<(i32, Instant)>,
    /// a long text's parts: (to, reference) -> (count, seq -> text)
    parts: HashMap<(String, u16), (u8, BTreeMap<u8, String>)>,
    /// sends waiting for titan-ims: our tag -> Android's serial, then its message id -> serial
    sms_tags: HashMap<String, i32>,
    sms_ids: HashMap<i64, i32>,
    next_tag: u64,
    message_ref: i32,
    deliver_ref: u8,
    data_up: bool,
    ims: Option<UnixStream>,
}

fn worker(rx: Receiver<Msg>, ids: Ids) {
    let mut s = State {
        cb: Default::default(),
        ids,
        mccmnc: String::new(),
        power: false,
        registered: false,
        signal: read_signal(),
        calls: BTreeMap::new(),
        last_fail: 16,
        muted: false,
        dialing: None,
        parts: HashMap::new(),
        sms_tags: HashMap::new(),
        sms_ids: HashMap::new(),
        next_tag: 1,
        message_ref: 0,
        deliver_ref: 0,
        data_up: false,
        ims: None,
    };
    let mut polled = Instant::now();
    for m in rx {
        match m {
            Msg::Req { ifc, name, serial, arg } => s.request(ifc, name, serial, arg),
            Msg::Ims(v) => s.ims_event(&v),
            Msg::ImsWriter(w) => {
                s.ims = w;
                if s.ims.is_none() && s.registered {
                    s.registered = false;
                    s.network_changed();
                }
            }
            Msg::Tick => {
                let sig = read_signal();
                if sig != s.signal {
                    s.signal = sig;
                    let mut p = P::new();
                    p.i32(0);
                    signal_strength(&mut p, sig);
                    s.indicate(NETWORK, "currentSignalStrength", p);
                }
                if polled.elapsed() > Duration::from_secs(30) {
                    polled = Instant::now();
                    s.ims_cmd(json!({"cmd": "status"}));
                }
                if let Some((serial, t)) = s.dialing
                    && t.elapsed() > Duration::from_secs(8)
                {
                    s.dialing = None;
                    s.respond(VOICE, "dial", serial, GENERIC_FAILURE, P::new());
                }
            }
        }
    }
}

fn read_signal() -> i32 {
    std::fs::read_to_string(SIGNAL).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(2).clamp(0, 4)
}

fn carrier_name() -> String {
    std::fs::read_to_string(CARRIER).map(|s| s.trim().to_string()).unwrap_or_default()
}

/// SignalStrength: LTE from the phone's bars, the rest unavailable
fn signal_strength(p: &mut P, bars: i32) {
    // RSRP (dBm, as a positive number) and the 0..31 level for the bars 0..4
    let rsrp = [128, 115, 105, 95, 85][bars as usize];
    let asu = [2, 8, 14, 20, 28][bars as usize];
    p.obj(|p| {
        p.obj(|p| {
            p.i32(99).i32(99).i32(INT_MAX); // gsm
        });
        p.obj(|p| {
            p.i32(INT_MAX).i32(INT_MAX); // cdma
        });
        p.obj(|p| {
            p.i32(INT_MAX).i32(INT_MAX).i32(INT_MAX); // evdo
        });
        p.obj(|p| {
            // lte: level, rsrp, rsrq, rssnr (0.1 dB), cqi, timing advance, cqi table
            p.i32(asu).i32(rsrp).i32(10).i32(100).i32(INT_MAX).i32(INT_MAX).i32(INT_MAX);
        });
        p.obj(|p| {
            p.i32(99).i32(99).i32(INT_MAX); // tdscdma
        });
        p.obj(|p| {
            p.i32(99).i32(99).i32(INT_MAX).i32(INT_MAX); // wcdma
        });
        p.obj(|p| {
            // nr
            p.i32(INT_MAX).i32(INT_MAX).i32(INT_MAX).i32(INT_MAX).i32(INT_MAX).i32(INT_MAX).i32(INT_MAX).bytes(&[]);
        });
    });
}

/// ICCID and IMEI digits for Android's SIM records: BCD, digits swapped
fn swapped_bcd(digits: &str) -> Vec<u8> {
    let d: Vec<u8> = digits.bytes().map(|b| b - b'0').collect();
    d.chunks(2).map(|c| c[0] | (c.get(1).copied().unwrap_or(0xf) << 4)).collect()
}

/// a GET RESPONSE as Android's IccFileHandler reads it (the 2G layout, 15 bytes): size, file id,
/// EF, structure (0 transparent), record size
fn get_response(file: i32, size: usize) -> Vec<u8> {
    vec![0, 0, (size >> 8) as u8, size as u8, (file >> 8) as u8, file as u8, 4, 0, 0, 0xff, 0x55, 0x01, 0x02, 0, 0]
}

/// civil time (UTC) from Unix seconds
fn utc(secs: u64) -> (u32, u32, u32, u32, u32, u32) {
    let days = (secs / 86400) as i64;
    let rem = secs % 86400;
    // Howard Hinnant's civil_from_days
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    (y as u32, m as u32, d as u32, (rem / 3600) as u32, (rem / 60 % 60) as u32, (rem % 60) as u32)
}

impl State {
    fn mcc_mnc(&self) -> (String, String) {
        let m = if self.mccmnc.len() >= 5 { self.mccmnc.clone() } else { "00101".into() };
        (m[..3].to_string(), m[3..].to_string())
    }

    fn imsi(&self) -> String {
        let s = format!("{}{}", self.mcc_mnc().0, self.mcc_mnc().1) + &self.ids.msin;
        s.chars().take(15).collect()
    }

    fn ims_cmd(&mut self, v: Value) {
        let ok = self.ims.as_mut().map(|w| writeln!(w, "{v}").is_ok()).unwrap_or(false);
        if !ok {
            self.ims = None;
        }
    }

    /// a response: RadioResponseInfo, then what `args` holds
    fn respond(&self, ifc: usize, name: &str, serial: i32, error: i32, args: P) {
        let Some(code) = req(ifc).iter().position(|n| *n == name).and_then(|i| answer(ifc)[i]) else { return };
        let Some((resp, _)) = &self.cb[ifc] else { return };
        let mut p = P::new();
        p.obj(|p| {
            p.i32(0).i32(serial).i32(error);
        });
        p.0.extend(args.0);
        let r = resp.oneway(code, &p.0);
        if r != 0 {
            eprintln!("titan-waydroid: radio: {name} response: {r}");
        }
    }

    fn ok(&self, ifc: usize, name: &str, serial: i32) {
        self.respond(ifc, name, serial, NONE, P::new());
    }

    /// an indication: its RadioIndicationType (unsolicited) is in `args` already where the
    /// method takes one first (all do)
    fn indicate(&self, ifc: usize, name: &str, args: P) {
        let Some(i) = ind(ifc).iter().position(|n| *n == name) else { return };
        let Some((_, ind)) = &self.cb[ifc] else { return };
        let r = ind.oneway(i as u32 + 1, &args.0);
        if r != 0 {
            eprintln!("titan-waydroid: radio: {name}: {r}");
        }
    }

    fn unsolicited(&self, ifc: usize, name: &str) {
        let mut p = P::new();
        p.i32(0);
        self.indicate(ifc, name, p);
    }

    fn network_changed(&self) {
        self.unsolicited(NETWORK, "networkStateChanged");
    }

    fn radio_state(&self) {
        let mut p = P::new();
        p.i32(0).i32(if self.power { 10 } else { 0 });
        self.indicate(MODEM, "radioStateChanged", p);
    }

    fn reg_state(&self, p: &mut P, rat: i32) {
        let (mcc, mnc) = self.mcc_mnc();
        let reg = if self.power && self.registered { 1 } else if self.power { 2 } else { 0 };
        p.obj(|p| {
            p.i32(reg).i32(rat).i32(0);
            p.noinit(); // cellIdentity
            p.s(&format!("{mcc}{mnc}"));
            p.noinit(); // accessTechnologySpecificInfo
        });
    }

    fn data_call(&self, p: &mut P) {
        p.obj(|p| {
            p.i32(0).i64(-1).i32(1).i32(2).i32(0).s(MOBILE_IF);
            p.objs(&[format!("{MOBILE_ADDR}/24")], |p, a| {
                p.s(a).i32(0).i64(i64::MAX).i64(i64::MAX);
            });
            p.strs(&[GATEWAY]).strs(&[GATEWAY]).strs(&[]);
            p.i32(1500).i32(1500);
            p.noinit(); // defaultQos
            p.i32(0); // qosSessions
            p.byte(0).i32(0);
            p.null(); // sliceInfo
            p.i32(0); // trafficDescriptors
        });
    }

    fn calls_list(&self, p: &mut P) {
        let v: Vec<&Call> = self.calls.values().collect();
        p.objs(&v, |p, c| {
            let state = match (c.state.as_str(), c.incoming) {
                ("active", _) => 0,
                ("held", _) => 1,
                ("dialing", _) => 2,
                ("ringing", false) => 3,
                (_, true) if self.calls.values().any(|o| o.state == "active" || o.state == "held") => 5,
                _ => 4,
            };
            let intl = c.number.starts_with('+');
            let number = c.number.trim_start_matches('+');
            p.i32(state).i32(c.index).i32(if intl { 145 } else { 129 });
            p.bool(false).bool(c.incoming).byte(0).bool(true).bool(false);
            p.s(number).i32(if number.is_empty() { 2 } else { 0 });
            p.s("").i32(2);
            p.i32(0); // uusInfo
            p.i32(2); // AMR-WB
            p.s("");
        });
    }

    fn request(&mut self, ifc: usize, name: &'static str, serial: i32, arg: Arg) {
        if let Arg::Callbacks(a, b) = arg {
            eprintln!("titan-waydroid: radio: {} connected", IFACES[ifc].1);
            self.cb[ifc] = Some((a, b));
            if ifc == MODEM {
                self.unsolicited(MODEM, "rilConnected");
                self.radio_state();
            }
            if ifc == SIM {
                self.unsolicited(SIM, "simStatusChanged");
            }
            return;
        }
        let mut p = P::new();
        match (ifc, name) {
            // ---- config ----
            (CONFIG, "getHalDeviceCapabilities") => {
                p.bool(false);
            }
            (CONFIG, "getNumOfLiveModems") => {
                p.byte(1);
            }
            (CONFIG, "getPhoneCapability") => {
                p.obj(|p| {
                    p.byte(1).byte(1).bool(false).bytes(&[0]);
                });
            }
            (CONFIG, "getSimSlotsStatus") => {
                let iccid = self.ids.iccid.clone();
                p.objs(&[()], |p, _| {
                    p.i32(1).s("").s("");
                    p.objs(&[()], |p, _| {
                        p.s(&iccid).i32(0).bool(true);
                    });
                });
            }
            (CONFIG, "setNumOfLiveModems" | "setPreferredDataModem" | "setSimSlotsMapping") => {}
            // ---- modem ----
            (MODEM, "setRadioPower") => {
                self.power = matches!(arg, Arg::Bool(true));
                self.ok(ifc, name, serial);
                self.radio_state();
                self.network_changed();
                return;
            }
            (MODEM, "getBasebandVersion") => {
                p.s("titan-waydroid");
            }
            (MODEM, "getDeviceIdentity") => {
                p.s(&self.ids.imei).s("01").s("").s("");
            }
            (MODEM, "getRadioCapability" | "setRadioCapability") => {
                // GSM, UMTS, HSPA, LTE
                let raf = 65536 | 8 | 2048 | 16384;
                p.obj(|p| {
                    p.i32(0).i32(0).i32(raf).s("titan-lm0").i32(0);
                });
            }
            (MODEM, "getHardwareConfig") => {
                p.i32(0);
            }
            (MODEM, "getModemStackStatus") => {
                p.bool(true);
            }
            (MODEM, "enableModem" | "sendDeviceState" | "requestShutdown") => {}
            // ---- SIM ----
            (SIM, "getIccCardStatus") => {
                let iccid = self.ids.iccid.clone();
                p.obj(|p| {
                    p.i32(1).i32(0).i32(0).i32(-1).i32(-1);
                    p.objs(&[()], |p, _| {
                        p.i32(2).i32(5).i32(2).s(USIM_AID).s("USIM").bool(false).i32(3).i32(0);
                    });
                    p.s("").s(&iccid).s("");
                    p.obj(|p| {
                        p.i32(0).i32(0);
                    });
                });
            }
            (SIM, "getImsiForApp") => {
                p.s(&self.imsi());
            }
            (SIM, "iccIoForApp") => {
                let Arg::IccIo { command, file, p1, p2, p3 } = arg else { return };
                let _ = (p1, p2);
                let (mcc, mnc) = self.mcc_mnc();
                let _ = mcc;
                let content: Option<Vec<u8>> = match file {
                    0x2fe2 => Some(swapped_bcd(&self.ids.iccid)),
                    // EF_AD: normal operation, the MNC's length
                    0x6fad => Some(vec![0, 0, 0, mnc.len() as u8]),
                    // EF_SPN: the name shown, from the carrier
                    0x6f46 => {
                        let mut v = vec![0x01];
                        let mut n: Vec<u8> = carrier_name().bytes().filter(|b| b.is_ascii()).take(16).collect();
                        n.resize(16, 0xff);
                        v.extend(n);
                        Some(v)
                    }
                    _ => None,
                };
                let (sw1, sw2, data) = match (content, command) {
                    (None, _) => (0x6a, 0x82, String::new()),
                    (Some(c), 0xc0) => (0x90, 0, smspdu::hex(&get_response(file, c.len()))),
                    (Some(c), 0xb0) => {
                        let n = if p3 == 0 { c.len() } else { (p3 as usize).min(c.len()) };
                        (0x90, 0, smspdu::hex(&c[..n]))
                    }
                    (Some(_), _) => (0x6d, 0, String::new()),
                };
                p.obj(|p| {
                    p.i32(sw1).i32(sw2).s(&data);
                });
            }
            (SIM, "areUiccApplicationsEnabled") => {
                p.bool(true);
            }
            (SIM, "getFacilityLockForApp") => {
                p.i32(0);
            }
            (SIM, "enableUiccApplications" | "reportStkServiceIsRunning" | "setCdmaSubscriptionSource" | "setUiccSubscription") => {}
            // ---- network ----
            (NETWORK, "getVoiceRegistrationState") => self.reg_state(&mut p, 3),
            (NETWORK, "getDataRegistrationState") => self.reg_state(&mut p, 14),
            (NETWORK, "getOperator") => {
                let (mcc, mnc) = self.mcc_mnc();
                let name = carrier_name();
                if self.registered {
                    p.s(&name).s(&name).s(&format!("{mcc}{mnc}"));
                } else {
                    p.s("").s("").s("");
                }
            }
            (NETWORK, "getSignalStrength") => signal_strength(&mut p, self.signal),
            (NETWORK, "getNetworkSelectionMode") => {
                p.bool(false);
            }
            (NETWORK, "getAllowedNetworkTypesBitmap") => {
                p.i32(65536 | 8 | 2048 | 16384);
            }
            (NETWORK, "getVoiceRadioTechnology") => {
                p.i32(3);
            }
            (NETWORK, "getImsRegistrationState") => {
                p.bool(false).i32(0);
            }
            (NETWORK, "getCellInfoList" | "getSystemSelectionChannels" | "getAvailableBandModes") => {
                p.i32(0);
            }
            (NETWORK, "getBarringInfo") => {
                p.noinit().i32(0);
            }
            (NETWORK, "isNrDualConnectivityEnabled") => {
                p.bool(false);
            }
            (NETWORK, "getUsageSetting") => {
                p.i32(1);
            }
            (
                NETWORK,
                "setAllowedNetworkTypesBitmap" | "setBandMode" | "setCellInfoListRate" | "setIndicationFilter"
                | "setLinkCapacityReportingCriteria" | "setLocationUpdates" | "setNetworkSelectionModeAutomatic"
                | "setNrDualConnectivityState" | "setSignalStrengthReportingCriteria" | "setSuppServiceNotifications"
                | "setSystemSelectionChannels" | "setUsageSetting",
            ) => {}
            // ---- data ----
            (DATA, "setupDataCall") => {
                if !self.registered {
                    self.respond(ifc, name, serial, INVALID_STATE, P::new());
                    return;
                }
                self.data_up = true;
                self.data_call(&mut p);
                self.respond(ifc, name, serial, NONE, p);
                self.data_list_changed();
                return;
            }
            (DATA, "deactivateDataCall") => {
                self.data_up = false;
                self.ok(ifc, name, serial);
                self.data_list_changed();
                return;
            }
            (DATA, "getDataCallList") => {
                if self.data_up {
                    p.i32(1);
                    self.data_call(&mut p);
                } else {
                    p.i32(0);
                }
            }
            (DATA, "setDataAllowed" | "setDataProfile" | "setInitialAttachApn" | "setDataThrottling") => {}
            // ---- messaging ----
            (MESSAGING, "sendSms" | "sendSmsExpectMore") => {
                self.send_sms(serial, name, arg);
                return;
            }
            (MESSAGING, "getSmscAddress") => {
                p.s("");
            }
            (MESSAGING, "getGsmBroadcastConfig") => {
                p.i32(0);
            }
            (
                MESSAGING,
                "acknowledgeLastIncomingGsmSms" | "acknowledgeIncomingGsmSmsWithPdu" | "reportSmsMemoryStatus"
                | "setGsmBroadcastActivation" | "setGsmBroadcastConfig" | "setSmscAddress",
            ) => {}
            // ---- voice ----
            (VOICE, "getCurrentCalls") => self.calls_list(&mut p),
            (VOICE, "dial" | "emergencyDial") => {
                let Arg::Str(number) = arg else {
                    self.respond(ifc, name, serial, GENERIC_FAILURE, p);
                    return;
                };
                // no emergency calls through a world: failed at once, titan-ims never asked
                if refused(name, &number) {
                    eprintln!("titan-waydroid: radio: refused an emergency number");
                    self.respond(ifc, name, serial, GENERIC_FAILURE, P::new());
                    return;
                }
                // answered when titan-ims's call shows up (ims_event), so the first poll finds it
                self.dialing = Some((serial, Instant::now()));
                self.ims_cmd(json!({"cmd": "dial", "number": number}));
                if self.ims.is_none() {
                    self.dialing = None;
                    self.respond(ifc, name, serial, GENERIC_FAILURE, P::new());
                }
                return;
            }
            (VOICE, "acceptCall") => {
                if let Some(id) = self.find(|c| c.incoming && c.state == "incoming") {
                    self.ims_cmd(json!({"cmd": "answer", "id": id}));
                }
            }
            (VOICE, "hangup") => {
                let Arg::Int(index) = arg else { return };
                if let Some(id) = self.find(|c| c.index == index) {
                    self.ims_cmd(json!({"cmd": "hangup", "id": id}));
                }
            }
            (VOICE, "rejectCall") => {
                if let Some(id) = self.find(|c| c.state == "incoming") {
                    self.ims_cmd(json!({"cmd": "hangup", "id": id}));
                }
            }
            (VOICE, "hangupWaitingOrBackground") => {
                let ids: Vec<u64> = self.calls.iter().filter(|(_, c)| c.state == "incoming" || c.state == "held").map(|(i, _)| *i).collect();
                for id in ids {
                    self.ims_cmd(json!({"cmd": "hangup", "id": id}));
                }
            }
            (VOICE, "hangupForegroundResumeBackground") => {
                let active: Vec<u64> = self.calls.iter().filter(|(_, c)| matches!(c.state.as_str(), "active" | "dialing" | "ringing") && !c.incoming || c.state == "active").map(|(i, _)| *i).collect();
                for id in active {
                    self.ims_cmd(json!({"cmd": "hangup", "id": id}));
                }
                if let Some(id) = self.find(|c| c.state == "held") {
                    self.ims_cmd(json!({"cmd": "hold", "id": id, "on": false}));
                }
            }
            (VOICE, "switchWaitingOrHoldingAndActive") => {
                let waiting = self.find(|c| c.state == "incoming");
                let active = self.find(|c| c.state == "active");
                let held = self.find(|c| c.state == "held");
                match (waiting, active, held) {
                    (Some(w), Some(a), _) => {
                        self.ims_cmd(json!({"cmd": "hold", "id": a, "on": true}));
                        self.ims_cmd(json!({"cmd": "answer", "id": w}));
                    }
                    (Some(w), None, _) => self.ims_cmd(json!({"cmd": "answer", "id": w})),
                    (None, Some(_), Some(_)) => self.ims_cmd(json!({"cmd": "swap"})),
                    (None, Some(a), None) => self.ims_cmd(json!({"cmd": "hold", "id": a, "on": true})),
                    (None, None, Some(h)) => self.ims_cmd(json!({"cmd": "hold", "id": h, "on": false})),
                    _ => {}
                }
            }
            (VOICE, "conference") => self.ims_cmd(json!({"cmd": "merge"})),
            (VOICE, "sendDtmf" | "startDtmf") => {
                if let Arg::Str(s) = &arg {
                    for d in s.chars() {
                        self.ims_cmd(json!({"cmd": "dtmf", "digit": d.to_string()}));
                    }
                }
            }
            (VOICE, "stopDtmf") => {}
            (VOICE, "setMute") => {
                self.muted = matches!(arg, Arg::Bool(true));
                self.ims_cmd(json!({"cmd": "mute", "on": self.muted}));
            }
            (VOICE, "getMute") => {
                p.bool(self.muted);
            }
            (VOICE, "getLastCallFailCause") => {
                p.obj(|p| {
                    p.i32(self.last_fail).s("");
                });
            }
            (VOICE, "sendUssd") => {
                if let Arg::Str(code) = &arg {
                    self.ims_cmd(json!({"cmd": "ussd", "code": code}));
                }
            }
            (VOICE, "cancelPendingUssd") => self.ims_cmd(json!({"cmd": "ussd-cancel"})),
            (VOICE, "getClir") => {
                p.i32(0).i32(4);
            }
            (VOICE, "getClip") => {
                p.i32(0);
            }
            (VOICE, "getCallWaiting") => {
                p.bool(true).i32(1);
            }
            (VOICE, "getTtyMode") => {
                p.i32(0);
            }
            (VOICE, "getPreferredVoicePrivacy" | "isVoNrEnabled") => {
                p.bool(false);
            }
            (VOICE, "setClir" | "setTtyMode" | "setPreferredVoicePrivacy" | "setCallWaiting" | "exitEmergencyCallbackMode") => {}
            _ => {
                eprintln!("titan-waydroid: radio: {name} not supported");
                self.respond(ifc, name, serial, REQUEST_NOT_SUPPORTED, P::new());
                return;
            }
        }
        self.respond(ifc, name, serial, NONE, p);
    }

    fn find(&self, f: impl Fn(&Call) -> bool) -> Option<u64> {
        self.calls.iter().find(|(_, c)| f(c)).map(|(i, _)| *i)
    }

    fn data_list_changed(&self) {
        let mut p = P::new();
        p.i32(0);
        if self.data_up {
            p.i32(1);
            self.data_call(&mut p);
        } else {
            p.i32(0);
        }
        self.indicate(DATA, "dataCallListChanged", p);
    }

    fn send_sms(&mut self, serial: i32, name: &str, arg: Arg) {
        let fail = |s: &State, e: i32| s.respond(MESSAGING, name, serial, e, sms_result(0));
        let Arg::Sms(hex) = arg else { return fail(self, GENERIC_FAILURE) };
        let Some(sub) = smspdu::unhex(&hex).and_then(|b| smspdu::read_submit(&b)) else {
            return fail(self, GENERIC_FAILURE);
        };
        self.message_ref = (self.message_ref + 1) % 256;
        let text = match sub.part {
            None => sub.text,
            Some((r, count, seq)) => {
                let key = (sub.to.clone(), r);
                let e = self.parts.entry(key.clone()).or_insert((count, BTreeMap::new()));
                e.1.insert(seq, sub.text);
                if (e.1.len() as u8) < e.0 {
                    // a part before the last: taken, sent with the last
                    self.respond(MESSAGING, name, serial, NONE, sms_result(self.message_ref));
                    return;
                }
                let (_, parts) = self.parts.remove(&key).unwrap_or_default();
                parts.into_values().collect()
            }
        };
        if self.ims.is_none() {
            return fail(self, SMS_SEND_FAIL_RETRY);
        }
        let tag = format!("android-{}", self.next_tag);
        self.next_tag += 1;
        self.sms_tags.insert(tag.clone(), serial);
        self.ims_cmd(json!({"cmd": "sms", "to": sub.to, "text": text, "tag": tag}));
    }

    fn ims_event(&mut self, v: &Value) {
        let ev = v["ev"].as_str().unwrap_or("");
        match ev {
            "status" => {
                let reg = v["registered"].as_bool().unwrap_or(false);
                if let Some(m) = v["mccmnc"].as_str().filter(|m| !m.is_empty()) {
                    self.mccmnc = m.to_string();
                }
                if reg != self.registered {
                    self.registered = reg;
                    self.network_changed();
                }
                // the calls titan-ims has now (after a reconnect)
                if let Some(list) = v["calls"].as_array() {
                    for c in list {
                        self.call_event(c);
                    }
                }
            }
            "registered" => {
                if !self.registered {
                    self.registered = true;
                    self.network_changed();
                }
            }
            "call" => self.call_event(v),
            "sms" => {
                let (Some(from), Some(text)) = (v["from"].as_str(), v["text"].as_str()) else { return };
                let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                self.deliver_ref = self.deliver_ref.wrapping_add(1);
                for pdu in smspdu::deliver(from, text, utc(now), self.deliver_ref) {
                    let mut p = P::new();
                    p.i32(0).bytes(&pdu);
                    self.indicate(MESSAGING, "newSms", p);
                }
            }
            "sms-state" => {
                let id = v["id"].as_i64().unwrap_or(-1);
                let state = v["state"].as_str().unwrap_or("");
                if let Some(tag) = v["tag"].as_str() {
                    if let Some(serial) = self.sms_tags.remove(tag) {
                        self.sms_ids.insert(id, serial);
                    }
                    return;
                }
                if matches!(state, "sent" | "failed")
                    && let Some(serial) = self.sms_ids.remove(&id)
                {
                    let e = if state == "sent" { NONE } else { SMS_SEND_FAIL_RETRY };
                    self.message_ref = (self.message_ref + 1) % 256;
                    self.respond(MESSAGING, "sendSms", serial, e, sms_result(self.message_ref));
                }
            }
            "error" => {
                if let Some(serial) = v["tag"].as_str().and_then(|t| self.sms_tags.remove(t)) {
                    self.respond(MESSAGING, "sendSms", serial, SMS_SEND_FAIL_RETRY, sms_result(0));
                }
            }
            "ussd" => {
                let state = v["state"].as_str().unwrap_or("");
                let mode = match state {
                    "request" => 1,
                    "notify" | "done" => 0,
                    "ended" => 2,
                    "failed" => 4,
                    _ => return,
                };
                let mut p = P::new();
                p.i32(0).i32(mode).s(v["text"].as_str().unwrap_or(""));
                self.indicate(VOICE, "onUssd", p);
            }
            _ => {}
        }
    }

    fn call_event(&mut self, v: &Value) {
        let Some(id) = v["id"].as_u64() else { return };
        let state = v["state"].as_str().unwrap_or("").to_string();
        let incoming = v["dir"].as_str() == Some("in");
        let number = v["number"].as_str().unwrap_or("").to_string();
        let was = self.calls.get(&id).map(|c| c.state.clone());
        if state == "ended" {
            if self.calls.remove(&id).is_some() {
                self.last_fail = if v["reason"].as_str().is_some_and(|r| r.contains("busy")) { 17 } else { 16 };
                self.unsolicited(VOICE, "callStateChanged");
            }
            if let Some((serial, _)) = self.dialing.take_if(|_| !incoming) {
                self.respond(VOICE, "dial", serial, GENERIC_FAILURE, P::new());
            }
            return;
        }
        if was.as_deref() == Some(state.as_str()) {
            return;
        }
        let index = match self.calls.get(&id) {
            Some(c) => c.index,
            None => (1..=7).find(|i| !self.calls.values().any(|c| c.index == *i)).unwrap_or(7),
        };
        self.calls.insert(id, Call { index, state: state.clone(), incoming, number });
        if !incoming && let Some((serial, _)) = self.dialing.take() {
            self.ok(VOICE, "dial", serial);
        }
        self.unsolicited(VOICE, "callStateChanged");
        if state == "incoming" && was.is_none() {
            let mut p = P::new();
            p.i32(0).bool(true).obj(|p| {
                p.bool(false).byte(0).byte(0).byte(0);
            });
            self.indicate(VOICE, "callRing", p);
        }
    }
}

fn sms_result(message_ref: i32) -> P {
    let mut p = P::new();
    p.obj(|p| {
        p.i32(message_ref).s("").i32(-1);
    });
    p
}

/// the VINTF manifest fragment declaring the services (the daemon puts it in the container's
/// vendor partition): the framework only looks up radio services the manifest declares
pub fn manifest() -> String {
    let mut s = String::from("<manifest version=\"1.0\" type=\"device\">\n");
    for (pkg, name, inst) in IFACES {
        s += &format!("    <hal format=\"aidl\">\n        <name>android.hardware.radio.{pkg}</name>\n        <fqname>{name}/{inst}</fqname>\n    </hal>\n");
    }
    s + "</manifest>\n"
}

/// the telephony features Android's apps and services check (Android 13 split the radio's
/// abilities into these)
pub const FEATURES: &str = "<permissions>
    <feature name=\"android.hardware.telephony\" />
    <feature name=\"android.hardware.telephony.gsm\" />
    <feature name=\"android.hardware.telephony.calling\" />
    <feature name=\"android.hardware.telephony.messaging\" />
    <feature name=\"android.hardware.telephony.data\" />
    <feature name=\"android.hardware.telephony.radio.access\" />
    <feature name=\"android.hardware.telephony.subscription\" />
</permissions>
";

/// Android's dial that a world may not place: any emergencyDial, and a plain dial of an
/// emergency number (titan-radio-bridge's list: the usual ones and the network's)
fn refused(request: &str, number: &str) -> bool {
    request == "emergencyDial" || titan_radio_bridge::emergency::is_emergency(number)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parcel::Bytes;

    #[test]
    fn names_and_codes() {
        assert_eq!(service_names()[1], "android.hardware.radio.modem.IRadioModem/slot1");
        assert_eq!(service_names()[0], "android.hardware.radio.config.IRadioConfig/default");
        // dial is the voice interface's 4th request; hangup is answered by hangupConnectionResponse
        assert_eq!(req(VOICE).iter().position(|n| *n == "dial"), Some(3));
        let h = req(VOICE).iter().position(|n| *n == "hangup").unwrap();
        assert_eq!(t::VOICE_RESP[answer(VOICE)[h].unwrap() as usize - 1], "hangupConnectionResponse");
        assert!(manifest().contains("<fqname>IRadioVoice/slot1</fqname>"));
    }

    #[test]
    fn dates() {
        assert_eq!(utc(0), (1970, 1, 1, 0, 0, 0));
        assert_eq!(utc(1_795_964_645), (2026, 11, 29, 15, 4, 5));
        assert_eq!(utc(951_782_400), (2000, 2, 29, 0, 0, 0));
    }

    #[test]
    fn records() {
        assert_eq!(swapped_bcd("8901"), vec![0x98, 0x10]);
        assert_eq!(swapped_bcd("891"), vec![0x98, 0xf1]);
        let r = get_response(0x2fe2, 10);
        assert_eq!((r[2], r[3], r[4], r[5], r[6], r[13]), (0, 10, 0x2f, 0xe2, 4, 0));
    }

    #[test]
    fn response_info_layout() {
        // RadioResponseInfo as an argument: 1, size 16, type, serial, error
        let mut p = P::new();
        p.obj(|p| {
            p.i32(0).i32(42).i32(6);
        });
        let mut r = Bytes(&p.0, 0);
        assert!(r.parcelable());
        assert_eq!((r.i32(), r.i32(), r.i32()), (Some(0), Some(42), Some(6)));
        assert_eq!(&p.0[4..8], &16i32.to_le_bytes());
    }

    #[test]
    fn emergency_dials_refused() {
        // offline only: never dial one to try this
        assert!(refused("emergencyDial", "5551234"));
        for n in ["911", "112", "999", "+112", "*31#911"] {
            assert!(refused("dial", n), "{n}");
        }
        assert!(!refused("dial", "5551234567"));
    }

}
