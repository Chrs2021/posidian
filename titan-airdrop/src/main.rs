//! titan-airdrop: one AirDrop session on the Titan Pocket, for titan-share (or a shell).
//!
//!   titan-airdrop send [-n NAME] [-M MODEL] FILE...      find receivers, send FILE(s) to one
//!   titan-airdrop receive [-n NAME] [-M MODEL] [-m MIN]  be a receiver for MIN minutes (10)
//!
//! NAME is what Apple devices show; MODEL the device model announced with it (OpenDrop's
//! SenderModelName/ReceiverModelName, "OpenDrop" by default; TITAN_AIRDROP_MODEL also sets it).
//! AirDrop has no picture of its own: an iPhone shows a contact's photo only when the sender's
//! Apple-signed record matches a contact, which we can't produce.
//!
//! It brings up AWDL with titan-awdl (which sets up the driver's monitor interface and runs
//! `titan-airdrop owl`, AWDL itself: awdl/, ported from OWL; Wi-Fi leaves the access point while
//! it runs and is put back after), and speaks AirDrop on awdl0 itself
//! (opendrop/: OpenDrop's protocol, ported from its Python). Sending also puts up the AirDrop
//! BLE advertisement (btmgmt), which wakes iPhones in "Everyone" mode.
//!
//! Events go to stdout, one JSON object a line, `{"event": ...}`:
//!   status {text}            what it is doing, in words for the user
//!   ready                    AWDL is up (send: looking for receivers; receive: visible)
//!   ble {on}                 the wake-up advertisement is (not) on
//!   searching                send: a search started (again after each send)
//!   receiver {id, name}      a receiver answered (send)
//!   asking {id, file}        waiting for the receiver to accept
//!   uploading {file}         it accepted, the file is going
//!   sent {file}              done
//!   declined {file}          the receiver said no
//!   failed {file?, text}     something went wrong
//!   done {id}                send: that receiver's files are through (sent or not)
//!   until {epoch}            receive: when it stops by itself
//!   receiving                receive: a sender's upload started
//!   received {path, bytes}   receive: a file arrived and was put away
//!   finished                 everything torn down (Wi-Fi back as it was)
//! and it reads commands from stdin, a line each: `send ID` (send the files to that receiver;
//! the search goes on after), `stop`. The end of stdin, SIGTERM, SIGINT or SIGHUP stop it too.
//!
//! Received files go to ~/Documents/Received (the SD card's Documents folder; Photos shows
//! the photos there too). Nothing about receivers (names, addresses) is written anywhere by
//! this program.
//!
//! TITAN_AIRDROP_MOCK=1 fakes the radio side (two receivers, an accepting send, a received
//! file from TITAN_AIRDROP_MOCK_FILE) for testing the UI without Wi-Fi going away.

mod awdl;
mod opendrop;

use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::Ipv6Addr,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const AWDL_CHANNEL: &str = "149";
/// how long one file may wait for the receiver's answer, s
const SEND_TIMEOUT_S: u64 = 180;
/// once uploading, how long awdl0 may send nothing before the upload counts as stalled, s. A
/// single timeout for answer and upload (180 s) cut off large files: 50 MB at ~0.25 MB/s takes
/// longer than that (2026-11-20)
const UPLOAD_STALL_S: u64 = 60;
const BLE_INSTANCE: &str = "1";
const LOCK: &str = "/run/titan/airdrop.lock";
const SPOOL: &str = "/var/lib/titan-airdrop/incoming";

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

fn emit(v: Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{v}");
    let _ = out.flush();
}

fn status(text: &str) {
    emit(json!({"event": "status", "text": text}));
}

fn env_or(name: &str, default: &str) -> String {
    std::env::var(name).ok().filter(|s| !s.is_empty()).unwrap_or_else(|| default.into())
}

