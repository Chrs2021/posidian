//! titan-net: the phone's radios and uplinks (docs/modem.md, "Network switches").
//!
//!     titan-net status            the state, as JSON
//!     titan-net wifi on|off       Wi-Fi; stays off across boots
//!     titan-net airplane on|off   Wi-Fi, Bluetooth and the modem off; off restores them
//!     titan-net cell on|off       cellular data as the fallback when Wi-Fi has no route, and
//!                                 for MMS (titan-ims asks for it through DATA_WANTED)
//!     titan-net voice on|off      the modem on and registered, for calls over LTE (titan-ims)
//!     titan-net emergency on|off  the radio on for an emergency call, whatever airplane mode
//!                                 says and with no SIM; off again once the call (and its
//!                                 callback window) is over. Nothing saved.
//!     titan-net apn MCCMNC data|ims APN|default
//!                                 the network's data or IMS APN in /etc/titan/carrier.conf
//!                                 (titan-carrier), or back to what the database and the
//!                                 standards give; taken at the modem's next start
//!     titan-net daemon            titan-net.service: applies the state, runs the fallback
//!
//! LTE sits behind Wi-Fi by route metric (wlan0 600, LTE 1024), so traffic moves back to
//! Wi-Fi as soon as it has a route. The modem service holds the phone awake while it runs, so
//! fallback costs battery; it starts only once Wi-Fi has had no route for a while, and cell
//! is off until asked for.
//!
//! The carrier's LTE is IPv6 only, so IPv4 over it is 464XLAT: tayga translates between a
//! tun device with IPv4 addresses and the carrier's NAT64 (Clat, below).
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::net::Ipv6Addr;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::{exit, Child, Command, Stdio};
use std::thread::{self, sleep};
use std::time::{Duration, Instant};

const STATE: &str = "/var/lib/titan-net/state.json";
// a fresh install has calls on (the modem up and registered, titan-ims); the user's switches
// are kept in STATE from then on
const DEFAULTS: [(&str, bool); 7] = [
    ("wifi", true),
    ("cell", false),
    ("voice", true),
    ("airplane", false),
    ("bt_restore", false),
    ("modem_restore", false),
    ("cell_started_modem", false),
];
const WPA: &str = "wpa_supplicant@wlan0";
const MODEM: &str = "titan-modem";
const IMS: &str = "titan-ims";
const IMS_METRIC: &str = "metric 4096"; // titan-ims's route on its own interface, not data's
const LTEDATA: &str = "/usr/local/bin/titan-ltedata";
const GRACE: u64 = 15; // seconds without a Wi-Fi route before LTE comes up
// titan-ims writes this when an MMS needs the carrier's network (the MMSC is only reachable from
// it) and there is no data: data comes up then, Wi-Fi or not. Each write (its time) is one
// request, answered once; one older than WANTED_FOR is stale
const DATA_WANTED: &str = "/run/titan-net/data-wanted";
const WANTED_FOR: u64 = 120;
const TICK: u64 = 5;
const CLAT: &str = "clat";
const CLAT_DIR: &str = "/run/titan-net";
const CLAT_V4: &str = "192.0.0.1"; // the RFC 7335 range for this
const TAYGA_V4: &str = "192.0.0.2";
const CLAT_METRIC: &str = "2048"; // behind Wi-Fi's IPv4 route
const CLAT_MTU: &str = "1400"; // LTE's 1428, less translation's growth with a fragment header
const FORWARD: &str = "/proc/sys/net/ipv6/conf/all/forwarding";
const MODEM_UP: [&str; 5] = ["disabled", "enabled", "searching", "registered", "connected"];

const USAGE: &str = "usage: titan-net status | daemon | wifi|airplane|cell|voice|emergency on|off | apn MCCMNC data|ims APN|default";
/// an emergency call's radio is wanted (titan-net emergency on): the time it was asked, and
/// "radio" once the radio was turned on by hand (no SIM)
const EMERGENCY: &str = "/run/titan-net/emergency";
/// titan-ims's emergency instance, alive through the call and its callback window
const IMS_SOS_SOCKET: &str = "/run/titan-ims-sos.sock";
/// the radio stays on this long after `emergency on` even with no call seen (the call's setup)
const EMERGENCY_HOLD: u64 = 180;

/// The modem picks the interface
fn devs() -> impl Iterator<Item = String> {
    (0..8).map(|i| format!("ccmni{i}"))
}

fn exists(dev: &str) -> bool {
    Path::new(&format!("/sys/class/net/{dev}")).exists()
}

// ---- the state file: a flat JSON object of booleans ----

/// The switches, in the order they're written; keys the file has beyond the defaults are kept
struct State(Vec<(String, bool)>);

impl State {
    fn get(&self, k: &str) -> bool {
        self.0.iter().find(|(n, _)| n == k).map_or(false, |(_, v)| *v)
    }

    fn set(&mut self, k: &str, v: bool) {
        match self.0.iter_mut().find(|(n, _)| n == k) {
            Some(e) => e.1 = v,
            None => self.0.push((k.to_string(), v)),
        }
    }

