//! titan-call-watch: incoming calls when the phone app is not open, and what the lock screen
//! shows (docs/modem.md, "Phone apps"; docs/desktop.md, "Calls and texts").
//!
//! Follows titan-ims's calls and texts on its socket, and ModemManager's calls. When one rings
//! in: the screen on (titan-powerkey's FIFO), one vibration pulse, and titan-dialer started in
//! the Weston session, which finds the ringing call, shows it and rings (a dialer already open
//! handles the call itself).
//!
//! The lock screen: /run/titan-lockinfo, replaced whole (key=value lines): the call shown
//! (ringing or active, its number and start), how many texts came in since the phone locked,
//! and for Home's glance pill the unread texts in titan-ims's database (state 'new', counted
//! read-only with sqlite3 whenever it changes). Never a text's sender or words. The popped
//! bubble asks to answer (/run/titan/call.answer), titan-powerkey's short press to decline
//! (/run/titan/call.decline); this takes both (inotify on /run) and deletes them. The unlock
//! (/run/titan/locked going) resets the texts' count. Never logs a number.
//!
//! The call log: every call, from either source, is written to titan-contacts' calls.json when
//! it ends (incoming, outgoing, missed, declined; when it began; how long it was talked), so
//! calls are logged whether or not the phone app is open. If the user chose to keep calls in a
//! calendar too, `titan-contacts-sync --calls` is started to send it.
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::FromRawFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{sleep, spawn};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::collections::HashMap;
use titan_contacts::calllog::{self, Dir, Live};
use titan_phone::{field, mmcli};

const DIALER: &str = "/usr/local/bin/titan-dialer";
const IMS_SOCKET: &str = "/run/titan-ims.sock";
const VIBRATE: &str = "/usr/local/bin/titan-vibrate";
const POWERKEY_CTL: &str = "/run/titan-powerkey.ctl";
/// the session's flags and requests (titan_session::RUN), watched
const RUN: &str = "/run/titan";
const LOCKINFO: &str = "/run/titan-lockinfo";
const LOCKED: &str = "locked";
const ANSWER: &str = "call.answer";
const DECLINE: &str = "call.decline";
const MESSAGES_DB: &str = "/var/lib/titan-ims/messages.sqlite3";
const CONTACTS_SYNC: &str = "/usr/local/bin/titan-contacts-sync";

/// the calls under way, by key ("ims:3", "mm:/org/.../Call/1"), for the call log
static LIVE: Mutex<Option<HashMap<String, Live>>> = Mutex::new(None);

/// a call seen in a state: begun (first seen), answered (active), declined here, or ended
/// (written to the log)
fn log_call(key: &str, dir: Option<Dir>, number: &str, state: &str, declined: bool, via: &'static str) {
    let mut g = LIVE.lock().unwrap();
    let live = g.get_or_insert_with(HashMap::new);
    if !live.contains_key(key) {
        let Some(dir) = dir else { return };
        live.insert(key.to_string(), Live::new(key, dir, number, via));
    }
    let c = live.get_mut(key).unwrap();
    if !number.is_empty() && c.number.is_empty() {
        c.number = number.to_string();
    }
    if declined {
        c.declined = true;
    }
    match state {
        "active" if c.answered_at.is_none() => c.answered_at = Some(now() as i64),
        "ended" => {
            let call = live.remove(key).unwrap().ended(now() as i64);
            drop(g);
            let dir = titan_contacts::store::data_dir();
            match calllog::record(&dir, call) {
                Ok(()) => log("call logged"),
                Err(e) => log(&format!("call log: {e}")),
            }
            if calllog::Settings::load(&dir).calls_calendar.is_some() && Path::new(CONTACTS_SYNC).exists() {
                let _ = start(Command::new(CONTACTS_SYNC).arg("--calls"));
            }
        }
        _ => {}
    }
}