/// the user it works for when the session ran it through sudo (titan_session::elevate): its
/// received files are theirs, in their home
fn owner() -> Option<(u32, u32)> {
    Some((std::env::var("SUDO_UID").ok()?.parse().ok()?, std::env::var("SUDO_GID").ok()?.parse().ok()?))
}

fn home_of(uid: u32) -> Option<PathBuf> {
    let mut pw: libc::passwd = unsafe { std::mem::zeroed() };
    let mut buf = vec![0 as libc::c_char; 16384];
    let mut out: *mut libc::passwd = std::ptr::null_mut();
    let r = unsafe { libc::getpwuid_r(uid, &mut pw, buf.as_mut_ptr(), buf.len(), &mut out) };
    (r == 0 && !out.is_null()).then(|| PathBuf::from(unsafe { std::ffi::CStr::from_ptr(pw.pw_dir) }.to_string_lossy().into_owned()))
}

fn home() -> PathBuf {
    owner().and_then(|(u, _)| home_of(u)).unwrap_or_else(|| PathBuf::from(env_or("HOME", "/root")))
}

/// a file or folder made for the user is theirs (fails harmlessly on the SD card, whose files
/// are the session user's already)
fn give(p: &Path) {
    if let Some((u, g)) = owner() {
        let _ = std::os::unix::fs::chown(p, Some(u), Some(g));
    }
}

fn now_epoch() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// what the threads tell the main loop
enum Msg {
    /// a command line from stdin
    Cmd(String),
    /// stdin closed
    Eof,
    /// an event of the AirDrop thread with this tag, and that thread's end (its error)
    Od(u32, opendrop::Event),
    OdEnd(u32, Option<String>),
}

/// a child process (titan-awdl) whose output is read and dropped (it names peers), and which gets
/// SIGTERM if this program dies (so titan-awdl always puts Wi-Fi back)
fn spawn(cmd: &mut Command, own_group: bool) -> std::io::Result<Child> {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    unsafe {
        cmd.pre_exec(move || {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            if own_group {
                libc::setpgid(0, 0);
            }
            Ok(())
        });
    }
    let mut child = cmd.spawn()?;
    for r in [child.stdout.take().map(|s| Box::new(s) as Box<dyn Read + Send>), child.stderr.take().map(|s| Box::new(s) as Box<dyn Read + Send>)]
        .into_iter()
        .flatten()
    {
        thread::spawn(move || {
            let _ = std::io::copy(&mut BufReader::new(r), &mut std::io::sink());
        });
    }
    Ok(child)
}

fn signal(child: &Child, sig: libc::c_int) {
    unsafe { libc::kill(child.id() as libc::pid_t, sig) };
}

/// wait for a child up to `secs`; false if it is still running
fn wait_for(child: &mut Child, secs: u64) -> bool {
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        if let Ok(Some(_)) = child.try_wait() {
            return true;
        }
        thread::sleep(Duration::from_millis(100));
    }
    false
}

/// btmgmt's advertising commands: whether they took. bluez 5.82's btmgmt (Debian 13) runs on
/// after the command until its stdin closes, and with stdin closed from the start (/dev/null) it
/// never finishes at all; so stdin is a pipe, closed once its answer ("Instance added/removed",
/// or a failure) is out
fn btmgmt(args: &[&str]) -> bool {
    let Ok(mut c) = Command::new("btmgmt").args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn() else {
        return false;
    };
    let (tx, rx) = mpsc::channel();
    if let Some(out) = c.stdout.take() {
        thread::spawn(move || {
            for l in BufReader::new(out).lines().map_while(Result::ok) {
                if tx.send(l).is_err() {
                    break;
                }
            }
        });
    }
    let end = Instant::now() + Duration::from_secs(5);
    let mut ok = false;
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        match rx.recv_timeout(left) {
            Ok(l) if l.contains("Instance added") || l.contains("Instance removed") => {
                ok = true;
                break;
            }
            Ok(l) if l.contains("failed") || l.contains("Invalid") || l.contains("Unable") => break,
            Ok(_) => {}
            Err(_) => break,
        }
    }
    drop(c.stdin.take());
    if !wait_for(&mut c, 2) {
        let _ = c.kill();
        let _ = c.wait();
    }
    ok
}