    fn parse(text: &str) -> Option<Vec<(String, bool)>> {
        let body = text.trim().strip_prefix('{')?.strip_suffix('}')?;
        let mut out = vec![];
        for item in body.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            let (k, v) = item.split_once(':')?;
            let k = k.trim().strip_prefix('"')?.strip_suffix('"')?;
            let v = match v.trim() {
                "true" => true,
                "false" => false,
                _ => return None,
            };
            out.push((k.to_string(), v));
        }
        Some(out)
    }

    fn load() -> State {
        let mut st = State(DEFAULTS.iter().map(|(k, v)| (k.to_string(), *v)).collect());
        if let Some(saved) = fs::read_to_string(STATE).ok().and_then(|t| State::parse(&t)) {
            for (k, v) in saved {
                st.set(&k, v);
            }
        }
        st
    }

    fn json(&self) -> String {
        let items: Vec<String> = self.0.iter().map(|(k, v)| format!("\"{k}\": {v}")).collect();
        format!("{{{}}}", items.join(", "))
    }

    /// One switch, written over the file as it is now: the daemon holds its copy across
    /// long waits (a modem restart), and saving that whole would undo a command given meanwhile
    fn save_one(&mut self, k: &str, v: bool) {
        self.set(k, v);
        let mut now = State::load();
        now.set(k, v);
        now.save();
    }

    fn save(&self) {
        let r = fs::create_dir_all(Path::new(STATE).parent().unwrap()).and_then(|_| {
            let tmp = format!("{STATE}.new");
            fs::write(&tmp, self.json())?;
            fs::rename(&tmp, STATE)
        });
        if let Err(e) = r {
            eprintln!("titan-net: {STATE}: {e}");
        }
    }
}

// ---- programs ----

/// A program's exit code and output; 1 and nothing when it can't start or overruns
fn run_t(c: &[&str], timeout: u64) -> (i32, String) {
    let mut child = match Command::new(c[0])
        .args(&c[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(ch) => ch,
        Err(_) => return (1, String::new()),
    };
    let mut pipe = child.stdout.take().unwrap();
    let reader = thread::spawn(move || {
        let mut s = vec![];
        let _ = pipe.read_to_end(&mut s);
        String::from_utf8_lossy(&s).into_owned()
    });
    let end = Instant::now() + Duration::from_secs(timeout);
    let code = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st.code().unwrap_or(1),
            Ok(None) if Instant::now() < end => sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return (1, String::new());
            }
        }
    };
    (code, reader.join().unwrap_or_default())
}

fn run(c: &[&str]) -> (i32, String) {
    run_t(c, 60)
}

fn active(unit: &str) -> bool {
    run(&["systemctl", "is-active", "--quiet", unit]).0 == 0
}

/// ModemManager's state name, or None without a modem
fn modem_state() -> Option<String> {
    let (rc, out) = run_t(&["mmcli", "-m", "any", "-K"], 10);
    if rc != 0 {
        return None;
    }
    out.lines()
        .find(|l| l.starts_with("modem.generic.state "))
        .and_then(|l| l.split_once(':'))
        .map(|(_, v)| v.trim().to_string())
}

fn modem_is(want: &[&str]) -> bool {
    modem_state().is_some_and(|s| want.contains(&s.as_str()))
}

fn has_route(dev: &str) -> bool {
    ["-4", "-6"]
        .iter()
        .any(|v| !run_t(&["ip", v, "route", "show", "default", "dev", dev], 5).1.trim().is_empty())
}

/// The LTE interface with an address the network gave it, or None
fn cell_dev() -> Option<String> {
    devs().filter(|d| exists(d)).find(|d| {
        !run_t(&["ip", "-o", "addr", "show", "dev", d, "scope", "global"], 5).1.trim().is_empty()
            && !run_t(&["ip", "-6", "route", "show", "default", "dev", d], 5).1.contains(IMS_METRIC)
    })
}

fn cell_up() -> bool {
    cell_dev().is_some()
}

fn ims_up() -> bool {
    devs()
        .filter(|d| exists(d))
        .any(|d| run_t(&["ip", "-6", "route", "show", "default", "dev", &d], 5).1.contains(IMS_METRIC))
}

// ---- APNs ----

/// One network's data or IMS APN in titan-carrier's override file, or removed from it
/// ("default"); the file written beside and renamed over, so a reader never sees half of it
fn set_apn(code: &str, which: &str, value: &str) -> Result<String, String> {
    if !(5..=6).contains(&code.len()) || !code.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("not a network code: {code}"));
    }
    let v = (value != "default").then_some(value);
    if let Some(a) = v {
        if !titan_carrier::valid_apn(a) {
            return Err(format!("not an APN: {a}"));
        }
    }
    let path = Path::new(titan_carrier::OVERRIDES);
    let old = fs::read_to_string(path).unwrap_or_default();
    let new = titan_carrier::set_override(&old, code, &format!("{which}_apn"), v);
    if new != old {
        fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
        let tmp = path.with_extension("conf.new");
        fs::write(&tmp, &new).and_then(|_| fs::rename(&tmp, path)).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    let c = titan_carrier::Carrier::new(&code[..3], &code[3..]);
    let now = if which == "data" { c.data_apn.unwrap_or_else(|| "none".into()) } else { c.ims_apn };
    Ok(format!("{which} APN for {code}: {now} ({})", if which == "data" { c.data_apn_source } else { c.ims_apn_source }))
}

// ---- emergency calls ----

/// Is the emergency radio still wanted? Asked for (the flag) and either recent, the emergency
/// IMS instance alive (the call, then its callback window) or a call through ModemManager (the
/// modem's own emergency call)
fn emergency_wanted() -> bool {
    let Ok(meta) = fs::metadata(EMERGENCY) else { return false };
    let age = meta.modified().ok().and_then(|t| t.elapsed().ok()).map_or(0, |d| d.as_secs());
    age < EMERGENCY_HOLD
        || std::os::unix::net::UnixStream::connect(IMS_SOS_SOCKET).is_ok()
        || run_t(&["mmcli", "-m", "any", "--voice-list-calls"], 10).1.contains("/Call/")
}