/// the call turned down here (the power key): logged as declined, not missed
fn log_declined(call: &CallRef) {
    let key = match call {
        CallRef::Ims(id) => format!("ims:{id}"),
        CallRef::Mm(p) => format!("mm:{p}"),
    };
    log_call(&key, None, "", "", true, "");
}

fn log(msg: &str) {
    eprintln!("titan-call-watch: {msg}");
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// A call, from either source
#[derive(Clone, PartialEq, Debug)]
enum CallRef {
    Ims(u32),
    Mm(String),
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum CallState {
    Ringing,
    Active,
}

/// What the lock screen shows: one call (ringing or in progress) and counts of texts
#[derive(Default, Debug, PartialEq)]
struct LockInfo {
    call: Option<(CallRef, CallState)>,
    number: String,
    since: u64,
    texts: u32,
    unread: u32,
}

impl LockInfo {
    fn render(&self) -> String {
        let state = match self.call {
            Some((_, CallState::Ringing)) => "ringing",
            Some((_, CallState::Active)) => "active",
            None => "none",
        };
        let mut s = format!("call={state}\ntexts={}\nunread={}\n", self.texts, self.unread);
        if self.call.is_some() {
            // the number only: a line break in it would add a key
            let n: String = self.number.chars().filter(|c| !c.is_control()).take(47).collect();
            s += &format!("caller={n}\n");
            if self.since != 0 {
                s += &format!("since={}\n", self.since);
            }
        }
        s
    }

    fn write(&self) {
        let tmp = format!("{LOCKINFO}.new");
        let r = fs::write(&tmp, self.render()).and_then(|_| fs::rename(&tmp, LOCKINFO));
        if let Err(e) = r {
            log(&format!("{LOCKINFO}: {e}"));
        }
    }

    /// A call seen ringing or active; a second ringing call waits in the dialer
    fn call(&mut self, call: CallRef, state: CallState, number: Option<&str>, at: u64) -> bool {
        if let Some((cur, _)) = &self.call {
            if *cur != call && state == CallState::Ringing {
                return false;
            }
            if *cur != call {
                self.since = 0;
            }
        } else {
            self.since = 0;
        }
        if let Some(n) = number {
            self.number = n.to_string();
        }
        if state == CallState::Active && self.since == 0 {
            self.since = at;
        }
        self.call = Some((call, state));
        true
    }

    fn ended(&mut self, call: &CallRef) -> bool {
        if self.call.as_ref().map(|(c, _)| c) != Some(call) {
            return false;
        }
        self.call = None;
        self.number.clear();
        self.since = 0;
        true
    }

    fn ringing(&self) -> Option<CallRef> {
        match &self.call {
            Some((c, CallState::Ringing)) => Some(c.clone()),
            _ => None,
        }
    }
}

type Shared = Arc<Mutex<LockInfo>>;

fn update(info: &Shared, f: impl FnOnce(&mut LockInfo) -> bool) {
    let mut i = info.lock().unwrap();
    if f(&mut i) {
        i.write();
    }
}

/// Incoming texts not yet read in Messages; 0 without the database or sqlite3
fn unread_count() -> u32 {
    if !Path::new(MESSAGES_DB).exists() {
        return 0;
    }
    let uri = format!("file:{MESSAGES_DB}?mode=ro");
    Command::new("sqlite3")
        .args([uri.as_str(), "SELECT count(*) FROM messages WHERE dir = 'in' AND state = 'new'"])
        .stderr(Stdio::null())
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0)
}

fn recount(info: &Shared) {
    let n = unread_count();
    update(info, |i| {
        let changed = i.unread != n;
        i.unread = n;
        changed
    });
}

fn quiet(cmd: &mut Command) -> &mut Command {
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
}

/// Start a program and reap it when it exits (no zombies left behind)
fn start(cmd: &mut Command) -> std::io::Result<()> {
    let mut child = quiet(cmd).spawn()?;
    spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

fn ring(number: &str) {
    // Do not disturb: the call shows, silently and without lighting the screen, unless the same
    // number rang within 15 minutes (titan-dnd remembers only a hash of it)
    let loud = titan_dnd::note_call(number);
    if loud {
        // the screen, if the phone is asleep
        if let Ok(mut f) = OpenOptions::new().write(true).custom_flags(0o4000).open(POWERKEY_CTL) {
            let _ = f.write_all(b"on\n");
        }
        let _ = start(Command::new(VIBRATE).args(["--for", "call", "500"]));
    }
    log(if loud { "incoming call: starting the dialer" } else { "incoming call (do not disturb): starting the dialer quietly" });
    // in the session, as its user (titan_session)
    let r = start(&mut titan_session::command(DIALER));
    if let Err(e) = r {
        log(&format!("{DIALER}: {e}"));
    }
}

/// One command to titan-ims, on a connection of its own
fn ims_command(json: &str) {
    if let Ok(mut s) = UnixStream::connect(IMS_SOCKET) {
        let _ = s.write_all(format!("{json}\n").as_bytes());
    }
}

/// A string or number field of one of titan-ims's JSON lines (flat objects only)
fn json_field(line: &str, key: &str) -> Option<String> {
    let pat = format!("\"{key}\":");
    let rest = line[line.find(&pat)? + pat.len()..].trim_start();
    if let Some(r) = rest.strip_prefix('"') {
        Some(r[..r.find('"')?].to_string())
    } else {
        Some(rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '-').collect())
    }
}

/// What a line from titan-ims means here
#[derive(Debug, PartialEq)]
enum ImsEvent {
    Call { id: u32, state: String, incoming: bool, number: String, reason: String },
    Text,
    Other,
}

fn ims_event(line: &str) -> ImsEvent {
    match json_field(line, "ev").as_deref() {
        Some("call") => ImsEvent::Call {
            id: json_field(line, "id").and_then(|s| s.parse().ok()).unwrap_or(0),
            state: json_field(line, "state").unwrap_or_default(),
            incoming: json_field(line, "dir").as_deref() == Some("in"),
            number: json_field(line, "number").unwrap_or_default(),
            reason: json_field(line, "reason").unwrap_or_default(),
        },
        Some("sms") => ImsEvent::Text,
        _ => ImsEvent::Other,
    }
}

/// A status line lists the calls in progress: each as a {...} after "calls"
fn ims_status_calls(line: &str) -> Vec<&str> {
    let Some(i) = line.find("\"calls\"") else { return vec![] };
    line[i..].split('{').skip(1).filter_map(|c| c.split('}').next()).collect()
}

fn ims_call(info: &Shared, id: u32, state: &str, incoming: bool, number: &str, reason: &str, rung: &mut Option<u32>) {
    // titan-ims ends a ringing call we turned down with reason "declined"
    log_call(&format!("ims:{id}"), Some(if incoming { Dir::In } else { Dir::Out }), number, state, reason == "declined", "volte");
    let call = CallRef::Ims(id);
    match state {
        "incoming" if incoming => {
            update(info, |i| i.call(call, CallState::Ringing, Some(number), now()));
            if *rung != Some(id) {
                *rung = Some(id);
                ring(number);
            }
        }
        "active" => update(info, |i| i.call(call, CallState::Active, Some(number), now())),
        "ended" => update(info, |i| i.ended(&call)),
        _ => {}
    }
}

fn follow_ims(info: Shared) {
    loop {
        if let Ok(mut s) = UnixStream::connect(IMS_SOCKET) {
            let _ = s.write_all(b"{\"cmd\":\"status\"}\n");
            let mut rung = None;
            for line in BufReader::new(s).lines() {
                let Ok(line) = line else { break };
                if json_field(&line, "ev").as_deref() == Some("status") {
                    for c in ims_status_calls(&line) {
                        let c = format!("{{{c}}}");
                        let id = json_field(&c, "id").and_then(|s| s.parse().ok()).unwrap_or(0);
                        let st = json_field(&c, "state").unwrap_or_default();
                        let dir = json_field(&c, "dir").as_deref() == Some("in");
                        let num = json_field(&c, "number").unwrap_or_default();
                        ims_call(&info, id, &st, dir, &num, "", &mut rung);
                    }
                    continue;
                }
                match ims_event(&line) {
                    ImsEvent::Call { id, state, incoming, number, reason } => {
                        ims_call(&info, id, &state, incoming, &number, &reason, &mut rung)
                    }
                    ImsEvent::Text => {
                        log("new text"); // never the sender or the words
                        if Path::new(RUN).join(LOCKED).exists() {
                            update(&info, |i| {
                                i.texts += 1;
                                true
                            });
                        }
                        let _ = start(Command::new(VIBRATE).args(["--for", "notification", "300"]));
                        let info = info.clone();
                        spawn(move || {
                            sleep(Duration::from_secs(1)); // titan-ims stores it first
                            recount(&info);
                        });
                    }
                    ImsEvent::Other => {}
                }
            }
            // titan-ims gone: its calls with it (logged as ended)
            let keys: Vec<String> = LIVE.lock().unwrap().as_ref().map(|m| m.keys().filter(|k| k.starts_with("ims:")).cloned().collect()).unwrap_or_default();
            for k in keys {
                log_call(&k, None, "", "ended", false, "volte");
            }
            update(&info, |i| match &i.call {
                Some((CallRef::Ims(id), _)) => {
                    let c = CallRef::Ims(*id);
                    i.ended(&c)
                }
                _ => false,
            });
        }
        sleep(Duration::from_secs(5));
    }
}

/// The path of a call in a `gdbus monitor` line announcing a new one
fn mm_call_added(line: &str) -> Option<&str> {
    if !line.contains("Modem.Voice.CallAdded") {
        return None;
    }
    let (_, rest) = line.split_once("objectpath '")?;
    rest.split_once('\'').map(|(p, _)| p)
}

/// A call's state change in a `gdbus monitor` line: (path, MMCallState new)
fn mm_call_state(line: &str) -> Option<(&str, i32)> {
    let (path, rest) = line.split_once(": org.freedesktop.ModemManager1.Call.StateChanged (")?;
    let mut nums = rest.split(|c: char| c == ',' || c == ')').map(str::trim);
    let _old = nums.next()?;
    let new = nums.next()?.trim_start_matches("int32 ").parse().ok()?;
    Some((path, new))
}

fn mm_call_deleted(line: &str) -> Option<&str> {
    if !line.contains("Modem.Voice.CallDeleted") {
        return None;
    }
    let (_, rest) = line.split_once("objectpath '")?;
    rest.split_once('\'').map(|(p, _)| p)
}

const MM_RINGING_IN: i32 = 3;
const MM_ACTIVE: i32 = 4;
const MM_WAITING: i32 = 6;
const MM_TERMINATED: i32 = 7;

fn follow_mm(info: Shared) {
    loop {
        let child = Command::new("gdbus")
            .args(["monitor", "--system", "--dest", "org.freedesktop.ModemManager1"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        if let Ok(mut c) = child {
            for line in BufReader::new(c.stdout.take().unwrap()).lines() {
                let Ok(line) = line else { break };
                if let Some(path) = mm_call_added(&line) {
                    let p = mmcli(&["-m", "any", "-o", path, "-K"]).unwrap_or_default();
                    let incoming = field(&p, "call.properties.direction") == Some("incoming");
                    let state = field(&p, "call.properties.state").unwrap_or("");
                    let number = field(&p, "call.properties.number").unwrap_or("");
                    let call = CallRef::Mm(path.to_string());
                    let key = format!("mm:{path}");
                    log_call(&key, Some(if incoming { Dir::In } else { Dir::Out }), number, if state == "active" { "active" } else { "" }, false, "cs");
                    if incoming && (state == "ringing-in" || state == "waiting") {
                        update(&info, |i| i.call(call, CallState::Ringing, Some(number), now()));
                        ring(number);
                    } else if state == "active" {
                        update(&info, |i| i.call(call, CallState::Active, Some(number), now()));
                    }
                } else if let Some((path, new)) = mm_call_state(&line) {
                    let call = CallRef::Mm(path.to_string());
                    let key = format!("mm:{path}");
                    match new {
                        MM_ACTIVE => {
                            log_call(&key, None, "", "active", false, "cs");
                            update(&info, |i| i.call(call, CallState::Active, None, now()))
                        }
                        MM_TERMINATED => {
                            log_call(&key, None, "", "ended", false, "cs");
                            update(&info, |i| i.ended(&call))
                        }
                        MM_RINGING_IN | MM_WAITING => {}
                        _ => {}
                    }
                } else if let Some(path) = mm_call_deleted(&line) {
                    log_call(&format!("mm:{path}"), None, "", "ended", false, "cs");
                    update(&info, |i| i.ended(&CallRef::Mm(path.to_string())));
                }
            }
            let _ = c.wait();
        }
        sleep(Duration::from_secs(5));
    }
}

/// The lock screen's requests: answer or decline the ringing call
fn act(info: &Shared, answer: bool) {
    let Some(call) = info.lock().unwrap().ringing() else { return };
    log(if answer { "answered from the lock screen" } else { "declined with the power key" });
    if !answer {
        log_declined(&call);
    }
    match call {
        CallRef::Ims(id) => {
            let cmd = if answer { "answer" } else { "hangup" };
            ims_command(&format!("{{\"cmd\":\"{cmd}\",\"id\":{id}}}"));
        }
        CallRef::Mm(path) => {
            let _ = mmcli(&["-m", "any", "-o", &path, if answer { "--accept" } else { "--hangup" }]);
        }
    }
}

/// A request file there: delete it, true
fn take(name: &str) -> bool {
    fs::remove_file(Path::new(RUN).join(name)).is_ok()
}

// inotify, through the C library (no crates)
const IN_CLOSE_WRITE: u32 = 0x8;
const IN_MOVED_TO: u32 = 0x80;
const IN_CREATE: u32 = 0x100;
const IN_DELETE: u32 = 0x200;
const IN_CLOEXEC: i32 = 0o2000000;

extern "C" {
    fn inotify_init1(flags: i32) -> i32;
    fn inotify_add_watch(fd: i32, path: *const std::ffi::c_char, mask: u32) -> i32;
}

/// (watch, mask, name) of each event in one read
fn inotify_events(buf: &[u8]) -> Vec<(i32, u32, String)> {
    let mut out = vec![];
    let mut i = 0;
    while i + 16 <= buf.len() {
        let w = |o: usize| u32::from_ne_bytes(buf[i + o..i + o + 4].try_into().unwrap());
        let (wd, mask, len) = (w(0) as i32, w(4), w(12) as usize);
        let end = (i + 16 + len).min(buf.len());
        let name = String::from_utf8_lossy(&buf[i + 16..end]).trim_end_matches('\0').to_string();
        out.push((wd, mask, name));
        i += 16 + len;
    }
    out
}

fn watch_files(info: Shared) {
    let fd = unsafe { inotify_init1(IN_CLOEXEC) };
    if fd < 0 {
        log("inotify: unavailable");
        return;
    }
    let add = |p: &str, mask: u32| {
        let c = CString::new(p).unwrap();
        unsafe { inotify_add_watch(fd, c.as_ptr(), mask) }
    };
    let run = add(RUN, IN_CREATE | IN_CLOSE_WRITE | IN_MOVED_TO | IN_DELETE);
    let db_dir = Path::new(MESSAGES_DB).parent().unwrap().to_str().unwrap();
    let db = add(db_dir, IN_CLOSE_WRITE | IN_MOVED_TO | IN_CREATE | IN_DELETE | 0x2 /* IN_MODIFY */);
    let mut f = unsafe { File::from_raw_fd(fd) };
    let pending = Arc::new(AtomicBool::new(false));
    // stale requests from before a restart
    take(ANSWER);
    take(DECLINE);
    let mut buf = [0u8; 4096];
    loop {
        let n = match f.read(&mut buf) {
            Ok(n) if n > 0 => n,
            _ => {
                sleep(Duration::from_secs(1));
                continue;
            }
        };
        for (wd, mask, name) in inotify_events(&buf[..n]) {
            if wd == run {
                if mask & (IN_CREATE | IN_CLOSE_WRITE | IN_MOVED_TO) != 0 {
                    if name == ANSWER && take(ANSWER) {
                        act(&info, true);
                    } else if name == DECLINE && take(DECLINE) {
                        act(&info, false);
                    }
                } else if mask & IN_DELETE != 0 && name == LOCKED {
                    update(&info, |i| {
                        let had = i.texts != 0;
                        i.texts = 0;
                        had
                    });
                }
            } else if wd == db && db >= 0 && !pending.swap(true, Ordering::SeqCst) {
                // Messages marks texts read, titan-ims adds them: count once the writes settle
                let (info, pending) = (info.clone(), pending.clone());
                spawn(move || {
                    sleep(Duration::from_millis(500));
                    pending.store(false, Ordering::SeqCst);
                    recount(&info);
                });
            }
        }
    }
}

fn main() {
    let info: Shared = Arc::new(Mutex::new(LockInfo { unread: unread_count(), ..Default::default() }));
    info.lock().unwrap().write();
    let (a, b) = (info.clone(), info.clone());
    spawn(move || follow_mm(a));
    spawn(move || follow_ims(b));
    watch_files(info);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calls_logged() {
        let d = std::env::temp_dir().join(format!("call-watch-log-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        std::env::set_var("TITAN_CONTACTS_DIR", &d);
        // answered, then ended: incoming with a duration
        log_call("ims:1", Some(Dir::In), "+15550100001", "incoming", false, "volte");
        log_call("ims:1", Some(Dir::In), "+15550100001", "active", false, "volte");
        log_call("ims:1", Some(Dir::In), "+15550100001", "ended", false, "volte");
        // rang and ended unanswered: missed; turned down: declined
        log_call("ims:2", Some(Dir::In), "+15550100002", "incoming", false, "volte");
        log_call("ims:2", Some(Dir::In), "+15550100002", "ended", false, "volte");
        log_call("ims:3", Some(Dir::In), "+15550100003", "incoming", false, "volte");
        log_call("ims:3", Some(Dir::In), "+15550100003", "ended", true, "volte");
        // ModemManager: outgoing, its later events without a direction
        log_call("mm:/c/4", Some(Dir::Out), "611", "", false, "cs");
        log_declined(&CallRef::Mm("/c/9".into())); // not a call we know: nothing
        log_call("mm:/c/4", None, "", "active", false, "cs");
        log_call("mm:/c/4", None, "", "ended", false, "cs");
        log_call("mm:/c/4", None, "", "ended", false, "cs"); // deleted after terminated: once
        let mut v = calllog::load(&d);
        v.sort_by(|a, b| a.id.cmp(&b.id));
        use titan_contacts::calllog::Kind;
        let kinds: Vec<(String, Kind)> = v.iter().map(|c| (c.number.clone(), c.kind())).collect();
        assert_eq!(kinds.len(), 4);
        assert!(kinds.contains(&("+15550100001".into(), Kind::Incoming)));
        assert!(kinds.contains(&("+15550100002".into(), Kind::Missed)));
        assert!(kinds.contains(&("+15550100003".into(), Kind::Declined)));
        assert!(kinds.contains(&("611".into(), Kind::Outgoing)));
        assert!(v.iter().all(|c| c.via == "volte" || c.number == "611"));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn ims_events() {
        let ringing = r#"{"ev": "call", "id": 7, "state": "incoming", "dir": "in", "number": "x"}"#;
        assert_eq!(
            ims_event(ringing),
            ImsEvent::Call { id: 7, state: "incoming".into(), incoming: true, number: "x".into(), reason: String::new() }
        );
        let ended = r#"{"ev": "call", "id": 7, "state": "ended", "dir": "in", "number": "x", "reason": "declined"}"#;
        assert!(matches!(ims_event(ended), ImsEvent::Call { reason, .. } if reason == "declined"));
        assert_eq!(ims_event(r#"{"ev": "sms", "id": 3}"#), ImsEvent::Text);
        assert_eq!(ims_event(r#"{"ev": "registered", "on": true}"#), ImsEvent::Other);
    }

    #[test]
    fn status_calls() {
        let l = r#"{"ev": "status", "registered": true, "calls": [{"id": 2, "state": "active", "dir": "out", "number": "y"}]}"#;
        let c = ims_status_calls(l);
        assert_eq!(c.len(), 1);
        let c = format!("{{{}}}", c[0]);
        assert_eq!(json_field(&c, "state").as_deref(), Some("active"));
        assert_eq!(json_field(&c, "id").as_deref(), Some("2"));
    }

    #[test]
    fn mm_events() {
        let l = "/org/freedesktop/ModemManager1/Modem/0: org.freedesktop.ModemManager1.Modem.Voice.CallAdded (objectpath '/org/freedesktop/ModemManager1/Call/3',)";
        assert_eq!(mm_call_added(l), Some("/org/freedesktop/ModemManager1/Call/3"));
        let s = "/org/freedesktop/ModemManager1/Call/3: org.freedesktop.ModemManager1.Call.StateChanged (3, 4, uint32 0)";
        assert_eq!(mm_call_state(s), Some(("/org/freedesktop/ModemManager1/Call/3", 4)));
        assert_eq!(mm_call_added("something else"), None);
    }

    #[test]
    fn lockinfo() {
        let mut i = LockInfo::default();
        assert_eq!(i.render(), "call=none\ntexts=0\nunread=0\n");
        assert!(i.call(CallRef::Ims(1), CallState::Ringing, Some("+1 555 0100"), 100));
        assert_eq!(i.render(), "call=ringing\ntexts=0\nunread=0\ncaller=+1 555 0100\n");
        // a second ringing call waits
        assert!(!i.call(CallRef::Ims(2), CallState::Ringing, Some("9"), 101));
        assert_eq!(i.ringing(), Some(CallRef::Ims(1)));
        assert!(i.call(CallRef::Ims(1), CallState::Active, None, 120));
        assert!(i.render().contains("since=120\n"));
        assert!(i.ended(&CallRef::Ims(1)));
        assert_eq!(i.render(), "call=none\ntexts=0\nunread=0\n");
        // a control character in a number can't add a key
        i.call(CallRef::Ims(3), CallState::Ringing, Some("1\ntexts=99"), 1);
        assert!(i.render().contains("caller=1texts=99\n"));
    }

    #[test]
    fn inotify_parse() {
        let mut b = vec![];
        b.extend(1i32.to_ne_bytes());
        b.extend(IN_CREATE.to_ne_bytes());
        b.extend(0u32.to_ne_bytes());
        b.extend(32u32.to_ne_bytes());
        let mut name = b"titan-call.answer".to_vec();
        name.resize(32, 0);
        b.extend(name);
        assert_eq!(inotify_events(&b), vec![(1, IN_CREATE, "titan-call.answer".to_string())]);
    }
}