/// the AirDrop wake-up advertisement (omdrop-owl SPEC BLE-2/5): flags, then Apple's
/// manufacturer data type 0x05, 18 bytes: version 3, a random 3-byte tag, zero contact hashes
fn ble_advert() -> String {
    let mut tag = [0u8; 3];
    if let Ok(mut f) = fs::File::open("/dev/urandom") {
        let _ = f.read_exact(&mut tag);
    }
    // flags, Apple's company id and type 0x05 (18 bytes), version 3 + tag, zero hashes
    format!("02010617ff4c00051240{:02x}{:02x}{:02x}0000000003000000000000000000", tag[0], tag[1], tag[2])
}

/// where received files go: ~/Documents/Received (on the SD card, through
/// titan-usb-storage's bind mount; Photos shows the photos there too)
fn received_dir() -> PathBuf {
    home().join("Documents/Received")
}

/// `dir/name`, or `dir/stem (2).ext` and so on if that is taken
fn free_name(dir: &Path, name: &str) -> PathBuf {
    let p = dir.join(name);
    if !p.exists() {
        return p;
    }
    let path = Path::new(name);
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or(name);
    let ext = path.extension().and_then(|e| e.to_str()).map(|e| format!(".{e}")).unwrap_or_default();
    (2..).map(|n| dir.join(format!("{stem} ({n}){ext}"))).find(|p| !p.exists()).unwrap()
}

/// move a file, copying when it crosses file systems (~/Pictures is on the SD card)
fn move_file(from: &Path, to: &Path) -> std::io::Result<()> {
    if let Some(d) = to.parent() {
        give(d);
    }
    if fs::rename(from, to).is_err() {
        fs::copy(from, to)?;
        fs::remove_file(from)?;
    }
    give(to);
    Ok(())
}

/// every regular file under `dir` (an upload's archive is unpacked there, maybe into folders)
fn files_under(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        match e.file_type() {
            Ok(t) if t.is_dir() => files_under(&p, out),
            Ok(t) if t.is_file() => out.push(p),
            _ => {}
        }
    }
}

/// put away what an upload put into the spool
fn put_away(spool: &Path) {
    let mut found = Vec::new();
    files_under(spool, &mut found);
    for f in found {
        let name = f.file_name().and_then(|n| n.to_str()).unwrap_or("file").to_string();
        // a Mac packs its metadata along: AppleDouble "._name" files and .DS_Store
        if name.starts_with("._") || name == ".DS_Store" {
            let _ = fs::remove_file(&f);
            continue;
        }
        let dir = received_dir();
        let _ = fs::create_dir_all(&dir);
        let to = free_name(&dir, &name);
        let bytes = fs::metadata(&f).map(|m| m.len()).unwrap_or(0);
        match move_file(&f, &to) {
            Ok(()) => emit(json!({"event": "received", "path": to.to_string_lossy(), "bytes": bytes})),
            Err(e) => emit(json!({"event": "failed", "file": name, "text": format!("could not save it: {e}")})),
        }
    }
    // the folders the archive brought
    if let Ok(rd) = fs::read_dir(spool) {
        for e in rd.flatten() {
            if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                let _ = fs::remove_dir_all(e.path());
            }
        }
    }
}

struct Args {
    mode: String,
    name: String,
    model: Option<String>,
    minutes: u64,
    files: Vec<PathBuf>,
}

fn usage() -> ! {
    eprintln!("usage: titan-airdrop send [-n NAME] [-M MODEL] FILE...\n       titan-airdrop receive [-n NAME] [-M MODEL] [-m MINUTES]");
    std::process::exit(2);
}