/// The radio on for an emergency call, now: the modem started, enabled (airplane mode turned
/// it off), or with no SIM (ModemManager won't enable it: `failed`) or a SIM PIN (`locked`)
/// switched on by hand (AT+EFUN=1, as Android's RIL does), so the modem can camp on any network
/// for the emergency procedure
fn emergency_radio(pdn: &mut Pdn) {
    if !active(MODEM) {
        run_t(&["systemctl", "start", MODEM], 90);
    }
    let state = modem_wait(&["disabled", "enabled", "searching", "registered", "connected", "failed", "locked"], 20);
    match state.as_deref() {
        Some("disabled") => {
            run_t(&["mmcli", "-m", "any", "-e"], 40);
        }
        Some("failed" | "locked") if !fs::read_to_string(EMERGENCY).unwrap_or_default().contains("radio") => {
            let ok = pdn.open().is_some() && pdn.at("AT+EFUN=1").iter().any(|l| l == "OK");
            println!("emergency: no SIM service ({}): radio on by hand: {}", state.unwrap(), if ok { "OK" } else { "failed" });
            if ok {
                let _ = OpenOptions::new().append(true).open(EMERGENCY).and_then(|mut f| f.write_all(b"radio\n"));
            }
        }
        _ => {}
    }
}

fn emergency_on() {
    let _ = fs::create_dir_all(CLAT_DIR);
    let _ = fs::write(EMERGENCY, format!("{}\n", std::process::id()));
    println!("emergency: radio on for an emergency call");
    emergency_radio(&mut Pdn { port: None, buf: String::new() });
}

/// The emergency over: the radio back to what the switches say
fn emergency_end(st: &State) {
    let by_hand = fs::read_to_string(EMERGENCY).unwrap_or_default().contains("radio");
    let _ = fs::remove_file(EMERGENCY);
    println!("emergency: over, the radio back to the switches");
    if by_hand && modem_is(&["failed", "locked"]) {
        // as titan-radioinit leaves the modem: the radio off (EFUN=0)
        let mut p = Pdn { port: None, buf: String::new() };
        if p.open().is_some() {
            p.at("AT+EFUN=0");
        }
    }
    if st.get("airplane") {
        run_t(&["systemctl", "stop", IMS], 30);
        if modem_state().is_some_and(|s| s != "disabled") {
            run_t(&["mmcli", "-m", "any", "-d"], 40);
        }
    }
}

// ---- the registration watchdog ----

/// first wait for a registration, and the longest between tries
const REG_WAIT: u64 = 45;
const REG_WAIT_MAX: u64 = 600;
/// failed disable-enable cycles in a row before the modem itself starts again
const REG_CYCLES: u32 = 2;
const REG_RESTART_EVERY: u64 = 3600;

#[derive(Debug, PartialEq)]
enum RegAct {
    Nothing,
    /// disable and enable the modem (the radio off and on)
    Cycle,
    /// restart the modem service (a fresh boot of the modem)
    Restart,
}

/// Enabling doesn't always reach the network (docs/modem.md, "Status bar signal": no
/// registration in 25 s, then 1-2 s on the next enable), and nothing tried again. While the
/// modem is enabled or searching but not registered, this cycles it after REG_WAIT, then after
/// twice as long each time up to REG_WAIT_MAX (no coverage costs a cycle every 10 minutes);
/// after REG_CYCLES failed cycles in a row the modem service restarts, at most once an hour.
/// A registration starts it over.
struct RegWatch {
    since: Option<Instant>,
    cycles: u32,
    wait: Duration,
    restarted: Option<Instant>,
}

impl RegWatch {
    fn new() -> RegWatch {
        RegWatch { since: None, cycles: 0, wait: Duration::from_secs(REG_WAIT), restarted: None }
    }

    fn step(&mut self, state: Option<&str>, now: Instant) -> RegAct {
        match state {
            Some("registered" | "connected") => {
                let restarted = self.restarted;
                *self = RegWatch::new();
                self.restarted = restarted;
                RegAct::Nothing
            }
            Some("enabled" | "searching") => {
                let since = *self.since.get_or_insert(now);
                if now.duration_since(since) < self.wait {
                    return RegAct::Nothing;
                }
                self.since = None;
                self.wait = (self.wait * 2).min(Duration::from_secs(REG_WAIT_MAX));
                let may_restart = self.restarted.is_none_or(|t| now.duration_since(t) >= Duration::from_secs(REG_RESTART_EVERY));
                if self.cycles >= REG_CYCLES && may_restart {
                    self.cycles = 0;
                    self.restarted = Some(now);
                    RegAct::Restart
                } else {
                    self.cycles += 1;
                    RegAct::Cycle
                }
            }
            // disabled (enabled below), locked (a SIM PIN), failed (no SIM), between states,
            // or no modem: nothing to time
            _ => {
                self.since = None;
                RegAct::Nothing
            }
        }
    }
}

