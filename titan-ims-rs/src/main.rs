//! titan-ims: an IMS client for voice over LTE (docs/modem.md, "IMS").
//!
//! The modem gives this the IMS PDN (a ccmni interface and the P-CSCF's addresses) and the
//! SIM's ISIM. SIP, IPsec and registration are here; the SIM runs its own authentication.
//! Identities, keys, addresses and SIP bodies are never logged. The modem's IMS controller is
//! told whether we are registered (imc.rs, through titan-mdd's /run/titan-imc.sock), so that
//! `+CIREG` reports it.
//!
//!     titan-ims run                 bring up the IMS PDN, register, take calls (titan-ims.service)
//!     titan-ims ussd [-m] CODE      send a USSD code through the running service, show the
//!                                   network's answers and answer its questions (-m: digits masked)
//!     titan-ims --emergency NUMBER  the emergency instance (the service starts it for an
//!                                   emergency number): the emergency PDN, an emergency
//!                                   registration (or none: unauthenticated), the call with the
//!                                   position, then 5 minutes for the dispatcher's callback; on
//!                                   /run/titan-ims-sos.sock, which the service relays.
//!                                   Exit 0: a call got through; 2: no emergency PDN; 3: no call.
//!
//! The dialer talks to it on /run/titan-ims.sock in JSON lines:
//!   {"cmd": "dial"|"answer"|"hangup"|"dtmf"|"mute"|"route"|"volume"|"status", ...}
//!   ("volume": {"up": bool} steps the earpiece in a call; {"db": -10..8} sets its kept level,
//!   taken at once in a call on the earpiece: the Sound app)
//!   {"cmd": "sms", "to": ..., "text": ..., "class": 0..3 (optional: 0 flash, 1 ME, 2 SIM, 3 TE),
//!   "tag": ... (optional: echoed in its "sms-state" sending or "error" event)}
//!   {"cmd": "ussd", "code": "*#100#"}, {"cmd": "ussd-reply", "text": ...}, {"cmd": "ussd-cancel"}
//!   it sends {"ev": "registered"|"call"|"sms"|"sms-state"|"status"|"volume"|"ussd"|"error", ...};
//!   "sms" (a text received) has "id", "from" and "text";
//!   "ussd" has "state": sent|request (answer wanted)|notify|done|failed|ended, and "text";
//!   "status" also has "imc": off|connecting|linked (the modem's IMS controller) and "mccmnc"
//!   (the home network's, from the SIM: Android's radio, titan-waydroid ril.rs).
mod aec;
mod bt;
mod codec;
mod evs;
mod xcap;
mod imc;
mod loc;
mod media;
mod mms;
mod modem;
mod net;
mod sip;
mod sms;
mod ua;
mod ussd;
mod util;
// the voice changer is personal (posidian-voicefx): without the voicefx feature, a stand-in
#[cfg(feature = "voicefx")]
mod voicefx;
#[cfg(not(feature = "voicefx"))]
#[path = "voicefx_off.rs"]
mod voicefx;

use modem::{At, Identity, Isim, Pdn};
use std::sync::atomic::{AtomicBool, Ordering};
use ua::Ua;
use util::log;

static TERM: AtomicBool = AtomicBool::new(false);

extern "C" {
    fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
}
const SIGTERM: i32 = 15;
const SIGINT: i32 = 2;

extern "C" fn on_term(_: i32) {
    TERM.store(true, Ordering::SeqCst);
}

pub fn terminating() -> bool {
    TERM.load(Ordering::SeqCst)
}

/// Bring up the PDN, read the identities, register, run. Returns the process exit code.
fn service() -> i32 {
    unsafe { signal(SIGTERM, on_term) };
    if !modem::wait_modem() {
        log("the modem is not on the network");
        return 1;
    }
    let pdn = match Pdn::up() {
        Ok(p) => p,
        Err(e) => {
            log(&format!("failed: {e}"));
            return 1;
        }
    };
    let mut at = match At::open("cmd7") {
        Ok(a) => a,
        Err(e) => {
            log(&format!("failed: cmd7: {e}"));
            return 1;
        }
    };
    at.cmd("AT+CMEE=1", 8.0);
    let sim = match Isim::open(&mut at) {
        Ok(s) => s,
        Err(e) => {
            log(&format!("failed: {e}"));
            return 1;
        }
    };
    let id = match Identity::read(&mut at, &sim) {
        Ok(i) => i,
        Err(e) => {
            sim.close(&mut at);
            log(&format!("failed: {e}"));
            return 1;
        }
    };
    let mut ua = Ua::new(pdn, id, sim, at);
    let code = if !ua.register() {
        log("not registered");
        1
    } else {
        match ua.run_loop() {
            Ok(()) => 0, // a clean stop (SIGTERM)
            Err(e) => {
                log(&format!("starting over: {e}"));
                // systemd's RestartSec runs on monotonic time, which stops while the phone
                // sleeps: stay awake through it so the restart, and calls, come back on time
                util::stay_awake(150);
                1
            }
        }
    };
    ua.stop();
    ua.close_sim();
    code
}