fn parse_args() -> Args {
    let mut it = std::env::args().skip(1);
    let mode = it.next().unwrap_or_default();
    if mode != "send" && mode != "receive" {
        usage();
    }
    let model = std::env::var("TITAN_AIRDROP_MODEL").ok().filter(|m| !m.is_empty());
    let mut a = Args { mode, name: "Titan Pocket".into(), model, minutes: 10, files: Vec::new() };
    while let Some(x) = it.next() {
        match x.as_str() {
            "-n" => a.name = it.next().unwrap_or_else(|| usage()),
            "-M" => a.model = Some(it.next().unwrap_or_else(|| usage())),
            "-m" => a.minutes = it.next().and_then(|m| m.parse().ok()).filter(|m| *m > 0).unwrap_or_else(|| usage()),
            _ => a.files.push(PathBuf::from(x)),
        }
    }
    if a.mode == "send" && a.files.is_empty() {
        usage();
    }
    a
}

/// one session: the radio side, AirDrop (opendrop.rs) and what the user asks for
struct Session {
    a: Args,
    tx: mpsc::Sender<Msg>,
    rx: mpsc::Receiver<Msg>,
    mock: bool,
    cfg: opendrop::Config,
    awdl: Option<Child>,
    ble: bool,
    /// the AirDrop thread whose events count (the search, a send or the receiver), and the flag
    /// that stops a search or the receiver
    od: Option<u32>,
    od_stop: Option<Arc<AtomicBool>>,
    /// a send's connection, cut when it stalls
    abort: opendrop::Abort,
    next_tag: u32,
    /// receivers found in this search: (id, name, address, port)
    found: Vec<(String, String, Ipv6Addr, u16)>,
    /// files still to send, and to whom
    queue: Vec<PathBuf>,
    target: Option<String>,
    /// the file being sent: what it got to (asking, accepted, done)
    sending: Option<(PathBuf, &'static str)>,
    send_started: Instant,
    /// while uploading: awdl0's transmitted bytes at the last sign of progress, and when that was
    upload_progress: Option<(u64, Instant)>,
    until: Option<Instant>,
}

impl Session {
    fn new(a: Args) -> Session {
        let (tx, rx) = mpsc::channel();
        let cfg = opendrop::Config {
            iface: "awdl0".into(),
            name: a.name.clone(),
            model: a.model.clone().unwrap_or_else(|| "OpenDrop".into()),
            id: opendrop::random_id(),
        };
        Session {
            a,
            tx,
            rx,
            mock: std::env::var("TITAN_AIRDROP_MOCK").is_ok_and(|v| v == "1"),
            cfg,
            awdl: None,
            ble: false,
            od: None,
            od_stop: None,
            abort: opendrop::Abort::default(),
            next_tag: 1,
            found: Vec::new(),
            queue: Vec::new(),
            target: None,
            sending: None,
            send_started: Instant::now(),
            upload_progress: None,
            until: None,
        }
    }

    fn tag(&mut self) -> u32 {
        self.next_tag += 1;
        self.next_tag
    }

    /// AWDL up: titan-awdl, then wait for awdl0
    fn awdl_up(&mut self) -> bool {
        status("Starting AirDrop (Wi-Fi pauses while it runs)");
        if self.mock {
            thread::sleep(Duration::from_millis(800));
            return true;
        }
        let awdl = env_or("TITAN_AWDL", "/usr/local/sbin/titan-awdl");
        let mut cmd = Command::new(&awdl);
        cmd.arg(AWDL_CHANNEL);
        match spawn(&mut cmd, true) {
            Ok(c) => self.awdl = Some(c),
            Err(e) => {
                emit(json!({"event": "failed", "text": format!("could not start {awdl}: {e}")}));
                return false;
            }
        }
        let end = Instant::now() + Duration::from_secs(20);
        while Instant::now() < end && !STOP.load(Ordering::SeqCst) {
            if Path::new("/sys/class/net/awdl0").exists() {
                // the mDNS socket and the server use awdl0's link-local address: started while
                // that is still tentative (duplicate address detection, 1-2 s), nothing is
                // announced (2026-11-20)
                let dad_end = Instant::now() + Duration::from_secs(10);
                while opendrop::link_local("awdl0").is_none() && Instant::now() < dad_end && !STOP.load(Ordering::SeqCst) {
                    thread::sleep(Duration::from_millis(100));
                }
                // OWL needs a moment to sync before peers see us
                thread::sleep(Duration::from_secs(2));
                return true;
            }
            if let Some(Ok(Some(_))) = self.awdl.as_mut().map(|c| c.try_wait()) {
                break;
            }
            thread::sleep(Duration::from_millis(200));
        }
        emit(json!({"event": "failed", "text": "AWDL did not come up"}));
        false
    }