/// what ModemManager says about the registration, for the log: no identities, only states
fn reg_info() -> String {
    let (_, out) = run_t(&["mmcli", "-m", "any", "-K"], 10);
    let keys = [
        ("modem.generic.state ", "state"),
        ("modem.3gpp.registration-state ", "3gpp"),
        ("modem.generic.signal-quality.value ", "signal %"),
        ("modem.generic.access-technologies.value[1] ", "access"),
        ("modem.generic.state-failed-reason ", "failed"),
    ];
    keys.iter()
        .filter_map(|(k, name)| out.lines().find(|l| l.starts_with(k)).and_then(|l| l.split_once(':')).map(|(_, v)| format!("{name} {}", v.trim())))
        .filter(|s| !s.ends_with(" --"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// For calls: the modem on and on the network, whatever data is doing
fn voice_keep(watch: &mut RegWatch) {
    if !active(MODEM) {
        run_t(&["systemctl", "start", MODEM], 90);
    }
    let state = modem_wait(&MODEM_UP, 20);
    if state.as_deref() == Some("disabled") {
        run(&["mmcli", "-m", "any", "-e"]);
    }
    match watch.step(state.as_deref(), Instant::now()) {
        RegAct::Nothing => {}
        RegAct::Cycle => {
            println!("registration watchdog: not registered ({}): disabling and enabling the modem, next try in {} s", reg_info(), watch.wait.as_secs());
            run_t(&["mmcli", "-m", "any", "-d"], 40);
            run_t(&["mmcli", "-m", "any", "-e"], 40);
        }
        RegAct::Restart => {
            println!("registration watchdog: still not registered after {REG_CYCLES} cycles ({}): restarting the modem", reg_info());
            run_t(&["systemctl", "restart", MODEM], 90);
        }
    }
    if !active(IMS) {
        run(&["systemctl", "start", "--no-block", IMS]);
    }
}

fn apply_wifi(on: bool) {
    if on {
        run(&["systemctl", "enable", "--now", WPA]);
        run(&["ip", "link", "set", "wlan0", "up"]);
    } else {
        run(&["systemctl", "disable", "--now", WPA]);
        run(&["ip", "link", "set", "wlan0", "down"]);
    }
}

fn modem_wait(want: &[&str], secs: u64) -> Option<String> {
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        if let Some(s) = modem_state().filter(|s| want.contains(&s.as_str())) {
            return Some(s);
        }
        sleep(Duration::from_secs(2));
    }
    None
}

/// Off the network: there is no taking down the only PDN without a restart
fn cell_stop(st: &mut State) {
    if active(MODEM) && (cell_up() || st.get("cell_started_modem")) {
        let verb = if st.get("cell_started_modem") && !st.get("voice") { "stop" } else { "restart" };
        run_t(&["systemctl", verb, MODEM], 90);
    }
    st.save_one("cell_started_modem", false);
}

/// A request for data from titan-ims (DATA_WANTED), by its time, while it is fresh
fn data_wanted() -> Option<std::time::SystemTime> {
    let t = fs::metadata(DATA_WANTED).and_then(|m| m.modified()).ok()?;
    let age = std::time::SystemTime::now().duration_since(t).unwrap_or_default();
    (age.as_secs() < WANTED_FOR).then_some(t)
}

/// `restart`: on a failed start, restart the modem for a clean PDN report (the fallback; not for
/// an MMS's request, which would drop the IMS registration each time one failed)
fn cell_start(st: &mut State, restart: bool) {
    if !active(MODEM) {
        st.save_one("cell_started_modem", true);
        run_t(&["systemctl", "start", MODEM], 90);
    }
    if modem_wait(&MODEM_UP, 40).is_none() {
        return;
    }
    if modem_is(&["disabled"]) {
        run(&["mmcli", "-m", "any", "-e"]);
    }
    if modem_wait(&["registered", "connected"], 25).is_none() {
        // enabling does not always reach the network: once more from off
        run_t(&["mmcli", "-m", "any", "-d"], 40);
        return;
    }
    let (rc, out) = run(&[LTEDATA, "--default"]);
    let out = out.trim();
    println!("ltedata: {}", if out.is_empty() { format!("rc {rc}") } else { out.to_string() });
    if rc != 0 && !cell_up() && restart {
        // an active PDN gets no second report: restart for a clean one
        run_t(&["systemctl", "restart", MODEM], 90);
    }
}

/// The PDN is gone: take its address away, so the next tick brings up a new one
fn cell_forget() {
    for d in devs().filter(|d| exists(d)) {
        run_t(&["ip", "addr", "flush", "dev", &d], 5);
        run_t(&["ip", "link", "set", &d, "down"], 5);
    }
}

// ---- the PDN check ----

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}
const POLLIN: i16 = 1;

extern "C" {
    fn poll(fds: *mut PollFd, nfds: u64, timeout: i32) -> i32;
}

fn readable(fd: i32, ms: i32) -> bool {
    let mut p = PollFd { fd, events: POLLIN, revents: 0 };
    unsafe { poll(&mut p, 1, ms) > 0 }
}

/// Addresses in the modem's reports, for the log: runs of 7 or more hex digits, dots and
/// colons become <a>
fn mask_addrs(line: &str) -> String {
    let addr_char = |c: char| c.is_ascii_hexdigit() || c == '.' || c == ':';
    let mut out = String::new();
    let mut run = String::new();
    for c in line.chars().chain(std::iter::once('\0')) {
        if c != '\0' && addr_char(c) {
            run.push(c);
            continue;
        }
        out += if run.chars().count() >= 7 { "<a>" } else { &run };
        run.clear();
        if c != '\0' {
            out.push(c);
        }
    }
    out
}

/// An active context in AT+CGACT?'s answer: "+CGACT: <cid>,1"
fn cgact_on(line: &str) -> bool {
    line.strip_prefix("+CGACT: ")
        .and_then(|r| r.split_once(','))
        .is_some_and(|(cid, st)| !cid.is_empty() && cid.bytes().all(|b| b.is_ascii_digit()) && st.starts_with('1'))
}

/// Is the PDN still up? ccmni0 keeps its address after the network or the modem drops it,
/// and ltedata.py is gone by then. On its own AT channel, which also logs the modem's reports.
struct Pdn {
    port: Option<File>,
    buf: String,
}

impl Pdn {
    const PORT: &'static str = "/dev/radio/cmd3";

    fn close(&mut self) {
        self.port = None;
        self.buf.clear();
    }

    fn lines(&mut self, secs: u64, until: Option<&str>) -> Vec<String> {
        let mut out = vec![];
        let end = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < end {
            let Some(port) = self.port.as_mut() else { break };
            if readable(port.as_raw_fd(), 100) {
                let mut b = [0u8; 4096];
                match port.read(&mut b) {
                    Ok(n) if n > 0 => self.buf += &String::from_utf8_lossy(&b[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
                    _ => {
                        self.close();
                        break;
                    }
                }
            }
            while let Some(i) = self.buf.find("\r\n") {
                let line = self.buf[..i].trim().to_string();
                self.buf.drain(..i + 2);
                if line.starts_with("+CGEV") {
                    println!("modem: {}", mask_addrs(&line).chars().take(80).collect::<String>());
                } else if !line.is_empty() {
                    out.push(line.clone());
                }
                if Some(line.as_str()) == until || line.contains("ERROR") {
                    return out;
                }
            }
        }
        out
    }

    fn at(&mut self, cmd: &str) -> Vec<String> {
        let Some(port) = self.port.as_mut() else { return vec![] };
        if port.write_all(format!("{cmd}\r").as_bytes()).is_err() {
            self.close();
            return vec![];
        }
        self.lines(3, Some("OK"))
    }

    fn open(&mut self) -> Option<()> {
        if self.port.is_none() {
            const O_NOCTTY: i32 = 0o400;
            const O_NONBLOCK: i32 = 0o4000;
            let f = OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(O_NOCTTY | O_NONBLOCK)
                .open(Self::PORT)
                .ok()?;
            self.port = Some(f);
            self.at("ATE0");
            self.at("AT+CGEREP=2,1");
        }
        Some(())
    }

    /// True or false, or None when it cannot tell
    fn active(&mut self) -> Option<bool> {
        self.open()?;
        let lines = self.at("AT+CGACT?");
        if !lines.iter().any(|l| l == "OK") {
            return None;
        }
        let n = lines.iter().filter(|l| cgact_on(l)).count();
        Some(n >= if ims_up() { 2 } else { 1 }) // IMS's PDN is not data's
    }
}

// ---- 464XLAT ----

/// A /64 network: its first 64 bits
fn net64(a: Ipv6Addr) -> Ipv6Addr {
    Ipv6Addr::from(u128::from(a) >> 64 << 64)
}

fn random64() -> u128 {
    let mut b = [0u8; 8];
    let _ = File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b));
    u64::from_ne_bytes(b) as u128
}

/// LTE's global /64 in `ip -o addr` output
fn parse_lte_net(out: &str) -> Option<Ipv6Addr> {
    out.lines().find_map(|l| {
        let mut toks = l.split_whitespace();
        toks.find(|t| *t == "inet6")?;
        let a = toks.next()?.strip_suffix("/64")?;
        a.parse::<Ipv6Addr>().ok().map(net64)
    })
}

/// The NAT64 /96 from a DNS64 answer for ipv4only.arpa (RFC 7050): the AAAA whose last
/// 32 bits are 192.0.0.170 or .171
fn parse_nat64(out: &str) -> Option<Ipv6Addr> {
    out.split_whitespace().filter_map(|t| t.parse::<Ipv6Addr>().ok()).find_map(|a| {
        let o = a.octets();
        (o[12..] == [192, 0, 0, 170] || o[12..] == [192, 0, 0, 171]).then(|| Ipv6Addr::from(u128::from(a) >> 32 << 32))
    })
}

/// the IPv6 servers in `resolvectl dns DEV`'s answer ("Link 4 (ccmni1): a b"), link-local ones
/// left out (they need no route). T-Mobile's are unique-local (fd00::/8) addresses.
fn parse_dns_servers(out: &str) -> Vec<Ipv6Addr> {
    let tail = out.rsplit_once("):").map(|x| x.1).unwrap_or(out);
    tail.split_whitespace()
        .filter_map(|w| w.parse::<Ipv6Addr>().ok())
        .filter(|a| !a.is_loopback() && !a.is_unspecified() && !a.is_multicast() && (a.segments()[0] & 0xffc0) != 0xfe80)
        .collect()
}

/// 464XLAT's translator on the phone. tayga sits on a tun device: IPv4 goes out to the NAT64
/// prefix from an IPv6 address of its own in LTE's /64. The kernel hands that address to the
/// tun device, which takes IPv6 forwarding, a system-wide switch. Only while this runs.
struct Clat {
    proc: Option<Child>,
    net: Option<Ipv6Addr>, // the /64 tayga's address is in
    /// the NAT64 prefix's route, pinned to LTE ("<prefix>/96", device)
    route: Option<(String, String)>,
    /// the carrier's DNS servers, pinned to LTE the same way ("<addr>/128", device)
    dns: Vec<(String, String)>,
}

impl Clat {
    /// (LTE's global /64 or None, whether the network gave IPv4 as well)
    fn lte_net(dev: &str) -> (Option<Ipv6Addr>, bool) {
        let net = parse_lte_net(&run_t(&["ip", "-6", "-o", "addr", "show", "dev", dev, "scope", "global"], 5).1);
        let v4 = !run_t(&["ip", "-4", "-o", "addr", "show", "dev", dev, "scope", "global"], 5).1.trim().is_empty();
        (net, v4)
    }

    fn nat64(dev: &str) -> Option<Ipv6Addr> {
        let q = ["resolvectl", "-i", dev, "query", "-t", "AAAA", "--legend=no", "ipv4only.arpa"];
        parse_nat64(&run_t(&q, 15).1)
    }

    fn forwarding(on: bool) {
        if let Err(e) = fs::write(FORWARD, if on { "1" } else { "0" }) {
            eprintln!("titan-net: {FORWARD}: {e}");
        }
    }

    fn stop(&mut self) {
        if let Some(mut p) = self.proc.take() {
            unsafe { kill(p.id() as i32, SIGTERM) };
            let end = Instant::now() + Duration::from_secs(5);
            while !matches!(p.try_wait(), Ok(Some(_))) {
                if Instant::now() >= end {
                    let _ = p.kill();
                    let _ = p.wait();
                    break;
                }
                sleep(Duration::from_millis(50));
            }
            println!("IPv4 over LTE: stopped");
        }
        self.net = None;
        for (r, dev) in self.route.take().into_iter().chain(self.dns.drain(..)) {
            run_t(&["ip", "-6", "route", "del", &r, "dev", &dev], 5);
        }
        if exists(CLAT) {
            run_t(&["ip", "link", "del", CLAT], 5);
            Self::forwarding(false);
        }
    }

    /// Route the carrier's DNS servers over LTE: there's no source routing here (no IPv6
    /// policy rules in this kernel), so with Wi-Fi up its IPv6 default route took queries to
    /// them out Wi-Fi, unanswered (2026-11-20). Asking them matters: they gave T-Mobile's MMSC
    /// an IPv6 address that Wi-Fi's DNS didn't, and they answer the NAT64 lookup below.
    fn pin_dns(&mut self, dev: &str) {
        for a in parse_dns_servers(&run_t(&["resolvectl", "dns", dev], 5).1) {
            let r = format!("{a}/128");
            if !self.dns.iter().any(|(x, _)| *x == r) {
                if run_t(&["ip", "-6", "route", "replace", &r, "dev", dev], 5).0 == 0 {
                    self.dns.push((r, dev.to_string()));
                    println!("LTE's DNS server {} routed over {dev}", self.dns.len());
                }
            }
        }
    }

    fn start(&mut self, dev: &str, net: Ipv6Addr) {
        self.pin_dns(dev);
        let Some(prefix) = Self::nat64(dev) else {
            return; // the next tick asks again: DNS may not be set yet
        };
        let addr = Ipv6Addr::from(u128::from(net) | random64()).to_string();
        let _ = fs::create_dir_all(CLAT_DIR);
        let conf = format!("{CLAT_DIR}/tayga.conf");
        let text = format!("tun-device {CLAT}\nipv4-addr {TAYGA_V4}\nprefix {prefix}/96\nmap {CLAT_V4} {addr}\n");
        if let Err(e) = fs::write(&conf, text) {
            eprintln!("titan-net: {conf}: {e}");
            return;
        }
        if run_t(&["tayga", "--mktun", "-c", &conf], 10).0 != 0 {
            println!("IPv4 over LTE: no tun device");
            return;
        }
        Self::forwarding(true);
        run_t(&["ip", "link", "set", CLAT, "up", "mtu", CLAT_MTU], 5);
        run_t(&["ip", "addr", "add", &format!("{CLAT_V4}/32"), "dev", CLAT], 5);
        run_t(&["ip", "-6", "route", "add", &addr, "dev", CLAT], 5);
        run_t(&["ip", "route", "add", "default", "dev", CLAT, "src", CLAT_V4, "metric", CLAT_METRIC], 5);
        // the translated packets leave from LTE's /64 for the carrier's NAT64: with Wi-Fi up its
        // IPv6 default route would take them out Wi-Fi, where they go nowhere (an MMS download
        // through clat timed out that way, 2026-11-20)
        let r = format!("{prefix}/96");
        run_t(&["ip", "-6", "route", "replace", &r, "dev", dev], 5);
        self.route = Some((r, dev.to_string()));
        self.proc = Command::new("tayga")
            .args(["--nodetach", "-c", &conf])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok();
        self.net = Some(net);
        println!("IPv4 over LTE: started on {dev}");
    }

    /// Call with LTE up: running, on LTE's current /64, unless the network gave IPv4 itself
    fn sync(&mut self) {
        let dev = cell_dev();
        let (net, v4) = dev.as_deref().map_or((None, false), Self::lte_net);
        let (Some(net), false) = (net, v4) else {
            self.stop();
            return;
        };
        let running = self.proc.as_mut().is_some_and(|p| matches!(p.try_wait(), Ok(None)));
        if !running || self.net != Some(net) {
            self.stop();
            self.start(dev.as_deref().unwrap(), net);
        } else if self.dns.is_empty() {
            // LTE's DNS may come after the translator (a restart re-sets the link)
            self.pin_dns(dev.as_deref().unwrap());
        }
    }
}

extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
}
const SIGTERM: i32 = 15;

