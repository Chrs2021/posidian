//! `titan-waydroid daemon` (root; titan-waydroid.service): the container's side of Waydroid
//! (its actions/container_manager.py, helpers/drivers.py, images.py mount_rootfs, net script), on
//! a control socket (conf::SOCK, group titan) instead of D-Bus. A session connects and, while
//! that connection lasts, may `prepare`, `start` the container, `stop` it and turn `headless
//! on|off`; when it goes, the container it started is stopped. Any connection may ask `status`
//! and `pids` (`titan-waydroid ctl`), and the Android settings app's commands (manage.rs).
//!
//! Headless (the session asks once titan-comp has faded Android out): Android's display off
//! (KEYCODE_SLEEP), then, by `headless=` in the settings file:
//! - `sleep` (default): the display off only (SurfaceFlinger idles in its power-off mode);
//! - `stop-sf`: SurfaceFlinger stopped by init (`ctl.stop`), so nothing composes. Doesn't work
//!   (2026-11-29): init stops a service by killing its process group through cgroups, which are
//!   read-only in the container, so SurfaceFlinger stays alive, the service "stopping", and
//!   `ctl.start` can't bring it back: Android shown again kept its last frame.
//! Off again: SurfaceFlinger started (`ctl.start`) and running, the display woken, the keyguard
//! dismissed. Each step and Android's system_server and SurfaceFlinger pids are logged: whether
//! Android survives SurfaceFlinger's absence is the experiment.

use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    path::Path,
    process::{Child, Command, Stdio},
    time::Duration,
};

use crate::{
    conf::{self, Conf},
    lxc::{self, Session},
    manage,
};

const BRIDGE: &str = "waydroid0";
const BRIDGE_MAC: &str = "00:16:3e:00:00:01";
const ADDR: &str = "192.168.240.1";
const NETWORK: &str = "192.168.240.0/24";
/// from .3: .2 is the radio's data call (ril.rs MOBILE_ADDR, on the container's rmnet0)
const DHCP_RANGE: &str = "192.168.240.3,192.168.240.254";

fn log(msg: &str) {
    eprintln!("titan-waydroid: {msg}");
}