    fn ble_on(&mut self) {
        if self.mock {
            emit(json!({"event": "ble", "on": true}));
            return;
        }
        btmgmt(&["rm-adv", BLE_INSTANCE]);
        self.ble = btmgmt(&["add-adv", "-c", "-d", &ble_advert(), BLE_INSTANCE]);
        emit(json!({"event": "ble", "on": self.ble}));
        if !self.ble {
            status("Bluetooth is off: only iPhones that are awake will show");
        }
    }

    /// an AirDrop thread: its events come back tagged, and its end
    fn od_thread(&mut self, work: impl FnOnce(Box<dyn Fn(opendrop::Event) + Send + Sync>) -> std::io::Result<()> + Send + 'static) {
        let tag = self.tag();
        self.od = Some(tag);
        let tx = self.tx.clone();
        thread::spawn(move || {
            let t2 = tx.clone();
            let r = work(Box::new(move |e| {
                let _ = t2.send(Msg::Od(tag, e));
            }));
            let _ = tx.send(Msg::OdEnd(tag, r.err().map(|e| e.to_string())));
        });
    }

    /// (re)start the search; receivers already found stay valid (a send to one that has gone
    /// fails)
    fn start_find(&mut self) {
        emit(json!({"event": "searching"}));
        status("Looking for people nearby");
        let stop = Arc::new(AtomicBool::new(false));
        self.od_stop = Some(stop.clone());
        if self.mock {
            self.od_thread(move |ev| {
                for (s, id, name) in [(2, "a1b2c3d4e5f6", "Test iPhone"), (3, "0f1e2d3c4b5a", "Test MacBook")] {
                    thread::sleep(Duration::from_secs(s));
                    ev(opendrop::Event::Found { id: id.into(), name: name.into(), addr: Ipv6Addr::LOCALHOST, port: 1 });
                }
                while !stop.load(Ordering::SeqCst) {
                    thread::sleep(Duration::from_millis(200));
                }
                Ok(())
            });
            return;
        }
        let cfg = self.cfg.clone();
        self.od_thread(move |ev| opendrop::find(cfg, stop, ev));
    }

    /// stop the search or the receiver, and cut a send
    fn stop_od(&mut self) {
        if let Some(s) = self.od_stop.take() {
            s.store(true, Ordering::SeqCst);
        }
        self.abort.abort();
        self.od = None;
    }

    fn send_next(&mut self) {
        let Some(id) = self.target.clone() else { return };
        if self.queue.is_empty() {
            emit(json!({"event": "done", "id": id}));
            self.target = None;
            self.start_find();
            return;
        }
        let f = self.queue.remove(0);
        let fname = f.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
        emit(json!({"event": "asking", "id": id, "file": fname}));
        self.sending = Some((f.clone(), "asking"));
        self.send_started = Instant::now();
        self.upload_progress = None;
        if self.mock {
            self.od_thread(|ev| {
                use opendrop::Event::*;
                for (ms, e) in [(1500, Accepted), (500, Uploading), (1500, Sent)] {
                    thread::sleep(Duration::from_millis(ms));
                    ev(e);
                }
                Ok(())
            });
            return;
        }
        let Some((_, _, addr, port)) = self.found.iter().find(|r| r.0 == id).cloned() else {
            self.send_done("failed", Some("that receiver is gone"));
            return;
        };
        let (cfg, abort) = (self.cfg.clone(), self.abort.clone());
        self.od_thread(move |ev| {
            opendrop::send(&cfg, addr, port, &[f], &abort, &*ev);
            Ok(())
        });
    }