// ---- the service and the commands ----

fn daemon() -> ! {
    let st = State::load();
    // the modem first, not waited for: its boot and the network's registration are the long
    // part of getting phone service, and they needn't wait for Wi-Fi (titan-wifi's chip bring-up
    // is 2.5 s, and apply_wifi's start of wpa_supplicant waits for it). Only for voice: cellular
    // data still starts the modem only when Wi-Fi is gone
    if st.get("voice") && !st.get("airplane") && !active(MODEM) {
        run(&["systemctl", "start", "--no-block", MODEM]);
    }
    apply_wifi(st.get("wifi") && !st.get("airplane"));
    let mut lost: Option<Instant> = None;
    let mut pdn = Pdn { port: None, buf: String::new() };
    let mut clat = Clat { proc: None, net: None, route: None, dns: vec![] };
    clat.stop(); // from a daemon before this one
    let mut down = 0;
    let mut watch = RegWatch::new();
    let mut answered: Option<std::time::SystemTime> = None; // the last DATA_WANTED acted on
    loop {
        let mut st = State::load();
        let want = st.get("cell") && !st.get("airplane");
        // an emergency call: the radio on whatever the switches say, until it's over
        let sos = Path::new(EMERGENCY).exists();
        let sos = if sos && !emergency_wanted() {
            emergency_end(&st);
            false
        } else {
            sos
        };
        if sos {
            emergency_radio(&mut pdn);
        }
        let calls = (st.get("voice") && !st.get("airplane")) || sos;
        if calls {
            voice_keep(&mut watch);
        } else {
            watch = RegWatch::new();
        }
        if !calls && active(IMS) {
            run_t(&["systemctl", "stop", IMS], 30);
            if !want && active(MODEM) && !cell_up() {
                run_t(&["systemctl", "stop", MODEM], 90);
            }
        }
        if !want || !cell_up() {
            clat.stop();
        }
        if !want {
            lost = None;
            if cell_up() || st.get("cell_started_modem") {
                cell_stop(&mut st);
            }
        } else if cell_up() {
            lost = None;
            // two checks in a row: the modem may be between states
            down = if pdn.active() == Some(false) { down + 1 } else { 0 };
            if down >= 2 {
                println!("the PDN is down: starting over");
                down = 0;
                clat.stop();
                cell_forget();
            } else {
                clat.sync();
            }
        } else if let Some(t) = data_wanted().filter(|t| answered != Some(*t)) {
            // an MMS: data now, beside Wi-Fi (LTE's routes sit behind it); once up it stays, as
            // after a fallback
            answered = Some(t);
            println!("data asked for (MMS)");
            pdn.close();
            cell_start(&mut st, false);
        } else if has_route("wlan0") {
            lost = None;
        } else {
            let since = *lost.get_or_insert_with(Instant::now);
            if since.elapsed() >= Duration::from_secs(GRACE) {
                pdn.close(); // ltedata.py and a modem restart want a clear field
                cell_start(&mut st, true);
            }
        }
        if pdn.port.is_some() {
            pdn.lines(TICK, None);
        } else {
            sleep(Duration::from_secs(TICK));
        }
    }
}

