//! titan-usb-storage: the microSD card as a USB drive, holding Pictures and Documents.
//!
//! The card (/dev/mmcblk0, FAT32) is the phone's Pictures and Documents storage: mounted at
//! /media/sdcard, its Pictures and Documents folders bind-mounted on ~/Pictures and
//! ~/Documents (AirDrop's Received folder is in Documents). Switched on while a computer is plugged
//! in, the phone lets go of the card and the USB gadget offers it as a mass-storage drive
//! (f_mass_storage, a removable LUN that is always in the gadget, empty while the phone has
//! the card: no re-plug needed). When the computer ejects it, the cable comes out, or the
//! switch goes off, the phone checks the filesystem (fsck.vfat -a: the computer may leave it
//! marked dirty) and mounts it again.
//!
//! Only one side may have a FAT filesystem mounted at a time, so while it's shared
//! ~/Pictures and ~/Documents are plain folders on the phone: Camera, screenshots and AirDrop
//! still save there, and those files are moved onto the card when it comes back. The same move brings files saved
//! before the card was used (the first start) onto it.
//!
//! Switching off while the computer still has the drive mounted and locked: this kernel's
//! mass-storage function has no forced_eject, but any USB reset unlocks it, so the gadget is
//! unbound and bound again (serial and network over USB drop for a second). Ejecting on the
//! computer first is cleaner.
//!
//!     titan-usb-storage daemon        the service (titan-usb-storage.service)
//!     titan-usb-storage on|off        ask for sharing; waits for the result
//!     titan-usb-storage status        the state as JSON
//!
//! State: /run/titan-usb-storage/state (JSON: state local|shared|nocard|busy, detail, host =
//! the UDC's state, card size and free bytes, want). Request: /run/titan-usb-storage/want
//! (on/off). Sharing is always off at boot.
use std::ffi::CString;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{exit, Command};
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime};

const GADGET: &str = "/sys/kernel/config/usb_gadget/g1";
const CARD_DISK: &str = "/dev/mmcblk0";
const CARD_PART: &str = "/dev/mmcblk0p1";
const MNT: &str = "/media/sdcard";
/// the phone's folders that are the card's: (on the phone, on the card)
/// (in the session user's home, titan_session::home)
const BINDS: &[(&str, &str)] = &[("Pictures", "Pictures"), ("Documents", "Documents")];
const RUN: &str = "/run/titan-usb-storage";
const INQUIRY: &str = "UnihertzTitan Pocket SD 0001"; // vendor 8, product 16, revision 4
const MOUNT_OPTS: &str =
    "utf8,flush,shortname=mixed,fmask=0022,dmask=0022,noatime,errors=remount-ro";
const PLUG_IN: &str = "Plug the phone into a computer";

fn func() -> String {
    format!("{GADGET}/functions/mass_storage.usb0")
}
fn lun() -> String {
    format!("{}/lun.0", func())
}
fn config() -> String {
    format!("{GADGET}/configs/c.1")
}
fn want_path() -> String {
    format!("{RUN}/want")
}
fn state_path() -> String {
    format!("{RUN}/state")
}

fn log(msg: &str) {
    println!("{msg}");
}

fn read(path: &str) -> String {
    fs::read_to_string(path).map(|s| s.trim().to_string()).unwrap_or_default()
}

/// An empty write never reaches a sysfs/configfs store: clearing (the gadget's UDC, the
/// LUN's file) takes a lone newline
fn write(path: &str, value: &str) -> std::io::Result<()> {
    fs::write(path, if value.is_empty() { "\n" } else { value })
}

fn udc_name() -> String {
    read(&format!("{GADGET}/UDC"))
}