    fn file_name(&self) -> String {
        self.sending.as_ref().and_then(|(f, _)| f.file_name().and_then(|n| n.to_str()).map(str::to_string)).unwrap_or_default()
    }

    /// a file's send over: say how it went, then the next file
    fn send_done(&mut self, how: &str, text: Option<&str>) {
        if self.sending.is_none() {
            return;
        }
        let file = self.file_name();
        match how {
            "sent" | "declined" => emit(json!({"event": how, "file": file})),
            _ => emit(json!({"event": "failed", "file": file, "text": text.unwrap_or("no answer")})),
        }
        self.sending = None;
        self.upload_progress = None;
        // that send's thread is done with (a late event from it is dropped)
        self.od = None;
        if how != "sent" {
            // a refusal or an error ends this receiver's files
            self.queue.clear();
        }
        self.send_next();
    }

    fn on_od(&mut self, tag: u32, e: opendrop::Event) {
        use opendrop::Event::*;
        if self.od != Some(tag) {
            return;
        }
        if self.a.mode == "receive" {
            match e {
                Receiving => emit(json!({"event": "receiving"})),
                Received => put_away(Path::new(SPOOL)),
                Incomplete => {
                    emit(json!({"event": "failed", "text": "the transfer was cut short"}));
                    put_away(Path::new(SPOOL));
                }
                _ => {}
            }
            return;
        }
        match e {
            Found { id, name, addr, port } => {
                if let Some(r) = self.found.iter_mut().find(|r| r.0 == id) {
                    // it moved: the newest address
                    (r.2, r.3) = (addr, port);
                } else {
                    emit(json!({"event": "receiver", "id": id, "name": name}));
                    self.found.push((id, name, addr, port));
                }
            }
            Accepted => {
                if let Some(s) = self.sending.as_mut() {
                    s.1 = "accepted";
                }
            }
            Uploading => {
                self.upload_progress = Some((awdl_tx_bytes(), Instant::now()));
                emit(json!({"event": "uploading", "file": self.file_name()}));
            }
            Sent => self.send_done("sent", None),
            Declined => self.send_done("declined", None),
            Failed(t) => self.send_done("failed", Some(&t)),
            _ => {}
        }
    }

    /// an AirDrop thread ended
    fn on_od_end(&mut self, tag: u32, err: Option<String>) {
        if self.od != Some(tag) {
            return;
        }
        self.od = None;
        if self.sending.is_some() {
            self.send_done("failed", err.as_deref());
        } else if self.a.mode == "receive" {
            emit(json!({"event": "failed", "text": format!("AirDrop stopped receiving{}", err.map(|e| format!(": {e}")).unwrap_or_default())}));
            STOP.store(true, Ordering::SeqCst);
        } else if self.target.is_none() && !STOP.load(Ordering::SeqCst) {
            // the search failed: a moment, then again
            if let Some(e) = err {
                status(&format!("Looking again ({e})"));
            }
            thread::sleep(Duration::from_secs(1));
            self.start_find();
        }
    }

    fn on_cmd(&mut self, cmd: &str) {
        let mut w = cmd.split_whitespace();
        match w.next() {
            Some("stop") => STOP.store(true, Ordering::SeqCst),
            Some("send") if self.a.mode == "send" => {
                let Some(id) = w.next() else { return };
                if self.sending.is_some() || self.target.is_some() {
                    status("Still sending");
                    return;
                }
                if !self.found.iter().any(|f| f.0 == id) {
                    emit(json!({"event": "failed", "text": "that receiver is gone"}));
                    return;
                }
                // the search pauses while sending (the radio is one)
                self.stop_od();
                self.target = Some(id.to_string());
                self.queue = self.a.files.clone();
                self.send_next();
            }
            _ => {}
        }
    }