fn run(cmd: &str, args: &[&str]) -> Result<String, String> {
    let o = Command::new(cmd).args(args).stdin(Stdio::null()).output().map_err(|e| format!("{cmd}: {e}"))?;
    if !o.status.success() {
        return Err(format!("{cmd} {}: {}", args.join(" "), String::from_utf8_lossy(&o.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// the GPU's render node: Panfrost's, else the first
pub fn render_node() -> Option<String> {
    let mut nodes: Vec<String> = fs::read_dir("/dev/dri")
        .ok()?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.starts_with("renderD"))
        .collect();
    nodes.sort();
    let driver = |n: &str| {
        fs::read_link(format!("/sys/class/drm/{n}/device/driver"))
            .ok()
            .and_then(|p| p.file_name().map(|f| f.to_string_lossy().to_string()))
            .unwrap_or_default()
    };
    nodes.iter().find(|n| driver(n) == "panfrost").or(nodes.first()).map(|n| format!("/dev/dri/{n}"))
}

// ---- binder (helpers/drivers.py) ----

/// _IOWR('b', 1, struct binderfs_device { char name[256]; __u32 major, minor; })
const BINDER_CTL_ADD: libc::c_ulong = (3 << 30) | (264 << 16) | ((b'b' as libc::c_ulong) << 8) | 1;

fn is_mounted(path: &str) -> bool {
    fs::read_to_string("/proc/self/mountinfo").is_ok_and(|m| m.lines().any(|l| l.split(' ').nth(4) == Some(path)))
}

/// binderfs mounted and the container's three nodes made, readable by the session's user
pub fn prepare_binder() -> Result<(), String> {
    fs::create_dir_all(conf::BINDERFS).map_err(|e| e.to_string())?;
    if !is_mounted(conf::BINDERFS) {
        run("mount", &["-t", "binder", "binder", conf::BINDERFS])?;
    }
    let ctl = format!("{}/binder-control", conf::BINDERFS);
    for node in [conf::BINDER, conf::VNDBINDER, conf::HWBINDER] {
        let path = format!("{}/{node}", conf::BINDERFS);
        if !Path::new(&path).exists() {
            let f = fs::File::open(&ctl).map_err(|e| format!("{ctl}: {e}"))?;
            let mut dev = [0u8; 264];
            dev[..node.len()].copy_from_slice(node.as_bytes());
            let r = unsafe { libc::ioctl(std::os::fd::AsRawFd::as_raw_fd(&f), BINDER_CTL_ADD, dev.as_mut_ptr()) };
            if r != 0 {
                return Err(format!("{node}: BINDER_CTL_ADD: {}", std::io::Error::last_os_error()));
            }
        }
        fs::set_permissions(&path, fs::Permissions::from_mode(0o666)).map_err(|e| format!("{path}: {e}"))?;
    }
    // Android's processes use the GPU and dma-buf heaps under their own ids
    let mut nodes: Vec<String> = render_node().into_iter().collect();
    if let Ok(rd) = fs::read_dir("/dev/dma_heap") {
        nodes.extend(rd.flatten().map(|e| e.path().to_string_lossy().to_string()));
    }
    for n in nodes {
        let _ = fs::set_permissions(&n, fs::Permissions::from_mode(0o666));
    }
    Ok(())
}

// ---- properties (helpers/lxc.py make_base_props, images.py make_prop) ----

pub fn props(c: &Conf, s: &Session, render: Option<&str>, model: Option<&str>, background: bool) -> Vec<String> {
    let mut p: Vec<String> = Vec::new();
    // no ashmem in this kernel: memfd
    p.push("sys.use_memfd=true".into());
    p.push("ro.adb.secure=1".into());
    p.push("ro.debuggable=0".into());
    match render {
        Some(r) => {
            p.push(format!("gralloc.gbm.device={r}"));
            p.push("ro.hardware.gralloc=gbm".into());
            p.push("ro.hardware.egl=mesa".into());
        }
        None => {
            p.push("ro.hardware.gralloc=default".into());
            p.push("ro.hardware.egl=swiftshader".into());
        }
    }
    p.push("debug.stagefright.ccodec=0".into());
    p.push("ro.hardware.camera=v4l2".into());
    p.push("ro.opengles.version=196610".into());
    if let Some(o) = c.get("system_ota") {
        p.push(format!("waydroid.system_ota={o}"));
    }
    if let Some(o) = c.get("vendor_ota") {
        p.push(format!("waydroid.vendor_ota={o}"));
    }
    p.push(format!("waydroid.tools_version={}", conf::TOOLS_VERSION));
    p.push("ro.vndk.lite=true".into());
    if let Some(m) = model.filter(|m| !m.is_empty()) {
        p.push(format!("ro.product.waydroid.model={m}"));
    }
    // the session's
    p.push(format!("waydroid.host.user={}", s.user_name));
    p.push(format!("waydroid.host.uid={}", s.uid));
    p.push(format!("waydroid.host.gid={}", s.gid));
    p.push(format!("waydroid.host_data_path={}", s.waydroid_data.replace("/mnt/", "/mnt_extra/")));
    p.push(format!("waydroid.background_start={background}"));
    p.push(format!("waydroid.xdg_runtime_dir={}", conf::CONTAINER_XDG));
    p.push(format!("waydroid.pulse_runtime_path={}/pulse", conf::CONTAINER_XDG));
    p.push(format!("waydroid.wayland_display={}", conf::CONTAINER_WAYLAND));
    p.push("waydroid.stub_sensors_hal=1".into());
    if s.lcd_density > 0 {
        p.push(format!("ro.sf.lcd_density={}", s.lcd_density));
    }
    // the settings file's `prop.NAME=VALUE` lines override (Waydroid's [properties])
    for (k, v) in &c.0 {
        if let Some(name) = k.strip_prefix("prop.") {
            p.retain(|l| !l.starts_with(&format!("{name}=")));
            p.push(format!("{name}={v}"));
        }
    }
    p
}

// ---- the rootfs (images.py) ----

fn umount_all(path: &str) {
    // stacked mounts (an overlay over the loop mount) come off one by one
    for _ in 0..8 {
        if !is_mounted(path) {
            break;
        }
        let _ = run("umount", &["-R", path]);
    }
}

fn overlay(lower: &str, target: &str, part: &str) -> Result<(), String> {
    let (up, work) = (format!("{}/{part}", conf::OVERLAY_RW), format!("{}/{part}", conf::OVERLAY_WORK));
    fs::create_dir_all(&up).map_err(|e| e.to_string())?;
    fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let opts = format!("lowerdir={lower}:{target},upperdir={up},workdir={work}");
    run("mount", &["-t", "overlay", "overlay", "-o", &opts, target]).map(|_| ())
}

/// what Android needs to see its radio (the session's ril.rs), in the vendor partition's overlay:
/// the VINTF manifest fragment declaring the services, and the telephony features
fn radio_files() -> Result<(), String> {
    for (dir, name, text) in [
        ("etc/vintf/manifest", "titan-radio.xml", crate::ril::manifest()),
        ("etc/permissions", "titan-telephony.xml", crate::ril::FEATURES.to_string()),
    ] {
        let d = format!("{}/vendor/{dir}", conf::OVERLAY);
        fs::create_dir_all(&d).map_err(|e| format!("{d}: {e}"))?;
        fs::write(format!("{d}/{name}"), text).map_err(|e| format!("{d}/{name}: {e}"))?;
    }
    // the APNs, from Debian's provider database (Android's own list in its format): Waydroid's
    // image has none, and Android sets up mobile data only for a network it has an APN for. The
    // radio ignores which one; it is the carrier's MCC and MNC that must match
    let d = format!("{}/system/etc", conf::OVERLAY);
    fs::create_dir_all(&d).map_err(|e| format!("{d}: {e}"))?;
    match fs::read(conf::HOST_APNS) {
        Ok(apns) => {
            fs::write(format!("{d}/apns-conf.xml"), &apns).map_err(|e| format!("{d}/apns-conf.xml: {e}"))?;
            apns_reload(&apns);
        }
        Err(e) => log(&format!("{}: {e}; no mobile data in Android", conf::HOST_APNS)),
    }
    // the resource overlay that tells Android it has a radio at all (build-rro.sh)
    let d = format!("{}/vendor/overlay", conf::OVERLAY);
    fs::create_dir_all(&d).map_err(|e| format!("{d}: {e}"))?;
    let to = format!("{d}/TitanRadioOverlay.apk");
    let from = conf::radio_overlay();
    if let Err(e) = fs::copy(&from, &to) {
        let _ = fs::remove_file(&to);
        log(&format!("{from}: {e}; Android has no radio"));
    }
    Ok(())
}

/// the external camera HAL's config, for titan_vcam's cameras (camera.rs)
fn camera_files() -> Result<(), String> {
    let p = format!("{}/vendor/{}", conf::OVERLAY, crate::camera::CONFIG_PATH);
    if let Some(d) = std::path::Path::new(&p).parent() {
        fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
    }
    fs::write(&p, crate::camera::CONFIG).map_err(|e| format!("{p}: {e}"))
}

/// Android's APN provider reads the list into its database only on a new Android build (it keeps
/// the last build's id in a preferences file) or on "reset APNs": when the list is new to this
/// Android, that file goes, and its next start reads the list again
fn apns_reload(apns: &[u8]) {
    use sha2::Digest;
    let sum: String = sha2::Sha256::digest(apns).iter().take(8).map(|b| format!("{b:02x}")).collect();
    let mut c = Conf::load();
    if c.get("apns_sum") == Some(sum.as_str()) {
        return;
    }
    let Some(data) = c.get("data_dir").filter(|d| d.ends_with("/waydroid/data")).map(str::to_string) else { return };
    let pref = format!("{data}/user_de/0/com.android.providers.telephony/shared_prefs/build-id.xml");
    match fs::remove_file(&pref) {
        Ok(()) => log("the APN list changed: Android reads it at this start"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            log(&format!("{pref}: {e}"));
            return;
        }
    }
    c.set("apns_sum", &sum);
    let _ = c.save();
}

pub fn mount_rootfs(prop_file: &str) -> Result<(), String> {
    umount_all(conf::ROOTFS);
    fs::create_dir_all(conf::ROOTFS).map_err(|e| e.to_string())?;
    fs::create_dir_all(format!("{}/vendor", conf::OVERLAY)).map_err(|e| e.to_string())?;
    radio_files()?;
    camera_files()?;
    let img = |n: &str| format!("{}/{n}", conf::IMAGES);
    run("mount", &["-o", "loop,ro", &img("system.img"), conf::ROOTFS])?;
    overlay(conf::OVERLAY, conf::ROOTFS, "system")?;
    let vendor = format!("{}/vendor", conf::ROOTFS);
    run("mount", &["-o", "loop,ro", &img("vendor.img"), &vendor])?;
    overlay(&format!("{}/vendor", conf::OVERLAY), &vendor, "vendor")?;
    let target = format!("{vendor}/waydroid.prop");
    run("mount", &["--bind", prop_file, &target])?;
    Ok(())
}

// ---- the network (data/scripts/waydroid-net.sh, iptables) ----

fn ipt(args: &[&str]) -> Result<(), String> {
    let bin = if Path::new("/usr/sbin/iptables-legacy").exists() { "iptables-legacy" } else { "iptables" };
    run(bin, &[&["-w"], args].concat()).map(|_| ())
}

const RULES: &[&[&str]] = &[
    &["INPUT", "-i", BRIDGE, "-p", "udp", "--dport", "67", "-j", "ACCEPT"],
    &["INPUT", "-i", BRIDGE, "-p", "tcp", "--dport", "67", "-j", "ACCEPT"],
    &["INPUT", "-i", BRIDGE, "-p", "udp", "--dport", "53", "-j", "ACCEPT"],
    &["INPUT", "-i", BRIDGE, "-p", "tcp", "--dport", "53", "-j", "ACCEPT"],
    &["FORWARD", "-i", BRIDGE, "-j", "ACCEPT"],
    &["FORWARD", "-o", BRIDGE, "-j", "ACCEPT"],
];

pub fn net_start() -> Result<Child, String> {
    if !Path::new(&format!("/sys/class/net/{BRIDGE}")).exists() {
        run("ip", &["link", "add", "dev", BRIDGE, "type", "bridge"])?;
    }
    fs::write("/proc/sys/net/ipv4/ip_forward", "1").map_err(|e| format!("ip_forward: {e}"))?;
    let _ = run("ip", &["addr", "flush", "dev", BRIDGE]);
    run("ip", &["addr", "add", &format!("{ADDR}/24"), "broadcast", "+", "dev", BRIDGE])?;
    run("ip", &["link", "set", "dev", BRIDGE, "address", BRIDGE_MAC])?;
    run("ip", &["link", "set", "dev", BRIDGE, "up"])?;
    for r in RULES {
        ipt(&[&["-I"], *r].concat())?;
    }
    ipt(&["-t", "nat", "-A", "POSTROUTING", "-s", NETWORK, "!", "-d", NETWORK, "-j", "MASQUERADE"])?;
    let _ = fs::create_dir_all("/run/titan-waydroid");
    let _ = fs::create_dir_all("/var/lib/misc");
    Command::new("dnsmasq")
        .args([
            "--conf-file=/dev/null",
            "--keep-in-foreground",
            "-u",
            "nobody",
            "--strict-order",
            "--bind-interfaces",
            "--pid-file=/run/titan-waydroid/dnsmasq.pid",
            "--listen-address",
            ADDR,
            "--dhcp-range",
            DHCP_RANGE,
            "--dhcp-lease-max=253",
            "--dhcp-no-override",
            "--except-interface=lo",
            &format!("--interface={BRIDGE}"),
            &format!("--dhcp-leasefile=/var/lib/misc/dnsmasq.{BRIDGE}.leases"),
            "--dhcp-authoritative",
        ])
        .stdin(Stdio::null())
        .spawn()
        .map_err(|e| format!("dnsmasq: {e}"))
}

pub fn net_stop(dnsmasq: Option<Child>) {
    if let Some(mut d) = dnsmasq {
        let _ = d.kill();
        let _ = d.wait();
    }
    for r in RULES {
        let _ = ipt(&[&["-D"], *r].concat());
    }
    let _ = ipt(&["-t", "nat", "-D", "POSTROUTING", "-s", NETWORK, "!", "-d", NETWORK, "-j", "MASQUERADE"]);
    let _ = run("ip", &["link", "set", "dev", BRIDGE, "down"]);
}

// ---- the container ----

#[derive(Default)]
struct Running {
    lxc: Option<Child>,
    dnsmasq: Option<Child>,
    headless: bool,
}

fn start(s: &Session, background: bool) -> Result<Running, String> {
    let c = Conf::load();
    for img in ["system.img", "vendor.img"] {
        if !Path::new(conf::IMAGES).join(img).exists() {
            return Err(format!("no {img}: run `titan-waydroid init` first"));
        }
    }
    prepare_binder()?;
    load_modules();
    lxc::write_config(s)?;
    let render = render_node();
    let model = fs::read_to_string("/proc/device-tree/model").ok().map(|m| m.trim_end_matches('\0').trim().to_string());
    let prop_file = format!("{}/waydroid.prop", conf::WORK);
    fs::write(&prop_file, props(&c, s, render.as_deref(), model.as_deref(), background).join("\n") + "\n").map_err(|e| e.to_string())?;
    fs::set_permissions(&prop_file, fs::Permissions::from_mode(0o644)).map_err(|e| e.to_string())?;
    fs::create_dir_all(conf::HOST_PERMS).map_err(|e| e.to_string())?;
    mount_rootfs(&prop_file)?;
    // the protocols for this Android, kept for the session's `prepare`
    let api = conf::file_prop(&Path::new(conf::ROOTFS).join("system/build.prop"), "ro.build.version.sdk").and_then(|v| v.parse().ok()).unwrap_or(0);
    let (rpc, sm) = conf::protocols(api);
    let mut c2 = Conf::load();
    if c2.get("binder_protocol") != Some(rpc) || c2.get("service_manager_protocol") != Some(sm) {
        c2.set("binder_protocol", rpc);
        c2.set("service_manager_protocol", sm);
        let _ = c2.save();
    }
    let dnsmasq = Some(net_start()?);
    let lxc = match lxc::start() {
        Ok(c) => Some(c),
        Err(e) => {
            net_stop(dnsmasq);
            umount_all(conf::ROOTFS);
            return Err(e);
        }
    };
    log(&format!("container running (Android API {api}, {rpc}/{sm})"));
    // eth0 and rmnet0 (the radio's data call) share a subnet: each answers ARP only for its own
    // address and announces it as its own, or replies for one arrive on the other. Set in the
    // container's network namespace from here: its own files aren't there yet
    let r = lxc::init_pid().and_then(|pid| {
        run("nsenter", &["-t", &pid, "-n", "sysctl", "-q", "-w", "net.ipv4.conf.all.arp_ignore=1", "net.ipv4.conf.all.arp_announce=2"])
    });
    if let Err(e) = r {
        log(&format!("arp settings: {e}"));
    }
    Ok(Running { lxc, dnsmasq, headless: false })
}

/// Android's netfilter (conf::ANDROID_MODULES): each one tried, the missing ones logged
fn load_modules() {
    let missing: Vec<&str> = conf::ANDROID_MODULES
        .iter()
        .copied()
        .filter(|m| !Path::new(&format!("/sys/module/{m}")).exists() && run("modprobe", &["-q", m]).is_err())
        .collect();
    if !missing.is_empty() {
        log(&format!("modules not loaded: {}", missing.join(" ")));
    }
}

/// `wait`: answered when the container a session started has stopped (by itself or not)
fn wait_stopped() -> Result<String, String> {
    loop {
        {
            let mut g = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
            match g.as_mut().and_then(|(_, r)| r.lxc.as_mut()) {
                None => return Ok("not running".into()),
                Some(c) => {
                    if let Ok(Some(st)) = c.try_wait() {
                        log(&format!("the container stopped by itself ({st})"));
                        return Ok(format!("lxc-start {st}"));
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

fn stop(r: &mut Option<Running>) {
    let Some(mut run_) = r.take() else { return };
    if lxc::status() != "STOPPED" {
        if lxc::status() == "FROZEN" {
            let _ = lxc::unfreeze();
        }
        if let Err(e) = lxc::stop() {
            log(&e);
        }
    }
    if let Some(mut c) = run_.lxc.take() {
        let _ = c.wait();
    }
    net_stop(run_.dnsmasq.take());
    umount_all(conf::ROOTFS);
    log("container stopped");
}

fn android_pids() -> String {
    let pid = |n: &str| lxc::attach(&["/system/bin/pidof", n]).unwrap_or_default();
    let sf = lxc::attach(&["/system/bin/getprop", "init.svc.surfaceflinger"]).unwrap_or_default();
    format!("system_server {} surfaceflinger {} ({sf})", pid("system_server"), pid("surfaceflinger"))
}

fn headless(r: &mut Running, on: bool, how: &str) -> Result<String, String> {
    if on == r.headless {
        return Ok(format!("already {}", if on { "on" } else { "off" }));
    }
    let before = android_pids();
    if on {
        lxc::attach(&["/system/bin/input", "keyevent", "223"])?; // KEYCODE_SLEEP
        std::thread::sleep(Duration::from_millis(1200));
        if how == "stop-sf" {
            lxc::attach(&["/system/bin/setprop", "ctl.stop", "surfaceflinger"])?;
        }
    } else {
        if how == "stop-sf" {
            lxc::attach(&["/system/bin/setprop", "ctl.start", "surfaceflinger"])?;
            for _ in 0..50 {
                if lxc::attach(&["/system/bin/getprop", "init.svc.surfaceflinger"]).is_ok_and(|s| s == "running") {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        lxc::attach(&["/system/bin/input", "keyevent", "224"])?; // KEYCODE_WAKEUP
        let _ = lxc::attach(&["/system/bin/wm", "dismiss-keyguard"]);
    }
    r.headless = on;
    let after = android_pids();
    log(&format!("headless {} ({how}): before {before}; after {after}", if on { "on" } else { "off" }));
    Ok(after)
}

fn reply(out: &mut UnixStream, r: Result<String, String>) {
    let line = match r {
        Ok(s) if s.is_empty() => "ok\n".to_string(),
        Ok(s) => format!("ok {s}\n"),
        Err(e) => format!("err {}\n", e.replace('\n', " ")),
    };
    let _ = out.write_all(line.as_bytes());
}

fn peer_uid(s: &UnixStream) -> Option<u32> {
    let mut cred = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let r = unsafe {
        libc::getsockopt(
            std::os::fd::AsRawFd::as_raw_fd(s),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut cred as *mut _ as *mut libc::c_void,
            &mut len,
        )
    };
    (r == 0).then_some(cred.uid)
}

/// the container, and which connection started it (its session: it goes, the container stops)
static RUNNING: std::sync::Mutex<Option<(u64, Running)>> = std::sync::Mutex::new(None);

fn stop_running(owner: Option<u64>) {
    let mut g = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
    if owner.is_none() || g.as_ref().is_some_and(|(o, _)| Some(*o) == owner) {
        let mut r = g.take().map(|(_, r)| r);
        stop(&mut r);
    }
}

/// the container up, by this daemon or anyone else: the images and the data stay as they are
fn busy() -> bool {
    RUNNING.lock().unwrap_or_else(|e| e.into_inner()).is_some() || lxc::status() != "STOPPED"
}

/// one connection: a session's (it may start the container), or a `ctl`'s
fn serve(stream: UnixStream, conn: u64) {
    let uid = peer_uid(&stream).unwrap_or(u32::MAX);
    let mut out = match stream.try_clone() {
        Ok(o) => o,
        Err(_) => return,
    };
    for line in BufReader::new(stream).lines() {
        let Ok(line) = line else { break };
        let (cmd, rest) = line.split_once(' ').unwrap_or((line.as_str(), ""));
        let how = Conf::load().get_or("headless", "sleep").to_string();
        let r = match cmd {
            "prepare" => prepare_binder().and_then(|_| {
                // Android's radio identities (ril.rs), made here: the settings file is root's
                let (imei, iccid, msin) = conf::android_ril_ids()?;
                let c = Conf::load();
                Ok(format!(
                    "binder={}/{} sm={} rpc={} ril={imei},{iccid},{msin}",
                    conf::BINDERFS,
                    conf::BINDER,
                    c.get_or("service_manager_protocol", "aidl3"),
                    c.get_or("binder_protocol", "aidl3")
                ))
            }),
            "start" | "start-shown" => match Session::from_json(rest) {
                Ok(s) if uid != 0 && s.uid != uid => Err(format!("a session for uid {} from uid {uid}", s.uid)),
                Ok(s) => {
                    let mut g = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
                    if g.is_some() {
                        Err("already running".into())
                    } else if manage::downloading() {
                        Err("the images are being updated".into())
                    } else {
                        manage::note_data_dir(&s.waydroid_data, s.uid);
                        start(&s, cmd == "start").map(|r| {
                            *g = Some((conn, r));
                            String::new()
                        })
                    }
                }
                Err(e) => Err(e),
            },
            "stop" => {
                stop_running(if uid == 0 { None } else { Some(conn) });
                Ok(String::new())
            }
            "status" => Ok(lxc::status()),
            "headless" => {
                let mut g = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
                match g.as_mut() {
                    Some((_, r)) => headless(r, rest.trim() == "on", &how),
                    None => Err("not running".into()),
                }
            }
            "pids" => Ok(android_pids()),
            "wait" => wait_stopped(),
            // the Android settings app (manage.rs)
            "info" => {
                let running = RUNNING.lock().unwrap_or_else(|e| e.into_inner()).is_some();
                Ok(manage::info(&lxc::status(), running))
            }
            "check" => manage::check(rest),
            "versions" => manage::versions(rest),
            "update" => manage::update(rest, busy()),
            "cancel" => manage::cancel(),
            "sizes" => Ok(manage::sizes()),
            "remove-images" => manage::remove_images(busy()),
            "wipe-data" => manage::wipe_data(busy(), uid),
            "prop" => manage::set_prop(rest),
            "headless-mode" => manage::set_headless(rest),
            "immersive" => manage::set_immersive(rest),
            _ => Err(format!("unknown {cmd:?}")),
        };
        reply(&mut out, r);
    }
    stop_running(Some(conn));
}

/// the control socket: a thread per connection, one container
pub fn main() -> Result<(), String> {
    let path = conf::sock_path();
    if let Some(dir) = Path::new(&path).parent() {
        let _ = fs::create_dir_all(dir);
    }
    let _ = fs::remove_file(&path);
    let l = UnixListener::bind(&path).map_err(|e| format!("{path}: {e}"))?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o660)).map_err(|e| e.to_string())?;
    // the session user's group (titan) may connect
    if let Ok(g) = run("getent", &["group", "titan"]) {
        if let Some(gid) = g.split(':').nth(2).and_then(|v| v.parse::<u32>().ok()) {
            let c = std::ffi::CString::new(path.clone()).unwrap();
            unsafe { libc::chown(c.as_ptr(), 0, gid) };
        }
    }
    log(&format!("listening on {path}"));
    for (conn, s) in l.incoming().enumerate() {
        match s {
            Ok(s) => {
                std::thread::spawn(move || serve(s, conn as u64));
            }
            Err(e) => log(&format!("accept: {e}")),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ioctl_number() {
        // _IOWR('b', 1, 264 bytes), as Waydroid computes it
        assert_eq!(BINDER_CTL_ADD, 0xc1086201);
    }

    #[test]
    fn properties() {
        let mut c = Conf::default();
        c.set("system_ota", "https://ota.waydro.id/system/lineage/waydroid_arm64/GAPPS.json");
        c.set("prop.ro.sf.lcd_density", "260");
        c.set("prop.persist.waydroid.multi_windows", "false");
        let s = Session {
            user_name: "pocket".into(),
            uid: 1000,
            gid: 1000,
            xdg_runtime_dir: "/run/user/1000".into(),
            wayland_display: "wayland-1".into(),
            pulse_runtime_path: "/run/user/1000/pulse".into(),
            waydroid_data: "/home/pocket/.local/share/waydroid/data".into(),
            lcd_density: 240,
        };
        let p = props(&c, &s, Some("/dev/dri/renderD128"), Some("Titan Pocket"), false);
        assert!(p.contains(&"ro.hardware.gralloc=gbm".to_string()));
        assert!(p.contains(&"gralloc.gbm.device=/dev/dri/renderD128".to_string()));
        assert!(p.contains(&"sys.use_memfd=true".to_string()));
        assert!(p.contains(&"waydroid.background_start=false".to_string()));
        assert!(p.contains(&"waydroid.wayland_display=wayland-0".to_string()));
        assert!(p.contains(&"persist.waydroid.multi_windows=false".to_string()));
        // the settings file wins over the session's density
        assert_eq!(p.iter().filter(|l| l.starts_with("ro.sf.lcd_density=")).collect::<Vec<_>>(), vec!["ro.sf.lcd_density=260"]);
        let sw = props(&Conf::default(), &s, None, None, true);
        assert!(sw.contains(&"ro.hardware.egl=swiftshader".to_string()));
    }
}