fn first_udc() -> String {
    fs::read_dir("/sys/class/udc")
        .ok()
        .and_then(|mut d| d.next())
        .and_then(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Bind the gadget again; the controller refuses (EBUSY) for a moment right after an unbind
fn bind_udc(udc: &str) -> bool {
    for _ in 0..30 {
        if write(&format!("{GADGET}/UDC"), udc).is_ok() {
            return true;
        }
        sleep(Duration::from_millis(100));
    }
    log(&format!("could not bind the gadget to {udc}"));
    false
}

/// The UDC's state: configured (a host is using us), suspended, not attached, ...
fn host_state() -> String {
    let udc = match udc_name() {
        u if !u.is_empty() => u,
        _ => first_udc(),
    };
    if udc.is_empty() {
        return "unknown".into();
    }
    match read(&format!("/sys/class/udc/{udc}/state")) {
        s if s.is_empty() => "unknown".into(),
        s => s,
    }
}

fn mounted(path: &str) -> bool {
    read("/proc/self/mounts").lines().any(|l| l.split_whitespace().nth(1) == Some(path))
}

/// Run a command; its exit status (non-zero logged with its output)
fn run(cmd: &[&str]) -> i32 {
    match Command::new(cmd[0]).args(&cmd[1..]).output() {
        Ok(o) => {
            let code = o.status.code().unwrap_or(-1);
            if code != 0 {
                let out = if o.stderr.is_empty() { &o.stdout } else { &o.stderr };
                log(&format!("{}: {}", cmd.join(" "), String::from_utf8_lossy(out).trim()));
            }
            code
        }
        Err(e) => {
            log(&format!("{}: {e}", cmd[0]));
            -1
        }
    }
}

// ---- the gadget ----

/// Put an empty removable LUN into the gadget (once per boot)
fn setup_gadget() -> bool {
    if !Path::new(GADGET).is_dir() {
        log("no USB gadget");
        return false;
    }
    let _ = fs::create_dir(func());
    let lun = lun();
    if !read(&format!("{lun}/file")).is_empty() {
        let _ = write(&format!("{lun}/file"), "");
    }
    let _ = write(&format!("{lun}/removable"), "1");
    let _ = write(&format!("{lun}/ro"), "0");
    let _ = write(&format!("{lun}/inquiry_string"), INQUIRY);
    let link = format!("{}/mass_storage.usb0", config());
    if fs::symlink_metadata(&link).is_err() {
        let udc = udc_name();
        if !udc.is_empty() {
            let _ = write(&format!("{GADGET}/UDC"), "");
        }
        if let Err(e) = symlink(func(), &link) {
            log(&format!("{link}: {e}"));
        }
        let _ = write(&format!("{}/strings/0x409/configuration", config()), "acm+ncm+msc");
        if !udc.is_empty() {
            sleep(Duration::from_millis(300));
            bind_udc(&udc);
        }
        log("mass storage added to the gadget");
    }
    if udc_name().is_empty() {
        // left unbound by an earlier failure
        let u = first_udc();
        if !u.is_empty() {
            bind_udc(&u);
        }
    }
    true
}

/// Take the card back from the host
fn lun_release() {
    let file = format!("{}/file", lun());
    if read(&file).is_empty() {
        return;
    }
    match write(&file, "") {
        Ok(()) => return,
        Err(e) => log(&format!("eject refused ({e}): the host has it locked; resetting the USB link")),
    }
    let udc = udc_name();
    if !udc.is_empty() {
        let _ = write(&format!("{GADGET}/UDC"), "");
        sleep(Duration::from_millis(300));
    }
    let _ = write(&file, "");
    if !udc.is_empty() {
        bind_udc(&udc);
    }
}

// ---- the card on the phone ----

fn card_present() -> bool {
    Path::new(CARD_PART).exists()
}

/// A free name for a path that's taken: "name (n).ext"
fn free_name(path: &Path) -> PathBuf {
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    let dir = path.parent().unwrap_or(Path::new("."));
    // as Python's splitext: a dot file has no extension
    let (stem, ext) = if stem.is_empty() { (format!(".{}", ext.trim_start_matches('.')), String::new()) } else { (stem, ext) };
    (1..)
        .map(|n| dir.join(format!("{stem} ({n}){ext}")))
        .find(|p| fs::symlink_metadata(p).is_err())
        .unwrap()
}

/// Move everything in src into dst (merging folders; a name taken in dst gets " (n)"). FAT
/// keeps no owners or modes, so only the data and the times are copied.
fn move_into(src: &Path, dst: &Path) {
    let _ = fs::create_dir_all(dst);
    let Ok(rd) = fs::read_dir(src) else { return };
    let mut names: Vec<_> = rd.filter_map(|e| e.ok()).map(|e| e.file_name()).collect();
    names.sort();
    for name in names {
        let s = src.join(&name);
        let mut d = dst.join(&name);
        let r = (|| -> std::io::Result<()> {
            let meta = fs::symlink_metadata(&s)?;
            if meta.is_dir() {
                if d.exists() && !d.is_dir() {
                    d = free_name(&d);
                }
                move_into(&s, &d);
                return fs::remove_dir(&s);
            }
            if fs::symlink_metadata(&d).is_ok() {
                d = free_name(&d);
            }
            let st = fs::metadata(&s)?;
            let tmp = d.parent().unwrap().join(format!(".{}.part", d.file_name().unwrap().to_string_lossy()));
            fs::copy(&s, &tmp)?;
            let f = fs::File::options().write(true).open(&tmp)?;
            f.set_times(fs::FileTimes::new().set_accessed(st.accessed()?).set_modified(st.modified()?))?;
            drop(f);
            fs::rename(&tmp, &d)?;
            fs::remove_file(&s)
        })();
        if let Err(e) = r {
            log(&format!("could not move {} onto the card: {e}", s.display()));
        }
    }
}

#[repr(C)]
struct Tm {
    sec: i32, min: i32, hour: i32, mday: i32, mon: i32, year: i32, wday: i32, yday: i32, isdst: i32,
    gmtoff: i64,
    zone: *const u8,
}

#[repr(C)]
struct StatVfs {
    bsize: u64, frsize: u64, blocks: u64, bfree: u64, bavail: u64,
    files: u64, ffree: u64, favail: u64, fsid: u64, flag: u64, namemax: u64,
    reserved: [i32; 6],
}

extern "C" {
    fn localtime_r(t: *const i64, tm: *mut Tm) -> *mut Tm;
    fn statvfs(path: *const std::ffi::c_char, buf: *mut StatVfs) -> i32;
    fn sync();
}

/// This zone's offset from UTC in minutes (FAT keeps local time, as the computer writes it)
fn utc_offset_min() -> i64 {
    let t = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let mut tm: Tm = unsafe { std::mem::zeroed() };
    if unsafe { localtime_r(&t, &mut tm) }.is_null() {
        return 0;
    }
    tm.gmtoff / 60
}

/// Card → /media/sdcard, its Pictures and Documents → ~/Pictures and ~/Documents, with what
/// was saved on the phone meanwhile moved onto it
fn mount_local() -> bool {
    if !card_present() {
        return false;
    }
    if !mounted(MNT) {
        let _ = fs::create_dir_all(MNT);
        run(&["fsck.vfat", "-a", "-w", CARD_PART]);
        // the card's files are the session user's (root's without one)
        let (uid, gid) = titan_session::user().map_or((0, 0), |u| (u.uid, u.gid));
        let opts = format!("{MOUNT_OPTS},uid={uid},gid={gid},time_offset={}", utc_offset_min());
        if run(&["mount", "-t", "vfat", "-o", &opts, CARD_PART, MNT]) != 0 {
            return false;
        }
    }
    let mut ok = true;
    for (home, card) in BINDS {
        let home = titan_session::home().join(home);
        let home = home.to_str().unwrap_or_default();
        let _ = fs::create_dir_all(home);
        if !mounted(home) {
            let on_card = format!("{MNT}/{card}");
            move_into(Path::new(home), Path::new(&on_card));
            if run(&["mount", "--bind", &on_card, home]) != 0 {
                ok = false;
            }
        }
    }
    ok
}

/// Let go of the card; false (and still mounted) when something keeps it busy
fn unmount_local() -> bool {
    unsafe { sync() };
    let binds: Vec<String> = BINDS.iter().map(|b| titan_session::home().join(b.0).to_string_lossy().into_owned()).collect();
    for path in binds.iter().map(String::as_str).chain([MNT]) {
        if mounted(path) && run(&["umount", path]) != 0 {
            mount_local();
            return false;
        }
    }
    run(&["blockdev", "--flushbufs", CARD_DISK]);
    true
}

/// (size, free) in bytes: from the filesystem while mounted, the disk's size otherwise
fn card_space() -> (Option<u64>, Option<u64>) {
    if mounted(MNT) {
        let c = CString::new(MNT).unwrap();
        let mut st: StatVfs = unsafe { std::mem::zeroed() };
        if unsafe { statvfs(c.as_ptr(), &mut st) } == 0 {
            return (Some(st.blocks * st.frsize), Some(st.bavail * st.frsize));
        }
    }
    (read("/sys/block/mmcblk0/size").parse::<u64>().ok().map(|s| s * 512), None)
}

// ---- the daemon ----

/// Type=notify: the desktop starts once ~/Pictures is in place
fn notify_ready() {
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::net::{SocketAddr, UnixDatagram};
    let Ok(addr) = std::env::var("NOTIFY_SOCKET") else { return };
    let Ok(sock) = UnixDatagram::unbound() else { return };
    let r = if let Some(name) = addr.strip_prefix('@') {
        SocketAddr::from_abstract_name(name.as_bytes()).and_then(|a| sock.connect_addr(&a))
    } else {
        sock.connect(&addr)
    };
    if r.is_ok() {
        let _ = sock.send(b"READY=1");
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

fn json_num(n: Option<u64>) -> String {
    n.map(|v| v.to_string()).unwrap_or_else(|| "null".into())
}

#[derive(Debug)]
struct Daemon {
    state: &'static str,
    detail: String,
    gone_since: Option<Instant>,
}

impl Daemon {
    fn publish(&self) {
        let (size, free) = card_space();
        let want = match read(&want_path()) {
            w if w.is_empty() => "off".to_string(),
            w => w,
        };
        let data = format!(
            "{{\"state\": {}, \"detail\": {}, \"host\": {}, \"size\": {}, \"free\": {}, \"want\": {}}}",
            json_str(self.state), json_str(&self.detail), json_str(&host_state()),
            json_num(size), json_num(free), json_str(&want)
        );
        let tmp = format!("{}.tmp", state_path());
        if fs::write(&tmp, data).and_then(|_| fs::rename(&tmp, state_path())).is_err() {
            log("could not write the state");
        }
    }

    fn set(&mut self, state: &'static str, detail: &str) {
        self.state = state;
        self.detail = detail.to_string();
    }

    fn share(&mut self) {
        if !unmount_local() {
            self.set("busy", "Pictures or Documents is in use on the phone; close the app using it");
            let _ = write(&want_path(), "off");
            return;
        }
        if let Err(e) = write(&format!("{}/file", lun()), CARD_DISK) {
            log(&format!("could not share the card: {e}"));
            mount_local();
            self.set("local", &format!("Could not share the card ({e})"));
            let _ = write(&want_path(), "off");
            return;
        }
        self.set("shared", "");
        log("card shared");
    }

    fn unshare(&mut self, why: &str) {
        lun_release();
        let _ = write(&want_path(), "off");
        if mount_local() {
            self.set("local", why);
        } else {
            self.set("nocard", "The card could not be mounted");
        }
        log(&format!("card back on the phone: {why}"));
    }

    fn tick(&mut self) {
        let want = read(&want_path()) == "on";
        let host = host_state();
        if !card_present() {
            if self.state == "shared" {
                lun_release();
            }
            self.set("nocard", "No microSD card");
            return;
        }
        if self.state == "nocard" || self.state == "busy" {
            if mount_local() {
                self.state = "local";
            } else {
                self.set("nocard", "The card could not be mounted");
            }
        }
        if self.state == "local" {
            if want && host == "configured" {
                self.share();
            } else if want && host == "not attached" {
                self.detail = PLUG_IN.into();
            } else if !want && self.detail == PLUG_IN {
                self.detail.clear();
            }
        } else if self.state == "shared" {
            if host == "not attached" {
                let since = *self.gone_since.get_or_insert_with(Instant::now);
                if since.elapsed() > Duration::from_millis(1500) {
                    self.unshare("Unplugged");
                }
                return;
            }
            self.gone_since = None;
            if read(&format!("{}/file", lun())).is_empty() {
                self.unshare("Ejected by the computer");
            } else if !want {
                self.unshare("Switched off");
            }
        }
    }

    fn run(&mut self) -> ! {
        let _ = fs::create_dir_all(RUN);
        let _ = write(&want_path(), "off");
        setup_gadget();
        if card_present() {
            if !mount_local() {
                self.set("nocard", "The card could not be mounted");
            }
        } else {
            self.set("nocard", "No microSD card");
        }
        notify_ready();
        let mut last = None;
        let start = Instant::now();
        loop {
            self.tick();
            let now = (self.state, self.detail.clone(), host_state(), read(&want_path()));
            if Some(&now) != last.as_ref() || start.elapsed().as_secs() % 10 == 0 {
                self.publish();
                last = Some(now);
            }
            sleep(Duration::from_millis(500));
        }
    }
}

/// A string field of the state JSON (flat object)
fn state_field(json: &str, key: &str) -> Option<String> {
    let pat = format!("\"{key}\": \"");
    let rest = &json[json.find(&pat)? + pat.len()..];
    Some(rest[..rest.find('"')?].to_string())
}

fn main() {
    let cmd = std::env::args().nth(1).unwrap_or_else(|| "status".into());
    match cmd.as_str() {
        "daemon" => Daemon { state: "local", detail: String::new(), gone_since: None }.run(),
        "on" | "off" => {
            titan_session::elevate(); // from the session (titan-storage): as root, through sudo
            if !Path::new(RUN).is_dir() {
                eprintln!("titan-usb-storage: the service isn't running");
                exit(1);
            }
            let _ = write(&want_path(), &cmd);
            let mut seen_on = false;
            for _ in 0..40 {
                sleep(Duration::from_millis(250));
                let st = read(&state_path());
                let (state, want) = (state_field(&st, "state"), state_field(&st, "want"));
                seen_on |= want.as_deref() == Some("on");
                let done = if cmd == "on" {
                    state.as_deref() == Some("shared") || (seen_on && want.as_deref() == Some("off"))
                } else {
                    matches!(state.as_deref(), Some("local" | "nocard"))
                };
                if done {
                    break;
                }
            }
            println!("{}", match read(&state_path()) { s if s.is_empty() => "{}".into(), s => s });
        }
        "status" => println!("{}", match read(&state_path()) { s if s.is_empty() => "{}".into(), s => s }),
        _ => {
            eprintln!("usage: titan-usb-storage daemon|on|off|status");
            exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        let d = std::env::temp_dir().join("tus-test");
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("a.jpg"), "x").unwrap();
        assert_eq!(free_name(&d.join("a.jpg")), d.join("a (1).jpg"));
        fs::write(d.join("a (1).jpg"), "x").unwrap();
        assert_eq!(free_name(&d.join("a.jpg")), d.join("a (2).jpg"));
        assert_eq!(free_name(&d.join("noext")), d.join("noext (1)"));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn moves() {
        let base = std::env::temp_dir().join("tus-move");
        let _ = fs::remove_dir_all(&base);
        let (src, dst) = (base.join("src"), base.join("dst"));
        fs::create_dir_all(src.join("Camera")).unwrap();
        fs::create_dir_all(dst.join("Camera")).unwrap();
        fs::write(src.join("Camera/p.jpg"), "new").unwrap();
        fs::write(dst.join("Camera/p.jpg"), "old").unwrap();
        fs::write(src.join("s.png"), "s").unwrap();
        move_into(&src, &dst);
        assert_eq!(fs::read_to_string(dst.join("Camera/p.jpg")).unwrap(), "old");
        assert_eq!(fs::read_to_string(dst.join("Camera/p (1).jpg")).unwrap(), "new");
        assert_eq!(fs::read_to_string(dst.join("s.png")).unwrap(), "s");
        assert_eq!(fs::read_dir(&src).unwrap().count(), 0);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn json() {
        assert_eq!(json_str("a\"b"), "\"a\\\"b\"");
        assert_eq!(json_num(None), "null");
        let s = r#"{"state": "shared", "detail": "", "host": "configured", "size": 1, "free": null, "want": "on"}"#;
        assert_eq!(state_field(s, "state").as_deref(), Some("shared"));
        assert_eq!(state_field(s, "want").as_deref(), Some("on"));
    }
}