    /// a send that waits too long for its answer, or an upload that stalls, is cut; and AWDL
    /// gone ends the session
    fn check(&mut self) {
        if self.sending.is_some() {
            let why = match self.upload_progress {
                // uploading: fail only when awdl0 has sent nothing for UPLOAD_STALL_S
                Some((bytes, at)) => {
                    let now = awdl_tx_bytes();
                    if now > bytes {
                        self.upload_progress = Some((now, Instant::now()));
                        None
                    } else if at.elapsed() > Duration::from_secs(UPLOAD_STALL_S) {
                        Some("the upload stalled")
                    } else {
                        None
                    }
                }
                None if self.send_started.elapsed() > Duration::from_secs(SEND_TIMEOUT_S) => Some("no answer from the receiver"),
                None => None,
            };
            if let Some(why) = why {
                self.abort.abort();
                self.send_done("failed", Some(why));
            }
        }
        if self.awdl.as_mut().is_some_and(|c| matches!(c.try_wait(), Ok(Some(_)))) {
            emit(json!({"event": "failed", "text": "AWDL stopped"}));
            STOP.store(true, Ordering::SeqCst);
        }
    }

    fn run(&mut self) {
        // stdin: commands
        let tx = self.tx.clone();
        thread::spawn(move || {
            for line in std::io::stdin().lock().lines().map_while(Result::ok) {
                if tx.send(Msg::Cmd(line)).is_err() {
                    return;
                }
            }
            let _ = tx.send(Msg::Eof);
        });
        if !self.awdl_up() {
            return;
        }
        if self.a.mode == "send" {
            self.ble_on();
            emit(json!({"event": "ready"}));
            self.start_find();
        } else {
            let spool = PathBuf::from(SPOOL);
            let _ = fs::remove_dir_all(&spool);
            if let Err(e) = fs::create_dir_all(&spool) {
                emit(json!({"event": "failed", "text": format!("no spool folder: {e}")}));
                return;
            }
            let mins = self.a.minutes;
            self.until = Some(Instant::now() + Duration::from_secs(mins * 60));
            emit(json!({"event": "until", "epoch": now_epoch() + mins * 60}));
            let stop = Arc::new(AtomicBool::new(false));
            self.od_stop = Some(stop.clone());
            if self.mock {
                let file = std::env::var("TITAN_AIRDROP_MOCK_FILE").ok();
                self.od_thread(move |ev| {
                    if let Some(f) = file {
                        thread::sleep(Duration::from_secs(3));
                        ev(opendrop::Event::Receiving);
                        thread::sleep(Duration::from_secs(2));
                        let name = Path::new(&f).file_name().map(|n| n.to_owned()).unwrap_or_default();
                        let _ = fs::copy(&f, Path::new(SPOOL).join(name));
                        ev(opendrop::Event::Received);
                    }
                    while !stop.load(Ordering::SeqCst) {
                        thread::sleep(Duration::from_millis(200));
                    }
                    Ok(())
                });
            } else {
                let cfg = self.cfg.clone();
                self.od_thread(move |ev| opendrop::receive(cfg, spool, stop, ev));
            }
            emit(json!({"event": "ready"}));
            status(&format!("Visible as \u{201c}{}\u{201d} to everyone nearby", self.a.name));
        }
        while !STOP.load(Ordering::SeqCst) {
            if self.until.is_some_and(|u| Instant::now() >= u) {
                break;
            }
            match self.rx.recv_timeout(Duration::from_millis(250)) {
                Ok(Msg::Cmd(c)) => self.on_cmd(&c),
                Ok(Msg::Eof) => break,
                Ok(Msg::Od(t, e)) => self.on_od(t, e),
                Ok(Msg::OdEnd(t, err)) => self.on_od_end(t, err),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(_) => break,
            }
            self.check();
        }
    }