fn json_str(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o += "\\\"",
            '\\' => o += "\\\\",
            c if (c as u32) < 0x20 => o += &format!("\\u{:04x}", c as u32),
            c => o.push(c),
        }
    }
    o + "\""
}

fn status() -> String {
    let st = State::load();
    let fields: [(&str, String); 9] = [
        ("wifi", st.get("wifi").to_string()),
        ("cell", st.get("cell").to_string()),
        ("airplane", st.get("airplane").to_string()),
        ("wifi_route", has_route("wlan0").to_string()),
        ("cell_up", cell_up().to_string()),
        ("cell_ipv4", has_route(CLAT).to_string()),
        ("voice", st.get("voice").to_string()),
        ("volte", ims_up().to_string()),
        ("modem", modem_state().map_or("null".to_string(), |s| json_str(&s))),
    ];
    let items: Vec<String> = fields.iter().map(|(k, v)| format!("\"{k}\": {v}")).collect();
    format!("{{{}}}", items.join(", "))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    match a[..] {
        ["daemon"] => daemon(),
        ["status"] => println!("{}", status()),
        [what @ ("wifi" | "airplane" | "cell" | "voice"), v @ ("on" | "off")] => {
            titan_session::elevate(); // from the session: as root, through sudo
            switch(what, v == "on")
        }
        ["apn", code, which @ ("data" | "ims"), value] => {
            titan_session::elevate();
            match set_apn(code, which, value) {
                Ok(m) => println!("{m}"),
                Err(e) => {
                    eprintln!("titan-net: {e}");
                    exit(1);
                }
            }
        }
        ["emergency", v @ ("on" | "off")] => {
            titan_session::elevate();
            if v == "on" {
                emergency_on();
            } else if Path::new(EMERGENCY).exists() {
                emergency_end(&State::load());
            }
        }
        _ => {
            eprintln!("{USAGE}");
            exit(1);
        }
    }
}