/// The emergency instance (TS 23.167): exit 0 when a call got through, 2 without an emergency
/// PDN, 3 when no call did
fn emergency(number: &str) -> i32 {
    unsafe { signal(SIGTERM, on_term) };
    util::stay_awake(60);
    log("emergency: starting");
    // the position: Location on if it was off (a fix may already be there)
    let started_gnss = loc::location_on();
    // the receiver runs for the whole session (the call, then the callback window)
    loc::hold(true);
    let pdn = match Pdn::emergency_up() {
        Ok(p) => p,
        Err(e) => {
            log(&format!("emergency: {e}"));
            loc::hold(false);
            if started_gnss {
                loc::location_off();
            }
            return 2;
        }
    };
    let code = match At::open("cmd11") {
        Ok(mut at) => {
            at.cmd("AT+CMEE=1", 8.0);
            let sim = Isim::open(&mut at).ok();
            let id = sim.as_ref().and_then(|s| Identity::read(&mut at, s).ok());
            let have_id = id.is_some();
            let id = id.unwrap_or_else(|| Identity::anonymous(&mut at));
            let mut ua = Ua::new_emergency(pdn.clone_for_sos(), id, sim.unwrap_or_else(Isim::none), at);
            ua.location = loc::best(std::time::Duration::from_secs(3));
            if !(have_id && ua.register()) {
                ua.prepare_unregistered();
            } else {
                log("emergency: registered for emergency");
            }
            ua.dial(number);
            let _ = ua.run_loop();
            ua.stop();
            ua.close_sim();
            if ua.sos_connected { 0 } else { 3 }
        }
        Err(e) => {
            log(&format!("emergency: cmd11: {e}"));
            3
        }
    };
    pdn.emergency_down();
    loc::hold(false);
    if started_gnss {
        loc::location_off();
    }
    code
}

/// The USSD client: one session through the service's control socket. Returns the exit code.
fn ussd_client(code: &str, mask: bool) -> i32 {
    use std::io::{BufRead, Read, Write};
    use std::os::fd::AsRawFd;
    use util::{dumps, js, obj, parse_json, str_field};
    unsafe {
        signal(SIGINT, on_term);
        signal(SIGTERM, on_term);
    }
    let show = |t: &str| -> String { if mask { t.chars().map(|c| if c.is_ascii_digit() { 'x' } else { c }).collect() } else { t.to_string() } };
    let mut sock = match std::os::unix::net::UnixStream::connect("/run/titan-ims.sock") {
        Ok(s) => s,
        Err(e) => {
            eprintln!("titan-ims is not running ({e})");
            return 1;
        }
    };
    let send = |sock: &mut std::os::unix::net::UnixStream, v: util::J| sock.write_all(format!("{}\n", dumps(&v)).as_bytes()).is_ok();
    send(&mut sock, obj(vec![("cmd", js("ussd")), ("code", js(code))]));
    let (sfd, ifd) = (sock.as_raw_fd(), std::io::stdin().as_raw_fd());
    let mut buf: Vec<u8> = vec![];
    let mut asking = false;
    loop {
        if terminating() {
            send(&mut sock, obj(vec![("cmd", js("ussd-cancel"))]));
            eprintln!("cancelled");
            return 130;
        }
        let fds: Vec<i32> = if asking { vec![sfd, ifd] } else { vec![sfd] };
        for fd in net::readable(&fds, 200) {
            if fd == ifd {
                let mut line = String::new();
                let n = std::io::stdin().lock().read_line(&mut line).unwrap_or(0);
                let line = line.trim();
                if n == 0 || line.is_empty() || line == "." {
                    send(&mut sock, obj(vec![("cmd", js("ussd-cancel"))]));
                    println!("(ended)");
                    return 0;
                }
                send(&mut sock, obj(vec![("cmd", js("ussd-reply")), ("text", js(line))]));
                asking = false;
                continue;
            }
            let mut b = [0u8; 8192];
            let n = sock.read(&mut b).unwrap_or(0);
            if n == 0 {
                eprintln!("titan-ims closed the connection");
                return 1;
            }
            buf.extend_from_slice(&b[..n]);
            while let Some(i) = buf.iter().position(|&x| x == b'\n') {
                let line = String::from_utf8_lossy(&buf[..i]).into_owned();
                buf.drain(..=i);
                let Some(d) = parse_json(&line) else { continue };
                if str_field(&d, "ev") != "ussd" {
                    continue;
                }
                let text = show(&str_field(&d, "text"));
                match str_field(&d, "state").as_str() {
                    "sent" => eprintln!("(waiting for the network)"),
                    "notify" => println!("{text}"),
                    "request" => {
                        println!("{text}");
                        print!("answer (empty line ends): ");
                        let _ = std::io::stdout().flush();
                        asking = true;
                    }
                    "done" => {
                        println!("{text}");
                        return 0;
                    }
                    "ended" => {
                        println!("(ended)");
                        return 0;
                    }
                    _ => {
                        eprintln!("failed: {text}");
                        return 1;
                    }
                }
            }
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args == ["run"] {
        std::process::exit(service());
    }
    if args.first().map(String::as_str) == Some("--emergency") {
        // started from the session (the dialer, the lock screen's emergency pad) as its user:
        // the emergency instance needs root (the modem's AT channel, IPsec), so through sudo,
        // which allows exactly this (/etc/sudoers.d/titan)
        titan_session::elevate();
        if let Some(n) = args.get(1) {
            std::process::exit(emergency(n));
        }
    }
    if args.first().map(String::as_str) == Some("ussd") {
        let mask = args.iter().any(|a| a == "-m");
        if let Some(code) = args.iter().skip(1).find(|a| *a != "-m") {
            std::process::exit(ussd_client(code, mask));
        }
    }
    eprintln!("usage: titan-ims run | titan-ims ussd [-m] CODE | titan-ims --emergency NUMBER");
    std::process::exit(2);
}