    /// everything down, Wi-Fi back as it was
    fn teardown(&mut self) {
        if self.sending.is_some() {
            emit(json!({"event": "failed", "file": self.file_name(), "text": "stopped"}));
            self.sending = None;
        }
        self.stop_od();
        // the receiver's goodbye on mDNS goes out within its 250 ms poll
        thread::sleep(Duration::from_millis(400));
        if self.ble {
            btmgmt(&["rm-adv", BLE_INSTANCE]);
            emit(json!({"event": "ble", "on": false}));
        }
        if let Some(mut c) = self.awdl.take() {
            status("Reconnecting Wi-Fi");
            signal(&c, libc::SIGTERM);
            // titan-awdl waits up to 20 s for the access point, then restarts Wi-Fi
            if !wait_for(&mut c, 60) {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
        if self.a.mode == "receive" {
            put_away(Path::new(SPOOL));
        }
        emit(json!({"event": "finished"}));
    }
}

fn main() {
    // `titan-airdrop owl ...`: AWDL on the radio (awdl/, OWL's port), as titan-awdl runs it
    let argv: Vec<String> = std::env::args().collect();
    if argv.get(1).map(String::as_str) == Some("owl") {
        awdl::daemon::main(&argv[2..]);
    }
    // AWDL and AirDrop's server need root: from the session (titan-share), through sudo
    if !std::env::var("TITAN_AIRDROP_MOCK").is_ok_and(|v| v == "1") {
        titan_session::elevate();
    }
    let a = parse_args();
    unsafe {
        // a session of its own: the UI that started it may close, and Wi-Fi must still come back
        libc::setsid();
        for s in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            libc::signal(s, on_signal as *const () as libc::sighandler_t);
        }
        // a UI that went away mustn't kill us halfway through putting Wi-Fi back
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
    for f in &a.files {
        if !f.is_file() {
            emit(json!({"event": "failed", "file": f.to_string_lossy(), "text": "no such file"}));
            emit(json!({"event": "finished"}));
            std::process::exit(1);
        }
    }
    // one session at a time: the radio can only do one
    let lock_path = if std::env::var("TITAN_AIRDROP_MOCK").is_ok_and(|v| v == "1") { "/tmp/titan-airdrop-mock.lock" } else { LOCK };
    let lock = fs::File::create(lock_path);
    let locked = lock.as_ref().is_ok_and(|f| unsafe { libc::flock(std::os::fd::AsRawFd::as_raw_fd(f), libc::LOCK_EX | libc::LOCK_NB) } == 0);
    if !locked {
        emit(json!({"event": "failed", "text": "AirDrop is already in use"}));
        emit(json!({"event": "finished"}));
        std::process::exit(1);
    }
    let mut s = Session::new(a);
    s.run();
    s.teardown();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn advert_is_the_documented_one() {
        let a = ble_advert();
        assert_eq!(a.len(), 2 * (3 + 24));
        assert!(a.starts_with("02010617ff4c00051240"));
        assert_eq!(&a[26..], concat!("00000000", "03", "0000000000000000", "00"));
    }

    #[test]
    fn names_dont_clash() {
        let d = std::env::temp_dir().join(format!("titan-airdrop-test-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("a.jpg"), b"x").unwrap();
        fs::write(d.join("a (2).jpg"), b"x").unwrap();
        assert_eq!(free_name(&d, "a.jpg"), d.join("a (3).jpg"));
        assert_eq!(free_name(&d, "b.pdf"), d.join("b.pdf"));
        fs::remove_dir_all(&d).unwrap();
        assert!(received_dir().ends_with("Documents/Received"));
    }
}

/// awdl0's transmitted bytes (0 without it, e.g. in mock mode)
fn awdl_tx_bytes() -> u64 {
    std::fs::read_to_string("/sys/class/net/awdl0/statistics/tx_bytes")
        .ok()
        .and_then(|t| t.trim().parse().ok())
        .unwrap_or(0)
}