fn switch(what: &str, on: bool) {
    let mut st = State::load();
    match what {
        "wifi" => {
            st.set("wifi", on);
            st.save();
            apply_wifi(on && !st.get("airplane"));
        }
        "cell" | "voice" => {
            st.set(what, on);
            st.save(); // the daemon starts or stops it
        }
        _ if on == st.get("airplane") => {}
        _ if on => {
            st.set("bt_restore", active("titan-bt"));
            st.set("modem_restore", modem_is(&["searching", "registered", "connected", "enabled"]));
            st.set("airplane", true);
            st.save();
            apply_wifi(false);
            run(&["systemctl", "stop", "bluetooth", "titan-bt"]);
            if modem_state().is_some_and(|s| s != "disabled") {
                run_t(&["mmcli", "-m", "any", "-d"], 40);
            }
        }
        _ => {
            st.set("airplane", false);
            st.save();
            apply_wifi(st.get("wifi"));
            if st.get("bt_restore") {
                run(&["systemctl", "start", "titan-bt", "bluetooth"]);
            }
            if st.get("modem_restore") && modem_is(&["disabled"]) {
                run(&["mmcli", "-m", "any", "-e"]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dns_servers() {
        let out = "Link 4 (ccmni1): 2001:db8:10::53 fd00:db8::9 fe80::1 10.0.0.1\n";
        assert_eq!(parse_dns_servers(out), vec!["2001:db8:10::53".parse::<Ipv6Addr>().unwrap(), "fd00:db8::9".parse().unwrap()]);
        assert!(parse_dns_servers("Link 4 (ccmni1):\n").is_empty());
    }

    #[test]
    fn registration_watchdog() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let mut w = RegWatch::new();
        assert_eq!(w.step(Some("searching"), at(0)), RegAct::Nothing);
        assert_eq!(w.step(Some("searching"), at(44)), RegAct::Nothing);
        assert_eq!(w.step(Some("searching"), at(45)), RegAct::Cycle);
        // the cycle: the next wait doubles, timed from the next look
        assert_eq!(w.step(Some("enabled"), at(60)), RegAct::Nothing);
        assert_eq!(w.step(Some("searching"), at(149)), RegAct::Nothing);
        assert_eq!(w.step(Some("searching"), at(150)), RegAct::Cycle);
        assert_eq!(w.step(Some("searching"), at(160)), RegAct::Nothing);
        assert_eq!(w.step(Some("searching"), at(340)), RegAct::Restart);
        // after a restart, cycles again (a restart at most once an hour)
        for i in 0..3 {
            let s = 400 + i * 1000;
            w.step(Some("searching"), at(s));
            assert_eq!(w.step(Some("searching"), at(s + 600)), RegAct::Cycle, "try {i}");
        }
        assert_eq!(w.wait, Duration::from_secs(REG_WAIT_MAX));
        w.step(Some("searching"), at(3400));
        assert_eq!(w.step(Some("searching"), at(4000)), RegAct::Restart);
        // registered: back to the first wait; a SIM PIN or no modem: nothing timed
        assert_eq!(w.step(Some("registered"), at(5200)), RegAct::Nothing);
        assert_eq!((w.cycles, w.wait), (0, Duration::from_secs(REG_WAIT)));
        w.step(Some("searching"), at(5300));
        assert_eq!(w.step(Some("locked"), at(5400)), RegAct::Nothing);
        assert_eq!(w.step(Some("searching"), at(5401)), RegAct::Nothing);
        assert_eq!(w.step(None, at(5500)), RegAct::Nothing);
        assert_eq!(w.step(Some("searching"), at(5600)), RegAct::Nothing);
        assert_eq!(w.step(Some("searching"), at(5645)), RegAct::Cycle);
    }

    #[test]
    fn state_file() {
        let saved = State::parse(r#"{"wifi": false, "cell": true, "extra": true}"#).unwrap();
        assert_eq!(saved[0], ("wifi".to_string(), false));
        assert_eq!(saved.len(), 3);
        assert!(State::parse("{}").unwrap().is_empty());
        assert!(State::parse("not json").is_none());
        let mut st = State(DEFAULTS.iter().map(|(k, v)| (k.to_string(), *v)).collect());
        st.set("cell", true);
        assert!(st.json().starts_with(r#"{"wifi": true, "cell": true, "voice": true"#));
    }

    #[test]
    fn modem_reports() {
        assert_eq!(mask_addrs("+CGEV: ME PDN ACT 1,2001:db8::1"), "+CGEV: ME PDN ACT 1,<a>");
        assert_eq!(mask_addrs("+CGEV: NW DEACT 10.0.0.1 1"), "+CGEV: NW DEACT <a> 1");
        assert_eq!(mask_addrs("+CGEV: ME DETACH"), "+CGEV: ME DETACH");
        assert!(cgact_on("+CGACT: 1,1"));
        assert!(cgact_on("+CGACT: 12,1"));
        assert!(!cgact_on("+CGACT: 1,0"));
        assert!(!cgact_on("+CGACT: ,1"));
    }

    #[test]
    fn addresses() {
        let out = "5: ccmni0    inet6 2001:db8:1:2:aa:bb:cc:dd/64 scope global dynamic\n";
        assert_eq!(parse_lte_net(out), Some("2001:db8:1:2::".parse().unwrap()));
        assert_eq!(parse_lte_net("inet6 2001:db8::1/128 scope global"), None);
        let dns = "ipv4only.arpa: 64:ff9b::c000:aa\n              64:ff9b::c000:ab\n";
        assert_eq!(parse_nat64(dns).unwrap().to_string() + "/96", "64:ff9b::/96");
        assert_eq!(parse_nat64("ipv4only.arpa: 2001:db8::1"), None);
    }
}
